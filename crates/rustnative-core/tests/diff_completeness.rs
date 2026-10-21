//! The diff sees every field a backend reads (L3-F1).
//!
//! A [`TreeNode`] field the diff does not compare is a field a native
//! backend never re-applies: the object it created keeps the old value
//! until something else about the node happens to change. Each case below
//! changes exactly one field between two renders and asserts the diff says
//! so. The exhaustive destructuring in `every_field_has_a_case` makes a new
//! `TreeNode` field a compile error here until a case covers it.

#![allow(clippy::expect_used, reason = "a failed expectation is the test failing")]

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AnimatedProperty, Control, Cursor, DrawList, GridStyle,
    InputInterest, ItemExtent, LayoutStyle, Node, NodeId, SizeMode, Theme, Track, Transition,
    TreeDiff, TreeNode, TreeOp, TreeSnapshot, VirtualListStyle, VisualStyle,
};

/// One field, and two renders of node `"n"` that differ only in it.
struct Case {
    field: &'static str,
    previous: Node,
    next: Node,
    /// The themes the two renders resolve against (only `visual_style`
    /// differs by theme alone).
    themes: Option<(Theme, Theme)>,
}

fn case(field: &'static str, previous: Node, next: Node) -> Case {
    Case { field, previous, next, themes: None }
}

fn in_root(node: Node) -> Node {
    Node::column("root", [node])
}

fn cases() -> Vec<Case> {
    use rustnative_core::graphics::{Paint, RectF};
    use rustnative_core::style::Color;
    use std::time::Duration;

    let label = || Node::label("n", "same");
    let pixel = |value: u8| {
        rustnative_core::ImageData::rgba(1, 1, vec![value; 4], false).expect("one pixel")
    };
    let rect =
        |color| DrawList::new().fill_rect(RectF::new(0.0, 0.0, 4.0, 4.0), Paint::color(color));
    let dark = Theme::default().with_button(rustnative_core::style::ComponentStyle {
        normal: VisualStyle::new().foreground(Color::rgb(9, 9, 9)),
        ..Default::default()
    });
    vec![
        case("kind", Node::label("n", "same"), Node::button("n", "same")),
        case("text", Node::label("n", "one"), Node::label("n", "two")),
        case(
            "layout",
            label(),
            Node::label_with_layout("n", "same", LayoutStyle::new().width(SizeMode::Fixed(9))),
        ),
        case(
            "column_style",
            Node::column("n", []),
            Node::column_with_layout(
                "n",
                [],
                LayoutStyle::new(),
                rustnative_core::ColumnStyle::new().gap(3),
            ),
        ),
        case(
            "row_style",
            Node::row("n", []),
            Node::row_with_layout(
                "n",
                [],
                LayoutStyle::new(),
                rustnative_core::RowStyle::new().gap(3),
            ),
        ),
        case(
            "accessibility",
            label(),
            label().with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::Label).description("more"),
            ),
        ),
        case(
            "style_override",
            label(),
            label().with_style(VisualStyle::new().foreground(Color::rgb(1, 2, 3))),
        ),
        Case {
            field: "visual_style",
            previous: Node::button("n", "same"),
            next: Node::button("n", "same"),
            themes: Some((Theme::default(), dark)),
        },
        case("disabled", label(), label().disabled(true)),
        case("input", label(), label().with_input(InputInterest::new().pointer())),
        case("opacity", label(), label().with_opacity(0.5)),
        case(
            "transitions",
            label(),
            label().with_transition(
                AnimatedProperty::Opacity,
                Transition::new(Duration::from_millis(100)),
            ),
        ),
        case("item_index", label().with_item_index(1), label().with_item_index(2)),
        case(
            "virtualization",
            Node::virtual_list("n", VirtualListStyle::new(10, ItemExtent::Fixed(20)), []),
            Node::virtual_list("n", VirtualListStyle::new(11, ItemExtent::Fixed(20)), []),
        ),
        case(
            "draw_list",
            Node::canvas("n", rect(Color::rgb(1, 0, 0)), LayoutStyle::new()),
            Node::canvas("n", rect(Color::rgb(0, 0, 1)), LayoutStyle::new()),
        ),
        case(
            "tabs",
            Node::tab_bar("n", ["A", "B"], 0, LayoutStyle::new()),
            Node::tab_bar("n", ["A", "B"], 1, LayoutStyle::new()),
        ),
        // The finding's own reproductions: options change under the same
        // selection; a check box with an authored accessible name toggles.
        case(
            "control",
            Node::select("n", ["Apple", "Pear"], Some(0)),
            Node::select("n", ["Apple", "Plum"], Some(0)),
        ),
        case(
            "control (named check box)",
            Node::checkbox("n", "Remember", false).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::CheckBox).name("Remember me"),
            ),
            Node::checkbox("n", "Remember", true).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::CheckBox).name("Remember me"),
            ),
        ),
        case(
            "control (image)",
            Node::control("n", Control::Image { image: pixel(1) }),
            Node::control("n", Control::Image { image: pixel(2) }),
        ),
        case(
            "grid",
            Node::grid("n", GridStyle::new([Track::Fixed(10)]), LayoutStyle::new(), []),
            Node::grid("n", GridStyle::new([Track::Fixed(20)]), LayoutStyle::new(), []),
        ),
        case("hidden", label(), label().hidden(true)),
        case("cursor", label(), label().with_cursor(Cursor::Pointer)),
        case("shared_id", label().with_shared_id("hero"), label().with_shared_id("other")),
        case(
            "foreign",
            Node::foreign("n", "calendar", LayoutStyle::new()),
            Node::foreign("n", "clock", LayoutStyle::new()),
        ),
    ]
}

fn snapshot(node: &Node, theme: Option<&Theme>) -> TreeSnapshot {
    let tree = in_root(node.clone());
    match theme {
        Some(theme) => TreeSnapshot::from_node_with_theme(&tree, theme),
        None => TreeSnapshot::from_node(&tree),
    }
    .expect("unique keys")
}

#[test]
fn changing_any_one_field_of_a_node_updates_it() {
    let target = NodeId::from_key("n");
    let mut blind = Vec::new();
    for case in cases() {
        let (before, after) = match &case.themes {
            Some((a, b)) => (snapshot(&case.previous, Some(a)), snapshot(&case.next, Some(b))),
            None => (snapshot(&case.previous, None), snapshot(&case.next, None)),
        };
        assert_ne!(
            before.get(target),
            after.get(target),
            "{}: the case changes nothing",
            case.field
        );
        let diff = TreeDiff::between(&before, &after);
        let updated = diff
            .operations()
            .iter()
            .any(|op| matches!(op, TreeOp::Update(node) if node.id == target));
        if !updated {
            blind.push(case.field);
        }
    }
    assert!(blind.is_empty(), "the diff does not see a change to: {blind:?}");
}

#[test]
fn a_node_that_moves_gets_a_move() {
    let a = || Node::label("a", "a");
    let b = || Node::label("b", "b");
    let before = TreeSnapshot::from_node(&Node::column("root", [a(), b()])).expect("unique");
    let after = TreeSnapshot::from_node(&Node::column("root", [b(), a()])).expect("unique");
    let diff = TreeDiff::between(&before, &after);
    assert!(diff.operations().iter().any(|op| matches!(op, TreeOp::Move { .. })));
}

/// Every `TreeNode` field, named once. A new field does not compile here
/// until it is listed, and a listed field needs a case above (or is
/// identity or position, which `a_node_that_moves_gets_a_move` covers).
#[test]
fn every_field_has_a_case() {
    let tree = snapshot(&Node::label("n", "x"), None);
    let node: &TreeNode = tree.get(NodeId::from_key("n")).expect("node");
    let TreeNode {
        id: _,
        parent: _,
        index: _,
        kind: _,
        text: _,
        layout: _,
        column_style: _,
        row_style: _,
        accessibility: _,
        style_override: _,
        visual_style: _,
        disabled: _,
        input: _,
        opacity: _,
        transitions: _,
        item_index: _,
        virtualization: _,
        draw_list: _,
        tabs: _,
        control: _,
        grid: _,
        hidden: _,
        cursor: _,
        shared_id: _,
        foreign: _,
    } = node;
    let fields = [
        "kind",
        "text",
        "layout",
        "column_style",
        "row_style",
        "accessibility",
        "style_override",
        "visual_style",
        "disabled",
        "input",
        "opacity",
        "transitions",
        "item_index",
        "virtualization",
        "draw_list",
        "tabs",
        "control",
        "grid",
        "hidden",
        "cursor",
        "shared_id",
        "foreign",
    ];
    let covered: Vec<&str> = cases().iter().map(|case| case.field).collect();
    for field in fields {
        assert!(covered.contains(&field), "no case changes `{field}`");
    }
}
