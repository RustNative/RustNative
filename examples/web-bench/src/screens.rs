//! The routes the web budget scenarios measure, apart from the host code that shows them, so that
//! `rustnative-conformance/tests/a11y_lint.rs` can lint them too.

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_web::Client;

#[rustnative_web::client]
pub mod counter {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// A counter.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Counter {
        /// The count.
        pub count: i32,
    }

    impl Counter {
        /// Counts clicks.
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            if let Event::Click { target } = event {
                if target == NodeId::from_key("add") {
                    self.count += 1;
                }
            }
        }

        /// The count and a button.
        #[must_use]
        pub fn view(&self) -> Node {
            Node::row(
                "counter",
                [Node::label("count", format!("{}", self.count)), Node::button("add", "Add")],
            )
        }
    }
}

#[rustnative_web::client]
pub mod heavy {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    /// A report with a lot of logic: what an unrelated heavy route runs.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Report {
        /// Its rows.
        pub rows: Vec<String>,
        /// Its filter.
        pub filter: String,
    }

    impl Report {
        /// Filters, sorts, and edits.
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            match event {
                Event::TextChanged { target, value } if target == NodeId::from_key("filter") => {
                    self.filter = value;
                }
                Event::Click { target } if target == NodeId::from_key("sort") => self.rows.sort(),
                Event::Click { target } if target == NodeId::from_key("reverse") => {
                    self.rows.reverse()
                }
                Event::Click { target } if target == NodeId::from_key("add") => {
                    let next = format!(
                        "row {} of {}",
                        self.rows.len() + 1,
                        self.filter.trim().to_uppercase()
                    );
                    self.rows.push(next);
                }
                Event::Click { target } if target == NodeId::from_key("dedup") => self.rows.dedup(),
                Event::Click { target } if target == NodeId::from_key("clear") => self.rows.clear(),
                _ => {}
            }
        }

        /// The filtered rows and a summary.
        #[must_use]
        pub fn view(&self) -> Node {
            let shown: Vec<&String> =
                self.rows.iter().filter(|row| row.contains(self.filter.as_str())).collect();
            let longest = shown.iter().map(|row| row.chars().count()).max().unwrap_or(0);
            let total: usize = shown.iter().map(|row| row.len()).sum();
            Node::column(
                "report",
                [
                    Node::text_input("filter", self.filter.clone()).with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput)
                            .name("Filter")
                            .focusable(true),
                    ),
                    Node::row(
                        "actions",
                        ["sort", "reverse", "add", "dedup", "clear"]
                            .map(|key| Node::button(key, key)),
                    ),
                    Node::label(
                        "summary",
                        format!("{} shown, longest {longest}, {total} bytes", shown.len()),
                    ),
                    Node::column(
                        "rows",
                        shown
                            .iter()
                            .enumerate()
                            .map(|(index, row)| Node::label(format!("r{index}"), (*row).clone())),
                    ),
                ],
            )
        }
    }
}

/// A route: the counter (home), or a heavy report.
pub struct Route(pub bool);

impl Component for Route {
    type Props = bool;
    type Message = ();
    fn new(home: bool) -> Self {
        Self(home)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, home: bool) {
        self.0 = home;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = if self.0 {
            context.child_with_props::<Client<counter::Counter>, _>(
                "counter",
                counter::Counter::default(),
                Client::new,
            )
        } else {
            context.child_with_props::<Client<heavy::Report>, _>(
                "report",
                heavy::Report::default(),
                Client::new,
            )
        };
        Node::column("page", [Node::label("title", if self.0 { "Home" } else { "Report" }), island])
    }
}
