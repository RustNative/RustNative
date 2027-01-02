//! Milestone 25 native integration tests: advanced input against real
//! windows, real window procedures, and the production message loop.
//!
//! Like `native::integration`, every scenario drives the backend through
//! [`NativeHarness`], so messages travel the same `handle_message` →
//! pre-dispatch → `DispatchMessageW` path real input does. Where a scenario
//! needs a device this machine may not have (a touch screen, a controller),
//! the test stands in for the *device* — a `POINTER_INFO` describing a
//! contact, a controller source returning snapshots — and nothing else:
//! targeting, capture, gesture recognition, dispatch, and rendering are the
//! production code.
//!
//! # Tests that need the interactive desktop
//!
//! (A test whose UI Automation client acts is ignored too: see
//! `uia_integration::client`.)
//!
//! Two behaviors are decided by system state a test process cannot fake:
//! hover (`WM_MOUSELEAVE` fires from where the *real* cursor is) and the
//! system clipboard, which on a desktop holds what its user copied. Their
//! tests are `#[ignore]`d with a reason naming what they need, rather than
//! degraded into passing without checking anything, and CI runs them
//! explicitly (`cargo test -- --ignored` on the Windows runner, whose
//! clipboard is nobody's). A development shell that is denied the clipboard
//! (`OpenClipboard` failing with `ERROR_ACCESS_DENIED`, as a job object with
//! UI restrictions does) reports them as ignored, not passed.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ClipboardAction, ColumnStyle, Component,
    ComponentContext, Composition, DragData, DropEffect, Event, GamepadButton, GamepadSource,
    GamepadState, InputInterest, InputRequests, LayoutStyle, Node, NodeId, Overflow, Point,
    PointerButton, PointerButtons, PointerKind, PointerPhase, Rect, Size, SizeMode, Window,
    WindowId,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyboardState, ReleaseCapture, SetActiveWindow, SetFocus,
    SetKeyboardState, VK_CONTROL,
};
use windows_sys::Win32::UI::Input::Pointer::POINTER_INFO;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, PostMessageW, SendMessageW, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_TIMER,
};

use super::harness::NativeHarness;
use super::input::gamepad::{GAMEPAD_TIMER_ID, GamepadInputState};
use super::input::{drop_target, gamepad, ime, pointer};
use super::test_support::who_has_what;

type Log = Rc<RefCell<Vec<String>>>;

const KEYS: [&str; 7] = ["root", "pad", "plain", "wheelzone", "scroller", "zone", "editor"];

fn name(id: NodeId) -> String {
    KEYS.iter()
        .find(|key| NodeId::from_key(key) == id)
        .map_or_else(|| format!("#{}", id.get()), |key| (*key).to_owned())
}

fn describe(event: &Event) -> String {
    match event {
        Event::PointerDown { target, pointer } => {
            let pen = pointer.tilt().map_or_else(String::new, |(altitude, azimuth)| {
                let roll = pointer.roll().unwrap_or_default();
                format!(
                    " altitude={:.0} azimuth={:.0} roll={:.0}",
                    altitude.to_degrees(),
                    azimuth.to_degrees(),
                    roll.to_degrees()
                )
            });
            format!("down:{}@{},{}{pen}", name(*target), pointer.position().x, pointer.position().y)
        }
        Event::PointerMove { target, pointer } => {
            // As every move had: only what differs is written.
            let held = if pointer.kind() == PointerKind::Pen {
                format!(" {:?}", pointer.buttons())
            } else {
                String::new()
            };
            let Point { x, y } = pointer.position();
            format!("move:{}@{x},{y}{held}", name(*target))
        }
        Event::PointerUp { target, pointer } => {
            format!("up:{}@{},{}", name(*target), pointer.position().x, pointer.position().y)
        }
        Event::PointerCancel { target, .. } => format!("cancel:{}", name(*target)),
        Event::PointerEnter { target } => format!("enter:{}", name(*target)),
        Event::PointerLeave { target } => format!("leave:{}", name(*target)),
        Event::Wheel { target, delta } => format!("wheel:{}:{delta:?}", name(*target)),
        Event::Gesture { target, gesture } => format!("gesture:{}:{gesture:?}", name(*target)),
        Event::Clipboard { action, .. } => clipboard_action(action).to_owned(),
        Event::ClipboardChanged { .. } => "clipboard-changed".to_owned(),
        Event::KeyUp { key, .. } => format!("keyup:{key:?}"),
        Event::KeyDown { key, .. } => format!("keydown:{key:?}"),
        Event::Composition { composition, .. } => format!("ime:{composition:?}"),
        Event::TextInput { text, .. } => format!("text:{text}"),
        Event::DragEnter { target, data, position: Point { x, y } } => {
            format!("dragenter:{}:{}@{x},{y}", name(*target), data.files().len())
        }
        Event::DragOver { target, .. } => format!("dragover:{}", name(*target)),
        Event::DragLeave { target } => format!("dragleave:{}", name(*target)),
        Event::Drop { target, data, .. } => format!("drop:{}:{:?}", name(*target), data.files()),
        Event::Gamepad { target, gamepad, input } => {
            format!("gamepad:{}:{gamepad}:{input:?}", name(*target))
        }
        other => format!("other:{other:?}"),
    }
}

#[derive(Clone, PartialEq)]
struct ProbeProps {
    log: Log,
    renders: Rc<Cell<u32>>,
    capture_on_down: bool,
}

/// One component exercising every M25 stream: a pointer/gesture/gamepad
/// pad, an uninterested label, a wheel-interested zone, a scroll container,
/// a drop zone, and a focusable custom editor.
struct Probe {
    props: ProbeProps,
    input: Option<InputRequests>,
}

fn fixed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

impl Component for Probe {
    type Props = ProbeProps;
    type Message = ();

    fn new(props: ProbeProps) -> Self {
        Self { props, input: None }
    }
    fn props(&self) -> &ProbeProps {
        &self.props
    }
    fn set_props(&mut self, props: ProbeProps) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let tall = (0..12)
            .map(|i| Node::label_with_layout(format!("row{i}"), format!("row {i}"), fixed(90, 24)));
        Node::column(
            "root",
            [
                Node::column_with_layout("pad", [], fixed(120, 80), ColumnStyle::new())
                    .with_input(InputInterest::new().pointer().gestures().gamepad()),
                Node::label_with_layout("plain", "plain", fixed(120, 24)),
                Node::column_with_layout("wheelzone", [], fixed(120, 50), ColumnStyle::new())
                    .with_input(InputInterest::new().wheel()),
                Node::column_with_layout(
                    "scroller",
                    tall,
                    fixed(120, 60),
                    ColumnStyle::new().overflow(Overflow::Scroll),
                ),
                Node::column_with_layout("zone", [], fixed(120, 50), ColumnStyle::new())
                    .with_input(InputInterest::new().drop_target()),
                Node::column_with_layout("editor", [], fixed(120, 30), ColumnStyle::new())
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
                    ),
            ],
        )
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.props.renders.set(self.props.renders.get() + 1);
        self.input = Some(context.input());
        self.view()
    }

    fn update(&mut self, event: Event) {
        let input = self.input.as_ref().expect("rendered before any event");
        match &event {
            Event::PointerDown { pointer, .. } if self.props.capture_on_down => {
                input.capture_pointer("pad", pointer.pointer_id());
            }
            Event::PointerUp { pointer, .. } if self.props.capture_on_down => {
                input.release_pointer("pad", pointer.pointer_id());
            }
            Event::DragEnter { data, .. } | Event::DragOver { data, .. } => {
                let effect =
                    if data.files().is_empty() { DropEffect::None } else { DropEffect::Copy };
                input.set_drop_effect(effect);
            }
            Event::Composition { composition: Composition::Updated { cursor, .. }, .. } => {
                let along = i32::try_from(*cursor).expect("a short text");
                input.set_caret_area("editor", Rect::new(8 * along + 5, 10, 2, 20));
            }
            _ => {}
        }
        self.props.log.borrow_mut().push(describe(&event));
    }
}

struct Fixture {
    log: Log,
    renders: Rc<Cell<u32>>,
}

impl Fixture {
    fn new() -> Self {
        Self { log: Log::default(), renders: Rc::new(Cell::new(0)) }
    }

    fn application(&self, capture_on_down: bool) -> Application {
        let props =
            ProbeProps { log: self.log.clone(), renders: self.renders.clone(), capture_on_down };
        Application::new(Probe::new(props), Window::new("input", Size::new(480, 640)))
    }

    fn entries(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
}

pub(super) fn client_point(x: i32, y: i32) -> LPARAM {
    // `MAKELPARAM`: two 16-bit coordinates, x in the low word.
    #[allow(
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        reason = "packing two 16-bit words into an LPARAM is a bit-level operation"
    )]
    let packed = (((y as u32 & 0xffff) << 16) | (x as u32 & 0xffff)) as LPARAM;
    packed
}

fn screen_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live control; `rect` is exclusively borrowed.
    let read = unsafe { GetWindowRect(hwnd, &raw mut rect) } != 0;
    assert!(read, "GetWindowRect on a live control must succeed");
    rect
}

fn screen_center(hwnd: HWND) -> POINT {
    let rect = screen_rect(hwnd);
    POINT { x: i32::midpoint(rect.left, rect.right), y: i32::midpoint(rect.top, rect.bottom) }
}

fn wheel_wparam(delta: i16) -> WPARAM {
    // The delta is the signed high word; reinterpreting its bits is the
    // documented packing.
    #[expect(
        clippy::cast_sign_loss,
        reason = "packing the signed delta into the high word is the documented layout"
    )]
    let bits = delta as u16;
    usize::from(bits) << 16
}

/// Pointer samples reach the node that asked for them, in that node's own
/// coordinates, and never a node that did not ask; a press and release
/// without movement is recognized as a tap.
///
/// Catches: coordinates left in the addressed window's space (off by the
/// node's position), a pointer stream that leaks to every node, and gesture
/// recognition never fed from the mouse.
#[test]
fn native_pointer_events_reach_only_the_interested_node_in_local_coordinates() {
    use windows_sys::Win32::UI::WindowsAndMessaging::MSG;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    fixture.take();

    // Windows says of its own accord, once a window has the mouse, where the
    // real one is: a move from far away, which made the tap a pan. One lies
    // in the queue here each time, and what is below goes past the queue.
    // SAFETY: a live window of this thread; the parameters are no pointers.
    let posted = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            pad,
            WM_MOUSEMOVE,
            1,
            client_point(-25, -48),
        )
    };
    assert_ne!(posted, 0);
    for (hwnd, message, held, at) in [
        (pad, WM_LBUTTONDOWN, 1, client_point(10, 20)),
        (pad, WM_MOUSEMOVE, 1, client_point(13, 22)),
        (pad, WM_LBUTTONUP, 0, client_point(13, 22)),
        (plain, WM_LBUTTONDOWN, 1, client_point(3, 3)),
        (plain, WM_LBUTTONUP, 0, client_point(3, 3)),
    ] {
        let message = MSG { hwnd, message, wParam: held, lParam: at, ..MSG::default() };
        super::message_loop::handle_message(&message).unwrap();
    }
    // Hover is decided by where the real cursor is, which this test does not
    // control; `native_pointer_hover_follows_the_real_cursor` covers it.
    let log: Vec<String> = fixture
        .take()
        .into_iter()
        .filter(|entry| !entry.starts_with("enter:") && !entry.starts_with("leave:"))
        .collect();
    assert_eq!(
        log,
        vec![
            "down:pad@10,20",
            "move:pad@13,22",
            "up:pad@13,22",
            "gesture:pad:Tap { position: Point { x: 10, y: 20 } }",
        ],
        "nothing is delivered for the label, which declared no pointer interest"
    );
}

/// Hover enter/leave follow the real cursor between an interested node and
/// an uninterested one.
///
/// Catches: `WM_MOUSELEAVE` tracking never armed, and a hover that sticks
/// after the pointer has moved on.
#[test]
#[ignore = "moves the real cursor, on a desktop its user's own, and needs the interactive one (see module docs)"]
fn native_pointer_hover_follows_the_real_cursor() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    fixture.take();

    // Hover is decided from where the *real* cursor is (that is how
    // `WM_MOUSELEAVE` works), so this test puts the real cursor where its
    // synthetic input says it is, over a window kept topmost for the
    // duration. The cursor is restored afterwards.
    let _cursor = RealCursor::save();
    make_topmost(harness.hwnd(WindowId::PRIMARY));
    RealCursor::move_to(pad, 10, 20);
    harness.pump();
    let hover = fixture.take();
    assert_eq!(hover.first().map(String::as_str), Some("enter:pad"), "{hover:?}");
    assert!(hover.contains(&"move:pad@10,20".to_owned()), "{hover:?}");

    RealCursor::move_to(plain, 3, 3);
    harness.pump();
    assert_eq!(fixture.take(), vec!["leave:pad"], "moving onto the label ends the pad's hover");
}

/// Catches: a press on a node with a gesture, which has the mouse captured,
/// told as the mouse leaving that node, and its hover style gone for as long
/// as the button is down.
#[test]
fn native_a_press_leaves_the_hover_with_what_the_mouse_is_over() {
    use windows_sys::Win32::UI::WindowsAndMessaging::MSG;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let [pad, plain] = ["pad", "plain"].map(|key| harness.expect_control(WindowId::PRIMARY, key));
    // The position is in the coordinates of the window the message is for.
    let over = |control| super::util::screen_to_client(top, screen_center(control)).unwrap();
    // Straight to the loop: from the queue would come, in between, that the
    // real mouse is somewhere else.
    let told = |hwnd: HWND, message, held, at: POINT| {
        let lparam = client_point(at.x, at.y);
        let message = MSG { hwnd, message, wParam: held, lParam: lparam, ..MSG::default() };
        super::message_loop::handle_message(&message).unwrap();
        let hovered = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.hovered);
        let entries = fixture.take().into_iter();
        let told = entries.filter(|entry| ["enter:pad", "leave:pad"].contains(&entry.as_str()));
        (told.collect::<Vec<_>>(), hovered == Some(NodeId::from_key("pad")))
    };
    let inside = POINT { x: 10, y: 20 };
    fixture.take();
    assert_eq!(told(pad, WM_MOUSEMOVE, 0, inside), (vec!["enter:pad".to_owned()], true));
    assert_eq!(told(pad, WM_LBUTTONDOWN, 1, inside), (Vec::new(), true));
    assert_eq!(pointer::capturing_window(), top, "the press has the mouse");
    let met = super::test_sight::met_at(screen_center(pad));
    let still = told(top, WM_MOUSEMOVE, 1, over(pad));
    assert_eq!(still, (Vec::new(), true), "over it still; {met}");
    let late = told(pad, super::WM_MOUSELEAVE, 0, inside);
    assert_eq!(late, (Vec::new(), true), "the window before the press has lost it");
    let left = told(top, WM_MOUSEMOVE, 1, over(plain));
    assert_eq!(left, (vec!["leave:pad".to_owned()], false), "dragged off it");
    let back = told(top, WM_MOUSEMOVE, 1, over(pad));
    assert_eq!(back, (vec!["enter:pad".to_owned()], true), "and back; {met}");
    let far = told(top, WM_MOUSEMOVE, 1, POINT { x: -3_000, y: -3_000 });
    assert_eq!(far, (vec!["leave:pad".to_owned()], false), "out of the window");
    harness.post(top, WM_LBUTTONUP, 0, client_point(1, 1));
}

/// Catches: a node still hovered during a press where another program's window
/// is seen, as what is seen there is not asked of Windows.
#[test]
fn native_a_press_has_no_hover_under_another_programs_window() {
    use super::test_sight::{COVERS_COUNT, Cover, met_at};

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let middle = screen_center(pad);
    let over = super::util::screen_to_client(top, middle).unwrap();
    harness.post(pad, WM_LBUTTONDOWN, 1, client_point(10, 20));
    assert_eq!(pointer::capturing_window(), top, "the press has the mouse");
    let hovered = |covers: bool| {
        let message = windows_sys::Win32::UI::WindowsAndMessaging::MSG {
            hwnd: top,
            message: WM_MOUSEMOVE,
            wParam: 1,
            lParam: client_point(over.x, over.y),
            ..Default::default()
        };
        COVERS_COUNT.set(covers);
        super::message_loop::handle_message(&message).unwrap();
        COVERS_COUNT.set(false);
        harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.hovered)
    };
    let on_pad = Some(NodeId::from_key("pad"));
    assert_eq!(hovered(false), on_pad, "{}", met_at(middle));
    fixture.take();
    let cover = Cover::new(screen_rect(pad));
    let met = met_at(middle);
    assert_eq!(hovered(true), None, "it is under another's; {met}");
    assert!(fixture.take().contains(&"leave:pad".to_owned()), "it is told; {met}");
    assert_eq!(hovered(false), on_pad, "what the other tests are told; {met}");
    drop(cover);
    harness.post(top, WM_LBUTTONUP, 0, client_point(1, 1));
}

/// Catches: a stand-in for `WindowFromPoint` that answers otherwise than
/// Windows does, disabled windows and labels included. Where another
/// program's window covers this one all the same, there is nothing to compare,
/// and a run that is green says so.
#[test]
fn native_what_a_test_is_told_is_seen_is_what_windows_says() {
    use std::io::Write;

    use super::context::root_window;
    use super::test_sight::{COVERS_COUNT, met_at, unless_covered};

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    // Over the terminal that CI's runner has in front.
    make_topmost(top);
    let mut covered = None;
    for key in ["pad", "plain", "scroller", "editor"] {
        let control = harness.expect_control(WindowId::PRIMARY, key);
        let middle = screen_center(control);
        for (whole, one) in [(true, true), (true, false), (false, true), (false, false)] {
            super::util::enable_window(top, whole);
            super::util::enable_window(control, one);
            COVERS_COUNT.set(true);
            let seen = super::util::window_seen_at(middle);
            COVERS_COUNT.set(false);
            if root_window(seen) == top {
                let told = unless_covered(std::ptr::null_mut(), middle);
                assert_eq!(told, seen, "{key}; enabled: the window {whole}, itself {one}");
            } else {
                covered = Some((key, met_at(middle)));
            }
        }
        super::util::enable_window(top, true);
        super::util::enable_window(control, true);
    }
    if let Some((key, met)) = covered {
        // Past what the test harness keeps of a test that passes.
        let test = "native_what_a_test_is_told_is_seen_is_what_windows_says";
        let said =
            writeln!(std::io::stderr(), "\nskipped {test}: at least {key} is covered; {met}");
        said.expect("a place for errors");
    }
}

/// Catches: a hover that stays for good, as the mouse left during a press
/// and no move followed it: another window took the mouse and covers this
/// one, or the button was let go in the same step as the mouse left.
#[test]
fn native_a_press_that_ends_without_a_move_settles_the_hover() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let [pad, plain] = ["pad", "plain"].map(|key| harness.expect_control(WindowId::PRIMARY, key));
    let inside = client_point(10, 20);
    let nowhere = POINT { x: -30_000, y: -30_000 };
    let cases = [
        ("taken away, and covered", nowhere, true, true),
        ("let go outside", nowhere, false, true),
        ("let go over another", screen_center(plain), false, true),
        ("let go over it", screen_center(pad), false, false),
    ];
    for (case, mouse, taken, leaves) in cases {
        let tell = |hwnd: HWND, message, held| {
            let message = windows_sys::Win32::UI::WindowsAndMessaging::MSG {
                hwnd,
                message,
                wParam: held,
                lParam: inside,
                ..Default::default()
            };
            super::message_loop::handle_message(&message).unwrap();
        };
        super::util::CURSOR.set(Some(screen_center(pad)));
        tell(pad, WM_MOUSEMOVE, 0);
        tell(pad, WM_LBUTTONDOWN, 1);
        tell(pad, super::WM_MOUSELEAVE, 0);
        assert_eq!(pointer::capturing_window(), top, "{case}: the press has the mouse");
        fixture.take();
        super::util::CURSOR.set(Some(mouse));
        if taken {
            // SAFETY: a live window of this thread.
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(plain) };
        } else {
            tell(top, WM_LBUTTONUP, 0);
        }
        harness.pump();
        let log = fixture.take();
        let met = super::test_sight::met_at(mouse);
        assert_eq!(log.contains(&"leave:pad".to_owned()), leaves, "{case}: {log:?}; {met}");
        let hovered = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.hovered);
        assert!(!leaves || hovered != Some(NodeId::from_key("pad")), "{case}: its style");
        // SAFETY: releases this thread's capture; no arguments.
        let _ = unsafe { ReleaseCapture() };
        super::util::CURSOR.set(Some(nowhere));
        tell(pad, super::WM_MOUSELEAVE, 0);
        harness.pump();
    }
    super::util::CURSOR.set(None);
}

/// The real cursor, saved on creation and restored on drop.
struct RealCursor(POINT);

impl RealCursor {
    fn save() -> Self {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: `point` is a valid, exclusively borrowed `POINT`.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&raw mut point) };
        Self(point)
    }

    /// Moves the cursor to client point `(x, y)` of `hwnd`.
    fn move_to(hwnd: HWND, x: i32, y: i32) {
        let origin = screen_rect(hwnd);
        // SAFETY: `SetCursorPos` takes two plain integers.
        let moved = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(
                origin.left + x,
                origin.top + y,
            )
        } != 0;
        assert!(moved, "the test must be able to position the cursor");
    }
}

impl Drop for RealCursor {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(self.0.x, self.0.y) };
    }
}

fn make_topmost(hwnd: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: `hwnd` is this test's live top-level window; the flags keep
    // its size and position, and what is active.
    let placed = unsafe { SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags) } != 0;
    assert!(placed, "the test window must be able to go topmost");
}

/// A captured pointer keeps delivering to its node outside the node's
/// bounds, capture is held natively on the top-level window, releasing it
/// ends that, and a capture Windows takes away becomes a cancel.
///
/// Catches: capture implemented only as bookkeeping (moves outside the node
/// go nowhere), capture never released, and a lost capture the component is
/// never told about — the drag that sticks to the cursor forever.
#[test]
fn native_pointer_capture_routes_outside_the_node_and_loss_cancels() {
    let fixture = Fixture::new();
    let mut application = fixture.application(true);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    let pad_origin = screen_rect(pad);
    let plain_origin = screen_rect(plain);
    fixture.take();

    harness.post(pad, WM_LBUTTONDOWN, 0x0001, client_point(5, 5));
    // SAFETY: `GetCapture` takes no arguments.
    assert_eq!(unsafe { GetCapture() }, top, "capture is held by the top-level window");

    // A move over a different node, as Windows addresses it while captured.
    harness.post(plain, WM_MOUSEMOVE, 0x0001, client_point(2, 2));
    let expected_x = plain_origin.left + 2 - pad_origin.left;
    let expected_y = plain_origin.top + 2 - pad_origin.top;
    assert!(
        fixture.entries().contains(&format!("move:pad@{expected_x},{expected_y}")),
        "a captured move is delivered to the capturing node, in its coordinates: {:?}",
        fixture.entries()
    );

    harness.post(pad, WM_LBUTTONUP, 0, client_point(5, 5));
    // SAFETY: as above.
    assert!(unsafe { GetCapture() }.is_null(), "releasing capture releases it natively");

    fixture.take();
    harness.post(pad, WM_LBUTTONDOWN, 0x0001, client_point(5, 5));
    // Something else takes the mouse away mid-drag.
    // SAFETY: releases this thread's capture; no arguments.
    let _ = unsafe { ReleaseCapture() };
    harness.pump();
    let log = fixture.take();
    assert!(log.contains(&"cancel:pad".to_owned()), "a lost capture is a cancel: {log:?}");
    assert!(
        harness
            .with_runtime(WindowId::PRIMARY, |runtime| runtime
                .input
                .pointer
                .captured(pointer::MOUSE_POINTER_ID))
            .is_none()
    );
}

/// A wheel over a wheel-interested node is delivered to it (and consumed);
/// over a scroll container the container scrolls natively with no render.
///
/// Catches: the wheel stream swallowing container scrolling (or the other
/// way round), the vertical sign convention inverted, and a scroll that
/// rerenders the component tree on every notch (`PLAN.md` §2.9).
#[test]
fn native_wheel_goes_to_interested_nodes_and_scrolls_containers_without_rendering() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let zone = harness.expect_control(WindowId::PRIMARY, "wheelzone");
    let scroller = harness.expect_control(WindowId::PRIMARY, "scroller");
    fixture.take();

    let at = screen_center(zone);
    harness.post(top, WM_MOUSEWHEEL, wheel_wparam(120), client_point(at.x, at.y));
    assert_eq!(
        fixture.take(),
        vec!["wheel:wheelzone:Lines { x: 0, y: -120 }"],
        "one notch away from the user scrolls content up: negative y in reading direction"
    );

    let first_row = harness.expect_control(WindowId::PRIMARY, "row0");
    let before = screen_rect(first_row).top;
    let renders = fixture.renders.get();
    let at = screen_center(scroller);
    harness.post(top, WM_MOUSEWHEEL, wheel_wparam(-120), client_point(at.x, at.y));
    assert!(fixture.take().is_empty(), "a container scroll is not an event");
    assert_eq!(fixture.renders.get(), renders, "scrolling must not rerender");
    assert!(screen_rect(first_row).top < before, "the container's content moved up natively");
}

/// Catches: the thirds of a small wheel movement dropped. A touchpad that
/// moves by 1 or 2 at a time scrolled nothing.
#[test]
fn native_small_wheel_movements_scroll_as_far_as_a_large_one() {
    let moved = |delta: i16, times: usize| {
        let fixture = Fixture::new();
        let mut application = fixture.application(false);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let top = harness.hwnd(WindowId::PRIMARY);
        let row = harness.expect_control(WindowId::PRIMARY, "row0");
        let at = screen_center(harness.expect_control(WindowId::PRIMARY, "scroller"));
        let before = screen_rect(row).top;
        for _ in 0..times {
            harness.post(top, WM_MOUSEWHEEL, wheel_wparam(delta), client_point(at.x, at.y));
        }
        before - screen_rect(row).top
    };
    let notch = moved(-60, 1);
    assert!(notch > 0, "{notch}");
    assert_eq!((moved(-1, 60), moved(-2, 30)), (notch, notch));
}

/// Holds Ctrl in this thread's keyboard state for its lifetime, as a real
/// Ctrl press would have — which is what `GetKeyState` reads.
struct CtrlHeld([u8; 256]);

impl CtrlHeld {
    fn press() -> Self {
        let mut keys = [0u8; 256];
        // SAFETY: `keys` is the 256-byte buffer both calls require.
        unsafe { GetKeyboardState(keys.as_mut_ptr()) };
        let saved = keys;
        keys[usize::from(VK_CONTROL)] = 0x80;
        // SAFETY: as above; affects only this thread's view of the keyboard.
        unsafe { SetKeyboardState(keys.as_ptr()) };
        Self(saved)
    }
}

impl Drop for CtrlHeld {
    fn drop(&mut self) {
        // SAFETY: restores the state saved in `press`.
        unsafe { SetKeyboardState(self.0.as_ptr()) };
    }
}

/// What `native_clipboard_paste_and_change_notification` puts on the clipboard.
const PASTED: &str = "pasted from the M25 test";

/// Which kind of action came. A pasted text may be the user's own, and a
/// failed assertion prints what was recorded, so the text is never in it.
fn clipboard_action(action: &ClipboardAction) -> &'static str {
    match action {
        ClipboardAction::Copy => "clip:Copy",
        ClipboardAction::Cut => "clip:Cut",
        ClipboardAction::Paste { text: None } => "clip:Paste, no text",
        ClipboardAction::Paste { text: Some(text) } if text == PASTED => {
            "clip:Paste, the test's text"
        }
        ClipboardAction::Paste { text: Some(_) } => "clip:Paste, another text",
        ClipboardAction::PasteFailed => "clip:PasteFailed",
    }
}

/// Ctrl+C on the focused node delivers the key press, then a copy; the key
/// release arrives as `KeyUp`. No clipboard access is needed for either.
///
/// Catches: the shortcut table missing the modifier check, and key releases
/// dropped on the floor.
#[test]
fn native_copy_shortcut_and_key_up() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    fixture.take();

    {
        let _ctrl = CtrlHeld::press();
        harness.post(top, WM_KEYDOWN, usize::from(b'C'), 0);
        harness.post(top, WM_KEYUP, usize::from(b'C'), 0);
    }
    harness.post(top, WM_KEYDOWN, usize::from(b'C'), 0);
    assert_eq!(
        fixture.take(),
        vec![
            "keydown:Character('C')",
            "clip:Copy",
            "keyup:Character('C')",
            "keydown:Character('C')",
            "text:c",
        ],
        "C without Ctrl is a key and a character, not a copy; Ctrl+C types nothing: {}",
        who_has_what()
    );

    // Tab goes to the next control and is told to neither, its release too.
    let tab = usize::from(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_TAB);
    harness.post(top, WM_KEYDOWN, tab, 0);
    harness.post(top, WM_KEYUP, tab, 0);
    let heard = fixture.take();
    assert!(!heard.iter().any(|line| line.contains("Tab")), "{heard:?}");
}

/// Ctrl+V on the focused node delivers the key press and then a paste
/// carrying the clipboard's text, and the clipboard change itself is
/// reported to the window's root.
///
/// Catches: a paste reported without its text, and a clipboard listener that
/// was never registered.
#[test]
#[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
fn native_clipboard_paste_and_change_notification() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    fixture.take();

    let _clipboard = crate::services::clipboard::test_lock();
    let mut written = false;
    for _ in 0..20 {
        // Another process may hold the clipboard open momentarily.
        if crate::services::clipboard::write_text_now(PASTED).is_ok() {
            written = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(written, "the test must be able to write the clipboard");
    for _ in 0..40 {
        harness.pump();
        if fixture.entries().contains(&"clipboard-changed".to_owned()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        fixture.take().contains(&"clipboard-changed".to_owned()),
        "WM_CLIPBOARDUPDATE must reach the root as ClipboardChanged"
    );

    {
        let _ctrl = CtrlHeld::press();
        harness.post(top, WM_KEYDOWN, usize::from(b'V'), 0);
    }
    // At once, or by a message where the clipboard takes longer than that.
    hear(&mut harness, &fixture, "clip:Paste, the test's text");
    assert_eq!(fixture.take(), ["keydown:Character('V')", "clip:Paste, the test's text"]);
}

// Found with L6-F70: OLE's points are the screen's pixels, and a component's
// are its own node's logical ones, as a press's have always been.
#[test]
fn a_drag_is_where_the_pointer_is_at_every_scale() {
    let _forced = super::dpi::force_dpi(192);
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let corner = screen_rect(harness.expect_control(WindowId::PRIMARY, "zone"));
    fixture.take();

    let screen = POINT { x: corner.left + 40, y: corner.top + 20 };
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        drop_target::enter(runtime, DragData::default(), screen);
    });
    assert_eq!(fixture.take(), ["dragenter:zone:0@20,10"]);
}

/// A real Shell data object for two real files, driven through the
/// window's registered `IDropTarget` exactly as OLE drives it: enter over
/// the drop zone is accepted as the component answered, a drag over a node
/// that is not a drop target is refused, and the drop delivers the paths.
///
/// Catches: a drop target never registered, `CF_HDROP` misread, the
/// component's answer lost between dispatch and the return to OLE, and a
/// drop delivered to a node that never accepted it.
#[test]
fn native_drop_target_negotiates_and_delivers_files() {
    use windows::Win32::Foundation::POINTL;
    use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };
    use windows::core::HSTRING;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let zone = harness.expect_control(WindowId::PRIMARY, "zone");
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    let target = harness
        .with_runtime(WindowId::PRIMARY, |runtime| runtime.input.drag.registration.clone())
        .expect("every window registers a drop target");
    fixture.take();

    // The shell hands dropped files back by their long names, and `%TEMP%`
    // may be an 8.3 short one (CI's runners: `RUNNER~1`), so the expected
    // paths start from its long form, without `canonicalize`'s `\\?\`.
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let temp = temp
        .to_str()
        .and_then(|path| path.strip_prefix(r"\\?\"))
        .map_or(temp.clone(), PathBuf::from);
    let dir = temp.join(format!("rustnative-m25-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<PathBuf> = ["first.txt", "second.txt"].iter().map(|f| dir.join(f)).collect();
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
    for file in &files {
        std::fs::write(file, b"m25").unwrap();
        let mut pidl = std::ptr::null_mut();
        // SAFETY: `pidl` receives a Shell-allocated ID list freed below.
        unsafe {
            SHParseDisplayName(
                &HSTRING::from(file.to_string_lossy().as_ref()),
                None,
                &raw mut pidl,
                0,
                None,
            )
        }
        .expect("parsing a real file path");
        pidls.push(pidl);
    }
    let absolute: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.cast_const()).collect();
    // SAFETY: `absolute` holds valid absolute ID lists for the call.
    let array: IShellItemArray =
        unsafe { SHCreateShellItemArrayFromIDLists(&absolute) }.expect("shell item array");
    // SAFETY: `BHID_DataObject` asks for the items' `IDataObject`.
    let data: IDataObject =
        unsafe { array.BindToHandler(None, &BHID_DataObject) }.expect("shell data object");

    let point = |hwnd| {
        let center = screen_center(hwnd);
        POINTL { x: center.x, y: center.y }
    };
    let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);

    let mut effect = DROPEFFECT(allowed.0);
    // SAFETY: `data` is a live data object and `effect` a valid slot.
    unsafe { target.DragEnter(&data, MODIFIERKEYS_FLAGS(0), point(zone), &raw mut effect) }
        .unwrap();
    assert_eq!(effect, DROPEFFECT_COPY, "the component accepted a copy");

    let mut effect = DROPEFFECT(allowed.0);
    // SAFETY: as above.
    unsafe { target.DragOver(MODIFIERKEYS_FLAGS(0), point(plain), &raw mut effect) }.unwrap();
    assert_eq!(effect, DROPEFFECT_NONE, "a node that is not a drop target refuses");

    let mut effect = DROPEFFECT(allowed.0);
    // SAFETY: as above.
    unsafe { target.DragOver(MODIFIERKEYS_FLAGS(0), point(zone), &raw mut effect) }.unwrap();
    assert_eq!(effect, DROPEFFECT_COPY);

    let mut effect = DROPEFFECT(allowed.0);
    // SAFETY: as above.
    unsafe { target.Drop(&data, MODIFIERKEYS_FLAGS(0), point(zone), &raw mut effect) }.unwrap();
    assert_eq!(effect, DROPEFFECT_COPY);
    harness.pump();

    let RECT { left, top, right, bottom } = screen_rect(zone);
    let scale = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.scale_dpi());
    let middle = |from: i32, to: i32| super::dpi::to_logical(i32::midpoint(from, to) - from, scale);
    let entered = format!("dragenter:zone:2@{},{}", middle(left, right), middle(top, bottom));
    assert_eq!(
        fixture.take(),
        vec![entered.clone(), "dragleave:zone".to_owned(), entered, format!("drop:zone:{files:?}"),]
    );

    for pidl in pidls {
        // SAFETY: each was allocated by `SHParseDisplayName` and not freed.
        unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(dir);
}

/// Catches: files dropped into a window while a dialog is open over it that a
/// person has to answer first, or a component told of a drag it can do
/// nothing with; and a drag that is lost to the window once the dialog is
/// gone. (Whether OLE asks a disabled window at all was not measured.)
// Found by reading.
#[test]
fn a_drag_finds_nothing_in_a_window_behind_its_dialog() {
    use windows::Win32::Foundation::POINTL;
    use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let center = screen_center(harness.expect_control(WindowId::PRIMARY, "zone"));
    let target = harness
        .with_runtime(WindowId::PRIMARY, |runtime| runtime.input.drag.registration.clone())
        .expect("every window registers a drop target");
    // What a dialog over the window does to it, and its end.
    let behind = |dialog: bool| super::util::enable_window(window, !dialog);
    let mut enter = || {
        let file = DragData::new().with_files(vec![PathBuf::from("a.txt")]);
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            drop_target::enter(runtime, file, center)
        })
    };
    let ole = |method| {
        let (keys, point) = (MODIFIERKEYS_FLAGS(0), POINTL { x: center.x, y: center.y });
        let mut effect = DROPEFFECT_COPY;
        let slot: *mut DROPEFFECT = &raw mut effect;
        // SAFETY: `slot` is valid for each call; a drop without a data object
        // offers nothing this backend reads.
        let done = unsafe {
            match method {
                "DragOver" => target.DragOver(keys, point, slot),
                "DragLeave" => target.DragLeave(),
                _ => target.Drop(None, keys, point, slot),
            }
        };
        done.unwrap();
        effect
    };
    // What the component was told of a drag, without where it is.
    let told = || -> Vec<String> {
        let entries = fixture.take().into_iter();
        let drags = entries.filter(|entry| entry.starts_with("dr"));
        drags.map(|entry| entry.split('@').next().unwrap_or_default().to_owned()).collect()
    };
    told();

    behind(true);
    assert_eq!(enter(), DropEffect::None, "it comes while the dialog is open");
    assert_eq!(ole("DragOver"), DROPEFFECT_NONE);
    assert_eq!(ole("Drop"), DROPEFFECT_NONE);
    assert_eq!(told(), [""; 0]);

    enter();
    behind(false);
    assert_eq!(ole("DragOver"), DROPEFFECT_COPY, "the dialog is gone, and the drag still there");
    assert_eq!(told(), ["dragenter:zone:1"]);
    behind(true);
    assert_eq!(ole("DragOver"), DROPEFFECT_NONE, "the dialog opens during it");
    assert_eq!(told(), ["dragleave:zone"]);
    behind(false);
    assert_eq!(ole("DragOver"), DROPEFFECT_COPY);
    behind(true);
    assert_eq!(ole("Drop"), DROPEFFECT_NONE, "it opens before the drop");
    assert_eq!(told(), ["dragenter:zone:1", "dragleave:zone"]);

    behind(false);
    assert_eq!(enter(), DropEffect::Copy);
    behind(true);
    ole("DragLeave");
    assert_eq!(told(), ["dragenter:zone:1", "dragleave:zone"], "it hears that it left");
}

/// Accepts every drag over it, and panics at the event named in `at`.
struct FragileZone {
    at: Rc<Cell<&'static str>>,
    input: Option<InputRequests>,
}

impl Component for FragileZone {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { at: Rc::default(), input: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column_with_layout("zone", [], fixed(120, 50), ColumnStyle::new())
            .with_input(InputInterest::new().drop_target())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let event = match event {
            Event::DragEnter { .. } => "DragEnter",
            Event::DragOver { .. } => "DragOver",
            Event::DragLeave { .. } => "DragLeave",
            Event::Drop { .. } => "Drop",
            _ => return,
        };
        assert!(self.at.get() != event, "{event} panicked on purpose");
        if matches!(event, "DragEnter" | "DragOver") {
            let input = self.input.as_ref().expect("rendered before any event");
            input.set_drop_effect(DropEffect::Copy);
        }
    }
}

/// OLE calls a drop target's methods from inside its own dispatch, and a
/// panic that leaves one ends the process: each follows the panic policy,
/// as a panic from the mouse does, and the next drag is taken as usual
/// (L6-F24).
#[test]
fn a_component_that_panics_on_a_drag_or_a_drop_follows_the_panic_policy() {
    use windows::Win32::Foundation::{E_FAIL, POINTL};
    use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;

    let at = Rc::new(Cell::new(""));
    let component = FragileZone { at: at.clone(), input: None };
    let mut application =
        Application::new(component, Window::new("fragile zone", Size::new(320, 200)));
    application.set_panic_policy(rustnative_core::PanicPolicy::ReportAndContinue);
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let center = screen_center(harness.expect_control(WindowId::PRIMARY, "zone"));
    let point = POINTL { x: center.x, y: center.y };
    let target = harness
        .with_runtime(WindowId::PRIMARY, |runtime| runtime.input.drag.registration.clone())
        .expect("every window registers a drop target");
    // One whole drag, which `ends` with a drop or by leaving: what each
    // method answered, and the effect it left.
    let drag = |ends: &'static str| {
        let keys = MODIFIERKEYS_FLAGS(0);
        ["DragEnter", "DragOver", ends].map(|method| {
            let mut effect = DROPEFFECT_COPY;
            let slot: *mut DROPEFFECT = &raw mut effect;
            // SAFETY: `slot` is valid for each call; no data object is a
            // drag that offers nothing this backend reads.
            let answer = unsafe {
                match method {
                    "DragEnter" => target.DragEnter(None, keys, point, slot),
                    "DragOver" => target.DragOver(keys, point, slot),
                    "DragLeave" => target.DragLeave(),
                    _ => target.Drop(None, keys, point, slot),
                }
            };
            (method, answer.map(|()| effect).map_err(|error| error.code()))
        })
    };

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let answers =
        [("DragEnter", "Drop"), ("DragOver", "Drop"), ("DragLeave", "DragLeave"), ("Drop", "Drop")]
            .map(|(fragile, ends)| {
                at.set(fragile);
                let broken = drag(ends);
                at.set("");
                (fragile, broken, drag("Drop"))
            });
    std::panic::set_hook(previous_hook);

    for (fragile, broken, whole) in answers {
        for (method, answer) in broken {
            assert_eq!(answer.is_err(), method == fragile, "{fragile}: {method} {answer:?}");
            if let Err(code) = answer {
                assert_eq!(code, E_FAIL, "{fragile}");
            }
        }
        assert!(
            whole.iter().all(|(_, answer)| *answer == Ok(DROPEFFECT_COPY)),
            "after {fragile} panicked, a drag was not taken: {whole:?}"
        );
    }
    assert!(!harness.quit_requested(), "the policy kept the application running");
    assert!(NativeHarness::window_exists(harness.hwnd(WindowId::PRIMARY)));
}

/// A controller stand-in drives the production polling path: the timer is
/// armed only while a node wants gamepads, events reach that node only
/// while its window is active, and polling slows when nothing is connected.
///
/// Catches: a window that wakes 60 times a second for an application that
/// never asked for controllers, and a background window reacting to input
/// meant for another application.
#[test]
fn native_gamepad_polling_is_opt_in_and_active_window_only() {
    struct Pad(Rc<RefCell<Option<GamepadState>>>);
    impl GamepadSource for Pad {
        fn slots(&self) -> u32 {
            1
        }
        fn poll(&mut self, _slot: u32) -> Option<GamepadState> {
            self.0.borrow().clone()
        }
    }

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let state = Rc::new(RefCell::new(None));
    let shared = state.clone();
    harness.with_runtime_mut(WindowId::PRIMARY, move |runtime| {
        runtime.input.gamepad = GamepadInputState::with_source(Box::new(Pad(shared)));
        gamepad::sync_timer(runtime);
        assert_eq!(runtime.input.gamepad.interval(), Some(16), "a node asked, so polling runs");
    });
    fixture.take();

    // SAFETY: `top` is this thread's live top-level window.
    unsafe { SetActiveWindow(top) };
    // A tick goes past the queue: what Windows put there of its own accord, as
    // a move of the real mouse, is no part of it, and what that reads was
    // counted as the tick's. Such a move lies there here each time.
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    let tick = || {
        // SAFETY: live windows of this thread; the parameters are no pointers.
        unsafe {
            assert_ne!(PostMessageW(plain, WM_MOUSEMOVE, 0, client_point(3, 3)), 0);
            SendMessageW(top, WM_TIMER, GAMEPAD_TIMER_ID, 0);
        }
    };
    *state.borrow_mut() = Some(GamepadState::new().with_button(GamepadButton::South));
    tick();
    assert_eq!(
        fixture.take(),
        vec!["gamepad:pad:0:Connected", "gamepad:pad:0:Button { button: South, pressed: true }",]
    );

    // An idle tick (the pad unchanged) reads no node of the tree (L3-F30).
    let _before_the_tick = rustnative_core::perf::take_visits();
    tick();
    assert!(fixture.take().is_empty(), "nothing changed");
    assert_eq!(rustnative_core::perf::take_visits(), 0, "an idle tick walks no tree");
    *state.borrow_mut() = Some(GamepadState::new());
    tick();
    assert_eq!(fixture.take(), vec!["gamepad:pad:0:Button { button: South, pressed: false }"]);
    // A tick with input costs the event's dispatch and the choice of its
    // target, which reads only the interested nodes' ancestors: at most a
    // walk to the root per interested node more than the same event
    // dispatched directly (U20b re-review 3).
    *state.borrow_mut() = Some(GamepadState::new().with_button(GamepadButton::South));
    let _before_the_press = rustnative_core::perf::take_visits();
    tick();
    let ticked = rustnative_core::perf::take_visits();
    assert_eq!(fixture.take(), vec!["gamepad:pad:0:Button { button: South, pressed: true }"]);
    let (target, interested, depth) = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let snapshot = &runtime.renderer.snapshot;
        let target = gamepad::first_interested(runtime).expect("a node takes gamepad input");
        let depth = std::iter::successors(snapshot.get(target), |node| {
            node.parent.and_then(|parent| snapshot.get(parent))
        })
        .count();
        (target, runtime.renderer.gamepad_nodes.len(), depth)
    });
    let press = Event::Gamepad {
        target,
        gamepad: 0,
        input: rustnative_core::GamepadInput::Button {
            button: GamepadButton::South,
            pressed: true,
        },
    };
    // Counted before the harness handles what lies in the queue.
    let (went_on, dispatched) = harness.with_runtime_mut(WindowId::PRIMARY, move |runtime| {
        let _before_the_dispatch = rustnative_core::perf::take_visits();
        (runtime.dispatch_or_quit(press), rustnative_core::perf::take_visits())
    });
    assert!(went_on);
    println!("tick with input: {ticked} visits; its event dispatched: {dispatched}");
    fixture.take();
    assert!(
        ticked <= dispatched + interested * depth,
        "{ticked} visits for the tick, {dispatched} for its event, {interested} interested nodes {depth} deep"
    );

    *state.borrow_mut() = None;
    tick();
    assert_eq!(fixture.take(), vec!["gamepad:pad:0:Disconnected"]);
    assert_eq!(
        harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.input.gamepad.interval()),
        Some(1_000),
        "with nothing connected, polling backs off"
    );

    // Another window of this thread becomes active: the pad's window must
    // not react, though it keeps tracking state.
    let other = super::test_support::TestWindow::new_top_level();
    // SAFETY: `other.hwnd` is a live top-level window of this thread.
    unsafe { SetActiveWindow(other.hwnd) };
    *state.borrow_mut() = Some(GamepadState::new());
    tick();
    assert!(fixture.take().is_empty(), "an inactive window ignores the controller");
}

/// Catches: a button or a stick held as the window stops being the active
/// one, which stays held for the component, its release being nobody's; and a
/// button pressed for another window taken for one of this window's.
#[test]
fn native_what_a_controller_holds_is_let_go_as_its_window_stops_being_active() {
    use rustnative_core::GamepadAxis;

    struct Pad(Rc<RefCell<GamepadState>>);
    impl GamepadSource for Pad {
        fn slots(&self) -> u32 {
            1
        }
        fn poll(&mut self, _slot: u32) -> Option<GamepadState> {
            Some(self.0.borrow().clone())
        }
    }

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let state = Rc::new(RefCell::new(GamepadState::new()));
    let shared = state.clone();
    harness.with_runtime_mut(WindowId::PRIMARY, move |runtime| {
        runtime.input.gamepad = GamepadInputState::with_source(Box::new(Pad(shared)));
    });
    let other = super::test_support::TestWindow::new_top_level();
    let mut tick = |active: HWND, held: &GamepadState| {
        // SAFETY: a live top-level window of this thread.
        unsafe { SetActiveWindow(active) };
        state.borrow_mut().clone_from(held);
        harness.send(top, WM_TIMER, GAMEPAD_TIMER_ID, 0);
        let heard = fixture.take();
        let heard = heard.iter().map(|event| event.trim_start_matches("gamepad:pad:0:").to_owned());
        heard.collect::<Vec<_>>()
    };
    let rest = GamepadState::new();
    let south = rest.clone().with_button(GamepadButton::South);
    let button = |pressed: bool| format!("Button {{ button: South, pressed: {pressed} }}");
    let stick = |value: f32| {
        let value = rustnative_core::Scalar::new(value);
        format!("Axis {{ axis: LeftX, value: {value:?} }}")
    };
    tick(top, &rest);

    let both = south.clone().with_axis(GamepadAxis::LeftX, 0.5);
    assert_eq!(tick(top, &both), [button(true), stick(0.5)]);
    assert_eq!(tick(other.hwnd, &both), [button(false), stick(0.0)], "let go");
    assert!(tick(other.hwnd, &both).is_empty(), "once");
    assert_eq!(tick(other.hwnd, &rest), [""; 0]);
    assert!(tick(other.hwnd, &both).is_empty(), "the other window's");
    assert_eq!(tick(top, &both), [stick(0.5)], "the stick is where it is; the button was not ours");
    assert_eq!(tick(top, &rest), [stick(0.0)]);
    assert_eq!(tick(top, &south), [button(true)], "pressed here");
    assert_eq!(tick(top, &rest), [button(false)]);
}

/// IME composition on a focusable custom container: start, commit (which
/// also arrives as ordinary text input), and a session ended without a
/// commit becoming a cancel.
///
/// Catches: IME messages left to `DefWindowProcW` (which would deliver the
/// committed text a second time as keystrokes), and a cancelled session the
/// component never hears end.
#[test]
fn native_ime_composition_on_a_focusable_container() {
    use windows_sys::Win32::UI::Input::Ime::GCS_RESULTSTR;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let editor = harness.expect_control(WindowId::PRIMARY, "editor");
    // SAFETY: `editor` is a live window of this thread.
    unsafe { SetFocus(editor) };
    // The loop reconciles focus after each message it handles; hand it one
    // so the resulting `FocusGained` lands before the log is cleared.
    harness.post(harness.hwnd(WindowId::PRIMARY), 0, 0, 0);
    // SAFETY: no arguments.
    let focused = unsafe { GetFocus() };
    assert_eq!(focused, editor, "a window of this thread can take focus: {}", who_has_what());
    fixture.take();

    harness.send(editor, ime::WM_IME_STARTCOMPOSITION, 0, 0);
    // No IME is guaranteed on a test machine, so the input context holds no
    // result string: the commit is empty, and so no `TextInput` follows.
    #[expect(clippy::cast_possible_wrap, reason = "`GCS_RESULTSTR` is a small positive flag")]
    let result_flag = GCS_RESULTSTR as LPARAM;
    harness.send(editor, ime::WM_IME_COMPOSITION, 0, result_flag);
    harness.send(editor, ime::WM_IME_ENDCOMPOSITION, 0, 0);
    harness.send(editor, ime::WM_IME_STARTCOMPOSITION, 0, 0);
    harness.send(editor, ime::WM_IME_ENDCOMPOSITION, 0, 0);
    assert_eq!(
        fixture.take(),
        vec!["ime:Started", "ime:Committed { text: \"\" }", "ime:Started", "ime:Cancelled",]
    );
}

/// What is being composed when focus leaves goes to the node it was composed
/// in, and what the IME still says of it to nobody (H4).
///
/// Catches: a session left open across an alt-tab or a click elsewhere, its
/// text typed into the window that has focus next, and an IME's late answer
/// left to `DefWindowProcW`, which makes keystrokes of it.
#[test]
fn native_ime_text_stays_in_the_container_focus_leaves() {
    use rustnative_core::Composition;
    use windows_sys::Win32::UI::Input::Ime::GCS_RESULTSTR;

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    let editor = harness.expect_control(WindowId::PRIMARY, "editor");
    // SAFETY: `editor` is a live window of this thread.
    unsafe { SetFocus(editor) };
    harness.post(top, 0, 0, 0);
    fixture.take();

    harness.send(editor, ime::WM_IME_STARTCOMPOSITION, 0, 0);
    // No IME is guaranteed here, so its text comes the way `ime::handle`
    // gives it rather than from an input context.
    let composing = Event::Composition {
        target: Some(NodeId::from_key("editor")),
        composition: Composition::Updated { text: "ni".to_owned(), cursor: 2 },
    };
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.dispatch(composing)).unwrap();
    fixture.take();
    let other = super::test_support::TestWindow::new_top_level();
    // SAFETY: `other.hwnd` is a live window of this thread.
    unsafe { SetFocus(other.hwnd) };
    #[expect(clippy::cast_possible_wrap, reason = "`GCS_RESULTSTR` is a small positive flag")]
    let result_flag = GCS_RESULTSTR as LPARAM;
    harness.send(editor, ime::WM_IME_COMPOSITION, 0, result_flag);
    harness.send(editor, ime::WM_IME_ENDCOMPOSITION, 0, 0);
    harness.post(top, 0, 0, 0);
    let heard = fixture.take();
    let composed = heard
        .iter()
        .filter(|event| event.starts_with("ime:") || event.starts_with("text:"))
        .collect::<Vec<_>>();
    assert_eq!(composed, ["ime:Committed { text: \"ni\" }", "text:ni"], "{heard:?}");
}

/// Two touch contacts described by real `POINTER_INFO`s: each is
/// implicitly captured to the node it went down on (so a contact sliding
/// over another node still reports to the pad), and together they pinch.
///
/// Catches: touch contacts retargeted mid-gesture, gesture recognition
/// never fed from touch, and contact bookkeeping that leaks after release.
#[test]
fn native_touch_contacts_are_implicitly_captured_and_pinch() {
    const PT_TOUCH: i32 = 2;
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let plain = harness.expect_control(WindowId::PRIMARY, "plain");
    let origin = screen_rect(pad);
    fixture.take();

    let contact = |x: i32, y: i32| POINTER_INFO {
        pointerType: PT_TOUCH,
        ptPixelLocation: POINT { x: origin.left + x, y: origin.top + y },
        ..POINTER_INFO::default()
    };
    let mut step = |hwnd: HWND, id: u32, phase: PointerPhase, x: i32, y: i32| {
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            pointer::touch_or_pen(runtime, hwnd, id, phase, &contact(x, y), None);
        });
    };

    step(pad, 7, PointerPhase::Down, 20, 40);
    step(pad, 8, PointerPhase::Down, 60, 40);
    // Contact 8 slides out over the label below; Windows would address it
    // to that label.
    step(plain, 8, PointerPhase::Move, 100, 40);
    step(plain, 8, PointerPhase::Up, 100, 40);
    step(pad, 7, PointerPhase::Up, 20, 40);

    let log = fixture.take();
    assert_eq!(
        log,
        vec![
            "down:pad@20,40",
            "down:pad@60,40",
            "gesture:pad:Pinch { phase: Began, scale: Scalar(1.0), center: Point { x: 40, y: 40 } }",
            "move:pad@100,40",
            "gesture:pad:Pinch { phase: Changed, scale: Scalar(2.0), center: Point { x: 60, y: 40 } }",
            "up:pad@100,40",
            "gesture:pad:Pinch { phase: Ended, scale: Scalar(2.0), center: Point { x: 60, y: 40 } }",
            "up:pad@20,40",
        ]
    );
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        assert_eq!(runtime.input.pointer.captured(7), None, "released contacts are forgotten");
        assert_eq!(runtime.input.pointer.captured(8), None);
    });
}

/// A card that lets go of a contact as it goes down on the text in it, and has
/// something nearer to that text hear contacts from then on: a sheet that it
/// puts around it, or the text itself.
struct Card {
    props: CardProps,
    touched: bool,
    input: Option<InputRequests>,
}

#[derive(Clone, PartialEq)]
struct CardProps {
    sheet: bool,
    log: Log,
}

impl Component for Card {
    type Props = CardProps;
    type Message = ();

    fn new(props: CardProps) -> Self {
        Self { props, touched: false, input: None }
    }
    fn props(&self) -> &CardProps {
        &self.props
    }
    fn set_props(&mut self, props: CardProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let hears = |node: Node| node.with_input(InputInterest::new().pointer());
        let text = Node::label("text", "Text");
        let inside = match (self.touched, self.props.sheet) {
            (false, _) => text,
            (true, true) => hears(Node::column("sheet", [text])),
            (true, false) => hears(text),
        };
        hears(Node::column("card", [inside]))
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let (what, target) = match &event {
            Event::PointerDown { target, pointer } => {
                let input = self.input.as_ref().expect("rendered before any event");
                input.release_pointer("card", pointer.pointer_id());
                self.touched = true;
                ("down", target)
            }
            Event::PointerMove { target, .. } => ("move", target),
            Event::PointerUp { target, .. } => ("up", target),
            Event::PointerCancel { target, .. } => ("cancel", target),
            _ => return,
        };
        let key =
            ["card", "sheet", "text"].into_iter().find(|key| NodeId::from_key(key) == *target);
        self.props.log.borrow_mut().push(format!("{what}:{}", key.expect("a node of its own")));
    }
}

/// Found in review: what had become nearer was told nothing of a contact that it
/// had not heard go down, and neither was the one that had.
#[test]
fn a_contact_let_go_of_ends_for_the_one_that_heard_it_go_down() {
    use windows_sys::Win32::UI::WindowsAndMessaging::MSG;
    const PT_TOUCH: i32 = 2;
    for (sheet, lost) in [(true, false), (true, true), (false, false), (false, true)] {
        let case = format!("a sheet: {sheet}, taken by Windows: {lost}");
        let log = Log::default();
        let card = Card::new(CardProps { sheet, log: log.clone() });
        let mut application = Application::new(card, Window::new("card", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let text = harness.expect_control(WindowId::PRIMARY, "text");
        let step = |harness: &mut NativeHarness, phase| {
            let info = POINTER_INFO { pointerType: PT_TOUCH, ..POINTER_INFO::default() };
            harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                pointer::touch_or_pen(runtime, text, 7, phase, &info, None);
            });
        };
        // Windows lets nobody post this one.
        let lose = |harness: &mut NativeHarness| {
            harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                let message = MSG { hwnd: text, wParam: 7, ..MSG::default() };
                pointer::pointer_capture_changed(runtime, &message);
            });
        };
        step(&mut harness, PointerPhase::Down);
        harness.with_runtime(WindowId::PRIMARY, |runtime| {
            assert_eq!(runtime.input.pointer.captured(7), None, "{case}: the card let go of it");
            let nearest = pointer::interested_ancestor(runtime, text, InputInterest::wants_pointer);
            let nearer = NodeId::from_key(if sheet { "sheet" } else { "text" });
            assert_eq!(nearest, Some(nearer), "{case}: another is nearer");
        });
        let now = harness.expect_control(WindowId::PRIMARY, "text");
        assert_eq!(now, text, "{case}: the text kept its window");
        step(&mut harness, PointerPhase::Move);
        if lost {
            lose(&mut harness);
        } else {
            step(&mut harness, PointerPhase::Up);
        }
        let end = if lost { "cancel:card" } else { "up:card" };
        assert_eq!(log.take(), ["down:card", "move:card", end], "{case}");
        // It is over, and nobody's.
        lose(&mut harness);
        assert_eq!(log.take(), [""; 0], "{case}");
    }
}

/// A pen contact's tilt and barrel rotation, as `POINTER_PEN_INFO` reports
/// them, reach the component as altitude, azimuth, and roll.
///
/// Catches: pen axes dropped in translation, or the tilt pair handed on
/// unconverted.
#[test]
fn a_pens_tilt_and_rotation_reach_the_component() {
    const PT_PEN: i32 = 3;
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let origin = screen_rect(pad);
    fixture.take();
    let tip = POINTER_INFO {
        pointerType: PT_PEN,
        ptPixelLocation: POINT { x: origin.left + 5, y: origin.top + 6 },
        ..POINTER_INFO::default()
    };
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let reading = pointer::PenReading::tilted(45.0, 0.0, 90.0);
        pointer::touch_or_pen(runtime, pad, 3, PointerPhase::Down, &tip, Some(reading));
        pointer::touch_or_pen(runtime, pad, 3, PointerPhase::Up, &tip, Some(reading));
    });
    let log = fixture.take();
    assert_eq!(log.first().map(String::as_str), Some("down:pad@5,6 altitude=45 azimuth=0 roll=90"));
}

/// L6-F41: a pen above the surface moved with its tip held down.
#[test]
fn a_hovering_pen_holds_nothing_and_its_barrel_button_is_the_secondary() {
    const PT_PEN: i32 = 3;
    const IN_CONTACT: u32 = 0x4;
    const BARREL: u32 = 0x20;
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let pad = harness.expect_control(WindowId::PRIMARY, "pad");
    let origin = screen_rect(pad);
    fixture.take();
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        for flags in [0, IN_CONTACT, BARREL] {
            let info = POINTER_INFO {
                pointerType: PT_PEN,
                pointerFlags: flags,
                ptPixelLocation: POINT { x: origin.left + 5, y: origin.top + 6 },
                ..POINTER_INFO::default()
            };
            pointer::touch_or_pen(runtime, pad, 3, PointerPhase::Move, &info, None);
        }
    });
    let none = PointerButtons::none();
    let expected = [none, none.with(PointerButton::Primary), none.with(PointerButton::Secondary)]
        .map(|held| format!("move:pad@5,6 {held:?}"));
    assert_eq!(fixture.take(), expected);
}

/// L6-F66: the candidate list opened in the window's corner, whatever the
/// component drew.
#[test]
fn an_input_methods_candidates_open_at_the_caret_the_component_drew() {
    use windows_sys::Win32::UI::Input::Ime::{
        CANDIDATEFORM, HIMC, ImmAssociateContext, ImmCreateContext, ImmDestroyContext,
        ImmGetCandidateWindow, ImmGetContext, ImmReleaseContext,
    };
    // An input context of the test's own: a session without an input method
    // gives its windows none, and there this test checked nothing.
    struct OwnContext {
        window: HWND,
        own: HIMC,
        before: HIMC,
    }
    impl OwnContext {
        fn for_window(window: HWND) -> Self {
            // SAFETY: takes nothing; the context is destroyed on drop.
            let own = unsafe { ImmCreateContext() };
            assert!(!own.is_null(), "Windows made no input context");
            // SAFETY: a live window of this thread and a live context.
            let before = unsafe { ImmAssociateContext(window, own) };
            Self { window, own, before }
        }
    }
    impl Drop for OwnContext {
        fn drop(&mut self) {
            // SAFETY: gives the window back the context it had, and destroys
            // this one, which nothing uses any more.
            unsafe {
                ImmAssociateContext(self.window, self.before);
                ImmDestroyContext(self.own);
            }
        }
    }
    // Where the thread's input method would open its list for `hwnd`.
    fn candidates(hwnd: HWND) -> (i32, i32, i32) {
        let mut form = CANDIDATEFORM::default();
        // SAFETY: `hwnd` is live, `form` writable, and the context released.
        unsafe {
            let context = ImmGetContext(hwnd);
            assert!(!context.is_null(), "the window has the test's own context");
            ImmGetCandidateWindow(context, 0, &raw mut form);
            ImmReleaseContext(hwnd, context);
        }
        (form.ptCurrentPos.x, form.ptCurrentPos.y, form.rcArea.top)
    }

    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    // What its input method talks to is the window inside it.
    let editor = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let object = runtime.renderer.registry.get(NodeId::from_key("editor"));
        object.and_then(super::registry::NativeObject::content_hwnd).expect("a container")
    });
    let _context = OwnContext::for_window(editor);
    // SAFETY: `editor` is a live window of this thread.
    unsafe { SetFocus(editor) };
    harness.post(harness.hwnd(WindowId::PRIMARY), 0, 0, 0);
    for composition in [Composition::Started, Composition::Updated { text: "ab".into(), cursor: 2 }]
    {
        let target = Some(NodeId::from_key("editor"));
        let said = Event::Composition { target, composition };
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.dispatch_or_quit(said));
    }
    let dpi = harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.renderer.scale_dpi());
    let device = |value| super::dpi::to_device(value, dpi);
    let expected = (device(21), device(30), device(10));
    assert_eq!(candidates(editor), expected, "under the caret, and not over it");

    // Another editor of the thread moved it; the next composition moves it back.
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let other = runtime.input.carets.insert(NodeId::from_key("editor"), Rect::new(1, 1, 1, 1));
        ime::set_caret_area(runtime, NodeId::from_key("editor"), Rect::new(1, 1, 1, 1));
        runtime.input.carets.insert(NodeId::from_key("editor"), other.expect("it was said"));
    });
    assert_ne!(candidates(editor), expected);
    harness.send(editor, ime::WM_IME_STARTCOMPOSITION, 0, 0);
    assert_eq!(candidates(editor), expected);
}

/// L6-F75: a clipboard another program held was an empty one, so a paste
/// replaced the selection with nothing.
#[test]
#[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
fn a_paste_from_a_clipboard_that_cannot_be_opened_says_so() {
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    fixture.take();

    let _clipboard = crate::services::clipboard::test_lock();
    let (opened, is_open) = std::sync::mpsc::channel();
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            // Where this session may not open it at all, nor may the paste.
            let _held = crate::ffi::Clipboard::open();
            opened.send(()).expect("the test waits");
            // Ends when the test does, also by panicking.
            is_done.recv().ok();
        });
        is_open.recv().expect("the thread runs");
        {
            let _ctrl = CtrlHeld::press();
            harness.post(top, WM_KEYDOWN, usize::from(b'V'), 0);
        }
        hear(&mut harness, &fixture, "clip:PasteFailed");
        drop(done);
    });
    assert_eq!(fixture.take(), ["keydown:Character('V')", "clip:PasteFailed"]);
}

/// Pumps until `fixture` has recorded `entry`, for five seconds.
fn hear(harness: &mut NativeHarness, fixture: &Fixture, entry: &str) {
    hear_times(harness, fixture, entry, 1);
}

/// [`hear`], until it has recorded it as often as that.
fn hear_times(harness: &mut NativeHarness, fixture: &Fixture, entry: &str, times: usize) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while fixture.entries().iter().filter(|heard| *heard == entry).count() < times {
        assert!(std::time::Instant::now() < until, "no {entry}: {:?}", fixture.entries());
        std::thread::sleep(std::time::Duration::from_millis(5));
        harness.pump();
    }
}

/// The window's thread read the clipboard itself, and stood still for as long
/// as the program that has it, or wrote it, took. The test's own reader: no
/// clipboard is opened.
#[test]
fn a_slow_clipboard_holds_up_no_window_and_pastes_stay_in_order() {
    use std::sync::{Mutex, PoisonError, mpsc};
    use std::time::{Duration, Instant};
    /// What the next read waits for: the clipboard's owner, who thinks.
    static OWNER: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
    /// The test's text once the owner gave it, and else no text at once.
    #[expect(clippy::unnecessary_wraps, reason = "the shape of the clipboard's own reader")]
    fn read() -> Result<Option<String>, rustnative_core::ServiceError> {
        let owner = OWNER.lock().unwrap_or_else(PoisonError::into_inner).take();
        Ok(owner.map(|owner| {
            // Longer than a window may stand still, and not for ever.
            owner.recv_timeout(Duration::from_secs(1)).ok();
            PASTED.to_owned()
        }))
    }
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.input.pastes.read = read);
    fixture.take();
    let press = |harness: &mut NativeHarness| {
        let _ctrl = CtrlHeld::press();
        harness.post(top, WM_KEYDOWN, usize::from(b'V'), 0);
    };

    let (gives, owner) = mpsc::channel();
    *OWNER.lock().unwrap() = Some(owner);
    let started = Instant::now();
    press(&mut harness);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(500), "the window stood still for {took:?}");
    assert_eq!(fixture.take(), ["keydown:Character('V')"], "its text is still to come");
    // Another waits for its turn.
    press(&mut harness);
    std::thread::sleep(Duration::from_millis(50));
    harness.pump();
    assert_eq!(fixture.take(), ["keydown:Character('V')"]);
    gives.send(()).unwrap();
    hear(&mut harness, &fixture, "clip:Paste, no text");
    assert_eq!(fixture.take(), ["clip:Paste, the test's text", "clip:Paste, no text"]);

    // A clipboard nobody holds is told with the key, before what is typed
    // next; this machine may be slow to start a thread.
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.input.pastes.at_once = Duration::from_secs(5);
    });
    press(&mut harness);
    assert_eq!(fixture.take(), ["keydown:Character('V')", "clip:Paste, no text"]);

    // One whose text is there first is not told before the one asked for
    // earlier.
    let (earlier, told) = mpsc::channel();
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.input.pastes.waiting.push_back((None, told));
    });
    press(&mut harness);
    std::thread::sleep(Duration::from_millis(50));
    harness.pump();
    assert_eq!(fixture.take(), ["keydown:Character('V')"]);
    earlier.send(rustnative_core::ClipboardAction::PasteFailed).unwrap();
    harness.post(top, super::input::clipboard::WM_FRAMEWORK_PASTED, 0, 0);
    hear(&mut harness, &fixture, "clip:Paste, no text");
    assert_eq!(fixture.take(), ["clip:PasteFailed", "clip:Paste, no text"]);
}

/// Two at once held up each other: the second found the clipboard open, for as
/// long as the program that wrote the text took to give it to the first, and
/// failed. The test's own reader: no clipboard is opened.
#[test]
fn one_paste_does_not_fail_because_another_is_being_read() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static READING: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    #[expect(clippy::unnecessary_wraps, reason = "the shape of the clipboard's own reader")]
    fn read() -> Result<Option<String>, rustnative_core::ServiceError> {
        MOST.fetch_max(READING.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(200));
        READING.fetch_sub(1, Ordering::SeqCst);
        Ok(None)
    }
    let fixture = Fixture::new();
    let mut application = fixture.application(false);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let top = harness.hwnd(WindowId::PRIMARY);
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.input.pastes.read = read);
    fixture.take();
    for _ in 0..2 {
        let _ctrl = CtrlHeld::press();
        harness.post(top, WM_KEYDOWN, usize::from(b'V'), 0);
    }
    hear_times(&mut harness, &fixture, "clip:Paste, no text", 2);
    assert_eq!(MOST.load(Ordering::SeqCst), 1, "how many read the clipboard at once");
}
