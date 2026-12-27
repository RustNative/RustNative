//! A panic that is contained and fails nothing more leaves a line in the
//! error log: a cleanup's while its component is taken down, and that of a
//! task nobody waits for any more (U51c second review 2). The log is
//! process-wide, so this file is one test in its own process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, Scheduler, Services,
    SupervisionPolicy, TaskHandle, Theme,
};

thread_local! {
    /// Whether [`Screen`] shows no [`Untidy`].
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    /// Whether [`Untidy`]'s render panics.
    static FAILS: Cell<bool> = const { Cell::new(false) };
}

static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The handle of the task that cancels itself.
static ITSELF: Mutex<Option<TaskHandle>> = Mutex::new(None);

/// The lines logged since the last call.
fn logged() -> Vec<String> {
    std::mem::take(&mut *LOGGED.lock().unwrap())
}

macro_rules! unit_component {
    ($name:ident) => {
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
            Node::column("view", [])
        }
        fn update(&mut self, _: Event) {}
    };
}

/// Its cleanup and its `unmounted` both panic.
struct Untidy;

impl Component for Untidy {
    unit_component!(Untidy);
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.effect("untidy", (), |_| Box::new(|| panic!("the cleanup")));
        assert!(!FAILS.with(Cell::get), "the render");
        self.view()
    }
    fn unmounted(&mut self) {
        panic!("the unmounting");
    }
}

/// An [`Untidy`], in a boundary or not.
struct Screen<const GUARDED: bool>;

impl<const GUARDED: bool> Component for Screen<GUARDED> {
    unit_component!(Screen);
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if CLOSED.with(Cell::get) {
            self.view()
        } else if GUARDED {
            context.boundary::<Untidy>("guarded", (), SupervisionPolicy::Isolate, |_| {
                Node::label("fallback", "fallback")
            })
        } else {
            context.child::<Untidy>("untidy")
        }
    }
}

/// Two tasks that fail in one pump, the first of which has the component
/// taken away, and one that cancels itself and fails then.
struct Tasks;

impl Component for Tasks {
    unit_component!(Tasks);
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let itself = context.spawn(async {
            ITSELF.lock().unwrap().take().unwrap().cancel();
            panic!("after its own cancelling");
        });
        *ITSELF.lock().unwrap() = Some(itself);
        let _one = context.spawn(async { panic!("the first") });
        let _two = context.spawn(async { panic!("the second") });
        self.view()
    }
}

struct TasksScreen;

impl Component for TasksScreen {
    unit_component!(TasksScreen);
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.boundary::<Tasks>("guarded", (), SupervisionPolicy::Isolate, |_| {
            Node::label("fallback", "fallback")
        })
    }
}

fn tree_of<C: Component>(root: C) -> (ComponentTree, ManualExecutor) {
    let executor = ManualExecutor::new();
    let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
    let tree =
        ComponentTree::with_scheduler(root, Services::default(), Theme::default(), scheduler);
    (tree, executor)
}

#[test]
fn a_contained_panic_that_fails_nothing_more_is_logged() {
    std::panic::set_hook(Box::new(|_| {}));
    rustnative_core::log::set_error_log(|line| LOGGED.lock().unwrap().push(line.to_owned()));
    let count = |lines: &[String], text: &str| {
        lines.iter().filter(|line| line.ends_with(&format!(": {text}"))).count()
    };

    // Taken down by the boundary that contained the render.
    let (mut tree, _) = tree_of(Screen::<true>);
    FAILS.with(|fails| fails.set(true));
    tree.render().unwrap();
    let lines = logged();
    for text in ["the cleanup", "the unmounting", "the render"] {
        assert_eq!(count(&lines, text), 1, "{text}: {lines:#?}");
    }
    assert!(lines.iter().all(|line| line.contains("guarded")), "each says where: {lines:#?}");
    FAILS.with(|fails| fails.set(false));

    // Taken down as it was closed: one of them goes on, the other is logged.
    let (mut tree, _) = tree_of(Screen::<false>);
    CLOSED.with(|closed| closed.set(true));
    let closed = catch_unwind(AssertUnwindSafe(|| tree.render()));
    let text = closed.err().map(|panic| rustnative_core::scheduler::panic_message(&*panic));
    assert_eq!(text.as_deref(), Some("the cleanup"));
    let lines = logged();
    assert_eq!(
        (count(&lines, "the cleanup"), count(&lines, "the unmounting")),
        (0, 1),
        "{lines:#?}"
    );

    // Cancelled before it failed, and after.
    let (mut tree, executor) = tree_of(TasksScreen);
    executor.run_until_stalled();
    tree.pump_tasks();
    let lines = logged();
    for text in ["after its own cancelling", "the first", "the second"] {
        assert_eq!(count(&lines, text), 1, "{text}: {lines:#?}");
    }
}
