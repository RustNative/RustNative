//! The embedded subtree, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use rustnative_core::{Component, Event, Node, NodeId};

/// The Rust Native part: a counter.
pub struct Counter {
    count: u32,
}

impl Component for Counter {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("count", format!("Count: {}", self.count)),
                Node::button("increment", "Increment"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("increment")) {
            self.count += 1;
        }
    }
}
