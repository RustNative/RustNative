//! Layout conformance (`PLAN.md` Milestone 41): the reference screen at
//! text scales 1.0, 1.5, and 2.0, plain and pseudo-localized (+40 %,
//! accented), left to right and mirrored — with no clipped text, no
//! overlapping siblings, no child over its parent's padding, no interactive
//! target under 24×24, and every focusable control reachable by Tab in
//! reading order.
//!
//! A second screen holds what the reference screen does not (L4-F11): the
//! other controls that show text (text field, checkbox, select, link, date
//! picker) and a scrolled list whose first rows lie at negative offsets
//! once scrolled. The checker itself is checked against screens that break
//! its rules (`the_checker_catches_each_fault`, L4.9).
//!
//! The headless backend's metrics are deterministic, so this runs the same
//! everywhere; `rustnative-windows` runs the same screen with the system's
//! own font metrics (`native::guarantees_integration`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeSet;

use rustnative_conformance::reference::{ReferenceScreen, Variant};
use rustnative_core::layout::LayoutDirection;
use rustnative_core::{
    Alignment, CalendarDate, ColumnStyle, Component, Control, EdgeInsets, Event, IntrinsicMeasurer,
    LayoutStyle, Node, NodeId, NodeKind, Overflow, Rect, RowStyle, Size, SizeMode, Window,
};
use rustnative_headless::{HeadlessApp, HeadlessMeasurer, Query, RealizedNode};

fn intersects(a: Rect, b: Rect) -> bool {
    a.width > 0
        && a.height > 0
        && b.width > 0
        && b.height > 0
        && a.x < b.x + b.width
        && b.x < a.x + a.width
        && a.y < b.y + b.height
        && b.y < a.y + a.height
}

fn px(value: impl TryInto<i32>) -> i32 {
    value.try_into().unwrap_or(i32::MAX)
}

/// A node's rectangle in the window's content before any scrolling: where
/// layout put it, which is what reading order follows.
fn laid_out(nodes: &[RealizedNode], node: &RealizedNode) -> Rect {
    let mut rect = node.rect;
    let mut parent = node.parent;
    while let Some(id) = parent {
        let Some(up) = nodes.iter().find(|candidate| candidate.id == id) else { break };
        rect.x += up.rect.x;
        rect.y += up.rect.y;
        parent = up.parent;
    }
    rect
}

/// Where `stops` leave reading order: a later stop above an earlier one, or
/// on the same line but before it (to its left left to right, to its right
/// mirrored).
fn reading_order_breaks(stops: &[(String, Rect)], right_to_left: bool) -> Vec<String> {
    stops
        .windows(2)
        .filter_map(|pair| {
            let ((first, a), (second, b)) = (&pair[0], &pair[1]);
            let above = b.y + b.height <= a.y;
            let same_line = b.y < a.y + a.height && a.y < b.y + b.height;
            let before = if right_to_left { b.x + b.width > a.x + a.width } else { b.x < a.x };
            (above || (same_line && before))
                .then(|| format!("Tab goes from `{first}` back to `{second}`"))
        })
        .collect()
}

/// How a node that shows text clips it, if it does.
fn clipped(measurer: HeadlessMeasurer, node: &RealizedNode) -> Option<String> {
    let rect = node.rect;
    let (width, height) = match (node.kind, &node.control, &node.text) {
        // Labels wrap; a tab strip too wide for one row takes more rows
        // (the host's own behaviour): both must be as tall as their text at
        // their width.
        (NodeKind::Label | NodeKind::TabBar, _, Some(text)) => {
            (0, px(measurer.measure(node.kind, Some(text), Some(rect.width)).height))
        }
        (NodeKind::Button, _, Some(text)) => {
            let needed = measurer.measure(node.kind, Some(text), None);
            (px(needed.width), px(needed.height))
        }
        // A text field scrolls its text sideways, but a line of it must
        // fit.
        (NodeKind::TextInput, _, text) => {
            (0, px(measurer.measure(node.kind, text.as_deref(), None).height))
        }
        (_, Some(control), _) => {
            let needed = measurer.measure_control(control);
            (px(needed.width), px(needed.height))
        }
        _ => return None,
    };
    (width > rect.width || height > rect.height)
        .then(|| format!("needs {width}×{height}, has {}×{}", rect.width, rect.height))
}

/// Whether a person aims at it, so it must be at least 24×24. A checkbox's
/// or a link's line of text is exempt (WCAG 2.5.8's spacing and inline
/// exceptions); its size is checked as clipping.
fn is_target(node: &RealizedNode) -> bool {
    matches!(node.kind, NodeKind::Button | NodeKind::TextInput | NodeKind::TabBar)
        || matches!(
            node.control,
            Some(Control::Select { .. } | Control::DatePicker { .. } | Control::Spinner { .. })
        )
}

/// Whether `node` lies inside `parent`'s content box: within the padding
/// on every side and, on an axis the parent scrolls, within what scrolling
/// reaches — so a row at a negative offset once scrolled is checked against
/// the content, not skipped (L4-F11).
fn outside_content(
    app: &HeadlessApp,
    node: &RealizedNode,
    parent: &RealizedNode,
    right_to_left: bool,
) -> bool {
    let realized = app.realized();
    let tree = realized.snapshot().get(parent.id);
    let style = tree.and_then(|tree| {
        tree.column_style
            .map(|style| (style.padding, style.overflow))
            .or_else(|| tree.row_style.map(|style| (style.padding, style.overflow)))
    });
    let (padding, overflow) = style.unwrap_or((EdgeInsets::all(0), Overflow::Clip));
    let (left, right) =
        if right_to_left { (padding.end, padding.start) } else { (padding.start, padding.end) };
    let scrolls = overflow == Overflow::Scroll;
    // From right to left the content starts at the right edge, and what is
    // scrolled to lies past the left one.
    let sideways = if scrolls { px(parent.scroll_range.width) } else { 0 };
    let (first, last) = if right_to_left {
        (-sideways, parent.rect.width)
    } else {
        (0, parent.rect.width + sideways)
    };
    let height = parent.rect.height + if scrolls { px(parent.scroll_range.height) } else { 0 };
    let rect = node.rect;
    rect.width > 0
        && rect.height > 0
        && !(rect.x >= first + left
            && rect.y >= padding.top
            && rect.x + rect.width <= last - right
            && rect.y + rect.height <= height - padding.bottom)
}

fn check_app(
    context: &str,
    app: &mut HeadlessApp,
    measurer: HeadlessMeasurer,
    right_to_left: bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    let nodes: Vec<RealizedNode> = app.realized().nodes().cloned().collect();
    let by_id = |id: NodeId| nodes.iter().find(|node| node.id == id);
    let key = |node: &RealizedNode| node.key.clone().unwrap_or_default();

    for node in &nodes {
        let name = key(node);
        if let Some(problem) = clipped(measurer, node) {
            problems.push(format!("{context}: `{name}` clips: {problem}"));
        }
        if is_target(node) && (node.rect.width < 24 || node.rect.height < 24) {
            problems.push(format!(
                "{context}: `{name}` is {}×{}, under 24×24",
                node.rect.width, node.rect.height
            ));
        }
        if let Some(parent) = node.parent.and_then(by_id) {
            if outside_content(app, node, parent, right_to_left) {
                problems.push(format!(
                    "{context}: `{name}` at {:?} lies outside `{}`'s content box",
                    node.rect,
                    key(parent)
                ));
            }
        }
        let children: Vec<&RealizedNode> =
            node.children.iter().filter_map(|id| by_id(*id)).collect();
        for (index, first) in children.iter().enumerate() {
            for second in &children[index + 1..] {
                if intersects(first.rect, second.rect) {
                    problems.push(format!(
                        "{context}: `{}` and `{}` overlap",
                        key(first),
                        key(second)
                    ));
                }
            }
        }
    }

    // Every focusable control is reachable by Tab, in reading order. (That
    // focus moving out of view scrolls nothing into view is owed: OWED.md,
    // U38.)
    let focusable: BTreeSet<NodeId> = nodes
        .iter()
        .filter(|node| node.accessibility.is_focusable() && !node.disabled && !node.hidden)
        .map(|node| node.id)
        .collect();
    let mut stops: Vec<(String, Rect)> = Vec::new();
    let mut reached = BTreeSet::new();
    for _ in 0..=focusable.len() {
        app.tab();
        let realized = app.realized();
        let Some(node) = realized.nodes().find(|node| node.focused) else { continue };
        if !reached.insert(node.id) {
            break;
        }
        stops.push((key(node), laid_out(&nodes, node)));
    }
    if reached != focusable {
        problems.push(format!(
            "{context}: Tab reaches {} of {} focusable controls",
            reached.len(),
            focusable.len()
        ));
    }
    // The cycle read from its first stop in reading order.
    let lead = |rect: &Rect| if right_to_left { -(rect.x + rect.width) } else { rect.x };
    if let Some(start) = stops
        .iter()
        .enumerate()
        .min_by_key(|(_, (_, rect))| (rect.y, lead(rect)))
        .map(|(index, _)| index)
    {
        stops.rotate_left(start);
    }
    problems.extend(
        reading_order_breaks(&stops, right_to_left)
            .into_iter()
            .map(|problem| format!("{context}: {problem}")),
    );
    problems
}

fn check<C: Component + 'static>(
    scale: f32,
    variant: Variant,
    root: fn(Variant) -> C,
    prepare: impl FnOnce(&mut HeadlessApp),
) -> Vec<String> {
    let context = format!("scale {scale}, {variant:?}");
    let measurer = HeadlessMeasurer::with_text_scale(scale);
    let mut app =
        HeadlessApp::launch(Window::new("reference", Size::new(480, 900)), move || root(variant))
            .with_measurer(measurer);
    prepare(&mut app);
    check_app(&context, &mut app, measurer, variant.right_to_left)
}

/// What the reference screen leaves out: the other controls that show
/// text, and a scrolled list.
struct ControlsScreen {
    variant: Variant,
}

impl Component for ControlsScreen {
    type Props = Variant;
    type Message = ();
    fn new(variant: Variant) -> Self {
        Self { variant }
    }
    fn props(&self) -> &Variant {
        &self.variant
    }
    fn set_props(&mut self, variant: Variant) {
        self.variant = variant;
    }
    fn view(&self) -> Node {
        let text = |plain: &str| {
            if self.variant.pseudo {
                format!("[{} ~~~~~~]", plain.replace('a', "á").replace('e', "é"))
            } else {
                plain.to_owned()
            }
        };
        let direction =
            if self.variant.right_to_left { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
        let rows = (0..12).map(|index| {
            Node::row_with_layout(
                format!("item-{index}"),
                [
                    Node::label(format!("item-{index}-name"), text(&format!("Item {index}"))),
                    Node::button(format!("item-{index}-open"), text("Open")),
                ],
                LayoutStyle::default(),
                RowStyle::new().padding(EdgeInsets::all(4)).gap(8),
            )
        });
        Node::column_with_layout(
            "controls",
            [
                Node::text_input("search", text("Search the archive")),
                Node::checkbox("remember", text("Remember this device"), true),
                Node::select("theme", [text("System"), text("Light"), text("Dark")], Some(0)),
                Node::link("help", text("How is my data used?")),
                Node::date_picker("since", CalendarDate::new(2026, 12, 20).unwrap()),
                Node::column_with_layout(
                    "items",
                    rows,
                    LayoutStyle::new().height(SizeMode::Fixed(200)),
                    ColumnStyle::new()
                        .padding(EdgeInsets::all(8))
                        .gap(4)
                        .overflow(Overflow::Scroll),
                ),
            ],
            LayoutStyle::new().height(SizeMode::Fill).direction(direction),
            ColumnStyle::new().padding(EdgeInsets::all(16)).gap(12),
        )
    }
    fn update(&mut self, _: Event) {}
}

fn every_variant() -> impl Iterator<Item = (f32, Variant)> {
    [1.0, 1.5, 2.0].into_iter().flat_map(|scale| {
        [false, true].into_iter().flat_map(move |pseudo| {
            [false, true]
                .into_iter()
                .map(move |right_to_left| (scale, Variant { pseudo, right_to_left }))
        })
    })
}

#[test]
fn the_reference_screen_holds_at_every_scale_language_and_direction() {
    let mut problems = Vec::new();
    for (scale, variant) in every_variant() {
        problems.extend(check(scale, variant, ReferenceScreen::new, |_| {}));
    }
    assert!(problems.is_empty(), "layout conformance:\n  {}", problems.join("\n  "));
}

/// What the controls screen still gets wrong, found by this check and owed
/// to layout (OWED.md, U38): at twice the text size, pseudo-localized, a
/// checkbox's and a link's label does not wrap, and a row of a label and a
/// button overflows instead of wrapping or shrinking its label. Each must
/// still occur — the list shrinks as layout is fixed.
///
/// The row's fault is matched exactly (U38 fix round 1, review L4): a
/// row's trailing child, its `Open` button, outside that row's content box,
/// at the right or right to left at the left, and nothing else in any row.
const KNOWN: &[(&str, Fault)] = &[
    ("scale 2, Variant { pseudo: true", |problem| problem.contains("`remember` clips")),
    ("scale 2, Variant { pseudo: true", |problem| problem.contains("`help` clips")),
    ("scale 2, Variant { pseudo: true", row_overflows),
];

/// Whether a problem is a known fault.
type Fault = fn(&str) -> bool;

/// Whether `problem` is row N's trailing child lying outside `item-N`.
fn row_overflows(problem: &str) -> bool {
    (0..12).any(|row| {
        problem.contains(&format!(": `item-{row}-open` at "))
            && problem.ends_with(&format!(" lies outside `item-{row}`'s content box"))
    })
}

#[test]
fn every_control_and_a_scrolled_list_hold_at_every_scale_language_and_direction() {
    let mut problems = Vec::new();
    for (scale, variant) in every_variant() {
        problems.extend(check(scale, variant, ControlsScreen::new, |app| {
            app.scroll(&Query::key("items"), 120).expect("the list scrolls");
            // Scrolled, the first row lies above the viewport.
            let first = app.find(&Query::key("item-0")).expect("the first row");
            let list = app.find(&Query::key("items")).expect("the list");
            assert!(first.window_rect.y < list.window_rect.y, "{first:?}");
        }));
    }
    let known = |problem: &String| {
        KNOWN.iter().any(|(context, fault)| problem.starts_with(context) && fault(problem))
    };
    for (index, (context, fault)) in KNOWN.iter().enumerate() {
        assert!(
            problems.iter().any(|problem| problem.starts_with(context) && fault(problem)),
            "fixed now; remove KNOWN[{index}] (and its OWED.md line)"
        );
    }
    problems.retain(|problem| !known(problem));
    assert!(problems.is_empty(), "layout conformance:\n  {}", problems.join("\n  "));
}

/// A screen that breaks a rule.
struct Faulty(fn() -> Node);

impl Component for Faulty {
    type Props = fn() -> Node;
    type Message = ();
    fn new(view: fn() -> Node) -> Self {
        Self(view)
    }
    fn props(&self) -> &fn() -> Node {
        &self.0
    }
    fn set_props(&mut self, view: fn() -> Node) {
        self.0 = view;
    }
    fn view(&self) -> Node {
        (self.0)()
    }
    fn update(&mut self, _: Event) {}
}

fn faults_in(view: fn() -> Node) -> Vec<String> {
    let measurer = HeadlessMeasurer::with_text_scale(1.0);
    let mut app =
        HeadlessApp::launch(Window::new("faulty", Size::new(480, 600)), move || Faulty::new(view))
            .with_measurer(measurer);
    check_app("faulty", &mut app, measurer, false)
}

/// What a row scrolls to lies past its left edge right to left, and past its
/// right one left to right: neither is outside its content.
#[test]
fn a_child_a_sideways_row_scrolls_to_is_inside_its_content() {
    fn row(direction: LayoutDirection) -> Node {
        let child = |key: &str| Node::button(key, "A button of some length");
        Node::row_with_layout(
            "row",
            [child("one"), child("two"), child("three"), child("four")],
            LayoutStyle::new().width(SizeMode::Fill).direction(direction),
            RowStyle::new().padding(EdgeInsets::all(16)).overflow(Overflow::Scroll),
        )
    }
    let root = |variant: Variant| {
        Faulty::new(if variant.right_to_left {
            || row(LayoutDirection::Rtl)
        } else {
            || row(LayoutDirection::Ltr)
        })
    };
    for right_to_left in [false, true] {
        let problems = check(1.0, Variant { pseudo: false, right_to_left }, root, |app| {
            let row = app.find(&Query::key("row")).expect("the row");
            assert!(row.scroll_range.width > 100, "{row:?}");
        });
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}

// L4.9: each rule the finding said was missing, against a screen that
// breaks it — the checker must name the fault.
#[test]
fn the_checker_catches_each_fault() {
    // A checkbox narrower than its label (clipping was checked for labels,
    // tab strips and buttons only).
    let clipped = faults_in(|| {
        Node::column_with_layout(
            "root",
            [Node::row_with_layout(
                "narrow",
                [Node::checkbox("agree", "I agree to every one of the terms", false)],
                LayoutStyle::new().width(SizeMode::Fixed(60)),
                RowStyle::new().padding(EdgeInsets::all(0)),
            )],
            LayoutStyle::new().height(SizeMode::Fill),
            ColumnStyle::new().padding(EdgeInsets::all(16)),
        )
    });
    // Layout gives the checkbox its natural width, past its row's: it
    // overflows rather than shrinks, and either is a fault.
    assert!(clipped.iter().any(|problem| problem.contains("`agree`")), "{clipped:?}");

    // A child over its parent's padding: the checkbox's natural width is
    // 288, its box 308 wide with 16 of padding a side — inside the box,
    // over the padding (the old check used the box's whole width, and did
    // not check checkboxes at all).
    let over_padding = faults_in(|| {
        Node::column_with_layout(
            "root",
            [Node::column_with_layout(
                "box",
                [Node::checkbox("agree", "I agree to every one of the terms", false)],
                LayoutStyle::new().width(SizeMode::Fixed(308)),
                ColumnStyle::new().padding(EdgeInsets::all(16)).align_items(Alignment::Start),
            )],
            LayoutStyle::new().height(SizeMode::Fill),
            ColumnStyle::new().padding(EdgeInsets::all(0)).align_items(Alignment::Start),
        )
    });
    assert!(over_padding.iter().any(|problem| problem.contains("`agree`")), "{over_padding:?}");

    // Reading order, left to right and mirrored (Tab order was checked as a
    // set).
    let (left, right, below) =
        (Rect::new(0, 0, 40, 24), Rect::new(100, 0, 40, 24), Rect::new(0, 40, 40, 24));
    let stops = |rects: &[Rect]| -> Vec<(String, Rect)> {
        rects.iter().enumerate().map(|(index, rect)| (format!("s{index}"), *rect)).collect()
    };
    assert_eq!(reading_order_breaks(&stops(&[left, right, below]), false), Vec::<String>::new());
    assert_eq!(reading_order_breaks(&stops(&[right, left, below]), false).len(), 1);
    assert_eq!(reading_order_breaks(&stops(&[right, left, below]), true), Vec::<String>::new());
    assert_eq!(reading_order_breaks(&stops(&[left, right, below]), true).len(), 1);
    assert_eq!(reading_order_breaks(&stops(&[below, left]), false).len(), 1);
}
