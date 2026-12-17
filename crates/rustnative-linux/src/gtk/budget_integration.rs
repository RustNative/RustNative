//! L3.0.4 through the GTK backend (L3-F30): one click on one cell costs
//! about the same in a window ten times larger — through the component
//! runtime, the snapshot and diff, layout, and every pass the GTK
//! realization makes (operations, accessibility, placement). Work is
//! counted in node visits (`rustnative_core::perf::visit`), deterministic
//! on any machine; a whole-tree pass anywhere shows as visits growing with
//! the window. Real widgets keep the windows at about 10^2 and 10^3 nodes,
//! as on Windows.

use gtk::prelude::*;
use rustnative_core::{
    Application, Component, ComponentContext, Event, Node, Size, Window, WindowId, perf,
};

use super::testing::{Harness, on_gtk};

/// A container of ten child blocks, or of ten cells at the bottom.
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
        Node::column("root", [context.child_with_props::<Block, _>("top", props, Block::new)])
    }
}

/// The nodes in the window, and the node visits of the costliest of five
/// clicks on one cell deep down the third branch.
fn one_click(depth: u32) -> (usize, usize) {
    let mut application =
        Application::new(Root::new(depth), Window::new("budget", Size::new(4000, 3000)));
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

#[test]
fn one_click_visits_about_as_many_nodes_in_a_window_ten_times_larger() {
    on_gtk(|| {
        let (small_nodes, small) = one_click(2);
        let (large_nodes, large) = one_click(3);
        println!("{small_nodes} nodes: {small} visits; {large_nodes} nodes: {large} visits");
        assert!(large_nodes > 9 * small_nodes);
        assert!(small > 0, "the click was counted");
        // Bounded by the click, not the window: a whole-tree pass would
        // make this about ten.
        #[expect(clippy::cast_precision_loss, reason = "counts far below 2^52")]
        let ratio = large as f64 / small as f64;
        assert!(ratio <= 1.5, "{small} visits at {small_nodes} nodes, {large} at {large_nodes}");
    });
}
