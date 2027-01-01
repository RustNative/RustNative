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
use rustnative_core::{
    Application, Component, ComponentContext, ComponentTree, Event, Node, NodeId, Size, Window,
};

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
        if let Event::TextChanged { value, .. } = event {
            self.password = value;
        }
    }
}

/// Spawns, on its first render, a local task that panics.
struct Doomed {
    spawned: bool,
}

impl Component for Doomed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { spawned: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("doomed", "doomed")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.spawned {
            self.spawned = true;
            context.spawn_local(async {
                let fail = true;
                assert!(!fail, "a task ended the run on purpose");
            });
        }
        self.view()
    }
}

// L3-F5, L3-F6
#[test]
fn reports_keep_no_typed_text_and_say_whether_the_panic_was_contained() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-crash-capture-{}", std::process::id()))
        .join("crashes");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&folder);
    // What a process left that ended while it wrote a report; the younger one
    // may be another process's that is still at it.
    rustnative_core::fs::private_directory(&folder).unwrap();
    let [left, young] = ["left.dmp.tmp", "young.dmp.tmp"].map(|name| folder.join(name));
    std::fs::write(&young, "half").unwrap();
    std::fs::File::create(&left).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    crash::install_in(folder.clone(), "1.0.0").unwrap();
    assert!(!left.exists() && young.exists(), "half a dump stays for an hour");
    std::fs::remove_file(young).unwrap();

    // A marker typed into a text input never reaches a report.
    let mut application = Application::new(Form::new(()), Window::new("Form", Size::new(0, 0)));
    application.dispatch(Event::TextChanged {
        target: NodeId::from_key("password"),
        value: MARKER.to_owned(),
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

    // A task's panic that nothing contains — no boundary, and a caller
    // that lets it end the run, as `PanicPolicy::Terminate` does — is a
    // crash, even though it was raised inside the task's own catch.
    let mut tree = ComponentTree::new(Doomed::new(()));
    let pumped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.pump_tasks()));
    assert!(pumped.is_err(), "the task's panic reached the caller");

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
    assert!(
        reports.iter().any(|report| !report.contained
            && report.message.contains("panicked in a task: a task ended the run on purpose")),
        "a task's panic that ended the run is a crash, not rate-limited: {reports:#?}"
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}
