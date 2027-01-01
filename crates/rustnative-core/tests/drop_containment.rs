//! A panic in the drop of a value the application gave the runtime — a
//! component, its props, a message, a task, a closure — neither stops what
//! the runtime was doing nor ends the process (L3-F3).
//!
//! Each test runs in a process of its own ([`alone`]): a panic that leaves a
//! destructor while its thread unwinds aborts, which no test in the same
//! process could report, and the error log is one per process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use rustnative_core::environment::{EnvKey, Preference, PreferenceKey};
use rustnative_core::scheduler::BoxedTask;
use rustnative_core::{
    Application, Callback, Component, ComponentContext, ComponentHost, ComponentId, ComponentTree,
    Event, Executor, ExecutorHandle, ManualExecutor, Node, NodeId, Scheduler, Services, Size,
    Store, SupervisionPolicy, TaskHandle, Theme, Window,
};

// ---------------------------------------------------------------------
// What fails, and what was heard of it
// ---------------------------------------------------------------------

/// Set in the process a test runs its body in.
const ALONE: &str = "RUSTNATIVE_TEST_DROP_CONTAINMENT";

static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Told of every line in it.
static LOGS: Condvar = Condvar::new();

thread_local! {
    /// What fails next, each once: what is done, and to whom.
    static ARMED: RefCell<Vec<(&'static str, &'static str)>> = const { RefCell::new(Vec::new()) };
    /// Who was unmounted, in order.
    static GONE: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

/// Runs `body` in a process of its own, as the test `name`. Miri starts none,
/// and its job gives each test one already (`nightly.yml`): there it runs here.
fn alone(name: &str, body: impl FnOnce()) {
    if cfg!(miri) || std::env::var_os(ALONE).is_some() {
        std::panic::set_hook(Box::new(|info| {
            let message = rustnative_core::scheduler::panic_message(info.payload());
            if !message.ends_with("on purpose") {
                println!("{info}");
            }
        }));
        rustnative_core::log::set_error_log(|line| {
            LOGGED.lock().unwrap().push(line.to_owned());
            LOGS.notify_all();
        });
        return body();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}\n{text}\n{errors}", output.status);
    assert!(text.contains("1 passed"), "no test is called {name}:\n{text}");
}

/// The next time `what` is done to `name`, it panics.
fn arm(what: &'static str, name: &'static str) {
    ARMED.with(|armed| armed.borrow_mut().push((what, name)));
}

fn act(what: &'static str, name: &'static str) {
    let armed = ARMED.with(|armed| {
        let mut armed = armed.borrow_mut();
        let at = armed.iter().position(|one| *one == (what, name));
        at.map(|at| armed.remove(at)).is_some()
    });
    assert!(!armed, "the {what} of {name} failed on purpose");
}

/// What was armed and has not failed.
fn left() -> usize {
    ARMED.with(|armed| armed.borrow().len())
}

fn gone() -> Vec<&'static str> {
    GONE.with(|gone| std::mem::take(&mut *gone.borrow_mut()))
}

/// How many lines logged since the last call say that `message` failed.
fn logged(message: &str) -> usize {
    let lines = std::mem::take(&mut *LOGGED.lock().unwrap());
    lines.iter().filter(|line| line.contains(message)).count()
}

/// The message of the panic that came out of `run`, if one did.
fn escaped<R>(run: impl FnOnce() -> R) -> Option<String> {
    let outcome = catch_unwind(AssertUnwindSafe(run));
    outcome.err().map(|payload| rustnative_core::scheduler::panic_message(&*payload))
}

const DROP_A: &str = "the drop of a failed on purpose";
const DROP_VALUE: &str = "the drop of value failed on purpose";

/// A value of the application's, whose drop panics when it is armed.
#[derive(Clone, Debug, PartialEq)]
struct Bomb(&'static str);

impl Bomb {
    /// Whether this is `name`. A closure that asks holds the whole value:
    /// one that reads the field would hold a copy of the name alone.
    fn is(&self, name: &str) -> bool {
        self.0 == name
    }
}

impl Drop for Bomb {
    fn drop(&mut self) {
        act("drop", self.0);
    }
}

impl Preference for Bomb {
    fn reduce(self, _: Self) -> Self {
        self
    }
}

/// A future that holds a [`Bomb`]: over at once, or never.
struct Work {
    _held: Bomb,
    ends: bool,
}

impl Future for Work {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.ends { Poll::Ready(()) } else { Poll::Pending }
    }
}

// ---------------------------------------------------------------------
// The components: a screen, a boundary, a group in it, a middle in that,
// and in the middle two leaves, a and b
// ---------------------------------------------------------------------

/// What leaf a gives the runtime in its render.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gives {
    Nothing,
    EffectDependencies,
    ScopedValue,
    ProvidedValue,
    PublishedValue,
    DeferredInput,
    SelectionClosure,
    EndlessTask,
}

const GIVES: [Gives; 7] = [
    Gives::EffectDependencies,
    Gives::ScopedValue,
    Gives::ProvidedValue,
    Gives::PublishedValue,
    Gives::DeferredInput,
    Gives::SelectionClosure,
    Gives::EndlessTask,
];

static PROVIDED: EnvKey<Bomb> = EnvKey::new("bomb", || Bomb("default"));
static PUBLISHED: PreferenceKey<Bomb> = PreferenceKey::new("bomb");

thread_local! {
    static A_GIVES: Cell<Gives> = const { Cell::new(Gives::Nothing) };
    /// Whether the group renders its middle.
    static SHOWN: Cell<bool> = const { Cell::new(true) };
    static NUMBER: Store<u32> = Store::new("number", 0);
}

macro_rules! unit_component {
    ($name:ident, $message:ty) => {
        type Props = ();
        type Message = $message;
        fn new((): ()) -> Self {
            Self::default()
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

struct Leaf {
    /// Its name, and what its drop is known by.
    bomb: Bomb,
}

impl Component for Leaf {
    type Props = &'static str;
    type Message = ();
    fn new(name: &'static str) -> Self {
        Self { bomb: Bomb(name) }
    }
    fn props(&self) -> &&'static str {
        &self.bomb.0
    }
    fn set_props(&mut self, _: &'static str) {}
    fn view(&self) -> Node {
        Node::label("leaf", self.bomb.0)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let gives = if self.bomb.0 == "a" { A_GIVES.get() } else { Gives::Nothing };
        let value = Bomb("value");
        match gives {
            Gives::Nothing => {}
            Gives::EffectDependencies => context.effect("effect", value, |_| Box::new(|| {})),
            Gives::ScopedValue => context.provide_scoped(value),
            Gives::ProvidedValue => context.provide_env(&PROVIDED, value),
            Gives::PublishedValue => context.prefer(&PUBLISHED, value),
            Gives::DeferredInput => {
                let _ = context.deferred("deferred", value, |_| 0);
            }
            Gives::SelectionClosure => {
                let store = NUMBER.with(Store::clone);
                let _ = context.select(&store, move |number| (value.is("value"), *number));
            }
            Gives::EndlessTask => {
                let _ = context.spawn_local(Work { _held: value, ends: false });
            }
        }
        act("render", self.bomb.0);
        self.view()
    }
    fn mounted(&mut self) {
        act("mounting", self.bomb.0);
    }
    fn unmounted(&mut self) {
        GONE.with(|gone| gone.borrow_mut().push(self.bomb.0));
        act("unmounting", self.bomb.0);
    }
}

#[derive(Default)]
struct Middle;

impl Component for Middle {
    unit_component!(Middle, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let a = context.child_with_props("a", "a", Leaf::new);
        let b = context.child_with_props("b", "b", Leaf::new);
        Node::column("middle", [a, b])
    }
    fn unmounted(&mut self) {
        GONE.with(|gone| gone.borrow_mut().push("middle"));
    }
}

#[derive(Default)]
struct Group;

impl Component for Group {
    unit_component!(Group, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        act("render", "group");
        let middle = SHOWN.get().then(|| context.child::<Middle>("middle"));
        Node::column("group", middle)
    }
    fn unmounted(&mut self) {
        GONE.with(|gone| gone.borrow_mut().push("group"));
    }
}

/// `C` in a boundary.
struct Guarded<C>(std::marker::PhantomData<C>);

impl<C> Default for Guarded<C> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<C: Component<Props = ()>> Component for Guarded<C> {
    unit_component!(Guarded, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.boundary::<C>("guarded", (), SupervisionPolicy::Isolate, |_| {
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

fn labels(tree: &ComponentTree) -> Vec<String> {
    let mut found = Vec::new();
    tree.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node {
            found.push(label.text().to_owned());
        }
    });
    found
}

fn failures(tree: &mut ComponentTree) -> Vec<String> {
    tree.take_failures().into_iter().map(|failure| failure.message).collect()
}

fn click(tree: &mut ComponentTree, key: &str) {
    let _ = tree.dispatch(Event::Click { target: NodeId::from_key(key) });
}

fn window() -> Window {
    Window::new("window", Size::new(100, 100))
}

// ---------------------------------------------------------------------
// The component itself
// ---------------------------------------------------------------------

#[test]
fn a_drop_that_panics_in_a_teardown_fails_its_component_and_skips_nobody() {
    alone("a_drop_that_panics_in_a_teardown_fails_its_component_and_skips_nobody", || {
        // In a boundary: contained there, once the others are unmounted.
        let (mut tree, _) = tree_of(Guarded::<Group>::default());
        SHOWN.set(false);
        arm("drop", "a");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(gone(), ["a", "b", "middle", "group"]);
        assert_eq!(failures(&mut tree), [DROP_A]);
        assert_eq!(labels(&tree), ["fallback"]);

        // In none: it goes on, and the tree is whole.
        SHOWN.set(true);
        let (mut tree, _) = tree_of(Group);
        SHOWN.set(false);
        arm("drop", "a");
        assert_eq!(escaped(|| tree.render()).as_deref(), Some(DROP_A));
        assert_eq!(gone(), ["a", "b", "middle"]);
        assert_eq!(tree.inspect_components().len(), 1, "the group alone is left");
        SHOWN.set(true);
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(labels(&tree), ["a", "b"]);
    });
}

#[test]
fn a_drop_that_panics_as_a_boundary_clears_up_is_contained_with_the_rest() {
    alone("a_drop_that_panics_as_a_boundary_clears_up_is_contained_with_the_rest", || {
        let (mut tree, _) = tree_of(Guarded::<Group>::default());
        arm("render", "group");
        arm("drop", "a");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(gone(), ["group", "middle", "a", "b"]);
        assert_eq!(failures(&mut tree), ["the render of group failed on purpose"]);
        assert_eq!(logged(DROP_A), 1);
        assert_eq!(labels(&tree), ["fallback"]);
        assert_eq!(tree.inspect_components().len(), 2, "the screen and its boundary");
    });
}

#[test]
fn an_unmounting_and_a_drop_that_both_panic_do_not_end_the_process() {
    alone("an_unmounting_and_a_drop_that_both_panic_do_not_end_the_process", || {
        let both = || {
            arm("unmounting", "a");
            arm("drop", "a");
        };
        let unmounting = "the unmounting of a failed on purpose";
        // The boundary's own clearing up, and a teardown.
        let (mut tree, _) = tree_of(Guarded::<Group>::default());
        arm("render", "group");
        both();
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!((gone().len(), left(), logged(DROP_A)), (4, 0, 1));

        let (mut tree, _) = tree_of(Guarded::<Group>::default());
        SHOWN.set(false);
        both();
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!((gone().len(), left(), logged(DROP_A)), (4, 0, 1));
        assert_eq!(failures(&mut tree), [unmounting]);
        SHOWN.set(true);

        // The end of the tree, and the same while its thread unwinds.
        let (tree, _) = tree_of(Group);
        both();
        assert_eq!(escaped(|| drop(tree)).as_deref(), Some(unmounting));
        assert_eq!((gone().len(), left()), (4, 0));
        let (tree, _) = tree_of(Group);
        both();
        let other = escaped(|| {
            let _tree = tree;
            panic!("another failed on purpose");
        });
        assert_eq!(other.as_deref(), Some("another failed on purpose"));
        assert_eq!((gone().len(), left()), (4, 0));
    });
}

#[test]
fn every_child_left_out_goes_though_the_first_one_panics() {
    #[derive(Default)]
    struct Two;
    impl Component for Two {
        unit_component!(Two, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            if !SHOWN.get() {
                return self.view();
            }
            let a = context.child_with_props("a", "a", Leaf::new);
            let b = context.child_with_props("b", "b", Leaf::new);
            Node::column("two", [a, b])
        }
    }
    alone("every_child_left_out_goes_though_the_first_one_panics", || {
        let (mut tree, _) = tree_of(Two);
        SHOWN.set(false);
        arm("drop", "a");
        arm("drop", "b");
        assert_eq!(escaped(|| tree.render()).as_deref(), Some(DROP_A));
        assert_eq!(gone(), ["a", "b"]);
        assert_eq!(logged("the drop of b"), 1);
        assert_eq!(tree.inspect_components().len(), 1);
    });
}

#[test]
fn a_component_that_fails_to_mount_and_to_drop_fails_its_parent() {
    alone("a_component_that_fails_to_mount_and_to_drop_fails_its_parent", || {
        arm("mounting", "a");
        arm("drop", "a");
        let (mut tree, _) = tree_of(Guarded::<Group>::default());
        assert_eq!(failures(&mut tree), ["the mounting of a failed on purpose"]);
        assert_eq!((logged(DROP_A), left()), (1, 0));

        // The root of a tree has nobody above it.
        arm("mounting", "a");
        arm("drop", "a");
        let made = escaped(|| ComponentTree::new(Leaf::new("a")));
        assert_eq!(made.as_deref(), Some("the mounting of a failed on purpose"));
        assert_eq!((logged(DROP_A), left()), (1, 0));
    });
}

#[test]
fn a_component_host_goes_with_one_panic_whatever_its_component_does() {
    alone("a_component_host_goes_with_one_panic_whatever_its_component_does", || {
        let mut host = ComponentHost::new(Leaf::new("a"));
        arm("drop", "a");
        assert_eq!(escaped(|| host.replace(Leaf::new("b"))).as_deref(), Some(DROP_A));
        assert_eq!(host.component().bomb.0, "b");
        arm("unmounting", "b");
        arm("drop", "b");
        let ended = escaped(|| drop(host));
        assert_eq!(ended.as_deref(), Some("the unmounting of b failed on purpose"));
        assert_eq!((logged("the drop of b"), left()), (1, 0));
    });
}

// ---------------------------------------------------------------------
// What a component gave the runtime
// ---------------------------------------------------------------------

#[test]
fn a_value_that_panics_as_its_component_goes_stops_nothing() {
    alone("a_value_that_panics_as_its_component_goes_stops_nothing", || {
        for gives in GIVES {
            A_GIVES.set(gives);
            // The trees of the turn before went as it ended.
            gone();
            // As the component is left out: nothing else is wrong.
            SHOWN.set(true);
            let (mut tree, _) = tree_of(Guarded::<Group>::default());
            tree.pump_tasks();
            SHOWN.set(false);
            arm("drop", "value");
            assert_eq!(escaped(|| tree.render()), None, "{gives:?}");
            assert_eq!(gone(), ["a", "b", "middle"], "{gives:?}");
            // A task's future goes with the pump that finds it cancelled.
            assert_eq!(escaped(|| tree.pump_tasks()), None, "{gives:?}");
            assert_eq!((logged(DROP_VALUE), left()), (1, 0), "{gives:?}");
            assert_eq!(failures(&mut tree), [] as [&str; 0], "{gives:?}");

            // As its boundary clears up.
            SHOWN.set(true);
            let (mut tree, _) = tree_of(Guarded::<Group>::default());
            tree.pump_tasks();
            arm("render", "group");
            arm("drop", "value");
            assert_eq!(escaped(|| tree.render()), None, "{gives:?}");
            assert_eq!(gone(), ["group", "middle", "a", "b"], "{gives:?}");
            assert_eq!(escaped(|| tree.pump_tasks()), None, "{gives:?}");
            assert_eq!((logged(DROP_VALUE), left()), (1, 0), "{gives:?}");

            // As the tree goes, while its thread unwinds.
            let (mut tree, _) = tree_of(Group);
            tree.pump_tasks();
            arm("drop", "value");
            let other = escaped(|| {
                let _tree = tree;
                panic!("another failed on purpose");
            });
            assert_eq!(other.as_deref(), Some("another failed on purpose"), "{gives:?}");
            assert_eq!((gone().len(), logged(DROP_VALUE), left()), (4, 1, 0), "{gives:?}");
        }
    });
}

#[test]
fn a_deferred_input_replaced_that_panics_fails_no_render() {
    #[derive(Default)]
    struct Defers;
    impl Component for Defers {
        unit_component!(Defers, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let input = Bomb(if SHOWN.get() { "value" } else { "another value" });
            let _ = context.deferred("deferred", input, |_| 0);
            self.view()
        }
    }
    alone("a_deferred_input_replaced_that_panics_fails_no_render", || {
        let (mut tree, executor) = tree_of(Defers);
        for _ in 0..3 {
            tree.pump_tasks();
            executor.run_until_stalled();
        }
        SHOWN.set(false);
        arm("drop", "value");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!((logged(DROP_VALUE), left()), (1, 0));
    });
}

#[test]
fn a_failed_render_loses_its_component_to_no_value_it_had_given() {
    alone("a_failed_render_loses_its_component_to_no_value_it_had_given", || {
        A_GIVES.set(Gives::EffectDependencies);
        let (mut tree, _) = tree_of(Group);
        let components = tree.inspect_components().len();
        arm("render", "a");
        arm("drop", "value");
        let render = escaped(|| tree.render());
        assert_eq!(render.as_deref(), Some("the render of a failed on purpose"));
        assert_eq!((logged(DROP_VALUE), left()), (1, 0));
        assert_eq!(tree.inspect_components().len(), components);
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(labels(&tree), ["a", "b"]);
    });
}

#[test]
fn two_effects_that_panic_as_they_are_dropped_do_not_end_the_process() {
    #[derive(Default)]
    struct Effects;
    impl Component for Effects {
        unit_component!(Effects, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            for key in ["one", "two"] {
                let captured = Bomb(key);
                context.effect(key, (), move |_| {
                    let captured = captured;
                    Box::new(move || drop(captured))
                });
            }
            self.view()
        }
    }
    alone("two_effects_that_panic_as_they_are_dropped_do_not_end_the_process", || {
        // The same effects again: their closures are not needed.
        let (mut tree, _) = tree_of(Effects);
        arm("drop", "one");
        arm("drop", "two");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!((logged("on purpose"), left()), (2, 0));
    });
}

#[test]
fn props_that_panic_beside_a_failing_child_do_not_end_the_process() {
    struct Child {
        props: Bomb,
    }
    impl Component for Child {
        type Props = Bomb;
        type Message = ();
        fn new(props: Bomb) -> Self {
            Self { props }
        }
        fn props(&self) -> &Bomb {
            &self.props
        }
        fn set_props(&mut self, props: Bomb) {
            self.props = props;
        }
        fn view(&self) -> Node {
            act("render", "child");
            Node::label("child", "child")
        }
        fn update(&mut self, _: Event) {}
    }
    #[derive(Default)]
    struct Parent;
    impl Component for Parent {
        unit_component!(Parent, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            context.child_with_props("child", Bomb("props"), Child::new)
        }
    }
    alone("props_that_panic_beside_a_failing_child_do_not_end_the_process", || {
        let (mut tree, _) = tree_of(Guarded::<Parent>::default());
        arm("render", "child");
        arm("drop", "props");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(failures(&mut tree), ["the render of child failed on purpose"]);
        assert_eq!((logged("the drop of props"), left()), (1, 0));
    });
}

// ---------------------------------------------------------------------
// Messages, tasks and their results
// ---------------------------------------------------------------------

thread_local! {
    static SEND: RefCell<Option<Callback<Bomb>>> = const { RefCell::new(None) };
    static TASK: RefCell<Option<TaskHandle>> = const { RefCell::new(None) };
    /// Whether [`Receiver`] starts a task that ends with a message, or one
    /// whose future's drop panics.
    static STARTS: Cell<u8> = const { Cell::new(0) };
}

/// Takes [`Bomb`]s as its messages.
#[derive(Default)]
struct Receiver {
    started: bool,
}

impl Component for Receiver {
    unit_component!(Receiver, Bomb);
    fn render(&mut self, context: &mut ComponentContext<'_, Bomb>) -> Node {
        SEND.with(|send| *send.borrow_mut() = Some(context.callback()));
        if !std::mem::replace(&mut self.started, true) {
            let task = match STARTS.get() {
                0 => return self.view(),
                1 => context.spawn(async { Bomb("result") }),
                _ => context.background().spawn_local(Work { _held: Bomb("work"), ends: true }),
            };
            TASK.with(|slot| *slot.borrow_mut() = Some(task));
        }
        self.view()
    }
}

/// A [`Receiver`] while [`SHOWN`], and a button.
#[derive(Default)]
struct Sender;

impl Component for Sender {
    unit_component!(Sender, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let receiver = SHOWN.get().then(|| {
            context.boundary::<Receiver>("receiver", (), SupervisionPolicy::Isolate, |_| {
                Node::label("fallback", "fallback")
            })
        });
        Node::column("sender", [Node::button("send", "Send")].into_iter().chain(receiver))
    }
}

#[test]
fn a_message_nobody_takes_is_dropped_without_a_panic() {
    alone("a_message_nobody_takes_is_dropped_without_a_panic", || {
        let (mut tree, _) = tree_of(Sender);
        SHOWN.set(false);
        tree.render().unwrap();
        let send = SEND.with(|send| send.borrow_mut().take()).unwrap();
        send.send(Bomb("message"));
        arm("drop", "message");
        assert_eq!(escaped(|| click(&mut tree, "send")), None);
        assert_eq!((logged("the drop of message"), left()), (1, 0));

        // Nor one still waiting as the tree goes.
        send.send(Bomb("message"));
        arm("drop", "message");
        assert_eq!(escaped(|| drop(tree)), None);
        drop(send);
        assert_eq!((logged("the drop of message"), left()), (1, 0));
    });
}

#[test]
fn a_result_nobody_takes_is_dropped_without_a_panic() {
    alone("a_result_nobody_takes_is_dropped_without_a_panic", || {
        STARTS.set(1);
        let (mut tree, executor) = tree_of(Sender);
        executor.run_until_stalled();
        TASK.with(|task| task.borrow_mut().take()).unwrap().cancel();
        arm("drop", "result");
        assert_eq!(escaped(|| tree.pump_tasks()), None);
        assert_eq!((logged("the drop of result"), left()), (1, 0));
    });
}

#[test]
fn a_future_that_panics_as_it_is_dropped_fails_its_component() {
    alone("a_future_that_panics_as_it_is_dropped_fails_its_component", || {
        STARTS.set(2);
        let (mut tree, _) = tree_of(Sender);
        arm("drop", "work");
        assert_eq!(escaped(|| tree.pump_tasks()), None);
        assert_eq!(failures(&mut tree), ["the drop of work failed on purpose"]);
        assert_eq!(labels(&tree), ["fallback"]);
    });
}

/// Whoever spawns it moves it several times: a server's request paid for that.
#[test]
fn a_caught_future_is_small_whatever_it_runs() {
    let held = [0_u8; 4096];
    let caught = rustnative_core::panic::catch_async(async move {
        std::future::ready(()).await;
        std::hint::black_box(held);
    });
    assert!(size_of_val(&caught) < 256, "{} bytes", size_of_val(&caught));
}

#[test]
fn a_caught_future_dropped_before_its_first_poll_lets_no_panic_out() {
    alone("a_caught_future_dropped_before_its_first_poll_lets_no_panic_out", || {
        let caught = rustnative_core::panic::catch_async(Work { _held: Bomb("work"), ends: true });
        arm("drop", "work");
        assert_eq!(escaped(|| drop(caught)), None);
        assert_eq!((logged("on purpose"), left()), (1, 0));
    });
}

#[test]
fn a_caught_future_that_panics_as_it_is_dropped_is_caught() {
    alone("a_caught_future_that_panics_as_it_is_dropped_is_caught", || {
        let mut caught = std::pin::pin!(rustnative_core::panic::catch_async(Work {
            _held: Bomb("work"),
            ends: true
        }));
        arm("drop", "work");
        let mut outcome = None;
        let mut context = Context::from_waker(std::task::Waker::noop());
        let poll = escaped(|| outcome = Some(caught.as_mut().poll(&mut context)));
        assert_eq!(poll, None);
        assert!(matches!(outcome, Some(Poll::Ready(Err(_)))));
    });
}

// ---------------------------------------------------------------------
// Stores, panics, windows
// ---------------------------------------------------------------------

#[test]
fn updates_a_store_gives_up_do_not_end_the_process() {
    alone("updates_a_store_gives_up_do_not_end_the_process", || {
        let store = Store::new("store", 0);
        let inner = store.clone();
        arm("drop", "one");
        arm("drop", "two");
        let update = escaped(|| {
            store.update(move |_| {
                for name in ["one", "two"] {
                    let captured = Bomb(name);
                    inner.update(move |_| drop(captured));
                }
                panic!("an update failed on purpose");
            });
        });
        assert_eq!(update.as_deref(), Some("an update failed on purpose"));
        assert_eq!((logged("on purpose"), left()), (2, 0));
        store.set(1);
        assert_eq!(store.get(), 1);
    });
}

#[test]
#[cfg_attr(miri, ignore = "what the second payload's drop panics with is leaked on purpose")]
fn a_panic_whose_payload_panics_is_contained() {
    #[derive(Default)]
    struct Throws;
    impl Component for Throws {
        unit_component!(Throws, ());
        fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
            panic_any(Bomb("payload"));
        }
        fn unmounted(&mut self) {
            panic_any(Bomb("another payload"));
        }
    }
    #[derive(Default)]
    struct Holds;
    impl Component for Holds {
        unit_component!(Holds, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            // It is unmounted, so that both payloads come up.
            let a = context.child_with_props("a", "a", Leaf::new);
            assert_eq!(a.depth(), 1);
            context.child::<Throws>("throws")
        }
    }
    alone("a_panic_whose_payload_panics_is_contained", || {
        // The second is dropped while the first is on its way.
        arm("drop", "payload");
        arm("drop", "another payload");
        let (mut tree, _) = tree_of(Guarded::<Holds>::default());
        assert_eq!((left(), labels(&tree)), (0, vec!["fallback".to_owned()]));
        assert_eq!(failures(&mut tree).len(), 1);
        assert_eq!(gone(), ["a"]);
    });
}

/// What it gives is held by the runtime in two halves, each of which panics.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Halves {
    Supervised,
    Collected,
}

/// A stream that never has an item.
struct Endless(Bomb);

impl futures_core::Stream for Endless {
    type Item = ();

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<()>> {
        assert!(self.0.is("one"));
        Poll::Pending
    }
}

thread_local! {
    static HALVES: Cell<Halves> = const { Cell::new(Halves::Supervised) };
}

#[derive(Default)]
struct Halved {
    started: bool,
}

impl Component for Halved {
    unit_component!(Halved, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (one, two) = (Bomb("one"), Bomb("two"));
        if !std::mem::replace(&mut self.started, true) {
            let scope = context.task_scope();
            let _task = match HALVES.get() {
                Halves::Supervised => scope.spawn_supervised(
                    SupervisionPolicy::Isolate,
                    move || std::future::pending::<()>().map_held(&one),
                    move |_| drop(two),
                ),
                Halves::Collected => scope.collect(Endless(one), move |()| assert!(two.is("two"))),
            };
        }
        self.view()
    }
}

/// Lets a closure hold a value and make a future that does not.
trait MapHeld: Sized {
    fn map_held(self, held: &Bomb) -> Self {
        assert!(held.is("one"));
        self
    }
}

impl<T> MapHeld for std::future::Pending<T> {}

#[test]
fn work_held_in_two_halves_that_both_panic_does_not_end_the_process() {
    alone("work_held_in_two_halves_that_both_panic_does_not_end_the_process", || {
        for halves in [Halves::Supervised, Halves::Collected] {
            HALVES.set(halves);
            let (tree, executor) = tree_of(Halved::default());
            executor.run_until_stalled();
            arm("drop", "one");
            arm("drop", "two");
            let ended = escaped(|| {
                drop(tree);
                executor.run_until_stalled();
            });
            assert_eq!(ended, None, "{halves:?}");
            assert_eq!((logged("on purpose"), left()), (2, 0), "{halves:?}");
        }
    });
}

#[test]
#[cfg_attr(miri, ignore = "what the second payload's drop panics with is leaked on purpose")]
fn results_still_waiting_as_the_tree_goes_are_dropped_without_a_panic() {
    #[derive(Default)]
    struct Ended {
        started: bool,
    }
    impl Component for Ended {
        unit_component!(Ended, Bomb);
        fn render(&mut self, context: &mut ComponentContext<'_, Bomb>) -> Node {
            if !std::mem::replace(&mut self.started, true) {
                let _one = context.spawn(async { Bomb("one") });
                let _two = context.spawn(async { panic_any(Bomb("two")) });
            }
            self.view()
        }
    }
    alone("results_still_waiting_as_the_tree_goes_are_dropped_without_a_panic", || {
        let (tree, executor) = tree_of(Ended::default());
        executor.run_until_stalled();
        arm("drop", "one");
        arm("drop", "two");
        assert_eq!(escaped(|| drop((tree, executor))), None);
        assert_eq!((logged("on purpose"), left()), (2, 0));
    });
}

/// A log of the application's own has it, not only the panic hook, and so
/// have the crash reports.
#[test]
fn a_tasks_panic_nobody_came_for_is_said_as_the_tree_goes() {
    #[derive(Default)]
    struct Fails;
    impl Component for Fails {
        unit_component!(Fails, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let _task = context.spawn(async { panic!("lost on purpose") });
            self.view()
        }
    }
    alone("a_tasks_panic_nobody_came_for_is_said_as_the_tree_goes", || {
        let name = format!("rustnative-lost-task-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        rustnative_core::crash::install_in(folder.clone(), "1.0.0").unwrap();
        let (tree, executor) = tree_of(Fails);
        executor.run_until_stalled();
        assert_eq!(logged("lost on purpose"), 0);
        assert_eq!(escaped(|| drop((tree, executor))), None);
        assert_eq!(logged("lost on purpose"), 1);
        let reports = rustnative_core::crash::reports(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(reports.len(), 1, "{reports:#?}");
        assert!(reports[0].contained, "{reports:#?}");
        assert!(reports[0].message.contains("lost on purpose"), "{reports:#?}");
    });
}

/// On a thread of the executor's a panic is lost, not told. Without `threads`
/// there is none: the work would wait for a pass of the host.
#[cfg(feature = "threads")]
#[test]
fn an_offloaded_result_nobody_waits_for_says_that_its_drop_panicked() {
    alone("an_offloaded_result_nobody_waits_for_says_that_its_drop_panicked", || {
        let started = Arc::new(std::sync::Barrier::new(2));
        let ends = Arc::new(std::sync::Barrier::new(2));
        let background = {
            let slot = std::rc::Rc::new(RefCell::new(None));
            let tree = ComponentTree::new(Lends(std::rc::Rc::clone(&slot)));
            let background: rustnative_core::Background = slot.borrow_mut().take().unwrap();
            drop(tree);
            background
        };
        let work = {
            let (started, ends) = (Arc::clone(&started), Arc::clone(&ends));
            background.compute(move || {
                started.wait();
                ends.wait();
                arm("drop", "output");
                Bomb("output")
            })
        };
        started.wait();
        drop(work);
        ends.wait();
        let unsaid = |lines: &mut Vec<String>| lines.is_empty();
        let limit = std::time::Duration::from_secs(20);
        drop(LOGS.wait_timeout_while(LOGGED.lock().unwrap(), limit, unsaid).unwrap());
        assert_eq!(logged("the drop of output"), 1);
    });
}

#[cfg(feature = "threads")]
type Lent = std::rc::Rc<RefCell<Option<rustnative_core::Background>>>;

/// Lends out its handle for background work.
#[cfg(feature = "threads")]
struct Lends(Lent);

#[cfg(feature = "threads")]
impl Component for Lends {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Lent::default())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("view", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        *self.0.borrow_mut() = Some(context.background());
        self.view()
    }
}

#[test]
fn a_constructor_not_needed_that_panics_beside_a_failing_child_is_contained() {
    #[derive(Default)]
    struct Parent;
    impl Component for Parent {
        unit_component!(Parent, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let captured = Bomb("constructor");
            context.child_with_props("a", "a", move |name| {
                drop(captured);
                Leaf::new(name)
            })
        }
    }
    alone("a_constructor_not_needed_that_panics_beside_a_failing_child_is_contained", || {
        let (mut tree, _) = tree_of(Guarded::<Parent>::default());
        arm("render", "a");
        arm("drop", "constructor");
        assert_eq!(escaped(|| tree.render()), None);
        assert_eq!(failures(&mut tree), ["the render of a failed on purpose"]);
        assert_eq!((logged("the drop of constructor"), left()), (1, 0));
    });
}

#[test]
fn a_selection_that_panics_as_it_is_looked_at_again_is_its_components() {
    #[derive(Default)]
    struct Selects;
    impl Component for Selects {
        unit_component!(Selects, ());
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            let store = NUMBER.with(Store::clone);
            let number = context.select(&store, |number| {
                act("reading", "number");
                *number
            });
            Node::label("number", number.to_string())
        }
    }
    alone("a_selection_that_panics_as_it_is_looked_at_again_is_its_components", || {
        let reading = "the reading of number failed on purpose";
        // Once: it renders again, and nothing is wrong then.
        let (mut tree, _) = tree_of(Guarded::<Selects>::default());
        NUMBER.with(|number| number.set(1));
        arm("reading", "number");
        assert_eq!(escaped(|| tree.pump_tasks()), None);
        assert_eq!((logged(reading), labels(&tree)), (1, vec!["1".to_owned()]));
        // Again in that render: the component's failure.
        NUMBER.with(|number| number.set(2));
        arm("reading", "number");
        arm("reading", "number");
        assert_eq!(escaped(|| tree.pump_tasks()), None);
        assert_eq!(failures(&mut tree), [reading]);
        assert_eq!(labels(&tree), ["fallback"]);
    });
}

#[test]
fn a_service_that_panics_as_the_application_goes_does_not_end_the_process() {
    alone("a_service_that_panics_as_the_application_goes_does_not_end_the_process", || {
        let services = Services::default().with_extension(Arc::new(Bomb("service")));
        let application = Application::with_services(Leaf::new("a"), window(), services);
        arm("drop", "service");
        arm("drop", "a");
        assert_eq!(escaped(|| drop(application)).as_deref(), Some(DROP_A));
        assert_eq!((gone(), logged("the drop of service"), left()), (vec!["a"], 1, 0));
    });
}

/// Opens a window whose root is leaf a when it is told so.
#[derive(Default)]
struct Opens;

impl Component for Opens {
    unit_component!(Opens, ());
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !SHOWN.get() {
            context.windows().open(Leaf::new("a"), window(), None);
        }
        self.view()
    }
}

#[test]
fn a_window_never_opened_drops_its_root_without_a_panic() {
    alone("a_window_never_opened_drops_its_root_without_a_panic", || {
        let (mut tree, _) = tree_of(Opens);
        SHOWN.set(false);
        tree.render().unwrap();
        arm("drop", "a");
        assert_eq!(escaped(|| drop(tree)), None);
        assert_eq!((logged(DROP_A), left()), (1, 0));
    });
}

#[test]
fn every_window_goes_though_a_component_in_one_panics() {
    alone("every_window_goes_though_a_component_in_one_panics", || {
        let mut application = Application::new(Leaf::new("root"), window());
        let first = application.open_window(Leaf::new("a"), window(), None);
        application.open_window(Leaf::new("b"), window(), Some(first));
        // The one modal to it goes too.
        arm("drop", "a");
        let closed = escaped(|| application.close_window(first));
        assert_eq!(closed.as_deref(), Some(DROP_A));
        assert_eq!((gone(), application.window_ids().len()), (vec!["a", "b"], 1));

        // The end of the application.
        application.open_window(Leaf::new("a"), window(), None);
        application.open_window(Leaf::new("b"), window(), None);
        arm("unmounting", "root");
        arm("drop", "a");
        let ended = escaped(|| drop(application));
        assert_eq!(ended.as_deref(), Some("the unmounting of root failed on purpose"));
        assert_eq!(gone(), ["root", "a", "b"]);
        assert_eq!((logged(DROP_A), left()), (1, 0));
    });
}

// ---------------------------------------------------------------------
// The executor
// ---------------------------------------------------------------------

/// An application's own executor, which panics when a tree is gone.
struct Falls(ManualExecutor);

impl Executor for Falls {
    fn spawn(&self, future: BoxedTask) -> Box<dyn ExecutorHandle> {
        self.0.spawn(future)
    }
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        self.0.sleep(duration)
    }
    fn bind_wake(&self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    fn driven_by_host(&self) -> bool {
        false
    }
    fn tree_dropped(&self) {
        panic!("telling the executor failed on purpose");
    }
}

const TELLING: &str = "telling the executor failed on purpose";

/// Makes keys of its own, and then does what is armed.
struct Keyed(usize);

impl Component for Keyed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("view", (0..50).map(|row| Node::label(format!("{}-{row}", self.0), "row")))
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        let view = self.view();
        act("render", "keyed");
        view
    }
    fn unmounted(&mut self) {
        act("unmounting", "keyed");
    }
}

fn tree_on_falls(root: Keyed) -> ComponentTree {
    let scheduler = Scheduler::with_executor(Arc::new(Falls(ManualExecutor::new())));
    ComponentTree::with_scheduler(root, Services::default(), Theme::default(), scheduler)
}

#[test]
fn an_executor_that_panics_as_a_failed_tree_goes_does_not_end_the_process() {
    alone("an_executor_that_panics_as_a_failed_tree_goes_does_not_end_the_process", || {
        for page in 0..if cfg!(miri) { 10 } else { 200 } {
            arm("render", "keyed");
            let out = escaped(|| tree_on_falls(Keyed(page)));
            assert_eq!(out.as_deref(), Some("the render of keyed failed on purpose"));
            assert_eq!(logged(TELLING), 1);
        }
        // What comes after that call was done as well: the keys of the failed
        // renders are swept. Too few came for that under Miri.
        assert!(NodeId::interned_keys() < 4_096 + 100, "{} keys", NodeId::interned_keys());
    });
}

#[test]
fn an_executor_that_panics_as_a_tree_goes_hides_no_other_failure() {
    alone("an_executor_that_panics_as_a_tree_goes_hides_no_other_failure", || {
        let tree = tree_on_falls(Keyed(0));
        assert_eq!(escaped(|| drop(tree)).as_deref(), Some(TELLING), "alone, it goes on");
        let tree = tree_on_falls(Keyed(0));
        arm("unmounting", "keyed");
        let out = escaped(|| drop(tree));
        assert_eq!(out.as_deref(), Some("the unmounting of keyed failed on purpose"));
        assert_eq!(logged(TELLING), 1, "and the second one is said");
    });
}

/// Starts another task like itself when it is dropped, and aborts it.
struct Again(Scheduler);

impl Drop for Again {
    fn drop(&mut self) {
        let again = Self(self.0.clone());
        let holds = async move {
            let _again = again;
            std::future::pending::<()>().await;
        };
        self.0.spawn(ComponentId::ROOT, holds).cancel();
    }
}

#[test]
#[cfg_attr(miri, ignore = "a hundred thousand rounds are what it is about")]
fn drops_that_start_tasks_for_ever_do_not_hold_up_a_tree_that_goes() {
    alone("drops_that_start_tasks_for_ever_do_not_hold_up_a_tree_that_goes", || {
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let tree = ComponentTree::with_scheduler(
            Group,
            Services::default(),
            Theme::default(),
            scheduler.clone(),
        );
        drop(Again(scheduler));
        drop(tree);
        assert_eq!(logged("still start and abort others"), 1);
        assert_eq!(executor.pending_task_count(), 1, "the last one stays");
    });
}
