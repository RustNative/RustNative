//! Crash reports are private and bounded (`docs/superpowers/plans/
//! 2026-10-15-layer-solidity.md` Tasks 0.3 and 0.10). Crash capture is
//! process-wide, so this file is one test in its own process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::path::Path;

use rustnative_core::crash;
use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window};

const MARKER: &str = "typed-secret-7f3a";

struct Form {
    password: String,
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { password: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "form",
            [Node::label("prompt", "Password"), Node::text_input("password", &self.password)],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::TextInput { text, .. } = event {
            self.password.push_str(&text);
        }
    }
}

// L3-F5, L3-F6
#[test]
fn reports_keep_no_typed_text_and_say_whether_the_panic_was_contained() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-crash-capture-{}", std::process::id()))
        .join("crashes");
    let _ = std::fs::remove_dir_all(&folder);
    crash::install_in(folder.clone(), "1.0.0");

    // A marker typed into a text input never reaches a report.
    let mut application = Application::new(Form::new(()), Window::new("Form", Size::new(0, 0)));
    application.dispatch(Event::TextInput {
        target: Some(NodeId::from_key("password")),
        text: MARKER.to_owned(),
    });
    assert!(application.view().contains_id(NodeId::from_key("password")));
    let path = crash::write_report("a host failure", None::<fn(&Path) -> bool>).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains(MARKER), "the typed text is in the report:\n{written}");
    assert!(written.contains("text_input"), "the tree's structure is kept:\n{written}");

    // Contained panics: one report, marked, then none within the interval.
    for message in ["contained on purpose", "contained again on purpose"] {
        let caught = rustnative_core::panic::catch(true, || -> () { panic!("{message}") });
        assert!(caught.is_err());
    }
    // A panic nothing contains is reported as a crash.
    let caught = std::panic::catch_unwind(|| -> () { panic!("uncontained on purpose") });
    assert!(caught.is_err());

    let reports = crash::reports(&folder);
    let contained = reports.iter().filter(|report| report.contained).collect::<Vec<_>>();
    assert_eq!(contained.len(), 1, "{reports:#?}");
    assert!(contained[0].message.contains("contained on purpose"));
    assert!(contained[0].dump.is_none());
    assert!(
        reports
            .iter()
            .any(|report| !report.contained && report.message.contains("uncontained on purpose")),
        "{reports:#?}"
    );
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}
