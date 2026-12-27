//! Grids (`PLAN.md` Milestone 48, `C18-1`): children land in their tracks,
//! fractions share the leftover width, spans cover their tracks and gaps,
//! and unplaced children flow into the next free cell.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::{
    Alignment, EdgeInsets, GridPlacement, GridStyle, LayoutEngine, LayoutStyle, Node, NodeId,
    RowStyle, Size, SizeMode, Track, TreeSnapshot,
};

#[test]
fn children_fill_their_cells() {
    let tree = Node::grid(
        "form",
        GridStyle::new([Track::Fixed(120), Track::Fraction(1), Track::Fraction(3)])
            .rows([Track::Fixed(30), Track::Fixed(40)])
            .gap(8),
        LayoutStyle::new(),
        [
            Node::label("a", "A"),
            Node::label("b", "B"),
            Node::label("c", "C"),
            Node::label_with_layout(
                "wide",
                "Wide",
                LayoutStyle::new().grid(GridPlacement::at(1, 1).span(1, 2)),
            ),
            Node::label("flowed", "Flowed"),
        ],
    );
    let snapshot = TreeSnapshot::from_node(&tree).unwrap();
    let rects = LayoutEngine::new().layout(&snapshot, Size::new(400, 300));
    let rect = |key: &str| *rects.get(&NodeId::from_key(key)).expect(key);

    let (a, b, c) = (rect("a"), rect("b"), rect("c"));
    assert_eq!((a.x, a.y, a.width, a.height), (0, 0, 120, 30));
    // 400 - 120 - 2 gaps of 8 = 264, shared 1:3.
    assert_eq!((b.x, b.width), (128, 66));
    assert_eq!((c.x, c.width), (202, 198));

    let wide = rect("wide");
    assert_eq!((wide.x, wide.y, wide.width, wide.height), (128, 38, 66 + 8 + 198, 40));
    let flowed = rect("flowed");
    assert_eq!((flowed.x, flowed.y), (0, 38), "the first free cell is row 1, column 0");
}

/// Where each child of `style`'s grid lies in it, and the grid's own size
/// last, where nothing around it says how large it is. `children`: placement,
/// width, height, and margin.
fn natural(style: GridStyle, children: &[(GridPlacement, u32, u32, i32)]) -> Vec<[i32; 4]> {
    let items = children.iter().enumerate().map(|(index, (placement, width, height, margin))| {
        let layout = LayoutStyle::new()
            .width(SizeMode::Fixed(*width))
            .height(SizeMode::Fixed(*height))
            .margin(EdgeInsets::all(*margin))
            .grid(*placement);
        Node::label_with_layout(format!("{index}"), "x", layout)
    });
    let grid = Node::grid("grid", style, LayoutStyle::new().width(SizeMode::Auto), items);
    let start = RowStyle::new().align_items(Alignment::Start);
    let tree = Node::row_with_layout("root", [grid], LayoutStyle::new(), start);
    let snapshot = TreeSnapshot::from_node(&tree).unwrap();
    let rects = LayoutEngine::new().layout(&snapshot, Size::new(1000, 1000));
    let grid = rects[&NodeId::from_key("grid")];
    let mut found = (0..children.len())
        .map(|index| rects[&NodeId::from_key(&format!("{index}"))])
        .map(|rect| [rect.x, rect.y, rect.width, rect.height])
        .collect::<Vec<_>>();
    found.push([0, 0, grid.width, grid.height]);
    found
}

// A grid that measures itself was as wide as the sum of what is in its
// fractions, and then shared that sum by their shares, which cut a child in
// one of them. The answers are Edge 159's for the same grids.
#[test]
fn a_grid_as_wide_as_it_asks_to_be_holds_what_is_in_its_fractions() {
    use Track::Fraction;
    let at = GridPlacement::at;
    let child = (at(0, 0), 100, 20, 0);
    assert_eq!(
        natural(GridStyle::new([Fraction(1), Fraction(1)]), &[child]),
        [[0, 0, 100, 20], [0, 0, 200, 20]]
    );
    assert_eq!(
        natural(GridStyle::new([Fraction(1), Fraction(3)]).gap(8), &[child, (at(0, 1), 50, 20, 5)]),
        [[0, 0, 100, 20], [113, 5, 50, 20], [0, 0, 408, 30]]
    );
}
