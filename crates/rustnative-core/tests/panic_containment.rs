//! A contained panic stays contained (`docs/superpowers/plans/
//! 2026-10-15-layer-solidity.md` Task 0.3, indicator U23): the tree keeps
//! working after a panic it did not contain, every component callback is
//! inside a boundary, a teardown that panics still finishes, a task's panic
//! reaches its component, and a store survives a panic in its update.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use rustnative_core::environment::EnvKey;
use rustnative_core::{
    Component, ComponentContext, ComponentId, ComponentTree, Event, ManualExecutor, Node, NodeId,
    Scheduler, Services, Store, SupervisionPolicy, Theme,
};

thread_local! {
    /// Each panic this thread raised on purpose, and whether it was
    /// contained while the hook ran.
    static SEEN: RefCell<Vec<(String, bool)>> = const { RefCell::new(Vec::new()) };
}

/// Records the panics these tests cause on purpose (each says "on
/// purpose"), and prints any other.
fn quiet() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = rustnative_core::scheduler::panic_message(info.payload());
            if message.starts_with('a') && message.ends_with("on purpose") {
                let contained = rustnative_core::panic::is_contained();
                SEEN.with(|seen| seen.borrow_mut().push((message, contained)));
            } else {
                previous(info);
            }
        }));
    });
}

fn seen() -> Vec<(String, bool)> {
    SEEN.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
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

fn click(tree: &mut ComponentTree, key: &str) -> bool {
    tree.dispatch(Event::Click { target: NodeId::from_key(key) })
}

fn guarded<C: Component<Props = ()>>(context: &mut ComponentContext<'_, ()>) -> Node {
    context.boundary::<C>("guarded", (), SupervisionPolicy::Isolate, |failure| {
        Node::label("fallback", format!("failed: {}", failure.message))
    })
}

macro_rules! unit_component {
    ($name:ident) => {
        fn new((): ()) -> Self {
            $name::default()
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
    };
}

// ---------------------------------------------------------------------
// L3-F2: the tree after a panic it did not contain
// ---------------------------------------------------------------------

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static PROPS_ARMED: Cell<bool> = const { Cell::new(false) };
}

struct Panel {
    clicks: u32,
}

impl Component for Panel {
    type Props = u32;
    type Message = ();
    fn new(clicks: u32) -> Self {
        Self { clicks }
    }
    fn props(&self) -> &u32 {
        &self.clicks
    }
    fn set_props(&mut self, clicks: u32) {
        assert!(!PROPS_ARMED.with(Cell::take), "a props update failed on purpose");
        self.clicks = clicks;
    }
    fn view(&self) -> Node {
        assert!(!ARMED.with(Cell::take), "a render failed on purpose");
        Node::label("clicks", self.clicks.to_string())
    }
    fn update(&mut self, _: Event) {}
}

#[derive(Default)]
struct Clicker {
    clicks: u32,
}

impl Component for Clicker {
    type Props = ();
    type Message = ();
    unit_component!(Clicker);
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.clicks += 1;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let panel = context.child_with_props("panel", self.clicks, Panel::new);
        Node::column("root", [Node::button("more", "More"), panel])
    }
}

/// Fails to render once it was clicked: a render that nothing above it asked
/// for.
#[derive(Default)]
struct FailsOnClick {
    clicked: bool,
}

impl Component for FailsOnClick {
    type Props = ();
    type Message = ();
    unit_component!(FailsOnClick);
    fn view(&self) -> Node {
        assert!(!self.clicked, "a render of its own failed on purpose");
        Node::button("fail", "Fail")
    }
    fn update(&mut self, _: Event) {
        self.clicked = true;
    }
}

struct Beside;

impl Component for Beside {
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
        Node::column("root", [Node::label("beside", "beside"), guarded::<FailsOnClick>(context)])
    }
}

// Found by R11's programs (U36): the boundary does not render when only a
// component below it does, and that component's panic went past it to the
// application.
#[test]
fn a_component_that_fails_when_it_renders_alone_is_contained_at_its_boundary() {
    quiet();
    let mut tree = ComponentTree::new(Beside);
    let mut fail = None;
    tree.view().visit(&mut |node, _, _| {
        if matches!(node, Node::Button(_)) {
            fail = Some(node.id());
        }
    });
    assert!(tree.dispatch(Event::Click { target: fail.unwrap() }));
    let message = "a render of its own failed on purpose";
    assert_eq!(labels(&tree), ["beside", &format!("failed: {message}")]);
    assert_eq!(seen(), [(message.to_owned(), true)], "the hook hears of it as contained");
    assert_eq!(tree.take_failures().len(), 1);
}

// L3-F2, L6-F2
#[test]
fn the_tree_renders_again_after_a_render_panic_it_did_not_contain() {
    quiet();
    let mut tree = ComponentTree::new(Clicker::default());
    ARMED.with(|armed| armed.set(true));
    let outcome = catch_unwind(AssertUnwindSafe(|| click(&mut tree, "more")));
    assert!(outcome.is_err(), "the render panic reached the caller, as nothing contained it");
    assert_eq!(seen(), [("a render failed on purpose".to_owned(), false)]);

    // The application's policy said continue: the tree must still work.
    assert!(click(&mut tree, "more"));
    tree.render().unwrap();
    assert_eq!(labels(&tree), ["2"], "both clicks reached the root and the panel re-rendered");
}

thread_local! {
    static NUMBERS: RefCell<Vec<(&'static str, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Notes the number of each of its renders, and one that begins armed fails.
#[derive(Default)]
struct Numbered;

impl Component for Numbered {
    type Props = ();
    type Message = ();
    unit_component!(Numbered);
    fn view(&self) -> Node {
        Node::button("again", "Again")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        NUMBERS.with_borrow_mut(|seen| seen.push(("inner", context.render_number())));
        assert!(!ARMED.with(Cell::take), "a numbered render failed on purpose");
        self.view()
    }
}

#[derive(Default)]
struct Around;

impl Component for Around {
    type Props = ();
    type Message = ();
    unit_component!(Around);
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let inner = context.child::<Numbered>("inner");
        // Asked after the child has rendered: still this one's own.
        NUMBERS.with_borrow_mut(|seen| seen.push(("around", context.render_number())));
        Node::column("root", [inner])
    }
}

// L7-F1: a host goes by what the shown render noted, not an earlier or a
// failed one.
#[test]
fn the_render_a_component_shows_is_its_last_that_did_not_fail() {
    quiet();
    let numbers = || NUMBERS.with(|seen| std::mem::take(&mut *seen.borrow_mut()));
    let mut tree = ComponentTree::new(Around);
    let first = numbers();
    let [("inner", inner), ("around", around)] = first[..] else { panic!("{first:?}") };
    assert_ne!(inner, around);
    let mut found = None;
    tree.view().visit(&mut |node, _, _| {
        if matches!(node, Node::Button(_)) {
            found = Some((node.id(), node.id().owner().unwrap()));
        }
    });
    let (button, id) = found.unwrap();
    let shown = |tree: &ComponentTree| (tree.render_of(id), tree.render_of(ComponentId::ROOT));
    assert_eq!(shown(&tree), (Some(inner), Some(around)));

    // It renders alone: the other shows what it did.
    assert!(tree.dispatch(Event::Click { target: button }));
    let again = numbers();
    let [("inner", again)] = again[..] else { panic!("{again:?}") };
    assert!(again > around);
    assert_eq!(shown(&tree), (Some(again), Some(around)));

    ARMED.with(|armed| armed.set(true));
    let click = Event::Click { target: button };
    assert!(catch_unwind(AssertUnwindSafe(|| tree.dispatch(click))).is_err());
    assert_eq!(numbers().len(), 1);
    assert_eq!(shown(&tree), (Some(again), Some(around)), "the failed render shows nothing");
    seen();
}

// L3-F2, L3-F3
#[test]
fn the_tree_renders_again_after_new_props_panicked() {
    quiet();
    let mut tree = ComponentTree::new(Clicker::default());
    PROPS_ARMED.with(|armed| armed.set(true));
    let outcome = catch_unwind(AssertUnwindSafe(|| click(&mut tree, "more")));
    assert!(outcome.is_err(), "nothing contained the panic in `set_props`");
    assert!(click(&mut tree, "more"));
    tree.render().unwrap();
    assert_eq!(labels(&tree), ["2"], "the panel took the props it was given next");
    assert_eq!(seen(), [("a props update failed on purpose".to_owned(), false)]);
}

thread_local! {
    static FRESH_ARMED: Cell<bool> = const { Cell::new(false) };
}

/// Creates a child, then — when armed — fails its render.
#[derive(Default)]
struct HalfBuilt;

impl Component for HalfBuilt {
    type Props = ();
    type Message = ();
    unit_component!(HalfBuilt);
    fn view(&self) -> Node {
        Node::column("half", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let leaf = context.child::<Leaf>("leaf");
        assert!(!FRESH_ARMED.with(Cell::take), "a half-built render failed on purpose");
        Node::column("half", [leaf])
    }
}

#[derive(Default)]
struct Shower {
    shown: bool,
}

impl Component for Shower {
    type Props = ();
    type Message = ();
    unit_component!(Shower);
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.shown = true;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children = vec![Node::button("show", "Show")];
        if self.shown {
            children.push(context.child::<HalfBuilt>("half"));
        }
        Node::column("root", children)
    }
}

// L3-F3: children a failed render created are not left behind.
#[test]
fn a_render_that_fails_after_creating_a_child_leaves_no_child_behind() {
    quiet();
    let mut tree = ComponentTree::new(Shower::default());
    FRESH_ARMED.with(|armed| armed.set(true));
    let outcome = catch_unwind(AssertUnwindSafe(|| click(&mut tree, "show")));
    assert!(outcome.is_err());
    let unmounted = UNMOUNTED.with(|unmounted| std::mem::take(&mut *unmounted.borrow_mut()));
    assert_eq!(unmounted, ["leaf"], "the child the failed render created was unmounted");
    tree.render().unwrap();
    assert_eq!(labels(&tree), ["leaf"], "the next render builds it again");
    let _ = seen();
}

// ---------------------------------------------------------------------
// L3-F3: every callback is inside the boundary
// ---------------------------------------------------------------------

#[derive(Default)]
struct FailingEffect;

impl Component for FailingEffect {
    type Props = ();
    type Message = ();
    unit_component!(FailingEffect);
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.effect("start", (), |_| panic!("an effect failed on purpose"));
        self.view()
    }
}

#[derive(Default)]
struct EffectScreen;

impl Component for EffectScreen {
    type Props = ();
    type Message = ();
    unit_component!(EffectScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<FailingEffect>(context)
    }
}

// L3-F3
#[test]
fn a_panic_in_an_effect_is_contained_at_its_boundary() {
    quiet();
    let tree = catch_unwind(|| ComponentTree::new(EffectScreen))
        .expect("the effect's panic was contained, not raised out of the render");
    assert_eq!(labels(&tree), ["failed: an effect failed on purpose"]);
    assert_eq!(seen(), [("an effect failed on purpose".to_owned(), true)]);
}

thread_local! {
    static UNMOUNTED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
struct Leaf;

impl Component for Leaf {
    type Props = ();
    type Message = ();
    unit_component!(Leaf);
    fn view(&self) -> Node {
        Node::label("leaf", "leaf")
    }
    fn update(&mut self, _: Event) {}
    fn unmounted(&mut self) {
        UNMOUNTED.with(|unmounted| unmounted.borrow_mut().push("leaf"));
    }
}

#[derive(Default)]
struct BadCleanup;

impl Component for BadCleanup {
    type Props = ();
    type Message = ();
    unit_component!(BadCleanup);
    fn view(&self) -> Node {
        Node::column("bad", [])
    }
    fn update(&mut self, _: Event) {}
    fn unmounted(&mut self) {
        UNMOUNTED.with(|unmounted| unmounted.borrow_mut().push("bad"));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.effect("held", (), |_| Box::new(|| panic!("a cleanup failed on purpose")));
        let leaf = context.child::<Leaf>("leaf");
        Node::column("bad", [leaf])
    }
}

#[derive(Default)]
struct Toggle {
    hidden: bool,
}

impl Component for Toggle {
    type Props = ();
    type Message = ();
    unit_component!(Toggle);
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.hidden = !self.hidden;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children = vec![Node::button("toggle", "Toggle")];
        if !self.hidden {
            children.push(context.child::<BadCleanup>("bad"));
        }
        Node::column("root", children)
    }
}

// L3-F3
#[test]
fn a_cleanup_that_panics_still_unmounts_the_whole_subtree() {
    quiet();
    let mut tree = ComponentTree::new(Toggle::default());
    let outcome = catch_unwind(AssertUnwindSafe(|| click(&mut tree, "toggle")));
    assert!(outcome.is_err(), "nothing contained the cleanup's panic");
    let mut unmounted = UNMOUNTED.with(|unmounted| std::mem::take(&mut *unmounted.borrow_mut()));
    unmounted.sort_unstable();
    assert_eq!(unmounted, ["bad", "leaf"], "every component of the subtree was unmounted");
    // The root's render was abandoned and stays due: the next one shows
    // the subtree gone.
    tree.render().unwrap();
    assert!(labels(&tree).is_empty(), "the subtree is gone");
    // And the tree goes on: showing it again mounts it again.
    assert!(click(&mut tree, "toggle"));
    assert_eq!(labels(&tree), ["leaf"]);
    // Dropping the tree tears it all down too, then reports the panic.
    let dropped = catch_unwind(AssertUnwindSafe(|| drop(tree)));
    assert!(dropped.is_err());
    let mut unmounted = UNMOUNTED.with(|unmounted| std::mem::take(&mut *unmounted.borrow_mut()));
    unmounted.sort_unstable();
    assert_eq!(unmounted, ["bad", "leaf"]);
    let _ = seen();
}

#[derive(Default)]
struct FailingRender;

impl Component for FailingRender {
    type Props = ();
    type Message = ();
    unit_component!(FailingRender);
    fn view(&self) -> Node {
        panic!("a render failed under a boundary on purpose")
    }
    fn update(&mut self, _: Event) {}
}

#[derive(Default)]
struct RenderScreen;

impl Component for RenderScreen {
    type Props = ();
    type Message = ();
    unit_component!(RenderScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<FailingRender>(context)
    }
}

// U23: the hooks see which panics are contained.
#[test]
fn the_panic_hook_sees_whether_a_panic_is_contained() {
    quiet();
    let tree = ComponentTree::new(RenderScreen);
    assert_eq!(labels(&tree), ["failed: a render failed under a boundary on purpose"]);
    assert_eq!(seen(), [("a render failed under a boundary on purpose".to_owned(), true)]);

    let outcome = catch_unwind(|| -> () { panic!("a bare panic on purpose") });
    assert!(outcome.is_err());
    assert_eq!(seen(), [("a bare panic on purpose".to_owned(), false)]);
}

// U03 re-review: a constructor and `mounted` are inside the boundary too.

struct BadConstructor;

impl Component for BadConstructor {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        panic!("a constructor failed on purpose")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("built", "built")
    }
    fn update(&mut self, _: Event) {}
}

#[derive(Default)]
struct BadMounted;

impl Component for BadMounted {
    type Props = ();
    type Message = ();
    unit_component!(BadMounted);
    fn view(&self) -> Node {
        Node::label("mounted", "mounted")
    }
    fn update(&mut self, _: Event) {}
    fn mounted(&mut self) {
        panic!("a mounted hook failed on purpose");
    }
}

#[derive(Default)]
struct ConstructorScreen;

impl Component for ConstructorScreen {
    type Props = ();
    type Message = ();
    unit_component!(ConstructorScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<BadConstructor>(context)
    }
}

#[derive(Default)]
struct MountedScreen;

impl Component for MountedScreen {
    type Props = ();
    type Message = ();
    unit_component!(MountedScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<BadMounted>(context)
    }
}

#[test]
fn a_panic_in_a_constructor_is_contained_at_its_boundary() {
    quiet();
    let tree = catch_unwind(|| ComponentTree::new(ConstructorScreen))
        .expect("the constructor's panic was contained, not raised out of the render");
    assert_eq!(labels(&tree), ["failed: a constructor failed on purpose"]);
    assert_eq!(seen(), [("a constructor failed on purpose".to_owned(), true)]);
}

#[test]
fn a_panic_in_mounted_is_contained_at_its_boundary() {
    quiet();
    let tree = catch_unwind(|| ComponentTree::new(MountedScreen))
        .expect("the mounted hook's panic was contained, not raised out of the render");
    assert_eq!(labels(&tree), ["failed: a mounted hook failed on purpose"]);
    assert_eq!(seen(), [("a mounted hook failed on purpose".to_owned(), true)]);
}

// ---------------------------------------------------------------------
// L3-F21: a task's panic is its component's
// ---------------------------------------------------------------------

#[derive(Default)]
struct FailingTask {
    local: bool,
}

impl Component for FailingTask {
    type Props = bool;
    type Message = ();
    fn new(local: bool) -> Self {
        Self { local }
    }
    fn props(&self) -> &bool {
        &self.local
    }
    fn set_props(&mut self, local: bool) {
        self.local = local;
    }
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn mounted(&mut self) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if context.task_scope().task_count() == 0 && !RAN.with(Cell::get) {
            RAN.with(|ran| ran.set(true));
            if self.local {
                context.spawn_local(async {
                    assert!(!RAN.with(Cell::get), "a local task failed on purpose");
                });
            } else {
                context.spawn(async {
                    // Always fails; written as an assertion only so the
                    // future's output type stays `()`.
                    let fail = true;
                    assert!(!fail, "a task failed on purpose");
                });
            }
        }
        self.view()
    }
}

thread_local! {
    static RAN: Cell<bool> = const { Cell::new(false) };
}

struct TaskScreen {
    local: bool,
}

impl Component for TaskScreen {
    type Props = bool;
    type Message = ();
    fn new(local: bool) -> Self {
        Self { local }
    }
    fn props(&self) -> &bool {
        &self.local
    }
    fn set_props(&mut self, local: bool) {
        self.local = local;
    }
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.boundary::<FailingTask>(
            "guarded",
            self.local,
            SupervisionPolicy::Isolate,
            |failure| Node::label("fallback", format!("failed: {}", failure.message)),
        )
    }
}

fn manual_tree<C: Component>(root: C, executor: &ManualExecutor) -> ComponentTree {
    ComponentTree::with_scheduler(
        root,
        Services::default(),
        Theme::default(),
        Scheduler::with_executor(Arc::new(executor.clone())),
    )
}

// L3-F21
#[test]
fn a_panic_in_a_spawned_task_reaches_its_components_boundary() {
    quiet();
    RAN.with(|ran| ran.set(false));
    let mut tree = ComponentTree::new(TaskScreen::new(false));
    let deadline = Instant::now() + Duration::from_secs(10);
    while labels(&tree) == ["content"] && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        tree.pump_tasks();
    }
    assert_eq!(labels(&tree), ["failed: a task failed on purpose"]);
}

// L3-F21
#[test]
fn a_panic_in_a_local_task_reaches_its_components_boundary() {
    quiet();
    RAN.with(|ran| ran.set(false));
    let executor = ManualExecutor::new();
    let mut tree = manual_tree(TaskScreen::new(true), &executor);
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    assert!(pumped.is_ok(), "the local task's panic did not escape the pump");
    assert_eq!(labels(&tree), ["failed: a local task failed on purpose"]);
    assert_eq!(seen(), [("a local task failed on purpose".to_owned(), true)]);
}

// ---------------------------------------------------------------------
// Review H4: a panic of background work is its component's
// ---------------------------------------------------------------------

/// Starts background work that fails once [`RELEASED`] is set.
#[derive(Default)]
struct Fetcher {
    started: bool,
}

thread_local! {
    static RELEASED: Cell<bool> = const { Cell::new(false) };
}

impl Component for Fetcher {
    type Props = ();
    type Message = ();
    unit_component!(Fetcher);
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !std::mem::replace(&mut self.started, true) {
            let _handle = context.background().spawn_local(std::future::poll_fn(|cx| {
                assert!(!RELEASED.with(Cell::get), "a fetch failed on purpose");
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }));
        }
        self.view()
    }
}

/// A guarded [`Fetcher`], taken away by a click.
#[derive(Default)]
struct FetchScreen {
    closed: bool,
}

impl Component for FetchScreen {
    type Props = ();
    type Message = ();
    unit_component!(FetchScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, event: Event) {
        self.closed |= matches!(event, Event::Click { .. });
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let close = Node::button("close", "Close");
        if self.closed {
            return Node::column("screen", [close]);
        }
        let fetcher = guarded::<Fetcher>(context);
        Node::column("screen", [close, fetcher])
    }
}

// Review H4 (U35 fix round 1)
#[test]
fn a_panic_in_background_work_reaches_the_boundary_of_the_component_that_started_it() {
    quiet();
    RELEASED.with(|released| released.set(true));
    let executor = ManualExecutor::new();
    let mut tree = manual_tree(FetchScreen::default(), &executor);
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    assert!(pumped.is_ok(), "the panic did not escape the pump");
    assert!(labels(&tree).contains(&"failed: a fetch failed on purpose".to_owned()));
    let _ = seen();
}

// Review H4 (U35 fix round 1): whoever awaits the work outlives the
// component too, so its panic is not dropped with the component.
#[test]
fn a_panic_in_background_work_after_its_component_is_gone_goes_to_the_panic_policy() {
    quiet();
    RELEASED.with(|released| released.set(false));
    let executor = ManualExecutor::new();
    let mut tree = manual_tree(FetchScreen::default(), &executor);
    tree.pump_tasks();
    assert!(click(&mut tree, "close"));
    RELEASED.with(|released| released.set(true));
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    let text = pumped.err().map(|panic| rustnative_core::scheduler::panic_message(&*panic));
    assert_eq!(text.as_deref(), Some("a fetch failed on purpose"));
    let _ = seen();
}

thread_local! {
    /// How many of [`Fetches`]' three fetches have failed by now.
    static FAILING: Cell<u8> = const { Cell::new(0) };
}

/// Fails as [`Fetches`]' number `nth` once so many are to fail.
async fn failing_fetch(nth: u8, message: &'static str) {
    std::future::poll_fn(|cx| {
        assert!(FAILING.with(Cell::get) < nth, "{message}");
        cx.waker().wake_by_ref();
        std::task::Poll::<()>::Pending
    })
    .await;
}

/// Three pieces of background work of one component, the last of them
/// started by its effect.
#[derive(Default)]
struct Fetches {
    started: bool,
}

impl Component for Fetches {
    type Props = ();
    type Message = ();
    unit_component!(Fetches);
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !std::mem::replace(&mut self.started, true) {
            let background = context.background();
            let _one = background.spawn_local(failing_fetch(1, "a fetch failed on purpose"));
            let _two = background.spawn_local(failing_fetch(2, "a second failed on purpose"));
        }
        context.effect("fetch", (), |effect| {
            let background = effect.task_scope().background();
            let _three = background.spawn_local(failing_fetch(3, "a third failed on purpose"));
            Box::new(|| {})
        });
        self.view()
    }
}

/// A guarded [`Fetches`].
#[derive(Default)]
struct FetchesScreen;

impl Component for FetchesScreen {
    type Props = ();
    type Message = ();
    unit_component!(FetchesScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<Fetches>(context)
    }
}

/// What `tree` says it contained, after a pump with `failing` fetches
/// failing by now.
fn contained_by_a_pump(tree: &mut ComponentTree, failing: u8) -> Vec<(String, u32)> {
    FAILING.with(|count| count.set(failing));
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    let escaped = pumped.err().map(|panic| rustnative_core::scheduler::panic_message(&*panic));
    assert_eq!(escaped, None, "nothing ends the application");
    assert_eq!(labels(tree), ["failed: a fetch failed on purpose"], "the first failure is shown");
    let failures = tree.take_failures();
    let boundary = failures.first().map(|failure| failure.component.clone());
    assert!(
        failures.iter().all(|failure| Some(&failure.component) == boundary.as_ref()),
        "each names the boundary: {failures:?}"
    );
    let _ = seen();
    failures.into_iter().map(|failure| (failure.message, failure.attempt)).collect()
}

// U51c review 2: the first removed the component; the others were taken for
// failures of one that had gone without a boundary, and ended the program.
#[test]
fn every_background_panic_of_a_contained_component_is_contained_in_one_pump() {
    quiet();
    FAILING.with(|failing| failing.set(0));
    let mut tree = manual_tree(FetchesScreen, &ManualExecutor::new());
    assert_eq!(
        contained_by_a_pump(&mut tree, 3),
        [
            ("a fetch failed on purpose".to_owned(), 1),
            ("a second failed on purpose".to_owned(), 1),
            ("a third failed on purpose".to_owned(), 1),
        ]
    );
}

/// Two pieces of background work that fail in one pump; it cancels the
/// second as it is unmounted.
#[derive(Default)]
struct Cancels {
    second: Option<rustnative_core::TaskHandle>,
}

impl Component for Cancels {
    type Props = ();
    type Message = ();
    unit_component!(Cancels);
    fn view(&self) -> Node {
        Node::label("content", "content")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.second.is_none() {
            let background = context.background();
            let _one = background.spawn_local(failing_fetch(1, "a fetch failed on purpose"));
            let two = background.spawn_local(failing_fetch(1, "a cancelled one failed on purpose"));
            self.second = Some(two);
        }
        self.view()
    }
    fn unmounted(&mut self) {
        if let Some(second) = &self.second {
            second.cancel();
        }
    }
}

#[derive(Default)]
struct CancelsScreen;

impl Component for CancelsScreen {
    type Props = ();
    type Message = ();
    unit_component!(CancelsScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<Cancels>(context)
    }
}

// U51c second review 2: the failure was dropped without a trace.
#[test]
fn a_background_panic_is_a_part_of_the_failure_though_it_was_cancelled_since() {
    quiet();
    FAILING.with(|failing| failing.set(0));
    let mut tree = manual_tree(CancelsScreen, &ManualExecutor::new());
    assert_eq!(
        contained_by_a_pump(&mut tree, 1),
        [
            ("a fetch failed on purpose".to_owned(), 1),
            ("a cancelled one failed on purpose".to_owned(), 1),
        ]
    );
}

// U51c review 2
#[test]
fn every_background_panic_of_a_contained_component_is_contained_across_pumps() {
    quiet();
    FAILING.with(|failing| failing.set(0));
    let mut tree = manual_tree(FetchesScreen, &ManualExecutor::new());
    let one = |message: &str| [(message.to_owned(), 1)];
    assert_eq!(contained_by_a_pump(&mut tree, 1), one("a fetch failed on purpose"));
    assert_eq!(contained_by_a_pump(&mut tree, 2), one("a second failed on purpose"));
    assert_eq!(contained_by_a_pump(&mut tree, 3), one("a third failed on purpose"));
}

// ---------------------------------------------------------------------
// U51c second review: whose is a panic of work whose component is gone
// ---------------------------------------------------------------------

/// What [`Kids`] and [`KidsScreen`] do in their next render. A kid's key is
/// its own for good: another one is another component.
#[derive(Default)]
struct Plan {
    /// The kids in the boundary.
    inside: Vec<u32>,
    /// The kid rendered before the boundary and the one after it, in none.
    beside: [Option<u32>; 2],
    /// The kids whose `unmounted` panics.
    bad: Vec<u32>,
    /// Whether the kids' parent panics once it has rendered them.
    fails: bool,
    /// The kid whose background work panics when it is polled next.
    late: Option<u32>,
    /// Every kid whose work has started, and every kid unmounted, since
    /// these were last emptied.
    made: Vec<u32>,
    gone: Vec<u32>,
}

thread_local! {
    static PLAN: RefCell<Plan> = RefCell::default();
}

fn plan<R>(change: impl FnOnce(&mut Plan) -> R) -> R {
    PLAN.with(|plan| change(&mut plan.borrow_mut()))
}

/// Starts background work when it is first rendered, which goes on when it
/// is gone.
struct Kid {
    key: u32,
    started: bool,
}

impl Component for Kid {
    type Props = u32;
    type Message = ();
    fn new(key: u32) -> Self {
        Self { key, started: false }
    }
    fn props(&self) -> &u32 {
        &self.key
    }
    fn set_props(&mut self, _: u32) {}
    fn view(&self) -> Node {
        Node::label("kid", "kid")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let key = self.key;
        if !std::mem::replace(&mut self.started, true) {
            plan(|plan| plan.made.push(key));
            let _work = context.background().spawn_local(std::future::poll_fn(move |cx| {
                let late = plan(|plan| plan.late.take_if(|late| *late == key));
                assert!(late.is_none(), "a kid's work failed on purpose");
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }));
        }
        self.view()
    }
    fn unmounted(&mut self) {
        let bad = plan(|plan| {
            plan.gone.push(self.key);
            plan.bad.contains(&self.key)
        });
        assert!(!bad, "a kid's unmount failed on purpose");
    }
}

#[derive(Default)]
struct Kids;

impl Component for Kids {
    type Props = ();
    type Message = ();
    unit_component!(Kids);
    fn view(&self) -> Node {
        Node::column("kids", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let kids = plan(|plan| plan.inside.clone());
        let kids = kids
            .into_iter()
            .map(|key| context.child_with_props(format!("kid-{key}"), key, Kid::new))
            .collect::<Vec<_>>();
        assert!(!plan(|plan| plan.fails), "a parent failed on purpose");
        Node::column("kids", kids)
    }
}

/// The parent of one of the kids beside the boundary, so that a kid goes as
/// this has rendered: before the boundary, or after it.
struct BesideParent(usize);

impl Component for BesideParent {
    type Props = usize;
    type Message = ();
    fn new(place: usize) -> Self {
        Self(place)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, _: usize) {}
    fn view(&self) -> Node {
        Node::column("beside", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let kid = plan(|plan| plan.beside[self.0]);
        let kid = kid.map(|key| context.child_with_props(format!("kid-{key}"), key, Kid::new));
        Node::column("beside", kid)
    }
}

#[derive(Default)]
struct KidsScreen;

impl Component for KidsScreen {
    type Props = ();
    type Message = ();
    unit_component!(KidsScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let before = context.child_with_props("before", 0, BesideParent::new);
        let inside = context.boundary::<Kids>("guarded", (), SupervisionPolicy::Isolate, |_| {
            Node::button("retry", "Retry")
        });
        let after = context.child_with_props("after", 1, BesideParent::new);
        Node::column("screen", [before, inside, after])
    }
}

/// [`Kids`] in a boundary that passes each failure on.
#[derive(Default)]
struct Passing;

impl Component for Passing {
    type Props = ();
    type Message = ();
    unit_component!(Passing);
    fn view(&self) -> Node {
        Node::column("passing", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.boundary::<Kids>("passing", (), SupervisionPolicy::Escalate, |_| {
            Node::label("passed", "passed on")
        })
    }
}

#[derive(Default)]
struct PassingScreen;

impl Component for PassingScreen {
    type Props = ();
    type Message = ();
    unit_component!(PassingScreen);
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        guarded::<Passing>(context)
    }
}

/// `root` with `first` as its plan.
fn kids_tree<C: Component>(root: C, first: Plan) -> ComponentTree {
    quiet();
    plan(|plan| *plan = first);
    manual_tree(root, &ManualExecutor::new())
}

/// Renders `tree` by the plan as `change` left it, a failed boundary again.
/// Whether the pass ended in a panic, and how many failures it contained.
fn render_kids(tree: &mut ComponentTree, change: impl FnOnce(&mut Plan)) -> (bool, usize) {
    plan(change);
    let rendered = catch_unwind(AssertUnwindSafe(|| {
        if !click(tree, "retry") {
            tree.render().unwrap();
        }
    }));
    (rendered.is_err(), tree.take_failures().len())
}

/// Whether the panic of `key`'s background work is contained now, as a part
/// of a boundary's failure, or goes to the panic policy.
fn late_is_contained(tree: &mut ComponentTree, key: u32) -> bool {
    plan(|plan| plan.late = Some(key));
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    assert_eq!(plan(|plan| plan.late), None, "the work of {key} ran");
    let _ = seen();
    let failures = tree.take_failures().into_iter().map(|failure| failure.message);
    let failures = failures.collect::<Vec<_>>();
    let expected = "a kid's work failed on purpose";
    match pumped {
        Ok(_) => assert_eq!(failures, [expected]),
        Err(panic) => {
            assert_eq!(rustnative_core::scheduler::panic_message(&*panic), expected);
            assert!(failures.is_empty(), "one or the other: {failures:?}");
            return false;
        }
    }
    true
}

// A9: only the components still in the tree were the failure's.
#[test]
fn work_of_a_component_that_went_before_the_failure_fails_as_a_part_of_it() {
    // It was made by the very render that failed.
    let mut tree = kids_tree(KidsScreen, Plan { inside: vec![1], fails: true, ..Plan::default() });
    assert_eq!(tree.take_failures().len(), 1);
    assert!(late_is_contained(&mut tree, 1), "made by the render that failed");
    // Its own unmounting was the failure.
    let mut tree = kids_tree(KidsScreen, Plan { inside: vec![1, 2], ..Plan::default() });
    let went = render_kids(&mut tree, |plan| {
        plan.inside = vec![2];
        plan.bad = vec![1];
    });
    assert_eq!(went, (false, 1));
    assert!(late_is_contained(&mut tree, 1), "its unmounting was the failure");
    assert!(late_is_contained(&mut tree, 2), "taken away by it");
}

// A9: and what went without a failure of a boundary above it is nobody's.
#[test]
fn work_of_a_component_that_went_without_the_failure_goes_to_the_panic_policy() {
    // One pass before the failure.
    let mut tree = kids_tree(KidsScreen, Plan { inside: vec![1, 2], ..Plan::default() });
    assert_eq!(render_kids(&mut tree, |plan| plan.inside = vec![2]), (false, 0));
    assert_eq!(render_kids(&mut tree, |plan| plan.fails = true), (false, 1));
    assert!(!late_is_contained(&mut tree, 1), "it had gone before");
    assert!(late_is_contained(&mut tree, 2));
    // In the pass of a failure, not below its boundary.
    let first = Plan { inside: vec![1], beside: [Some(2), Some(3)], ..Plan::default() };
    let mut tree = kids_tree(KidsScreen, first);
    let went = render_kids(&mut tree, |plan| {
        plan.fails = true;
        plan.beside = [None; 2];
    });
    assert_eq!(went, (false, 1));
    assert!(!late_is_contained(&mut tree, 2), "beside the boundary, gone before the failure");
    assert!(!late_is_contained(&mut tree, 3), "beside the boundary, gone after it");
    assert!(late_is_contained(&mut tree, 1));
    // In a pass whose failure went to the policy, and then another failed.
    let first =
        Plan { inside: vec![1, 2], beside: [None, Some(3)], bad: vec![3], ..Plan::default() };
    let mut tree = kids_tree(KidsScreen, first);
    let went = render_kids(&mut tree, |plan| {
        plan.inside = vec![2];
        plan.beside = [None; 2];
    });
    assert_eq!(went, (true, 0));
    assert!(late_is_contained(&mut tree, 2), "a failure of its own, below the boundary");
    assert!(!late_is_contained(&mut tree, 1), "not a part of that one");
}

// A9: a boundary that passes a failure on is not whose it is.
#[test]
fn work_that_went_with_a_failure_passed_on_belongs_to_whoever_contains_it() {
    let first = || Plan { inside: vec![1, 2], ..Plan::default() };
    let fail = |plan: &mut Plan| {
        plan.inside = vec![2];
        plan.fails = true;
    };
    let mut tree = kids_tree(PassingScreen, first());
    assert!(!render_kids(&mut tree, fail).0);
    assert!(late_is_contained(&mut tree, 1), "by the boundary above");
    assert!(late_is_contained(&mut tree, 2), "by the boundary above");
    let mut tree = kids_tree(Passing, first());
    assert!(render_kids(&mut tree, fail).0);
    assert!(!late_is_contained(&mut tree, 1), "there is none");
    assert!(!late_is_contained(&mut tree, 2), "there is none");
}

/// A kid's work that still runs, and what is known of the kid.
struct Running {
    key: u32,
    inside: bool,
    /// Whether its panic is a boundary's now: of a kid in the boundary while
    /// it is there, and after that if it went in a pass that contained a
    /// failure.
    contained: bool,
}

/// Brings `running` up to date with a pass, or a pump, that contained a
/// failure or did not.
fn note_kids(running: &mut Vec<Running>, contained: bool) {
    let (made, gone) =
        plan(|plan| (std::mem::take(&mut plan.made), std::mem::take(&mut plan.gone)));
    running.extend(made.into_iter().map(|key| {
        let inside = plan(|plan| !plan.beside.contains(&Some(key)));
        Running { key, inside, contained: inside }
    }));
    // A failed boundary is tried again with other kids.
    plan(|plan| plan.inside.retain(|key| !gone.contains(key)));
    for kid in running.iter_mut().filter(|kid| gone.contains(&kid.key)) {
        kid.contained = kid.inside && contained;
    }
}

// A9, the rule (`ComponentTree::removed`), in whatever order kids come, go
// and fail, their parent fails, and their work does.
#[test]
fn a_late_panic_belongs_to_the_failure_its_component_went_with_in_any_order() {
    let mut seen = [0, 0];
    let (rounds, often) = if cfg!(miri) { (1_u64, 0) } else { (100, 100) };
    for seed in 1..=rounds {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut below = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state >> 40).unwrap() % limit
        };
        let mut tree = kids_tree(KidsScreen, Plan::default());
        let mut running = Vec::new();
        let mut next = 0;
        for step in 0..12 {
            let mut kids = plan(|plan| std::mem::take(&mut plan.inside));
            kids.retain(|_| below(2) == 0);
            for _ in 0..below(3) {
                next += 1;
                kids.push(next);
            }
            let mut beside = plan(|plan| plan.beside);
            for kid in &mut beside {
                match below(3) {
                    0 => {}
                    1 => *kid = None,
                    _ => {
                        next += 1;
                        *kid = Some(next);
                    }
                }
            }
            let bad = (0..next).filter(|_| below(8) == 0).collect();
            let fails = below(5) == 0;
            let change = |plan: &mut Plan| {
                *plan = Plan { inside: kids, beside, bad, fails, ..Plan::default() }
            };
            let (escaped, failures) = render_kids(&mut tree, change);
            note_kids(&mut running, failures > 0);
            if escaped {
                // The host goes on, and renders what the panic left due.
                let (escaped, failures) = render_kids(&mut tree, |plan| plan.bad.clear());
                assert!(!escaped);
                note_kids(&mut running, failures > 0);
            }
            for _ in 0..below(3).min(running.len()) {
                let kid = running.swap_remove(below(running.len()));
                let contained = late_is_contained(&mut tree, kid.key);
                assert_eq!(contained, kid.contained, "seed {seed}, step {step}, kid {}", kid.key);
                note_kids(&mut running, contained);
                seen[usize::from(contained)] += 1;
            }
        }
        // Dropping the tree unmounts the rest.
        plan(|plan| plan.bad.clear());
    }
    assert!(seen.iter().all(|count| *count > often), "both happened often: {seen:?}");
}

// ---------------------------------------------------------------------
// L3-F40: a store survives a panic in its update
// ---------------------------------------------------------------------

// L3-F40
#[test]
fn a_store_keeps_changing_after_a_panic_inside_an_update() {
    quiet();
    let store = Store::new("count", 1_u32);
    let before = store.version();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        store.update(|count| {
            *count = 2;
            panic!("an update failed on purpose");
        });
    }));
    assert!(outcome.is_err());
    assert_ne!(store.version(), before, "readers learn the value may have changed");
    store.update(|count| *count += 10);
    assert_eq!(store.get(), 12, "later updates apply");
    let _ = seen();
}

// ---------------------------------------------------------------------
// L3-F2: what rendered before a sibling's panic is not lost
// ---------------------------------------------------------------------

thread_local! {
    /// What [`Twin`]s show, and which of them panic next: as it renders, and
    /// as the child it no longer has is unmounted.
    static SHOWN: Store<u32> = Store::new("shown", 0);
    static TWIN_FAILS: Cell<Option<&'static str>> = const { Cell::new(None) };
    static LEAVING_FAILS: Cell<bool> = const { Cell::new(false) };
    static TWINS_RENDERS: Cell<u32> = const { Cell::new(0) };
}

/// Shows its name and [`SHOWN`], in a node that is another one each time.
struct Twin(&'static str);

impl Component for Twin {
    type Props = &'static str;
    type Message = ();
    fn new(name: &'static str) -> Self {
        Self(name)
    }
    fn props(&self) -> &&'static str {
        &self.0
    }
    fn set_props(&mut self, _: &'static str) {}
    fn view(&self) -> Node {
        Node::label("twin", self.0)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = context.select(&SHOWN.with(Store::clone), |shown| *shown);
        let fails = TWIN_FAILS.get() == Some(self.0);
        if fails {
            TWIN_FAILS.set(None);
        }
        assert!(!fails, "a twin failed on purpose");
        let leaving = (shown == 0).then(|| context.child::<Leaving>("leaving"));
        let label = Node::label(format!("label-{shown}"), format!("{} {shown}", self.0));
        Node::column(format!("twin-{shown}"), [label].into_iter().chain(leaving))
    }
}

/// The child a [`Twin`] has at first.
#[derive(Default)]
struct Leaving;

impl Component for Leaving {
    type Props = ();
    type Message = ();
    unit_component!(Leaving);
    fn view(&self) -> Node {
        Node::column("leaving", [])
    }
    fn update(&mut self, _: Event) {}
    fn unmounted(&mut self) {
        assert!(!LEAVING_FAILS.take(), "a child failed to leave on purpose");
    }
}

/// Renders when it is clicked, and nothing else with it.
#[derive(Default)]
struct Poke;

impl Component for Poke {
    type Props = ();
    type Message = ();
    unit_component!(Poke);
    fn view(&self) -> Node {
        Node::button("poke", "Poke")
    }
    fn update(&mut self, _: Event) {}
}

/// Two [`Twin`]s side by side, the second in a boundary or not.
struct Twins(bool);

impl Component for Twins {
    type Props = bool;
    type Message = ();
    fn new(guarded: bool) -> Self {
        Self(guarded)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, _: bool) {}
    fn view(&self) -> Node {
        Node::column("twins", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        TWINS_RENDERS.set(TWINS_RENDERS.get() + 1);
        let a = context.child_with_props("a", "a", Twin::new);
        let b = if self.0 {
            context.boundary::<Twin>("b", "b", SupervisionPolicy::Isolate, |_| {
                Node::label("fallback", "fallback")
            })
        } else {
            context.child_with_props("b", "b", Twin::new)
        };
        Node::column("twins", [a, b])
    }
}

/// [`Twins`], and above them a component whose other child is a [`Poke`].
struct TwinsScreen(bool);

impl Component for TwinsScreen {
    type Props = bool;
    type Message = ();
    fn new(guarded: bool) -> Self {
        Self(guarded)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, _: bool) {}
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let twins = context.child_with_props("twins", self.0, Twins::new);
        let poke = context.child::<Poke>("poke");
        Node::column("screen", [twins, poke])
    }
}

/// Shows `shown` in both twins of `tree`; returns the panic that escaped.
fn show(tree: &mut ComponentTree, shown: u32) -> Option<String> {
    SHOWN.with(|store| store.set(shown));
    let pumped = catch_unwind(AssertUnwindSafe(|| tree.pump_tasks()));
    let _ = seen();
    pumped.err().map(|panic| rustnative_core::scheduler::panic_message(&*panic))
}

#[test]
fn an_output_rendered_before_a_siblings_panic_is_shown_by_the_next_render() {
    quiet();
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(TwinsScreen::new(false));
    assert_eq!(labels(&tree), ["a 0", "b 0"]);
    TWIN_FAILS.set(Some("b"));
    assert_eq!(show(&mut tree, 1).as_deref(), Some("a twin failed on purpose"));
    assert!(click(&mut tree, "poke"));
    assert_eq!(labels(&tree), ["a 1", "b 1"]);

    // The first one that panics loses nobody's output.
    let renders = TWINS_RENDERS.get();
    TWIN_FAILS.set(Some("a"));
    assert_eq!(show(&mut tree, 2).as_deref(), Some("a twin failed on purpose"));
    assert!(click(&mut tree, "poke"));
    assert_eq!(labels(&tree), ["a 2", "b 2"]);
    assert_eq!(TWINS_RENDERS.get(), renders, "their parent need not render");
}

#[test]
fn an_output_beside_a_contained_panic_is_shown_at_once() {
    quiet();
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(TwinsScreen::new(true));
    TWIN_FAILS.set(Some("b"));
    assert_eq!(show(&mut tree, 1), None);
    assert_eq!(labels(&tree), ["a 1", "fallback"]);
    assert_eq!(tree.take_failures().len(), 1);
}

#[test]
fn an_output_whose_component_panics_as_a_child_leaves_is_shown_by_the_next_render() {
    quiet();
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(TwinsScreen::new(false));
    LEAVING_FAILS.set(true);
    // The first to render is a.
    assert_eq!(show(&mut tree, 1).as_deref(), Some("a child failed to leave on purpose"));
    assert!(click(&mut tree, "poke"));
    assert_eq!(labels(&tree), ["a 1", "b 1"]);

    // Nor is the output of a window's root, which no parent takes.
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(Twin("root"));
    LEAVING_FAILS.set(true);
    assert_eq!(show(&mut tree, 1).as_deref(), Some("a child failed to leave on purpose"));
    SHOWN.with(|store| store.update(|_| {}));
    let _ = tree.pump_tasks();
    assert_eq!(labels(&tree), ["root 1"]);
}

#[test]
fn a_forced_render_that_panicked_is_owed_to_the_components_it_did_not_reach() {
    quiet();
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(TwinsScreen::new(false));
    TWIN_FAILS.set(Some("a"));
    assert!(catch_unwind(AssertUnwindSafe(|| tree.render())).is_err());
    SHOWN.with(|store| store.update(|_| {}));
    let _ = tree.pump_tasks();
    let rendered = tree.last_render_log().iter().filter(|record| record.path.ends_with("poke"));
    assert_eq!(rendered.count(), 1);
    let _ = seen();
}

/// Counts its clicks, and panics once it has counted the first.
#[derive(Default)]
struct HalfDone(u32);

impl Component for HalfDone {
    type Props = ();
    type Message = ();
    unit_component!(HalfDone);
    fn view(&self) -> Node {
        let count = Node::label("count", self.0.to_string());
        Node::column("half", [Node::button("half-done", "Count"), count])
    }
    fn update(&mut self, _: Event) {
        self.0 += 1;
        assert!(self.0 > 1, "an update failed half way on purpose");
    }
}

#[test]
fn what_an_update_changed_before_it_panicked_is_shown_by_the_next_render() {
    quiet();
    let mut tree = ComponentTree::new(HalfDone::default());
    assert!(catch_unwind(AssertUnwindSafe(|| click(&mut tree, "half-done"))).is_err());
    assert_eq!(labels(&tree), ["0"]);
    SHOWN.with(|store| store.update(|_| {}));
    let _ = tree.pump_tasks();
    assert_eq!(labels(&tree), ["1"]);
    let _ = seen();
}

// ---------------------------------------------------------------------
// L3-F3: the rest of a component's own code
// ---------------------------------------------------------------------

thread_local! {
    /// What the effects of [`Busy`] did, in order.
    static EFFECTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Three effects, the first of which panics when [`SHOWN`] is 1; and so does
/// the cleanup of the second.
struct Busy(&'static str);

impl Component for Busy {
    type Props = &'static str;
    type Message = ();
    fn new(name: &'static str) -> Self {
        Self(name)
    }
    fn props(&self) -> &&'static str {
        &self.0
    }
    fn set_props(&mut self, _: &'static str) {}
    fn view(&self) -> Node {
        Node::column("busy", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (name, shown) = (self.0, context.select(&SHOWN.with(Store::clone), |shown| *shown));
        let did = |what: String| EFFECTS.with(|effects| effects.borrow_mut().push(what));
        for effect in 1..=3 {
            context.effect(effect.to_string(), shown, move |_| {
                assert!((effect, shown) != (1, 1), "an effect failed on purpose");
                did(format!("{name}{effect} runs"));
                Box::new(move || {
                    did(format!("{name}{effect} ends"));
                    assert!((effect, shown) != (2, 0), "a cleanup failed on purpose");
                })
            });
        }
        Node::label("busy", format!("{name} {shown}"))
    }
}

/// Two of them, in boundaries or not.
struct BusyPair(bool);

impl Component for BusyPair {
    type Props = bool;
    type Message = ();
    fn new(guarded: bool) -> Self {
        Self(guarded)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, _: bool) {}
    fn view(&self) -> Node {
        Node::column("pair", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let pair = ["a", "b"].map(|name| {
            if self.0 {
                context.boundary::<Busy>(name, name, SupervisionPolicy::Isolate, |_| {
                    Node::label("fallback", "fallback")
                })
            } else {
                context.child_with_props(name, name, Busy::new)
            }
        });
        Node::column("pair", pair)
    }
}

fn effects() -> Vec<String> {
    EFFECTS.with(|effects| std::mem::take(&mut *effects.borrow_mut()))
}

#[test]
fn an_effect_that_panics_keeps_no_other_from_running() {
    quiet();
    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(BusyPair::new(false));
    assert_eq!(effects().len(), 6);
    let went = show(&mut tree, 1);
    assert_eq!(went.as_deref(), Some("an effect failed on purpose"));
    let of = |name| {
        ["1 ends", "2 ends", "2 runs", "3 ends", "3 runs"].map(|what| format!("{name}{what}"))
    };
    assert_eq!(effects(), [of("a"), of("b")].concat());

    // The one that failed is no less declared: it runs with the next render.
    assert_eq!(show(&mut tree, 2), None);
    assert_eq!(effects().iter().filter(|did| did.ends_with("1 runs")).count(), 2);

    SHOWN.with(|store| store.set(0));
    let mut tree = ComponentTree::new(BusyPair::new(true));
    let _ = effects();
    assert_eq!(show(&mut tree, 1), None);
    assert_eq!(labels(&tree), ["fallback", "fallback"]);
    assert_eq!(tree.take_failures().len(), 2);
    let did = effects();
    let count = |what: &str| did.iter().filter(|did| did.ends_with(what)).count();
    assert_eq!(count("runs"), count("ends") - 6, "{did:?}");
}

/// Panics when an inspector looks at it.
#[derive(Default)]
struct Shy;

impl Component for Shy {
    type Props = ();
    type Message = ();
    unit_component!(Shy);
    fn view(&self) -> Node {
        Node::column("shy", [])
    }
    fn update(&mut self, _: Event) {}
    fn inspect(&self) -> Option<serde_json::Value> {
        panic!("a look at a component failed on purpose")
    }
    fn edit(&self, _: &str, _: &serde_json::Value) -> Option<()> {
        panic!("an edit failed on purpose")
    }
}

/// Panics when it is serialized or formatted.
#[derive(Clone, PartialEq)]
struct Unreadable;

impl serde::Serialize for Unreadable {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        panic!("a serialization failed on purpose")
    }
}

impl std::fmt::Debug for Unreadable {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("a description failed on purpose")
    }
}

const UNREADABLE: EnvKey<Unreadable> = EnvKey::new("test.unreadable", || Unreadable);

#[test]
fn looking_at_an_application_never_fails_it() {
    quiet();
    let _ = seen();
    let mut tree = ComponentTree::new(Shy);
    let path = tree.root_path().to_owned();
    assert_eq!(tree.inspect_components()[0].state, None);
    assert!(tree.inspected_states().is_empty());
    let refused = tree.edit_component(&path, "field", &serde_json::Value::Null).unwrap_err();
    assert!(refused.to_string().ends_with("an edit failed on purpose"), "{refused}");

    let store = Store::inspectable("unreadable", Unreadable);
    let stores = rustnative_core::state::inspect_stores();
    assert_eq!(
        stores.iter().find(|one| one.name == "unreadable").unwrap().value,
        serde_json::Value::Null
    );
    drop(store);

    tree.set_environment(&UNREADABLE, Unreadable);
    let described = tree.root_environment().describe();
    assert!(described.contains(&("test.unreadable", String::new())), "{described:?}");
    assert!(seen().iter().all(|(_, contained)| *contained));
}
