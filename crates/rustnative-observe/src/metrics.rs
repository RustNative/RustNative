//! Metrics: counters and histograms, rendered in the Prometheus text
//! format (what `rustnative-server` serves at `/metrics`).

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// A label's name and value. Both are literals of the program, as a metric's
/// name is, so no metric can carry text a person typed or saw.
pub type Label = (&'static str, &'static str);

/// The most sets of labels one metric has. Every set past it counts under
/// [`OVERFLOW`] instead.
pub const MAX_SERIES: usize = 1000;

/// The label of what did not fit under [`MAX_SERIES`], as OpenTelemetry
/// names it.
pub const OVERFLOW: Label = ("otel_metric_overflow", "true");

/// A metric asked for in a way Prometheus cannot show, or that contradicts
/// how it was first asked for: a mistake in the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricError {
    name: &'static str,
    reason: &'static str,
}

impl fmt::Display for MetricError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the metric {:?} {}", self.name, self.reason)
    }
}

impl std::error::Error for MetricError {}

/// Whether Prometheus allows `name`, with `:` only in a metric's.
fn is_name(name: &str, colon: bool) -> bool {
    !name.starts_with(|first: char| first.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || (colon && c == ':'))
}

/// A monotonically increasing count.
#[derive(Debug, Clone, Default)]
pub struct Counter(Arc<AtomicU64>);

impl Counter {
    /// Adds `by`.
    pub fn add(&self, by: u64) {
        self.0.fetch_add(by, Ordering::Relaxed);
    }

    /// The count.
    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A distribution of values over fixed buckets.
#[derive(Debug, Clone)]
pub struct Histogram {
    bounds: Arc<Vec<f64>>,
    state: Arc<Mutex<(Vec<u64>, f64, u64)>>,
}

impl Histogram {
    /// A histogram with upper `bounds`.
    #[must_use]
    pub fn new(bounds: &[f64]) -> Self {
        Self {
            bounds: Arc::new(bounds.to_vec()),
            state: Arc::new(Mutex::new((vec![0; bounds.len()], 0.0, 0))),
        }
    }

    /// Records `value`. One that is not finite is not a measurement and is
    /// left out: it would make the sum meaningless from then on.
    pub fn record(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for (index, bound) in self.bounds.iter().enumerate() {
            if value <= *bound {
                state.0[index] += 1;
            }
        }
        state.1 += value;
        state.2 += 1;
    }

    /// How many values were recorded.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).2
    }
}

/// Whether a histogram's own series (`x_count` of `x`) would have the name
/// of another metric, when `name` is added.
fn collides(families: &BTreeMap<&'static str, Family>, name: &str, histogram: bool) -> bool {
    ["_bucket", "_count", "_sum"].iter().any(|part| {
        let base = name.strip_suffix(part).and_then(|base| families.get(base));
        matches!(base, Some(Family::Histogram(..)))
            || (histogram && families.contains_key(format!("{name}{part}").as_str()))
    })
}

/// One metric's values, by their labels.
#[derive(Debug)]
enum Family {
    Counter(BTreeMap<Vec<Label>, Counter>),
    Histogram(Vec<f64>, BTreeMap<Vec<Label>, Histogram>),
}

/// The value under `labels`, made with `new` if there is room for it, or
/// the one that stands for all that did not fit.
fn series<T: Clone>(
    values: &mut BTreeMap<Vec<Label>, T>,
    mut labels: Vec<Label>,
    new: impl FnOnce() -> T,
) -> T {
    if values.len() >= MAX_SERIES && !values.contains_key(&labels) {
        labels = vec![OVERFLOW];
    }
    values.entry(labels).or_insert_with(new).clone()
}

/// `labels` as Prometheus writes them, in braces; nothing for none.
fn braces<'a>(labels: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let labels: Vec<String> = labels
        .map(|(name, value)| {
            let value = value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
            format!("{name}=\"{value}\"")
        })
        .collect();
    if labels.is_empty() { String::new() } else { format!("{{{}}}", labels.join(",")) }
}

/// A registry of named metrics. A metric keeps the kind, and a histogram the
/// bounds, it was first asked for with.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    families: Arc<Mutex<BTreeMap<&'static str, Family>>>,
}

impl Metrics {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `labels` in order, if they and `name` are ones Prometheus reads.
    fn checked(name: &'static str, labels: &[Label]) -> Result<Vec<Label>, MetricError> {
        let error = |reason| Err(MetricError { name, reason });
        if !is_name(name, true) {
            return error("is not a name of letters, digits, `_` and `:`");
        }
        let mut labels = labels.to_vec();
        labels.sort_unstable();
        // `le` is a histogram's own.
        if labels.iter().any(|(label, _)| !is_name(label, false) || *label == "le") {
            return error("has a label that is not a name of letters, digits and `_`, or is `le`");
        }
        if labels.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return error("has a label twice");
        }
        Ok(labels)
    }

    /// The counter `name` with `labels`, made on first use.
    ///
    /// # Errors
    ///
    /// Prometheus does not allow the name or a label, or `name` is a
    /// histogram, or one of a histogram's series (`x_count` of `x`).
    pub fn counter(&self, name: &'static str, labels: &[Label]) -> Result<Counter, MetricError> {
        let labels = Self::checked(name, labels)?;
        let mut families = self.families.lock().unwrap_or_else(PoisonError::into_inner);
        if collides(&families, name, false) {
            return Err(MetricError { name, reason: "is a series of a histogram" });
        }
        match families.entry(name).or_insert_with(|| Family::Counter(BTreeMap::new())) {
            Family::Counter(values) => Ok(series(values, labels, Counter::default)),
            Family::Histogram(..) => Err(MetricError { name, reason: "is a histogram" }),
        }
    }

    /// The histogram `name` with `labels`, made on first use with `bounds`.
    ///
    /// # Errors
    ///
    /// Prometheus does not allow the name or a label, `bounds` do not go up,
    /// or `name` is a counter, has other bounds, or would have a series
    /// (`x_count` of `x`) with the name of another metric.
    pub fn histogram(
        &self,
        name: &'static str,
        labels: &[Label],
        bounds: &[f64],
    ) -> Result<Histogram, MetricError> {
        let labels = Self::checked(name, labels)?;
        let error = |reason| Err(MetricError { name, reason });
        let finite = bounds.iter().all(|bound| bound.is_finite());
        if !finite || !bounds.windows(2).all(|pair| pair[0] < pair[1]) {
            return error("has bounds that do not go up");
        }
        let mut families = self.families.lock().unwrap_or_else(PoisonError::into_inner);
        if collides(&families, name, true) {
            return error("has a series with the name of another metric");
        }
        let family = families
            .entry(name)
            .or_insert_with(|| Family::Histogram(bounds.to_vec(), BTreeMap::new()));
        match family {
            Family::Histogram(first, _) if first.as_slice() != bounds => error("has other bounds"),
            Family::Histogram(_, values) => Ok(series(values, labels, || Histogram::new(bounds))),
            Family::Counter(_) => error("is a counter"),
        }
    }

    /// Everything, in the Prometheus text format.
    #[must_use]
    pub fn prometheus(&self) -> String {
        let mut text = String::new();
        for (name, family) in self.families.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            match family {
                Family::Counter(values) => {
                    let _ = writeln!(text, "# TYPE {name} counter");
                    for (labels, counter) in values {
                        let labels = braces(labels.iter().copied());
                        let _ = writeln!(text, "{name}{labels} {}", counter.get());
                    }
                }
                Family::Histogram(bounds, values) => {
                    let _ = writeln!(text, "# TYPE {name} histogram");
                    for (labels, histogram) in values {
                        let state = histogram.state.lock().unwrap_or_else(PoisonError::into_inner);
                        let buckets = bounds.iter().map(ToString::to_string).zip(&state.0);
                        for (bound, count) in buckets.chain([("+Inf".to_owned(), &state.2)]) {
                            let le = [("le", bound.as_str())];
                            let labels = braces(labels.iter().copied().chain(le));
                            let _ = writeln!(text, "{name}_bucket{labels} {count}");
                        }
                        let labels = braces(labels.iter().copied());
                        let (sum, count) = (state.1, state.2);
                        text.extend([
                            format!("{name}_sum{labels} {sum}\n"),
                            format!("{name}_count{labels} {count}\n"),
                        ]);
                    }
                }
            }
        }
        text
    }
}
