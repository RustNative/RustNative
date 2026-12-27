//! Background work that fails after a boundary removed its component leaves
//! a contained report and a line in the error log, as the failure it is a
//! part of did (U51c review 2). Crash capture, its rate limit and the log
//! are process-wide, so this file is one test in its own process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use rustnative_core::crash;
use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, Scheduler, Services,
    SupervisionPolicy, Theme,
};

thread_local! {
    /// Which of the two pieces of work have failed by now.
    static FAILING: Cell<u8> = const { Cell::new(0) };
}

static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Fetches;

impl Component for Fetches {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for (nth, message) in [(1, "early on purpose"), (2, "late on purpose")] {
            let _work = context.background().spawn_local(std::future::poll_fn(move |cx| {
                assert!(FAILING.with(Cell::get) < nth, "{message}");
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }));
        }
        self.view()
    }
}

struct Screen;

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.boundary::<Fetches>("guarded", (), SupervisionPolicy::Isolate, |failure| {
            Node::label("fallback", failure.message.clone())
        })
    }
}

#[test]
fn a_panic_after_the_boundary_removed_the_component_is_reported_as_contained() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-late-crash-{}", std::process::id()))
        .join("crashes");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&folder);
    rustnative_core::log::set_error_log(|line| LOGGED.lock().unwrap().push(line.to_owned()));

    let mut tree = ComponentTree::with_scheduler(
        Screen,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(ManualExecutor::new())),
    );
    FAILING.with(|failing| failing.set(1));
    tree.pump_tasks();
    // Only now, as one contained report a minute is written: it is the late
    // one's.
    crash::install_in(folder.clone(), "1.0.0").unwrap();
    FAILING.with(|failing| failing.set(2));
    let pumped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.pump_tasks()));
    assert!(pumped.is_ok(), "the boundary contained it");

    let reports = crash::reports(&folder);
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert!(reports[0].contained, "{reports:#?}");
    assert!(reports[0].message.contains("late on purpose"), "{reports:#?}");
    let logged = LOGGED.lock().unwrap().clone();
    for message in ["early on purpose", "late on purpose"] {
        let contained = |line: &&String| line.contains("contained") && line.contains(message);
        assert_eq!(logged.iter().filter(contained).count(), 1, "{logged:#?}");
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}
