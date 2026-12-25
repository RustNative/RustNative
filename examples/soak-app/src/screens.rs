//! The screen the churn scenarios render, apart from the harness that drives
//! it, so that `rustnative-conformance/tests/a11y_lint.rs` can lint it too.

use std::sync::atomic::{AtomicU64, Ordering};

use rustnative_core::{Color, Component, Event, KeyCode, Node, VisualStyle};

/// Rounds of the scenario finished.
pub static OPS: AtomicU64 = AtomicU64::new(0);

/// A screen whose every frame (F5) has new node ids and new colours.
pub struct Churn {
    frame: u32,
}

impl Component for Churn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { frame: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        // A frame reaching the view is a round done.
        OPS.fetch_max(u64::from(self.frame), Ordering::Relaxed);
        let [red, green, blue, _] = self.frame.to_le_bytes();
        let rows = (0..16_u8)
            .map(|row| {
                Node::label(format!("item-{}-{row}", self.frame), format!("frame {}", self.frame))
                    .with_style(
                        VisualStyle::new()
                            .foreground(Color::rgb(red, green, blue ^ row))
                            .background(Color::rgb(blue, red ^ row, green)),
                    )
            })
            .collect::<Vec<_>>();
        Node::column(format!("root-{}", self.frame), rows)
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { key: KeyCode::Function(5), .. } = event {
            self.frame = self.frame.wrapping_add(1);
        }
    }
}
