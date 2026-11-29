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
//! Axis ticks are "nice numbers": 1, 2, or 5 times a power of ten.
//!
//! The categories set the points: every series has one per category. A
//! value that is not a finite number (NaN, ±∞) is a missing point, as is a
//! category past the end of a shorter series: it is not drawn, does not
//! stretch the scale, and is announced as having no value (L8-F4, L8-F17).
//! It still has a cell and the arrow keys reach it. Values past the last
//! category belong to no category and are ignored everywhere: the scale,
//! the drawing, the cells, and the summary.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Color, Component, DrawList, Event, KeyCode, LayoutStyle,
    LiveRegion, Node, Paint, Path, Rect, RectF, SizeMode, Vec2, VirtualElement,
};

use crate::idioms::{STRINGS, Strings, fill};

/// What kind of chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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
    /// Its name, in the legend and in each point's announcement.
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

/// The palette series take their colors from, in order: distinct in hue
/// and lightness, so series stay apart for people who do not see color.
pub const PALETTE: [Color; 6] = [
    Color::rgb(0x1f, 0x6f, 0xd1),
    Color::rgb(0xe0, 0x7a, 0x10),
    Color::rgb(0x2e, 0x9e, 0x5b),
    Color::rgb(0xc2, 0x3b, 0x5a),
    Color::rgb(0x6d, 0x4c, 0xc2),
    Color::rgb(0x55, 0x55, 0x55),
];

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

/// A value as spoken and labelled: whole numbers without decimals, others
/// to two places, and magnitudes from 10^15 in scientific notation, so
/// `f64::MAX` reads as `1.80e308`, not 309 digits.
fn number(value: f64) -> String {
    if value.abs() >= 1e15 {
        format!("{value:.2e}")
    } else if (value - value.round()).abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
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

    /// The value axis: always finite, `low < high`, and including zero.
    fn range(&self) -> (f64, f64) {
        let values = self
            .props
            .series
            .iter()
            .flat_map(|series| self.values(series).iter().copied())
            .filter(|value| value.is_finite());
        let (low, high) =
            values.fold((0.0_f64, 0.0_f64), |(low, high), value| (low.min(value), high.max(value)));
        let high = high.max(low + 1.0);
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
        let axis = Paint::color(Color::rgb(0x88, 0x88, 0x88)).stroke_width(1.0);
        let text = Color::rgb(0x44, 0x44, 0x44);
        let mut list = DrawList::new().fill_rect(
            RectF::new(0.0, 0.0, width, height),
            Paint::color(Color::rgb(255, 255, 255)),
        );
        if self.props.kind == ChartKind::Pie {
            return self.draw_pie(list);
        }
        let (low, high) = self.range();
        for tick in nice_ticks(low, high, 5) {
            let y = plot.y + plot.height - fraction(tick, low, high) * plot.height;
            list = list
                .stroke_line(
                    Vec2::new(plot.x, y),
                    Vec2::new(plot.x + plot.width, y),
                    Paint::color(Color::rgb(0xe4, 0xe4, 0xe4)).stroke_width(1.0),
                )
                .text(Vec2::new(4.0, y - 6.0), number(tick), 10.0, text);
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
            let color = PALETTE[series % PALETTE.len()];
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
            list = list.fill_path(path.close(), Paint::color(PALETTE[index % PALETTE.len()]));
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
                list.stroke_rect(ring, Paint::color(Color::rgb(0, 0, 0)).stroke_width(2.0))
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
                &[("series", name), ("category", category), ("value", &number(value))],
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
            &[("series", &series.name), ("low", &number(low)), ("high", &number(high))],
        );
        // Non-finite values, and the categories past a shorter series' end.
        let missing = self.props.categories.len() - finite.count();
        if missing > 0 {
            part += &fill(&strings.chart_missing, &[("count", &missing.to_string())]);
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
                ("series", &self.read_series().len().to_string()),
                ("categories", &self.props.categories.len().to_string()),
                ("parts", &parts.join("; ")),
            ],
        )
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
        Self { props, focused: None, strings: Strings::default() }
    }
    fn props(&self) -> &ChartProps {
        &self.props
    }
    fn set_props(&mut self, props: ChartProps) {
        self.props = props;
        self.focused = None;
    }

    fn view(&self) -> Node {
        let (width, height) = self.size();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "pixel sizes")]
        let layout = LayoutStyle::new()
            .width(SizeMode::Fixed(width as i32))
            .height(SizeMode::Fixed(height as i32));
        let focused = self.focused.map_or_else(
            || self.strings.chart_hint.clone(),
            |(series, index)| self.announcement(series, index),
        );
        Node::column(
            "chart",
            [
                Node::label("title", self.props.title.clone()),
                Node::canvas("plot", self.draw(), layout).with_accessibility(self.accessibility()),
                Node::label("point", focused).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Status).live(LiveRegion::Polite),
                ),
            ],
        )
    }

    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        self.strings = context.env(&STRINGS);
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
        let (series, index) = self.focused.unwrap_or((0, 0));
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
        for key in [KeyCode::ArrowDown, KeyCode::End] {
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
}
