//! `rustnative soak`: the soak harness (plan task 1.7).
//!
//! It builds `examples/soak-app`, runs one of its scenarios for `--hours`,
//! and samples the process every 10 seconds (more often in a run too short
//! for that): its resident set and peak, its handles (file descriptors on
//! Linux), its threads — read by [`crate::bench::usage`], the sampler
//! `rustnative bench` uses — and the live heap bytes and finished rounds
//! the scenario prints from its counting allocator. Every sample is a row
//! of a CSV (`target/soak-<scenario>.csv` unless `--csv` says otherwise).
//!
//! The verdict is a slope per measure: the least-squares fit over the last
//! 80 % of the samples (the first 20 % are warm-up), as a percentage of the
//! measure's mean per hour. A slope over `--max-slope-pct-per-hour`, a
//! scenario that exits, or one that stops finishing rounds fails the run
//! (exit 1).

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::bench::{Usage, cargo, checked, io, root, usage};
use crate::error::{Error, Result};

/// The scenarios `examples/soak-app` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Scenario {
    /// The notes server (`examples/server-demo`) under a fixed request mix.
    Server,
    /// Live sessions opened and closed at 10 a second.
    Live,
    /// Three replicas syncing random writes through one server.
    Sync,
    /// The order workflow, run to completion again and again.
    Durable,
    /// The to-do list (`examples/tui-demo`) on the synthetic terminal.
    Tui,
    /// The reference screen mounted and unmounted on the headless backend.
    Headless,
    /// A headless screen whose every frame has new ids and colours.
    HeadlessChurn,
    /// The same screen on the synthetic terminal.
    TuiChurn,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Live => "live",
            Self::Sync => "sync",
            Self::Durable => "durable",
            Self::Tui => "tui",
            Self::Headless => "headless",
            Self::HeadlessChurn => "headless-churn",
            Self::TuiChurn => "tui-churn",
        }
    }
}

/// What a run does.
#[derive(Debug, Clone)]
pub struct Options {
    /// The scenario.
    pub scenario: Scenario,
    /// How long, in hours.
    pub hours: f64,
    /// The steepest slope that passes, in percent of the mean per hour.
    pub max_slope_pct_per_hour: f64,
    /// Where the samples go (default `target/soak-<scenario>.csv`).
    pub csv: Option<PathBuf>,
}

/// One sample.
#[derive(Debug, Clone, Copy)]
struct Sample {
    seconds: f64,
    usage: Usage,
    heap_mb: f64,
    ops: u64,
}

/// A measure judged: its name, and how a sample gives it.
type Measure = (&'static str, fn(&Sample) -> f64);

/// The measures judged.
const MEASURES: [Measure; 4] = [
    ("resident_mb", |sample| sample.usage.resident_mb),
    ("heap_mb", |sample| sample.heap_mb),
    ("handles", |sample| sample.usage.handles),
    ("threads", |sample| sample.usage.threads),
];

/// The least-squares slope of `points` (`(hours, value)`) over their last
/// 80 %, as a percentage of those values' mean per hour. `None` with fewer
/// than two points there, all at one time, or a mean of zero.
fn slope_pct_per_hour(points: &[(f64, f64)]) -> Option<f64> {
    let tail = &points[points.len() / 5..];
    let count = f64::from(u32::try_from(tail.len()).unwrap_or(u32::MAX));
    if tail.len() < 2 {
        return None;
    }
    let mean_time = tail.iter().map(|point| point.0).sum::<f64>() / count;
    let mean_value = tail.iter().map(|point| point.1).sum::<f64>() / count;
    let spread: f64 = tail.iter().map(|point| (point.0 - mean_time).powi(2)).sum();
    let covariance: f64 =
        tail.iter().map(|point| (point.0 - mean_time) * (point.1 - mean_value)).sum();
    if spread == 0.0 || mean_value == 0.0 {
        return None;
    }
    Some(covariance / spread / mean_value * 100.0)
}

/// Each measure's slope, and whether it is within `max`.
fn judge(samples: &[Sample], max: f64) -> Vec<(&'static str, Option<f64>, bool)> {
    MEASURES
        .iter()
        .map(|(name, read)| {
            let points: Vec<(f64, f64)> =
                samples.iter().map(|sample| (sample.seconds / 3600.0, read(sample))).collect();
            let slope = slope_pct_per_hour(&points);
            (*name, slope, slope.is_none_or(|slope| slope <= max))
        })
        .collect()
}

/// The scenario's process, killed when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.kill().is_ok() {
            drop(self.0.wait());
        }
    }
}

/// Runs `exe`'s scenario for `duration`, writing each sample to `csv`.
fn measure(exe: &Path, scenario: Scenario, duration: Duration, csv: &Path) -> Result<Vec<Sample>> {
    let interval = (duration / 30).clamp(Duration::from_millis(250), Duration::from_secs(10));
    let mut child = Command::new(exe)
        .args(["--scenario", scenario.name()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(io(format!("start {}", exe.display())))?;
    let stdout = child.stdout.take();
    let mut running = Running(child);
    // The latest `heap <bytes> ops <count>` the scenario printed.
    let latest = Arc::new(Mutex::new((0.0_f64, 0_u64)));
    if let Some(stdout) = stdout {
        let latest = Arc::clone(&latest);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(std::io::Result::ok) {
                let words: Vec<&str> = line.split_whitespace().collect();
                if let ["heap", heap, "ops", ops] = words[..] {
                    if let (Ok(heap), Ok(ops)) = (heap.parse(), ops.parse()) {
                        *latest.lock().unwrap_or_else(PoisonError::into_inner) = (heap, ops);
                    }
                }
            }
        });
    }
    // Written as it is sampled: a run that fails keeps what it measured.
    let mut file = std::fs::File::create(csv).map_err(io(format!("create {}", csv.display())))?;
    let mut write = |row: String| {
        file.write_all(row.as_bytes()).map_err(io(format!("write {}", csv.display())))
    };
    write("seconds,resident_mb,peak_resident_mb,heap_mb,handles,threads,ops\n".to_owned())?;
    let mut samples = Vec::new();
    let started = Instant::now();
    while started.elapsed() < duration {
        std::thread::sleep(interval.min(duration.saturating_sub(started.elapsed())));
        let seconds = started.elapsed().as_secs_f64();
        let exited = running.0.try_wait().map_err(io("check on the scenario"))?;
        let Some(usage) = exited.is_none().then(|| usage(running.0.id())).flatten() else {
            return Err(Error::Failed(format!(
                "soak: the {} scenario exited after {seconds:.0} s ({})",
                scenario.name(),
                exited
                    .map_or_else(|| "its process could not be read".to_owned(), |s| s.to_string())
            )));
        };
        let (heap, ops) = *latest.lock().unwrap_or_else(PoisonError::into_inner);
        let sample = Sample { seconds, usage, heap_mb: heap / (1024.0 * 1024.0), ops };
        write(format!(
            "{seconds:.1},{:.3},{:.3},{:.3},{},{},{ops}\n",
            usage.resident_mb, usage.peak_resident_mb, sample.heap_mb, usage.handles, usage.threads
        ))?;
        samples.push(sample);
    }
    Ok(samples)
}

/// Runs the harness.
pub fn run(here: &Path, options: &Options) -> Result<()> {
    let Options { scenario, hours, max_slope_pct_per_hour: max, ref csv } = *options;
    if !(hours.is_finite() && hours > 0.0) {
        return Err(Error::Usage(format!("--hours must be a positive number, not {hours}")));
    }
    if max.is_nan() || max < 0.0 {
        return Err(Error::Usage(format!(
            "--max-slope-pct-per-hour must be zero or more, not {max}"
        )));
    }
    let root = root(here)?;
    let exe = build(&root)?;
    let csv = csv.clone().unwrap_or_else(|| {
        crate::dev::target_dir(&root).join(format!("soak-{}.csv", scenario.name()))
    });
    println!("soak: {} for {hours} h, samples in {}", scenario.name(), csv.display());
    let samples = measure(&exe, scenario, Duration::from_secs_f64(hours * 3600.0), &csv)?;
    verdict(scenario, &samples, max)
}

/// Prints each measure's slope; fails on a slope over `max`, too few
/// samples, or a scenario that stopped finishing rounds.
fn verdict(scenario: Scenario, samples: &[Sample], max: f64) -> Result<()> {
    let name = scenario.name();
    if samples.len() < 3 {
        return Err(Error::Failed(format!(
            "soak: {name} gave {} samples; a slope needs at least 3",
            samples.len()
        )));
    }
    let warm = samples[samples.len() / 5].ops;
    let last = samples[samples.len() - 1].ops;
    if last <= warm {
        return Err(Error::Failed(format!(
            "soak: {name} finished no round after warm-up ({last} in all): it stalled"
        )));
    }
    println!("soak: {name}: {} samples, {last} rounds", samples.len());
    let mut over = Vec::new();
    for (measure, slope, within) in judge(samples, max) {
        let shown = slope.map_or_else(|| "n/a".to_owned(), |slope| format!("{slope:+.3} %/h"));
        println!(
            "{} {measure:<12} {shown:>14}  (limit {max} %/h)",
            if within { "ok  " } else { "OVER" }
        );
        if !within {
            over.push(measure);
        }
    }
    if over.is_empty() {
        Ok(())
    } else {
        Err(Error::Failed(format!("soak: {name}: {} grew faster than {max} %/h", over.join(", "))))
    }
}

/// Builds `soak-app` in the profile this `rustnative` was built in (a
/// release build for a real soak; the tests' debug one reuses theirs).
fn build(root: &Path) -> Result<PathBuf> {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    println!("soak: building soak-app ({profile})");
    let mut command = cargo();
    command.current_dir(root).args(["build", "-p", "soak-app"]);
    if profile == "release" {
        command.arg("--release");
    }
    checked("cargo", command)?;
    Ok(crate::dev::target_dir(root)
        .join(profile)
        .join(format!("soak-app{}", std::env::consts::EXE_SUFFIX)))
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;

    fn sample(seconds: f64, resident_mb: f64) -> Sample {
        let usage =
            Usage { resident_mb, peak_resident_mb: resident_mb, handles: 50.0, threads: 4.0 };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "test data")]
        let ops = seconds as u64;
        Sample { seconds, usage, heap_mb: resident_mb / 2.0, ops }
    }

    #[test]
    fn a_flat_series_has_no_slope_and_a_line_has_its_own() {
        let flat: Vec<(f64, f64)> = (0..100).map(|hour| (f64::from(hour), 200.0)).collect();
        assert_eq!(slope_pct_per_hour(&flat), Some(0.0));
        // 100 MB growing 1 MB an hour: over the last 80 % (hours 20..100)
        // the mean is 159.5, so the slope is 1 / 159.5 of it per hour.
        let line: Vec<(f64, f64)> =
            (0..100).map(|hour| (f64::from(hour), 100.0 + f64::from(hour))).collect();
        let slope = slope_pct_per_hour(&line).unwrap();
        assert!((slope - 100.0 / 159.5).abs() < 1e-9, "{slope}");
        let falling: Vec<(f64, f64)> =
            (0..100).map(|hour| (f64::from(hour), 300.0 - f64::from(hour))).collect();
        assert!(slope_pct_per_hour(&falling).unwrap() < 0.0);
    }

    #[test]
    fn warm_up_is_not_judged() {
        // The first 20 % climb steeply; the rest is flat.
        let points: Vec<(f64, f64)> = (0..50)
            .map(|step| {
                (f64::from(step) / 10.0, if step < 10 { f64::from(step) * 30.0 } else { 300.0 })
            })
            .collect();
        assert_eq!(slope_pct_per_hour(&points), Some(0.0));
    }

    #[test]
    fn too_few_points_or_a_zero_mean_give_no_slope() {
        assert_eq!(slope_pct_per_hour(&[]), None);
        assert_eq!(slope_pct_per_hour(&[(0.0, 1.0)]), None);
        assert_eq!(slope_pct_per_hour(&[(0.0, 0.0), (1.0, 0.0), (2.0, 0.0)]), None);
        assert_eq!(slope_pct_per_hour(&[(1.0, 5.0), (1.0, 6.0)]), None, "all at one time");
    }

    #[test]
    fn a_slope_over_the_limit_fails_and_a_stall_fails() {
        // Resident memory growing 1 % of its mean an hour, sampled hourly.
        let growing: Vec<Sample> = (0..20)
            .map(|hour| sample(f64::from(hour) * 3600.0, 1000.0 + f64::from(hour) * 11.0))
            .collect();
        let error = verdict(Scenario::Server, &growing, 0.5).unwrap_err();
        assert!(matches!(error, Error::Failed(_)), "{error}");
        assert!(error.to_string().contains("resident_mb, heap_mb"), "{error}");
        assert_eq!(error.exit_code(), 1);
        verdict(Scenario::Server, &growing, 2.0).unwrap();

        let stalled: Vec<Sample> = (0..20)
            .map(|hour| Sample { ops: 7, ..sample(f64::from(hour) * 3600.0, 1000.0) })
            .collect();
        let error = verdict(Scenario::Server, &stalled, 2.0).unwrap_err();
        assert!(error.to_string().contains("stalled"), "{error}");
        assert!(verdict(Scenario::Server, &growing[..2], 2.0).is_err(), "two samples are too few");
    }

    #[test]
    fn nonsense_hours_and_limits_are_refused() {
        let here = std::env::current_dir().unwrap();
        for (hours, max) in [
            (0.0, 1.0),
            (-1.0, 1.0),
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (1.0, -1.0),
            (1.0, f64::NAN),
        ] {
            let options =
                Options { scenario: Scenario::Sync, hours, max_slope_pct_per_hour: max, csv: None };
            let error = run(&here, &options).unwrap_err();
            assert!(matches!(error, Error::Usage(_)), "{hours} {max}: {error}");
        }
    }

    /// `soak-app`, built once for every scenario test.
    fn soak_app() -> &'static Path {
        static EXE: OnceLock<PathBuf> = OnceLock::new();
        EXE.get_or_init(|| build(&root(&std::env::current_dir().unwrap()).unwrap()).unwrap())
    }

    /// Runs `scenario` for `hours` (0.002 h is 7.2 s) and checks the
    /// harness measured it: samples of a live process, finished rounds, a
    /// slope for each measure, and the CSV. Whether the slopes pass, or
    /// rounds kept coming after warm-up, is not asked: a few seconds are all
    /// warm-up, and a debug build finishes few rounds where a round hashes
    /// a password or commits a workflow. `verdict` is tested above.
    fn soak_briefly(scenario: Scenario, hours: f64) {
        // One at a time: the scenarios compete for four cores otherwise.
        static ONE: Mutex<()> = Mutex::new(());
        let exe = soak_app();
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let csv = std::env::temp_dir().join(format!(
            "rustnative-soak-test-{}-{}.csv",
            scenario.name(),
            std::process::id()
        ));
        let samples =
            measure(exe, scenario, Duration::from_secs_f64(hours * 3600.0), &csv).unwrap();
        assert!(samples.len() >= 3, "{scenario:?}: {samples:?}");
        let last = samples[samples.len() - 1];
        assert!(last.ops > 0, "{scenario:?} finished rounds: {samples:?}");
        assert!(last.heap_mb > 0.0, "{scenario:?} reported its heap: {samples:?}");
        assert!(last.usage.resident_mb > 0.0 && last.usage.threads >= 1.0, "{last:?}");
        let judged = judge(&samples, f64::INFINITY);
        assert!(judged.iter().all(|(_, _, within)| *within), "{judged:?}");
        assert!(judged.iter().any(|(_, slope, _)| slope.is_some()), "{judged:?}");
        let text = std::fs::read_to_string(&csv).unwrap();
        assert_eq!(text.lines().count(), samples.len() + 1, "a header and a row a sample");
        assert!(
            text.starts_with("seconds,resident_mb,peak_resident_mb,heap_mb,handles,threads,ops\n")
        );
        std::fs::remove_file(csv).unwrap();
        println!("{scenario:?}: {} samples, {} rounds, {judged:?}", samples.len(), last.ops);
    }

    // Starting the server and each sign-in hash a password (Argon2, 19 MiB):
    // seconds apiece in a debug build.
    #[test]
    fn the_server_scenario_soaks() {
        soak_briefly(Scenario::Server, 0.01);
    }

    #[test]
    fn the_live_scenario_soaks() {
        soak_briefly(Scenario::Live, 0.002);
    }

    #[test]
    fn the_sync_scenario_soaks() {
        soak_briefly(Scenario::Sync, 0.002);
    }

    // Each workflow commits several transactions, each a disk sync.
    #[test]
    fn the_durable_scenario_soaks() {
        soak_briefly(Scenario::Durable, 0.004);
    }

    #[test]
    fn the_tui_scenario_soaks() {
        soak_briefly(Scenario::Tui, 0.002);
    }

    #[test]
    fn the_headless_scenario_soaks() {
        soak_briefly(Scenario::Headless, 0.002);
    }

    // U32: the cache-key churn variants.
    #[test]
    fn the_headless_churn_scenario_soaks() {
        soak_briefly(Scenario::HeadlessChurn, 0.002);
    }

    #[test]
    fn the_tui_churn_scenario_soaks() {
        soak_briefly(Scenario::TuiChurn, 0.002);
    }
}
