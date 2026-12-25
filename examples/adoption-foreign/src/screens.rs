//! The window's content, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use rustnative_core::{Alignment, Component, Event, LayoutStyle, Node, NodeId, SizeMode};

/// A button that shows and hides the two hosted controls.
pub struct Planner {
    showing: bool,
}

impl Component for Planner {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { showing: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        // Aligned to the start, so each keeps its natural width rather than
        // stretching across the column.
        let auto = LayoutStyle::new()
            .width(SizeMode::Auto)
            .height(SizeMode::Auto)
            .align_self(Alignment::Start);
        let mut children = vec![Node::button("toggle", if self.showing { "Hide" } else { "Show" })];
        if self.showing {
            children.push(Node::foreign("calendar", "month-calendar", auto));
            children.push(Node::foreign("picker", "date-picker", auto));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("toggle")) {
            self.showing = !self.showing;
        }
    }
}
