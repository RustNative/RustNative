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

use proptest::prelude::*;
use rustnative_core::{Color, DrawList, Paint, Path, RectF, Transform2D, Vec2};
use rustnative_drawlist::{Edges, GridMapping, GridRect, RasterTarget, Region, rasterize};

const WIDTH: i32 = 20;
const HEIGHT: i32 = 10;
const CELL: GridMapping = GridMapping::new(8, 16);
const CANVAS: GridRect = GridRect::new(0, 0, WIDTH, HEIGHT);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cell {
    Empty,
    Fill(Color),
    Stroke(u8, Color),
}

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
                .map(|x| match self.cells[index(x, y)] {
                    Cell::Empty => '.',
                    Cell::Fill(_) => '#',
                    Cell::Stroke(..) => '+',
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
        Self { cells: vec![Cell::Empty; index(WIDTH - 1, HEIGHT - 1) + 1], bounds: CANVAS }
    }

    fn set(&mut self, x: i32, y: i32, cell: Cell) {
        assert!(self.bounds.contains(x, y), "({x}, {y}) drawn outside {:?}", self.bounds);
        self.cells[index(x, y)] = cell;
    }
}

impl RasterTarget for Grid {
    fn bounds(&self) -> GridRect {
        self.bounds
    }
    fn fill(&mut self, x: i32, y: i32, color: Color) {
        self.set(x, y, Cell::Fill(color));
    }
    fn stroke(&mut self, x: i32, y: i32, edges: Edges, color: Color) {
        self.set(x, y, Cell::Stroke(edges.bits(), color));
    }
    fn text(&mut self, _: i32, _: i32, _: &str, _: f32, _: Color, _: GridRect) {}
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
    Clip(RectF),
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

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::FillRect(r, c)),
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::Ellipse(r, c)),
        (rect(), any::<u8>()).prop_map(|(r, c)| Op::StrokeRect(r, c)),
        (point(), point(), any::<u8>()).prop_map(|(a, b, c)| Op::Line(a, b, c)),
        (point(), point(), point(), any::<u8>()).prop_map(|(a, b, d, c)| Op::Triangle(a, b, d, c)),
        rect().prop_map(Op::Clip),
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
        Op::Clip(r) => list.push_clip(*r),
        Op::Translate(x, y) => list.push_transform(Transform2D::translation(*x, *y)),
        Op::Scale(x, y) => list.push_transform(Transform2D::scale(*x, *y)),
        Op::Pop => list.pop(),
    })
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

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
                            shown.cells[index(x, y)] = Cell::Empty;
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
    assert_eq!(expected.cells[index(10, 5)], Cell::Empty, "the centre unit is not covered");
    let mut shown = Grid::new();
    shown.bounds = GridRect::new(10, 5, 1, 1);
    rasterize(&next, CANVAS, CELL, &mut shown);
    assert_eq!(shown.cells[index(10, 5)], Cell::Empty);
}
