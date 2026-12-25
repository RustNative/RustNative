//! What the terminal budget scenarios show, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, ColumnStyle, Component, EdgeInsets, Event, KeyCode,
    LayoutStyle, Node, NodeId,
};

/// Forty rows of text, a button, and a field.
pub struct Screen {
    clicks: u32,
    text: String,
    generation: u32,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: 0, text: String::new(), generation: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![
            Node::label("clicks", format!("clicks {}", self.clicks)),
            Node::button("increment", "Increment"),
            Node::text_input("field", self.text.clone()).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::TextInput).name("Field").focusable(true),
            ),
        ];
        children.extend((0..36).map(|row| {
            Node::label(
                format!("row-{row}"),
                format!(
                    "row {row:>2} generation {:>6} — {}",
                    self.generation,
                    "the quick brown fox jumps over the lazy dog ".repeat(2)
                ),
            )
        }));
        Node::column_with_layout(
            "root",
            children,
            LayoutStyle::new(),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("increment") => self.clicks += 1,
            Event::TextChanged { value, .. } => self.text = value,
            Event::KeyDown { key: KeyCode::Function(5), .. } => self.generation += 1,
            _ => {}
        }
    }
}
