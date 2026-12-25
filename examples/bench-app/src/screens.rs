//! What the budget scenarios show, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AnimatedProperty, Component, ComponentContext, Event,
    LayoutStyle, Node, SizeMode, Transition,
};

/// A typical form: a heading, forty labelled rows, and a counter.
pub struct Screen {
    clicks: u32,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = (0..40).map(|row| {
            Node::row(
                format!("row-{row}"),
                [
                    Node::label(format!("label-{row}"), format!("Field {row}")),
                    Node::text_input(format!("input-{row}"), "").with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput)
                            .labelled_by(format!("label-{row}"))
                            .focusable(true),
                    ),
                ],
            )
        });
        Node::column(
            "screen",
            [
                Node::label("heading", "Budget scenario"),
                Node::label("count", self.clicks.to_string()),
            ]
            .into_iter()
            .chain([Node::button("increment", "Increment")])
            .chain(rows),
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
}

/// A box whose width transitions each time a timer flips it.
#[cfg_attr(
    not(any(windows, target_os = "linux")),
    allow(dead_code, reason = "measured by the native scenarios")
)]
pub struct Animated {
    wide: bool,
}

impl Component for Animated {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { wide: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let width = if self.wide { 400 } else { 40 };
        Node::column(
            "stage",
            [Node::label_with_layout(
                "box",
                "moving",
                LayoutStyle::new().width(SizeMode::Fixed(width)),
            )
            .with_transition(AnimatedProperty::Size, Transition::new(Duration::from_millis(900)))],
        )
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.wide = !self.wide;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let delay = context.sleep(Duration::from_secs(1));
        context.spawn(delay);
        self.view()
    }
}

/// A component rendering a thousand rows, for the re-render cost.
pub struct List {
    generation: u32,
}

impl Component for List {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { generation: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "list",
            [Node::button("bump", "Bump")].into_iter().chain((0..1_000).map(|index| {
                Node::label(format!("row-{index}"), format!("{} {index}", self.generation))
            })),
        )
    }
    fn update(&mut self, _: Event) {
        self.generation += 1;
    }
}
