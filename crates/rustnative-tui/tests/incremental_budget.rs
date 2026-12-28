//! L3.0.4 through the terminal backend (L3-F30): one click on one cell
//! costs about the same in a window ten times larger — whether it changes
//! the cell's text, re-renders a styled cell, or inserts and removes a
//! node beside it (U20b re-review 3) — through the
//! component runtime, the snapshot and diff, layout, the realization, the
//! paint, and the hit test. Work is counted in node visits
//! (`rustnative_core::perf::visit`), deterministic on any machine; a
//! whole-tree pass anywhere shows as visits growing with the window. A
//! flat list ten times longer, with and without every row declaring one
//! command, shows a parent's width and the command bookkeeping (U20b
//! re-review 4).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use rustnative_core::{
    ColumnStyle, Component, ComponentContext, EdgeInsets, Event, LayoutStyle, MotionPreference,
    Node, Overflow, RowStyle, SizeMode, classes, perf,
};
use rustnative_tui::TuiHarness;

/// What a click on a cell changes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// The button's text.
    Text,
    /// The text of a button styled by a class.
    Styled,
    /// Whether a label beside the button exists.
    Toggle,
}

/// A column of ten child blocks, or of ten cells at the bottom.
struct Block {
    props: (String, u32, Mode),
}

impl Component for Block {
    type Props = (String, u32, Mode);
    type Message = ();
    fn new(props: (String, u32, Mode)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(String, u32, Mode) {
        &self.props
    }
    fn set_props(&mut self, props: (String, u32, Mode)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (path, levels, mode) = &self.props;
        let children = (0..10)
            .map(|index| {
                let path = format!("{path}.{index}");
                if *levels == 1 {
                    context.child_with_props::<Cell, _>(
                        format!("c{index}"),
                        (path, *mode),
                        Cell::new,
                    )
                } else {
                    context.child_with_props::<Self, _>(
                        format!("b{index}"),
                        (path, levels - 1, *mode),
                        Self::new,
                    )
                }
            })
            .collect::<Vec<_>>();
        common::dense(path, children)
    }
}

/// A button whose text counts its clicks, the same length whatever the
/// count.
struct Cell {
    props: (String, Mode),
    clicks: u32,
}

impl Component for Cell {
    type Props = (String, Mode);
    type Message = ();
    fn new(props: (String, Mode)) -> Self {
        Self { props, clicks: 0 }
    }
    fn props(&self) -> &(String, Mode) {
        &self.props
    }
    fn set_props(&mut self, props: (String, Mode)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let (path, mode) = &self.props;
        let button = Node::button(format!("cell{path}"), format!("{path}#{}", self.clicks % 10));
        match mode {
            Mode::Text => button,
            Mode::Styled => button.with_class(classes!("font-semibold")),
            // A row of a fixed width, as tall as its button, so the label's
            // coming and going moves nothing outside it: the cost is the
            // insert or remove alone.
            Mode::Toggle => {
                let mut children = vec![button];
                if self.clicks % 2 == 1 {
                    children.push(Node::label(format!("note{path}"), "!"));
                }
                Node::row_with_layout(
                    format!("box{path}"),
                    children,
                    LayoutStyle::new().width(SizeMode::Fixed(480)),
                    RowStyle::default(),
                )
            }
        }
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

struct Root {
    props: (u32, Mode),
}

impl Component for Root {
    type Props = (u32, Mode);
    type Message = ();
    fn new(props: (u32, Mode)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(u32, Mode) {
        &self.props
    }
    fn set_props(&mut self, props: (u32, Mode)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (depth, mode) = self.props;
        let props = ("n".to_owned(), depth, mode);
        common::dense("root", [context.child_with_props::<Block, _>("top", props, Block::new)])
    }
}

/// The nodes in the window, and the node visits of the costliest of five
/// clicks on the first cell (most of the rest are below the bottom).
fn one_click(depth: u32, mode: Mode) -> (usize, usize) {
    let mut terminal =
        TuiHarness::launch(common::window("budget"), 80, 24, move || Root::new((depth, mode)));
    terminal.session_mut().set_motion_preference(MotionPreference::Reduced);
    terminal.settle();
    let nodes = terminal.model().nodes().count();
    let key = format!("celln{}", ".0".repeat(depth as usize));
    let cells = terminal.node(&key).expect("the first cell is shown").visible_cells;
    let (column, row) = (u16::try_from(cells.x).unwrap(), u16::try_from(cells.y).unwrap());
    let mut most = 0;
    for _ in 0..5 {
        let _before_this_click = perf::take_visits();
        terminal.click(column, row);
        most = most.max(perf::take_visits());
    }
    let text = terminal.node(&key).and_then(|node| node.text).unwrap_or_default();
    assert!(text.ends_with("#5"), "the clicks rendered: {text}");
    (nodes, most)
}

fn ten_times_larger(mode: Mode) {
    let (small_nodes, small) = one_click(3, mode);
    let (large_nodes, large) = one_click(4, mode);
    println!("{mode:?}: {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
    assert!(large_nodes > 9 * small_nodes);
    // Visits are counted in debug builds only.
    if cfg!(debug_assertions) {
        assert!(small > 0, "the click was counted");
        // Bounded by the click, not the window: a whole-tree pass would
        // make this about ten.
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(
            ratio <= 1.5,
            "{mode:?}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
}

#[test]
fn one_click_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    ten_times_larger(Mode::Text);
}

#[test]
fn one_click_on_a_styled_cell_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    ten_times_larger(Mode::Styled);
}

#[test]
fn one_click_that_inserts_or_removes_a_node_visits_about_as_many_in_a_window_ten_times_larger() {
    ten_times_larger(Mode::Toggle);
}

const SHARED: rustnative_core::CommandId = rustnative_core::CommandId::new("budget.shared");

/// One row of a flat list (U20b re-review 4): a button whose text counts
/// its clicks, which may declare the command every row declares.
struct ListRow {
    props: (usize, bool),
    clicks: u32,
}

impl Component for ListRow {
    type Props = (usize, bool);
    type Message = ();
    fn new(props: (usize, bool)) -> Self {
        Self { props, clicks: 0 }
    }
    fn props(&self) -> &(usize, bool) {
        &self.props
    }
    fn set_props(&mut self, props: (usize, bool)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (index, declares) = self.props;
        if declares {
            context.command(rustnative_core::Command::new(SHARED, "Shared"));
        }
        Node::button(format!("row{index}"), format!("row {index}#{}", self.clicks % 10))
    }
}

/// A flat list of rows: a parent whose width grows with the window.
struct List {
    props: (usize, bool),
}

impl Component for List {
    type Props = (usize, bool);
    type Message = ();
    fn new(props: (usize, bool)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(usize, bool) {
        &self.props
    }
    fn set_props(&mut self, props: (usize, bool)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (rows, declares) = self.props;
        let rows = (0..rows)
            .map(|index| {
                context.child_with_props::<ListRow, _>(
                    format!("r{index}"),
                    (index, declares),
                    ListRow::new,
                )
            })
            .collect::<Vec<_>>();
        Node::column("list", rows)
    }
}

/// The visits of the costliest of ten clicks on the fourth row of a list
/// of `rows`, one for each last digit of its count.
fn one_click_in_a_list(rows: usize, declares: bool) -> (usize, usize) {
    let mut terminal =
        TuiHarness::launch(common::window("budget"), 80, 24, move || List::new((rows, declares)));
    terminal.session_mut().set_motion_preference(MotionPreference::Reduced);
    terminal.settle();
    let nodes = terminal.model().nodes().count();
    let cells = terminal.node("row3").expect("the fourth row is shown").visible_cells;
    let (column, row) = (u16::try_from(cells.x).unwrap(), u16::try_from(cells.y).unwrap());
    let mut most = 0;
    for _ in 0..10 {
        let _before_this_click = perf::take_visits();
        terminal.click(column, row);
        most = most.max(perf::take_visits());
    }
    let text = terminal.node("row3").and_then(|node| node.text).unwrap_or_default();
    assert!(text.ends_with("#0"), "the clicks rendered: {text}");
    (nodes, most)
}

/// A click in a flat list ten times longer: a parent's width is not the
/// click's cost (U20b re-review 4), with or without every row declaring
/// the same command. Both ways: the smaller list costing more is a cost
/// that does not follow the click either (U20b re-review 5).
fn list_ten_times_longer(declares: bool) {
    let (small_nodes, small) = one_click_in_a_list(1_000, declares);
    let (large_nodes, large) = one_click_in_a_list(10_000, declares);
    println!(
        "list (declares: {declares}): {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits"
    );
    assert!(large_nodes > 9 * small_nodes);
    if cfg!(debug_assertions) {
        assert!(small > 0, "the click was counted");
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(
            (1.0 / 1.5..=1.5).contains(&ratio),
            "declares {declares}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
}

#[test]
fn one_click_in_a_list_ten_times_longer_visits_about_as_many_nodes() {
    list_ten_times_longer(false);
}

#[test]
fn one_click_in_a_list_whose_rows_declare_a_command_visits_about_as_many_nodes() {
    list_ten_times_longer(true);
}

/// A list of rows inside a container that scrolls, twenty rows high.
struct Scroller {
    rows: usize,
}

impl Component for Scroller {
    type Props = usize;
    type Message = ();
    fn new(rows: usize) -> Self {
        Self { rows }
    }
    fn props(&self) -> &usize {
        &self.rows
    }
    fn set_props(&mut self, rows: usize) {
        self.rows = rows;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let list = context.child_with_props::<List, _>("list", (self.rows, false), List::new);
        Node::column_with_layout(
            "scroller",
            [list],
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(20 * 16)),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll),
        )
    }
}

/// The nodes, the visits of the costliest of five notches of the wheel over
/// a scrolling container of `rows` rows, and those of the costliest of ten
/// clicks on a row that is in view then: the frame paints again, and nothing
/// but that row changed.
fn one_scroll_and_one_click(rows: usize) -> (usize, usize, usize) {
    let mut terminal =
        TuiHarness::launch(common::window("budget"), 80, 24, move || Scroller::new(rows));
    terminal.session_mut().set_motion_preference(MotionPreference::Reduced);
    terminal.settle();
    let nodes = terminal.model().nodes().count();
    let mut scrolled = 0;
    for _ in 0..5 {
        let _before_this_notch = perf::take_visits();
        terminal.wheel(5, 5, true);
        scrolled = scrolled.max(perf::take_visits());
    }
    let offset = terminal.node("scroller").expect("it is shown").scroll.y;
    assert!(offset > 0, "the wheel scrolled it");
    let (key, cells) = (0..rows)
        .map(|index| format!("row{index}"))
        .filter_map(|key| terminal.node(&key).map(|node| (key, node.visible_cells)))
        .find(|(_, cells)| !cells.is_empty())
        .expect("a row is in view");
    assert_ne!(key, "row0", "the first row was scrolled away");
    let (column, row) = (u16::try_from(cells.x).unwrap(), u16::try_from(cells.y).unwrap());
    let mut clicked = 0;
    for _ in 0..10 {
        let _before_this_click = perf::take_visits();
        terminal.click(column, row);
        clicked = clicked.max(perf::take_visits());
    }
    let text = terminal.node(&key).and_then(|node| node.text).unwrap_or_default();
    assert!(text.ends_with("#0"), "the clicks rendered: {text}");
    (nodes, scrolled, clicked)
}

/// L6-F40: a container of 16 000 rows took 83 ms to paint, because every
/// row scrolled away was asked about, and each asked about all the others.
/// What a frame paints is what is in view; a notch of the wheel moves every
/// row, and asks about each a fixed number of times.
#[test]
fn a_scrolled_container_ten_times_longer_paints_with_about_as_many_visits() {
    let (small_nodes, small_scroll, small) = one_scroll_and_one_click(1_000);
    let (large_nodes, large_scroll, large) = one_scroll_and_one_click(10_000);
    println!(
        "scrolled: {small_nodes} nodes: {small_scroll} visits a notch, {small} a click; \
         {large_nodes} nodes: {large_scroll} and {large}"
    );
    assert!(large_nodes > 9 * small_nodes);
    if cfg!(debug_assertions) {
        assert!(small > 0 && small_scroll > 0, "the work was counted");
        assert!(2 * large <= 3 * small, "a click: {small} visits, and {large} in the longer one");
        assert!(
            large_scroll <= 15 * small_scroll,
            "a notch: {small_scroll} visits, and {large_scroll} in the longer one"
        );
    }
}
