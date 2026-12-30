//! A [`DrawList`] rasterized onto a host's grid (`PLAN.md` Milestones 29,
//! 37, and 38).
//!
//! The portable model draws in logical pixels, with fractional coordinates,
//! transforms, clips, and opacity. A grid host — a terminal's cells, an
//! embedded display's pixels — has units, so the rasterizer decides, per
//! command, which units it covers, and hands each to a [`RasterTarget`]
//! that knows what a unit can show:
//!
//! - **fills** (rectangles, rounded rectangles, ellipses, paths with
//!   non-zero winding) cover the units whose centres they contain; a
//!   nonempty shape that contains no centre still covers the unit its own
//!   centre falls in, so nothing drawn vanishes;
//! - **strokes** (rectangle outlines, lines, path outlines) are one unit
//!   wide, and each unit says which neighbours the stroke continues to
//!   ([`Edges`]) — so a terminal can choose `─ │ ┌ ┼` and a display can
//!   just set the pixel;
//! - **text** is handed over at the unit of its top-left corner, with its
//!   size in units, for the host to measure and draw;
//! - **images** are sampled at two points per unit (the upper and the lower
//!   half), which a terminal shows as half blocks and a display averages;
//! - **transforms** that only translate and scale are exact; any other
//!   (a rotation, a skew) is approximated by the bounding box of what it
//!   moves — stated, because a grid cannot rotate a unit;
//! - **clips** are the bounding box of the transformed clip rectangle;
//! - **opacity** multiplies each colour's alpha, which the target blends.
//!
//! What the target is given is exactly what it must draw: everything is
//! already clipped to the target's [`RasterTarget::bounds`] and the clips
//! in force. Hit regions come back as unit rectangles, topmost last.

use std::collections::BTreeMap;

use rustnative_core::{
    Color, DrawCommand, DrawList, ImageData, Path, PathSegment, RectF, Transform2D,
};

use crate::grid::{GridMapping, GridRect, round_div};

/// Which neighbouring units a one-unit stroke continues to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Edges(u8);

impl Edges {
    /// Continues upward.
    pub const NORTH: Self = Self(1);
    /// Continues rightward.
    pub const EAST: Self = Self(2);
    /// Continues downward.
    pub const SOUTH: Self = Self(4);
    /// Continues leftward.
    pub const WEST: Self = Self(8);
    /// A stroke that continues nowhere: a dot.
    pub const NONE: Self = Self(0);

    /// Both sets of edges.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every edge of `other` is set.
    #[must_use]
    pub const fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    /// The raw bits: north 1, east 2, south 4, west 8.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// A grid that draw-list commands are rasterized onto.
pub trait RasterTarget {
    /// The units that may be drawn, in grid coordinates.
    fn bounds(&self) -> GridRect;

    /// Covers unit (`x`, `y`) with `color` (blend by its alpha).
    fn fill(&mut self, x: i32, y: i32, color: Color);

    /// Draws a one-unit stroke through unit (`x`, `y`), continuing to
    /// `edges`. By default the unit is filled.
    fn stroke(&mut self, x: i32, y: i32, edges: Edges, color: Color) {
        let _ = edges;
        self.fill(x, y, color);
    }

    /// Draws `text` with its top-left corner at unit (`x`, `y`), `rows`
    /// units tall, in `color`, showing only what lies inside `clip`.
    fn text(&mut self, x: i32, y: i32, text: &str, rows: f32, color: Color, clip: GridRect);

    /// Shows an image's samples for unit (`x`, `y`): `upper` at the upper
    /// half's centre and `lower` at the lower half's. By default the unit
    /// is filled with their average.
    fn image(&mut self, x: i32, y: i32, upper: Color, lower: Color) {
        let mix = u8::midpoint;
        self.fill(
            x,
            y,
            Color::rgba(
                mix(upper.red, lower.red),
                mix(upper.green, lower.green),
                mix(upper.blue, lower.blue),
                mix(upper.alpha, lower.alpha),
            ),
        );
    }
}

/// What rasterizing a list produced besides drawing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rasterized {
    /// Every hit region, as the units it covers (clipped), in drawing
    /// order — the last one containing a unit is the one hit.
    pub hit_regions: Vec<(u32, GridRect)>,
    /// Whether a transform other than translation and scale was
    /// approximated by its bounding box.
    pub approximated_transform: bool,
}

impl Rasterized {
    /// The hit region at unit (`x`, `y`), topmost first.
    #[must_use]
    pub fn hit(&self, x: i32, y: i32) -> Option<u32> {
        self.hit_regions.iter().rev().find(|(_, rect)| rect.contains(x, y)).map(|(id, _)| *id)
    }
}

#[derive(Debug, Clone, Copy)]
enum Scope {
    Transform,
    Clip,
    Opacity,
}

struct State<'a, T: RasterTarget> {
    target: &'a mut T,
    mapping: GridMapping,
    origin: GridRect,
    transforms: Vec<Transform2D>,
    clips: Vec<GridRect>,
    opacities: Vec<f32>,
    out: Rasterized,
}

/// Rasterizes `list` onto `target`, with the list's logical origin at the
/// top-left of `origin` (the canvas node's units) and drawing confined to
/// `origin`, at `mapping`'s logical pixels per unit.
///
/// ```
/// use rustnative_core::{Color, DrawList, Paint, RectF};
/// use rustnative_drawlist::{GridMapping, GridRect, RasterTarget, rasterize};
///
/// struct Cells(Vec<(i32, i32)>);
/// impl RasterTarget for Cells {
///     fn bounds(&self) -> GridRect { GridRect::new(0, 0, 10, 10) }
///     fn fill(&mut self, x: i32, y: i32, _: Color) { self.0.push((x, y)); }
///     fn text(&mut self, _: i32, _: i32, _: &str, _: f32, _: Color, _: GridRect) {}
/// }
///
/// let list = DrawList::new().fill_rect(RectF::new(0.0, 0.0, 16.0, 16.0), Paint::color(Color::rgb(255, 0, 0)));
/// let mut cells = Cells(Vec::new());
/// rasterize(&list, GridRect::new(2, 3, 5, 5), GridMapping::new(8, 16), &mut cells);
/// assert_eq!(cells.0, [(2, 3), (3, 3)]);
/// ```
pub fn rasterize<T: RasterTarget>(
    list: &DrawList,
    origin: GridRect,
    mapping: GridMapping,
    target: &mut T,
) -> Rasterized {
    let clip = target.bounds().intersect(&origin);
    let mut state = State {
        target,
        mapping,
        origin,
        transforms: vec![Transform2D::identity()],
        clips: vec![clip],
        opacities: vec![1.0],
        out: Rasterized::default(),
    };
    let mut scopes = Vec::new();
    for command in list.commands() {
        state.command(command, &mut scopes);
    }
    state.out
}

fn is_axis_aligned(transform: &Transform2D) -> bool {
    transform.m12.get().abs() < f32::EPSILON && transform.m21.get().abs() < f32::EPSILON
}

/// The farthest unit from the origin a coordinate maps to. A quarter of the
/// `i32` range, so an end one past it, and the width between two of them,
/// still fit an `i32` (L5-F22): an "unbounded" `f32::MAX` or `inf` rectangle
/// covers every unit a target has.
const UNIT_LIMIT: i32 = i32::MAX / 4;

/// How many rows around its centre a path fill with nothing visible scans
/// to decide whether it contains any unit centre (and so whether it keeps
/// its centre unit instead).
// ponytail: a sliver taller than this whose centres all lie beyond these
// rows also gets its centre unit; exact would need per-edge interval
// analysis.
const FALLBACK_ROWS: i32 = 4096;

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "unit coordinates are clamped to ±UNIT_LIMIT before the cast"
)]
fn floor_unit(value: f32) -> i32 {
    value.floor().clamp(-UNIT_LIMIT as f32, UNIT_LIMIT as f32) as i32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "unit coordinates are clamped to ±UNIT_LIMIT before the cast"
)]
fn ceil_unit(value: f32) -> i32 {
    value.ceil().clamp(-UNIT_LIMIT as f32, UNIT_LIMIT as f32) as i32
}

#[expect(clippy::cast_precision_loss, reason = "units are within ±UNIT_LIMIT")]
const fn center(unit: i32) -> f32 {
    unit as f32 + 0.5
}

impl<T: RasterTarget> State<'_, T> {
    fn transform(&self) -> Transform2D {
        self.transforms.last().copied().unwrap_or_else(Transform2D::identity)
    }

    fn clip(&self) -> GridRect {
        self.clips.last().copied().unwrap_or_default()
    }

    fn color(&self, color: Color) -> Color {
        let opacity = self.opacities.last().copied().unwrap_or(1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "alpha × opacity in 0..=1 stays in 0..=255"
        )]
        let alpha = (f32::from(color.alpha) * opacity).round().clamp(0.0, 255.0) as u8;
        Color::rgba(color.red, color.green, color.blue, alpha)
    }

    /// A logical point of the list, in fractional grid units.
    fn to_units(&self, x: f32, y: f32) -> (f32, f32) {
        let (x, y) = self.transform().apply(x, y);
        let (ux, uy) = self.mapping.to_units(x, y);
        #[expect(clippy::cast_precision_loss, reason = "grid origins are small integers")]
        (ux + self.origin.x as f32, uy + self.origin.y as f32)
    }

    /// The transformed bounding box of `rect`, in fractional units.
    fn bounds_of(&mut self, rect: RectF) -> (f32, f32, f32, f32) {
        if !is_axis_aligned(&self.transform()) {
            self.out.approximated_transform = true;
        }
        let corners = [
            self.to_units(rect.x.get(), rect.y.get()),
            self.to_units(rect.right(), rect.y.get()),
            self.to_units(rect.x.get(), rect.bottom()),
            self.to_units(rect.right(), rect.bottom()),
        ];
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in corners {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        (x0, y0, x1, y1)
    }

    /// The units whose centres a fractional box contains (at least the unit
    /// of its centre, when it has any area).
    fn covered(x0: f32, y0: f32, x1: f32, y1: f32) -> GridRect {
        if x1 <= x0 || y1 <= y0 {
            return GridRect::default();
        }
        let first_x = floor_unit(x0 - 0.5) + 1;
        let first_y = floor_unit(y0 - 0.5) + 1;
        let end_x = floor_unit(x1 - 0.5) + 1;
        let end_y = floor_unit(y1 - 0.5) + 1;
        let (first_x, end_x) = if end_x > first_x {
            (first_x, end_x)
        } else {
            let center = floor_unit(f32::midpoint(x0, x1));
            (center, center + 1)
        };
        let (first_y, end_y) = if end_y > first_y {
            (first_y, end_y)
        } else {
            let center = floor_unit(f32::midpoint(y0, y1));
            (center, center + 1)
        };
        GridRect::new(first_x, first_y, end_x - first_x, end_y - first_y)
    }

    fn fill_units(&mut self, units: GridRect, color: Color) {
        let visible = units.intersect(&self.clip());
        let color = self.color(color);
        for y in visible.y..visible.bottom() {
            for x in visible.x..visible.right() {
                self.target.fill(x, y, color);
            }
        }
    }

    fn emit_strokes(&mut self, strokes: BTreeMap<(i32, i32), Edges>, color: Color) {
        let clip = self.clip();
        let color = self.color(color);
        for ((x, y), edges) in strokes {
            if clip.contains(x, y) {
                self.target.stroke(x, y, edges, color);
            }
        }
    }

    fn command(&mut self, command: &DrawCommand, scopes: &mut Vec<Scope>) {
        match command {
            DrawCommand::FillRect(rect, paint) | DrawCommand::FillRoundedRect(rect, _, paint) => {
                let (x0, y0, x1, y1) = self.bounds_of(*rect);
                self.fill_units(Self::covered(x0, y0, x1, y1), paint.color);
            }
            DrawCommand::StrokeRect(rect, paint) => {
                let (x0, y0, x1, y1) = self.bounds_of(*rect);
                let units = Self::covered(x0, y0, x1, y1);
                self.outline(units, paint.color);
            }
            DrawCommand::FillEllipse(rect, paint) => {
                let (x0, y0, x1, y1) = self.bounds_of(*rect);
                self.fill_ellipse(x0, y0, x1, y1, paint.color);
            }
            DrawCommand::StrokeLine(from, to, paint) => {
                let a = self.to_units(from.x.get(), from.y.get());
                let b = self.to_units(to.x.get(), to.y.get());
                let mut strokes = BTreeMap::new();
                line(a, b, self.clip(), &mut strokes);
                self.emit_strokes(strokes, paint.color);
            }
            DrawCommand::FillPath(path, paint) => {
                let polygons = self.flatten(path);
                self.fill_polygons(&polygons, paint.color);
            }
            DrawCommand::StrokePath(path, paint) => {
                let polygons = self.flatten(path);
                let clip = self.clip();
                let mut strokes = BTreeMap::new();
                for polygon in &polygons {
                    for pair in polygon.points.windows(2) {
                        line(pair[0], pair[1], clip, &mut strokes);
                    }
                    if polygon.closed {
                        if let (Some(last), Some(first)) =
                            (polygon.points.last(), polygon.points.first())
                        {
                            line(*last, *first, clip, &mut strokes);
                        }
                    }
                }
                self.emit_strokes(strokes, paint.color);
            }
            DrawCommand::Text { origin, text, size, color } => {
                let (x, y) = self.to_units(origin.x.get(), origin.y.get());
                let (_, rows) = self.mapping.to_units(0.0, size.get());
                let clip = self.clip();
                let color = self.color(*color);
                self.target.text(floor_unit(x + 0.5), floor_unit(y + 0.5), text, rows, color, clip);
            }
            DrawCommand::Image(image, rect) => self.image(image, *rect),
            DrawCommand::PushTransform(transform) => {
                let next = transform.then(self.transform());
                self.transforms.push(next);
                scopes.push(Scope::Transform);
            }
            DrawCommand::PushClip(rect) => {
                let (x0, y0, x1, y1) = self.bounds_of(*rect);
                let units = Self::covered(x0, y0, x1, y1);
                let next = self.clip().intersect(&units);
                self.clips.push(next);
                scopes.push(Scope::Clip);
            }
            DrawCommand::PushOpacity(opacity) => {
                let next = self.opacities.last().copied().unwrap_or(1.0) * opacity.get();
                self.opacities.push(next);
                scopes.push(Scope::Opacity);
            }
            DrawCommand::Pop => match scopes.pop() {
                Some(Scope::Transform) => {
                    self.transforms.pop();
                }
                Some(Scope::Clip) => {
                    self.clips.pop();
                }
                Some(Scope::Opacity) => {
                    self.opacities.pop();
                }
                None => {}
            },
            DrawCommand::HitRegion(id, rect) => {
                let (x0, y0, x1, y1) = self.bounds_of(*rect);
                let units = Self::covered(x0, y0, x1, y1).intersect(&self.clip());
                if !units.is_empty() {
                    self.out.hit_regions.push((*id, units));
                }
            }
        }
    }

    /// Fills the units of row `y` from `first` to `end`, inside the clip.
    fn fill_run(&mut self, y: i32, first: i32, end: i32, clip: GridRect, color: Color) {
        for x in first.max(clip.x)..end.min(clip.right()) {
            self.target.fill(x, y, color);
        }
    }

    /// Only the rows and columns inside the clip are visited, so the work
    /// is what is drawn, however large the ellipse (L5-F12).
    fn fill_ellipse(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Color) {
        let bounds = Self::covered(x0, y0, x1, y1);
        if bounds.is_empty() {
            return;
        }
        let (cx, cy) = (f32::midpoint(x0, x1), f32::midpoint(y0, y1));
        let (rx, ry) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        // The units of row `y` whose centres the ellipse contains.
        let span = |y: i32| {
            let dy = (center(y) - cy) / ry;
            let reach = 1.0 - dy * dy;
            if reach < 0.0 {
                return (0, 0);
            }
            let half = rx * reach.sqrt();
            // Cut to `bounds` as in `row_runs`: a centre on the very edge is
            // in or out by rounding.
            let first = ceil_unit(cx - half - 0.5).max(bounds.x);
            (first, (floor_unit(cx + half - 0.5) + 1).min(bounds.right()))
        };
        let clip = self.clip();
        let color = self.color(color);
        let rows = bounds.intersect(&clip);
        for y in rows.y..rows.bottom() {
            let (first, end) = span(y);
            self.fill_run(y, first, end, clip, color);
        }
        // Every row's span is centred on `cx` and narrower the farther the
        // row is from `cy`, so if the row nearest the centre contains no
        // unit centre, none does — and the ellipse keeps its centre unit.
        let (first, end) = span(floor_unit(cy));
        if end <= first {
            let (x, y) = (floor_unit(cx), floor_unit(cy));
            if clip.contains(x, y) {
                self.target.fill(x, y, color);
            }
        }
    }

    #[expect(clippy::many_single_char_names, reason = "a Bézier curve's textbook names")]
    fn flatten(&mut self, path: &Path) -> Vec<Polygon> {
        const STEPS: usize = 8;
        let mut polygons: Vec<Polygon> = Vec::new();
        let mut current: Option<Polygon> = None;
        let mut at = (0.0_f32, 0.0_f32);
        let mut start = at;
        for segment in path.segments() {
            match segment {
                PathSegment::MoveTo(point) => {
                    if let Some(polygon) = current.take() {
                        polygons.push(polygon);
                    }
                    at = (point.x.get(), point.y.get());
                    start = at;
                    current =
                        Some(Polygon { points: vec![self.to_units(at.0, at.1)], closed: false });
                }
                PathSegment::LineTo(point) => {
                    at = (point.x.get(), point.y.get());
                    let unit = self.to_units(at.0, at.1);
                    current
                        .get_or_insert_with(|| Polygon { points: Vec::new(), closed: false })
                        .points
                        .push(unit);
                }
                PathSegment::QuadTo { control, to } => {
                    let (c, end) = ((control.x.get(), control.y.get()), (to.x.get(), to.y.get()));
                    for step in 1..=STEPS {
                        #[expect(clippy::cast_precision_loss, reason = "a small step count")]
                        let t = step as f32 / STEPS as f32;
                        let u = 1.0 - t;
                        let x = u * u * at.0 + 2.0 * u * t * c.0 + t * t * end.0;
                        let y = u * u * at.1 + 2.0 * u * t * c.1 + t * t * end.1;
                        let unit = self.to_units(x, y);
                        current
                            .get_or_insert_with(|| Polygon { points: Vec::new(), closed: false })
                            .points
                            .push(unit);
                    }
                    at = end;
                }
                PathSegment::CubicTo { first, second, to } => {
                    let (c1, c2, end) = (
                        (first.x.get(), first.y.get()),
                        (second.x.get(), second.y.get()),
                        (to.x.get(), to.y.get()),
                    );
                    for step in 1..=STEPS {
                        #[expect(clippy::cast_precision_loss, reason = "a small step count")]
                        let t = step as f32 / STEPS as f32;
                        let u = 1.0 - t;
                        let x = u * u * u * at.0
                            + 3.0 * u * u * t * c1.0
                            + 3.0 * u * t * t * c2.0
                            + t * t * t * end.0;
                        let y = u * u * u * at.1
                            + 3.0 * u * u * t * c1.1
                            + 3.0 * u * t * t * c2.1
                            + t * t * t * end.1;
                        let unit = self.to_units(x, y);
                        current
                            .get_or_insert_with(|| Polygon { points: Vec::new(), closed: false })
                            .points
                            .push(unit);
                    }
                    at = end;
                }
                PathSegment::Close => {
                    if let Some(mut polygon) = current.take() {
                        polygon.closed = true;
                        polygons.push(polygon);
                    }
                    at = start;
                }
            }
        }
        if let Some(polygon) = current {
            polygons.push(polygon);
        }
        polygons
    }

    fn fill_polygons(&mut self, polygons: &[Polygon], color: Color) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for point in polygons.iter().flat_map(|polygon| &polygon.points) {
            x0 = x0.min(point.0);
            y0 = y0.min(point.1);
            x1 = x1.max(point.0);
            y1 = y1.max(point.1);
        }
        let bounds = Self::covered(x0, y0, x1, y1);
        if bounds.is_empty() {
            return;
        }
        let clip = self.clip();
        let color = self.color(color);
        let mut any = false;
        let mut runs = Vec::new();
        // Only the visible rows are scanned, and each row is cut to the
        // clip, so the work is the edges times the rows drawn (L5-F12).
        let rows = bounds.intersect(&clip);
        for y in rows.y..rows.bottom() {
            row_runs(polygons, bounds, y, &mut runs);
            for &(first, end) in &runs {
                any = true;
                self.fill_run(y, first, end, clip, color);
            }
        }
        let (x, y) = (floor_unit(f32::midpoint(x0, x1)), floor_unit(f32::midpoint(y0, y1)));
        if any || !clip.contains(x, y) {
            return;
        }
        // The fallback unit is visible: it is drawn only if the shape
        // contains no unit centre at all, which needs the rows off screen.
        let top = bounds.y.max(y.saturating_sub(FALLBACK_ROWS));
        let bottom = bounds.bottom().min(y.saturating_add(FALLBACK_ROWS));
        for row in top..bottom {
            row_runs(polygons, bounds, row, &mut runs);
            if !runs.is_empty() {
                return;
            }
        }
        self.target.fill(x, y, color);
    }

    /// Strokes the outline of `rect`, corners joined, visiting only the
    /// sides' units inside the clip (L5-F13).
    fn outline(&mut self, rect: GridRect, color: Color) {
        if rect.is_empty() {
            return;
        }
        let clip = self.clip();
        let color = self.color(color);
        let (left, top, right, bottom) = (rect.x, rect.y, rect.right() - 1, rect.bottom() - 1);
        let edges = |x: i32, y: i32| {
            let mut edges = Edges::NONE;
            let (side, rim) = (x == left || x == right, y == top || y == bottom);
            if side && y > top {
                edges = edges.with(Edges::NORTH);
            }
            if side && y < bottom {
                edges = edges.with(Edges::SOUTH);
            }
            if rim && x > left {
                edges = edges.with(Edges::WEST);
            }
            if rim && x < right {
                edges = edges.with(Edges::EAST);
            }
            edges
        };
        let columns = left.max(clip.x)..(right + 1).min(clip.right());
        for y in [top, bottom].into_iter().take(if top == bottom { 1 } else { 2 }) {
            if (clip.y..clip.bottom()).contains(&y) {
                for x in columns.clone() {
                    self.target.stroke(x, y, edges(x, y), color);
                }
            }
        }
        let rows = (top + 1).max(clip.y)..bottom.min(clip.bottom());
        for x in [left, right].into_iter().take(if left == right { 1 } else { 2 }) {
            if (clip.x..clip.right()).contains(&x) {
                for y in rows.clone() {
                    self.target.stroke(x, y, edges(x, y), color);
                }
            }
        }
    }

    fn image(&mut self, image: &ImageData, rect: RectF) {
        let (x0, y0, x1, y1) = self.bounds_of(rect);
        let units = Self::covered(x0, y0, x1, y1);
        let visible = units.intersect(&self.clip());
        if image.width() == 0 || image.height() == 0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let opacity = self.opacities.last().copied().unwrap_or(1.0);
        // An image smaller than the units it covers is sampled across those
        // units, so a tiny image still shows its whole self.
        #[expect(clippy::cast_precision_loss, reason = "small grid coordinates")]
        let (sx0, sx1) = if x1 - x0 < units.width as f32 {
            (units.x as f32, units.right() as f32)
        } else {
            (x0, x1)
        };
        #[expect(clippy::cast_precision_loss, reason = "small grid coordinates")]
        let (sy0, sy1) = if y1 - y0 < units.height as f32 {
            (units.y as f32, units.bottom() as f32)
        } else {
            (y0, y1)
        };
        for y in visible.y..visible.bottom() {
            for x in visible.x..visible.right() {
                #[expect(clippy::cast_precision_loss, reason = "small grid coordinates")]
                let (fx, upper_y, lower_y) = (x as f32 + 0.5, y as f32 + 0.25, y as f32 + 0.75);
                let sample = |sy: f32| {
                    let u = ((fx - sx0) / (sx1 - sx0)).clamp(0.0, 0.999_999);
                    let v = ((sy - sy0) / (sy1 - sy0)).clamp(0.0, 0.999_999);
                    pixel(image, u, v, opacity)
                };
                self.target.image(x, y, sample(upper_y), sample(lower_y));
            }
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::many_single_char_names,
    reason = "u and v are clamped into 0..1, so the index is inside the image"
)]
fn pixel(image: &ImageData, u: f32, v: f32, opacity: f32) -> Color {
    let px = ((u * image.width() as f32) as u32).min(image.width() - 1);
    let py = ((v * image.height() as f32) as u32).min(image.height() - 1);
    let index = ((py as usize) * (image.width() as usize) + px as usize) * 4;
    let pixels = image.pixels();
    let Some(rgba) = pixels.get(index..index + 4) else { return Color::rgba(0, 0, 0, 0) };
    let (mut r, mut g, mut b, a) = (rgba[0], rgba[1], rgba[2], rgba[3]);
    if image.is_premultiplied() && a > 0 && a < 255 {
        let un = |c: u8| u8::try_from((u16::from(c) * 255 / u16::from(a)).min(255)).unwrap_or(c);
        (r, g, b) = (un(r), un(g), un(b));
    }
    let alpha = (f32::from(a) * opacity).round().clamp(0.0, 255.0) as u8;
    Color::rgba(r, g, b, alpha)
}

struct Polygon {
    points: Vec<(f32, f32)>,
    closed: bool,
}

/// The runs of units, as `(first, end)`, of row `row` whose centres have a
/// non-zero winding number with respect to every polygon, each closed
/// implicitly (a fill closes an open figure). Replaces `runs`.
///
/// A centre on an edge is in the shape left of it and above it, as in
/// [`State::covered`]: a path covers what a rectangle of its shape does.
///
/// Cut to `bounds`, what the polygons cover: where an edge that ends far away
/// crosses the row is rounded, and a unit beside the shape would be drawn or
/// not by whether a clip leaves any of `bounds` to scan.
fn row_runs(polygons: &[Polygon], bounds: GridRect, row: i32, runs: &mut Vec<(i32, i32)>) {
    runs.clear();
    let y = center(row);
    // Where each edge crosses the row, and which way it goes.
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for polygon in polygons {
        let points = &polygon.points;
        if points.len() < 3 {
            continue;
        }
        for index in 0..points.len() {
            let (a, b) = (points[index], points[(index + 1) % points.len()]);
            let direction = if a.1 < y && y <= b.1 {
                1
            } else if b.1 < y && y <= a.1 {
                -1
            } else {
                continue;
            };
            crossings.push((a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1), direction));
        }
    }
    // A point's winding number is the sum of the directions of the
    // crossings right of it; walk them from the right.
    crossings.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let mut winding = 0;
    for pair in crossings.windows(2) {
        winding += pair[0].1;
        // Centres in (left, right] see exactly the crossings walked so far.
        let (right, left) = (pair[0].0, pair[1].0);
        if winding != 0 {
            let (first, end) = (floor_unit(left - 0.5) + 1, floor_unit(right - 0.5) + 1);
            match runs.last_mut() {
                Some(last) if last.0 <= end => last.0 = first.min(last.0),
                _ if end > first => runs.push((first, end)),
                _ => {}
            }
        }
    }
    runs.retain_mut(|(first, end)| {
        (*first, *end) = ((*first).max(bounds.x), (*end).min(bounds.right()));
        end > first
    });
}

/// The edges a one-unit step from one unit to the next leaves by and
/// arrives by. A diagonal step continues along the axis that leads.
fn step(from: (i32, i32), to: (i32, i32)) -> (Edges, Edges) {
    let (dx, dy) = (i64::from(to.0) - i64::from(from.0), i64::from(to.1) - i64::from(from.1));
    if dx.abs() >= dy.abs() {
        if dx > 0 { (Edges::EAST, Edges::WEST) } else { (Edges::WEST, Edges::EAST) }
    } else if dy > 0 {
        (Edges::SOUTH, Edges::NORTH)
    } else {
        (Edges::NORTH, Edges::SOUTH)
    }
}

/// A one-unit line between two fractional unit points, adding to `strokes`
/// only the units inside `clip`. Unit `k` of the line is the endpoint plus
/// `k / steps` of the way, rounded, so which units it covers does not
/// depend on the clip, and only the steps whose major coordinate is inside
/// the clip are visited (L5-F13): a line of any length costs what is drawn.
/// A line of zero length draws nothing, as a fill of zero area does.
fn line(
    from: (f32, f32),
    to: (f32, f32),
    clip: GridRect,
    strokes: &mut BTreeMap<(i32, i32), Edges>,
) {
    if from == to || clip.is_empty() {
        return;
    }
    let (x0, y0) = (i64::from(floor_unit(from.0)), i64::from(floor_unit(from.1)));
    let (dx, dy) = (i64::from(floor_unit(to.0)) - x0, i64::from(floor_unit(to.1)) - y0);
    let steps = dx.abs().max(dy.abs());
    let at = |k: i64| -> (i32, i32) {
        if steps == 0 {
            return (clamp_unit(x0), clamp_unit(y0));
        }
        (clamp_unit(x0 + round_div(dx * k, steps)), clamp_unit(y0 + round_div(dy * k, steps)))
    };
    // The steps whose major coordinate lies inside the clip.
    let (start, delta, low, high) = if dx.abs() >= dy.abs() {
        (x0, dx, i64::from(clip.x), i64::from(clip.right()) - 1)
    } else {
        (y0, dy, i64::from(clip.y), i64::from(clip.bottom()) - 1)
    };
    let (first, last) =
        if delta >= 0 { (low - start, high - start) } else { (start - high, start - low) };
    for k in first.max(0)..=last.min(steps) {
        let unit = at(k);
        if !clip.contains(unit.0, unit.1) {
            continue;
        }
        let mut edges = Edges::NONE;
        if k > 0 {
            edges = edges.with(step(unit, at(k - 1)).0);
        }
        if k < steps {
            edges = edges.with(step(unit, at(k + 1)).0);
        }
        let entry = strokes.entry(unit).or_default();
        *entry = entry.with(edges);
    }
}

fn clamp_unit(value: i64) -> i32 {
    i32::try_from(value.clamp(i64::from(-UNIT_LIMIT), i64::from(UNIT_LIMIT))).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use rustnative_core::{Paint, Vec2};

    use super::*;

    #[derive(Default)]
    struct Recorder {
        fills: Vec<(i32, i32, Color)>,
        strokes: BTreeMap<(i32, i32), Edges>,
        texts: Vec<(i32, i32, String)>,
        images: Vec<(i32, i32, Color, Color)>,
    }

    impl RasterTarget for Recorder {
        fn bounds(&self) -> GridRect {
            GridRect::new(0, 0, 20, 10)
        }
        fn fill(&mut self, x: i32, y: i32, color: Color) {
            self.fills.push((x, y, color));
        }
        fn stroke(&mut self, x: i32, y: i32, edges: Edges, _: Color) {
            self.strokes.insert((x, y), edges);
        }
        fn text(&mut self, x: i32, y: i32, text: &str, _: f32, _: Color, _: GridRect) {
            self.texts.push((x, y, text.to_owned()));
        }
        fn image(&mut self, x: i32, y: i32, upper: Color, lower: Color) {
            self.images.push((x, y, upper, lower));
        }
    }

    const RED: Color = Color::rgb(255, 0, 0);
    const CELL: GridMapping = GridMapping::new(8, 16);

    fn run(list: &DrawList) -> (Recorder, Rasterized) {
        let mut recorder = Recorder::default();
        let out = rasterize(list, GridRect::new(0, 0, 20, 10), CELL, &mut recorder);
        (recorder, out)
    }

    #[test]
    fn a_tiny_fill_still_covers_a_unit() {
        let (cells, _) =
            run(&DrawList::new().fill_rect(RectF::new(1.0, 1.0, 2.0, 2.0), Paint::color(RED)));
        assert_eq!(cells.fills.len(), 1);
        assert_eq!((cells.fills[0].0, cells.fills[0].1), (0, 0));
    }

    #[test]
    fn a_stroked_rectangle_has_joined_corners() {
        let (cells, _) =
            run(&DrawList::new().stroke_rect(RectF::new(0.0, 0.0, 32.0, 48.0), Paint::color(RED)));
        assert_eq!(cells.strokes[&(0, 0)], Edges::EAST.with(Edges::SOUTH));
        assert_eq!(cells.strokes[&(3, 0)], Edges::WEST.with(Edges::SOUTH));
        assert_eq!(cells.strokes[&(3, 2)], Edges::WEST.with(Edges::NORTH));
        assert_eq!(cells.strokes[&(1, 0)], Edges::EAST.with(Edges::WEST));
        assert_eq!(cells.strokes[&(0, 1)], Edges::NORTH.with(Edges::SOUTH));
        assert!(!cells.strokes.contains_key(&(1, 1)), "an outline is hollow");
    }

    #[test]
    fn a_horizontal_line_connects_its_units() {
        let list = DrawList::new().stroke_line(
            Vec2::new(4.0, 8.0),
            Vec2::new(36.0, 8.0),
            Paint::color(RED),
        );
        let (cells, _) = run(&list);
        let keys: Vec<_> = cells.strokes.keys().copied().collect();
        assert_eq!(keys, [(0, 0), (1, 0), (2, 0), (3, 0), (4, 0)]);
        assert_eq!(cells.strokes[&(2, 0)], Edges::EAST.with(Edges::WEST));
    }

    #[test]
    fn clips_transforms_and_opacity_apply_and_pop() {
        let list = DrawList::new()
            .push_clip(RectF::new(0.0, 0.0, 16.0, 16.0))
            .push_opacity(0.5)
            .fill_rect(RectF::new(0.0, 0.0, 160.0, 16.0), Paint::color(RED))
            .pop()
            .pop()
            .push_transform(Transform2D::translation(80.0, 32.0))
            .fill_rect(RectF::new(0.0, 0.0, 8.0, 16.0), Paint::color(RED))
            .pop();
        let (cells, out) = run(&list);
        assert_eq!(cells.fills.len(), 3);
        assert_eq!(cells.fills[0].2.alpha, 128);
        assert_eq!((cells.fills[2].0, cells.fills[2].1), (10, 2));
        assert_eq!(cells.fills[2].2.alpha, 255, "the opacity was popped");
        assert!(!out.approximated_transform);
    }

    #[test]
    fn a_rotation_is_approximated_and_said_so() {
        let list = DrawList::new()
            .push_transform(Transform2D::rotation(0.5))
            .fill_rect(RectF::new(0.0, 0.0, 16.0, 16.0), Paint::color(RED))
            .pop();
        let (_, out) = run(&list);
        assert!(out.approximated_transform);
    }

    #[test]
    fn ellipses_and_paths_fill_what_they_contain() {
        let (cells, _) =
            run(&DrawList::new().fill_ellipse(RectF::new(0.0, 0.0, 80.0, 80.0), Paint::color(RED)));
        let units: Vec<_> = cells.fills.iter().map(|f| (f.0, f.1)).collect();
        assert!(units.contains(&(5, 2)), "the centre");
        assert!(!units.contains(&(0, 0)), "not the corner");
        let triangle = Path::new().move_to(0.0, 0.0).line_to(80.0, 0.0).line_to(0.0, 80.0).close();
        let (cells, _) = run(&DrawList::new().fill_path(triangle, Paint::color(RED)));
        let units: Vec<_> = cells.fills.iter().map(|f| (f.0, f.1)).collect();
        assert!(units.contains(&(0, 0)));
        assert!(!units.contains(&(9, 4)));
        // What is drawn after a closed figure starts where that one did.
        let on = Path::new().line_to(8.0, 0.0).line_to(0.0, 8.0).close();
        let on = on.line_to(80.0, 0.0).line_to(80.0, 80.0);
        let (cells, _) = run(&DrawList::new().fill_path(on, Paint::color(RED)));
        assert!(cells.fills.iter().any(|f| (f.0, f.1) == (8, 1)), "{:?}", cells.fills);
    }

    #[test]
    fn text_and_images_land_where_they_are_drawn() {
        let image = ImageData::rgba(1, 2, vec![255, 0, 0, 255, 0, 0, 255, 255], false).unwrap();
        let list = DrawList::new()
            .text(Vec2::new(16.0, 16.0), "hi", 16.0, RED)
            .image(image, RectF::new(0.0, 0.0, 8.0, 16.0));
        let (cells, _) = run(&list);
        assert_eq!(cells.texts, [(2, 1, "hi".to_owned())]);
        assert_eq!(cells.images.len(), 1);
        assert_eq!(cells.images[0].2, Color::rgb(255, 0, 0));
        assert_eq!(cells.images[0].3, Color::rgb(0, 0, 255));
    }

    #[test]
    fn hit_regions_come_back_in_units() {
        let list = DrawList::new()
            .hit_region(1, RectF::new(0.0, 0.0, 80.0, 32.0))
            .hit_region(2, RectF::new(8.0, 0.0, 8.0, 16.0));
        let (_, out) = run(&list);
        assert_eq!(out.hit(1, 0), Some(2));
        assert_eq!(out.hit(5, 1), Some(1));
        assert_eq!(out.hit(15, 9), None);
    }

    /// An 80×24 terminal: what a TUI canvas rasterizes onto.
    struct Terminal(usize);

    impl RasterTarget for Terminal {
        fn bounds(&self) -> GridRect {
            GridRect::new(0, 0, 80, 24)
        }
        fn fill(&mut self, _: i32, _: i32, _: Color) {
            self.0 += 1;
        }
        fn text(&mut self, _: i32, _: i32, _: &str, _: f32, _: Color, _: GridRect) {}
    }

    /// The fastest of five runs of `list` on an 80×24 terminal, and how
    /// many units the last one drew.
    fn timed(list: &DrawList) -> (std::time::Duration, usize) {
        let mut best = std::time::Duration::MAX;
        let mut drawn = 0;
        for _ in 0..5 {
            let mut terminal = Terminal(0);
            let started = std::time::Instant::now();
            rasterize(list, GridRect::new(0, 0, 80, 24), CELL, &mut terminal);
            best = best.min(started.elapsed());
            drawn = terminal.0;
        }
        (best, drawn)
    }

    /// Shapes `size` pixels large, and how many units of the terminal each
    /// draws: the same for every size from 10⁴ on.
    fn large_shapes(size: f32) -> [(&'static str, DrawList, usize); 11] {
        let red = Paint::color(RED);
        let off_screen = RectF::new(-size / 2.0, 1000.0, size, size);
        let covering = RectF::new(-size / 2.0, -size / 2.0, size, size);
        let triangle =
            Path::new().move_to(-size, -size).line_to(size, -size).line_to(0.0, size).close();
        let image = ImageData::rgba(1, 1, vec![255, 0, 0, 255], false).unwrap();
        let clipped = |clip| DrawList::new().push_clip(clip).fill_rect(covering, red).pop();
        [
            ("an off-screen image", DrawList::new().image(image.clone(), off_screen), 0),
            ("a covering image", DrawList::new().image(image, covering), 80 * 24),
            (
                "a covering rounded rectangle",
                DrawList::new().fill_rounded_rect(covering, 8.0, red),
                80 * 24,
            ),
            ("a fill in an off-screen clip", clipped(off_screen), 0),
            ("a fill in a covering clip", clipped(covering), 80 * 24),
            ("an off-screen ellipse", DrawList::new().fill_ellipse(off_screen, red), 0),
            ("a covering ellipse", DrawList::new().fill_ellipse(covering, red), 80 * 24),
            ("a covering path", DrawList::new().fill_path(triangle.clone(), red), 80 * 24),
            ("a stroked path", DrawList::new().stroke_path(triangle, red), 0),
            ("a stroked rectangle", DrawList::new().stroke_rect(covering, red), 0),
            (
                "a long line",
                DrawList::new().stroke_line(Vec2::new(-size, 8.0), Vec2::new(size, 8.0), red),
                80,
            ),
        ]
    }

    // L5-F12, L5-F13: the work is the units drawn, not the shape's size. A
    // shape 10⁵ times as large is held to what the small ones cost in the same
    // run, not to a time: a clock measures the machine's load too.
    #[test]
    fn a_huge_shape_costs_what_it_draws() {
        let time = |size: f32| {
            large_shapes(size).map(|(name, list, expected)| {
                let (took, drawn) = timed(&list);
                assert_eq!(drawn, expected, "{name} of {size} pixels");
                (name, took)
            })
        };
        let small = time(1e4).into_iter().map(|(_, took)| took).max().unwrap();
        for (name, took) in time(1e9) {
            assert!(took < small * 20, "{name} took {took:?}, a small shape at most {small:?}");
        }
    }

    // L5-F13: the visible part of a line is drawn however long the line is.
    #[test]
    fn a_line_longer_than_any_step_limit_is_drawn_where_visible() {
        let list = DrawList::new().stroke_line(
            Vec2::new(-1e9, 8.0),
            Vec2::new(1e9, 8.0),
            Paint::color(RED),
        );
        let (cells, _) = run(&list);
        let keys: Vec<_> = cells.strokes.keys().copied().collect();
        assert_eq!(keys, (0..20).map(|x| (x, 0)).collect::<Vec<_>>());
        assert!(cells.strokes.values().all(|edges| *edges == Edges::EAST.with(Edges::WEST)));
    }

    // L5-F22: "unbounded" widths draw everything they cover.
    #[test]
    fn a_rectangle_wider_than_the_unit_range_is_drawn() {
        let red = Paint::color(RED);
        for width in [1e12, f32::MAX, f32::INFINITY] {
            let (cells, _) =
                run(&DrawList::new().fill_rect(RectF::new(0.0, 0.0, width, 16.0), red));
            assert_eq!(cells.fills.len(), 20, "fill_rect width {width}");
            let across = RectF::new(0.0, 0.0, width, 16.0);
            let (cells, out) =
                run(&DrawList::new().fill_rounded_rect(across, 4.0, red).hit_region(7, across));
            assert_eq!(cells.fills.len(), 20, "fill_rounded_rect width {width}");
            let all = GridRect::new(0, 0, 20, 1);
            assert_eq!(out.hit_regions, [(7, all)], "hit_region width {width}");
            let list = DrawList::new()
                .push_clip(RectF::new(0.0, 0.0, width, width))
                .fill_rect(RectF::new(0.0, 0.0, 16.0, 16.0), red)
                .pop();
            let (cells, _) = run(&list);
            assert_eq!(cells.fills.len(), 2, "a 16×16 fill inside a {width} clip");
            let (cells, _) =
                run(&DrawList::new().stroke_rect(RectF::new(0.0, 0.0, width, 32.0), red));
            assert_eq!(cells.strokes.len(), 40, "stroke_rect width {width}");
        }
    }

    // L5-F15: scale 0 leaves nothing to draw.
    #[test]
    fn a_zero_scale_draws_nothing() {
        let red = Paint::color(RED);
        let rect = RectF::new(8.0, 8.0, 32.0, 32.0);
        let triangle = Path::new().move_to(0.0, 0.0).line_to(40.0, 0.0).line_to(0.0, 40.0).close();
        let list = DrawList::new()
            .push_transform(Transform2D::scale(0.0, 0.0))
            .fill_rect(rect, red)
            .fill_ellipse(rect, red)
            .stroke_rect(rect, red)
            .stroke_line(Vec2::new(0.0, 0.0), Vec2::new(40.0, 40.0), red)
            .fill_path(triangle.clone(), red)
            .stroke_path(triangle, red)
            .pop();
        let (cells, _) = run(&list);
        assert!(cells.fills.is_empty(), "{:?}", cells.fills);
        assert!(cells.strokes.is_empty(), "{:?}", cells.strokes);
    }

    #[test]
    fn nothing_escapes_the_canvas() {
        let mut recorder = Recorder::default();
        let list = DrawList::new()
            .fill_rect(RectF::new(-100.0, -100.0, 1000.0, 1000.0), Paint::color(RED));
        rasterize(&list, GridRect::new(2, 2, 3, 2), CELL, &mut recorder);
        assert_eq!(recorder.fills.len(), 6);
        assert!(recorder.fills.iter().all(|(x, y, _)| (2..5).contains(x) && (2..4).contains(y)));
    }
}
