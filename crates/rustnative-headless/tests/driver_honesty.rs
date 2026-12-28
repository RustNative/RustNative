//! A driver action that cannot do what it says fails, rather than doing
//! nothing and letting the test pass (L4.3: L4-F3, F4, F5, F6, F7, F21).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustnative_core::{
    Component, ComponentContext, Control, Event, ExtentCache, ItemExtent, LayoutStyle, Lifecycle,
    Node, NodeId, ServiceError, Services, Size, SizeMode, StateChange, StateStore, Store, Theme,
    VirtualListStyle, VirtualRange, Window,
};
use rustnative_headless::{HeadlessApp, Query};

struct Form {
    remember: bool,
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { remember: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::checkbox("remember", "Remember me", self.remember),
                Node::slider("volume", 5, 0, 10),
                Node::multiline_text("notes", ""),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::Toggled { on, .. } = event {
            self.remember = on;
        }
    }
}

fn form() -> HeadlessApp {
    HeadlessApp::launch(Window::new("form", Size::new(300, 200)), || Form::new(()))
}

/// L4-F3: clicking a check box toggles it, as a pointer does.
#[test]
fn clicking_a_check_box_toggles_it() {
    let mut app = form();
    app.click(&Query::key("remember")).unwrap();
    let remember = app.find(&Query::key("remember")).unwrap();
    assert!(matches!(remember.control, Some(Control::Checkbox { checked: true, .. })));
}

/// L4-F3: a control a click does not operate says so, and the refused
/// click changes nothing: focus stays where it was.
#[test]
fn clicking_a_slider_is_refused_and_moves_no_focus() {
    let mut app = form();
    app.click(&Query::key("remember")).unwrap();
    let before = app.realized().focused();
    assert!(app.click(&Query::key("volume")).is_err(), "a click does not set a slider's value");
    assert_eq!(app.realized().focused(), before);
}

/// L4-F3: a click on a text area focuses it, as on a native host.
#[test]
fn clicking_a_multi_line_field_focuses_it() {
    let mut app = form();
    app.click(&Query::key("notes")).unwrap();
    assert_eq!(app.realized().focused(), Some(NodeId::from_key("notes")));
}

/// Every render starts a task that finishes at once and renders again.
struct Restless;

impl Component for Restless {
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
        Node::label("busy", "busy")
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.spawn(async {});
        self.view()
    }
}

/// L4-F4: a tree that never settles fails, instead of looking settled.
#[test]
#[should_panic(expected = "did not settle")]
fn a_tree_that_never_settles_fails() {
    let _app = HeadlessApp::launch(Window::new("busy", Size::new(100, 100)), || Restless::new(()));
}

/// Changes what it reads each time it renders.
struct Chasing(Store<u32>);

impl Component for Chasing {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Store::new("ticks", 0))
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("chasing", "chasing")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let ticks = context.select(&self.0, |ticks| *ticks);
        self.0.set(ticks + 1);
        self.view()
    }
}

/// U36 R4: settling stopped once the tree was no longer retried, as if it
/// had settled.
#[test]
#[should_panic(expected = "did not settle: rendering did not settle: component `main`")]
fn components_that_keep_each_other_stale_are_named() {
    let _app = HeadlessApp::launch(Window::new("stale", Size::new(100, 100)), || Chasing::new(()));
}

/// [`Chasing`], once its container has a size: a layout after the first
/// render.
struct ChasingOnceMeasured(Chasing);

impl Component for ChasingOnceMeasured {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Chasing::new(()))
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("panel", [self.0.view()])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if context.container_classes("panel").is_some() {
            self.0.render(context);
        }
        self.view()
    }
}

/// U36 N1: settling looked before it reported the sizes, and not after.
#[test]
#[should_panic(expected = "did not settle: rendering did not settle: component `main`")]
fn components_that_a_size_sets_off_are_named() {
    let _app = HeadlessApp::launch(Window::new("sized", Size::new(400, 300)), || {
        ChasingOnceMeasured::new(())
    });
}

/// [`Chasing`], with a mistake that each render finds first.
struct ChasingWithAMistake(Chasing);

impl Component for ChasingWithAMistake {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Chasing::new(()))
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        self.0.view()
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for _ in 0..2 {
            context.deferred("twice", (), |()| ());
        }
        self.0.render(context)
    }
}

/// U36 N1: only the first error of a render was looked at.
#[test]
#[should_panic(expected = "did not settle: rendering did not settle: component `main`")]
fn components_that_keep_each_other_stale_are_named_beside_another_mistake() {
    let _app = HeadlessApp::launch(Window::new("both", Size::new(100, 100)), || {
        ChasingWithAMistake::new(())
    });
}

/// Renders the items of its visible range, each 40 pixels tall, from an
/// estimate of 10.
struct Feed {
    range: VirtualRange,
}

impl Component for Feed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let items = (self.range.first..self.range.last_exclusive).map(|index| {
            Node::label_with_layout(
                format!("item-{index}"),
                "item",
                LayoutStyle::new().height(SizeMode::Fixed(40)),
            )
            .with_item_index(index)
        });
        Node::virtual_list_with_layout(
            "feed",
            VirtualListStyle::new(100, ItemExtent::Estimated(10)),
            LayoutStyle::new().height(SizeMode::Fixed(100)),
            items,
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
}

/// L4-F5: the visible range comes from what the items measured, kept
/// across settles, not from the estimate rebuilt every time.
#[test]
fn a_virtual_list_ranges_by_what_its_items_measured() {
    let app = HeadlessApp::launch(Window::new("feed", Size::new(200, 100)), || Feed::new(()));
    let style = VirtualListStyle::new(100, ItemExtent::Estimated(10));
    let estimated =
        VirtualRange::compute(0, 100, &ExtentCache::new(100, style.extent), style.overscan);
    let mut measured = ExtentCache::new(100, style.extent);
    for index in 0..estimated.last_exclusive {
        measured.record(index, 40);
    }
    let measured = VirtualRange::compute(0, 100, &measured, style.overscan);
    assert_ne!(estimated, measured, "the case distinguishes the two");
    assert_eq!(app.realized().realized_range(NodeId::from_key("feed")), measured);
}

struct Broken;

impl StateStore for Broken {
    fn load(&self, _: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(None)
    }
    fn save(&self, _: &str, _: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }
    fn remove(&self, _: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        _: &str,
        _: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }
}

/// Keeps one persisted value, so a flush has something to write.
struct Kept {
    count: Option<rustnative_core::Persisted<u32>>,
}

impl Component for Kept {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("more", "More")
    }
    fn update(&mut self, _: Event) {
        if let Some(count) = &self.count {
            count.set(&(count.get() + 1));
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.count.is_none() {
            self.count = Some(context.persisted("count", 0));
        }
        self.view()
    }
}

/// L4-F6: a lifecycle transition whose flush failed reports the failure.
#[test]
fn a_failed_flush_on_a_lifecycle_transition_is_reported() {
    let services = Services::default().with_state_store(Arc::new(Broken));
    let mut app = HeadlessApp::launch_with(
        Window::new("kept", Size::new(100, 100)),
        services,
        Theme::default(),
        || Kept::new(()),
    );
    app.click(&Query::key("more")).unwrap();
    assert!(app.lifecycle(Lifecycle::Suspending).is_err());
}

struct Duplicated;

impl Component for Duplicated {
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
        Node::column("root", [Node::label("twice", "a"), Node::label("twice", "b")])
    }
    fn update(&mut self, _: Event) {}
}

/// L4-F6: a tree no backend can realize fails the test, instead of
/// leaving the previous realization standing.
#[test]
#[should_panic(expected = "cannot be realized")]
fn a_tree_with_a_duplicate_key_fails() {
    let _app = HeadlessApp::launch(Window::new("dup", Size::new(100, 100)), || Duplicated::new(()));
}

/// L4-F7: a missing preview golden fails unless creation is asked for.
#[test]
#[should_panic(expected = "RUSTNATIVE_BLESS=1")]
fn a_missing_preview_golden_fails() {
    let directory = std::env::temp_dir().join(format!("rn-missing-golden-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let previews = [rustnative_core::preview::Preview::new("lonely", || Node::label("a", "A"))];
    rustnative_headless::preview_goldens(&previews, &directory);
}

/// Starts an hour-long timer when it mounts.
struct Sleeper {
    started: bool,
}

impl Component for Sleeper {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { started: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("z", "z")
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.started {
            self.started = true;
            let delay = context.sleep(Duration::from_secs(3600));
            context.spawn(delay);
        }
        self.view()
    }
}

/// L4-F21: exhaustive mode survives a kill and restore.
#[test]
#[should_panic(expected = "task(s) still pending")]
fn exhaustive_mode_survives_a_kill_and_restore() {
    let app = HeadlessApp::launch(Window::new("z", Size::new(100, 100)), || Sleeper::new(()))
        .exhaustive();
    let app = app.kill_and_restore();
    drop(app);
}

/// L4-F21: and a relaunch with a deep link.
#[test]
#[should_panic(expected = "task(s) still pending")]
fn exhaustive_mode_survives_a_relaunch_with_a_deep_link() {
    let app = HeadlessApp::launch(Window::new("z", Size::new(100, 100)), || Sleeper::new(()))
        .exhaustive();
    let app = app.relaunch_with_deep_link("app://z");
    drop(app);
}

/// Counts its own drops, as a component that saves in `Drop` would run there.
struct SavesOnDrop {
    dropped: Arc<AtomicUsize>,
}

impl Component for SavesOnDrop {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { dropped: Arc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("d", "d")
    }
    fn update(&mut self, _: Event) {}
}

impl Drop for SavesOnDrop {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

/// L4-F2: a process that ended runs no destructor, whichever way the next one
/// starts, so nothing that only `Drop` saves survives it.
#[test]
fn a_kill_runs_no_destructor() {
    type Restart = fn(HeadlessApp) -> HeadlessApp;
    let restarts: [(&str, Restart); 3] = [
        ("kill_and_restore", HeadlessApp::kill_and_restore),
        ("terminate_and_relaunch", HeadlessApp::terminate_and_relaunch),
        ("relaunch_with_deep_link", |app| app.relaunch_with_deep_link("notes://app/items/1")),
    ];
    for (name, restart) in restarts {
        let dropped = Arc::new(AtomicUsize::new(0));
        let root = Arc::clone(&dropped);
        let window = Window::new("d", Size::new(100, 100));
        let app = HeadlessApp::launch(window, move || SavesOnDrop { dropped: Arc::clone(&root) });
        let restored = restart(app);
        assert_eq!(dropped.load(Ordering::SeqCst), 0, "{name} dropped the ended process's root");
        drop(restored);
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "an application that is dropped is counted");
    }
}

/// Waits twice on the window's thread, then reports.
struct TwoSleeps {
    done: bool,
    started: bool,
}

impl Component for TwoSleeps {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { done: false, started: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("state", if self.done { "done" } else { "waiting" })
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.done = true;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.started {
            self.started = true;
            let first = context.sleep(Duration::from_millis(10));
            let scheduler = context.task_scope().scheduler().clone();
            context.spawn_local(async move {
                first.await;
                // Armed only once the first has fired and this task ran.
                scheduler.sleep(Duration::from_millis(10)).await;
            });
        }
        self.view()
    }
}

/// M3: a delay armed in answer to one that fired comes due within the same
/// `advance`, at its own time, as on a real clock.
#[test]
fn a_delay_armed_after_another_fires_within_the_same_advance() {
    let mut app =
        HeadlessApp::launch(Window::new("sleeps", Size::new(300, 200)), || TwoSleeps::new(()));
    app.advance(Duration::from_millis(500));
    assert!(app.find(&Query::text("done")).is_ok(), "both delays fired within one advance");
}
