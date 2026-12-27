//! A task's panic leaves one crash report (L3-F6, U03 re-review). Crash
//! capture and its rate limit are process-wide, so this file is one test
//! in its own process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;

use rustnative_core::crash;
use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, Scheduler, Services,
    Theme,
};

struct Doomed;

impl Component for Doomed {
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
        Node::column("root", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if context.task_scope().task_count() == 0 {
            context.spawn_local(async {
                let fail = true;
                assert!(!fail, "a task ended the run on purpose");
            });
        }
        self.view()
    }
}

// L3-F6
#[test]
fn a_task_panic_that_ends_the_run_leaves_one_report() {
    let folder = std::env::temp_dir()
        .join(format!("rustnative-task-crash-{}", std::process::id()))
        .join("crashes");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&folder);
    crash::install_in(folder.clone(), "1.0.0").unwrap();

    let executor = ManualExecutor::new();
    let mut tree = ComponentTree::with_scheduler(
        Doomed,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    );
    // No boundary, and a caller that lets the panic end the run, as
    // `PanicPolicy::Terminate` does.
    let pumped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.pump_tasks()));
    assert!(pumped.is_err(), "the task's panic reached the caller");

    let reports = crash::reports(&folder);
    assert_eq!(reports.len(), 1, "one report for one panic: {reports:#?}");
    assert!(!reports[0].contained, "it ended the run: {reports:#?}");
    assert!(reports[0].message.contains("a task ended the run on purpose"), "{reports:#?}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(folder.parent().unwrap());
}
