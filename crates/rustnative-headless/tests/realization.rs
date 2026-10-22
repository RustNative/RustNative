//! The headless backend realizes by applying the diff's operations, as a
//! native backend does, so a change the diff cannot see is a change the
//! realized model does not show (L4-F1, which once hid L3-F1).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Component, Control, Cursor, Event, Node, NodeId, Size,
    Window,
};
use rustnative_headless::{HeadlessApp, Query};

/// Each click changes fields only `control`, `cursor`, `shared_id`, or
/// `foreign` carry — what L3-F1's diff could not see.
#[derive(Default)]
struct Blind {
    clicks: u32,
}

impl Component for Blind {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let second = self.clicks > 0;
        let named = AccessibilityInfo::new(AccessibilityRole::CheckBox).name("Remember me");
        Node::column(
            "root",
            [
                Node::button("go", "Go"),
                Node::select("fruit", ["Apple", if second { "Plum" } else { "Pear" }], Some(0)),
                Node::checkbox("remember", "Remember", second).with_accessibility(named),
                Node::label("hint", "hint").with_cursor(if second {
                    Cursor::Pointer
                } else {
                    Cursor::Default
                }),
                Node::foreign(
                    "embed",
                    if second { "clock" } else { "calendar" },
                    rustnative_core::LayoutStyle::new(),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("go")) {
            self.clicks += 1;
        }
    }
}

#[test]
fn a_change_only_a_control_carries_reaches_the_realized_model() {
    let mut app = HeadlessApp::launch(Window::new("blind", Size::new(400, 400)), || Blind::new(()));
    app.click(&Query::key("go")).unwrap();
    let fruit = app.find(&Query::key("fruit")).unwrap();
    assert!(
        matches!(&fruit.control, Some(Control::Select { options, .. }) if options[1] == "Plum"),
        "{:?}",
        fruit.control
    );
    let remember = app.find(&Query::key("remember")).unwrap();
    assert!(matches!(remember.control, Some(Control::Checkbox { checked: true, .. })));
    let snapshot = app.realized().snapshot();
    let hint = snapshot.get(NodeId::from_key("hint")).unwrap();
    assert_eq!(hint.cursor, Some(Cursor::Pointer));
    let embed = snapshot.get(NodeId::from_key("embed")).unwrap();
    assert_eq!(embed.foreign.as_deref(), Some("clock"));
}
