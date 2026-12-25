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

use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, ManualExecutor, Node, NodeId, Scheduler,
    Services, Store, SupervisionPolicy, Theme,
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
