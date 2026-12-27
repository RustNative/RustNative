//! L3-F30 on the native backend: one click that changes one cell's text
//! — on a plain or a styled cell, or adding or removing a node beside it —
//! costs about the same in a window ten times larger — through the
//! component runtime, the snapshot and diff, layout, and every pass the
//! Win32 realization makes (accessibility, direction, scrolling, surfaces,
//! placement).
//!
//! Work is counted in node visits (`rustnative_core::perf::visit`): each
//! node a pass reads from the snapshot, and each node the runtime's walks
//! enter — deterministic, so the bound holds on any machine. A whole-tree
//! pass anywhere shows as visits growing with the window. A flat list ten
//! times longer, with and without every row declaring one command, shows a
//! parent's width and the command bookkeeping (U20b re-review 4).
//!
//! The windows are about 10^2 and 10^3 nodes, not 10^3 and 10^4: every
//! node here is a native control, and a process has at most 10 000 USER
//! objects (the headless witness, with no such quota, runs 10^3 and 10^4).

use rustnative_core::{
    Application, Component, ComponentContext, Event, LayoutStyle, Node, RowStyle, Size, SizeMode,
    Window, WindowId, classes, perf,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetParent, WM_COMMAND};

use super::harness::NativeHarness;
use super::util::{focus_window, focused_window};

/// What a click on a cell changes besides its text (U20b re-review 3).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Nothing else.
    Text,
    /// Its button is styled by a class.
    Styled,
    /// A label beside its button comes or goes.
    Toggle,
}

/// A container of ten child blocks, or of ten cells at the bottom.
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
        if levels % 2 == 0 {
            Node::row(path.as_str(), children)
        } else {
            Node::column(path.as_str(), children)
        }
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
            // A row of a fixed size, so the label's coming and going moves
            // nothing outside it: the cost is the insert or remove alone.
            Mode::Toggle => {
                let mut children = vec![button];
                if self.clicks % 2 == 1 {
                    children.push(Node::label(format!("note{path}"), "!"));
                }
                Node::row_with_layout(
                    format!("box{path}"),
                    children,
                    LayoutStyle::new().width(SizeMode::Fixed(300)).height(SizeMode::Fixed(40)),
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
        Node::column("root", [context.child_with_props::<Block, _>("top", props, Block::new)])
    }
}

/// The nodes in the window, and the node visits of the costliest of five
/// clicks on one cell deep down the third branch, with the keyboard in the
/// window itself: looking for the node that has it is no walk either.
fn one_click(depth: u32, mode: Mode) -> (usize, usize) {
    let mut application =
        Application::new(Root::new((depth, mode)), Window::new("budget", Size::new(4000, 3000)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let nodes = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.snapshot.len());
    let key = format!("celln{}", ".3".repeat(depth as usize));
    let control = harness.expect_control(WindowId::PRIMARY, &key);
    // SAFETY: `control` is a live control of this window.
    let parent = unsafe { GetParent(control) };
    let window = harness.hwnd(WindowId::PRIMARY);
    focus_window(window);
    let mut most = 0;
    for _ in 0..5 {
        let _before_this_click = perf::take_visits();
        // `BN_CLICKED` (0) in the high word, as `NativeHarness::click`
        // sends it, without its lookup, which reads the whole tree.
        harness.send(parent, WM_COMMAND, 0, control as isize);
        harness.pump();
        most = most.max(perf::take_visits());
    }
    assert_eq!(focused_window(), window, "the window had the keyboard throughout");
    let text = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime
            .renderer
            .snapshot
            .nodes()
            .find(|node| node.id.local_key().as_deref() == Some(key.as_str()))
            .and_then(|node| node.text.clone())
            .unwrap_or_default()
    });
    assert!(text.ends_with("#5"), "the clicks rendered: {text}");
    (nodes, most)
}

fn ten_times_larger(mode: Mode) {
    let (small_nodes, small) = one_click(2, mode);
    let (large_nodes, large) = one_click(3, mode);
    println!("{mode:?}: {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
    assert!(large_nodes > 9 * small_nodes);
    assert!(small > 0, "the click was counted");
    // Bounded by the click, not the window: a whole-tree pass would make
    // this about ten.
    #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
    let ratio = large as f64 / small as f64;
    assert!(
        ratio <= 1.5,
        "{mode:?}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
    );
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

/// The nodes in the window, and the visits of the costliest of ten clicks
/// on the fourth row of a list of `rows`, one for each last digit of its
/// count.
fn one_click_in_a_list(rows: usize, declares: bool) -> (usize, usize) {
    let mut application =
        Application::new(List::new((rows, declares)), Window::new("budget", Size::new(4000, 3000)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let nodes = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.snapshot.len());
    let control = harness.expect_control(WindowId::PRIMARY, "row3");
    // SAFETY: `control` is a live control of this window.
    let parent = unsafe { GetParent(control) };
    let mut most = 0;
    for _ in 0..10 {
        let _before_this_click = perf::take_visits();
        harness.send(parent, WM_COMMAND, 0, control as isize);
        harness.pump();
        most = most.max(perf::take_visits());
    }
    let text = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime
            .renderer
            .snapshot
            .nodes()
            .find(|node| node.id.local_key().as_deref() == Some("row3"))
            .and_then(|node| node.text.clone())
            .unwrap_or_default()
    });
    assert!(text.ends_with("#0"), "the clicks rendered: {text}");
    (nodes, most)
}

/// A click in a flat list ten times longer: a parent's width is not the
/// click's cost (U20b re-review 4), with or without every row declaring
/// the same command. Both ways: the smaller list costing more is a cost
/// that does not follow the click either (U20b re-review 5).
fn list_ten_times_longer(declares: bool) {
    let (small_nodes, small) = one_click_in_a_list(100, declares);
    let (large_nodes, large) = one_click_in_a_list(1_000, declares);
    println!(
        "list (declares: {declares}): {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits"
    );
    assert!(large_nodes > 9 * small_nodes);
    assert!(small > 0, "the click was counted");
    #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
    let ratio = large as f64 / small as f64;
    assert!(
        (1.0 / 1.5..=1.5).contains(&ratio),
        "declares {declares}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
    );
}

#[test]
fn one_click_in_a_list_ten_times_longer_visits_about_as_many_nodes() {
    list_ten_times_longer(false);
}

#[test]
fn one_click_in_a_list_whose_rows_declare_a_command_visits_about_as_many_nodes() {
    list_ten_times_longer(true);
}
