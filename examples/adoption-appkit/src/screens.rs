//! The embedded subtree, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use rustnative_core::{Component, Event, LayoutStyle, Node, NodeId, SizeMode};

/// The Rust Native part: a planner panel that shows the host's
/// calendar and counts the days planned.
pub struct Planner {
    planned: u32,
}

impl Component for Planner {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { planned: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "planner",
            [
                Node::label("planned", format!("Days planned: {}", self.planned)),
                Node::button("plan", "Plan this day"),
                // The host's own calendar, adopted as a leaf.
                Node::foreign(
                    "calendar",
                    "host-calendar",
                    LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(220)),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("plan")) {
            self.planned += 1;
        }
    }
}
