//! The damage oracle (plan Task 4.1): a drawn host repaints only what
//! changed, so repainting just the damaged units of the previous frame
//! must leave exactly the grid a full repaint of the new frame leaves.
//!
//! Each frame, the units the new list draws differently are recorded in a
//! [`Region`] one by one (in random order, so it coalesces and merges as a
//! host's damage would), then every damaged rectangle is cleared and the
//! new list rasterized again with the target confined to that rectangle.
//! That holds only if rasterizing under a smaller clip draws exactly the
//! full raster's units inside it — which every shape's clip-first walk
//! must keep — and if the region never drops a damaged unit.
//!
//! A unit remembers everything drawn on it, in order: what a host makes of
//! it — blended by its alpha, a glyph over a colour — follows from that, so
//! two frames that agree here look the same on every host.

#![allow(
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use proptest::prelude::*;
use rustnative_core::{Color, DrawList, ImageData, Paint, Path, RectF, Transform2D, Vec2};
use rustnative_drawlist::{Edges, GridMapping, GridRect, RasterTarget, Region, rasterize};

const WIDTH: i32 = 20;
const HEIGHT: i32 = 10;
const CELL: GridMapping = GridMapping::new(8, 16);
const CANVAS: GridRect = GridRect::new(0, 0, WIDTH, HEIGHT);

/// One thing drawn on a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Fill(Color),
    Stroke(u8, Color),
    /// This character of a text, and which of its rows, of how many.
    Glyph(char, i32, u32, Color),
    /// The samples of an image's upper and lower half.
    Image(Color, Color),
}

/// What was drawn on a unit since it was cleared.
type Cell = Vec<Mark>;

/// A grid whose drawable bounds can be narrowed to one damaged rectangle.
#[derive(Clone, PartialEq, Eq)]
struct Grid {
    cells: Vec<Cell>,
    bounds: GridRect,
}

impl std::fmt::Debug for Grid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for y in 0..HEIGHT {
            let row: String = (0..WIDTH)
                .map(|x| match self.cells[index(x, y)].last() {
                    None => '.',
                    Some(Mark::Fill(_)) => '#',
                    Some(Mark::Stroke(..)) => '+',
                    Some(Mark::Glyph(glyph, ..)) => *glyph,
                    Some(Mark::Image(..)) => '%',
                })
                .collect();
            writeln!(f, "{row}")?;
        }
        Ok(())
    }
}

fn index(x: i32, y: i32) -> usize {
    usize::try_from(y * WIDTH + x).unwrap_or(usize::MAX)
}

impl Grid {
    fn new() -> Self {
        Self { cells: vec![Cell::new(); index(WIDTH - 1, HEIGHT - 1) + 1], bounds: CANVAS }
    }

    fn draw(&mut self, x: i32, y: i32, mark: Mark) {
        assert!(self.bounds.contains(x, y), "({x}, {y}) drawn outside {:?}", self.bounds);
        self.cells[index(x, y)].push(mark);
    }
}

impl RasterTarget for Grid {
    fn bounds(&self) -> GridRect {
        self.bounds
    }
    fn fill(&mut self, x: i32, y: i32, color: Color) {
        self.draw(x, y, Mark::Fill(color));
    }
    fn stroke(&mut self, x: i32, y: i32, edges: Edges, color: Color) {
        self.draw(x, y, Mark::Stroke(edges.bits(), color));
    }
    /// One unit to a character, and as many rows as it is tall.
    fn text(&mut self, x: i32, y: i32, text: &str, rows: f32, color: Color, clip: GridRect) {
        assert_eq!(clip.intersect(&self.bounds), clip, "a clip beyond what may be drawn");
        let tall = (0..HEIGHT).take_while(|row| f64::from(*row) < f64::from(rows).max(1.0));
        for row in tall {
            for (x, glyph) in (x..).zip(text.chars()) {
                if clip.contains(x, y + row) {
                    self.draw(x, y + row, Mark::Glyph(glyph, row, rows.to_bits(), color));
                }
            }
        }
    }
    fn image(&mut self, x: i32, y: i32, upper: Color, lower: Color) {
        self.draw(x, y, Mark::Image(upper, lower));
    }
}

fn full(list: &DrawList) -> Grid {
    let mut grid = Grid::new();
    rasterize(list, CANVAS, CELL, &mut grid);
    grid
}

#[derive(Debug, Clone)]
enum Op {
    FillRect(RectF, u8),
    Ellipse(RectF, u8),
    StrokeRect(RectF, u8),
    Line(Vec2, Vec2, u8),
    Triangle(Vec2, Vec2, Vec2, u8),
    Text(Vec2, String, f32, u8),
    Image(ImageData, RectF),
    Clip(RectF),
    Opacity(f32),
    Translate(f32, f32),
    Scale(f32, f32),
    Pop,
}

fn coordinate() -> impl Strategy<Value = f32> {
    prop_oneof![8 => -80.0_f32..240.0, 1 => -1e7_f32..1e7]
}

fn rect() -> impl Strategy<Value = RectF> {
    (coordinate(), coordinate(), 0.0_f32..200.0, 0.0_f32..200.0)
        .prop_map(|(x, y, w, h)| RectF::new(x, y, w, h))
}

fn point() -> impl Strategy<Value = Vec2> {
    (coordinate(), coordinate()).prop_map(|(x, y)| Vec2::new(x, y))
}

/// Up to 4 by 4 pixels, each with an alpha of its own.
fn image() -> impl Strategy<Value = ImageData> {
    (1_u32..5, 1_u32..5, any::<bool>()).prop_flat_map(|(width, height, premultiplied)| {
        let bytes = usize::try_from(width * height * 4).unwrap_or(0);
        prop::collection::vec(any::<u8>(), bytes).prop_map(move |pixels| {
            ImageData::rgba(width, height, pixels, premultiplied).expect("as many bytes as pixels")
        })
    })
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::FillRect(r, c)),
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::Ellipse(r, c)),
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::StrokeRect(r, c)),
        (point(), point(), any::<u8>()).prop_map(|(a, b, c)| Op::Line(a, b, c)),
        (point(), point(), point(), any::<u8>()).prop_map(|(a, b, d, c)| Op::Triangle(a, b, d, c)),
        (point(), "[a-c é界]{0,12}", 0.0_f32..60.0, any::<u8>())
            .prop_map(|(at, text, size, c)| Op::Text(at, text, size, c)),
        (image(), rect()).prop_map(|(image, r)| Op::Image(image, r)),
        rect().prop_map(Op::Clip),
        (0.0_f32..=1.0).prop_map(Op::Opacity),
        (-40.0_f32..40.0, -40.0_f32..40.0).prop_map(|(x, y)| Op::Translate(x, y)),
        (0.0_f32..3.0, 0.0_f32..3.0).prop_map(|(x, y)| Op::Scale(x, y)),
        Just(Op::Pop),
    ]
}

fn list(ops: &[Op]) -> DrawList {
    let paint = |c: u8| Paint::color(Color::rgb(c, 0, 0));
    ops.iter().fold(DrawList::new(), |list, op| match op {
        Op::FillRect(r, c) => list.fill_rect(*r, paint(*c)),
        Op::Ellipse(r, c) => list.fill_ellipse(*r, paint(*c)),
        Op::StrokeRect(r, c) => list.stroke_rect(*r, paint(*c)),
        Op::Line(a, b, c) => list.stroke_line(*a, *b, paint(*c)),
        Op::Triangle(a, b, d, c) => list.fill_path(
            Path::new()
                .move_to(a.x.get(), a.y.get())
                .line_to(b.x.get(), b.y.get())
                .line_to(d.x.get(), d.y.get())
                .close(),
            paint(*c),
        ),
        Op::Text(at, text, size, c) => list.text(*at, text, *size, paint(*c).color),
        Op::Image(image, r) => list.image(image.clone(), *r),
        Op::Clip(r) => list.push_clip(*r),
        Op::Opacity(opacity) => list.push_opacity(*opacity),
        Op::Translate(x, y) => list.push_transform(Transform2D::translation(*x, *y)),
        Op::Scale(x, y) => list.push_transform(Transform2D::scale(*x, *y)),
        Op::Pop => list.pop(),
    })
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        #[test]
        fn repainting_the_damage_equals_repainting_everything(
            frames in prop::collection::vec(prop::collection::vec(op(), 0..8), 1..6),
            order in any::<u64>(),
        ) {
            let mut shown = Grid::new();
            for ops in &frames {
                let next = list(ops);
                let expected = full(&next);
                let mut changed: Vec<(i32, i32)> = (0..HEIGHT)
                    .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
                    .filter(|&(x, y)| shown.cells[index(x, y)] != expected.cells[index(x, y)])
                    .collect();
                // A host learns of damage in no particular order.
                let len = changed.len();
                for i in 0..len {
                    let j = usize::try_from(order.rotate_left(u32::try_from(i % 64).unwrap_or(0)))
                        .unwrap_or(0) % len;
                    changed.swap(i, j);
                }
                let mut damage = Region::new();
                for (x, y) in changed {
                    damage.add(GridRect::new(x, y, 1, 1));
                }
                for rect in damage.take().rects() {
                    for y in rect.y..rect.bottom() {
                        for x in rect.x..rect.right() {
                            shown.cells[index(x, y)].clear();
                        }
                    }
                    shown.bounds = *rect;
                    rasterize(&next, CANVAS, CELL, &mut shown);
                    shown.bounds = CANVAS;
                }
                prop_assert_eq!(&shown, &expected, "frame {:?}", ops);
            }
        }
    }
}

/// The case random lists rarely reach: damage that holds a path's fallback
/// unit (the centre of its bounds) but none of the units it covers. The
/// shape covers units elsewhere, so the fallback must not be drawn there.
#[test]
fn damage_over_a_paths_uncovered_centre_draws_nothing() {
    let triangle = Path::new().move_to(0.0, 0.0).line_to(160.0, 0.0).line_to(0.0, 160.0).close();
    let next = DrawList::new().fill_path(triangle, Paint::color(Color::rgb(9, 0, 0)));
    let expected = full(&next);
    assert_eq!(expected.cells[index(10, 5)], [], "the centre unit is not covered");
    let mut shown = Grid::new();
    shown.bounds = GridRect::new(10, 5, 1, 1);
    rasterize(&next, CANVAS, CELL, &mut shown);
    assert_eq!(shown.cells[index(10, 5)], []);
}

/// Every unit of `list` repainted alone is as a full repaint leaves it.
fn is_the_same_under_every_clip(list: &DrawList) {
    let expected = full(list);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let mut unit = Grid::new();
            unit.bounds = GridRect::new(x, y, 1, 1);
            rasterize(list, CANVAS, CELL, &mut unit);
            assert_eq!(unit.cells[index(x, y)], expected.cells[index(x, y)], "({x}, {y})");
        }
    }
}

/// Found by the property: where the edge from the far corner crosses row 5 is
/// rounded to the left of the shape, and unit (1, 5) was drawn by a full
/// repaint and not by one of that unit alone.
#[test]
fn a_path_with_a_far_corner_covers_the_same_units_under_every_clip() {
    let triangle = Path::new()
        .move_to(12.058_594, 87.968_75)
        .line_to(19.583_181, 229.687_97)
        .line_to(1_604_368.0, 1_604_272.0)
        .close();
    let paint = Paint::color(Color::rgb(9, 0, 0));
    is_the_same_under_every_clip(&DrawList::new().fill_path(triangle, paint));
}

/// The same of an ellipse: the centre of unit (0, 1) is on its very edge.
#[test]
fn an_ellipse_covers_the_same_units_under_every_clip() {
    let paint = Paint::color(Color::rgb(9, 0, 0));
    let ellipse = RectF::new(4.0, 0.0, 8.0, 48.0);
    is_the_same_under_every_clip(&DrawList::new().fill_ellipse(ellipse, paint));
}

/// Which units `list` draws on.
fn drawn(list: &DrawList) -> Vec<bool> {
    full(list).cells.iter().map(|cell| !cell.is_empty()).collect()
}

/// Found in review: a centre on an edge was in the path right of it and in
/// the rectangle left of it, so a path that began on one lost a column. Every
/// rectangle of at least a unit whose edges are on or between centres.
#[test]
fn a_rectangle_as_a_path_covers_the_units_the_rectangle_does() {
    let paint = Paint::color(Color::rgb(9, 0, 0));
    let sides = |unit: u8| {
        (0..6_u8).flat_map(move |start| {
            (4..12_u8).map(move |long| {
                let quarter = f32::from(unit) / 4.0;
                (f32::from(start) * quarter, f32::from(long) * quarter)
            })
        })
    };
    for (x, width) in sides(8) {
        for (y, height) in sides(16) {
            let (right, bottom) = (x + width, y + height);
            let mut corners = [(x, y), (right, y), (right, bottom), (x, bottom)];
            let rect = drawn(&DrawList::new().fill_rect(RectF::new(x, y, width, height), paint));
            for _ in 0..2 {
                let [a, b, c, d] = corners;
                let path = Path::new().move_to(a.0, a.1).line_to(b.0, b.1).line_to(c.0, c.1);
                let path = path.line_to(d.0, d.1).close();
                let path = drawn(&DrawList::new().fill_path(path, paint));
                assert!(path == rect, "x {x}..{right}, y {y}..{bottom}");
                corners.reverse();
            }
        }
    }
}
