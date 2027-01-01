//! What crash capture costs an application that does not crash, and what a
//! report says of its view (L3-F30). Crash capture is process-wide, so this
//! file is one test in its own process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use rustnative_core::crash::{self, CrashReport};
use rustnative_core::perf::take_visits;
use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window};

const ROWS: usize = if cfg!(miri) { 20 } else { 200 };
/// The rows, their list, and the button.
const NODES: usize = ROWS + 3;

struct List {
    clicks: usize,
    breaks: bool,
}

impl Component for List {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { clicks: 0, breaks: false }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let rows = (0..ROWS).map(|row| {
            assert!(!self.breaks || row < ROWS / 2, "half way through a render");
            Node::label(format!("row-{row}"), format!("{row} of {}", self.clicks))
        });
        Node::column("root", [Node::button("click", "Click"), Node::column("rows", rows)])
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.clicks += 1,
            Event::DeepLink { .. } => self.breaks = true,
            _ => {}
        }
    }
}

fn report() -> CrashReport {
    let path: PathBuf = crash::write_report("a host failure", None::<fn(&Path) -> bool>).unwrap();
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn nodes(tree: Option<&str>) -> usize {
    tree.map_or(0, |tree| tree.matches("\"kind\"").count())
}

// L3-F30
#[test]
fn a_view_becomes_data_only_when_a_report_is_written() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-crash-view-{}", std::process::id()))
        .join("crashes");
    crash::install_in(folder.clone(), "1.0.0").unwrap();
    let mut application = Application::new(List::new(()), Window::new("List", Size::new(0, 0)));

    // Every node turned into data is counted, in a debug build.
    let mut counted = 0;
    for _ in 0..if cfg!(miri) { 5 } else { 50 } {
        application.dispatch(Event::Click { target: NodeId::from_key("click") });
        let _render = take_visits();
        assert!(application.view().contains_id(NodeId::from_key("rows")));
        counted += take_visits();
    }
    assert_eq!(counted, 0, "the renders turned that many nodes into data");
    let whole = report();
    assert_eq!(nodes(whole.tree.as_deref()), NODES, "{whole:#?}");
    let expected = if cfg!(debug_assertions) { NODES } else { 0 };
    assert_eq!(take_visits(), expected, "a report writes the view once");

    // A panic half way through a render: the view before it is whole.
    let broken = catch_unwind(AssertUnwindSafe(|| {
        application.dispatch(Event::DeepLink { url: "app:break".to_owned() });
    }));
    assert!(broken.is_err(), "the render broke");
    let reports = crash::reports(&folder);
    let found = reports.iter().find(|report| report.message.contains("half way")).unwrap();
    assert_eq!(nodes(found.tree.as_deref()), NODES, "{found:#?}");

    // A thread that never viewed anything says so, and does not wait for
    // the one that did.
    let elsewhere = std::thread::spawn(report).join().unwrap();
    assert_eq!(elsewhere.tree, None);

    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}
