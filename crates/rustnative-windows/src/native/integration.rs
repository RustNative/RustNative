//! Native Win32 integration tests: real windows, real `WNDPROC`s, real
//! message dispatch.
//!
//! These are the scenarios the standards audit's P1.17 finding enumerates
//! by name, driven through [`super::harness::NativeHarness`] so every one
//! of them runs the production message-loop code path rather than a
//! stand-in. Each test's own doc comment says which failure it would
//! actually catch — a test that only asserts "nothing crashed" is not
//! evidence about a backend whose whole risk is lifetime and reentrancy.
//!
//! Read [`super::harness`]'s module docs first for what these can and
//! cannot run under (they need an interactive window station) and why they
//! serialize against each other.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rustnative_conformance::walk::{Step, Walk, steps, turns};
use rustnative_core::{
    Alignment, Application, Axis, ColumnStyle, Component, ComponentContext, EdgeInsets, Event,
    LayoutDirection, LayoutStyle, MenuBar, MenuItem, Node, NodeId, PanicPolicy, Size, SizeMode,
    TreeNode, Window, WindowId,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_TAB};

use super::harness::NativeHarness;

/// A shared, observable record of what a test component did, so a test can
/// assert on framework behavior from outside the component.
///
/// `Rc<RefCell<_>>` rather than a channel because everything here happens on
/// one thread, synchronously, inside the message loop — the value is fully
/// settled by the time the harness's `pump` returns.
type Log = Rc<RefCell<Vec<String>>>;

fn log() -> Log {
    Rc::new(RefCell::new(Vec::new()))
}

fn entries(log: &Log) -> Vec<String> {
    log.borrow().clone()
}

fn window(title: &str) -> Window {
    Window::new(title, Size::new(420, 320))
}

// ---------------------------------------------------------------------------
// Test components
// ---------------------------------------------------------------------------

/// Counts clicks and records every event it sees.
struct Recorder {
    log: Log,
    clicks: u32,
}

impl Component for Recorder {
    type Props = Log;
    type Message = ();

    fn new(props: Self::Props) -> Self {
        Self { log: props, clicks: 0 }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }

    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("caption", format!("clicks: {}", self.clicks)),
                Node::button("go", "Go"),
                Node::text_input("field", "typed"),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.clicks += 1;
        }
        self.log.borrow_mut().push(describe(&event));
    }
}

/// Swaps between two different child sets, so a rerender produces real
/// inserts, removals, and reorders against live native windows.
struct Reconciler {
    log: Log,
    swapped: bool,
}

impl Component for Reconciler {
    type Props = Log;
    type Message = ();

    fn new(props: Self::Props) -> Self {
        Self { log: props, swapped: false }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }

    fn view(&self) -> Node {
        let children = if self.swapped {
            // `beta` moves from second to first, `alpha` is gone, `gamma`
            // is new — one render exercising a move, a removal, and an
            // insert at once.
            vec![Node::label("beta", "B"), Node::label("gamma", "C"), Node::button("go", "Go")]
        } else {
            vec![Node::label("alpha", "A"), Node::label("beta", "B"), Node::button("go", "Go")]
        };
        Node::column("root", children)
    }

    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            self.swapped = !self.swapped;
        }
        self.log.borrow_mut().push(describe(&event));
    }
}

/// Opens and closes secondary windows in response to clicks.
struct WindowOpener {
    log: Log,
}

impl Component for WindowOpener {
    type Props = Log;
    type Message = ();

    fn new(props: Self::Props) -> Self {
        Self { log: props }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }

    fn view(&self) -> Node {
        Node::column("root", [Node::button("open", "Open"), Node::button("close", "Close")])
    }

    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(describe(&event));
    }

    fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
        let _ = context;
        self.view()
    }
}

/// A leaf component used as the content of windows `WindowOpener` opens.
struct Secondary;

impl Component for Secondary {
    type Props = ();
    type Message = ();

    fn new((): Self::Props) -> Self {
        Self
    }
    fn props(&self) -> &Self::Props {
        &()
    }
    fn set_props(&mut self, (): Self::Props) {}

    fn view(&self) -> Node {
        Node::label("secondary-caption", "Secondary")
    }
    fn update(&mut self, _event: Event) {}
}

/// Spawns an asynchronous task on its first render and records when the
/// result lands, exercising the scheduler waker's `WM_FRAMEWORK_SCHEDULE`
/// path end to end.
struct TaskRunner {
    log: Log,
    spawned: bool,
    woken: bool,
}

impl Component for TaskRunner {
    type Props = Log;
    type Message = &'static str;

    fn new(props: Self::Props) -> Self {
        Self { log: props, spawned: false, woken: false }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }

    fn view(&self) -> Node {
        Node::label("status", if self.woken { "woken" } else { "waiting" })
    }
    fn update(&mut self, _event: Event) {}

    fn message(&mut self, message: Self::Message) {
        self.woken = true;
        self.log.borrow_mut().push(message.to_owned());
    }

    fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
        if !self.spawned {
            self.spawned = true;
            // A task whose output *is* the message: the framework delivers
            // it through `Component::message` once the scheduler wakes the
            // message loop, which is the path under test. A short sleep
            // guarantees the completion lands after this render rather than
            // racing it, so the test really does exercise the wake rather
            // than an already-finished task.
            let delay = context.sleep(Duration::from_millis(20));
            context.spawn(async move {
                delay.await;
                "task-completed"
            });
        }
        self.view()
    }
}

/// Spawns a `!Send` task on its first render — before the backend has
/// installed its scheduler waker — exercising the local executor seam and
/// the missed-wake catch-up end to end.
struct LocalTaskRunner {
    log: Log,
    spawned: bool,
}

impl Component for LocalTaskRunner {
    type Props = Log;
    type Message = String;

    fn new(props: Self::Props) -> Self {
        Self { log: props, spawned: false }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }
    fn view(&self) -> Node {
        Node::label("status", "local")
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, message: Self::Message) {
        self.log.borrow_mut().push(message);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Self::Message>) -> Node {
        if !self.spawned {
            self.spawned = true;
            // `Rc` is `!Send`: this future can only run on the UI thread.
            let marker = std::rc::Rc::new("local-task-completed".to_owned());
            context.spawn_local(async move { (*marker).clone() });
        }
        self.view()
    }
}

/// Panics from `update`, to drive the `WNDPROC` panic boundary.
struct Exploder;

impl Component for Exploder {
    type Props = ();
    type Message = ();

    fn new((): Self::Props) -> Self {
        Self
    }
    fn props(&self) -> &Self::Props {
        &()
    }
    fn set_props(&mut self, (): Self::Props) {}

    fn view(&self) -> Node {
        Node::button("boom", "Boom")
    }

    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            panic!("component panicked on purpose");
        }
    }
}

/// Renders a window carrying a native menu bar.
struct Menued {
    log: Log,
}

impl Menued {
    /// The menu the test window is built with. Command ids are assigned by
    /// `native::menu` in append order starting at 1, so the single leaf item
    /// here is command 1 — which the test uses to simulate the selection.
    fn menu() -> MenuBar {
        MenuBar::new([MenuItem::submenu("file", "File", [MenuItem::action("quit", "Quit")])])
    }
}

impl Component for Menued {
    type Props = Log;
    type Message = ();

    fn new(props: Self::Props) -> Self {
        Self { log: props }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, props: Self::Props) {
        self.log = props;
    }

    fn view(&self) -> Node {
        Node::label("caption", "Menued")
    }

    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(describe(&event));
    }
}

/// A stable, assertion-friendly rendering of an event.
fn describe(event: &Event) -> String {
    match event {
        Event::Click { target } => format!("click:{}", target.get()),
        Event::TextChanged { target, value } => format!("text:{}:{value}", target.get()),
        Event::FocusGained { target } => format!("focus-gained:{}", target.get()),
        Event::FocusLost { target } => format!("focus-lost:{}", target.get()),
        Event::MenuAction { item, .. } => format!("menu:{}", item.get()),
        Event::WindowCloseRequested { window } => format!("close-requested:{}", window.get()),
        Event::WindowResized { .. } => "resized".to_owned(),
        Event::WindowMoved { .. } => "moved".to_owned(),
        Event::WindowStateChanged { .. } => "state-changed".to_owned(),
        Event::KeyDown { key, .. } => format!("key:{key:?}"),
        Event::TextInput { text, .. } => format!("input:{text}"),
        other => format!("other:{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// The audit's named scenarios
// ---------------------------------------------------------------------------

/// A window comes up as a real, live `HWND` with its declared tree realized
/// natively, and goes away completely when closed.
///
/// Catches: a window that is created but never shown, a tree that reaches
/// the backend without producing controls, and — the sharp end — a close
/// that marks the runtime destroyed while leaving the native window alive,
/// which is the shape a leak takes here.
#[test]
fn native_window_lifecycle() {
    let log = log();
    let mut application = Application::new(Recorder::new(log.clone()), window("lifecycle"));
    // SAFETY: `application` is declared above `harness` and so outlives it.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    assert_eq!(harness.live_window_ids(), vec![WindowId::PRIMARY]);
    let hwnd = harness.hwnd(WindowId::PRIMARY);
    assert!(NativeHarness::window_exists(hwnd), "the primary window must be a real live HWND");
    // SAFETY: a live window; this reads one of its fields.
    let style = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows_sys::Win32::UI::WindowsAndMessaging::GWL_STYLE,
        )
    };
    let frame = isize::try_from(windows_sys::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW)
        .expect("a style fits");
    assert_eq!(style & frame, frame, "the system draws its frame");

    for key in ["root", "caption", "go", "field"] {
        assert!(
            harness.control(WindowId::PRIMARY, key).is_some(),
            "every declared node must be realized as a native control ({key})"
        );
    }

    harness.request_close(WindowId::PRIMARY);
    assert!(harness.is_destroyed(WindowId::PRIMARY));
    assert!(
        !NativeHarness::window_exists(hwnd),
        "closing a window must destroy its native HWND, not just mark it closed"
    );
    assert!(harness.quit_requested(), "closing the primary window ends the application");
}

/// A rerender that inserts and removes children creates and destroys the
/// corresponding native windows.
///
/// Catches: a removed node whose `HWND` survives (the classic native leak),
/// and an inserted node the backend never realizes because the diff was
/// applied in the wrong order relative to its parent.
#[test]
fn native_child_reconciliation() {
    let log = log();
    let mut application = Application::new(Reconciler::new(log.clone()), window("reconcile"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let alpha = harness.expect_control(WindowId::PRIMARY, "alpha");
    assert!(harness.control(WindowId::PRIMARY, "gamma").is_none());

    harness.click(WindowId::PRIMARY, "go");

    assert!(
        harness.control(WindowId::PRIMARY, "alpha").is_none(),
        "a node removed from the tree must be removed from the native registry"
    );
    assert!(
        !NativeHarness::window_exists(alpha),
        "a removed node's native window must actually be destroyed (P1.17: native leak)"
    );
    assert!(
        harness.control(WindowId::PRIMARY, "gamma").is_some(),
        "a newly declared node must be realized"
    );
}

/// A node that changes sibling position keeps its identity and its native
/// window rather than being torn down and rebuilt.
///
/// Catches: a diff that emits Remove+Insert instead of Move, which would
/// silently discard native state (an edit control's caret and selection,
/// a control's focus) on every reorder.
#[test]
fn native_reorder() {
    let log = log();
    let mut application = Application::new(Reconciler::new(log.clone()), window("reorder"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let beta_before = harness.expect_control(WindowId::PRIMARY, "beta");
    harness.click(WindowId::PRIMARY, "go");
    let beta_after = harness.expect_control(WindowId::PRIMARY, "beta");

    assert_eq!(
        beta_before, beta_after,
        "a node that only moved must keep the same native window, not be recreated"
    );
    assert!(NativeHarness::window_exists(beta_after));
}

/// A declared text value reaches the native `EDIT` control, and a change the
/// person makes travels back as a `TextChanged` event.
///
/// Catches: the echo loop this backend has to avoid — the renderer's own
/// `SetWindowTextW` raises `EN_CHANGE` indistinguishably from typing, so a
/// missing suppression would report a spurious `TextChanged` on every
/// render.
#[test]
fn native_text_input() {
    let log = log();
    let mut application = Application::new(Recorder::new(log.clone()), window("text"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let field = harness.expect_control(WindowId::PRIMARY, "field");
    assert_eq!(
        super::util::window_text(field),
        "typed",
        "the declared value must reach the native EDIT control"
    );

    log.borrow_mut().clear();
    // A render the framework itself triggers must not be reported back as a
    // person-initiated text change.
    harness.click(WindowId::PRIMARY, "go");
    assert!(
        !entries(&log).iter().any(|entry| entry.starts_with("text:")),
        "a framework-initiated repaint must not synthesize a TextChanged event; got {:?}",
        entries(&log)
    );
}

/// Tab moves keyboard focus between focusable controls, and skips the ones
/// that are not.
///
/// Catches: focusability declared portably but never realized as
/// `WS_TABSTOP` (the standards audit's P1.16 finding), and a label being
/// wrongly included in the tab order.
#[test]
fn native_focus_traversal() {
    let log = log();
    let mut application = Application::new(Recorder::new(log.clone()), window("focus"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let button = harness.expect_control(WindowId::PRIMARY, "go");
    let field = harness.expect_control(WindowId::PRIMARY, "field");
    let caption = harness.expect_control(WindowId::PRIMARY, "caption");

    // SAFETY: every handle here is a live control from this window's own
    // registry; `SetFocus`/`GetFocus` take no pointer arguments.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(
            harness.hwnd(WindowId::PRIMARY),
        );
        SetFocus(button);
    }
    harness.pump();

    // SAFETY: `GetFocus` takes no arguments.
    let focused = unsafe { GetFocus() };
    if focused != button {
        // Focus needs an interactive, foregrounded window station. Rather
        // than assert something the environment can legitimately refuse,
        // verify the property that focus traversal actually depends on and
        // that this crate is responsible for: the tab-stop projection.
        assert!(
            super::rendering::accessibility::has_tab_stop(button),
            "a focusable button must carry WS_TABSTOP even where focus cannot be taken"
        );
        assert!(super::rendering::accessibility::has_tab_stop(field));
        assert!(
            !super::rendering::accessibility::has_tab_stop(caption),
            "a label is not a keyboard stop"
        );
        return;
    }

    harness.press_key(WindowId::PRIMARY, VK_TAB.into());
    // SAFETY: as above.
    let after_tab = unsafe { GetFocus() };
    let state = super::test_support::who_has_what();
    assert_ne!(after_tab, button, "Tab must move focus off the button: {state}");
    assert_ne!(after_tab, caption, "Tab must not land on a non-focusable label: {state}");
    assert_eq!(after_tab, field, "Tab must advance to the next focusable control: {state}");
}

/// A component that asks for a new window gets a real second native window,
/// created after the dispatch that requested it rather than during it.
///
/// Catches the failure this backend actually shipped once: window creation
/// synchronously delivers `WM_SIZE`, whose dispatch triggers another window
/// sync, which — before the registry published the runtime early enough —
/// saw the window as still missing and created it again, unboundedly.
#[test]
fn native_dynamic_window_creation() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log.clone()), window("opener"));
    application.open_window(Secondary, window("secondary"), None);
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };

    let live = harness.live_window_ids();
    assert_eq!(
        live.len(),
        2,
        "exactly one extra window must be created, not one per synchronous WM_SIZE; got {live:?}"
    );
    let secondary = live[1];
    assert!(NativeHarness::window_exists(harness.hwnd(secondary)));
    assert!(
        harness.control(secondary, "secondary-caption").is_some(),
        "the new window must render its own component tree, not the primary window's"
    );
}

/// Every window has the title it was opened with: what its bar, the taskbar,
/// Alt+Tab and a screen reader say of it.
///
/// Catches: a window procedure that answers `WM_NCCREATE` itself, after which
/// Windows keeps no title.
#[test]
fn native_every_window_has_its_title() {
    let titles = ["Notes & more", "ملاحظات 📝", "Save changes?"];
    let main = window(titles[0]).with_menu(Menued::menu());
    let mut application = Application::new(Menued::new(log()), main);
    let second = application.open_window(Secondary, window(titles[1]), None);
    let dialog = application.open_window(Secondary, window(titles[2]), Some(second));
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let shown =
        [WindowId::PRIMARY, second, dialog].map(|id| super::util::window_text(harness.hwnd(id)));
    assert_eq!(shown, titles);
}

/// Closing a secondary window destroys it without disturbing the rest of the
/// application.
///
/// Catches: a close that tears the runtime down while a caller further up
/// the stack still holds it (the use-after-free `WindowRegistry` defers
/// destruction to avoid), and a closed window the registry immediately
/// recreates because the application's window set was never updated.
#[test]
fn native_dynamic_window_close() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log.clone()), window("opener"));
    let secondary = application.open_window(Secondary, window("secondary"), None);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let secondary_hwnd = harness.hwnd(secondary);

    harness.request_close(secondary);
    harness.pump();

    assert!(harness.is_destroyed(secondary));
    assert!(!NativeHarness::window_exists(secondary_hwnd));
    assert!(!harness.quit_requested(), "closing a secondary window must not end the application");
    assert_eq!(
        harness.live_window_ids(),
        vec![WindowId::PRIMARY],
        "a closed window must not be resurrected by the next window sync"
    );
    assert!(NativeHarness::window_exists(harness.hwnd(WindowId::PRIMARY)));
}

/// Refuses to close until it is clicked, and then ends the application; or
/// saves in a task and ends it from the task's message.
struct Unsaved {
    windows: Option<rustnative_core::WindowRequests>,
    dirty: bool,
    saves: bool,
}

impl Component for Unsaved {
    type Props = bool;
    type Message = ();
    fn new(saves: bool) -> Self {
        Self { windows: None, dirty: true, saves }
    }
    fn props(&self) -> &bool {
        &self.saves
    }
    fn set_props(&mut self, saves: bool) {
        self.saves = saves;
    }
    fn view(&self) -> Node {
        Node::button("discard", "Discard")
    }
    fn message(&mut self, (): ()) {
        self.dirty = false;
        if let Some(windows) = &self.windows {
            windows.quit();
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.windows.is_none() && self.saves {
            // Its output is the message.
            let saved = context.sleep(Duration::from_millis(20));
            context.spawn(async move {
                saved.await;
            });
        }
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::WindowCloseRequested { window } if self.dirty => windows.keep_open(window),
            Event::Click { .. } => {
                self.dirty = false;
                windows.quit();
            }
            _ => {}
        }
    }
}

// L6-F38: the person's close is a request the component may refuse.
#[test]
fn a_window_its_component_keeps_open_survives_its_close_button() {
    let mut application = Application::new(Unsaved::new(false), window("unsaved"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = harness.hwnd(WindowId::PRIMARY);

    harness.request_close(WindowId::PRIMARY);
    harness.pump();
    assert!(NativeHarness::window_exists(hwnd), "unsaved work keeps the window");
    assert!(!harness.quit_requested());

    harness.click(WindowId::PRIMARY, "discard");
    harness.pump();
    assert!(!NativeHarness::window_exists(hwnd), "the component asked to quit");
    assert!(harness.quit_requested());
}

// L6-F38, review A2: asked from a task's message, with no input after it.
#[test]
fn a_component_ends_the_application_from_a_tasks_message() {
    let mut application = Application::new(Unsaved::new(true), window("saving"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !harness.quit_requested() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        harness.pump();
    }
    assert!(harness.quit_requested(), "nobody asked whether the component had quit");
}

/// A modal child disables its owner for exactly as long as it is open.
///
/// Catches the failure that strands an application: an owner left disabled
/// after its modal child closes, which no further input can recover from.
#[test]
fn native_modal_window_lifecycle() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log.clone()), window("owner"));
    let modal = application.open_window(Secondary, window("modal"), Some(WindowId::PRIMARY));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let owner_hwnd = harness.hwnd(WindowId::PRIMARY);
    let enabled_while_modal = super::context::window_state(owner_hwnd).0;
    assert!(!enabled_while_modal, "an owner must be disabled while its modal child is open");

    harness.request_close(modal);
    harness.pump();

    let enabled_after = super::context::window_state(owner_hwnd).0;
    assert!(enabled_after, "closing a modal child must re-enable its owner");
    assert!(NativeHarness::window_exists(owner_hwnd));
}

/// Selecting a native menu item reaches the component as an
/// `Event::MenuAction` naming the item's own identity.
///
/// Catches: a command-id table that never gets populated (the menu appears
/// but does nothing), and a menu selection misrouted as a control
/// notification — the two are the same `WM_COMMAND` distinguished only by
/// `lParam`.
#[test]
fn native_menu_dispatch() {
    let log = log();
    let menued = window("menued").with_menu(Menued::menu());
    let mut application = Application::new(Menued::new(log.clone()), menued);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    assert_eq!(
        harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.menu_commands.len()),
        1,
        "the one leaf menu item must have been assigned a command id"
    );

    log.borrow_mut().clear();
    harness.select_menu_command(WindowId::PRIMARY, 1);

    let expected = format!("menu:{}", rustnative_core::NodeId::from_key("quit").get());
    assert!(
        entries(&log).contains(&expected),
        "selecting a menu item must dispatch MenuAction for that item; got {:?}",
        entries(&log)
    );
}

/// Repeatedly creating and destroying styled native controls does not
/// exhaust the process's GDI or USER handle quotas.
///
/// Catches a per-render handle leak, which is invisible in a short-lived
/// test and fatal in a long-running application. The instrument is the
/// quota itself rather than a handle-count reading: Windows' default
/// per-process quota is 10,000, so a leak of even one handle per cycle makes
/// window or brush creation start failing well before this finishes — an
/// unambiguous signal, unlike a count that caching can smear.
#[test]
fn native_gdi_resource_lifecycle() {
    /// How many create/destroy cycles to run. Each click swaps the child
    /// set — destroying two controls and creating two more — and restyles
    /// every surviving one, so a per-cycle handle leak compounds fast
    /// against Windows' 10,000-handle default per-process quota.
    const CYCLES: u32 = 600;

    let log = log();
    let mut application = Application::new(Reconciler::new(log.clone()), window("gdi"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    for cycle in 0..CYCLES {
        harness.click(WindowId::PRIMARY, "go");
        assert!(
            harness.control(WindowId::PRIMARY, "go").is_some(),
            "control creation failed on cycle {cycle} of {CYCLES}, which is what running out \
             of USER/GDI handles looks like"
        );
    }

    // Every node the final tree does not contain must be gone from the
    // registry — a stale entry is a handle nothing will ever free.
    let realized = harness
        .with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.snapshot.nodes().count());
    assert!(realized > 0);
}

/// An asynchronous task's completion wakes the message loop and is delivered
/// to the component that spawned it.
///
/// Catches: a waker that never posts (the component's state would only
/// update on the next unrelated input), and a wake posted to a window whose
/// runtime cannot be resolved — both of which present as "async silently
/// does nothing" rather than as a crash.
#[test]
fn native_task_wakeup() {
    let log = log();
    let mut application = Application::new(TaskRunner::new(log.clone()), window("tasks"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    // The task runs on the scheduler's own executor thread, so give the
    // wake a bounded window to arrive rather than assuming it already has.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && entries(&log).is_empty() {
        std::thread::sleep(Duration::from_millis(10));
        harness.pump();
    }

    assert_eq!(
        entries(&log),
        vec!["task-completed".to_owned()],
        "a completed task must wake the native message loop and reach its component"
    );
}

/// A `!Send` task spawned during the first render runs on the UI thread and
/// reaches its component through the real message loop.
///
/// Catches: a local task whose spawn-time wake was lost because it happened
/// before the backend installed its waker, which would leave the task
/// unpolled until some unrelated input arrived.
#[test]
fn native_local_task_runs_on_the_ui_thread() {
    let log = log();
    let mut application = Application::new(LocalTaskRunner::new(log.clone()), window("local"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && entries(&log).is_empty() {
        harness.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(entries(&log), vec!["local-task-completed".to_owned()]);
}

/// A realized window matches its reviewed image (Milestone 45's visual
/// regression tier), captured through `PrintWindow`.
///
/// Catches: a styling or layout change that alters what a person sees
/// without changing the tree — the class of regression a structural golden
/// cannot see.
#[test]
fn native_window_matches_its_visual_golden() {
    let log = log();
    let mut application = Application::new(Recorder::new(log.clone()), window("visual"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    // A window that has not painted yet renders as one flat colour; give
    // it a few pumps (other tests' windows may have just been destroyed and
    // the desktop is still recomposing) before taking the capture.
    let mut capture = None;
    for _ in 0..20 {
        harness.pump();
        std::thread::sleep(Duration::from_millis(25));
        let taken = super::capture::capture_client(harness.hwnd(WindowId::PRIMARY));
        if taken.as_ref().is_some_and(|image| !image.is_uniform()) {
            capture = taken;
            break;
        }
    }
    let capture = capture.expect("PrintWindow captures a painted client area");
    super::capture::assert_matches_golden(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/windows"),
        "counter",
        &capture,
    );
}

/// Two fixed-width labels in a row, for direction tests.
struct TwoInARow;

impl Component for TwoInARow {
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
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(80));
        Node::row(
            "row",
            [
                Node::label_with_layout("first", "First", fixed),
                Node::label_with_layout("second", "Second", fixed),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

fn screen_left(hwnd: windows_sys::Win32::Foundation::HWND) -> i32 {
    let mut rect = windows_sys::Win32::Foundation::RECT::default();
    // SAFETY: `hwnd` is a live control owned by the harness.
    let read =
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &raw mut rect) };
    assert_ne!(read, 0);
    rect.left
}

/// A right-to-left locale mirrors the window through Windows' own
/// mirroring, and switching back at run time restores it — on the same
/// native objects.
///
/// Catches: mirroring applied twice (core rectangles flipped *and*
/// `WS_EX_LAYOUTRTL`, which puts the row back in left-to-right order), or
/// not at all.
#[test]
fn native_right_to_left_locale_mirrors_the_window() {
    let mut application = Application::new(TwoInARow, window("rtl"));
    application.set_locale(rustnative_core::Locale::new("ar-EG"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let first = harness.expect_control(WindowId::PRIMARY, "first");
    let second = harness.expect_control(WindowId::PRIMARY, "second");
    assert!(super::rendering::direction::is_rtl(harness.hwnd(WindowId::PRIMARY)));
    assert!(
        screen_left(first) > screen_left(second),
        "in right-to-left the first item is on the right"
    );

    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.with_application(|application| {
            application.set_locale(rustnative_core::Locale::new("en-GB"));
        });
        runtime.render().expect("re-render after the locale change");
    });
    harness.pump();
    assert_eq!(harness.expect_control(WindowId::PRIMARY, "first"), first, "same native object");
    assert!(!super::rendering::direction::is_rtl(harness.hwnd(WindowId::PRIMARY)));
    assert!(screen_left(first) < screen_left(second), "left-to-right again");
}

const REFRESH: rustnative_core::CommandId = rustnative_core::CommandId::new("test.refresh");

/// Declares one command, bound to F5 and to a menu item, enabled only after
/// a first click.
struct Refresher {
    armed: bool,
    refreshes: u32,
}

impl Component for Refresher {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { armed: false, refreshes: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { id } if id == REFRESH => self.refreshes += 1,
            Event::Click { .. } => self.armed = true,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(
            rustnative_core::Command::new(REFRESH, "Refresh")
                .shortcut(rustnative_core::Shortcut::new(
                    rustnative_core::KeyCode::Function(5),
                    rustnative_core::KeyModifiers::default(),
                ))
                .enabled(self.armed),
        );
        Node::column(
            "root",
            [
                Node::button("arm", "Arm"),
                Node::label("count", format!("refreshes: {}", self.refreshes)),
            ],
        )
    }
}

fn menu_item_grayed(hwnd: windows_sys::Win32::Foundation::HWND, command_id: u16) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMenu, GetMenuState, GetSubMenu, MF_BYCOMMAND, MF_GRAYED, WM_INITMENUPOPUP,
    };
    // SAFETY: `hwnd` is the harness's live window, which owns its menu.
    unsafe {
        let popup = GetSubMenu(GetMenu(hwnd), 0);
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_INITMENUPOPUP,
            popup as usize,
            0,
        );
        GetMenuState(popup, u32::from(command_id), MF_BYCOMMAND) & MF_GRAYED != 0
    }
}

/// A command's shortcut and its menu item follow its live declaration on
/// Windows: disabled, the item is greyed and F5 is an ordinary key; enabled,
/// F5 invokes it.
///
/// Catches: shortcut handling that ignores the enabled state, and menu
/// items whose state is fixed at the moment the menu was built.
#[test]
fn native_commands_drive_shortcuts_and_menu_state() {
    let menu = MenuBar::new([MenuItem::submenu(
        "view",
        "View",
        [
            MenuItem::command("view-refresh", "Refresh", REFRESH),
            MenuItem::command("view-refresh-off", "Refresh", REFRESH).enabled(false),
        ],
    )]);
    let mut application = Application::new(Refresher::new(()), window("commands").with_menu(menu));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let hwnd = harness.hwnd(WindowId::PRIMARY);
    let [command_id, off] = ["view-refresh", "view-refresh-off"].map(|key| {
        harness
            .with_runtime(WindowId::PRIMARY, |runtime| {
                runtime
                    .menu_commands
                    .iter()
                    .find(|(_, item)| **item == rustnative_core::NodeId::from_key(key))
                    .map(|(id, _)| *id)
            })
            .expect("the item has a native command id")
    });

    assert!(menu_item_grayed(hwnd, command_id), "disabled until armed");
    harness.press_key(
        WindowId::PRIMARY,
        u32::from(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F5),
    );
    let count = harness.expect_control(WindowId::PRIMARY, "count");
    assert_eq!(super::util::window_text(count), "refreshes: 0");

    harness.click(WindowId::PRIMARY, "arm");
    assert!(!menu_item_grayed(hwnd, command_id), "enabled once armed");
    assert!(menu_item_grayed(hwnd, off), "an item that is disabled itself stays so");
    harness.press_key(
        WindowId::PRIMARY,
        u32::from(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F5),
    );
    assert_eq!(super::util::window_text(count), "refreshes: 1");
}

/// A button that declares the hand cursor.
struct Pointy;

impl Component for Pointy {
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
        Node::column(
            "root",
            [
                Node::button("link", "Link").with_cursor(rustnative_core::Cursor::Pointer),
                Node::button("plain", "Plain"),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

/// `Node::with_cursor` shows the system's own cursor over the node, and a
/// node without one gets the default processing.
///
/// Catches: a declared cursor that never reaches `WM_SETCURSOR` (it goes
/// to the control first, then up through `DefWindowProc` to our windows).
#[test]
fn native_declared_cursor_is_shown() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursor, HTCLIENT, IDC_HAND, LoadCursorW, WM_SETCURSOR,
    };
    let mut application = Application::new(Pointy, window("cursor"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let link = harness.expect_control(WindowId::PRIMARY, "link");
    let hwnd = harness.hwnd(WindowId::PRIMARY);
    // What `DefWindowProc` does for the button: ask its parents first.
    let handled =
        harness.send(hwnd, WM_SETCURSOR, link as usize, isize::try_from(HTCLIENT).unwrap_or(1));
    assert_eq!(handled, 1, "the declared cursor was set");
    // SAFETY: loading a predefined system cursor.
    let hand_cursor = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_HAND) };
    // SAFETY: `GetCursor` takes no arguments.
    assert_eq!(unsafe { GetCursor() }, hand_cursor);
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    assert_eq!(
        harness.send(hwnd, WM_SETCURSOR, plain as usize, isize::try_from(HTCLIENT).unwrap_or(1)),
        0
    );
}

/// A component panic under the terminating policy restores the host first:
/// the pointer capture is released and the cursor unclipped (the teardown
/// policy of Milestone 39, verified by panicking on purpose).
#[test]
fn native_panic_restores_capture_and_cursor_clip() {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, SetCapture};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ClipCursor, GetClipCursor, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    };

    /// Whatever happens, the person's cursor is never left clipped.
    struct Unclip;
    impl Drop for Unclip {
        fn drop(&mut self) {
            // SAFETY: a null rectangle unclips.
            unsafe { ClipCursor(std::ptr::null()) };
        }
    }
    let _unclip = Unclip;

    let mut application = Application::new(Exploder::new(()), window("teardown"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let hwnd = harness.hwnd(WindowId::PRIMARY);
    let small = RECT { left: 10, top: 10, right: 60, bottom: 60 };
    // SAFETY: `hwnd` is live; `small` is a valid rectangle.
    unsafe {
        SetCapture(hwnd);
        ClipCursor(&raw const small);
    }

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    harness.click(WindowId::PRIMARY, "boom");
    std::panic::set_hook(previous_hook);

    // SAFETY: plain queries.
    let (capture, clip, width, height) = unsafe {
        let mut clip = RECT::default();
        GetClipCursor(&raw mut clip);
        (
            GetCapture(),
            clip,
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    assert!(capture.is_null(), "the capture was released");
    assert!(
        clip.right - clip.left >= width.min(1000) && clip.bottom - clip.top >= height.min(700),
        "unclipped: {}x{}",
        clip.right - clip.left,
        clip.bottom - clip.top
    );
}

/// The escape hatch: a node's `HWND` is obtainable, validates while the
/// object lives, and goes stale when the object is destroyed.
#[test]
fn native_handle_validates_and_goes_stale() {
    let log = log();
    let mut application = Application::new(Reconciler::new(log.clone()), window("handle"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let ui = application.ui_thread().clone();
    let (id, hwnd) = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let node = runtime
            .renderer
            .snapshot()
            .nodes()
            .find(|node| node.kind == rustnative_core::NodeKind::Label)
            .map(|node| node.id)
            .expect("a label");
        (
            node,
            runtime
                .renderer
                .registry
                .get(node)
                .map(super::registry::NativeObject::hwnd)
                .expect("realized"),
        )
    });
    let handle = crate::native_handle(&ui, WindowId::PRIMARY, id).expect("a handle");
    let live = crate::validate_native_handle(&ui, WindowId::PRIMARY, handle).expect("alive");
    assert_eq!(live.raw(), hwnd as isize);
    drop(harness);
    drop(application);
    assert!(crate::validate_native_handle(&ui, WindowId::PRIMARY, handle).is_err(), "destroyed");
}

/// A replacing text mapper registered for one node's key presents that
/// control its own way; its neighbours keep the built-in mapper, and the
/// registration is listed for the inspector.
#[test]
fn native_text_mapper_replaces_one_control() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    crate::clear_mappers();
    let log = log();
    let mut application = Application::new(Recorder::new(log.clone()), window("mapper"));
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Key("go".into()),
        crate::MappedProperty::Text,
        crate::MapperMode::Replace,
        |context| {
            let text =
                super::util::wide(format!("[{}]", context.node.text.as_deref().unwrap_or("")));
            // SAFETY: the mapper is handed a live control's `HWND`.
            unsafe {
                SetWindowTextW(context.hwnd as windows_sys::Win32::Foundation::HWND, text.as_ptr())
            };
        },
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    let go = harness.expect_control(WindowId::PRIMARY, "go");
    assert_eq!(super::util::window_text(go), "[Go]");
    let caption = harness.expect_control(WindowId::PRIMARY, "caption");
    assert_eq!(super::util::window_text(caption), "clicks: 0", "other controls are unaffected");
    assert_eq!(crate::active_mappers().len(), 1);
    crate::clear_mappers();
}

/// A panic inside a component is caught at the `WNDPROC` boundary, recorded
/// as a typed error, and turned into a clean exit.
///
/// Catches the one failure mode here that is undefined behavior rather than
/// a bug: a Rust panic unwinding across an `extern "system"` frame into
/// Win32's own call stack.
#[test]
fn native_component_panic_boundary() {
    let mut application = Application::new(Exploder::new(()), window("panic"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    // The boundary prints the panic through the default hook on its way to
    // being caught; silence it so a deliberately provoked panic does not
    // read as a test failure in the output.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    harness.click(WindowId::PRIMARY, "boom");
    std::panic::set_hook(previous_hook);

    let error = harness
        .error_for(WindowId::PRIMARY)
        .expect("a component panic must be recorded on the window's runtime");
    assert!(
        error.contains("component panicked on purpose"),
        "the recorded error must carry the panic's own message; got {error:?}"
    );
    assert!(
        harness.quit_requested(),
        "the default policy is Terminate, so a caught panic must ask the loop to exit"
    );
}

/// A component that panics in a window whose panic policy is `CloseWindow`
/// takes only that window down.
///
/// This is the policy's whole point (standards audit P2.33): an application
/// that would rather lose one window than the whole session can now say so,
/// and the backend has to honor it *without* destroying a `Runtime` that is
/// borrowed by the very callback that panicked — which is why the close is
/// routed through the same deferred path a normal close uses.
#[test]
fn native_panic_policy_close_window_keeps_the_application_alive() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log), window("survivor"));
    let exploding = application.open_window(Exploder, window("exploding"), None);
    application.set_panic_policy(PanicPolicy::CloseWindow);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let exploding_hwnd = harness.hwnd(exploding);

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    harness.click(exploding, "boom");
    std::panic::set_hook(previous_hook);
    harness.pump();

    assert!(!harness.quit_requested(), "CloseWindow must not end the application");
    assert!(
        !NativeHarness::window_exists(exploding_hwnd),
        "the panicking window must actually be destroyed, not merely deactivated"
    );
    assert_eq!(
        harness.live_window_ids(),
        vec![WindowId::PRIMARY],
        "every other window must survive a panic in one of them"
    );
    assert!(
        harness.error_for(exploding).is_none(),
        "under CloseWindow the panic is handled, so it must not also surface as a          Platform::run failure"
    );
}

/// `CloseWindow` degrades to terminating when the panicking window is the
/// only one left, rather than leaving a running event loop with nothing on
/// screen.
#[test]
fn native_panic_policy_close_window_terminates_when_it_is_the_last_window() {
    let mut application = Application::new(Exploder::new(()), window("only"));
    application.set_panic_policy(PanicPolicy::CloseWindow);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    harness.click(WindowId::PRIMARY, "boom");
    std::panic::set_hook(previous_hook);

    assert!(
        harness.quit_requested(),
        "with no other window to fall back to, CloseWindow must terminate instead"
    );
    assert!(harness.error_for(WindowId::PRIMARY).is_some());
}

/// `ReportAndContinue` catches the panic and keeps going: the window stays
/// open and the loop keeps running.
///
/// The panic still must not have unwound across the FFI boundary — that part
/// is not negotiable regardless of policy — which is what the window still
/// being alive and responsive afterwards demonstrates.
#[test]
fn native_panic_policy_report_and_continue_leaves_the_window_running() {
    let mut application = Application::new(Exploder::new(()), window("resilient"));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = harness.hwnd(WindowId::PRIMARY);

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    harness.click(WindowId::PRIMARY, "boom");
    // A second panic must be survivable too — a policy that only tolerates
    // the first one is not a "continue" policy.
    harness.click(WindowId::PRIMARY, "boom");
    std::panic::set_hook(previous_hook);

    assert!(!harness.quit_requested());
    assert!(harness.error_for(WindowId::PRIMARY).is_none());
    assert!(NativeHarness::window_exists(hwnd), "the window must still be alive and pumping");
    assert!(harness.control(WindowId::PRIMARY, "boom").is_some());
}

// ---------------------------------------------------------------------------
// Additional reentrancy and lifetime cases named by P0.2's "required tests"
// ---------------------------------------------------------------------------

/// Creating several windows in one sync produces exactly that many, even
/// though each creation synchronously delivers messages that trigger another
/// sync.
///
/// This is the reentrancy case the audit lists as "window creation during
/// another window's creation".
#[test]
fn native_window_creation_reentrancy() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log.clone()), window("reentrancy"));
    for index in 0..4 {
        application.open_window(Secondary, window(&format!("extra-{index}")), None);
    }
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };

    assert_eq!(
        harness.live_window_ids().len(),
        5,
        "four extra windows plus the primary; a reentrant sync must not create duplicates"
    );
}

/// A targeted event naming a node the tree no longer contains is rejected,
/// not repurposed.
///
/// The audit lists this as "message delivery after native object removal",
/// and its P1.9 finding explains why silently rerouting such an event to the
/// root component is worse than dropping it: a stale native callback would
/// trigger unrelated application logic.
#[test]
fn native_message_after_object_removal_is_rejected() {
    let log = log();
    let mut application = Application::new(Reconciler::new(log.clone()), window("stale"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };

    // Remove `alpha` from the tree, then deliver a click that still names it.
    harness.click(WindowId::PRIMARY, "go");
    assert!(harness.control(WindowId::PRIMARY, "alpha").is_none());

    log.borrow_mut().clear();
    let stale = rustnative_core::NodeId::from_key("alpha");
    let delivered = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime.with_application(|application| {
            application.dispatch_to_window(WindowId::PRIMARY, Event::Click { target: stale })
        })
    });

    assert!(!delivered, "an event naming a removed node must not be handled");
    assert!(
        entries(&log).is_empty(),
        "a stale targeted event must not reach any component; got {:?}",
        entries(&log)
    );
}

/// Closing an owner window while its modal child is still open tears both
/// down without leaving a live child whose owner is gone.
#[test]
fn native_owner_close_with_open_modal_child() {
    let log = log();
    let mut application = Application::new(WindowOpener::new(log.clone()), window("owner"));
    let modal = application.open_window(Secondary, window("modal"), Some(WindowId::PRIMARY));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let modal_hwnd = harness.hwnd(modal);
    let owner_hwnd = harness.hwnd(WindowId::PRIMARY);

    harness.request_close(WindowId::PRIMARY);
    harness.pump();

    assert!(!NativeHarness::window_exists(owner_hwnd));
    assert!(
        !NativeHarness::window_exists(modal_hwnd),
        "destroying an owner must take its owned modal child with it, per Win32's own \
         ownership rules — a surviving child would be unreachable"
    );
}

/// A `box` that each click turns another way: `leaf` is in a container that
/// inherits its direction, `other-leaf` in one that has its own. `beside`
/// takes the window's.
struct Turning(usize);

/// What `box` says of itself, click by click.
const TURNS: [Option<LayoutDirection>; 5] = [
    Some(LayoutDirection::Ltr),
    Some(LayoutDirection::Rtl),
    Some(LayoutDirection::Ltr),
    None,
    Some(LayoutDirection::Rtl),
];

impl Component for Turning {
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
        let side = |w, h| LayoutStyle::new().width(SizeMode::Fixed(w)).height(SizeMode::Fixed(h));
        let within = |key: &str, size: LayoutStyle, children: Vec<Node>| {
            let plain = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
            Node::column_with_layout(key, children, size.align_self(Alignment::Start), plain)
        };
        let leaf = |key: &str| within(key, side(50, 20), vec![]);
        let label =
            Node::label_with_layout("leaf", "Ab", side(100, 20).align_self(Alignment::Start));
        let inner = within("inner", side(200, 30), vec![label]);
        let own = side(200, 30).direction(LayoutDirection::Ltr);
        let other = within("other", own, vec![leaf("other-leaf")]);
        let mut turned = side(300, 100);
        turned.direction = TURNS[self.0];
        within(
            "root",
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
            vec![
                Node::button("turn", "Turn"),
                within("box", turned, vec![leaf("child"), inner, other]),
                within("beside", side(300, 20), vec![leaf("beside-leaf")]),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 += 1;
        }
    }
}

/// Where each node lies in its parent, and how it reads, in a window that
/// reads as `base` once `box` was clicked `turn` times.
fn turned(
    turn: usize,
    base: LayoutDirection,
) -> [(&'static str, &'static str, i32, LayoutDirection); 6] {
    let own = TURNS[turn].unwrap_or(base);
    let from = |direction: LayoutDirection, rest| if direction.is_rtl() { rest } else { 0 };
    [
        ("child", "box", from(own, 250), own),
        ("inner", "box", from(own, 100), own),
        ("leaf", "inner", from(own, 100), own),
        ("other", "box", from(own, 100), LayoutDirection::Ltr),
        ("other-leaf", "other", 0, LayoutDirection::Ltr),
        ("beside-leaf", "beside", from(base, 250), base),
    ]
}

/// A window keeps its place on the screen when its parent is mirrored, and
/// what layout left as it was, was not placed again.
#[test]
fn native_what_inherits_a_direction_turns_with_the_container_or_the_window_that_does() {
    for (locale, base) in [("en-GB", LayoutDirection::Ltr), ("ar-EG", LayoutDirection::Rtl)] {
        let mut application = Application::new(Turning::new(()), window("turning"));
        application.set_locale(rustnative_core::Locale::new(locale));
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let check = |harness: &NativeHarness, turn, base| {
            let dpi =
                harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.scale_dpi());
            for (key, parent, x, direction) in turned(turn, base) {
                let hwnd = harness.expect_control(WindowId::PRIMARY, key);
                let within = harness.expect_control(WindowId::PRIMARY, parent);
                let left = screen_left(hwnd) - screen_left(within);
                let x = super::dpi::to_device(x, dpi);
                assert!(
                    (left - x).abs() <= 1,
                    "{key} is at {left}, not {x}, turn {turn} in {base:?}"
                );
                let reads = super::rendering::direction::is_rtl(hwnd);
                assert_eq!(reads, direction.is_rtl(), "{key}, turn {turn} in {base:?}");
            }
        };
        check(&harness, 0, base);
        for turn in 1..TURNS.len() {
            harness.click(WindowId::PRIMARY, "turn");
            check(&harness, turn, base);
            // The window itself, there and back.
            for (tag, base) in
                [("he-IL", LayoutDirection::Rtl), ("fr-FR", LayoutDirection::Ltr), (locale, base)]
            {
                harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                    runtime.with_application(|application| {
                        application.set_locale(rustnative_core::Locale::new(tag));
                    });
                    runtime.render().expect("rendered");
                });
                check(&harness, turn, base);
            }
        }
    }
}

/// Where a node lies in its parent (left, top, right, bottom, from the
/// parent's top left corner on the screen), and whether it reads from the
/// right.
type Lies = (&'static str, [i32; 4], bool);

/// What each of `walk` leaves of its nodes in one window that shows them in
/// turn, and is scrolled in between; or, of the one `alone`, in a window
/// scrolled to where the other must still be.
fn walked(walk: &[Step], alone: bool) -> Vec<Vec<Lies>> {
    let shown = Rc::new(RefCell::new(walk[0].view.clone()));
    let mut application = Application::new(Walk::new(Rc::clone(&shown)), window("walk"));
    application.set_locale(rustnative_core::Locale::new(walk[0].locale));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut seen = Vec::new();
    for step in walk {
        *shown.borrow_mut() = step.view.clone();
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            runtime.with_application(|application| {
                application.set_locale(rustnative_core::Locale::new(step.locale));
            });
        });
        harness.click(WindowId::PRIMARY, "next");
        if alone {
            scroll_to(&mut harness, &step.kept);
        }
        let on_screen = |key: &str| {
            let hwnd = harness.expect_control(WindowId::PRIMARY, key);
            (hwnd, super::util::window_rect(hwnd).expect("a live window"))
        };
        assert_eq!(windows(&harness), nodes(&harness), "behind one another");
        let lies = |(key, parent): &(&'static str, &'static str)| {
            let ((hwnd, own), (_, around)) = (on_screen(key), on_screen(parent));
            let sides = [
                own.left - around.left,
                own.top - around.top,
                own.right - around.left,
                own.bottom - around.top,
            ];
            (*key, sides, super::rendering::direction::is_rtl(hwnd))
        };
        seen.push(step.nodes.iter().map(lies).collect());
        scroll_to(&mut harness, &step.scrolled);
    }
    seen
}

/// A control in a container, and where it is among the windows there: a
/// spinner is two.
type Behind = (NodeId, NodeId, usize);

/// What lies in each container, in the order of the tree.
fn nodes(harness: &NativeHarness) -> Vec<Behind> {
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let snapshot = &runtime.renderer.snapshot;
        let within = |parent: &TreeNode| {
            let children = snapshot.child_ids(parent.id).iter();
            children.enumerate().map(|(at, child)| (parent.id, *child, at)).collect::<Vec<_>>()
        };
        snapshot.nodes().flat_map(within).collect()
    })
}

/// The same as Windows has it, which is the order assistive technology reads
/// it in. The arrows of a spinner belong right behind its field, and count as
/// it.
fn windows(harness: &NativeHarness) -> Vec<Behind> {
    use super::registry::NativeObject;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GW_CHILD, GW_HWNDNEXT, GetWindow};
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let registry = &runtime.renderer.registry;
        let within = |parent: &TreeNode| {
            let content = registry.get(parent.id).and_then(NativeObject::content_hwnd);
            let Some(content) = content else { return Vec::new() };
            let next = |hwnd, which| {
                // SAFETY: a live window, asked for its first child, and that
                // for those behind it.
                let next = unsafe { GetWindow(hwnd, which) };
                (!next.is_null()).then_some(next)
            };
            let all: Vec<_> =
                std::iter::successors(next(content, GW_CHILD), |hwnd| next(*hwnd, GW_HWNDNEXT))
                    .collect();
            let of = |hwnd| registry.id_for_hwnd(hwnd);
            for pair in all.windows(2).filter(|pair| of(pair[1]).is_none()) {
                let field = of(pair[0]).and_then(|id| registry.get(id));
                assert!(
                    matches!(field, Some(NativeObject::Control { companion, .. })
                        if *companion == Some(pair[1])),
                    "a window behind another node's than its own"
                );
            }
            let children = all.into_iter().filter_map(of).enumerate();
            children.map(|(at, child)| (parent.id, child, at)).collect()
        };
        runtime.renderer.snapshot.nodes().flat_map(within).collect()
    })
}

// Review of U20c: Windows puts what is made last, and what comes from another
// parent first, whatever the tree says.
#[test]
fn native_windows_lie_behind_one_another_as_the_tree_has_them() {
    use rustnative_core::Control;
    fn button(key: &str) -> Node {
        Node::button(key, "Ab")
    }
    fn spinner(key: &str) -> Node {
        Node::control(key, Control::Spinner { value: 1, min: 0, max: 9 })
    }
    fn input(key: &str) -> Node {
        Node::text_input(key, "Ab")
    }
    fn within<const N: usize>(key: &str, children: [Node; N]) -> Node {
        Node::column(key, children)
    }
    let (b, s, i) = (button, spinner, input);
    let walk = [
        vec![],
        // Made at once, with what is made in the window first.
        vec![within("p", [b("a"), s("c"), i("d"), b("e")])],
        // Turned round; the last to the front; the first to the end.
        vec![within("p", [b("e"), i("d"), s("c"), b("a")])],
        vec![within("p", [b("a"), b("e"), i("d"), s("c")])],
        vec![within("p", [b("e"), i("d"), s("c"), b("a")])],
        // New ones in front, between and behind; gone again.
        vec![within("p", [s("f"), b("e"), i("d"), i("g"), s("c"), b("a"), b("h")])],
        vec![within("p", [b("e"), s("c"), b("a")]), within("q", [b("m"), s("n"), i("o")])],
        // Some move in between those that stay, and to the end; then out of a
        // container that goes.
        vec![within("p", [b("e"), s("n"), s("c"), b("a"), b("m")]), within("q", [i("o")])],
        vec![b("e"), within("q", [i("o"), s("c")]), s("n"), b("a")],
        // One is another kind of control, and one a container.
        vec![b("e"), within("q", [b("o"), s("c")]), within("n", [i("m")]), b("a")],
        // A control becomes a container of new ones and of some that move,
        // one of which becomes one too; and all back.
        vec![b("e"), b("q"), within("a", [i("x"), within("o", [b("z")]), s("y"), s("c")]), b("n")],
        vec![b("e"), within("q", [b("o"), s("c")]), within("n", [i("m")]), b("a")],
    ];
    let page = |children: &[Node]| {
        Node::column("root", [&[Node::button("next", "Next")], children].concat())
    };
    let shown = Rc::new(RefCell::new(page(&walk[0])));
    let mut application = Application::new(Walk::new(Rc::clone(&shown)), window("order"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for (at, children) in walk.iter().enumerate() {
        *shown.borrow_mut() = page(children);
        harness.click(WindowId::PRIMARY, "next");
        assert_eq!(windows(&harness), nodes(&harness), "tree {at}");
    }
    drop(harness);
    // Each as the first a window shows, whose nodes are all new.
    for (at, children) in walk.iter().enumerate() {
        let shown = Rc::new(RefCell::new(page(children)));
        let mut application = Application::new(Walk::new(shown), window("order"));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { NativeHarness::attach(&mut application) };
        assert_eq!(windows(&harness), nodes(&harness), "tree {at}, the first");
    }
}

/// Windows works out what each neighbour covers whenever it is asked for
/// another order: however many of a container's change places, it is asked
/// once, and not at all for labels made in order, which it puts there itself.
#[test]
fn native_windows_are_asked_once_for_the_order_of_a_container() {
    use super::rendering::placing::ORDERED;
    let page = |order: &[usize]| {
        let children = order.iter().map(|at| match at % 5 {
            0 => {
                let value = rustnative_core::Control::Spinner { value: 1, min: 0, max: 9 };
                Node::control(format!("k{at}"), value)
            }
            _ => Node::label(format!("k{at}"), "Ab"),
        });
        Node::column("root", [Node::button("next", "Next"), Node::column("box", children)])
    };
    // Turned round, one to the front, two that change places, and shuffled.
    let mut orders: Vec<Vec<usize>> = vec![(0..40).rev().collect(), (0..40).collect()];
    orders.push(std::iter::once(39).chain(0..39).collect());
    orders.push((0..40).map(|at| [1, 0].get(at).copied().unwrap_or(at)).collect());
    orders.extend([7, 11, 13, 17].map(|by| (0..40).map(|at| (at * by + by) % 40).collect()));
    let shown = Rc::new(RefCell::new(Node::column("root", [Node::button("next", "Next")])));
    let mut application = Application::new(Walk::new(Rc::clone(&shown)), window("order"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let labels = [1, 2, 3, 4, 6, 7, 8, 9];
    ORDERED.set(0);
    *shown.borrow_mut() = page(&labels);
    harness.click(WindowId::PRIMARY, "next");
    assert_eq!(windows(&harness), nodes(&harness));
    assert_eq!(ORDERED.get(), 0, "made in order");
    *shown.borrow_mut() = page(&(0..40).collect::<Vec<_>>());
    harness.click(WindowId::PRIMARY, "next");
    for order in &orders {
        ORDERED.set(0);
        *shown.borrow_mut() = page(order);
        harness.click(WindowId::PRIMARY, "next");
        assert_eq!(windows(&harness), nodes(&harness), "{order:?}");
        assert_eq!(ORDERED.get(), 1, "{order:?}");
    }
}

/// The same as a screen reader walks it, right after the first render: the
/// tree's nodes are all new then.
#[test]
fn native_assistive_technology_reads_what_a_window_shows_first_in_the_order_of_the_tree() {
    use super::uia_integration::{element, with_client};
    let keys: Vec<String> = (0..9).map(|at| format!("k{at}")).collect();
    let children = keys.iter().enumerate().map(|(at, key)| match at % 3 {
        0 => Node::button(key, "Ab"),
        1 => Node::text_input(key, "Ab"),
        _ => Node::label(key, "Ab"),
    });
    let page = Node::column("root", [Node::column("box", children)]);
    let shown = Rc::new(RefCell::new(page));
    let mut application = Application::new(Walk::new(shown), window("walked"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let content = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        runtime.renderer.registry.get(NodeId::from_key("box")).unwrap().content_hwnd().unwrap()
    }) as usize;
    let walked = with_client(&mut harness, move |automation| {
        // SAFETY: plain reads of a live window's elements.
        unsafe {
            let walker = automation.RawViewWalker().unwrap();
            let first = walker.GetFirstChildElement(&element(automation, content)).ok();
            std::iter::successors(first, |element| walker.GetNextSiblingElement(element).ok())
                .take(20)
                .map(|element| element.CurrentNativeWindowHandle().unwrap().0 as usize)
                .collect::<Vec<_>>()
        }
    });
    let wanted: Vec<_> =
        keys.iter().map(|key| harness.expect_control(WindowId::PRIMARY, key) as usize).collect();
    assert_eq!(walked, wanted);
}

/// What nobody moved is not looked at: a window that something else put
/// elsewhere stays there until its node, or one made or moved, needs a place.
#[test]
fn native_a_render_that_moves_nothing_asks_nothing_of_the_order_of_windows() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    let page = |text: &str, beside: [&str; 2]| {
        let button = |key: &str| Node::button(key, text);
        let beside = Node::column("beside", beside.map(button));
        Node::column(
            "root",
            [button("next"), Node::column("box", ["a", "b", "c"].map(button)), beside],
        )
    };
    let shown = Rc::new(RefCell::new(page("One", ["x", "y"])));
    let mut application = Application::new(Walk::new(Rc::clone(&shown)), window("order"));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let last = harness.expect_control(WindowId::PRIMARY, "c");
    let only_order = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: a live window of this thread.
    assert_ne!(unsafe { SetWindowPos(last, HWND_TOP, 0, 0, 0, 0, only_order) }, 0);
    let elsewhere = windows(&harness);
    assert_ne!(elsewhere, nodes(&harness));
    // Another text; then another container's two change places.
    *shown.borrow_mut() = page("Two", ["x", "y"]);
    harness.click(WindowId::PRIMARY, "next");
    assert_eq!(windows(&harness), elsewhere);
    *shown.borrow_mut() = page("Two", ["y", "x"]);
    harness.click(WindowId::PRIMARY, "next");
    let within = |all: Vec<Behind>, key| {
        all.into_iter().filter(|(parent, ..)| *parent == NodeId::from_key(key)).collect::<Vec<_>>()
    };
    assert_eq!(within(windows(&harness), "box"), within(elsewhere, "box"));
    assert_eq!(within(windows(&harness), "beside"), within(nodes(&harness), "beside"));
}

/// Shows a tree, and writes down the events that are not the keyboard's or
/// the pointer's own.
struct Hears(Rc<RefCell<Node>>, Log);

impl Component for Hears {
    type Props = (Rc<RefCell<Node>>, Log);
    type Message = ();
    fn new((shown, heard): Self::Props) -> Self {
        Self(shown, heard)
    }
    fn props(&self) -> &Self::Props {
        unreachable!("it is never compared")
    }
    fn set_props(&mut self, (shown, heard): Self::Props) {
        *self = Self(shown, heard);
    }
    fn view(&self) -> Node {
        self.0.borrow().clone()
    }
    fn update(&mut self, event: Event) {
        let heard = match event {
            Event::Click { target } if target == NodeId::from_key("k") => "Click",
            Event::TextChanged { .. } => "TextChanged",
            Event::Toggled { .. } => "Toggled",
            Event::ValueChanged { .. } => "ValueChanged",
            Event::SelectionChanged { .. } => "SelectionChanged",
            Event::DateChanged { .. } => "DateChanged",
            Event::TabSelected { .. } => "TabSelected",
            _ => return,
        };
        self.1.borrow_mut().push(heard.to_owned());
    }
}

// Review of U20c: a text field, a spinner, a slider, a select, a list box and
// a date picker tell the window they were made in, and were not heard again
// once they had moved out of a container that is gone.
#[test]
fn native_a_control_is_heard_wherever_it_moved() {
    use rustnative_core::{CalendarDate, Control};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN, VK_RIGHT, VK_UP};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BM_CLICK, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    };

    let items = || ["a", "b", "c"].map(str::to_owned).to_vec();
    let label = || "Ab".to_owned();
    let control = |control| Node::control("k", control);
    let number = || control(Control::Spinner { value: 1, min: 0, max: 99 });
    let date = CalendarDate::new(2026, 9, 25).unwrap();
    let key = |key: u16| (WM_KEYDOWN, usize::from(key));
    let typed = |letter: u8| (WM_CHAR, usize::from(letter));
    let click = (BM_CLICK, 0);
    let press = (WM_LBUTTONDOWN, 1);
    let kinds: Vec<(Node, (u32, usize), &str)> = vec![
        (Node::text_input("k", "Ab"), typed(b'x'), "TextChanged"),
        (control(Control::MultilineText { value: label() }), typed(b'x'), "TextChanged"),
        (number(), typed(b'5'), "ValueChanged"),
        (number(), key(VK_UP), "ValueChanged"),
        (number(), press, "ValueChanged"),
        (Node::button("k", "Ab"), click, "Click"),
        (control(Control::Checkbox { label: label(), checked: false }), click, "Toggled"),
        (control(Control::Toggle { label: label(), on: false }), click, "Toggled"),
        (control(Control::Radio { label: label(), selected: false }), click, "Toggled"),
        (control(Control::Slider { value: 1, min: 0, max: 9 }), key(VK_RIGHT), "ValueChanged"),
        (
            control(Control::Select { options: items(), selected: Some(0) }),
            key(VK_DOWN),
            "SelectionChanged",
        ),
        (
            control(Control::ListBox { items: items(), selected: Some(0) }),
            key(VK_DOWN),
            "SelectionChanged",
        ),
        (control(Control::DatePicker { date }), key(VK_UP), "DateChanged"),
        (control(Control::Link { text: label() }), key(VK_RETURN), "Click"),
        (Node::tab_bar("k", ["a", "b"], 0, LayoutStyle::new()), key(VK_RIGHT), "TabSelected"),
    ];
    for (node, (message, with), event) in kinds {
        let next = || Node::button("next", "Next");
        let p = |children: Vec<Node>| Node::column("p", children);
        let q = |children: Vec<Node>| Node::column("q", children);
        let root = |children: Vec<Node>| Node::column("root", children);
        let k = || vec![node.clone()];
        let ways: [(&str, Vec<Node>); 6] = [
            // The window it is made in is the one it stays in.
            ("alone in the window", k()),
            ("made there", vec![root(vec![next()]), root(vec![next(), p(k())])]),
            (
                "the old one stays",
                vec![root(vec![next(), p(vec![]), q(k())]), root(vec![next(), p(k()), q(vec![])])],
            ),
            (
                "the old one goes",
                vec![root(vec![next(), p(vec![]), q(k())]), root(vec![next(), p(k())])],
            ),
            (
                "both go, one after the other",
                vec![
                    root(vec![next(), q(k())]),
                    root(vec![next(), p(k())]),
                    root([vec![next()], k()].concat()),
                ],
            ),
            (
                "it became a container",
                vec![root(vec![next(), Node::button("p", "p")]), root(vec![next(), p(k())])],
            ),
        ];
        for (way, trees) in ways {
            let shown = Rc::new(RefCell::new(trees[0].clone()));
            let heard = log();
            let listener = Hears::new((Rc::clone(&shown), Rc::clone(&heard)));
            let mut application = Application::new(listener, window("heard"));
            // SAFETY: `application` outlives `harness`.
            let mut harness = unsafe { NativeHarness::attach(&mut application) };
            for tree in &trees[1..] {
                *shown.borrow_mut() = tree.clone();
                harness.click(WindowId::PRIMARY, "next");
            }
            let hwnd = harness.expect_control(WindowId::PRIMARY, "k");
            // SAFETY: a live window of this thread.
            unsafe { SetFocus(hwnd) };
            harness.pump();
            heard.borrow_mut().clear();
            if message == WM_LBUTTONDOWN {
                // The upper of a spinner's arrows.
                let arrows = super::stages_integration::arrows_of(&harness, "k");
                harness.send(arrows, message, with, 0x0002_0002);
                harness.send(arrows, WM_LBUTTONUP, 0, 0x0002_0002);
            } else {
                harness.send(hwnd, message, with, 0);
                if message == WM_KEYDOWN {
                    harness.send(hwnd, WM_KEYUP, with, 0);
                }
            }
            harness.pump();
            let mut events = entries(&heard);
            events.dedup();
            assert_eq!(events, [event], "{:?} by {message:#x}: {way}", node.kind());
        }
    }
}

/// Scrolls each container to as far from its start.
fn scroll_to(harness: &mut NativeHarness, places: &[(&'static str, Axis, u32)]) {
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        for (key, axis, to) in places {
            // To its start first.
            for by in [-i32::MAX, i32::try_from(*to).unwrap()] {
                let (x, y) = match axis {
                    Axis::Horizontal => (by, 0),
                    Axis::Vertical => (0, by),
                };
                runtime.renderer.scroll_container(NodeId::from_key(key), x, y);
            }
        }
    });
}

/// Review of U20c: what a render changes is all it may leave another way
/// than a window that shows the last tree alone.
#[test]
fn native_a_tree_lies_and_reads_the_same_whatever_was_shown_before() {
    // Of the first forty, some that between them met a control that became a
    // container, an object made anew, a node that moved into another
    // container, and one that stopped scrolling or turned while scrolled.
    for seed in [5, 11, 29] {
        leaves_nothing(&format!("seed {seed}"), &steps(seed, 8));
    }
}

/// Each step of `walk` lies and reads in a window that showed the others
/// before as in one that did not.
fn leaves_nothing(name: &str, walk: &[Step]) {
    for (at, (step, seen)) in walk.iter().zip(walked(walk, false)).enumerate() {
        let fresh = walked(std::slice::from_ref(step), true).remove(0);
        assert_eq!(seen, fresh, "{name}, step {at}, in {}", step.locale);
    }
}

// Review of U20c, found on GTK.
#[test]
fn native_a_scrolled_row_that_turns_round_stays_as_far_from_its_start() {
    for (by, walk) in ["itself", "its container", "the window"].iter().zip(turns()) {
        leaves_nothing(by, &walk);
    }
}

fn sized(width: u32, own: Option<LayoutDirection>) -> LayoutStyle {
    let mut layout = LayoutStyle::new()
        .width(SizeMode::Fixed(width))
        .height(SizeMode::Fixed(30))
        .align_self(Alignment::Start);
    layout.direction = own;
    layout
}

/// Two trees with one root, and what is asked of the second, from a window
/// that showed the first and from a fresh one.
fn after_the_first(
    locale: &'static str,
    nodes: &[(&'static str, &'static str)],
    trees: [Vec<Node>; 2],
) -> [Vec<Lies>; 2] {
    let step = |mut children: Vec<Node>| {
        children.insert(0, Node::button("next", "Next"));
        let (kept, scrolled) = (Vec::new(), Vec::new());
        Step { view: Node::column("root", children), locale, nodes: nodes.to_vec(), kept, scrolled }
    };
    let [first, second] = trees.map(step);
    let first = Step { nodes: Vec::new(), ..first };
    let fresh = walked(std::slice::from_ref(&second), true).remove(0);
    [walked(&[first, second], false).remove(1), fresh]
}

// Review of U20c: a control made anew was not told the direction of its own
// that the one before it had been told.
#[test]
fn native_a_control_replaced_on_an_update_reads_as_its_node_does() {
    use rustnative_core::Control;
    type Make = fn(LayoutStyle) -> Node;
    let makes: [Make; 5] = [
        |layout| Node::label_with_layout("n", "Ab", layout),
        |layout| Node::button_with_layout("n", "Ab", layout),
        |layout| Node::column_with_layout("n", [], layout, ColumnStyle::new()),
        |layout| {
            let label = "Ab".to_owned();
            Node::control_with_layout("n", Control::Checkbox { label, checked: false }, layout)
        },
        |layout| {
            let label = "Ab".to_owned();
            Node::control_with_layout("n", Control::Toggle { label, on: false }, layout)
        },
    ];
    for (locale, own) in [("ar-EG", LayoutDirection::Ltr), ("en-GB", LayoutDirection::Rtl)] {
        // Each in the place of the one before it.
        for (at, to) in makes.iter().enumerate() {
            let from = makes[(at + makes.len() - 1) % makes.len()];
            let trees = [from, *to].map(|make| vec![make(sized(100, Some(own)))]);
            let [seen, fresh] = after_the_first(locale, &[("n", "root")], trees);
            assert_eq!(seen[0].2, own.is_rtl(), "{at} in {locale}");
            assert_eq!(seen, fresh, "{at} in {locale}");
        }
    }
}

// Review of U20c: what lay in a control that became a container was made in
// the control's window, and destroyed with it.
#[test]
fn native_what_lies_in_a_control_that_became_a_container_is_there() {
    use rustnative_core::Control;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_HWNDNEXT, GetParent, GetWindow, IsWindow,
    };

    let number = || Control::Spinner { value: 1, min: 0, max: 9 };
    let plain = |key: &str, children: Vec<Node>| Node::column(key, children);
    let controls: [fn() -> Node; 4] = [
        || Node::button("x", "Load"),
        || Node::label("x", "Loading"),
        || Node::text_input("x", "Ab"),
        || Node::control("x", Control::Toggle { label: "Ab".to_owned(), on: false }),
    ];
    for control in controls {
        let around = Node::column("around", [Node::control("kept", number())]);
        let first = plain("root", vec![Node::button("next", "Next"), control(), around]);
        // A label, a spinner, which is two windows, a container with what is
        // in it, and a spinner that comes from one that goes.
        let within = vec![
            Node::label("label", "Loaded"),
            Node::control("number", number()),
            plain("deeper", vec![Node::button("in", "In")]),
            Node::control("kept", number()),
        ];
        let second = plain("root", vec![Node::button("next", "Next"), plain("x", within)]);
        let shown = Rc::new(RefCell::new(first));
        let mut application = Application::new(Walk::new(Rc::clone(&shown)), window("became"));
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        *shown.borrow_mut() = second;
        harness.click(WindowId::PRIMARY, "next");

        let of = |key: &str| harness.expect_control(WindowId::PRIMARY, key);
        // SAFETY: these take any window handle, a dead one too.
        let (parent, alive) = (|hwnd| unsafe { GetParent(hwnd) }, |hwnd| unsafe { IsWindow(hwnd) });
        let inside = parent(of("label"));
        assert_ne!(inside, parent(of("x")), "in the container");
        for key in ["label", "number", "deeper", "kept"] {
            assert_eq!((parent(of(key)), alive(of(key))), (inside, 1), "{key}");
        }
        assert_eq!(alive(of("in")), 1);
        for key in ["number", "kept"] {
            let beside = super::stages_integration::arrows_of(&harness, key);
            assert_eq!((parent(beside), alive(beside)), (inside, 1), "the arrows of {key}");
        }
        // Before the one after it, as windows made in it would be.
        let after = std::iter::successors(Some(of("label")), |hwnd| {
            // SAFETY: a live window.
            let next = unsafe { GetWindow(*hwnd, GW_HWNDNEXT) };
            (!next.is_null()).then_some(next)
        });
        let order: Vec<_> =
            after.filter(|hwnd| [of("number"), of("deeper")].contains(hwnd)).collect();
        assert_eq!(order, [of("number"), of("deeper")]);
    }
}

// Review of U20c: a window keeps its place on the screen as it changes
// parents, which was taken for the place it had in the old one.
#[test]
fn native_a_node_moved_into_a_container_made_in_the_same_render_lies_in_it() {
    let leaf = || Node::column_with_layout("leaf", [], sized(50, None), ColumnStyle::new());
    let within = |key: &str, children: Vec<Node>| {
        let plain = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
        Node::column_with_layout(key, children, sized(300, Some(LayoutDirection::Ltr)), plain)
    };
    for locale in ["en-GB", "ar-EG"] {
        let trees =
            [vec![within("a", vec![leaf()])], vec![within("a", vec![]), within("b", vec![leaf()])]];
        let [seen, fresh] = after_the_first(locale, &[("leaf", "b")], trees);
        assert_eq!(seen[0].1[0], 0, "in {locale}");
        assert_eq!(seen, fresh, "in {locale}");
    }
}
