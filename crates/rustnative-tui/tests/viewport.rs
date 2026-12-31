//! What shows of a widget is what is drawn, hit, and focused: scrolling
//! containers, their bars, the clip of everything in them, list boxes, and
//! tabs, through the synthetic terminal.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Axis, Color, ColumnStyle, Command, CommandId, Component,
    ComponentContext, Constraints, Control, EdgeInsets, Event, InputInterest, InputRequests,
    ItemExtent, KeyCode, KeyModifiers, LayoutDirection, LayoutStyle, Lifecycle, Node, NodeId,
    Overflow, Rect, RowStyle, Shortcut, Size, SizeMode, TreeError, VirtualListStyle, VirtualRange,
    VisualStyle, WindowId, WindowRequests,
};
use rustnative_tui::paint::popup_frame;
use rustnative_tui::session::SessionError;
use rustnative_tui::term::Signal;
use rustnative_tui::{TuiHarness, Width};

const SHIFT: KeyModifiers = KeyModifiers { shift: true, alt: false, ctrl: false, meta: false };
const CTRL: KeyModifiers = KeyModifiers { shift: false, alt: false, ctrl: true, meta: false };

/// Shows what its function builds from the last text typed, and logs every
/// event.
struct Shown {
    view: fn(&str) -> Node,
    text: String,
    log: common::Log,
}

impl Component for Shown {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self {
            view: |_| Node::label("empty", ""),
            text: String::new(),
            log: common::Log::default(),
        }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        (self.view)(&self.text)
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = &event {
            self.text.clone_from(value);
        }
        self.log.borrow_mut().push(event);
    }
}

fn launch(columns: u16, rows: u16, view: fn(&str) -> Node) -> (common::Log, TuiHarness) {
    let log = common::Log::default();
    let shared = common::Log::clone(&log);
    let harness = TuiHarness::launch(common::window("viewport"), columns, rows, move || Shown {
        view,
        text: String::new(),
        log: shared,
    });
    (log, harness)
}

/// A dense column `rows` rows high (or as high as its children, for 0).
fn column(
    key: &str,
    rows: u32,
    overflow: Overflow,
    children: impl IntoIterator<Item = Node>,
) -> Node {
    let layout = LayoutStyle::new().width(SizeMode::Fill);
    Node::column_with_layout(
        key,
        children,
        if rows == 0 { layout } else { layout.height(SizeMode::Fixed(rows * 16)) },
        ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(overflow),
    )
}

fn buttons(prefix: &'static str, count: usize) -> impl Iterator<Item = Node> {
    (0..count).map(move |n| {
        Node::button_with_layout(
            format!("{prefix}-{n}"),
            format!("{prefix} {n}"),
            LayoutStyle::new().width(SizeMode::Fill),
        )
    })
}

fn row(terminal: &TuiHarness, y: i32) -> String {
    terminal.screen().row_text(u16::try_from(y).unwrap())
}

fn rows_scrolled(terminal: &TuiHarness, key: &str) -> i32 {
    i32::try_from(terminal.node(key).unwrap().scroll.y / 16).unwrap()
}

// L6-F61: a child of a `Visible` container escaped the scroll container
// around it, so a click on the header went to a button scrolled away.
#[test]
fn a_click_goes_to_what_is_drawn_where_it_lands() {
    let (log, mut terminal) = launch(30, 8, |_| {
        common::dense(
            "root",
            [
                Node::button("header", "HEADER"),
                column(
                    "list",
                    4,
                    Overflow::Scroll,
                    [column("group", 0, Overflow::Visible, buttons("inner", 10))],
                ),
                Node::button("footer", "FOOTER"),
            ],
        )
    });
    for _ in 0..3 {
        for y in 0..8 {
            let shown = row(&terminal, y);
            for x in 0..30 {
                let hit = terminal.model().hit_test(x, y);
                for n in 0..10 {
                    let inner = hit == Some(NodeId::from_key(&format!("inner-{n}")));
                    let drawn = shown.contains(&format!("inner {n} ")) && x < 29;
                    assert_eq!(inner, drawn, "button {n} at ({x}, {y}): {shown:?}");
                }
            }
        }
        terminal.wheel(3, 2, true);
    }
    assert!(rows_scrolled(&terminal, "list") > 0);
    log.borrow_mut().clear();
    terminal.click_key("header");
    let clicked: Vec<NodeId> = log
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::Click { target } => Some(*target),
            _ => None,
        })
        .collect();
    assert_eq!(clicked, [NodeId::from_key("header")]);
}

// L6-F62: a label's wrapped lines, a field's and a select's underline, and
// the caret were placed by the widget's rectangle, not by what shows of it.
#[test]
fn nothing_scrolled_out_of_view_is_drawn_over_its_surroundings() {
    let (_, mut terminal) = launch(30, 6, |_| {
        common::dense(
            "root",
            [
                Node::button("header", "HEADER"),
                column(
                    "list",
                    3,
                    Overflow::Scroll,
                    [
                        Node::text_input("field", "typed"),
                        Node::label_with_layout(
                            "leak",
                            "LEAK LEAK LEAK LEAK LEAK",
                            LayoutStyle::new().width(SizeMode::Fixed(5 * 8)),
                        ),
                        Node::control(
                            "select",
                            Control::Select { options: vec!["LEAK".into()], selected: Some(0) },
                        ),
                        Node::label("end", "end"),
                    ],
                ),
                Node::label("footer", "FOOTER"),
            ],
        )
    });
    terminal.click_key("field");
    let header = terminal.screen().row(0).to_vec();
    let footer = terminal.screen().row(4).to_vec();
    assert!(row(&terminal, 4).starts_with("FOOTER"), "{}", terminal.text());
    let list = terminal.node("list").unwrap().cells;
    for notch in 0..5 {
        assert_eq!(terminal.screen().row(0), header, "after {notch}:\n{}", terminal.text());
        assert_eq!(terminal.screen().row(4), footer, "after {notch}:\n{}", terminal.text());
        let ((x, y), shown) = terminal.cursor();
        assert!(!shown || list.contains(x, y), "a caret shows in the list only: ({x}, {y})");
        assert_eq!(shown, row(&terminal, y).starts_with("typed"), "a caret shows in its field");
        terminal.wheel(3, 2, true);
    }
    assert!(!terminal.text().contains("typed"), "the field was scrolled away");
}

// L6-F65: the bar was drawn over the content's last column.
#[test]
fn a_scroll_bar_stands_beside_the_content() {
    let (_, terminal) = launch(20, 6, |_| {
        common::dense(
            "root",
            [
                column("list", 3, Overflow::Scroll, buttons("wide", 9)),
                column("fits", 3, Overflow::Scroll, buttons("few", 2)),
            ],
        )
    });
    for y in 0..3 {
        let text = row(&terminal, y);
        assert!(text.ends_with("]█") || text.ends_with("]│"), "{text:?}");
    }
    assert!(row(&terminal, 3).ends_with(']'), "nothing to scroll to, no bar");
    assert_eq!(terminal.node("wide-0").unwrap().cells.right(), 19);
    assert_eq!(terminal.node("few-0").unwrap().cells.right(), 19, "content never moves sideways");
}

// L6-F65: at the end edge, which is the left one from right to left.
#[test]
fn a_mirrored_scroll_bar_stands_at_the_left() {
    let (_, terminal) = launch(20, 3, |_| {
        Node::column_with_layout(
            "list",
            buttons("wide", 9),
            LayoutStyle::new()
                .width(SizeMode::Fill)
                .height(SizeMode::Fill)
                .direction(LayoutDirection::Rtl),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll),
        )
    });
    for y in 0..3 {
        let text = row(&terminal, y);
        assert!(text.starts_with("█[") || text.starts_with("│["), "{text:?}");
    }
    assert_eq!(terminal.node("wide-0").unwrap().cells.x, 1);
}

// L6-F65: each outer container scrolled by where the target stood before
// the inner ones moved it.
#[test]
fn focus_in_nested_containers_scrolls_each_only_as_far_as_it_must() {
    let (_, mut terminal) = launch(30, 6, |_| {
        let mut children: Vec<Node> =
            (0..4).map(|n| Node::label(format!("above-{n}"), "above")).collect();
        children.push(column("inner", 4, Overflow::Scroll, buttons("b", 10)));
        children.extend((0..10).map(|n| Node::label(format!("below-{n}"), "below")));
        column("outer", 6, Overflow::Scroll, children)
    });
    terminal.press(KeyCode::Tab, SHIFT);
    assert_eq!(terminal.focused_key().as_deref(), Some("b-9"));
    assert_eq!(rows_scrolled(&terminal, "inner"), 6);
    assert_eq!(rows_scrolled(&terminal, "outer"), 2, "{}", terminal.text());
    assert!(row(&terminal, 5).contains("b 9"), "{}", terminal.text());
}

// A4: a press moved the focus to what was pressed, and that out from under
// the pointer when a part of it was scrolled away.
#[test]
fn a_press_scrolls_nothing() {
    let (_, mut terminal) = launch(20, 6, |_| {
        let panels = (0..4).map(|n| {
            let info = AccessibilityInfo::new(AccessibilityRole::Group);
            column(
                &format!("panel-{n}"),
                3,
                Overflow::Clip,
                [Node::label(format!("text-{n}"), "text")],
            )
            .with_accessibility(info.name("panel").focusable(true))
        });
        common::dense("root", [column("list", 4, Overflow::Scroll, panels)])
    });
    terminal.wheel(3, 2, true);
    assert_eq!(rows_scrolled(&terminal, "list"), 3);
    terminal.click(2, 3);
    assert_eq!(terminal.focused_key().as_deref(), Some("panel-2"), "its first row is pressed");
    assert_eq!(rows_scrolled(&terminal, "list"), 3, "{}", terminal.text());
    terminal.press_tab();
    assert_eq!(rows_scrolled(&terminal, "list"), 8, "Tab scrolls to all of the next one");
}

/// Ten rows in a box of three below a field, which says how the box lets
/// them past its edge.
fn told(text: &str) -> Node {
    let overflow = match text {
        "" | "sc" => Overflow::Scroll,
        "s" | "scv" => Overflow::Visible,
        _ => Overflow::Clip,
    };
    common::dense(
        "root",
        [Node::text_input("field", text), column("list", 3, overflow, buttons("b", 10))],
    )
}

// Found in U51c: a container kept its offset when it no longer scrolled, and
// drew its content over what is above it.
#[test]
fn a_container_that_no_longer_scrolls_is_at_its_start() {
    let (_, mut terminal) = launch(20, 8, told);
    terminal.click_key("field");
    for (typed, scrolls) in [("s", false), ("c", true), ("v", false), ("x", false)] {
        terminal.wheel(3, 2, true);
        terminal.type_text(typed);
        assert_eq!(rows_scrolled(&terminal, "list"), 0, "{typed}: {}", terminal.text());
        assert!(row(&terminal, 1).contains("b 0"), "{typed}: {}", terminal.text());
        assert!(!row(&terminal, 0).contains("b "), "{typed}: {}", terminal.text());
        terminal.wheel(3, 2, true);
        assert_eq!(rows_scrolled(&terminal, "list") > 0, scrolls, "{typed}: {}", terminal.text());
    }
}

// A window cannot be made larger here: what is longer than it is reached all
// the same, whatever the outermost container does with it.
#[test]
fn what_is_longer_than_the_window_is_reached() {
    let (_, mut terminal) = launch(20, 4, |_| {
        let rows = column("rows", 0, Overflow::Visible, buttons("b", 9));
        column("root", 0, Overflow::Visible, [rows])
    });
    assert!(!terminal.text().contains("b 8"));
    terminal.press(KeyCode::Tab, SHIFT);
    assert_eq!(terminal.focused_key().as_deref(), Some("b-8"));
    assert!(row(&terminal, 3).contains("b 8"), "{}", terminal.text());
    for _ in 0..3 {
        terminal.wheel(3, 2, false);
    }
    assert!(row(&terminal, 0).contains("b 0"), "{}", terminal.text());
}

// U51c review 9: with one stop, Tab goes to where the focus is, and moves
// nothing.
#[test]
fn a_tab_that_leaves_the_focus_where_it_is_scrolls_nothing() {
    let (_, mut terminal) = launch(20, 6, |_| {
        let labels = (0..20).map(|n| Node::label(format!("text-{n}"), "text"));
        let children = std::iter::once(Node::button("only", "Only")).chain(labels);
        common::dense("root", [column("list", 4, Overflow::Scroll, children)])
    });
    terminal.press_tab();
    assert_eq!(terminal.focused_key().as_deref(), Some("only"));
    terminal.wheel(3, 2, true);
    let before = rows_scrolled(&terminal, "list");
    assert!(before > 0);
    terminal.press_tab();
    assert_eq!(terminal.focused_key().as_deref(), Some("only"));
    assert_eq!(rows_scrolled(&terminal, "list"), before, "{}", terminal.text());
}

// A2 (U38): the label beside a mark, and a link, were on one line whatever
// the width, and the rest of the text was cut off.
#[test]
fn a_label_beside_a_mark_goes_on_under_itself() {
    let (_, terminal) = launch(20, 6, |_| {
        common::dense(
            "root",
            [Node::checkbox("agree", "one two three four", false), Node::label("after", "after")],
        )
    });
    assert_eq!(row(&terminal, 0).trim_end(), "[ ] one two three");
    assert_eq!(row(&terminal, 1).trim_end(), "    four");
    assert_eq!(row(&terminal, 2).trim_end(), "after");
}

fn forty(_: &str) -> Node {
    common::dense("root", [column("list", 5, Overflow::Scroll, buttons("b", 40))])
}

// U45 review, R2 (probe 3): the second move in one read was measured from
// where the first one found things, against a viewport already scrolled.
#[test]
fn several_focus_moves_in_one_read_scroll_as_far_as_one_at_a_time() {
    let (_, mut together) = launch(30, 6, forty);
    let (_, mut apart) = launch(30, 6, forty);
    for terminal in [&mut together, &mut apart] {
        terminal.press_tab();
        assert_eq!(terminal.focused_key().as_deref(), Some("b-0"));
    }
    together.send(&b"\t".repeat(10));
    for _ in 0..10 {
        apart.press_tab();
    }
    for terminal in [&together, &apart] {
        assert_eq!(terminal.focused_key().as_deref(), Some("b-10"));
        assert_eq!(rows_scrolled(terminal, "list"), 6, "{}", terminal.text());
        assert!(row(terminal, 4).contains("b 10"), "{}", terminal.text());
    }
    // And back, past the top.
    together.send(&b"\x1b[Z".repeat(8));
    assert_eq!(together.focused_key().as_deref(), Some("b-2"));
    assert_eq!(rows_scrolled(&together, "list"), 2, "{}", together.text());
}

// U45 review, R2: the same through containers that scroll each other.
#[test]
fn several_focus_moves_in_one_read_scroll_every_container_around_them() {
    let view = |_: &str| {
        let groups = (0..4).map(|group| {
            let prefix = ["p", "q", "r", "s"][group];
            column(&format!("group-{prefix}"), 3, Overflow::Scroll, buttons(prefix, 6))
        });
        column("outer", 5, Overflow::Scroll, groups)
    };
    let (_, mut together) = launch(30, 5, view);
    let (_, mut apart) = launch(30, 5, view);
    together.send(&b"\t".repeat(16));
    for _ in 0..16 {
        apart.press_tab();
    }
    assert_eq!(together.focused_key().as_deref(), Some("r-3"));
    assert_eq!(together.text(), apart.text());
    assert!(together.text().contains("r 3"), "{}", together.text());
}

// U45 review, R7 (probe 4): a field scrolled into view by the Tab before it
// in the same read was still out of view for the keys after it.
#[test]
fn text_after_a_tab_in_one_read_goes_to_the_field_it_scrolled_to() {
    let (_, mut terminal) = launch(30, 4, |text| {
        let mut children: Vec<Node> = buttons("b", 1).collect();
        children.extend((0..9).map(|n| Node::label(format!("gap-{n}"), "gap")));
        children.push(Node::text_input("field", text));
        column("form", 4, Overflow::Scroll, children)
    });
    terminal.press_tab();
    assert_eq!(terminal.focused_key().as_deref(), Some("b-0"));
    terminal.send(b"\tabc");
    assert_eq!(terminal.focused_key().as_deref(), Some("field"));
    assert_eq!(terminal.model().value(NodeId::from_key("field")), "abc");
}

// U45 review, R9: a field reaching past the window put the caret there.
#[test]
fn the_caret_stays_on_the_window() {
    let (_, mut terminal) = launch(10, 2, |text| {
        let wide = LayoutStyle::new().width(SizeMode::Fixed(40 * 8));
        Node::row_with_layout(
            "root",
            [Node::text_input_with_layout("field", text, wide)],
            LayoutStyle::new(),
            RowStyle::new().padding(EdgeInsets::all(0)).overflow(Overflow::Visible),
        )
    });
    terminal.click_key("field");
    terminal.type_text("more than ten cells");
    let ((x, y), shown) = terminal.cursor();
    assert!((0..10).contains(&x) && (0..2).contains(&y), "({x}, {y})");
    assert!(!shown, "the caret itself is out of view");
}

// U45 review, R10: text whose first cell is scrolled away took no
// background, and cut a hole in the tint under it.
#[test]
fn text_scrolled_sideways_keeps_the_background_it_lies_on() {
    let (_, mut terminal) = launch(20, 3, |_| {
        let wide = LayoutStyle::new().width(SizeMode::Fixed(60 * 8));
        let line = Node::label_with_layout("line", "0123456789".repeat(6), wide);
        let row = Node::row_with_layout(
            "row",
            [line],
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(16)),
            RowStyle::new().padding(EdgeInsets::all(0)).overflow(Overflow::Scroll),
        )
        .with_style(VisualStyle::new().background(Color::rgb(10, 20, 200)));
        common::dense("root", [row, Node::button("after", "After")])
    });
    let under = |terminal: &TuiHarness| terminal.screen().get(3, 0).unwrap().style.bg;
    let before = under(&terminal);
    assert!(before.is_some(), "tinted before scrolling");
    // The wheel, to the right.
    terminal.send(b"\x1b[<67;4;1M");
    assert!(terminal.node("row").unwrap().scroll.x > 0, "{}", terminal.text());
    assert_eq!(under(&terminal), before);
}

// A row from right to left starts at its right edge, so the wheel takes it
// to the left; it was shown from its end, and scrolled the other way.
#[test]
fn a_row_from_right_to_left_is_scrolled_from_its_right_edge() {
    let (_, mut terminal) = launch(20, 2, |_| {
        let wide = LayoutStyle::new().width(SizeMode::Fixed(60 * 8));
        let row = Node::row_with_layout(
            "row",
            [Node::label_with_layout("line", "line", wide)],
            LayoutStyle::new()
                .width(SizeMode::Fill)
                .height(SizeMode::Fixed(16))
                .direction(LayoutDirection::Rtl),
            RowStyle::new().padding(EdgeInsets::all(0)).overflow(Overflow::Scroll),
        );
        common::dense("root", [row, Node::button("after", "After")])
    });
    let right_end = |terminal: &TuiHarness| {
        let cells = terminal.node("line").unwrap().cells;
        cells.x + cells.width
    };
    assert_eq!(right_end(&terminal), 20);
    // The wheel, to the right: there is nothing there.
    terminal.send(b"\x1b[<67;4;1M");
    assert_eq!(terminal.node("row").unwrap().scroll.x, 0);
    // And to the left.
    terminal.send(b"\x1b[<66;4;1M");
    let scrolled = i32::try_from(terminal.node("row").unwrap().scroll.x).unwrap();
    assert!(scrolled > 0, "{}", terminal.text());
    assert_eq!(right_end(&terminal), 20 + scrolled / 8);
}

// U45 review, R11: a row whose content is higher than it scrolls down, and
// drew no bar though the documentation said it did.
#[test]
fn a_row_that_scrolls_down_has_its_bar_beside_the_content() {
    let (_, terminal) = launch(20, 6, |_| {
        let row = |key: &str, prefix: &'static str, count: i32| {
            // A row caps its children at its own height, but for a minimum.
            let inside = Node::column_with_layout(
                format!("{key}-in"),
                buttons(prefix, usize::try_from(count).unwrap()),
                LayoutStyle::new()
                    .width(SizeMode::Fill)
                    .constraints(Constraints::new().with_min_height(count.unsigned_abs() * 16)),
                ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
            );
            Node::row_with_layout(
                key,
                [inside],
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(3 * 16)),
                RowStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll),
            )
        };
        common::dense("root", [row("high", "wide", 9), row("low", "few", 2)])
    });
    for y in 0..3 {
        let text = row(&terminal, y);
        assert!(text.ends_with("]█") || text.ends_with("]│"), "{text:?}");
    }
    assert_eq!(terminal.node("wide-0").unwrap().cells.right(), 19);
    assert_eq!(terminal.node("few-0").unwrap().cells.right(), 20, "nothing to scroll to");
    assert!(row(&terminal, 3).ends_with(']'), "and no bar");
}

fn list_view(_: &str) -> Node {
    common::dense(
        "root",
        [
            Node::control_with_layout(
                "list",
                Control::ListBox {
                    items: (0..10).map(|n| format!("Item {n}")).collect(),
                    selected: Some(0),
                },
                LayoutStyle::new().height(SizeMode::Fixed(4 * 16)),
            ),
            Node::text_input("field", ""),
        ],
    )
}

// L6-F63: a list with a selection sprang back to it at the next paint.
#[test]
fn a_list_box_stays_where_the_wheel_left_it() {
    let (log, mut terminal) = launch(20, 6, list_view);
    let first = |terminal: &TuiHarness| {
        let text = row(terminal, 0);
        text.split("Item ").nth(1).and_then(|rest| rest.get(..1)?.parse::<usize>().ok()).unwrap()
    };
    assert_eq!(first(&terminal), 0);
    terminal.wheel(2, 1, true);
    assert_eq!(first(&terminal), 3);
    for _ in 0..3 {
        terminal.wheel(2, 1, true);
    }
    assert_eq!(first(&terminal), 6, "the last item is on the last row");
    terminal.wheel(2, 1, false);
    assert_eq!(first(&terminal), 3, "one notch back is one notch, however far past the end it was");
    // A render that chooses nothing new does not scroll it.
    terminal.click_key("field");
    terminal.type_text("x");
    assert_eq!(first(&terminal), 3);
    // A click takes the item under the pointer.
    terminal.click(2, 1);
    let chosen = log.borrow().iter().rev().find_map(|event| match event {
        Event::SelectionChanged { index, .. } => *index,
        _ => None,
    });
    assert_eq!(chosen, Some(4));
    // A key moves the cursor from where it is, and shows it.
    terminal.wheel(2, 1, false);
    terminal.wheel(2, 1, false);
    assert_eq!(first(&terminal), 0);
    terminal.press(KeyCode::ArrowDown, KeyModifiers::default());
    assert_eq!(first(&terminal), 2, "item 5 is on the last row:\n{}", terminal.text());
}

// L6-F64: a tab took no cell, so the text around it ran together and one
// Left press seemed to do nothing.
#[test]
fn a_tab_is_a_blank_and_the_caret_steps_over_it() {
    let (_, mut terminal) = launch(30, 3, |text| {
        common::dense(
            "root",
            [Node::label("label", "Name:\tValue"), Node::text_input("field", text)],
        )
    });
    assert_eq!(row(&terminal, 0).trim_end(), "Name: Value");
    terminal.click_key("field");
    terminal.paste("ab\tcd");
    assert_eq!(row(&terminal, 1).trim_end(), "ab cd");
    assert_eq!(terminal.model().value(NodeId::from_key("field")), "ab\tcd", "the value keeps it");
    for column in (0..5).rev() {
        terminal.press(KeyCode::ArrowLeft, KeyModifiers::default());
        assert_eq!(terminal.cursor(), ((column, 1), true));
    }
}

// L6-F43: the five spaces a snapshot joins tab labels with, inside one.
#[test]
fn a_tab_label_with_spaces_in_it_is_one_tab() {
    let (log, mut terminal) =
        launch(30, 2, |_| Node::tab_bar("tabs", ["a     b", "c"], 0, LayoutStyle::new()));
    // ` a     b `, a cell between, and ` c `.
    terminal.click(11, 0);
    let chosen = log.borrow().iter().find_map(|event| match event {
        Event::TabSelected { index, .. } => Some(*index),
        _ => None,
    });
    assert_eq!(chosen, Some(1), "{:?}", log.borrow());
}

// L6-F61, L6-F43: what an ancestor makes invisible is neither clicked nor
// focused, as it is not drawn.
#[test]
fn nothing_inside_a_transparent_container_takes_input() {
    let (_, mut terminal) = launch(30, 4, |_| {
        common::dense(
            "root",
            [
                Node::button("shown", "Shown"),
                common::dense("gone", [Node::button("inside", "Inside")]).with_opacity(0.0),
            ],
        )
    });
    assert!(!terminal.text().contains("Inside"));
    let inside = terminal.node("inside").unwrap();
    assert_ne!(
        terminal.model().hit_test(inside.cells.x, inside.cells.y),
        Some(NodeId::from_key("inside"))
    );
    assert!(!terminal.model().is_interactable(NodeId::from_key("inside")));
    for _ in 0..3 {
        terminal.press_tab();
        assert_eq!(terminal.focused_key().as_deref(), Some("shown"));
    }
}

/// Items twice as high as the list guesses, and as many `newer` ones before
/// item 0 as were asked for.
struct Feed {
    range: VirtualRange,
    newer: usize,
}

impl Component for Feed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange { first: 0, last_exclusive: 0 }, newer: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let items = (self.range.first..self.range.last_exclusive).map(|index| {
            let name = match index.checked_sub(self.newer) {
                Some(number) => format!("item {number}"),
                None => format!("newer {}", self.newer - index),
            };
            Node::label_with_layout(
                name.replace(' ', "-"),
                name,
                LayoutStyle::new().height(SizeMode::Fixed(2 * 16)),
            )
            .with_item_index(index)
        });
        let style = VirtualListStyle::new(50 + self.newer, ItemExtent::Estimated(16));
        Node::virtual_list("feed", style, items)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { .. } => self.newer += 1,
            _ => {}
        }
    }
}

/// The row each item shown starts on, and its number.
fn items_shown(terminal: &TuiHarness) -> Vec<(i32, i32)> {
    (0..8)
        .filter_map(|y| {
            let text = row(terminal, y);
            let number = text.split("item ").nth(1)?.split_whitespace().next()?.parse();
            Some((y, number.ok()?))
        })
        .collect()
}

/// How far the items shown both `before` and now moved down.
fn moved_down(before: &[(i32, i32)], terminal: &TuiHarness) -> i32 {
    let now = items_shown(terminal);
    let moves: Vec<i32> = now
        .iter()
        .filter_map(|(y, item)| {
            before.iter().find(|(_, before)| before == item).map(|(before, _)| y - before)
        })
        .collect();
    assert!(moves.iter().all(|by| *by == moves[0]), "from {before:?} to {now:?}");
    *moves.first().unwrap_or_else(|| panic!("no item stayed: {before:?} to {now:?}"))
}

// U45 review, R12 (probe 6): items measured for the first time above the
// viewport moved everything in it.
#[test]
fn scrolling_up_into_items_never_measured_moves_by_the_wheel_alone() {
    let mut terminal = TuiHarness::launch(common::window("feed"), 20, 8, || Feed::new(()));
    // In one read: past items that are never realized on the way.
    terminal.send(&b"\x1b[<65;4;4M".repeat(14));
    assert!(rows_scrolled(&terminal, "feed") > 30, "{}", terminal.text());
    let mut notches = 0;
    while rows_scrolled(&terminal, "feed") > 3 {
        let before = items_shown(&terminal);
        terminal.wheel(3, 3, false);
        assert_eq!(moved_down(&before, &terminal), 3, "{}", terminal.text());
        notches += 1;
        assert!(notches < 60, "the top is reached");
    }
    assert!(notches > 10, "{notches}");
}

// U45 review, R12: an item inserted above the viewport moved it.
#[test]
fn an_item_inserted_above_the_viewport_does_not_move_it() {
    let mut terminal = TuiHarness::launch(common::window("feed"), 20, 8, || Feed::new(()));
    for _ in 0..4 {
        terminal.wheel(3, 3, true);
    }
    let before = items_shown(&terminal);
    let click = Event::Click { target: NodeId::from_key("feed") };
    for _ in 0..3 {
        terminal.application_mut().dispatch_to_window(WindowId::PRIMARY, click.clone());
        terminal.settle();
        assert_eq!(moved_down(&before, &terminal), 0, "{}", terminal.text());
    }
}

// L6-F8, L6-F40: what the items measured was thrown away every frame, so
// they were placed by the estimate, over each other.
#[test]
fn a_virtual_list_keeps_what_its_items_measured() {
    let mut terminal = TuiHarness::launch(common::window("feed"), 20, 8, || Feed::new(()));
    for _ in 0..4 {
        let shown = items_shown(&terminal);
        assert_eq!(shown.len(), 4, "four items of two rows fill eight:\n{}", terminal.text());
        for pair in shown.windows(2) {
            assert_eq!((pair[1].0 - pair[0].0, pair[1].1 - pair[0].1), (2, 1), "{shown:?}");
        }
        terminal.wheel(3, 3, true);
    }
}

// U45 review, R6 (probe 7): a clipboard longer than the decoder holds was
// typed into the focused field from the limit on.
#[test]
fn a_clipboard_reply_too_long_to_hold_types_nothing() {
    let (_, mut terminal) =
        launch(30, 2, |text| common::dense("root", [Node::text_input("field", text)]));
    terminal.click_key("field");
    let mut reply = b"\x1b]52;c;".to_vec();
    reply.resize((1 << 20) + 5_000, b'A');
    reply.extend_from_slice(b"\x1b\\");
    for chunk in reply.chunks(4096) {
        terminal.terminal().send(chunk);
        terminal.session_mut().step(Some(Duration::ZERO));
    }
    terminal.settle();
    assert_eq!(terminal.model().value(NodeId::from_key("field")), "");
    terminal.type_text("ok");
    assert_eq!(terminal.model().value(NodeId::from_key("field")), "ok");
}

// L6-F53: a focus record inside a paste went into the pasted text.
#[test]
fn a_focus_change_during_a_paste_is_not_part_of_it() {
    let (_, mut terminal) =
        launch(30, 2, |text| common::dense("root", [Node::text_input("field", text)]));
    terminal.click_key("field");
    terminal.send(b"\x1b[200~before ");
    terminal.terminal().report_focus(false);
    terminal.settle();
    terminal.terminal().report_focus(true);
    terminal.send(b"after\x1b[201~");
    assert_eq!(terminal.model().value(NodeId::from_key("field")), "before after");
}

// L6-F35: two nodes with one identity left the last screen up for good;
// every backend ends the run instead.
#[test]
fn two_nodes_with_one_key_end_the_run() {
    let (_, mut terminal) = launch(30, 4, |text| {
        let mut children = vec![Node::text_input("field", text)];
        children.extend((0..text.len()).map(|_| Node::label("twice", "twice")));
        common::dense("root", children)
    });
    terminal.click_key("field");
    terminal.type_text("a");
    assert!(!terminal.session().is_finished());
    terminal.type_text("b");
    assert!(terminal.session().is_finished());
    let failure = terminal.session_mut().take_failure();
    assert!(
        matches!(failure, Some(SessionError::Tree(TreeError::DuplicateNodeId(id)))
            if id == NodeId::from_key("twice")),
        "{failure:?}"
    );
}

// L6-F46: a node scrolled out of view was clicked at the left edge.
#[test]
#[should_panic(expected = "has no cell on the screen to click")]
fn clicking_what_is_scrolled_out_of_view_fails() {
    let (_, mut terminal) = launch(20, 3, |_| column("list", 3, Overflow::Scroll, buttons("b", 9)));
    terminal.click_key("b-8");
}

// L6-F28: the terminal drew a masked field's text, and copied it.
#[test]
fn a_masked_field_shows_marks_and_keeps_its_text_to_itself() {
    let (log, mut terminal) =
        launch(30, 2, |text| common::dense("root", [Node::text_input("field", text).masked(true)]));
    let field = NodeId::from_key("field");
    let value_told = || {
        log.borrow().iter().rev().find_map(|event| match event {
            Event::TextChanged { value, .. } => Some(value.clone()),
            _ => None,
        })
    };
    terminal.click_key("field");
    terminal.type_text("hüter7");
    assert_eq!(value_told().as_deref(), Some("hüter7"), "the component is told what was typed");
    let hidden = |terminal: &TuiHarness| {
        assert!(row(terminal, 0).starts_with("••••••"), "{}", terminal.text());
        for shown in [
            terminal.text(),
            format!("{:?}", terminal.model()),
            format!("{:?}", terminal.node("field")),
        ] {
            assert!(!shown.contains("hüter7"), "{shown}");
        }
    };
    hidden(&terminal);
    assert_eq!(terminal.cursor(), ((6, 0), true), "the caret stands after the marks");
    terminal.press(KeyCode::Character('a'), CTRL);
    for code in ['c', 'x'] {
        terminal.press(KeyCode::Character(code), CTRL);
        assert!(!terminal.session().is_finished(), "Ctrl+{code} with a selection is the field's");
        assert_eq!(terminal.session().channel().local_clipboard(), None);
        assert_eq!(terminal.model().value(field), "hüter7");
    }
    hidden(&terminal);
    terminal.click(2, 0);
    terminal.type_text("X");
    assert_eq!(
        value_told().as_deref(),
        Some("hüXter7"),
        "a click stands between the marks it lands between"
    );
}

/// Keeps its window open until something is typed, and then asks for the
/// end.
struct Unsaved {
    windows: Option<WindowRequests>,
    unsaved: bool,
}

impl Component for Unsaved {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { windows: None, unsaved: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("unsaved", "unsaved")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let windows = self.windows.as_ref().expect("rendered before any event");
        match event {
            Event::WindowCloseRequested { window } if self.unsaved => windows.keep_open(window),
            Event::TextInput { .. } => {
                self.unsaved = false;
                windows.quit();
            }
            _ => {}
        }
    }
}

// L6-F38: the terminal closed the window whatever its component answered,
// and nothing but a key could end the run.
#[test]
fn a_component_keeps_its_window_open_and_ends_the_run() {
    let mut terminal = TuiHarness::launch(common::window("first"), 20, 3, || Unsaved::new(()));
    terminal.press(KeyCode::Character('c'), CTRL);
    assert!(!terminal.session().is_finished(), "unsaved work keeps the window open");

    let second =
        terminal.application_mut().open_window(Unsaved::new(()), common::window("second"), None);
    terminal.settle();
    assert_eq!(terminal.session().shown_window(), Some(second));
    terminal.press(KeyCode::Character('c'), CTRL);
    assert_eq!(terminal.session().shown_window(), Some(second), "it is kept open too");
    terminal.type_text("x");
    assert!(!terminal.session().is_finished(), "the first window's work is still unsaved");
    terminal.press(KeyCode::Character('c'), CTRL);
    assert_eq!(terminal.session().shown_window(), Some(WindowId::PRIMARY), "nothing keeps it");

    terminal.type_text("x");
    assert!(terminal.session().is_finished(), "asked for by the component");
    assert!(terminal.session_mut().take_failure().is_none());
}

// U45 review of the rebase, L2: what came in the same wait as the end asked
// for it again, saved again, or suspended and resumed what had ended.
#[test]
fn the_end_is_asked_for_and_told_once() {
    let cases: [(&[Signal], &[u8], usize); 5] = [
        (&[], b"\x03\x03", 1),
        (&[Signal::Terminate], b"\x03\x03", 0),
        (&[Signal::Terminate, Signal::Hangup], b"", 0),
        (&[Signal::Terminate, Signal::Suspend], b"", 0),
        (&[Signal::Terminate, Signal::Continue], b"", 0),
    ];
    for (signals, input, asked) in cases {
        let (log, mut terminal) = launch(20, 2, |_| Node::label("label", "label"));
        for signal in signals {
            terminal.terminal().signal(*signal);
        }
        terminal.send(input);
        assert!(terminal.session().is_finished());
        let log = log.borrow();
        let requests =
            log.iter().filter(|event| matches!(event, Event::WindowCloseRequested { .. })).count();
        assert_eq!(requests, asked, "{signals:?}");
        let told: Vec<Lifecycle> = log
            .iter()
            .filter_map(|event| match event {
                Event::Lifecycle(transition) => Some(*transition),
                _ => None,
            })
            .collect();
        assert_eq!(told, [Lifecycle::Terminating], "{signals:?}");
        assert_eq!(terminal.terminal().stops(), 0, "{signals:?}");
    }
}

/// A field, a button under it, and a command on Ctrl+S; logs what it hears, and keeps its window
/// open where it `keeps`.
struct Asked {
    log: common::Log,
    keeps: bool,
    windows: Option<WindowRequests>,
}

impl Component for Asked {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { log: common::Log::default(), keeps: false, windows: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        common::dense("root", [Node::text_input("field", ""), Node::button("button", "Press")])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        let save = Command::new(CommandId::new("asked.save"), "Save");
        context.command(save.shortcut(Shortcut::ctrl(KeyCode::Character('s'))));
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let (Event::WindowCloseRequested { window }, true) = (&event, self.keeps) {
            self.windows.as_ref().expect("rendered before any event").keep_open(*window);
        }
        self.log.borrow_mut().push(event);
    }
}

fn asked(keeps: bool) -> (common::Log, TuiHarness) {
    let log = common::Log::default();
    let shared = common::Log::clone(&log);
    let mut terminal = TuiHarness::launch(common::window("asked"), 20, 3, move || Asked {
        log: shared,
        keeps,
        ..Asked::new(())
    });
    terminal.click_key("field");
    (log, terminal)
}

// L4.1, found with the reference session: the key that ended the run was
// released, and what came in the same read was typed, after `Terminating`.
#[test]
fn no_input_is_heard_after_the_end() {
    let letter: &[u8] = b"x";
    let command = b"\x13";
    let pasted = b"\x1b[200~x\x1b[201~";
    let pressed = b"\x1b[<0;2;2M\x1b[<0;2;2m";
    let mut heard = Vec::new();
    for after in [b"", letter, command, pasted, pressed] {
        for ends in [Some(Signal::Terminate), None] {
            let (log, mut terminal) = asked(false);
            let input = match ends {
                Some(signal) => {
                    terminal.terminal().signal(signal);
                    after.to_vec()
                }
                None => [b"\x03", after].concat(),
            };
            terminal.send(&input);
            assert!(terminal.session().is_finished());
            let log = log.borrow();
            let end = Event::Lifecycle(Lifecycle::Terminating);
            let told = log.iter().position(|event| *event == end).expect("it was told");
            let late = log[told + 1..].iter().map(|event| format!("{ends:?}: {event:?}"));
            heard.extend(late);
        }
    }
    assert!(heard.is_empty(), "heard after the end:\n{}", heard.join("\n"));
}

// Ctrl+C asks, and a component that keeps its window open goes on hearing.
#[test]
fn a_run_that_is_kept_up_goes_on_hearing_its_input() {
    let (log, mut terminal) = asked(true);
    log.borrow_mut().clear();
    terminal.send(b"\x03x\x13");
    assert!(!terminal.session().is_finished());
    let heard: Vec<String> = log
        .borrow()
        .iter()
        .map(|event| format!("{event:?}").chars().take_while(char::is_ascii_alphabetic).collect())
        .collect();
    let first = ["KeyDown", "WindowCloseRequested", "KeyUp"];
    assert_eq!(heard, [&first[..], &["KeyDown", "TextChanged", "KeyUp", "Command"]].concat());
}

fn sizes(log: &common::Log) -> Vec<Size> {
    let size = |event: &Event| match event {
        Event::WindowResized { size, .. } => Some(*size),
        _ => None,
    };
    log.borrow().iter().filter_map(size).collect()
}

// L4.1, found with the reference session: the first size was told twice, and
// each stop told it again.
#[test]
fn a_size_is_told_where_it_changed() {
    let (log, mut terminal) = launch(20, 3, |_| Node::label("label", "a label"));
    let first = Size::new(160, 48);
    assert_eq!(sizes(&log), [first], "at the start");
    for signal in [Signal::Suspend, Signal::Continue] {
        terminal.signal(signal);
        assert_eq!(sizes(&log), [first], "{signal:?}");
    }
    terminal.resize(20, 3);
    assert_eq!(sizes(&log), [first], "the terminal said so, and has the size it had");
    terminal.resize(30, 3);
    assert_eq!(sizes(&log), [first, Size::new(240, 48)]);

    // One that opens later hears it once, and so does each at the next.
    let later = common::Log::default();
    let shown = Shown { log: common::Log::clone(&later), ..Shown::new(()) };
    terminal.application_mut().open_window(shown, common::window("second"), None);
    terminal.settle();
    assert_eq!(sizes(&later), [Size::new(240, 48)]);
    terminal.resize(20, 3);
    assert_eq!(sizes(&later), [Size::new(240, 48), first]);
    assert_eq!(sizes(&log), [first, Size::new(240, 48), first], "the one beneath too");
}

#[test]
fn a_stop_is_drawn_over_whole_and_its_new_size_told() {
    for signal in [Signal::Suspend, Signal::Continue] {
        let (log, mut terminal) = launch(20, 3, |_| Node::label("label", "a label"));
        let screen = |terminal: &TuiHarness| {
            terminal.terminal().with_emulator(|emulator| emulator.screen().text())
        };
        let before = screen(&terminal);
        assert!(before.contains("a label"), "{before}");
        // What the shell wrote meanwhile, at the size it had.
        terminal.terminal().with_emulator(|emulator| emulator.feed(b"\x1b[H\x1b[2Jshell"));
        terminal.signal(signal);
        assert_eq!(screen(&terminal), before, "{signal:?}");

        // The terminal says a size that changed meanwhile to the shell, not
        // to the process that is stopped.
        terminal.terminal().with_emulator(|emulator| emulator.resize(30, 4));
        terminal.signal(signal);
        let size = Size::new(240, 64);
        let last = [
            Event::WindowResized { window: WindowId::PRIMARY, size },
            Event::Lifecycle(Lifecycle::Resuming),
        ];
        assert!(log.borrow().ends_with(&last), "{signal:?}: {:?}", log.borrow());
        assert!(screen(&terminal).contains("a label"));
    }
}

// U51c, found by its reviewer: while the list is scrolled and not laid out
// again, its first item is as far right as a coordinate goes, and the column
// its bar takes there was added past that. The focus stayed where it was.
#[test]
fn a_container_with_a_bar_is_placed_as_far_away_as_a_coordinate_goes() {
    fn view(_: &str) -> Node {
        let sized = |width, height| {
            LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
        };
        let button = |key: String| Node::button_with_layout(key, "", sized(40, 16));
        let rows = (0..6).map(|n| button(format!("row-{n}")));
        let style = ColumnStyle::new().overflow(Overflow::Scroll);
        let first = Node::column_with_layout("first", rows, sized(80, 48), style);
        let count = 40_000_000;
        let items = [first.with_item_index(0), button("last".into()).with_item_index(count - 1)];
        let list = VirtualListStyle::new(count, ItemExtent::Fixed(80)).axis(Axis::Horizontal);
        let layout = sized(160, 64).direction(LayoutDirection::Rtl);
        Node::virtual_list_with_layout("list", list, layout, items)
    }
    let mut terminal =
        TuiHarness::launch(common::window("bar"), 40, 10, || Shown { view, ..Shown::new(()) });
    for _ in 0..7 {
        terminal.press_tab();
    }
    assert_eq!(terminal.focused_key().as_deref(), Some("last"));
    assert!(!terminal.node("last").unwrap().visible_cells.is_empty());
}

// U51c: a drag goes on after what it began on was scrolled away.
#[test]
fn a_drag_goes_on_over_a_node_as_far_away_as_a_coordinate_goes() {
    fn view(_: &str) -> Node {
        let wide = |width| LayoutStyle::new().width(SizeMode::Fixed(width));
        let held = Node::label_with_layout("held", "held", wide(80))
            .with_input(InputInterest::new().pointer());
        // A row scrolled a thousand million pixels, in one that is too.
        let row = |key: &str, first| {
            let far = Node::label_with_layout(format!("{key}-far"), "", wide(1_500_000_000));
            let end = Node::button_with_layout(format!("{key}-end"), "", wide(80));
            let style = RowStyle::new().gap(0).padding(EdgeInsets::all(0));
            let style = style.overflow(Overflow::Scroll);
            Node::row_with_layout(key, [first, far, end], wide(320), style)
        };
        row("outer", row("inner", held))
    }
    let log = common::Log::default();
    let shown = std::rc::Rc::clone(&log);
    let mut terminal = TuiHarness::launch(common::window("drag"), 40, 4, move || Shown {
        view,
        log: std::rc::Rc::clone(&shown),
        ..Shown::new(())
    });
    terminal.send(b"\x1b[<0;2;1M");
    terminal.press_tab();
    terminal.press_tab();
    assert_eq!(terminal.node("held").unwrap().window_rect.x, i32::MIN);
    terminal.send(b"\x1b[<32;40;1M");
    let moved = log.borrow().iter().any(|event| {
        matches!(event, Event::PointerMove { pointer, .. } if pointer.position().x == i32::MAX)
    });
    assert!(moved, "{:?}", log.borrow());
}

// Finding 16 of the terminal's review: a window that opened during a drag was
// asked for the end of a press it never had, and the first one heard of none.
#[test]
fn a_press_ends_in_the_window_it_began_in() {
    fn shown(log: &common::Log) -> Shown {
        let view: fn(&str) -> Node =
            |_| Node::label("held", "held").with_input(InputInterest::new().pointer());
        Shown { view, log: std::rc::Rc::clone(log), ..Shown::new(()) }
    }
    let (first, second) = (common::Log::default(), common::Log::default());
    let log = std::rc::Rc::clone(&first);
    let mut terminal = TuiHarness::launch(common::window("first"), 20, 3, move || shown(&log));
    terminal.send(b"\x1b[<0;2;1M");
    let opened =
        terminal.application_mut().open_window(shown(&second), common::window("second"), None);
    terminal.settle();
    assert_eq!(terminal.session().shown_window(), Some(opened));
    terminal.send(b"\x1b[<32;3;1M\x1b[<0;3;1m");
    let told = |log: &common::Log| -> Vec<&str> {
        let name = |event: &Event| match event {
            Event::PointerDown { .. } => Some("down"),
            Event::PointerMove { .. } => Some("move"),
            Event::PointerUp { .. } => Some("up"),
            Event::Click { .. } => Some("click"),
            _ => None,
        };
        log.borrow().iter().filter_map(name).collect()
    };
    assert_eq!(told(&first), ["down", "move", "up"]);
    assert!(told(&second).is_empty(), "{:?}", told(&second));
}

// U51c: with cells of one pixel, so may a cell be.
#[test]
fn the_list_of_a_select_as_far_away_as_a_cell_goes_is_beside_it() {
    let options = ["one".to_owned(), "two".to_owned()];
    let control = Control::Select { options: options.to_vec(), selected: None };
    let mut terminal = TuiHarness::launch(common::window("select"), 20, 10, || Shown {
        view: |_| Node::label("empty", ""),
        ..Shown::new(())
    });
    terminal.settle();
    let mut node = terminal.node("empty").unwrap();
    node.control = Some(control);
    let window = terminal.screen().bounds();
    let below = i32::MIN + node.cells.height;
    for (at, row) in [(i32::MAX, i32::MAX - 4), (i32::MIN, below)] {
        node.cells.y = at;
        let frame = popup_frame(&node, &options, window, Width::default());
        assert_eq!((frame.y, frame.height), (row, 4), "from {at}");
    }
}

/// A text target that draws its own caret, one cell on with each text.
struct OwnCaret {
    input: Option<InputRequests>,
    typed: i32,
}

impl Component for OwnCaret {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { input: None, typed: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let editor = column("editor", 2, Overflow::Clip, []).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
        );
        common::dense("root", [Node::label("above", "above"), editor])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::TextInput { .. } = event {
            self.typed += 1;
            let input = self.input.as_ref().expect("rendered before any event");
            input.set_caret_area("editor", Rect::new(8 * self.typed, 16, 1, 16));
        }
    }
}

// L6-F66: the terminal's input method opened at the node's corner, wherever
// the component drew its caret.
#[test]
fn the_cursor_stands_unseen_at_the_caret_a_component_draws() {
    let mut terminal = TuiHarness::launch(common::window("editor"), 20, 4, || OwnCaret::new(()));
    terminal.press_tab();
    assert_eq!(terminal.focused_key().as_deref(), Some("editor"));
    assert_eq!(terminal.cursor(), ((0, 1), false), "none was named yet");
    terminal.type_text("ab");
    assert_eq!(terminal.cursor(), ((2, 2), false));
    terminal.type_text(&"c".repeat(40));
    assert_eq!(terminal.cursor(), ((19, 2), false), "the nearest cell that shows");
}
