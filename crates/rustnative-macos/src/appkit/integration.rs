//! The tree, rendered with real controls in a real window.

use objc2_app_kit::{NSButton, NSTextField};
use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window, WindowId};

use super::testing::{Harness, on_main};

struct Counter {
    count: i32,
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
            vec![
                Node::label("count", format!("Count: {}", self.count)),
                Node::button("more", "Increment"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if event.target() == Some(NodeId::from_key("more")) {
            self.count += 1;
        }
    }
}

#[test]
fn a_click_on_the_systems_button_changes_the_systems_label() {
    on_main(|main| {
        let window = Window::new("Counter", Size::new(320, 200));
        let mut application = Application::new(Counter { count: 0 }, window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let label = harness.native::<NSTextField>("count");
        assert_eq!(label.stringValue().to_string(), "Count: 0");
        let button = harness.native::<NSButton>("more");
        let (words, press) = (label.frame(), button.frame());
        assert!(words.size.height > 10.0 && press.size.width > 60.0, "{words:?} {press:?}");
        assert!(press.origin.y >= words.size.height, "{words:?} {press:?}");
        // SAFETY: nobody reads the sender.
        unsafe { button.performClick(None) };
        harness.pump();
        assert_eq!(label.stringValue().to_string(), "Count: 1");
        assert!(!harness.finished());
        assert!(harness.object(WindowId::PRIMARY, "more", |_| ()).is_some());
    });
}
