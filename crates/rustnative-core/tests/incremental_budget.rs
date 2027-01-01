//! L3.0.4 in the core (L3-F30): one click on one cell costs about the same
//! in a tree ten times larger — through the component runtime (render,
//! splice, owners, visibility, commands, styles) and the snapshot update
//! and diff — whether it changes the cell's text, re-renders a cell styled
//! by a class, or inserts and removes a node beside it (U20b re-review 3).
//! Work is counted in node visits (`rustnative_core::perf::visit`), which
//! a whole-tree pass anywhere shows as visits growing with the tree. The
//! backends' witnesses add layout and realization on top.
//!
//! U20b re-review 4 adds the shapes a ten-ary tree cannot show: a click in
//! a flat list ten times longer (a clean parent's width), the same with
//! every row declaring one command (the command registry's bookkeeping),
//! a root environment change that no style reads, a resize that crosses
//! no breakpoint, and a provider changing a style key for its subtree.
//!
//! A long page with a button that it gave to the window's bar, where something
//! else on the page is clicked, costs what it does with the button in its place.
//!
//! Last, the one shape that content handed on makes dear: a page of cards, each
//! with a row in it, where a card and its row change in turn
//! (docs/invalidation.md, "Content").

#![cfg(feature = "markup")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::environment::keys;
use rustnative_core::{
    ColorScheme, Command, CommandId, Component, ComponentContext, ComponentTree, EnvKey, Event,
    LayoutStyle, Node, NodeId, Preference, PreferenceKey, RowStyle, SizeMode, TreeSnapshot,
    classes, perf,
};

/// The levels of the smaller of two trees: about a thousand nodes, or ten.
const LEVELS: u32 = if cfg!(miri) { 1 } else { 3 };
/// How often each is changed, the dearest time counting.
const TIMES: u32 = if cfg!(miri) { 2 } else { 5 };
/// The rows of the shorter of two lists.
const ROWS: usize = if cfg!(miri) { 18 } else { 1_000 };

/// What a click on a cell changes besides its text.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Nothing else.
    Text,
    /// Its button is styled by a class.
    Styled,
    /// A label beside its button comes or goes.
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
        Node::column(path.as_str(), children)
    }
}

/// A button whose text counts its clicks.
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

/// The nodes in the tree, and the node visits of the costliest of five
/// clicks on one cell deep down the fourth branch, each followed by the
/// snapshot's update.
fn one_click(depth: u32, mode: Mode) -> (usize, usize) {
    let mut tree = ComponentTree::new(Root::new((depth, mode)));
    let mut snapshot = TreeSnapshot::default();
    let _first = snapshot.update(&tree.view(), Some(tree.theme())).unwrap();
    let prefix = format!("n{}#", ".3".repeat(depth as usize));
    let target: NodeId = snapshot
        .nodes()
        .find(|node| node.text.as_deref().is_some_and(|text| text.starts_with(&prefix)))
        .expect("the target cell")
        .id;
    let mut most = 0;
    for _ in 0..TIMES {
        let _before_this_click = perf::take_visits();
        assert!(tree.dispatch(Event::Click { target }));
        let view = tree.view();
        let _diff = snapshot.update(&view, Some(tree.theme())).unwrap();
        most = most.max(perf::take_visits());
    }
    let text = snapshot.get(target).and_then(|node| node.text.clone()).unwrap_or_default();
    assert!(text.ends_with(&format!("#{TIMES}")), "the clicks rendered: {text}");
    (snapshot.len(), most)
}

fn ten_times_larger(mode: Mode) {
    let (small_nodes, small) = one_click(LEVELS, mode);
    let (large_nodes, large) = one_click(LEVELS + 1, mode);
    println!("{mode:?}: {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
    assert!(large_nodes > 9 * small_nodes);
    // Visits are counted in debug builds only.
    if cfg!(debug_assertions) {
        assert!(small > 0, "the click was counted");
        // Bounded by the click, not the tree: a whole-tree pass would make
        // this about ten. Miri's larger tree has twice the levels.
        let most = if cfg!(miri) { 2.0 } else { 1.5 };
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(
            ratio <= most,
            "{mode:?}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
}

#[test]
fn one_click_visits_about_as_many_nodes_in_a_tree_ten_times_larger() {
    ten_times_larger(Mode::Text);
}

#[test]
fn one_click_on_a_styled_cell_visits_about_as_many_nodes_in_a_tree_ten_times_larger() {
    ten_times_larger(Mode::Styled);
}

#[test]
fn one_click_that_inserts_or_removes_a_node_visits_about_as_many_in_a_tree_ten_times_larger() {
    ten_times_larger(Mode::Toggle);
}

/// Whether `large` visits are about `small`: within half again, with a few
/// visits of slack for a change so small that its count is a handful.
fn about(small: usize, large: usize) -> bool {
    #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
    let (small, large) = (small as f64, large as f64);
    large <= 1.5 * small + 16.0
}

const SHARED: CommandId = CommandId::new("budget.shared");

/// One row of a flat list: a button whose text counts its clicks, which
/// may declare the command every row declares.
struct Row {
    props: (usize, bool),
    clicks: u32,
}

impl Component for Row {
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
            context.command(Command::new(SHARED, "Shared"));
        }
        Node::button(format!("row{index}"), format!("row {index}#{}", self.clicks % 10))
    }
}

/// A flat list of `rows` rows.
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
                context.child_with_props::<Row, _>(format!("r{index}"), (index, declares), Row::new)
            })
            .collect::<Vec<_>>();
        Node::column("list", rows)
    }
}

/// The nodes and the costliest of ten clicks (every last digit of the
/// row's count) on the fourth row of a list of `rows`, each followed by
/// the snapshot's update.
fn one_click_in_a_list(rows: usize, declares: bool) -> (usize, usize) {
    let mut tree = ComponentTree::new(List::new((rows, declares)));
    let mut snapshot = TreeSnapshot::default();
    let _first = snapshot.update(&tree.view(), Some(tree.theme())).unwrap();
    let target: NodeId = snapshot
        .nodes()
        .find(|node| node.text.as_deref().is_some_and(|text| text.starts_with("row 3#")))
        .expect("the target row")
        .id;
    let mut most = 0;
    for _ in 0..2 * TIMES {
        let _before_this_click = perf::take_visits();
        assert!(tree.dispatch(Event::Click { target }));
        let view = tree.view();
        let _diff = snapshot.update(&view, Some(tree.theme())).unwrap();
        most = most.max(perf::take_visits());
    }
    let text = snapshot.get(target).and_then(|node| node.text.clone()).unwrap_or_default();
    assert!(text.ends_with(&format!("#{}", 2 * TIMES % 10)), "the clicks rendered: {text}");
    if declares {
        assert!(tree.commands().resolve(SHARED, &[]).is_some(), "the rows declare the command");
    }
    (snapshot.len(), most)
}

/// A click in a flat list ten times longer costs about the same, both
/// ways: neither a parent's width (U20b re-review 4) nor copying its list
/// (re-review 5) is the click's cost.
fn list_ten_times_longer(declares: bool) {
    let (small_nodes, small) = one_click_in_a_list(ROWS, declares);
    let (large_nodes, large) = one_click_in_a_list(10 * ROWS, declares);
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

/// A key no style reads.
const APPLICATION: EnvKey<u32> = EnvKey::new("budget.application", || 0);

/// What changes in the root environment.
#[derive(Clone, Copy, Debug)]
enum Change {
    /// A key no style reads.
    Unread,
    /// The window's width, crossing no breakpoint any style uses.
    Width,
}

/// The visits of five root environment changes to a styled tree of
/// `depth` levels, each followed by the snapshot's update.
fn environment_change(depth: u32, change: Change) -> (usize, usize) {
    let mut tree = ComponentTree::new(Root::new((depth, Mode::Styled)));
    let mut snapshot = TreeSnapshot::default();
    let _first = snapshot.update(&tree.view(), Some(tree.theme())).unwrap();
    let mut most = 0;
    for step in 1..=TIMES {
        let _before_this_change = perf::take_visits();
        match change {
            Change::Unread => tree.set_environment(&APPLICATION, step),
            Change::Width => tree.set_environment(&keys::WINDOW_WIDTH, 1_100 + step),
        }
        let view = tree.view();
        let _diff = snapshot.update(&view, Some(tree.theme())).unwrap();
        most = most.max(perf::take_visits());
    }
    (snapshot.len(), most)
}

fn environment_ten_times_larger(change: Change) {
    let (small_nodes, small) = environment_change(LEVELS, change);
    let (large_nodes, large) = environment_change(LEVELS + 1, change);
    println!(
        "{change:?}: {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits"
    );
    assert!(large_nodes > 9 * small_nodes);
    if cfg!(debug_assertions) {
        assert!(
            about(small, large),
            "{change:?}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
}

#[test]
fn a_root_environment_change_no_style_reads_costs_the_same_in_a_tree_ten_times_larger() {
    environment_ten_times_larger(Change::Unread);
}

#[test]
fn a_resize_that_crosses_no_breakpoint_costs_the_same_in_a_tree_ten_times_larger() {
    environment_ten_times_larger(Change::Width);
}

/// A panel that provides its own colour scheme to a small styled subtree,
/// toggled by its button.
struct Panel {
    dark: bool,
}

impl Component for Panel {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { dark: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.dark = !self.dark;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let scheme = if self.dark { ColorScheme::Dark } else { ColorScheme::Light };
        context.provide_env(&keys::COLOR_SCHEME, scheme);
        Node::column(
            "panel",
            [
                Node::button("panel-toggle", "toggle the panel"),
                Node::label("panel-text", "panel").with_class(classes!("dark:font-semibold")),
            ],
        )
    }
}

/// A styled tree of `depth` levels beside a panel.
struct Beside {
    depth: u32,
}

impl Component for Beside {
    type Props = u32;
    type Message = ();
    fn new(depth: u32) -> Self {
        Self { depth }
    }
    fn props(&self) -> &u32 {
        &self.depth
    }
    fn set_props(&mut self, depth: u32) {
        self.depth = depth;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = ("n".to_owned(), self.depth, Mode::Styled);
        let tree = context.child_with_props::<Block, _>("top", props, Block::new);
        let panel = context.child::<Panel>("panel");
        Node::column("beside", [tree, panel])
    }
}

/// The visits of the costliest of five toggles of the panel's scheme.
fn one_panel_toggle(depth: u32) -> (usize, usize) {
    let mut tree = ComponentTree::new(Beside::new(depth));
    let mut snapshot = TreeSnapshot::default();
    let _first = snapshot.update(&tree.view(), Some(tree.theme())).unwrap();
    let target: NodeId = snapshot
        .nodes()
        .find(|node| node.text.as_deref() == Some("toggle the panel"))
        .expect("the panel's button")
        .id;
    let mut most = 0;
    for _ in 0..TIMES {
        let _before_this_toggle = perf::take_visits();
        assert!(tree.dispatch(Event::Click { target }));
        let view = tree.view();
        let _diff = snapshot.update(&view, Some(tree.theme())).unwrap();
        most = most.max(perf::take_visits());
    }
    (snapshot.len(), most)
}

#[test]
fn a_provider_changing_a_style_key_costs_its_subtree_not_the_tree() {
    let (small_nodes, small) = one_panel_toggle(LEVELS);
    let (large_nodes, large) = one_panel_toggle(LEVELS + 1);
    println!("panel: {small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
    assert!(large_nodes > if cfg!(miri) { 7 } else { 9 } * small_nodes);
    if cfg!(debug_assertions) {
        assert!(small > 0, "the toggle was counted");
        assert!(
            about(small, large),
            "{small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
}

/// A card with a button of its own round what it is handed.
struct Card {
    props: (usize, Vec<Node>),
    clicks: u32,
}

impl Component for Card {
    type Props = (usize, Vec<Node>);
    type Message = ();
    fn new(props: (usize, Vec<Node>)) -> Self {
        Self { props, clicks: 0 }
    }
    fn props(&self) -> &(usize, Vec<Node>) {
        &self.props
    }
    fn set_props(&mut self, props: (usize, Vec<Node>)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let (index, content) = &self.props;
        let own = Node::button("own", format!("card {index}#{}", self.clicks));
        Node::column("card", std::iter::once(own).chain(content.iter().cloned()))
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

/// So many cards, each with a row.
struct Cards {
    cards: usize,
}

impl Component for Cards {
    type Props = usize;
    type Message = ();
    fn new(cards: usize) -> Self {
        Self { cards }
    }
    fn props(&self) -> &usize {
        &self.cards
    }
    fn set_props(&mut self, cards: usize) {
        self.cards = cards;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let cards = (0..self.cards).map(|index| {
            let row = (index, false);
            let row = context.child_with_props::<Row, _>(format!("r{index}"), row, Row::new);
            let card = (index, vec![row]);
            context.child_with_props::<Card, _>(format!("c{index}"), card, Card::new)
        });
        let cards = cards.collect::<Vec<_>>();
        Node::column("page", cards)
    }
}

/// The renders and the node visits of a click on the row in the fourth of so
/// many cards, of one on that card, which then has an old row in its props,
/// and of a second one on the card, which has not.
fn a_row_then_its_card(cards: usize) -> [(usize, usize); 3] {
    let mut tree = ComponentTree::new(Cards::new(cards));
    let button = |tree: &ComponentTree, label: &str| {
        let mut found = None;
        tree.view().visit(&mut |node, _, _| {
            if matches!(node, Node::Button(button) if button.text().starts_with(label)) {
                found = Some(node.id());
            }
        });
        found.expect("the button")
    };
    let mut last = [(0, 0); 3];
    for turn in 1..=if cfg!(miri) { 1 } else { 3 } {
        last = ["row 3#", "card 3#", "card 3#"].map(|label| {
            let target = button(&tree, label);
            let _before_this_click = perf::take_visits();
            assert!(tree.dispatch(Event::Click { target }));
            (tree.last_render_log().len(), perf::take_visits())
        });
        // Neither is shown as it was.
        let _ = button(&tree, &format!("row 3#{turn}"));
        let _ = button(&tree, &format!("card 3#{}", 2 * turn));
    }
    last
}

#[test]
fn a_card_and_its_content_cost_their_page_a_render_only_in_turn() {
    let cards = if cfg!(miri) { 5 } else { 100 };
    let few = a_row_then_its_card(cards);
    let many = a_row_then_its_card(10 * cards);
    println!("{cards} cards: {few:?}; ten times as many: {many:?}");
    // The row alone; the page, which hands it on as it is, and the card; the
    // card alone.
    assert_eq!(many.map(|(renders, _)| renders), [1, 2, 1]);
    if cfg!(debug_assertions) {
        for at in [0, 2] {
            assert!(few[at].1 > 0, "the click was counted");
            assert!(about(few[at].1, many[at].1), "{few:?}, {many:?}");
        }
        // A render of the page itself: five visits for each card.
        assert!(many[1].1 <= 6 * 10 * cards, "{many:?}");
    }
}

/// Where a long page has its button.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Button {
    InPlace,
    /// In the window's bar, by a preference.
    InTheBar,
    /// Nowhere: the page asks for it and leaves it out.
    LeftOut,
}

#[derive(Clone, Debug, PartialEq)]
struct Bar(Vec<Node>);

impl Preference for Bar {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const BAR: PreferenceKey<Bar> = PreferenceKey::new("budget.bar");

/// The window, its page with two counters and as many lines, or a counter.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Long {
    Window(Button, usize),
    Page(Button, usize),
    Counter,
}

struct LongPart {
    props: Long,
    clicks: u32,
}

impl Component for LongPart {
    type Props = Long;
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, clicks: 0 }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {
        self.clicks += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (place, lines) = match self.props {
            Long::Window(place, lines) => {
                let bar = context.preference(&BAR).map_or_else(Vec::new, |bar| bar.0);
                let page = context.child_with_props("page", Long::Page(place, lines), Self::new);
                return Node::column("window", [Node::row("bar", bar), page]);
            }
            Long::Page(place, lines) => (place, lines),
            Long::Counter => {
                return Node::column("counter", [Node::button("count", self.clicks.to_string())]);
            }
        };
        let form = context.child_with_props("form", Long::Counter, Self::new);
        let button = context.child_with_props("button", Long::Counter, Self::new);
        let mut all = vec![form];
        match place {
            Button::InPlace => all.push(button),
            Button::InTheBar => context.prefer(&BAR, Bar(vec![button])),
            Button::LeftOut => {}
        }
        all.extend((0..lines).map(|line| Node::label(format!("line-{line}"), "line")));
        Node::column("page", all)
    }
}

/// The visits of the dearest of some clicks on the form of a page of `lines`
/// lines, which has nothing to do with the button.
fn one_click_in_a_long_page(lines: usize, button: Button) -> usize {
    let mut tree = ComponentTree::new(LongPart::new(Long::Window(button, lines)));
    let target = tree.find_node(Some("main/page/form"), "count").expect("the form's button");
    let mut most = 0;
    for _ in 0..TIMES {
        let _before_this_click = perf::take_visits();
        assert!(tree.dispatch(Event::Click { target }));
        most = most.max(perf::take_visits());
        assert_eq!(tree.last_render_log().len(), 1, "{button:?}: the form alone");
    }
    most
}

#[test]
fn one_click_in_a_long_page_that_gave_a_button_away_visits_no_line_of_it() {
    let lines = if cfg!(miri) { 30 } else { 3_000 };
    let all = [Button::InPlace, Button::InTheBar, Button::LeftOut];
    let all = all.map(|button| one_click_in_a_long_page(lines, button));
    println!("{lines} lines: in place, in the bar and left out {all:?} visits");
    if cfg!(debug_assertions) {
        assert!(all.iter().all(|visits| (1..150).contains(visits)), "{lines} lines: {all:?}");
    }
}
