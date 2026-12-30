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

use rustnative_core::environment::SizeClass;
use rustnative_core::{
    ColumnStyle, Component, ComponentContext, Control, Event, ExtentCache, ItemExtent, KeyCode,
    KeyModifiers, LayoutStyle, Lifecycle, Node, NodeId, ServiceError, Services, Size, SizeMode,
    StateChange, StateStore, Store, Theme, VirtualListStyle, VirtualRange, Window,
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

/// A radio button and a switch that show what they were last told.
struct Choices {
    plan: bool,
    wifi: bool,
}

impl Component for Choices {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { plan: false, wifi: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [Node::radio("plan", "Plan", self.plan), Node::toggle("wifi", "Wi-Fi", self.wifi)],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Toggled { target, on } if target.is_key("plan") => self.plan = on,
            Event::Toggled { target, on } if target.is_key("wifi") => self.wifi = on,
            _ => {}
        }
    }
}

/// L4-F3: a click turns a radio button on and never off again, and turns a
/// switch to its other side each time.
#[test]
fn a_click_turns_a_radio_button_on_and_flips_a_switch() {
    let window = Window::new("choices", Size::new(300, 200));
    let mut app = HeadlessApp::launch(window, || Choices::new(()));
    for (clicks, wifi) in [(1, true), (2, false), (3, true)] {
        app.click(&Query::key("plan")).unwrap();
        app.click(&Query::key("wifi")).unwrap();
        let control = |key| app.find(&Query::key(key)).unwrap().control.clone();
        let plan = Control::Radio { label: "Plan".into(), selected: true };
        assert_eq!(control("plan"), Some(plan), "after {clicks} clicks");
        let switch = Control::Toggle { label: "Wi-Fi".into(), on: wifi };
        assert_eq!(control("wifi"), Some(switch), "after {clicks} clicks");
    }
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

/// A list that is another height each time its range moves, which moves its
/// range again.
struct RestlessList {
    low: bool,
}

impl Component for RestlessList {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { low: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let height = SizeMode::Fixed(if self.low { 40 } else { 400 });
        let style = VirtualListStyle::new(1_000, ItemExtent::Fixed(20));
        let layout = LayoutStyle::new().height(height);
        // Not the window's own node, which is as high as the window.
        Node::column("page", [Node::virtual_list_with_layout("list", style, layout, [])])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::VisibleRangeChanged { .. }) {
            self.low = !self.low;
        }
    }
}

/// L4-F4: a list whose range never rests fails, as a tree that never settles.
#[test]
#[should_panic(expected = "a virtual list's range still moved after 8 rounds")]
fn a_range_that_never_rests_fails() {
    let window = Window::new("list", Size::new(300, 600));
    let _app = HeadlessApp::launch(window, || RestlessList::new(()));
}

/// A panel that is narrow while it is wide, and wide while it is narrow.
struct RestlessPanel;

impl Component for RestlessPanel {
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
        let narrow = context
            .container_classes("panel")
            .is_some_and(|classes| classes.width == SizeClass::Compact);
        let layout = LayoutStyle::new().width(SizeMode::Fixed(if narrow { 900 } else { 100 }));
        Node::column("root", [Node::column_with_layout("panel", [], layout, ColumnStyle::new())])
    }
}

/// L4-F4: a container whose size never rests fails as well.
#[test]
#[should_panic(expected = "container sizes still changed after 4 rounds")]
fn a_container_that_never_rests_fails() {
    let window = Window::new("panel", Size::new(1_000, 600));
    let _app = HeadlessApp::launch(window, || RestlessPanel::new(()));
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

/// Controls that `read_only` says a person can only read, but the first radio
/// button, which is always theirs; and what it hears of them. A second letter
/// in the text makes it read-only.
struct Reads {
    read_only: bool,
    name: String,
    heard: Vec<Event>,
}

impl Component for Reads {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { read_only: true, name: String::new(), heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mark = |node: Node, name: &str| {
            let info = node.accessibility().clone().name(name).focusable(true);
            node.with_accessibility(info.read_only(self.read_only))
        };
        let heard = self.heard.iter().map(|event| match event {
            Event::TextChanged { value, .. } => format!("text {value}"),
            Event::Toggled { target, on } => format!("{} {on}", target.local_key().unwrap()),
            other => format!("{other:?}"),
        });
        Node::column(
            "root",
            [
                Node::label("heard", heard.collect::<Vec<_>>().join(", ")),
                mark(Node::text_input("name", &self.name), "Name"),
                mark(Node::checkbox("tick", "Tick", false), "Tick"),
                mark(Node::slider("volume", 5, 0, 10), "Volume"),
                Node::radio("mine", "Mine", true),
                mark(Node::radio("theirs", "Theirs", false), "Theirs"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match &event {
            Event::TextChanged { value, .. } => {
                self.name.clone_from(value);
                self.read_only = value.len() > 1;
            }
            Event::Toggled { .. } | Event::ValueChanged { .. } | Event::TextInput { .. } => {}
            _ => return,
        }
        self.heard.push(event);
    }
}

/// No key changes a control that is read-only, as on a host, and none is
/// refused for what it would have done; an arrow goes to a read-only radio
/// button and does not choose it.
#[test]
fn no_key_changes_a_read_only_control() {
    let mut app = HeadlessApp::launch(Window::new("reads", Size::new(300, 300)), || Reads::new(()));
    let plain = KeyModifiers::default();
    for (at, keys) in [
        ("name", vec![KeyCode::Character('A'), KeyCode::Space, KeyCode::Backspace]),
        ("tick", vec![KeyCode::Space, KeyCode::Enter]),
        ("volume", vec![KeyCode::ArrowUp, KeyCode::Home]),
        ("mine", vec![KeyCode::ArrowDown]),
    ] {
        app.press(KeyCode::Tab, plain);
        assert_eq!(app.realized().focused(), Some(NodeId::from_key(at)));
        for key in keys {
            app.press(key, plain);
        }
    }
    // The driver puts a letter into the field itself, before anybody hears.
    let name = app.find(&Query::key("name")).unwrap().text.clone();
    assert_eq!(name.unwrap_or_default(), "");
    assert_eq!(app.realized().focused(), Some(NodeId::from_key("theirs")));
    app.press(KeyCode::Space, plain);
    assert_eq!(app.find(&Query::key("heard")).unwrap().text.clone().unwrap_or_default(), "");
}

/// A field that becomes read-only as a person types in it takes no more.
#[test]
fn typing_ends_where_a_field_becomes_read_only() {
    let mut app = HeadlessApp::launch(Window::new("reads", Size::new(300, 300)), || Reads {
        read_only: false,
        ..Reads::new(())
    });
    let refused = app.type_text(&Query::key("name"), "abc").unwrap_err().to_string();
    assert!(refused.contains("read-only; 2 of 3 characters were typed"), "{refused}");
    let heard = app.find(&Query::key("heard")).unwrap().text.clone();
    assert_eq!(heard.as_deref(), Some("text a, text ab"));
}
