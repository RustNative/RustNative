//! The guarantee suites (`PLAN.md` Milestone 41, `docs/guarantees.md`):
//! each is a function over a [`ConformanceHost`], so the same assertions
//! hold every backend to the same guarantee. The headless backend runs
//! them in `tests/guarantees.rs`; Windows runs them in its own test module
//! over its native harness.
//!
//! Every suite checks that each action it takes had its effect before it
//! checks what must *not* have happened (L4-F17), and [`crate::mutants`]
//! holds, for every suite, a host that breaks exactly what the suite checks:
//! `tests/mutant_hosts.rs` fails if any suite passes against its mutant.

mod geometry;
mod input;
pub mod read_only;
mod session;

pub use geometry::padding_margin_gap_and_height_place_the_nodes;
pub use input::{
    a_close_request_reaches_the_root, a_component_moves_the_focus_along_its_rows,
    a_composition_commits_into_the_field, a_disabled_or_hidden_node_takes_no_accessibility_action,
    a_disabled_or_hidden_node_takes_no_input, a_drag_reports_its_movement,
    a_focus_move_commits_what_was_composed, a_held_enter_or_space_acts_once,
    a_key_that_is_held_down_says_so, a_lifecycle_change_reaches_the_root,
    a_paste_inserts_into_the_field, a_refused_close_keeps_the_window,
    a_resize_reaches_the_window_width, a_shortcut_reaches_its_command_before_the_focused_field,
    an_accessibility_invoke_reaches_the_node, an_arrow_key_follows_what_its_component_did,
    an_open_list_takes_the_keys_before_its_dialog, arrows_choose_among_radio_buttons,
    arrows_go_along_tabs_and_tools, arrows_stay_among_the_rows_in_view, composed_text_arrives_once,
    enter_confirms_the_dialog, enter_confirms_what_destroys_at_its_button_alone,
    escape_closes_the_dialog_on_top, hovering_enters_the_node, tab_moves_focus_in_order,
    tab_scrolls_the_focused_control_into_view,
};
pub use read_only::{
    a_read_only_control_takes_no_change, a_read_only_field_can_be_copied_from,
    assistive_technology_is_told_what_is_read_only,
};

pub use session::the_reference_session_leaves_the_same_trace;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{
    AnimatedProperty, ColumnStyle, Component, ComponentContext, Easing, Event, LayoutStyle,
    MotionPreference, Node, NodeId, Overflow, Size, SizeMode, Transition, Window,
};

use crate::host::{ConformanceHost, Driver, Unsupported};

/// Runs `script` on `host` showing `root`, and fails unless the host ran
/// the script exactly once: a host that never runs it would otherwise pass
/// every suite, whose assertions all live in the script (U38 fix round 1).
///
/// # Panics
///
/// The host ran the script no times, or more than once.
pub(crate) fn run<C, F>(
    host: &mut impl ConformanceHost,
    window: Window,
    root: F,
    script: &mut dyn FnMut(&mut dyn Driver),
) where
    C: Component,
    F: Fn() -> C + 'static,
{
    let name = host.name();
    let mut runs = 0_u32;
    host.run(window, root, &mut |driver| {
        runs += 1;
        script(driver);
    });
    assert_eq!(runs, 1, "{name}: the host ran the suite's script {runs} times, not once");
}

/// What a suite's components report back: how often each rendered, and
/// what reached them.
#[derive(Debug, Default)]
pub struct ProbeState {
    renders: RefCell<Vec<(&'static str, u32)>>,
    events: RefCell<Vec<String>>,
}

/// A shared handle on a [`ProbeState`]; equal to itself only, so it can be
/// a component's props without ever looking changed.
#[derive(Debug, Clone, Default)]
pub struct Probe(Rc<ProbeState>);

impl PartialEq for Probe {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Probe {
    pub(crate) fn rendered(&self, who: &'static str) {
        let mut renders = self.0.renders.borrow_mut();
        match renders.iter_mut().find(|(name, _)| *name == who) {
            Some((_, count)) => *count += 1,
            None => renders.push((who, 1)),
        }
    }

    /// How many times `who` rendered.
    #[must_use]
    pub fn renders(&self, who: &str) -> u32 {
        self.0.renders.borrow().iter().find(|(name, _)| *name == who).map_or(0, |(_, count)| *count)
    }

    pub(crate) fn record(&self, event: impl Into<String>) {
        self.0.events.borrow_mut().push(event.into());
    }

    /// Everything recorded, in order.
    #[must_use]
    pub fn events(&self) -> Vec<String> {
        self.0.events.borrow().clone()
    }
}

pub(crate) fn window() -> Window {
    Window::new("conformance", Size::new(360, 240))
}

/// Whether `target` is the node a component rendered with key `key` — at the
/// root or inside a child component, whose node identities are scoped.
pub(crate) fn is(target: NodeId, key: &str) -> bool {
    target.local_key().as_deref() == Some(key)
}

// ---------------------------------------------------------------------------
// The transient fast path (2.10)
// ---------------------------------------------------------------------------

struct Field {
    probe: Probe,
    value: String,
}

impl Component for Field {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe, value: String::new() }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        Node::text_input("field", self.value.clone())
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.probe.rendered("field");
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.probe.record(format!("text:{value}"));
            self.value = value;
        }
    }
}

struct Form {
    probe: Probe,
}

impl Component for Form {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.probe.rendered("form");
        let field = context.child_with_props("field", self.probe.clone(), Field::new);
        Node::column("form", [Node::label("title", "A form"), field])
    }
    fn update(&mut self, _: Event) {}
}

/// Text entry re-renders the component that owns the field — and nothing
/// above or beside it: the host control keeps its own text, and no tree
/// pass runs past the owner (2.10).
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn typing_renders_only_the_owning_component(host: &mut impl ConformanceHost) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    run(host, window(), move || Form::new(root.clone()), &mut |driver| {
        let form_before = probe.renders("form");
        let field_before = probe.renders("field");
        driver.type_text("field", "hello");
        // The keystrokes reached the field (L4-F17).
        assert_eq!(
            probe.events().last().map(String::as_str),
            Some("text:hello"),
            "{name}: the field holds what was typed"
        );
        assert_eq!(
            probe.renders("form"),
            form_before,
            "{name}: the form did not re-render for a keystroke"
        );
        assert!(probe.renders("field") > field_before, "{name}: the owning component saw the text");
    });
}

struct Scroller {
    probe: Probe,
}

impl Component for Scroller {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        let rows = (0..60).map(|index| {
            Node::label_with_layout(
                format!("row-{index}"),
                format!("Row {index}"),
                LayoutStyle::new().height(SizeMode::Fixed(24)),
            )
        });
        Node::column_with_layout(
            "list",
            rows,
            LayoutStyle::new().height(SizeMode::Fill),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.probe.rendered("scroller");
        self.view()
    }
    fn update(&mut self, _: Event) {}
}

/// Scrolling moves the viewport of the host's own objects and renders
/// nothing (2.10, Milestone 10).
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn scrolling_renders_nothing(host: &mut impl ConformanceHost) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    run(host, window(), move || Scroller::new(root.clone()), &mut |driver| {
        let before = probe.renders("scroller");
        let top = driver.scroll_offset("list");
        driver.scroll("list", 120);
        let first = driver.scroll_offset("list");
        driver.scroll("list", 240);
        let second = driver.scroll_offset("list");
        // The viewport moved, read back from the host (L4-F17): a wheel
        // route that goes nowhere fails here instead of passing.
        assert!(
            top < first && first < second,
            "{name}: scrolling moved the viewport ({top}, then {first}, then {second})"
        );
        assert_eq!(probe.renders("scroller"), before, "{name}: scrolling rendered");
    });
}

// ---------------------------------------------------------------------------
// Batching (C09)
// ---------------------------------------------------------------------------

struct Triple {
    probe: Probe,
    a: u32,
    b: u32,
    c: u32,
}

impl Component for Triple {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe, a: 0, b: 0, c: 0 }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("values", format!("{} {} {}", self.a, self.b, self.c)),
                Node::button("bump", "Bump"),
            ],
        )
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        // Every render observes all three or none of a message's changes.
        assert!(self.a == self.b && self.b == self.c, "a render observed a partial set of changes");
        self.probe.rendered("triple");
        self.view()
    }
    fn update(&mut self, event: Event) {
        self.probe.rendered("triple-message");
        if matches!(event, Event::Click { target } if is(target, "bump")) {
            self.a += 1;
            self.b += 1;
            self.c += 1;
        }
    }
}

/// One message, however many state changes it makes, is one render, and
/// no render observes a partial set of them (`C09`). (A click can be more
/// than one message — the button taking focus is one — so renders are
/// counted against the messages that reached the component.)
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn one_message_is_one_render(host: &mut impl ConformanceHost) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    run(host, window(), move || Triple::new(root.clone()), &mut |driver| {
        let renders = probe.renders("triple");
        let messages = probe.renders("triple-message");
        driver.click("bump");
        driver.click("bump");
        let delivered = probe.renders("triple-message") - messages;
        assert!(delivered >= 2, "{name}: both clicks reached the component");
        assert_eq!(probe.renders("triple") - renders, delivered, "{name}: one render per message");
    });
}

// ---------------------------------------------------------------------------
// Scope-bound cancellation
// ---------------------------------------------------------------------------

/// How long the loader's work takes, and what it sends then.
pub(crate) const LOAD: Duration = Duration::from_millis(40);
pub(crate) const LOADED: &str = "loaded";

struct Loader {
    probe: Probe,
}

impl Component for Loader {
    type Props = Probe;
    type Message = &'static str;
    fn new(probe: Probe) -> Self {
        Self { probe }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        Node::label("loader", "Loading")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, &'static str>) -> Node {
        context.effect("load", (), |effects| {
            let delay = effects.sleep(LOAD);
            effects.spawn(async move {
                delay.await;
                LOADED
            });
            Box::new(|| {})
        });
        self.view()
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, message: &'static str) {
        self.probe.record(message);
    }
    fn unmounted(&mut self) {
        self.probe.record("unmounted");
    }
}

struct Host {
    probe: Probe,
    showing: bool,
}

impl Component for Host {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe, showing: true }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        Node::label("unused", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children = vec![Node::button("unmount", "Unmount")];
        if self.showing {
            children.push(context.child_with_props("loader", self.probe.clone(), Loader::new));
        }
        Node::column("host", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if is(target, "unmount")) {
            self.showing = false;
        }
    }
}

/// A task never delivers to a component that has unmounted: its scope is
/// cancelled with its owner.
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn no_message_after_unmount(host: &mut impl ConformanceHost) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    run(host, window(), move || Host::new(root.clone()), &mut |driver| {
        driver.click("unmount");
        driver.advance(Duration::from_millis(200));
        // On a real host the task may win the race and deliver before the
        // click lands; what may never happen is a delivery after it.
        let events = probe.events();
        let unmounted = events.iter().position(|event| event == "unmounted");
        assert!(unmounted.is_some(), "{name}: the loader unmounted: {events:?}");
        assert_eq!(
            unmounted.map(|index| index + 1),
            Some(events.len()),
            "{name}: nothing after unmount: {events:?}"
        );
    });
    // And with no unmount, the same task does deliver: the test is not
    // vacuous.
    let probe = Probe::default();
    let root = probe.clone();
    run(host, window(), move || Loader::new(root.clone()), &mut |driver| {
        driver.advance(Duration::from_millis(200));
        assert_eq!(
            probe.events(),
            vec![LOADED.to_owned()],
            "{name}: a mounted component's task delivers"
        );
    });
}

// ---------------------------------------------------------------------------
// Native-object lifetime
// ---------------------------------------------------------------------------

struct Toggler {
    shown: Rc<Cell<bool>>,
    showing: bool,
}

impl Component for Toggler {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { shown: Rc::default(), showing: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("toggle", "Toggle")];
        if self.showing {
            children.push(Node::column(
                "panel",
                (0..10).map(|index| Node::label(format!("item-{index}"), format!("Item {index}"))),
            ));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if is(target, "toggle")) {
            self.showing = !self.showing;
            self.shown.set(self.showing);
        }
    }
}

/// Mounting and unmounting a subtree a hundred times leaves exactly the
/// native objects there were before: every realized object is released
/// with its node.
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn mount_unmount_returns_to_baseline(host: &mut impl ConformanceHost) {
    let name = host.name();
    run(host, window(), || Toggler::new(()), &mut |driver| {
        let baseline = driver.realized_objects();
        driver.click("toggle");
        let mounted = driver.realized_objects();
        assert!(mounted > baseline, "{name}: the panel realizes objects");
        driver.click("toggle");
        for _ in 0..99 {
            driver.click("toggle");
            driver.click("toggle");
        }
        assert_eq!(
            driver.realized_objects(),
            baseline,
            "{name}: back to baseline after 100 cycles"
        );
    });
}

// ---------------------------------------------------------------------------
// A task that wakes itself (L3-F22)
// ---------------------------------------------------------------------------

/// What a [`Spinner`]'s task and the suite share: whether to stop, and how
/// often it has been polled.
#[derive(Debug, Default)]
struct SpinState {
    stop: Cell<bool>,
    spins: Cell<u32>,
}

/// A shared handle on a [`SpinState`], equal to itself only.
#[derive(Debug, Clone, Default)]
struct Spin(Rc<SpinState>);

impl PartialEq for Spin {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Spin {
    /// How many times the task has been polled.
    fn spins(&self) -> u32 {
        self.0.spins.get()
    }
}

/// Ready once it has been polled once: the `yield_now` idiom.
struct YieldNow(bool);

impl std::future::Future for YieldNow {
    type Output = ();
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

/// Starts, once, a task on the window's thread that wakes itself on every
/// poll until told to stop; shows whether it was poked.
struct Spinner {
    props: (Probe, Spin),
    started: bool,
    poked: bool,
}

impl Component for Spinner {
    type Props = (Probe, Spin);
    type Message = ();
    fn new(props: (Probe, Spin)) -> Self {
        Self { props, started: false, poked: false }
    }
    fn props(&self) -> &(Probe, Spin) {
        &self.props
    }
    fn set_props(&mut self, props: (Probe, Spin)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column(
            "spinner",
            [
                Node::label("state", if self.poked { "poked" } else { "spinning" }),
                Node::button("poke", "Poke"),
                Node::button("stop", "Stop"),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.props.0.rendered("spinner");
        if !self.started {
            self.started = true;
            let spin = self.props.1.clone();
            context.task_scope().spawn_local(async move {
                while !spin.0.stop.get() {
                    spin.0.spins.set(spin.0.spins.get() + 1);
                    YieldNow(false).await;
                }
            });
        }
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if is(target, "poke")) {
            self.poked = true;
            self.props.0.record("poke");
        }
        if matches!(event, Event::Click { target } if is(target, "stop")) {
            self.props.1.0.stop.set(true);
            self.props.0.record("stop");
        }
    }
    fn message(&mut self, (): ()) {
        self.props.0.record("stopped");
    }
}

/// A task that wakes itself on every poll keeps running while the window
/// takes input and renders it: the host goes on after each pump through
/// its event queue, behind input and paint, never by pumping again from
/// inside its own loop (L3-F22, L3-RP2; [`rustnative_core::HostWake`]).
///
/// # Panics
///
/// When the guarantee does not hold on the host.
pub fn a_task_that_wakes_itself_leaves_input_and_paint(host: &mut impl ConformanceHost) {
    let probe = Probe::default();
    let spin = Spin::default();
    let props = (probe.clone(), spin.clone());
    let name = host.name();
    run(host, window(), move || Spinner::new(props.clone()), &mut |driver| {
        driver.advance(Duration::from_millis(50));
        let before = spin.spins();
        assert!(before > 0, "{name}: the task is running");
        let renders = probe.renders("spinner");
        driver.click("poke");
        assert!(
            probe.events().iter().any(|event| event == "poke"),
            "{name}: the click reached the window while the task spun"
        );
        assert!(
            probe.renders("spinner") > renders,
            "{name}: the window rendered the click while the task spun"
        );
        driver.advance(Duration::from_millis(50));
        assert!(spin.spins() > before, "{name}: the task kept running after the click");
        assert!(
            !probe.events().iter().any(|event| event == "stopped"),
            "{name}: the task did not stop before it was told to"
        );
        driver.click("stop");
        driver.advance(Duration::from_millis(50));
        assert!(
            probe.events().iter().any(|event| event == "stopped"),
            "{name}: the task stopped once told"
        );
    });
}

// ---------------------------------------------------------------------------
// Animation (Milestone 27)
// ---------------------------------------------------------------------------

/// How long the panel takes to move: long enough that a host's real frames
/// land well inside it on a loaded machine.
const MOTION: Duration = Duration::from_millis(1_000);

/// A panel that moves down, over [`MOTION`], when the space above it grows,
/// and under it a mark that nothing animates: where the mark goes, the panel
/// is to end.
struct Mover {
    probe: Probe,
    lowered: bool,
}

impl Component for Mover {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self { probe, lowered: false }
    }
    fn props(&self) -> &Probe {
        &self.probe
    }
    fn set_props(&mut self, probe: Probe) {
        self.probe = probe;
    }
    fn view(&self) -> Node {
        let fixed =
            |height| LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(height));
        let above = if self.lowered { 96 } else { 0 };
        Node::column(
            "root",
            [
                Node::button("move", "Move"),
                Node::column_with_layout("space", [], fixed(above), ColumnStyle::new()),
                Node::column_with_layout("panel", [], fixed(32), ColumnStyle::new())
                    .with_transition(
                        AnimatedProperty::Position,
                        Transition::new(MOTION).easing(Easing::Linear),
                    ),
                Node::column_with_layout("mark", [], fixed(8), ColumnStyle::new()),
            ],
        )
    }
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        self.probe.rendered("mover");
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if is(target, "move")) {
            self.lowered = true;
        }
    }
}

/// The panel moved as far as the mark, which no animation holds back: it is at
/// its end, not somewhere on the way. (A host may round the two apart.)
fn assert_ended(host: &str, panel: (i32, i32), mark: (i32, i32)) {
    let (moved, end) = (panel.1 - panel.0, mark.1 - mark.0);
    assert!(end > 0, "{host}: what is under the panel went down with it: {mark:?}");
    assert!(
        (moved - end).abs() <= 1,
        "{host}: the panel ended where its layout puts it, {end} lower, not {moved}"
    );
}

/// Clicks `move` under `motion`, and reads where the panel is drawn before
/// the click and then every ten milliseconds for `watched`; it is at its end
/// by then. `check` takes those places and how many times the panel's
/// component rendered meanwhile.
fn watch_the_panel(
    host: &mut impl ConformanceHost,
    suite: &'static str,
    (motion, watched): (MotionPreference, Duration),
    check: impl Fn(&[i32], u32),
) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    let mut outcome = Ok(());
    let step = Duration::from_millis(10);
    let watch = |driver: &mut dyn Driver| -> Result<(), Unsupported> {
        driver.set_motion(motion)?;
        let before = probe.renders("mover");
        let mut tops = vec![driver.top("panel")?];
        let mark = driver.top("mark")?;
        driver.click("move");
        for _ in 0..watched.as_millis() / step.as_millis() {
            driver.advance(step);
            tops.push(driver.top("panel")?);
        }
        let (first, last) = (tops[0], tops[tops.len() - 1]);
        check(&tops, probe.renders("mover") - before);
        assert_ended(name, (first, last), (mark, driver.top("mark")?));
        Ok(())
    };
    run(host, window(), move || Mover::new(root.clone()), &mut |driver| outcome = watch(driver));
    match outcome {
        Ok(()) => crate::gaps::reached(name, suite),
        Err(Unsupported) => crate::gaps::unreachable(name, suite),
    }
}

/// A declared transition moves the host's own object through places between
/// the old and the new, ends at the new one, and renders nothing on the way.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot watch
/// a transition there and the gap is not declared.
pub fn animation_frames_render_nothing(host: &mut impl ConformanceHost) {
    let name = host.name();
    let motion = (MotionPreference::Full, 2 * MOTION);
    watch_the_panel(host, "animation_frames_render_nothing", motion, |tops, renders| {
        // Clicking a button can be more than one message (it takes focus),
        // each its own render.
        assert!(
            (1..=2).contains(&renders),
            "{name}: the click rendered, and no animation frame did: {renders} renders"
        );
        let (first, last) = (tops[0], tops[tops.len() - 1]);
        assert!(
            tops.iter().any(|top| first < *top && *top < last),
            "{name}: the panel was drawn between where it was and where it went: {tops:?}"
        );
    });
}

/// With reduced motion, what would have moved is at its end from the first
/// frame, and never drawn between.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot watch
/// a transition there and the gap is not declared.
pub fn reduced_motion_arrives_at_once(host: &mut impl ConformanceHost) {
    let name = host.name();
    // Half the motion's length: it cannot have ended by running.
    let motion = (MotionPreference::Reduced, MOTION / 2);
    watch_the_panel(host, "reduced_motion_arrives_at_once", motion, |tops, _| {
        let (first, last) = (tops[0], tops[tops.len() - 1]);
        assert!(
            tops.iter().all(|top| *top == first || *top == last),
            "{name}: reduced motion drew no place between the two: {tops:?}"
        );
    });
}

/// Reduced motion turned on while something moves takes it to its end, and
/// it moves no more.
///
/// It gives the host 125 ms and watches a position only. That the motion ends
/// within one frame is held by the tests of the core's `Timeline` and of the
/// headless backend, and is not measured on a real window.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot watch
/// a transition there and the gap is not declared.
pub fn reduced_motion_ends_what_is_moving(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "reduced_motion_ends_what_is_moving";
    let mut outcome = Ok(());
    let watch = |driver: &mut dyn Driver| -> Result<(), Unsupported> {
        driver.set_motion(MotionPreference::Full)?;
        let (first, mark) = (driver.top("panel")?, driver.top("mark")?);
        driver.click("move");
        driver.advance(MOTION / 8);
        driver.set_motion(MotionPreference::Reduced)?;
        // Several frames, on a host that draws at its own pace.
        driver.advance(MOTION / 8);
        let ended = driver.top("panel")?;
        assert!(first < ended, "{name}: the panel moved: {first}, {ended}");
        // Well before the motion would have ended by running.
        for _ in 0..10 {
            driver.advance(MOTION / 50);
            assert_eq!(driver.top("panel")?, ended, "{name}: the panel moves no more");
        }
        assert_ended(name, (first, ended), (mark, driver.top("mark")?));
        Ok(())
    };
    let root = Probe::default();
    run(host, window(), move || Mover::new(root.clone()), &mut |driver| outcome = watch(driver));
    match outcome {
        Ok(()) => crate::gaps::reached(name, suite),
        Err(Unsupported) => crate::gaps::unreachable(name, suite),
    }
}

/// Every suite, in order: the five behavioural guarantees, then one suite
/// per input category of the driver (L4-F8), then the responsiveness of a
/// window whose task wakes itself, then where the nodes lie, then animation,
/// then what a read-only control is.
pub fn all(host: &mut impl ConformanceHost) {
    typing_renders_only_the_owning_component(host);
    scrolling_renders_nothing(host);
    one_message_is_one_render(host);
    no_message_after_unmount(host);
    mount_unmount_returns_to_baseline(host);
    tab_moves_focus_in_order(host);
    tab_scrolls_the_focused_control_into_view(host);
    arrows_choose_among_radio_buttons(host);
    arrows_go_along_tabs_and_tools(host);
    an_arrow_key_follows_what_its_component_did(host);
    arrows_stay_among_the_rows_in_view(host);
    a_component_moves_the_focus_along_its_rows(host);
    a_shortcut_reaches_its_command_before_the_focused_field(host);
    escape_closes_the_dialog_on_top(host);
    enter_confirms_the_dialog(host);
    enter_confirms_what_destroys_at_its_button_alone(host);
    an_open_list_takes_the_keys_before_its_dialog(host);
    a_held_enter_or_space_acts_once(host);
    a_key_that_is_held_down_says_so(host);
    a_resize_reaches_the_window_width(host);
    a_lifecycle_change_reaches_the_root(host);
    a_close_request_reaches_the_root(host);
    a_refused_close_keeps_the_window(host);
    hovering_enters_the_node(host);
    a_drag_reports_its_movement(host);
    a_composition_commits_into_the_field(host);
    composed_text_arrives_once(host);
    a_focus_move_commits_what_was_composed(host);
    a_paste_inserts_into_the_field(host);
    an_accessibility_invoke_reaches_the_node(host);
    a_disabled_or_hidden_node_takes_no_input(host);
    a_disabled_or_hidden_node_takes_no_accessibility_action(host);
    a_task_that_wakes_itself_leaves_input_and_paint(host);
    padding_margin_gap_and_height_place_the_nodes(host);
    animation_frames_render_nothing(host);
    reduced_motion_arrives_at_once(host);
    reduced_motion_ends_what_is_moving(host);
    a_read_only_control_takes_no_change(host);
    a_read_only_field_can_be_copied_from(host);
    assistive_technology_is_told_what_is_read_only(host);
    the_reference_session_leaves_the_same_trace(host);
}

/// The name of every suite [`all`] runs, in order.
pub const NAMES: &[&str] = &[
    "typing_renders_only_the_owning_component",
    "scrolling_renders_nothing",
    "one_message_is_one_render",
    "no_message_after_unmount",
    "mount_unmount_returns_to_baseline",
    "tab_moves_focus_in_order",
    "tab_scrolls_the_focused_control_into_view",
    "arrows_choose_among_radio_buttons",
    "arrows_go_along_tabs_and_tools",
    "an_arrow_key_follows_what_its_component_did",
    "arrows_stay_among_the_rows_in_view",
    "a_component_moves_the_focus_along_its_rows",
    "a_shortcut_reaches_its_command_before_the_focused_field",
    "escape_closes_the_dialog_on_top",
    "enter_confirms_the_dialog",
    "enter_confirms_what_destroys_at_its_button_alone",
    "an_open_list_takes_the_keys_before_its_dialog",
    "a_held_enter_or_space_acts_once",
    "a_key_that_is_held_down_says_so",
    "a_resize_reaches_the_window_width",
    "a_lifecycle_change_reaches_the_root",
    "a_close_request_reaches_the_root",
    "a_refused_close_keeps_the_window",
    "hovering_enters_the_node",
    "a_drag_reports_its_movement",
    "a_composition_commits_into_the_field",
    "composed_text_arrives_once",
    "a_focus_move_commits_what_was_composed",
    "a_paste_inserts_into_the_field",
    "an_accessibility_invoke_reaches_the_node",
    "a_disabled_or_hidden_node_takes_no_input",
    "a_disabled_or_hidden_node_takes_no_accessibility_action",
    "a_task_that_wakes_itself_leaves_input_and_paint",
    "padding_margin_gap_and_height_place_the_nodes",
    "animation_frames_render_nothing",
    "reduced_motion_arrives_at_once",
    "reduced_motion_ends_what_is_moving",
    "a_read_only_control_takes_no_change",
    "a_read_only_field_can_be_copied_from",
    "assistive_technology_is_told_what_is_read_only",
    "the_reference_session_leaves_the_same_trace",
];
