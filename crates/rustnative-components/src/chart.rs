//! Charts on the draw-list path (`PLAN.md` Milestone 48): line, area, bar,
//! scatter, and pie — each with an accessible alternative rather than an
//! image with a label.
//!
//! A chart is a canvas, and its drawing is only one of two encodings of its
//! data. The other is in the accessibility tree: the canvas is a table
//! whose cells are the data points, each with a name a screen reader
//! speaks ("Revenue, March: 42"), and its description is a summary of the
//! whole chart. The chart takes keyboard focus; the arrow keys move from
//! point to point (Left/Right along a series, Up/Down between series), and
//! the focused point is shown beside the chart and announced.
//!
//! With several series, or a pie, a legend under the plot says which color is
//! whose. The ground, the lines and the text follow the theme's roles, so a
//! chart is dark in a dark scheme.
//!
//! Axis ticks are "nice numbers": 1, 2, or 5 times a power of ten. Numbers are
//! written by the host's [`LocaleService`].
//!
//! The categories run from left to right in every layout, and Left and Right
//! follow the plot.
//!
//! The categories set the points: every series has one per category. A
//! value that is not a finite number (NaN, ±∞) is a missing point, as is a
//! category past the end of a shorter series: it is not drawn, does not
//! stretch the scale, and is announced as having no value (L8-F4, L8-F17).
//! It still has a cell and the arrow keys reach it. Values past the last
//! category belong to no category and are ignored everywhere: the scale,
//! the drawing, the cells, and the summary.

use std::sync::Arc;

use rustnative_core::environment::keys;
use rustnative_core::i18n::{InvariantLocale, LocaleService};
use rustnative_core::style::decl::StyleValue;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Color, ColumnStyle, Component, DrawList, Event,
    GridStyle, KeyCode, LayoutStyle, LiveRegion, Locale, Node, Paint, Path, Rect, RectF, SizeMode,
    Theme, Track, Vec2, VirtualElement, VisualStyle, classes,
};

use crate::idioms::{STRINGS, Strings, fill};

/// What kind of chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ChartKind {
    /// Points joined by lines.
    #[default]
    Line,
    /// A line chart filled to the axis.
    Area,
    /// Bars side by side per category.
    Bar,
    /// Points alone.
    Scatter,
    /// The first series as wedges of a circle. Only that series is read
    /// out and focused; any others are ignored.
    Pie,
}

/// One series of values, one per category.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Series {
    /// Its name, in each point's announcement, and in the legend where there
    /// are several series.
    pub name: String,
    /// Its values, one per category.
    pub values: Vec<f64>,
}

impl Series {
    /// A series named `name`.
    pub fn new(name: impl Into<String>, values: impl IntoIterator<Item = f64>) -> Self {
        Self { name: name.into(), values: values.into_iter().collect() }
    }
}

/// What a [`Chart`] shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChartProps {
    /// The kind of chart.
    pub kind: ChartKind,
    /// Its title, which is also its accessible name.
    pub title: String,
    /// The category of each value.
    pub categories: Vec<String>,
    /// The series.
    pub series: Vec<Series>,
    /// Its width in pixels (default 360).
    pub width: u32,
    /// Its height in pixels (default 220).
    pub height: u32,
}

/// The palette series take their colors from on a light ground, in order; a
/// seventh series has the first one's again. They are distinct in hue and in
/// lightness (L* at least 4 apart, neighbours at least 9), so series stay
/// apart for people who do not see color, and stand out 3:1 from the ground.
pub const PALETTE: [Color; 6] = [
    Color::rgb(0x17, 0x79, 0xe1),
    Color::rgb(0x9a, 0x4b, 0x07),
    Color::rgb(0x36, 0xa8, 0x52),
    Color::rgb(0xab, 0x06, 0x38),
    Color::rgb(0x7c, 0x57, 0xc9),
    Color::rgb(0x0d, 0x96, 0x96),
];

/// [`PALETTE`] on a dark ground: the same hues in the same order.
pub const PALETTE_DARK: [Color; 6] = [
    Color::rgb(0x49, 0x9b, 0xfe),
    Color::rgb(0xc6, 0x61, 0x03),
    Color::rgb(0x5e, 0xcc, 0x74),
    Color::rgb(0xce, 0x33, 0x51),
    Color::rgb(0x99, 0x77, 0xeb),
    Color::rgb(0x34, 0xb9, 0xb9),
];

/// How light `color` is, 0 to 1 (WCAG's relative luminance).
pub(crate) fn luminance(color: Color) -> f64 {
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.040_45 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(color.red) + 0.7152 * linear(color.green) + 0.0722 * linear(color.blue)
}

/// The colors a chart is drawn in.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Inks {
    ground: Color,
    text: Color,
    axis: Color,
    grid: Color,
    focus: Color,
    series: [Color; 6],
}

impl Inks {
    /// From the role tokens of `theme`, which follow the host.
    fn of(theme: &Theme) -> Self {
        let tokens = theme.tokens();
        let role = |name: &str, default: Color| match tokens
            .get(name)
            .and_then(|value| tokens.resolve(value))
        {
            Some(StyleValue::Color(color)) => color,
            _ => default,
        };
        let ground = role("color-surface", Color::rgb(0xff, 0xff, 0xff));
        let muted = role("color-muted", Color::rgb(0x61, 0x61, 0x61));
        // Where white stands out more than black does.
        let dark = luminance(ground) < 0.179;
        Self {
            ground,
            text: muted,
            axis: muted,
            grid: role("color-border", Color::rgb(0xd1, 0xd1, 0xd1)),
            focus: role("color-on-surface", Color::rgb(0x1b, 0x1b, 0x1b)),
            series: if dark { PALETTE_DARK } else { PALETTE },
        }
    }

    fn series(&self, index: usize) -> Color {
        self.series[index % self.series.len()]
    }
}

/// Tick values covering `low..=high` in about `count` steps of 1, 2, or 5
/// times a power of ten. A range too wide for a finite step (near the
/// limits of `f64`) gets only its ends that are finite.
///
/// ```
/// use rustnative_components::chart::nice_ticks;
///
/// assert_eq!(nice_ticks(0.0, 97.0, 5), vec![0.0, 20.0, 40.0, 60.0, 80.0, 100.0]);
/// assert_eq!(nice_ticks(0.0, 1.3, 4), vec![0.0, 0.5, 1.0, 1.5]);
/// ```
#[must_use]
pub fn nice_ticks(low: f64, high: f64, count: usize) -> Vec<f64> {
    let (low, high) = if high > low { (low, high) } else { (low - 1.0, low + 1.0) };
    #[allow(clippy::cast_precision_loss, reason = "a tick count is tiny")]
    let rough = (high - low) / count.max(1) as f64;
    let magnitude = 10f64.powf(rough.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|factor| factor * magnitude)
        .find(|step| *step >= rough)
        .unwrap_or(magnitude * 10.0);
    let first = (low / step).floor() * step;
    if !(step.is_finite() && step > 0.0 && first.is_finite()) {
        return [low, high].into_iter().filter(|end| end.is_finite()).collect();
    }
    let mut ticks = Vec::new();
    let mut tick = first;
    while tick <= high + step * 0.5 && ticks.len() < 64 {
        // Rounded so 0.1 + 0.2 reads as 0.3.
        ticks.push((tick / step).round() * step);
        if tick >= high {
            break;
        }
        tick += step;
    }
    ticks
}

/// Writes numbers as the host does in the chart's locale.
#[derive(Clone)]
struct Numbers {
    locale: Locale,
    service: Arc<dyn LocaleService>,
}

impl std::fmt::Debug for Numbers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Numbers").field("locale", &self.locale).finish_non_exhaustive()
    }
}

impl Default for Numbers {
    fn default() -> Self {
        Self { locale: Locale::default(), service: Arc::new(InvariantLocale) }
    }
}

impl Numbers {
    /// A value as spoken and labelled: whole numbers without decimals, others
    /// to two places, or as many more as show three digits that count (0.004
    /// is not "0.00"). Magnitudes from 10^15, and below 10^-6, are in
    /// scientific notation, so `f64::MAX` reads as `1.80e308`, not 309 digits.
    fn value(&self, value: f64) -> String {
        let size = value.abs();
        if size == 0.0 || (1.0..1e15).contains(&size) && (size - size.round()).abs() < 1e-9 {
            return self.places(value, 0);
        }
        if !(1e-6..1e15).contains(&size) {
            return format!("{value:.2e}");
        }
        let most = places_for(size).saturating_add(2).max(2);
        let written = format!("{size:.*}", usize::from(most));
        let zeros = written.len() - written.trim_end_matches('0').len();
        self.places(value, most.saturating_sub(u8::try_from(zeros).unwrap_or(0)).max(2))
    }

    /// The labels of an axis, all to as many places as its step needs.
    fn ticks(&self, ticks: &[f64]) -> Vec<String> {
        let step = ticks.windows(2).map(|pair| pair[1] - pair[0]).fold(f64::INFINITY, f64::min);
        let most = ticks.iter().fold(0.0, |most: f64, tick| most.max(tick.abs()));
        let plain = step.is_finite() && step >= 1e-6 && most < 1e15;
        let write = |tick: &f64| {
            if plain { self.places(*tick, places_for(step)) } else { self.value(*tick) }
        };
        ticks.iter().map(write).collect()
    }

    fn count(&self, count: usize) -> String {
        self.places(f64::from(u32::try_from(count).unwrap_or(u32::MAX)), 0)
    }

    fn places(&self, value: f64, places: u8) -> String {
        // Adding 0 makes a zero of a negative one.
        self.service.format_number(&self.locale, value + 0.0, places)
    }
}

/// After how many places the first digit of `size` stands: 0 from 1 on, 3 for
/// 0.004, and 12 at most.
fn places_for(size: f64) -> u8 {
    // A step of 0.001 can come out just under it.
    let reaches = |places: &u8| size * 10_f64.powi(i32::from(*places)) >= 1.0 - 1e-9;
    (0..12).find(reaches).unwrap_or(12)
}

/// A rectangle in plain `f32`s, for the chart's own geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Area {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Area {
    const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    fn rect(self) -> RectF {
        RectF::new(self.x, self.y, self.width, self.height)
    }
}

/// Where `value` sits between `low` (0) and `high` (1). Halved first so
/// that a range spanning most of `f64` does not overflow to infinity.
#[allow(clippy::cast_possible_truncation, reason = "a fraction of a plot")]
fn fraction(value: f64, low: f64, high: f64) -> f32 {
    let fraction = (value * 0.5 - low * 0.5) / (high * 0.5 - low * 0.5);
    if fraction.is_finite() { fraction as f32 } else { 0.0 }
}

/// A chart; see the [module documentation](crate::chart).
#[derive(Debug)]
pub struct Chart {
    props: ChartProps,
    focused: Option<(usize, usize)>,
    strings: Strings,
    numbers: Numbers,
    inks: Inks,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel geometry of non-negative, bounded values"
)]
impl Chart {
    fn size(&self) -> (f32, f32) {
        let width = if self.props.width == 0 { 360 } else { self.props.width };
        let height = if self.props.height == 0 { 220 } else { self.props.height };
        (width as f32, height as f32)
    }

    /// The series that are read out: a pie draws only its first, so only
    /// that one has cells, a summary, and focus.
    fn read_series(&self) -> &[Series] {
        let series = &self.props.series;
        if self.props.kind == ChartKind::Pie { &series[..series.len().min(1)] } else { series }
    }

    /// The values of `series` that have a category; any past the last
    /// category are ignored.
    fn values<'a>(&self, series: &'a Series) -> &'a [f64] {
        &series.values[..series.values.len().min(self.props.categories.len())]
    }

    /// Value `index` of series `series`, if it exists, has a category, and
    /// is finite.
    fn value(&self, series: usize, index: usize) -> Option<f64> {
        let value = *self.values(self.props.series.get(series)?).get(index)?;
        value.is_finite().then_some(value)
    }

    /// The value axis: always finite, `low < high`, and including zero. As
    /// long as the values ask for: rates of a few hundredths fill the plot.
    fn range(&self) -> (f64, f64) {
        let values = self
            .props
            .series
            .iter()
            .flat_map(|series| self.values(series).iter().copied())
            .filter(|value| value.is_finite());
        let (low, high) =
            values.fold((0.0_f64, 0.0_f64), |(low, high), value| (low.min(value), high.max(value)));
        let high = if high > low { high } else { low + 1.0 };
        let ticks = nice_ticks(low, high, 5);
        match (ticks.first(), ticks.last()) {
            (Some(first), Some(last)) if first < last => (*first, *last),
            _ => (low, high),
        }
    }

    /// The plot area: inside the axis labels.
    fn plot(&self) -> Area {
        let (width, height) = self.size();
        Area::new(40.0, 10.0, width - 50.0, height - 40.0)
    }

    /// Where value `index` of series `series` is drawn; `None` for a
    /// missing point.
    /// `range` is [`Self::range`], computed once by the caller.
    fn point(&self, (low, high): (f64, f64), series: usize, index: usize) -> Option<Area> {
        let plot = self.plot();
        let count = self.props.categories.len().max(1);
        let value = self.value(series, index)?;
        let y = plot.y + plot.height - fraction(value, low, high) * plot.height;
        let slot = plot.width / count as f32;
        if self.props.kind == ChartKind::Bar {
            let bars = self.props.series.len().max(1) as f32;
            let width = slot * 0.8 / bars;
            let x = plot.x + slot * index as f32 + slot * 0.1 + width * series as f32;
            let zero = plot.y + plot.height - fraction(0.0, low, high) * plot.height;
            Some(Area::new(x, y.min(zero), width, (zero - y).abs()))
        } else {
            let x = plot.x + slot * (index as f32 + 0.5);
            Some(Area::new(x - 4.0, y - 4.0, 8.0, 8.0))
        }
    }

    fn draw(&self) -> DrawList {
        let (width, height) = self.size();
        let plot = self.plot();
        let inks = &self.inks;
        let axis = Paint::color(inks.axis).stroke_width(1.0);
        let text = inks.text;
        let mut list = DrawList::new()
            .fill_rect(RectF::new(0.0, 0.0, width, height), Paint::color(inks.ground));
        if self.props.kind == ChartKind::Pie {
            return self.draw_pie(list);
        }
        let (low, high) = self.range();
        let ticks = nice_ticks(low, high, 5);
        for (tick, written) in ticks.iter().zip(self.numbers.ticks(&ticks)) {
            let y = plot.y + plot.height - fraction(*tick, low, high) * plot.height;
            list = list
                .stroke_line(
                    Vec2::new(plot.x, y),
                    Vec2::new(plot.x + plot.width, y),
                    Paint::color(inks.grid).stroke_width(1.0),
                )
                .text(Vec2::new(4.0, y - 6.0), written, 10.0, text);
        }
        list = list
            .stroke_line(Vec2::new(plot.x, plot.y), Vec2::new(plot.x, plot.y + plot.height), axis)
            .stroke_line(
                Vec2::new(plot.x, plot.y + plot.height),
                Vec2::new(plot.x + plot.width, plot.y + plot.height),
                axis,
            );
        let slot = plot.width / self.props.categories.len().max(1) as f32;
        for (index, category) in self.props.categories.iter().enumerate() {
            list = list.text(
                Vec2::new(plot.x + slot * index as f32 + 4.0, plot.y + plot.height + 6.0),
                category.clone(),
                10.0,
                text,
            );
        }
        for series in 0..self.props.series.len() {
            let color = inks.series(series);
            let points = (0..self.props.categories.len())
                .map(|index| self.point((low, high), series, index))
                .collect::<Vec<_>>();
            match self.props.kind {
                ChartKind::Bar => {
                    for rect in points.into_iter().flatten() {
                        list = list.fill_rect(rect.rect(), Paint::color(color));
                    }
                }
                ChartKind::Line | ChartKind::Area | ChartKind::Scatter => {
                    // A missing point breaks the line: each run of present
                    // points is drawn on its own, never joined across a gap.
                    let runs = points.split(Option::is_none).map(|run| {
                        run.iter()
                            .flatten()
                            .map(|rect| (rect.x + 4.0, rect.y + 4.0))
                            .collect::<Vec<_>>()
                    });
                    let lines = self.props.kind != ChartKind::Scatter;
                    for centers in runs.filter(|centers| lines && !centers.is_empty()) {
                        let mut path = Path::new().move_to(centers[0].0, centers[0].1);
                        for (x, y) in &centers[1..] {
                            path = path.line_to(*x, *y);
                        }
                        if self.props.kind == ChartKind::Area {
                            let bottom = plot.y + plot.height;
                            let (last_x, first_x) = (centers[centers.len() - 1].0, centers[0].0);
                            let fill = path
                                .clone()
                                .line_to(last_x, bottom)
                                .line_to(first_x, bottom)
                                .close();
                            list = list.fill_path(
                                fill,
                                Paint::color(Color::rgba(color.red, color.green, color.blue, 64)),
                            );
                        }
                        list = list.stroke_path(path, Paint::color(color).stroke_width(2.0));
                    }
                    for rect in points.into_iter().flatten() {
                        list = list.fill_ellipse(rect.rect(), Paint::color(color));
                    }
                }
                ChartKind::Pie => {}
            }
        }
        self.draw_focus(list)
    }

    fn draw_pie(&self, mut list: DrawList) -> DrawList {
        let plot = self.plot();
        let radius = plot.width.min(plot.height) / 2.0;
        let (cx, cy) = (plot.x + plot.width / 2.0, plot.y + plot.height / 2.0);
        let values = self
            .props
            .series
            .first()
            .map(|series| self.values(series).to_vec())
            .unwrap_or_default();
        // A missing or negative value is no wedge. Halved so that a sum of
        // huge values stays finite.
        let share = |value: f64| if value.is_finite() { value.max(0.0) * 0.5 } else { 0.0 };
        let total: f64 = values.iter().map(|value| share(*value)).sum();
        let mut angle = -std::f64::consts::FRAC_PI_2;
        for (index, value) in values.iter().enumerate() {
            let sweep = if total > 0.0 && total.is_finite() {
                share(*value) / total * std::f64::consts::TAU
            } else {
                0.0
            };
            let mut path = Path::new().move_to(cx, cy);
            let steps = ((sweep / 0.1).ceil().max(1.0)) as usize;
            for step in 0..=steps {
                let at = angle + sweep * step as f64 / steps as f64;
                path = path.line_to(cx + radius * at.cos() as f32, cy + radius * at.sin() as f32);
            }
            list = list.fill_path(path.close(), Paint::color(self.inks.series(index)));
            angle += sweep;
        }
        self.draw_focus(list)
    }

    fn draw_focus(&self, list: DrawList) -> DrawList {
        match self.focused {
            Some((series, index)) if self.props.kind != ChartKind::Pie => {
                let Some(rect) = self.point(self.range(), series, index) else { return list };
                let ring =
                    RectF::new(rect.x - 3.0, rect.y - 3.0, rect.width + 6.0, rect.height + 6.0);
                list.stroke_rect(ring, Paint::color(self.inks.focus).stroke_width(2.0))
            }
            _ => list,
        }
    }

    fn announcement(&self, series: usize, index: usize) -> String {
        let name = self.props.series.get(series).map_or("", |series| series.name.as_str());
        let category = self.props.categories.get(index).map_or("", String::as_str);
        match self.value(series, index) {
            Some(value) => fill(
                &self.strings.chart_point,
                &[("series", name), ("category", category), ("value", &self.numbers.value(value))],
            ),
            None => fill(&self.strings.chart_no_value, &[("series", name), ("category", category)]),
        }
    }

    /// One series' part of the summary: its range over the finite values,
    /// and how many are missing.
    fn series_summary(&self, series: &Series) -> String {
        let strings = &self.strings;
        let values = self.values(series);
        let finite = values.iter().copied().filter(|value| value.is_finite());
        let range = finite.clone().fold(None, |range: Option<(f64, f64)>, value| {
            Some(range.map_or((value, value), |(low, high)| (low.min(value), high.max(value))))
        });
        let Some((low, high)) = range else {
            return fill(&strings.chart_empty, &[("series", &series.name)]);
        };
        let mut part = fill(
            &strings.chart_range,
            &[
                ("series", &series.name),
                ("low", &self.numbers.value(low)),
                ("high", &self.numbers.value(high)),
            ],
        );
        // Non-finite values, and the categories past a shorter series' end.
        let missing = self.props.categories.len() - finite.count();
        if missing > 0 {
            part += &fill(&strings.chart_missing, &[("count", &self.numbers.count(missing))]);
        }
        part
    }

    /// A one-sentence summary: what a screen reader reads first.
    #[must_use]
    pub fn summary(&self) -> String {
        let strings = &self.strings;
        let kind = &strings.chart_kinds[match self.props.kind {
            ChartKind::Line => 0,
            ChartKind::Area => 1,
            ChartKind::Bar => 2,
            ChartKind::Scatter => 3,
            ChartKind::Pie => 4,
        }];
        let parts = self.read_series().iter().map(|series| self.series_summary(series));
        let parts = parts.collect::<Vec<_>>();
        fill(
            &strings.chart_summary,
            &[
                ("kind", kind),
                ("series", &self.numbers.count(self.read_series().len())),
                ("categories", &self.numbers.count(self.props.categories.len())),
                ("parts", &parts.join("; ")),
            ],
        )
    }

    /// Which color is whose, up to three to a line: the series, or a pie's
    /// categories. One alone needs no telling apart.
    fn legend(&self) -> Option<Node> {
        let names: Vec<&str> = if self.props.kind == ChartKind::Pie {
            let wedges = self.props.series.first().map_or(0, |series| self.values(series).len());
            self.props.categories.iter().take(wedges).map(String::as_str).collect()
        } else {
            self.props.series.iter().map(|series| series.name.as_str()).collect()
        };
        if names.len() < 2 {
            return None;
        }
        let square = LayoutStyle::new().width(SizeMode::Fixed(12)).height(SizeMode::Fixed(12));
        let entries = names.iter().enumerate().map(|(index, name)| {
            let color = VisualStyle::new().background(self.inks.series(index)).border_radius(2);
            let key = format!("legend-color-{index}");
            let mark = Node::column_with_layout(key, [], square, ColumnStyle::new());
            let mark = mark.with_style(color);
            let name =
                Node::label(format!("legend-{index}"), *name).with_class(classes!("text-muted"));
            Node::row(format!("legend-entry-{index}"), [mark, name])
                .with_class(classes!("items-center gap-2 p-0"))
        });
        let tracks = vec![Track::Fraction(1); names.len().min(3)];
        let (width, _) = self.size();
        let layout = LayoutStyle::new().width(SizeMode::Fixed(width as u32));
        Some(Node::grid("legend", GridStyle::new(tracks).gap(8), layout, entries))
    }

    fn accessibility(&self) -> AccessibilityInfo {
        let mut info = AccessibilityInfo::new(AccessibilityRole::Table)
            .name(self.props.title.clone())
            .description(self.summary())
            .focusable(true);
        let range = self.range();
        let count = self.props.categories.len();
        for series in 0..self.read_series().len() {
            // Every category has a cell, a missing point's too.
            for index in 0..count {
                // A missing point has no place of its own; its cell covers
                // the plot.
                let rect = if self.props.kind == ChartKind::Pie {
                    self.plot()
                } else {
                    self.point(range, series, index).unwrap_or_else(|| self.plot())
                };
                let bounds = Rect::new(
                    rect.x as i32,
                    rect.y as i32,
                    rect.width.max(1.0) as i32,
                    rect.height.max(1.0) as i32,
                );
                let cell = AccessibilityInfo::new(AccessibilityRole::Cell)
                    .name(self.announcement(series, index))
                    .selected(self.focused == Some((series, index)))
                    .position_in_set(
                        u32::try_from(index + 1).unwrap_or(0),
                        u32::try_from(count).unwrap_or(0),
                    );
                info = info.element(VirtualElement::new(
                    format!("point-{series}-{index}"),
                    cell,
                    bounds,
                ));
            }
        }
        info
    }
}

impl Component for Chart {
    type Props = ChartProps;
    type Message = ();

    fn new(props: ChartProps) -> Self {
        Self {
            props,
            focused: None,
            strings: Strings::default(),
            numbers: Numbers::default(),
            inks: Inks::of(&crate::role_theme()),
        }
    }
    fn props(&self) -> &ChartProps {
        &self.props
    }
    fn set_props(&mut self, props: ChartProps) {
        self.props = props;
        // New values do not take the reader off the point; that it is gone does.
        let (series, categories) = (self.read_series().len(), self.props.categories.len());
        self.focused = self.focused.filter(|(at, index)| *at < series && *index < categories);
    }

    fn view(&self) -> Node {
        let (width, height) = self.size();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "pixel sizes")]
        let layout = LayoutStyle::new()
            .width(SizeMode::Fixed(width as u32))
            .height(SizeMode::Fixed(height as u32));
        let focused = self.focused.map_or_else(
            || self.strings.chart_hint.clone(),
            |(series, index)| self.announcement(series, index),
        );
        let title = Node::label("title", self.props.title.clone());
        let plot =
            Node::canvas("plot", self.draw(), layout).with_accessibility(self.accessibility());
        let point = Node::label("point", focused).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
        );
        let parts = [Some(title), Some(plot), self.legend(), Some(point)];
        Node::column("chart", parts.into_iter().flatten())
    }

    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        self.strings = context.env(&STRINGS);
        self.numbers = Numbers {
            locale: context.env(&keys::LOCALE),
            service: context.services().locale_service(),
        };
        self.inks = Inks::of(context.theme());
        self.view()
    }

    fn update(&mut self, event: Event) {
        let Event::KeyDown { key, .. } = event else { return };
        let series_count = self.read_series().len();
        // Every category, so a missing point can be reached and heard.
        let length = self.props.categories.len();
        if series_count == 0 || length == 0 {
            return;
        }
        let Some((series, index)) = self.focused else {
            // The first key arrives at a point, and does not go on from one.
            self.focused = match key {
                KeyCode::ArrowRight
                | KeyCode::ArrowLeft
                | KeyCode::ArrowDown
                | KeyCode::ArrowUp
                | KeyCode::Home => Some((0, 0)),
                KeyCode::End => Some((0, length - 1)),
                _ => None,
            };
            return;
        };
        self.focused = Some(match key {
            KeyCode::ArrowRight => (series, (index + 1).min(length.saturating_sub(1))),
            KeyCode::ArrowLeft => (series, index.saturating_sub(1)),
            KeyCode::ArrowDown => ((series + 1) % series_count, index),
            KeyCode::ArrowUp => ((series + series_count - 1) % series_count, index),
            KeyCode::Home => (series, 0),
            KeyCode::End => (series, length.saturating_sub(1)),
            _ => return,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chart(kind: ChartKind, series: Vec<Series>) -> Chart {
        Chart::new(ChartProps {
            kind,
            title: "Returns".into(),
            categories: vec!["Jan".into(), "Feb".into(), "Mar".into()],
            series,
            width: 300,
            height: 200,
        })
    }

    #[test]
    fn a_missing_point_is_announced_as_missing() {
        // L8-F17: the announcement read a point past the series' end as 0.
        let mut chart = chart(
            ChartKind::Line,
            vec![Series::new("Revenue", [1.0, 2.0, 3.0]), Series::new("Returns", [1.0, 2.0])],
        );
        for key in [KeyCode::End, KeyCode::ArrowDown] {
            chart.update(Event::KeyDown {
                target: None,
                key,
                modifiers: rustnative_core::KeyModifiers::default(),
            });
        }
        assert_eq!(chart.focused, Some((1, 2)));
        assert_eq!(chart.announcement(1, 2), "Returns, Mar: no value");
    }

    #[test]
    fn an_empty_series_has_no_range_in_the_summary() {
        // L8-F17: an empty series folded from (MAX, MIN) to a 309-digit range.
        let chart = chart(ChartKind::Bar, vec![Series::new("Empty", []), Series::new("A", [2.0])]);
        let summary = chart.summary();
        assert_eq!(
            summary,
            "Bar chart of 2 series over 3 categories: Empty has no values; A from 2 to 2, 2 missing."
        );
    }

    #[test]
    fn non_finite_values_are_missing_points_not_geometry() {
        // L8-F4, L8-F10 (chart): NaN and ±∞ flowed into the scale and the draw list.
        let values = [f64::NAN, f64::INFINITY, 3.0];
        for kind in
            [ChartKind::Line, ChartKind::Area, ChartKind::Bar, ChartKind::Scatter, ChartKind::Pie]
        {
            let mut chart = chart(
                kind,
                vec![Series::new("A", values), Series::new("B", [f64::NEG_INFINITY, 1.0, 2.0])],
            );
            chart.update(Event::KeyDown {
                target: None,
                key: KeyCode::Home,
                modifiers: rustnative_core::KeyModifiers::default(),
            });
            let (low, high) = chart.range();
            assert!(low.is_finite() && high.is_finite() && low < high, "{kind:?}: {low}..{high}");
            let drawn = format!("{:?}", chart.draw());
            assert!(!drawn.contains("NaN") && !drawn.contains("inf"), "{kind:?}: {drawn}");
            assert_eq!(chart.announcement(0, 1), "A, Feb: no value");
            assert!(chart.summary().contains("A from 3 to 3, 2 missing"), "{}", chart.summary());
        }
    }

    #[test]
    fn extreme_finite_values_keep_the_geometry_finite() {
        let chart = chart(ChartKind::Line, vec![Series::new("A", [-f64::MAX, 0.0, f64::MAX])]);
        let drawn = format!("{:?}", chart.draw());
        assert!(!drawn.contains("NaN") && !drawn.contains("inf"), "{drawn}");
        // M7 of the U19 review: the same 309 digits L8-F17 removed.
        assert_eq!(
            chart.summary(),
            "Line chart of 1 series over 3 categories: A from -1.80e308 to 1.80e308."
        );
    }

    #[test]
    fn a_missing_tail_has_cells_and_the_keys_reach_it() {
        // U19 re-review: the docs say a category past a shorter series' end
        // is a missing point; it had no cell and End stopped before it.
        let mut chart = chart(
            ChartKind::Line,
            vec![Series::new("A", [1.0, 2.0, 3.0]), Series::new("B", [1.0, 2.0])],
        );
        assert_eq!(chart.accessibility().elements().len(), 6, "a cell per category per series");
        for key in [KeyCode::Home, KeyCode::ArrowDown, KeyCode::End] {
            chart.update(Event::KeyDown {
                target: None,
                key,
                modifiers: rustnative_core::KeyModifiers::default(),
            });
        }
        assert_eq!(chart.focused, Some((1, 2)));
        assert_eq!(chart.announcement(1, 2), "B, Mar: no value");
        assert!(chart.summary().contains("B from 1 to 2, 1 missing"), "{}", chart.summary());
    }

    #[test]
    fn values_past_the_last_category_are_ignored() {
        // U19 re-review: extra values stretched the scale, were drawn past
        // the plot, and were read out.
        for kind in [ChartKind::Line, ChartKind::Bar, ChartKind::Pie] {
            let mut chart = chart(kind, vec![Series::new("A", [1.0, 2.0, 3.0, 1000.0, -50.0])]);
            assert_eq!(chart.range(), (0.0, 3.0), "{kind:?}");
            assert_eq!(chart.accessibility().elements().len(), 3, "{kind:?}");
            assert!(chart.summary().ends_with("A from 1 to 3."), "{kind:?}: {}", chart.summary());
            chart.update(Event::KeyDown {
                target: None,
                key: KeyCode::End,
                modifiers: rustnative_core::KeyModifiers::default(),
            });
            assert_eq!(chart.focused, Some((0, 2)), "{kind:?}");
            if kind == ChartKind::Pie {
                let wedges = format!("{:?}", chart.draw()).matches("FillPath(").count();
                assert_eq!(wedges, 3, "a wedge per category, none for the extra values");
            }
            let plot = chart.plot();
            let right = plot.x + plot.width;
            for index in 0..5 {
                if let Some(point) = chart.point(chart.range(), 0, index) {
                    assert!(
                        point.x + point.width <= right,
                        "{kind:?}: {index} drawn past the plot"
                    );
                }
            }
        }
    }

    fn press(chart: &mut Chart, key: KeyCode) {
        chart.update(Event::KeyDown {
            target: None,
            key,
            modifiers: rustnative_core::KeyModifiers::default(),
        });
    }

    #[test]
    fn a_chart_without_categories_ignores_the_arrow_keys() {
        // U19 re-review 2: with no categories there is no point to focus.
        let mut chart = Chart::new(ChartProps {
            series: vec![Series::new("A", [1.0, 2.0])],
            ..ChartProps::default()
        });
        for key in [KeyCode::ArrowRight, KeyCode::End, KeyCode::ArrowDown, KeyCode::Home] {
            press(&mut chart, key);
            assert_eq!(chart.focused, None, "{key:?}");
        }
        assert_eq!(chart.accessibility().elements().len(), 0, "no cells");
    }

    #[test]
    fn a_pie_reads_only_the_series_it_draws() {
        // U19 re-review 2: a pie draws its first series only, so the others
        // have no cells, no announcements, and no focus.
        let mut chart = chart(
            ChartKind::Pie,
            vec![Series::new("A", [1.0, 2.0, 3.0]), Series::new("B", [4.0, 5.0, 6.0])],
        );
        for key in [KeyCode::ArrowDown, KeyCode::ArrowUp, KeyCode::ArrowDown] {
            press(&mut chart, key);
            assert_eq!(chart.focused.map(|(series, _)| series), Some(0), "{key:?}");
        }
        let cells = chart.accessibility();
        assert_eq!(cells.elements().len(), 3, "the first series' wedges only");
        assert_eq!(chart.summary(), "Pie chart of 1 series over 3 categories: A from 1 to 3.");
    }

    // The first Right went to the second point: the first was heard only by
    // going back.
    #[test]
    fn the_first_key_arrives_at_the_first_point() {
        for (key, at) in [
            (KeyCode::ArrowRight, (0, 0)),
            (KeyCode::ArrowDown, (0, 0)),
            (KeyCode::Home, (0, 0)),
            (KeyCode::End, (0, 2)),
        ] {
            let mut chart = chart(
                ChartKind::Line,
                vec![Series::new("A", [1.0, 2.0, 3.0]), Series::new("B", [4.0, 5.0, 6.0])],
            );
            press(&mut chart, KeyCode::Tab);
            assert_eq!(chart.focused, None);
            press(&mut chart, key);
            assert_eq!(chart.focused, Some(at), "{key:?}");
        }
    }

    // Live data threw the reader out at each update, and a series with a
    // missing value, never equal to itself, at each render of the parent.
    #[test]
    fn new_values_keep_the_point_that_is_read() {
        let mut chart = chart(
            ChartKind::Line,
            vec![Series::new("A", [1.0, 2.0, f64::NAN]), Series::new("B", [4.0, 5.0, 6.0])],
        );
        press(&mut chart, KeyCode::Home);
        press(&mut chart, KeyCode::ArrowDown);
        let mut props = chart.props().clone();
        props.series[1].values[0] = 7.0;
        chart.set_props(props.clone());
        assert_eq!(chart.focused, Some((1, 0)));
        assert_eq!(chart.announcement(1, 0), "B, Jan: 7");
        props.series.pop();
        chart.set_props(props);
        assert_eq!(chart.focused, None, "that series is gone");
    }

    #[test]
    fn small_values_fill_the_plot_and_are_read_out() {
        // The axis was at least 1 long, and every number had two places.
        let rates = Series::new("Rate", [0.02, 0.004, -0.001]);
        let chart = chart(ChartKind::Line, vec![rates]);
        let (low, high) = chart.range();
        assert!((-0.01..=-0.001).contains(&low) && (0.02..=0.03).contains(&high), "{low}..{high}");
        let values = [0, 1, 2].map(|index| chart.announcement(0, index));
        assert_eq!(values, ["Rate, Jan: 0.02", "Rate, Feb: 0.004", "Rate, Mar: -0.001"]);

        let numbers = Numbers::default();
        for (value, written) in [
            (0.0, "0"),
            (-0.0, "0"),
            (0.5, "0.50"),
            (0.012_345, "0.0123"),
            (12.345, "12.35"),
            (1_234_567.0, "1,234,567"),
            (0.000_000_4, "4.00e-7"),
        ] {
            assert_eq!(numbers.value(value), written, "{value}");
        }
        assert_eq!(numbers.ticks(&[0.0, 0.005, 0.01]), ["0.000", "0.005", "0.010"]);
        assert_eq!(numbers.ticks(&[-1.0, 0.0, 1.0]), ["-1", "0", "1"]);
        assert_eq!(chart_axis_when_all_is_zero(), (0.0, 1.0));
    }

    fn chart_axis_when_all_is_zero() -> (f64, f64) {
        chart(ChartKind::Line, vec![Series::new("A", [0.0, 0.0, 0.0])]).range()
    }

    /// Lightness as it is seen, 0 to 100 (CIE L*).
    fn lightness(color: Color) -> f64 {
        116.0 * luminance(color).cbrt() - 16.0
    }

    // Blue and red, orange and green were equally light.
    #[test]
    fn series_stay_apart_in_lightness_and_from_the_ground() {
        let contrast = |a: Color, b: Color| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for (palette, ground) in
            [(PALETTE, Color::rgb(255, 255, 255)), (PALETTE_DARK, Color::rgb(0x20, 0x20, 0x20))]
        {
            for (index, color) in palette.into_iter().enumerate() {
                assert!(contrast(color, ground) >= 3.0, "{color:?} on {ground:?}");
                for (other, against) in palette.into_iter().enumerate().take(index) {
                    let apart = (lightness(color) - lightness(against)).abs();
                    let least = if other + 1 == index { 9.0 } else { 4.0 };
                    assert!(apart >= least, "{color:?} and {against:?} are {apart:.1} apart");
                }
            }
        }
    }
}
