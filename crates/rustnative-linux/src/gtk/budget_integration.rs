//! L3.0.4 through the GTK backend (L3-F30): one click on one cell — on a
//! plain or a styled cell, or adding or removing a node beside it — costs
//! about the same in a window ten times larger — through the component
//! runtime, the snapshot and diff, layout, and every pass the GTK
//! realization makes (operations, accessibility, placement). Work is
//! counted in node visits (`rustnative_core::perf::visit`), deterministic
//! on any machine; a whole-tree pass anywhere shows as visits growing with
//! the window. Real widgets keep the windows at about 10^2 and 10^3 nodes,
//! as on Windows. A flat list ten times longer, with and without every row
//! declaring one command, shows a parent's width and the command
//! bookkeeping (U20b re-review 4).

use gtk::prelude::*;
use rustnative_core::{
    Application, Component, ComponentContext, Control, Event, LayoutStyle, Node, NodeId, RowStyle,
    Size, SizeMode, Window, WindowId, classes, perf,
};

use super::testing::{Harness, on_gtk};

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
        if levels.is_multiple_of(2) {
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
/// clicks on one cell deep down the third branch.
fn one_click(depth: u32, mode: Mode) -> (usize, usize) {
    let mut application =
        Application::new(Root::new((depth, mode)), Window::new("budget", Size::new(4000, 3000)));
    // SAFETY: `application` outlives `harness`, declared after it.
    let harness = unsafe { Harness::attach(&mut application) };
    let nodes = harness
        .with_registry(|registry| registry.windows[&WindowId::PRIMARY].renderer.snapshot.len());
    let key = format!("celln{}", ".3".repeat(depth as usize));
    let button = harness.expect_as::<gtk::Button>(&key);
    let mut most = 0;
    for _ in 0..5 {
        let _before_this_click = perf::take_visits();
        button.emit_clicked();
        harness.pump();
        most = most.max(perf::take_visits());
    }
    assert!(button.label().is_some_and(|label| label.ends_with("#5")), "the clicks rendered");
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
    on_gtk(|| ten_times_larger(Mode::Text));
}

#[test]
fn one_click_on_a_styled_cell_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    on_gtk(|| ten_times_larger(Mode::Styled));
}

#[test]
fn one_click_that_inserts_or_removes_a_node_visits_about_as_many_in_a_window_ten_times_larger() {
    on_gtk(|| ten_times_larger(Mode::Toggle));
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
    // SAFETY: `application` outlives `harness`, declared after it.
    let harness = unsafe { Harness::attach(&mut application) };
    let nodes = harness
        .with_registry(|registry| registry.windows[&WindowId::PRIMARY].renderer.snapshot.len());
    let button = harness.expect_as::<gtk::Button>("row3");
    let mut most = 0;
    for _ in 0..10 {
        let _before_this_click = perf::take_visits();
        button.emit_clicked();
        harness.pump();
        most = most.max(perf::take_visits());
    }
    assert!(button.label().is_some_and(|label| label.ends_with("#0")), "the clicks rendered");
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
    on_gtk(|| list_ten_times_longer(false));
}

#[test]
fn one_click_in_a_list_whose_rows_declare_a_command_visits_about_as_many_nodes() {
    on_gtk(|| list_ten_times_longer(true));
}

/// Three radio buttons, one of them chosen.
struct Choice {
    props: usize,
    chosen: usize,
}

impl Component for Choice {
    type Props = usize;
    type Message = ();
    fn new(props: usize) -> Self {
        Self { props, chosen: 0 }
    }
    fn props(&self) -> &usize {
        &self.props
    }
    fn set_props(&mut self, props: usize) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let radio = |at: usize| {
            let radio = Control::Radio { label: "A".into(), selected: at == self.chosen };
            Node::control(format!("radio{}.{at}", self.props), radio)
        };
        Node::column(format!("choice{}", self.props), [0, 1, 2].map(radio))
    }
    fn update(&mut self, event: Event) {
        if let Event::Toggled { target, on: true } = event {
            let of = |at: &usize| target == NodeId::from_key(&format!("radio{}.{at}", self.props));
            self.chosen = (0..3).find(of).unwrap_or(self.chosen);
        }
    }
}

struct Choices(usize);

impl Component for Choices {
    type Props = usize;
    type Message = ();
    fn new(groups: usize) -> Self {
        Self(groups)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, groups: usize) {
        self.0 = groups;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let groups = (0..self.0)
            .map(|group| {
                context.child_with_props::<Choice, _>(format!("c{group}"), group, Choice::new)
            })
            .collect::<Vec<_>>();
        Node::column("root", groups)
    }
}

// L6-F43 (3): every group of the window was put together again.
#[test]
fn a_choice_visits_as_many_nodes_however_many_groups_the_window_has() {
    /// The visits of the costliest of three choices in the fourth of
    /// `groups`.
    fn one_choice(groups: usize) -> usize {
        let mut application =
            Application::new(Choices(groups), Window::new("budget", Size::new(4000, 3000)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let radios =
            [1, 2, 0].map(|at| harness.expect_as::<gtk::CheckButton>(&format!("radio3.{at}")));
        let mut most = 0;
        for radio in &radios {
            let _before_this_choice = perf::take_visits();
            radio.set_active(true);
            harness.pump();
            most = most.max(perf::take_visits());
            let chosen = radios.iter().filter(|radio| radio.is_active()).collect::<Vec<_>>();
            assert_eq!(chosen, [radio], "one of a group");
        }
        most
    }
    on_gtk(|| {
        let (few, many) = (one_choice(10), one_choice(100));
        println!("10 groups: {few} visits; 100 groups: {many} visits");
        assert!(few > 0, "the choice was counted");
        // The window's own list of the groups is gone through once, which was
        // 122 for 90 more. Two more a group, for its container and one member,
        // would be 302.
        assert!(many < few + 180, "{few} visits in 10 groups, {many} in 100");
    });
}
