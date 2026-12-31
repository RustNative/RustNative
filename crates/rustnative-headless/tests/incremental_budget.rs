//! L3.0.4 end to end (L3-F30): one event that changes one leaf costs the
//! same in a window ten times larger — through the component runtime, the
//! snapshot and diff, layout, and the headless backend's realization.
//!
//! Work is counted two ways, both deterministic for a build, so the bounds
//! hold on any machine: in heap allocations (a counting allocator), and in
//! node visits (`rustnative_core::perf::visit`: each node a pass reads from
//! the snapshot, and each node the runtime's walks enter), where a
//! whole-tree pass anywhere shows as visits growing with the window. The
//! time is printed beside them. A change that resizes its node reflows
//! whatever shares its space, which is more work and is budgeted
//! separately. A flat list ten times longer, with and without every row
//! declaring one command, shows a parent's width and the command
//! bookkeeping (U20b re-review 4).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustnative_core::{
    Component, ComponentContext, Event, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, RowStyle,
    Size, SizeMode, Window, classes, perf,
};
use rustnative_headless::HeadlessApp;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every call is passed straight to `System`, which upholds the
// `GlobalAlloc` contract; the counter is a relaxed atomic increment.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract, passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed through.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How deep the tree is and how a click changes a cell.
#[derive(Clone, Copy, PartialEq, Default)]
struct Shape {
    depth: u32,
    resize: bool,
    /// The block sits at a fixed width beside a row of three cells, and the
    /// first of those is clicked: what it moves is its row, not the block.
    split: bool,
    mode: Mode,
}

/// What a click on a cell changes besides its text (U20b re-review 3).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Mode {
    /// Nothing else.
    #[default]
    Text,
    /// Its button is styled by a class.
    Styled,
    /// A label beside its button comes or goes.
    Toggle,
}

/// A container of ten child blocks, or a cell at the bottom.
struct Block {
    props: BlockProps,
}

#[derive(Clone, PartialEq, Default)]
struct BlockProps {
    path: String,
    levels: u32,
    shape: Shape,
}

impl Component for Block {
    type Props = BlockProps;
    type Message = ();
    fn new(props: BlockProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &BlockProps {
        &self.props
    }
    fn set_props(&mut self, props: BlockProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let BlockProps { path, levels, shape } = &self.props;
        let children = (0..10)
            .map(|index| {
                let path = format!("{path}.{index}");
                if *levels == 1 {
                    context.child_with_props::<Cell, _>(
                        format!("c{index}"),
                        CellProps { path, resize: shape.resize, mode: shape.mode },
                        Cell::new,
                    )
                } else {
                    let props = BlockProps { path, levels: levels - 1, shape: *shape };
                    context.child_with_props::<Self, _>(format!("b{index}"), props, Self::new)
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

/// A button that counts its clicks.
struct Cell {
    props: CellProps,
    clicks: u32,
}

#[derive(Clone, PartialEq, Default)]
struct CellProps {
    path: String,
    resize: bool,
    mode: Mode,
}

impl Component for Cell {
    type Props = CellProps;
    type Message = ();
    fn new(props: CellProps) -> Self {
        Self { props, clicks: 0 }
    }
    fn props(&self) -> &CellProps {
        &self.props
    }
    fn set_props(&mut self, props: CellProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        // The same length whatever the count — a counter ticking — or, to
        // resize, one more character per click.
        let text = if self.props.resize {
            format!("{}{}", self.props.path, "!".repeat(self.clicks as usize))
        } else {
            format!("{}#{}", self.props.path, self.clicks % 10)
        };
        let button = Node::button("cell", text);
        match self.props.mode {
            Mode::Text => button,
            Mode::Styled => button.with_class(classes!("font-semibold")),
            // A row of a fixed size, so the label's coming and going moves
            // nothing outside it: the cost is the insert or remove alone.
            Mode::Toggle => {
                let mut children = vec![button];
                if self.clicks % 2 == 1 {
                    children.push(Node::label("note", "!"));
                }
                Node::row_with_layout(
                    "box",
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

/// The root: one block `depth` levels deep.
struct Root {
    shape: Shape,
}

impl Component for Root {
    type Props = Shape;
    type Message = ();
    fn new(shape: Shape) -> Self {
        Self { shape }
    }
    fn props(&self) -> &Shape {
        &self.shape
    }
    fn set_props(&mut self, shape: Shape) {
        self.shape = shape;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props =
            BlockProps { path: "n".to_owned(), levels: self.shape.depth, shape: self.shape };
        let block = context.child_with_props::<Block, _>("top", props, Block::new);
        if !self.shape.split {
            return Node::column("root", [block]);
        }
        let cells = ["g", "h", "i"].map(|path| {
            let props = CellProps { path: path.to_owned(), resize: true, mode: Mode::Text };
            context.child_with_props::<Cell, _>(path, props, Cell::new)
        });
        Node::row(
            "root",
            [
                Node::column_with_layout(
                    "fixed",
                    [block],
                    LayoutStyle::new().width(SizeMode::Fixed(3000)),
                    rustnative_core::ColumnStyle::default(),
                ),
                Node::row("flexible", cells),
            ],
        )
    }
}

/// The allocation counter is process-wide, so the cases run one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What one click on one cell cost.
struct Cost {
    /// Allocations of the most allocating of ten clicks.
    allocations: usize,
    /// Time of the slowest, and of the median click: the slowest is often
    /// the machine's doing.
    time: Duration,
    median: Duration,
    /// Nodes in the window.
    nodes: usize,
    /// Allocations of the last click, per node whose window rectangle it
    /// moved (at least one).
    per_moved: f64,
    /// How many nodes the last click moved.
    moved: usize,
    /// Node visits of the most visiting of ten clicks.
    visits: usize,
}

/// Clicks `target`, and fails unless that shows: a click that renders nothing
/// costs nothing either, and would pass every bound here. The text is compared
/// with the one before, for the count in it begins anew after ten clicks.
fn click(app: &mut HeadlessApp, target: NodeId, measured: impl FnOnce(&mut HeadlessApp)) {
    let text = |app: &HeadlessApp| app.realized().get(target).and_then(|node| node.text.clone());
    let before = text(app);
    measured(app);
    assert_ne!(text(app), before, "the click rendered");
}

fn one_click(depth: u32, resize: bool) -> Cost {
    click_in(Shape { depth, resize, split: false, mode: Mode::Text })
}

fn click_in(shape: Shape) -> Cost {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let depth = shape.depth;
    let mut app =
        HeadlessApp::launch(Window::new("budget", Size::new(4000, 3000)), move || Root::new(shape));
    let nodes = app.realized().nodes().count();
    // A cell deep down the third branch at every level, or the first of
    // the row beside the block.
    let prefix =
        if shape.split { "g".to_owned() } else { format!("n{}", ".3".repeat(depth as usize)) };
    let target: NodeId = app
        .realized()
        .nodes()
        .find(|node| node.text.as_deref().is_some_and(|text| text.starts_with(&prefix)))
        .expect("the target cell")
        .id;
    let (mut allocations, mut times, mut last, mut visits) = (0, Vec::new(), 0, 0);
    let rects = |app: &HeadlessApp| {
        app.realized().nodes().map(|node| (node.id, node.window_rect)).collect::<Vec<_>>()
    };
    let mut before_last = Vec::new();
    for round in 0..10 {
        if round == 9 {
            before_last = rects(&app);
        }
        click(&mut app, target, |app| {
            let before = ALLOCATIONS.load(Ordering::Relaxed);
            let _before_this_click = perf::take_visits();
            let started = Instant::now();
            app.dispatch(Event::Click { target });
            times.push(started.elapsed());
            visits = visits.max(perf::take_visits());
            last = ALLOCATIONS.load(Ordering::Relaxed) - before;
            allocations = allocations.max(last);
        });
    }
    let after: std::collections::HashMap<NodeId, rustnative_core::Rect> =
        rects(&app).into_iter().collect();
    let moved = before_last.iter().filter(|(id, rect)| after.get(id) != Some(rect)).count();
    #[allow(clippy::cast_precision_loss, reason = "counts far below 2^52")]
    let per_moved = last as f64 / moved.max(1) as f64;
    let (time, median) = slowest_and_median(times);
    Cost { allocations, time, median, nodes, per_moved, moved, visits }
}

fn slowest_and_median(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort_unstable();
    (
        times.last().copied().unwrap_or_default(),
        times.get(times.len() / 2).copied().unwrap_or_default(),
    )
}

fn ratio(small: usize, large: usize) -> f64 {
    #[allow(clippy::cast_precision_loss, reason = "counts far below 2^52")]
    let ratio = large as f64 / small.max(1) as f64;
    ratio
}

/// L3.0.4: a click that changes one cell's text without changing its size
/// costs at most 1.5 times as much among about 10^4 nodes as among about
/// 10^3 (`budgets/core.toml` `update_ratio_1e4_1e3`), end to end.
#[test]
fn one_click_costs_the_same_in_a_window_ten_times_larger() {
    let (small, large) = (one_click(3, false), one_click(4, false));
    println!(
        "same size: {} nodes {} allocations {} visits, slowest {:?} median {:?}; \
         {} nodes {} allocations {} visits, slowest {:?} median {:?}",
        small.nodes,
        small.allocations,
        small.visits,
        small.time,
        small.median,
        large.nodes,
        large.allocations,
        large.visits,
        large.time,
        large.median
    );
    assert!(large.nodes > 9 * small.nodes);
    // Visits are counted in debug builds only.
    assert!(
        !cfg!(debug_assertions) || small.visits > 0 && ratio(small.visits, large.visits) <= 1.5,
        "{} node visits at {} nodes, {} at {}",
        small.visits,
        small.nodes,
        large.visits,
        large.nodes
    );
    assert!(
        ratio(small.allocations, large.allocations) <= 1.5,
        "{} allocations at {} nodes, {} at {}",
        small.allocations,
        small.nodes,
        large.allocations,
        large.nodes
    );
}

/// A click that makes its cell wider changes how its row shares space, so
/// every sibling in that row moves and is laid out and placed again, with
/// everything inside it; that row's own width changes in turn, and so on up
/// while rows share space. How much moves depends on the screen — here the
/// top row's ten children, a tenth of the window each, all move — so the
/// budget is per node moved: a click costs what it moved, at most twice as
/// much per moved node in the larger window (`update_ratio_1e4_1e3` is for
/// a change that moves nothing).
#[test]
fn a_click_that_resizes_its_cell_costs_what_it_moves() {
    let (small, large) = (one_click(3, true), one_click(4, true));
    println!(
        "resize: {} nodes {} moved {:.1} allocations per moved node {:?}; \
         {} nodes {} moved {:.1} allocations per moved node {:?}",
        small.nodes,
        small.moved,
        small.per_moved,
        small.time,
        large.nodes,
        large.moved,
        large.per_moved,
        large.time
    );
    assert!(small.moved > 0 && large.moved > 0, "a wider cell moves its row");
    assert!(
        large.per_moved <= 2.0 * small.per_moved,
        "{:.1} allocations per moved node at {} nodes, {:.1} at {}",
        small.per_moved,
        small.nodes,
        large.per_moved,
        large.nodes
    );
}

/// A click that widens a cell in a row beside a fixed-width block moves
/// that row's few cells and nothing in the block, so a window ten times
/// larger moves as few and visits about as many nodes. A full relayout
/// would visit every node of the block.
#[test]
fn a_resize_that_moves_few_nodes_costs_those_few() {
    let small = click_in(Shape { depth: 3, resize: true, split: true, mode: Mode::Text });
    let large = click_in(Shape { depth: 4, resize: true, split: true, mode: Mode::Text });
    println!(
        "few moved: {} nodes {} moved {} visits; {} nodes {} moved {} visits",
        small.nodes, small.moved, small.visits, large.nodes, large.moved, large.visits
    );
    assert!(large.nodes > 9 * small.nodes);
    for cost in [&small, &large] {
        assert!(cost.moved > 0 && cost.moved < 10, "only the row moved: {}", cost.moved);
    }
    assert!(
        !cfg!(debug_assertions) || small.visits > 0 && ratio(small.visits, large.visits) <= 1.5,
        "{} vs {} node visits",
        small.visits,
        large.visits
    );
    assert!(ratio(small.allocations, large.allocations) <= 1.5);
}

/// The visits of one click in `mode` at 10^3 and 10^4 cells: bounded by
/// the click, not the window (U20b re-review 3).
fn visits_ten_times_larger(mode: Mode) {
    let small = click_in(Shape { depth: 3, mode, ..Shape::default() });
    let large = click_in(Shape { depth: 4, mode, ..Shape::default() });
    println!(
        "{mode:?}: {} nodes {} visits; {} nodes {} visits",
        small.nodes, small.visits, large.nodes, large.visits
    );
    assert!(large.nodes > 9 * small.nodes);
    if cfg!(debug_assertions) {
        assert!(small.visits > 0, "the click was counted");
        let ratio = ratio(small.visits, large.visits);
        assert!(
            ratio <= 1.5,
            "{mode:?}: {} visits at {} nodes, {} at {}",
            small.visits,
            small.nodes,
            large.visits,
            large.nodes
        );
    }
}

#[test]
fn one_click_on_a_styled_cell_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    visits_ten_times_larger(Mode::Styled);
}

#[test]
fn one_click_that_inserts_or_removes_a_node_visits_about_as_many_in_a_window_ten_times_larger() {
    visits_ten_times_larger(Mode::Toggle);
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

/// The costliest of ten clicks on the fourth row of a list of `rows`, one
/// for each last digit of its count (a digit can change the row's width):
/// its visits and its allocations, and each click's visits. Prints the
/// slowest and the median click's time.
fn one_click_in_a_list(rows: usize, declares: bool) -> (usize, usize, usize, Vec<usize>) {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = HeadlessApp::launch(Window::new("budget", Size::new(4000, 3000)), move || {
        List::new((rows, declares))
    });
    let nodes = app.realized().nodes().count();
    let target: NodeId = app
        .realized()
        .nodes()
        .find(|node| node.text.as_deref().is_some_and(|text| text.starts_with("row 3#")))
        .expect("the fourth row")
        .id;
    let (mut each, mut allocations, mut times) = (Vec::new(), 0, Vec::new());
    for _ in 0..10 {
        click(&mut app, target, |app| {
            let before = ALLOCATIONS.load(Ordering::Relaxed);
            let _before_this_click = perf::take_visits();
            let started = Instant::now();
            app.dispatch(Event::Click { target });
            let took = started.elapsed();
            each.push(perf::take_visits());
            allocations = allocations.max(ALLOCATIONS.load(Ordering::Relaxed) - before);
            times.push(took);
        });
    }
    let visits = each.iter().copied().max().unwrap_or(0);
    let (slowest, median) = slowest_and_median(times);
    println!("list of {rows}: slowest click {slowest:?}, median {median:?}");
    (nodes, visits, allocations, each)
}

/// A click in a flat list ten times longer: a parent's width is not the
/// click's cost (U20b re-review 4), with or without every row declaring
/// the same command. Both ways: the smaller list costing more is a cost
/// that does not follow the click either (U20b re-review 5), and so is an
/// allocation per row, from copying the list (L3-F30).
fn list_ten_times_longer(declares: bool) {
    let (small_nodes, small, small_allocations, small_each) = one_click_in_a_list(1_000, declares);
    let (large_nodes, large, large_allocations, large_each) = one_click_in_a_list(10_000, declares);
    println!(
        "list (declares: {declares}): {small_nodes} nodes {small} visits {small_allocations} allocations \
         {small_each:?}; {large_nodes} nodes {large} visits {large_allocations} allocations {large_each:?}"
    );
    assert!(large_nodes > 9 * small_nodes);
    if cfg!(debug_assertions) {
        assert!(small > 0, "the click was counted");
        assert!(
            ratio(small, large) <= 1.5 && ratio(large, small) <= 1.5,
            "declares {declares}: {small} visits at {small_nodes} nodes, {large} at {large_nodes}"
        );
    }
    assert!(
        ratio(small_allocations, large_allocations) <= 1.5
            && ratio(large_allocations, small_allocations) <= 1.5,
        "declares {declares}: {small_allocations} allocations at {small_nodes} nodes, \
         {large_allocations} at {large_nodes}"
    );
}

/// The visits of a Tab and a Shift+Tab in the middle of a list of `rows`.
fn tabs_in_a_list(rows: usize) -> usize {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = HeadlessApp::launch(Window::new("budget", Size::new(4000, 3000)), move || {
        List::new((rows, false))
    });
    for _ in 0..5 {
        app.tab();
    }
    let _before_these = perf::take_visits();
    app.tab();
    app.press(KeyCode::Tab, KeyModifiers { shift: true, ..KeyModifiers::default() });
    perf::take_visits()
}

/// L3-F30: Tab read every node of the window to find the next stop.
#[test]
fn tab_in_a_list_ten_times_longer_visits_about_as_many_nodes() {
    let (small, large) = (tabs_in_a_list(1_000), tabs_in_a_list(10_000));
    println!("tab: {small} visits in a list of 1000, {large} in one of 10000");
    if cfg!(debug_assertions) {
        assert!(small > 0, "the keys were counted");
        assert!(ratio(small, large) <= 1.5, "{small} visits, {large} in ten times the list");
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
