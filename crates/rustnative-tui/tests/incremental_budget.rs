//! L3.0.4 through the terminal backend (L3-F30): one click on one cell
//! costs about the same in a window ten times larger — through the
//! component runtime, the snapshot and diff, layout, the realization, the
//! paint, and the hit test. Work is counted in node visits
//! (`rustnative_core::perf::visit`), deterministic on any machine; a
//! whole-tree pass anywhere shows as visits growing with the window.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use rustnative_core::{Component, ComponentContext, Event, MotionPreference, Node, perf};
use rustnative_tui::TuiHarness;

/// A column of ten child blocks, or of ten cells at the bottom.
struct Block {
    props: (String, u32),
}

impl Component for Block {
    type Props = (String, u32);
    type Message = ();
    fn new(props: (String, u32)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(String, u32) {
        &self.props
    }
    fn set_props(&mut self, props: (String, u32)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (path, levels) = &self.props;
        let children = (0..10)
            .map(|index| {
                let path = format!("{path}.{index}");
                if *levels == 1 {
                    context.child_with_props::<Cell, _>(format!("c{index}"), path, Cell::new)
                } else {
                    context.child_with_props::<Self, _>(
                        format!("b{index}"),
                        (path, levels - 1),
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
    path: String,
    clicks: u32,
}

impl Component for Cell {
    type Props = String;
    type Message = ();
    fn new(path: String) -> Self {
        Self { path, clicks: 0 }
    }
    fn props(&self) -> &String {
        &self.path
    }
    fn set_props(&mut self, path: String) {
        self.path = path;
    }
    fn view(&self) -> Node {
        Node::button(format!("cell{}", self.path), format!("{}#{}", self.path, self.clicks % 10))
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

struct Root {
    depth: u32,
}

impl Component for Root {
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
        let props = ("n".to_owned(), self.depth);
        common::dense("root", [context.child_with_props::<Block, _>("top", props, Block::new)])
    }
}

/// The nodes in the window, and the node visits of the costliest of five
/// clicks on the first cell (most of the rest are below the bottom).
fn one_click(depth: u32) -> (usize, usize) {
    let mut terminal = TuiHarness::launch(common::window("budget"), 80, 24, || Root::new(depth));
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

#[test]
fn one_click_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    let (small_nodes, small) = one_click(3);
    let (large_nodes, large) = one_click(4);
    println!("{small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
    assert!(large_nodes > 9 * small_nodes);
    // Visits are counted in debug builds only.
    if cfg!(debug_assertions) {
        assert!(small > 0, "the click was counted");
        // Bounded by the click, not the window: a whole-tree pass would
        // make this about ten.
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(ratio <= 1.5, "{small} visits at {small_nodes} nodes, {large} at {large_nodes}");
    }
}
