//! Registers the top-level window class, runs the Win32 message loop, and
//! implements the top-level `WNDPROC`.

use rustnative_core::{Event, PanicAction, PanicReport};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetSysColorBrush, HDC, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{
    DTN_DATETIMECHANGE, NM_CLICK, NM_RETURN, NMHDR, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BN_CLICKED, CBN_CLOSEUP, CBN_SELCHANGE, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
    DispatchMessageW, EN_CHANGE, GetMessageW, LBN_SELCHANGE, MSG, PM_NOREMOVE, PeekMessageW,
    RegisterClassW, SIZE_MINIMIZED, SIZE_RESTORED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED,
    WM_DPICHANGED_AFTERPARENT, WM_ENABLE, WM_ENDSESSION, WM_HSCROLL, WM_KEYDOWN, WM_KEYFIRST,
    WM_KEYLAST, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEFIRST, WM_MOUSEHWHEEL, WM_MOUSELAST, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_MOVE, WM_NCCREATE, WM_NOTIFY, WM_PAINT, WM_POINTERDOWN, WM_POINTERUP,
    WM_POINTERUPDATE, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_QUIT, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
};

use super::container::container_proc;
use super::context::{
    answering, busy, in_use, is_framework_root, quiet, root_window, when_free, with_runtime,
    with_runtime_when_free, with_runtime_when_free_for,
};
use super::delivered::Delivered;
use super::input::pointer::{
    LONG_PRESS_TIMER_ID, MOUSE_POINTER_ID, WM_FRAMEWORK_CAPTURE_LOST, WM_POINTERCAPTURECHANGED,
};
use super::input::{
    self, clipboard, focus_next, focused_node, go_in_group, key_code, modifiers, press_button,
    set_hovered, set_pressed, sync_focus,
};
use super::registry::NativeObject;
use super::runtime::Runtime;
use super::user_data::RuntimeSlot;
use super::win32::{best_effort, ignored_by_contract, informational};
use super::{CONTAINER_CLASS_NAME, WINDOW_CLASS_NAME, WM_FRAMEWORK_SCHEDULE, WM_MOUSELEAVE};
use crate::Error;
use crate::error::NativeContext;
use crate::native::util::{
    client_rect, destroy_window, enable_window, is_empty_in_minimized, is_window, kill_timer, post,
    post_quit, window_text,
};

/// Whether the loop should keep going after a message, or stop because
/// `WM_QUIT` was posted.
///
/// `run_message_loop` learns this from `GetMessageW`'s return value, while
/// the test harness (`native::harness`) learns it from `PeekMessageW`
/// returning `WM_QUIT` as an ordinary message — which is exactly why
/// [`handle_message`] reports it rather than deciding for itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopStep {
    /// Keep pumping.
    Continue,
    /// `WM_QUIT` was seen; unwind the loop.
    Quit,
}

pub(crate) fn run_message_loop() -> Result<(), Error> {
    let mut message = MSG::default();

    loop {
        mark_interactive_when_idle();
        // SAFETY: `message` is a valid, exclusively borrowed `MSG` for
        // `GetMessageW` to write into; a null `hWnd` filter is the
        // documented way to retrieve messages for every window owned by
        // this thread. A `-1` return (checked below) is the documented
        // failure signal; `0` (also checked below) signals `WM_QUIT`.
        let result = unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) };

        if result == -1 {
            return Err(Error::windows_api("GetMessageW"));
        }

        if result == 0 {
            break;
        }

        if handle_message(&message)? == LoopStep::Quit {
            break;
        }
    }

    Ok(())
}

/// Marks the startup model's "interactive" the first time the queue is
/// empty after the first window painted — the application has nothing left
/// to do and will answer the next input at once. In a scripted startup
/// (`perf::ends_when_interactive`) it then quits.
fn mark_interactive_when_idle() {
    use rustnative_core::perf::{self, StartupPhase};
    if perf::reached(StartupPhase::Interactive) || !perf::reached(StartupPhase::FirstContent) {
        return;
    }
    let mut peeked = MSG::default();
    // SAFETY: `peeked` is writable; `PM_NOREMOVE` leaves the queue as it
    // was.
    let pending =
        unsafe { PeekMessageW(&raw mut peeked, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) } != 0;
    if !pending && perf::mark(StartupPhase::Interactive) && perf::ends_when_interactive() {
        post_quit(0);
    }
}

/// Everything the message loop does with one message: framework-level
/// pre-processing, native dispatch, and the post-dispatch focus
/// reconciliation.
///
/// This is a function rather than the body of `run_message_loop` so that
/// the native integration harness pumps messages through the *same* code
/// the application does. A harness with its own parallel dispatch would
/// test itself rather than the backend — which is the trap the standards
/// audit's P1.17 finding warns about ("rather than pretending compile-time
/// tests cover native behavior").
pub(crate) fn handle_message(message: &MSG) -> Result<LoopStep, Error> {
    in_use(message.hwnd, || handle_in_use(message))
}

fn handle_in_use(message: &MSG) -> Result<LoopStep, Error> {
    if message.message == WM_QUIT {
        return Ok(LoopStep::Quit);
    }

    // The number is anyone's (`WM_APP + 1`): it is the framework's only at a
    // window of its own.
    let schedule = message.message == WM_FRAMEWORK_SCHEDULE && is_framework_root(message.hwnd);
    if schedule && busy() {
        // A host's loop (`ExternalLoop`) calling in from inside a component
        // callback, which holds the state: `with_runtime` would drop the
        // pump, and with it a resume for good. Run it once that callback is
        // done, as the window procedure does (S5).
        let resumed = message.wParam == super::SCHEDULE_RESUME;
        with_runtime_when_free("pump_tasks", message.hwnd, move |runtime| {
            let pumped = if resumed { runtime.resume() } else { runtime.pump_tasks() };
            if let Err(error) = pumped {
                runtime.error = Some(error);
                super::embed::request_quit(1);
            }
        });
        return Ok(LoopStep::Continue);
    }

    if schedule {
        // The only thing that ever posts this custom message is the waker
        // `create_window_once` installs, targeting that same window's own
        // top-level hwnd — so this resolves the handle directly rather than
        // walking to an ancestor. The state is free here (above), so a
        // `None` result means the window has since been destroyed and the
        // wake is moot.
        // Inside the guard like any callback: a task's result re-renders
        // components, and the panic policy applies to a panic there too.
        guarded(
            "pump_tasks",
            message.hwnd,
            || None,
            || {
                answering(|| {
                    if message.wParam == super::SCHEDULE_RESUME {
                        with_runtime(message.hwnd, Runtime::resume)
                    } else {
                        with_runtime(message.hwnd, Runtime::pump_tasks)
                    }
                })
            },
        )
        .transpose()?;
        return Ok(LoopStep::Continue);
    }

    // Win32 addresses each message to whichever window it concerns —
    // frequently a native control or a nested container, not the top-level
    // window that owns the `Runtime`. Resolve the root once and reuse it
    // for both the pre-dispatch pass and the focus sync after dispatch.
    let root = root_window(message.hwnd);
    // A message whose pre-processing panicked is not dispatched as well.
    let flow = guarded(
        "pre_dispatch",
        root,
        || Some(MessageFlow::Consumed),
        || {
            answering(|| {
                with_runtime(root, |runtime| {
                    let flow = pre_dispatch(runtime, message);
                    // A component that heard of it has let the row go.
                    if is_for_nobody(runtime, message) { MessageFlow::Consumed } else { flow }
                })
            })
        },
    )
    .unwrap_or(MessageFlow::Dispatch);
    if flow == MessageFlow::Consumed {
        return Ok(LoopStep::Continue);
    }

    // SAFETY: `message` points at a `MSG` the caller just obtained from
    // `GetMessageW`/`PeekMessageW`; both calls only read it for the
    // duration of this statement.
    //
    // `TranslateMessage` reports whether the message *was* translated
    // (into a `WM_CHAR`), not whether it succeeded, and `DispatchMessageW`
    // returns the target `WNDPROC`'s own `LRESULT` — neither is a status
    // code this loop can act on.
    unsafe {
        ignored_by_contract(TranslateMessage(message));
        informational(DispatchMessageW(message));
    }

    // Native focus can have moved during dispatch (a click on a control, a
    // `SetFocus` from application code) without the framework hearing about
    // it, so reconcile after every message rather than only after the ones
    // that obviously change focus.
    guarded("sync_focus", root, || None, || answering(|| with_runtime(root, sync_focus)));
    Ok(LoopStep::Continue)
}

/// [`handle_message`] for a host-owned loop (`native::embed`): handles a
/// message for one of the framework's windows and returns `true`, or
/// returns `false` for a message that is the host's.
pub(crate) fn handle_for_host(message: &MSG) -> Result<bool, Error> {
    if super::context::runtime_ref(root_window(message.hwnd)).is_none() {
        return Ok(false);
    }
    handle_message(message)?;
    Ok(true)
}

/// Whether a message this loop pre-processed still needs Win32's ordinary
/// `TranslateMessage`/`DispatchMessageW` treatment afterwards.
///
/// A few messages are fully consumed before dispatch — Tab is turned into
/// focus traversal rather than reaching a control, and a wheel event over a
/// scrollable container becomes a viewport transform — and forwarding those
/// on would let the native control act on them a second time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageFlow {
    /// Hand the message to Win32 as usual.
    Dispatch,
    /// The pre-dispatch step fully handled it; skip native dispatch.
    Consumed,
}

/// Whether `message` is a press or a key for a row of a list that is gone and
/// whose windows are no other's yet (`rendering::pool`). It is dropped, as
/// where the window is destroyed: the control would take the keyboard.
fn is_for_nobody(runtime: &Runtime, message: &MSG) -> bool {
    let is_input = matches!(
        message.message,
        WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | BM_CLICK
    );
    is_input && runtime.renderer.rests(message.hwnd)
}

/// Framework-level handling that must happen *before* Win32 dispatches a
/// message to the target window's own procedure.
///
/// This exists as a separate pass, rather than as more arms inside
/// `window_proc`, because everything here concerns messages Win32 delivers
/// to a **child** window — a native control or a container — whose window
/// procedure is either the system's own (for `STATIC`/`BUTTON`/`EDIT`) or
/// `container_proc`. Neither can see the owning `Runtime` at the moment the
/// message arrives; the loop can, because it has just resolved the root.
fn pre_dispatch(runtime: &mut Runtime, message: &MSG) -> MessageFlow {
    if is_for_nobody(runtime, message) {
        return MessageFlow::Consumed;
    }
    let is_key =
        matches!(message.message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_CHAR);
    if is_key && !super::uia::reachable(runtime.window).enabled {
        // An accessibility client left the keyboard behind an open dialog,
        // which gets it back, and with it the next key.
        sync_focus(runtime);
        return MessageFlow::Consumed;
    }
    match message.message {
        WM_MOUSEMOVE => {
            let under = input::pointer::window_under(runtime, message);
            let hovered = runtime.renderer.registry.id_for_hwnd(under);
            set_hovered(runtime, hovered);
            if hovered.is_some() && under == message.hwnd {
                track_mouse_leave(message.hwnd);
            }
        }
        // While the root has the mouse, its next move says what it is over.
        WM_MOUSELEAVE if !input::pointer::has_capture(runtime) => {
            set_hovered(runtime, None);
        }
        WM_LBUTTONDOWN => {
            let pressed = runtime.renderer.registry.id_for_hwnd(message.hwnd);
            set_pressed(runtime, pressed);
        }
        WM_LBUTTONUP => set_pressed(runtime, None),
        _ => {}
    }

    match message.message {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
        | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK
        | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            input::pointer::mouse_message(runtime, message);
        }
        WM_MOUSELEAVE => input::pointer::mouse_left(runtime),
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
            input::pointer::pointer_message(runtime, message);
        }
        WM_POINTERCAPTURECHANGED => input::pointer::pointer_capture_changed(runtime, message),
        _ => {}
    }

    let taken = if is_key { input::opened::takes(runtime, message) } else { None };
    let flow = taken.unwrap_or_else(|| match message.message {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => wheel(runtime, message),
        WM_KEYDOWN | WM_SYSKEYDOWN => key_down(runtime, message),
        WM_KEYUP | WM_SYSKEYUP => {
            key_up(runtime, message);
            MessageFlow::Dispatch
        }
        WM_CHAR => {
            character(runtime, message);
            MessageFlow::Dispatch
        }
        _ => MessageFlow::Dispatch,
    });
    if flow == MessageFlow::Dispatch && input::read_only::refuses(runtime, message) {
        return MessageFlow::Consumed;
    }
    flow
}

/// Asks Win32 to send one `WM_MOUSELEAVE` when the pointer next leaves
/// `hwnd`, which is the only way to learn that a control stopped being
/// hovered — there is no "mouse exited" message otherwise.
pub(crate) fn track_mouse_leave(hwnd: HWND) {
    // `TRACKMOUSEEVENT` is a small, fixed-layout Win32 struct; its size
    // can never approach `u32::MAX`, so this cannot actually truncate.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`TRACKMOUSEEVENT` is a small fixed-size struct"
    )]
    let cb_size = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
    let mut tracking =
        TRACKMOUSEEVENT { cbSize: cb_size, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    // SAFETY: `tracking` is a fully initialized, exclusively borrowed
    // `TRACKMOUSEEVENT`; `hwndTrack` is a live window, which Win32 says the
    // mouse is over.
    let tracked = unsafe { TrackMouseEvent(&raw mut tracking) } != 0;
    // Best effort: without the leave notification the control simply keeps
    // its hover styling until the pointer enters a different tracked
    // control, which is a cosmetic degradation, not an incorrect UI.
    best_effort(tracked, "TrackMouseEvent(TME_LEAVE)", "hover styling is cosmetic");
}

/// Delivers a wheel event to the innermost wheel-interested node under the
/// pointer, or — if a scrollable container is nearer, or no node asked —
/// scrolls that container, as before Milestone 25.
fn wheel(runtime: &mut Runtime, message: &MSG) -> MessageFlow {
    // The wheel message carries the pointer's screen position, and Windows
    // has already decided it belongs to this window; the only question left
    // is which of this window's own descendants is under that point. Asking
    // `WindowFromPoint` instead would answer with whatever window is topmost
    // on the desktop there, which is not this window's business.
    let hovered = input::pointer::deepest_child_at(
        runtime.window,
        input::pointer::wheel_screen_point(message),
    );
    if input::pointer::wheel(runtime, message, hovered) {
        // The component owns this wheel; the native control must not also
        // act on it.
        return MessageFlow::Consumed;
    }
    if message.message == WM_MOUSEHWHEEL {
        // Containers scroll vertically only; a horizontal wheel no node
        // asked for is left to the native control under the pointer.
        return MessageFlow::Dispatch;
    }
    let Some(id) = runtime.renderer.scrollable_ancestor(hovered) else {
        return MessageFlow::Dispatch;
    };

    // The high word of `wParam` carries the wheel delta as a signed 16-bit
    // value (`WHEEL_DELTA` units) per `WM_MOUSEWHEEL`'s documented layout;
    // reinterpreting that exact `u16` as `i16` is the intentional,
    // documented bit pattern this message defines, not a truncating or
    // wrapping value change.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "the high word is the signed wheel delta, reinterpreted as `GET_WHEEL_DELTA_WPARAM` does"
    )]
    let delta = super::util::hiword(message.wParam) as i16;
    let by = -f64::from(delta) / 3.0;
    if let Some((_, by)) = runtime.input.pointer.wheel.add(0.0, by) {
        runtime.renderer.scroll_container(id, 0, by.clamp(-120, 120));
    }
    // Scrolling past the edge of a virtual list's realized items is the
    // one thing a scroll *does* reach a component for.
    super::virtual_list::after_render(runtime);
    // A scroll is a viewport transform this framework owns; letting the
    // native control also act on the same wheel event would double-scroll.
    MessageFlow::Consumed
}

/// Turns a key press into either framework focus traversal (Tab) or a
/// `KeyDown` event for the focused component.
fn key_down(runtime: &mut Runtime, message: &MSG) -> MessageFlow {
    // `wParam` for `WM_KEYDOWN` documents its virtual-key code as fitting
    // in the low byte; the truncation this cast could in principle perform
    // never actually happens for any value Win32 delivers here.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a virtual-key code fits the low byte of `wParam`"
    )]
    let key = key_code(message.wParam as u32);
    if key == rustnative_core::KeyCode::Tab {
        focus_next(runtime, modifiers().shift);
        // Scrolls to where the focus went, if it went anywhere.
        sync_focus(runtime);
        // Tab is framework-level focus traversal; forwarding it would let
        // Win32's own dialog-manager-style handling move focus a second
        // time.
        return MessageFlow::Consumed;
    }
    let held = modifiers();
    let target = focused_node(runtime);
    // What it submits holds the number that was typed.
    let submitted = target.filter(|_| key == rustnative_core::KeyCode::Enter);
    if submitted.is_some_and(|field| !typing_done(runtime, field)) {
        return MessageFlow::Consumed;
    }
    // A command's shortcut wins over the focused control's own handling of
    // the key, as an accelerator does.
    // Bit 30 of `lParam`: the key was down before this message.
    let repeated = message.lParam & (1 << 30) != 0;
    match super::commands::shortcut(runtime, key, held, target, repeated) {
        Ok(true) => return MessageFlow::Consumed,
        Ok(false) => {}
        Err(error) => {
            runtime.error = Some(error);
            super::embed::request_quit(1);
            return MessageFlow::Consumed;
        }
    }
    if runtime.dispatch_or_quit(Event::KeyDown { target, key, modifiers: held, repeated }) {
        clipboard::shortcut(runtime, key, held);
        if target.is_some_and(|from| go_in_group(runtime, from, key, held)) {
            return MessageFlow::Consumed;
        }
        // Once for each press, as on every host.
        if !repeated && target.is_some_and(|button| press_button(runtime, button, key, held)) {
            return MessageFlow::Consumed;
        }
        // The system's link is clicked again by every repeat.
        let acts = matches!(key, rustnative_core::KeyCode::Enter | rustnative_core::KeyCode::Space);
        if repeated && acts && target.is_some_and(|link| is_link(runtime, link)) {
            return MessageFlow::Consumed;
        }
    }
    MessageFlow::Dispatch
}

/// Whether `node` is a link.
fn is_link(runtime: &Runtime, node: rustnative_core::NodeId) -> bool {
    let node = runtime.renderer.snapshot.get(node);
    node.is_some_and(|node| matches!(node.control, Some(rustnative_core::Control::Link { .. })))
}

/// Delivers a key release to the focused component.
fn key_up(runtime: &mut Runtime, message: &MSG) {
    // As in `key_down`: the virtual-key code occupies the low byte.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a virtual-key code fits the low byte of `wParam`"
    )]
    let key = key_code(message.wParam as u32);
    if key == rustnative_core::KeyCode::Tab {
        // Its press moved the focus and was told to nobody: the node that
        // has the focus now would hear a release without a press.
        return;
    }
    let target = focused_node(runtime);
    runtime.dispatch_or_quit(Event::KeyUp { target, key, modifiers: modifiers() });
}

/// Delivers committed text to the focused component, for every focus target
/// except a native `EDIT`, which produces its own `EN_CHANGE` notification
/// and would otherwise report the same keystroke twice.
fn character(runtime: &mut Runtime, message: &MSG) {
    let target = focused_node(runtime);
    // Half a surrogate pair belongs to the target it was typed into.
    let high = runtime.input.high_surrogate.take().filter(|(owner, _)| *owner == target);
    let native_text_input = target
        .and_then(|id| runtime.renderer.registry.get(id))
        .is_some_and(|object| matches!(object, NativeObject::TextInput(_)));
    if native_text_input {
        return;
    }
    // `wParam` for `WM_CHAR` is one UTF-16 code unit in the low word.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`WM_CHAR` carries one UTF-16 code unit in the low word"
    )]
    let unit = message.wParam as u16;
    // A character outside the Basic Multilingual Plane (an emoji, CJK
    // Extension B) arrives as two `WM_CHAR`s, one per surrogate (L6-F22).
    let character = match unit {
        0xD800..=0xDBFF => {
            runtime.input.high_surrogate = Some((target, unit));
            return;
        }
        0xDC00..=0xDFFF => high.and_then(|(_, high)| char::decode_utf16([high, unit]).next()?.ok()),
        _ => char::from_u32(u32::from(unit)),
    };
    let Some(character) = character else {
        return;
    };
    if character.is_control() {
        return;
    }
    runtime.dispatch_or_quit(Event::TextInput { target, text: character.to_string() });
}

pub(crate) fn register_window_classes(instance: HINSTANCE) -> Result<(), Error> {
    let top_level = register_window_class(instance, WINDOW_CLASS_NAME, window_proc)?;
    super::user_data::set_top_level_class_atom(top_level);
    register_window_class(instance, CONTAINER_CLASS_NAME, container_proc)?;
    register_window_class(
        instance,
        super::graphics::canvas::CANVAS_CLASS_NAME,
        super::graphics::canvas::canvas_proc,
    )?;
    register_window_class(
        instance,
        super::graphics::surface::SURFACE_CLASS_NAME,
        super::graphics::surface::surface_proc,
    )?;
    register_window_class(instance, super::ear::EAR_CLASS_NAME, super::ear::ear_proc).map(|_| ())
}

/// Registers one class, returning its atom — also when an earlier call in
/// this process already registered it.
fn register_window_class(
    instance: HINSTANCE,
    class_name: &str,
    window_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> Result<u16, Error> {
    const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
    let class_name = super::util::wide(class_name);

    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        // SAFETY: `COLOR_WINDOW` is a documented standard system-color
        // index; `GetSysColorBrush` takes no pointer arguments and
        // returns a static system brush that must not be deleted.
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };

    // SAFETY: `class` is a fully initialized `WNDCLASSW`, exclusively
    // borrowed for the duration of this call; `class_name` (borrowed by
    // `class.lpszClassName`) is a NUL-terminated wide buffer that
    // outlives this call.
    let atom = unsafe { RegisterClassW(&raw const class) };
    if atom != 0 {
        return Ok(atom);
    }
    let error = Error::windows_api("RegisterClassW");
    if !matches!(error, Error::WindowsApi { code: ERROR_CLASS_ALREADY_EXISTS, .. }) {
        return Err(error);
    }

    // Already registered (an earlier `run_application`, or a test harness,
    // in this process): `GetClassInfoExW` returns the existing class's atom.
    // `WNDCLASSEXW` is a fixed-size Win32 struct, far below `u32::MAX`.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`WNDCLASSEXW` is a fixed-size struct far below `u32::MAX`"
    )]
    let mut existing = windows_sys::Win32::UI::WindowsAndMessaging::WNDCLASSEXW {
        cbSize: std::mem::size_of::<windows_sys::Win32::UI::WindowsAndMessaging::WNDCLASSEXW>()
            as u32,
        ..Default::default()
    };
    // SAFETY: `class_name` is the NUL-terminated name registered above;
    // `existing` is a valid, exclusively borrowed `WNDCLASSEXW` with
    // `cbSize` set as the call requires.
    let found = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassInfoExW(
            instance,
            class_name.as_ptr(),
            &raw mut existing,
        )
    };
    // The documented return value of `GetClassInfoExW` on success *is* the
    // class atom (typed `BOOL` in the header), so it fits a `u16`.
    u16::try_from(found)
        .ok()
        .filter(|atom| *atom != 0)
        .ok_or_else(|| Error::windows_api_in("GetClassInfoExW", NativeContext::none()))
}

/// The one entry every host callback into this backend runs its body
/// through: window and subclass procedures, the UI Automation and
/// drag-and-drop COM methods ([`guarded_com`]), and the loop's own task
/// pump. A panic must not unwind across an `extern "system"` frame (it
/// aborts the process), and the application's [`PanicPolicy`] decides
/// what happens instead, whichever way the input arrived — a mouse, a
/// keyboard, a screen reader or a drop (L6-F12, L6-F13, L6-F24).
///
/// `hwnd` is any window of the application's; the panic is applied to its
/// top-level window's `Runtime`. Whether the policy contains a panic is
/// read before `f` runs (`rustnative_core::panic::guarded`), so crash
/// capture writes one record, bounded and marked contained when it is
/// (L3-F6). After a panic the host gets `fallback()`: `DefWindowProcW` for
/// a window procedure, an error for a COM method.
///
/// The `crates/rustnative-conformance/tests/ffi_entries.rs` source test
/// holds every callback to starting with this.
///
/// [`PanicPolicy`]: rustnative_core::PanicPolicy
pub(crate) fn guarded<R>(
    entry: &'static str,
    hwnd: HWND,
    fallback: impl FnOnce() -> R,
    f: impl FnOnce() -> R,
) -> R {
    // A callback nested in another (a modal loop, a sent message) inherits
    // the outer one's decision: asking the application again would borrow
    // it while the outer callback may hold it.
    let contains =
        rustnative_core::panic::entry_contains().unwrap_or_else(|| Runtime::contains_panics(hwnd));
    match rustnative_core::panic::guarded(entry, contains, f) {
        Ok(result) => result,
        Err(panicked) => {
            // Resolved again: `WM_NCCREATE` may have published the
            // runtime during `f`.
            poison_runtime_and_quit(hwnd, panicked.message);
            fallback()
        }
    }
}

/// [`guarded`] for a window procedure: `f` answers the message, or after a
/// panic Windows' own default does.
pub(crate) fn guarded_proc(
    entry: &'static str,
    delivered: &Delivered,
    f: impl FnOnce(&Delivered) -> LRESULT,
) -> LRESULT {
    let (hwnd, ..) = delivered.parts();
    guarded(entry, hwnd, || delivered.by_default(), || f(delivered))
}

/// The first reconciliation of a run or guest loop, as the one entry it
/// is: under the panic guard, with `contains` decided by
/// [`start_contains`] (no window exists yet to ask), so a panic in a
/// callback nested in it — a window's creation sends it messages — follows
/// the application's policy like any other. Refused when started from
/// inside one of this backend's own callbacks.
pub(crate) fn start(contains: bool, registry: &super::runtime::OwnedRegistry) -> Result<(), Error> {
    rustnative_core::panic::guarded("start", contains, || {
        registry.with(super::runtime::WindowRegistry::sync).ok_or(Error::Reentered)?
    })
    .unwrap_or_else(|panicked| Err(failure(panicked)))
}

/// The failure of a run that `panicked` ended with no window of its own to
/// name: before the first one, or after the last.
pub(crate) fn failure(panicked: rustnative_core::panic::Panicked) -> Error {
    Error::ComponentPanicked { message: panicked.message, context: NativeContext::none() }
}

/// Whether `application`'s panic policy contains a panic in its primary
/// window — asked before a run's registry borrows it.
pub(crate) fn start_contains(application: &rustnative_core::Application) -> bool {
    let report = PanicReport { message: String::new(), window: rustnative_core::WindowId::PRIMARY };
    application.handle_component_panic(&report) != PanicAction::Terminate
}

/// [`guarded`] for a COM method of an object that addresses its window by
/// handle: a panic answers `E_FAIL`.
pub(crate) fn guarded_com<T>(
    entry: &'static str,
    window: usize,
    f: impl FnOnce() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    guarded(
        entry,
        window as HWND,
        || Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)),
        || answering(f),
    )
}

/// [`guarded`]'s tail: records the caught panic and applies the
/// application's configured [`PanicPolicy`] to `hwnd`'s top-level window.
///
/// A panic with no resolvable `Runtime` (a callback that panicked before
/// `WM_NCCREATE` published one) has no application to consult and nowhere
/// to record the error, so it always quits: continuing would mean running
/// on after a panic nobody can observe.
///
/// A callback nested inside one that holds the runtime has its panic
/// applied once that one is done, never by reaching the runtime under it.
/// The policy is decided, the development error shown, and the decision
/// carried out in three steps, so the error box (a modal loop) runs with
/// nothing borrowed.
///
/// [`PanicPolicy`]: rustnative_core::PanicPolicy
pub(crate) fn poison_runtime_and_quit(hwnd: HWND, message: String) {
    if busy() {
        when_free("panic", hwnd, move || poison_runtime_and_quit(hwnd, message));
        return;
    }
    // Work postponed before the panic waits until the policy is decided and
    // applied, and is dropped when the run ends: under the framework's own
    // loop nothing reaches the application after a fatal panic.
    super::context::holding_postponed(|| apply_panic_policy(hwnd, message));
}

fn apply_panic_policy(hwnd: HWND, message: String) {
    let root = root_window(hwnd);
    let decided = with_runtime(root, |runtime| {
        let report = PanicReport { message: message.clone(), window: runtime.window_id };
        let action = runtime.with_application(|application| {
            // A close that closes nothing (the primary window) cannot bound
            // the damage: it ends the run instead.
            match application.handle_component_panic(&report) {
                PanicAction::CloseWindow(target) if !application.close_window(target) => {
                    PanicAction::Terminate
                }
                action => action,
            }
        });
        (action, runtime.window)
    });
    let Some((action, window)) = decided else {
        discard_if_ending();
        quit_message_loop();
        return;
    };

    // A development run shows where it happened — in the `.rsx` file when
    // the panicking code was lowered from markup — before the policy acts
    // (`rustnative_core::dev`, `PLAN.md` Milestone 43).
    if let Some(site) = rustnative_core::dev::take_panic() {
        show_dev_error(window, &site.to_string());
    }
    match action {
        PanicAction::Terminate => {
            // The host is put back before the loop unwinds: whatever the
            // panicking component held (a capture, a clipped cursor, an
            // open composition) is released now, not when the process ends.
            super::teardown::restore(&super::teardown::policy());
            // Recorded unless the window went during the error box; the
            // run ends either way.
            with_runtime(root, |runtime| {
                let context = NativeContext::none()
                    .with_window(runtime.window_id)
                    .with_handle(runtime.window as usize);
                runtime.error = Some(Error::ComponentPanicked { message, context });
            });
            discard_if_ending();
            quit_message_loop();
        }
        PanicAction::CloseWindow(_) => {
            // Deliberately routed through the same deferred path a normal
            // close uses (`Application::close_window`, picked up by
            // `WindowRegistry::sync`) rather than destroying the window
            // here: the callback that panicked may itself be inside a
            // dispatch of that window.
            //
            // The error is not recorded: under this policy the panic is
            // handled, not fatal. A panic unwinds past the window sync at
            // the tail of `Runtime::dispatch`, so the close request just
            // queued would otherwise sit unapplied forever; the sync asked
            // for here (run once nothing is borrowed) turns it into a posted
            // `WM_CLOSE`, and a failure to do so ends the run.
            with_runtime(root, |runtime| runtime.request_window_sync());
        }
        // `PanicAction::Continue`, and any action a future version of
        // `rustnative-core` adds that this backend has not caught up with.
        // Continuing is the right default for an unrecognized action: the
        // panic was already caught before it could unwind across the FFI
        // boundary, which is the part that had to happen. A render the
        // panic interrupted is rebuilt whole by the next one
        // (`Renderer::start_over`, L6-F23).
        _ => {}
    }
}

/// After a fatal panic: drops the queued work when the run really ends,
/// which is when the framework owns the loop. Under a host's loop the end
/// is only recorded (`ExternalLoop::finished`) and the host decides when to
/// stop, so its windows keep the work queued for them until then.
fn discard_if_ending() {
    if !super::embed::host_owns_loop() {
        super::context::discard_postponed();
    }
}

/// `WM_DPICHANGED`: the window moved to a monitor of another DPI (or the
/// DPI changed under it). It takes the size Windows suggests, and every
/// surface is told its new scale — the surface hand-off contract
/// (`docs/interop/surface-handoff.md`).
fn dpi_changed(hwnd: HWND, suggested: Option<RECT>) {
    if let Some(rect) = suggested {
        // SAFETY: `hwnd` is this procedure's live window; no pointers.
        // Called with nothing borrowed: the move sends `WM_SIZE`.
        let moved = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        } != 0;
        best_effort(moved, "SetWindowPos(WM_DPICHANGED)", "the window keeps its old size");
    } else if let Some(client) = client_rect(hwnd) {
        // As many pixels as before unless the host gave it others, which is
        // another size to lay out for and to tell.
        let size = (client.right & 0xFFFF) | (client.bottom << 16);
        // Sent with nothing borrowed.
        let restored = SIZE_RESTORED as usize;
        super::rendering::native_controls::send(hwnd, WM_SIZE, restored, size as isize);
    }
    with_runtime(hwnd, |runtime| {
        runtime.renderer.collect_surface_changes();
        runtime.report_surface_changes();
    });
}

/// Asks the message loop to exit through its ordinary path.
fn quit_message_loop() {
    super::embed::request_quit(1);
}

/// The development error overlay: the panic and its source position, in a
/// window owned by the application's.
fn show_dev_error(owner: HWND, text: &str) {
    let text = format!("A component panicked.\n\n{text}");
    let _over = super::modal::Over::system(owner);
    informational(super::util::error_box(owner, &text, "RustNative — development error"));
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    guarded_proc(
        "window_proc",
        // SAFETY: this procedure's own arguments, dropped before it returns.
        &unsafe { Delivered::new(hwnd, message, wparam, lparam) },
        |delivered| answering(|| window_proc_impl(delivered)),
    )
}

#[allow(
    clippy::too_many_lines,
    reason = "the window procedure is one dispatch table: an arm per message, each delegating"
)]
fn window_proc_impl(delivered: &Delivered) -> LRESULT {
    let (hwnd, message, wparam, lparam) = delivered.parts();
    // Every arm below that declines to handle a message falls back to this.
    let default = || delivered.by_default();

    // Every arm reaches the runtime through `native::context`'s one entry.
    // A message *sent* while another callback holds the runtime (a write
    // the renderer is making, a `SendMessageW` from a component) is nested
    // inside it: what it reports is postponed until that callback is done
    // (`with_runtime_when_free`). Only a control's notification about the
    // framework's own write is dropped (`native::context::quietly`).
    match message {
        // A framework window's first paint is the startup model's "first
        // content" (`rustnative_core::perf`, `PLAN.md` Milestone 42).
        WM_PAINT => {
            rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::FirstContent);
            default()
        }
        // The window moved to a monitor of another DPI (or the DPI changed
        // under it): take the size Windows suggests, and tell every
        // surface its new scale — the surface hand-off contract
        // (`docs/interop/surface-handoff.md`).
        WM_DPICHANGED => {
            let suggested = lparam as *const RECT;
            // SAFETY: for `WM_DPICHANGED`, a non-null `lParam` points at the
            // suggested window rectangle, valid for this message; it is
            // copied before anything is postponed.
            let suggested = (!suggested.is_null()).then(|| unsafe { *suggested });
            when_free("WM_DPICHANGED", hwnd, move || dpi_changed(hwnd, suggested));
            0
        }
        // The same for a root in a host's window, once the host was told.
        WM_DPICHANGED_AFTERPARENT => {
            when_free("WM_DPICHANGED_AFTERPARENT", hwnd, move || dpi_changed(hwnd, None));
            0
        }
        // The one place that hears of every dialog, whoever opened it and
        // whichever loop runs: one of ours, a message box, the system's
        // pickers and its questions all disable the window they belong to,
        // and enable it again, also where they failed to open.
        WM_ENABLE => {
            let enabled = wparam != 0;
            if enabled && !super::modal::may_be_enabled(hwnd) {
                enable_window(hwnd, false);
                return 0;
            }
            input::window_enabled(hwnd, enabled);
            default()
        }
        super::modal::WM_FRAMEWORK_DIALOG_GONE => {
            super::modal::settle(hwnd);
            0
        }
        WM_ACTIVATE => {
            if u32::from(super::util::loword(wparam)) == WA_INACTIVE {
                input::window_deactivated(hwnd);
            }
            default()
        }
        WM_SETFOCUS => {
            input::window_focused(hwnd);
            default()
        }
        // Under this backend's own loop the wake is handled before dispatch
        // (`handle_message`); under a host's loop (`ExternalLoop`,
        // `EmbeddedRoot`) it arrives here.
        WM_FRAMEWORK_SCHEDULE => {
            let resumed = wparam == super::SCHEDULE_RESUME;
            with_runtime_when_free("pump_tasks", hwnd, move |runtime| {
                let pumped = if resumed { runtime.resume() } else { runtime.pump_tasks() };
                if let Err(error) = pumped {
                    runtime.error = Some(error);
                    super::embed::request_quit(1);
                }
            });
            0
        }
        WM_NCCREATE => {
            let create = lparam as *const CREATESTRUCTW;
            if create.is_null() {
                return 0;
            }

            // SAFETY: `create` was just checked non-null and, for a
            // window created through `create_window_once`, points at a
            // `CREATESTRUCTW` whose `lpCreateParams` Win32 forwards
            // unchanged from the `lpParam` given to `CreateWindowExW` —
            // here, `runtime_ptr.cast()`, a pointer into the
            // `Box<Runtime>` owned by `WindowRegistry::runtimes` for as
            // long as this window exists (see `WindowRegistry`'s type
            // doc comment: a `Runtime` outlives its own `WM_DESTROY`
            // and is only ever dropped after `run_application`'s
            // message loop returns).
            let runtime_ptr = unsafe { (*create).lpCreateParams }.cast::<Runtime>();
            // SAFETY: `hwnd` was just created by Win32 and is being
            // delivered its first message (`WM_NCCREATE` is always
            // first); storing this pointer here is exactly what
            // establishes the invariant every `native::context`
            // resolution in this crate relies on.
            unsafe {
                RuntimeSlot::set(hwnd, runtime_ptr);
            }
            // It is Windows' own handling that keeps the title.
            default()
        }
        WM_COMMAND => {
            let notification_code = u32::from(super::util::hiword(wparam));
            let control = lparam as HWND;
            if control.is_null() {
                // A native menu command: no control window is associated
                // with it (`lParam` is 0), unlike a control notification,
                // and its notification code is 0.
                if notification_code == 0 {
                    let command = super::util::loword(wparam);
                    with_runtime_when_free("menu_command", hwnd, move |runtime| {
                        menu_command(runtime, command);
                    });
                }
            } else if let Some(told) = Told::by_command(notification_code) {
                // Read when it runs: postponed, the control has its state of
                // then (L6-F21). A manual check box's click is the one
                // exception: what it means is the opposite of what the box
                // showed when it was clicked, which a render in between could
                // change, so that is read now.
                let shown_checked = notification_code == BN_CLICKED
                    && super::rendering::native_controls::is_checked(control);
                control_tells("control", hwnd, control, told, move |runtime, id| {
                    control_notification(runtime, id, notification_code, control, shown_checked);
                });
            }
            0
        }
        super::single_instance::WM_FRAMEWORK_DEEP_LINK
        | super::memory_watch::WM_FRAMEWORK_LOW_MEMORY
        | WM_QUERYENDSESSION
        | WM_ENDSESSION
        | WM_POWERBROADCAST => session_message(hwnd, message, wparam),
        super::surfaces::WM_FRAMEWORK_TRAY => {
            // Version 4 callbacks: the event is the low word of `lParam`.
            #[allow(
                clippy::cast_sign_loss,
                reason = "the low word is read as the bits Windows packed"
            )]
            let event = u32::from(super::util::loword(lparam as usize));
            when_free("tray", hwnd, move || super::surfaces::tray_callback(hwnd, event));
            0
        }
        WM_NOTIFY => {
            // SAFETY: `WM_NOTIFY`'s `lParam` is a pointer to an `NMHDR`
            // (the header every notification structure starts with), valid
            // for the duration of this sent message.
            let header = unsafe { &*(lparam as *const NMHDR) };
            let (code, from) = (header.code, header.hwndFrom);
            if code == TCN_SELCHANGE {
                control_tells("tab", hwnd, from, Told::Chosen, move |runtime, id| {
                    tab_selected(runtime, id, from);
                });
            } else if code == DTN_DATETIMECHANGE {
                control_tells("date", hwnd, from, Told::Written, move |runtime, id| {
                    if let Some(date) = super::rendering::native_controls::date(from) {
                        control_changed(runtime, id, Event::DateChanged { target: id, date });
                    }
                });
            } else if matches!(code, NM_CLICK | NM_RETURN) {
                control_tells("notify", hwnd, from, Told::Chosen, |runtime, id| {
                    runtime.dispatch_or_quit(Event::Click { target: id });
                });
            }
            default()
        }
        WM_HSCROLL => {
            // A trackbar moved (a scroll bar sends no control handle).
            let control = lparam as HWND;
            control_tells("slider", hwnd, control, Told::Chosen, move |runtime, id| {
                let value = super::rendering::native_controls::slider_value(control);
                control_changed(runtime, id, Event::ValueChanged { target: id, value });
            });
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            let answer = with_runtime(hwnd, |runtime| control_color(runtime, wparam, lparam));
            if answer.is_none() && busy() {
                // Painted while the runtime is held (a write repainting at
                // once): in the default colors for now, and again in the
                // control's own once the holder is done.
                let control = lparam as HWND;
                when_free("WM_CTLCOLOR", hwnd, move || {
                    // A control that is gone by then has nothing to repaint.
                    ignored_by_contract(super::util::invalidate(control, true));
                });
            }
            answer.flatten().unwrap_or_else(default)
        }
        WM_SIZE => {
            with_runtime_when_free("WM_SIZE", hwnd, move |runtime| {
                let window = runtime.window_id;
                let minimized = wparam == SIZE_MINIMIZED as usize;
                if minimized {
                    // Its size is 0 by 0, which is no size to lay out for or
                    // to tell: it comes back with the one it had, and with
                    // its mode.
                    input::window_minimized(runtime);
                } else {
                    let width = super::util::loword_signed(lparam);
                    let height = super::util::hiword_signed(lparam);
                    // A root in a host's window that is minimized: the host
                    // lays it out in no room, and again as it comes back.
                    if is_empty_in_minimized(hwnd, (width.into(), height.into())) {
                        return;
                    }
                    // A snap is a new size and nothing else. Before the
                    // resize is told, which renders the window.
                    super::host_traits::sync_window_mode(runtime);
                    // Device pixels from Win32; the application hears logical ones.
                    let dpi = super::dpi::dpi_of(hwnd);
                    let logical = |value: u16| {
                        u32::try_from(super::dpi::to_logical(i32::from(value), dpi)).unwrap_or(0)
                    };
                    let size = rustnative_core::Size::new(logical(width), logical(height));
                    if !runtime.dispatch_or_quit(Event::WindowResized { window, size }) {
                        return;
                    }
                }
                // `wParam` for `WM_SIZE` documents its resize-type flag
                // (`SIZE_MINIMIZED` = 1, `SIZE_MAXIMIZED` = 2, ...) as a
                // small constant that always fits in `u32`.
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "`WM_SIZE`'s resize type is a small constant"
                )]
                let state = match wparam as u32 {
                    1 => rustnative_core::WindowPresentation::Minimized,
                    2 => rustnative_core::WindowPresentation::Maximized,
                    _ => rustnative_core::WindowPresentation::Normal,
                };
                // Win32 says it with every size; the component hears a change.
                let shown = runtime.with_application(|application| {
                    application.window_state(window).map(rustnative_core::WindowState::presentation)
                });
                if (shown == Some(state)
                    || runtime.dispatch_or_quit(Event::WindowStateChanged { window, state }))
                    && !minimized
                {
                    runtime.relayout();
                }
            });
            0
        }
        WM_MOVE => {
            with_runtime_when_free("WM_MOVE", hwnd, move |runtime| {
                // Off the screen while it is minimized, which is no place.
                if super::util::is_minimized(hwnd) {
                    return;
                }
                // `WM_MOVE`'s `lParam` packs the window's signed x/y
                // position (negative on a multi-monitor setup with a
                // monitor to the left of/above the primary one) as two
                // 16-bit fields; reinterpreting each extracted `u16` as
                // `i16` is exactly that documented bit pattern, not a
                // truncating or wrapping value change.
                #[expect(
                    clippy::cast_possible_wrap,
                    reason = "the words are signed 16-bit screen coordinates, reinterpreted as `GET_X_LPARAM` does"
                )]
                let position = rustnative_core::Point::new(
                    i32::from(super::util::loword_signed(lparam) as i16),
                    i32::from(super::util::hiword_signed(lparam) as i16),
                );
                let window = runtime.window_id;
                runtime.dispatch_or_quit(Event::WindowMoved { window, position });
                // An owned popup does not follow its owner.
                super::inspect::sync_overlay(runtime);
            });
            0
        }
        WM_CLOSE => {
            when_free("WM_CLOSE", hwnd, move || close(hwnd));
            0
        }
        WM_TIMER => {
            match wparam {
                LONG_PRESS_TIMER_ID => {
                    with_runtime_when_free("WM_TIMER", hwnd, input::pointer::long_press_timer);
                }
                input::gamepad::GAMEPAD_TIMER_ID => {
                    with_runtime_when_free("WM_TIMER", hwnd, input::gamepad::poll);
                }
                super::uia::ANNOUNCE_TIMER_ID => notify_uia(hwnd),
                super::runtime::TASKS_TIMER_ID => {
                    kill_timer(hwnd, super::runtime::TASKS_TIMER_ID);
                    // The resume's own timer (`runtime::resume_tasks`).
                    with_runtime_when_free("pump_tasks", hwnd, |runtime| {
                        if let Err(error) = runtime.resume() {
                            runtime.error = Some(error);
                            super::embed::request_quit(1);
                        }
                    });
                }
                _ => return default(),
            }
            0
        }
        WM_CAPTURECHANGED => {
            // Sent synchronously from inside `SetCapture`/`ReleaseCapture`,
            // which `native::input::pointer` calls while this window's
            // runtime is borrowed — so do not resolve it here; re-post, and
            // let the posted message check the real capture state.
            let posted = post(hwnd, WM_FRAMEWORK_CAPTURE_LOST);
            best_effort(posted, "PostMessageW(capture lost)", "a lost capture ends at release");
            0
        }
        super::animation::WM_FRAMEWORK_FRAME => {
            with_runtime_when_free("frame", hwnd, super::animation::frame);
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR
        | windows_sys::Win32::UI::WindowsAndMessaging::WM_INITMENUPOPUP
        | WM_SETTINGCHANGE
        | WM_DWMCOLORIZATIONCOLORCHANGED => shell_message(delivered),
        super::uia::WM_FRAMEWORK_UIA => {
            notify_uia(hwnd);
            0
        }
        WM_FRAMEWORK_CAPTURE_LOST => {
            with_runtime_when_free("capture_lost", hwnd, input::pointer::capture_lost);
            0
        }
        clipboard::WM_CLIPBOARDUPDATE => {
            // Re-posted for the reason documented on
            // `WM_FRAMEWORK_CLIPBOARD_CHANGED`.
            let posted = post(hwnd, clipboard::WM_FRAMEWORK_CLIPBOARD_CHANGED);
            best_effort(posted, "PostMessageW(clipboard)", "one clipboard change goes unreported");
            0
        }
        clipboard::WM_FRAMEWORK_CLIPBOARD_CHANGED => {
            with_runtime_when_free("clipboard", hwnd, clipboard::changed);
            0
        }
        super::rendering::pool::WM_FRAMEWORK_RESTED => {
            with_runtime_when_free("rested", hwnd, move |runtime| {
                runtime.renderer.rested(wparam, hwnd);
            });
            0
        }
        clipboard::WM_FRAMEWORK_PASTED => {
            with_runtime_when_free("pasted", hwnd, clipboard::pasted);
            0
        }
        WM_DESTROY => {
            // What must happen before Windows destroys the children, and
            // needs no runtime, happens now — also when the runtime is held
            // further up and the rest is postponed: lent windows are handed
            // back, surfaces a render thread holds leave the window, and OLE
            // lets go of the drop target.
            super::foreign::release_borrowed_within(hwnd);
            super::graphics::surface::release_within(hwnd);
            input::drop_target::revoke(hwnd);
            // Resolved now: postponed, the work runs after the window is gone.
            if let Some(runtime) = super::context::runtime_ref(hwnd) {
                when_free("WM_DESTROY", hwnd, move || destroyed(hwnd, runtime));
            }
            0
        }
        // A registered message: its number is known only at run time.
        _ if message == super::surfaces::taskbar_created() => {
            with_runtime_when_free("taskbar", hwnd, |runtime| {
                super::surfaces::place_tray(runtime);
            });
            default()
        }
        _ => default(),
    }
}

/// Tells UI Automation what changed: drained inside the borrow, raised after
/// it ends — see `native::uia`'s module docs for why raising must not happen
/// while the runtime is borrowed.
fn notify_uia(hwnd: HWND) {
    when_free("uia", hwnd, move || {
        if let Some(ready) = with_runtime(hwnd, super::uia::take_ready) {
            super::uia::raise(ready);
        }
    });
}

/// `WM_CLOSE`: tells the application, then destroys the window, unless a
/// component kept it open (L6-F38) or telling the application failed.
fn close(hwnd: HWND) {
    let destroy = with_runtime(hwnd, |runtime| {
        let window = runtime.window_id;
        // A failed dispatch already recorded the error and posted `WM_QUIT`;
        // tearing the window down on top of that would run destruction
        // during an error unwind.
        //
        // The primary window's close is the application's own exit path,
        // handled by `WM_DESTROY` posting `WM_QUIT`; any other has left the
        // application's window set, so `WindowRegistry::sync` does not
        // recreate it.
        runtime.dispatch_or_quit(Event::WindowCloseRequested { window })
            && runtime.with_application(|application| application.close_answered(window))
    });
    // A window with no runtime published yet is still a real window that
    // asked to close, so honor it.
    if destroy.unwrap_or(true) {
        // Before the dialog is gone. Whoever hears of it may run the
        // application, so nothing is borrowed here; or may destroy the window.
        if let Some(over) = super::context::runtime_ref(hwnd).and_then(super::runtime::let_go) {
            over.give_back(hwnd);
            if !is_window(hwnd) {
                return;
            }
        }
        // Best effort: the documented failure is `hwnd` not being a window
        // this thread owns, and there is nothing left to report a failure
        // to on a teardown path.
        let destroyed = destroy_window(hwnd);
        best_effort(destroyed, "DestroyWindow", "this is the window's own teardown path");
    }
}

/// `WM_DESTROY`: releases what the window's runtime holds of the host.
fn destroyed(hwnd: HWND, runtime: super::context::RuntimeRef) {
    // Saved while the window still has a placement to read.
    runtime.with(|runtime| super::lifecycle::save_placement(runtime));
    // The tray icon goes with its window.
    runtime.with(super::surfaces::teardown);
    // UI Automation is released first, and its disconnections raised
    // outside the runtime borrow, like every other call into it.
    if let Some(ready) = runtime.with(super::uia::release_window) {
        super::uia::raise(ready);
    }
    drop(super::runtime::let_go(runtime));
    super::modal::forget(hwnd);
    runtime.with(|runtime| {
        runtime.stage = super::runtime::Stage::Destroyed;
        runtime.ear = None;
        // Before Windows destroys the children with this window.
        runtime.renderer.registry.release_what_outlives_the_window();
        super::animation::release(runtime);
        input::drop_target::forget(runtime);
        clipboard::stop_listening(runtime);
        for timer in
            [LONG_PRESS_TIMER_ID, input::gamepad::GAMEPAD_TIMER_ID, super::runtime::TASKS_TIMER_ID]
        {
            kill_timer(hwnd, timer);
        }
        if runtime.input.pointer.captured(MOUSE_POINTER_ID).is_some() {
            // The window is going away; nothing more to cancel to.
            runtime.input.pointer = input::pointer::PointerState::default();
        }
        // Stop advertising this window as a dialog-owner candidate before
        // it actually stops existing — see `native::window_handles`'s
        // module doc comment.
        super::window_handles::clear(runtime.window_id);
        // An embedded root going away ends nothing but itself.
        // Nor does one its owner destroys as it tears the run down.
        if runtime.window_id == rustnative_core::WindowId::PRIMARY
            && !runtime.embedded
            && !runtime.tearing_down
        {
            super::embed::request_quit(0);
        }
    });
}

/// Routes a native menu selection back to the component tree.
///
/// A command id with no entry in `menu_commands` is ignored rather than
/// treated as an error: Windows itself sends `WM_COMMAND` for system menu
/// items (Close, Minimize, ...) this crate never registered.
fn menu_command(runtime: &mut Runtime, command_id: u16) {
    let Some(item) = runtime.menu_commands.get(&command_id).copied() else {
        return;
    };
    let window = runtime.window_id;
    runtime.dispatch_or_quit(Event::MenuAction { window, item });
}

/// The window's conversation with the desktop shell: the cursor over it,
/// a menu about to open, and a system setting changing.
fn shell_message(delivered: &Delivered) -> LRESULT {
    let (hwnd, message, wparam, lparam) = delivered.parts();
    let default = || delivered.by_default();
    match message {
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR => {
            // The hit-test code is the low word of `lParam`.
            let hit_test = u32::try_from(lparam & 0xFFFF).unwrap_or(0);
            let set = with_runtime(hwnd, |runtime| {
                super::cursor::set_cursor(runtime, wparam as HWND, hit_test)
            })
            .unwrap_or(false);
            if set { 1 } else { default() }
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_INITMENUPOPUP => {
            with_runtime(hwnd, |runtime| {
                let focused = focused_node(runtime);
                super::commands::init_menu_popup(
                    runtime,
                    wparam as windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
                    focused,
                );
            });
            default()
        }
        _ => {
            // `WM_SETTINGCHANGE`: re-read every host trait this backend
            // follows. Unchanged values invalidate nothing.
            with_runtime_when_free("settings", hwnd, |runtime| {
                super::animation::sync_motion_preference(runtime);
                let traits = super::host_traits::read();
                runtime.with_application(|application| {
                    super::host_traits::apply(application, &traits);
                });
                super::host_traits::sync_window_mode(runtime);
                let rendered = runtime.render();
                super::win32::best_effort(
                    rendered.is_ok(),
                    "render(settings changed)",
                    "the window shows the previous settings until its next render",
                );
            });
            default()
        }
    }
}

/// Messages about the application's life rather than about one window:
/// deep links handed over by a second launch, the session ending, and the
/// machine sleeping or waking (see `native::lifecycle`).
fn session_message(hwnd: HWND, message: u32, wparam: WPARAM) -> LRESULT {
    match message {
        super::single_instance::WM_FRAMEWORK_DEEP_LINK => {
            with_runtime_when_free("deep_link", hwnd, |runtime| {
                for url in super::single_instance::take_pending() {
                    if !runtime.dispatch_or_quit(Event::DeepLink { url }) {
                        return;
                    }
                }
            });
            0
        }
        super::memory_watch::WM_FRAMEWORK_LOW_MEMORY => {
            super::lifecycle::tell(hwnd, rustnative_core::Lifecycle::LowMemory);
            0
        }
        WM_QUERYENDSESSION => {
            // The person is signing out or shutting down, unless another
            // application refuses. State is written now, in case it ends;
            // the application is told only once Windows decides it does
            // (`WM_ENDSESSION`), so a refused shutdown tells it nothing
            // (L6-F23).
            with_runtime_when_free("WM_QUERYENDSESSION", hwnd, |runtime| {
                super::lifecycle::flush(runtime);
            });
            1
        }
        WM_ENDSESSION => {
            // `wParam` says whether the session really ends. Windows may end
            // the process at any moment after this returns, so the
            // application is told, and what it writes in answer flushed, now.
            if wparam != 0 {
                super::lifecycle::hear(hwnd, rustnative_core::Lifecycle::Terminating);
            }
            0
        }
        WM_POWERBROADCAST => {
            super::lifecycle::power_broadcast(hwnd, u32::try_from(wparam).unwrap_or(0));
            1
        }
        _ => 0,
    }
}

/// How a native control came to what it tells of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// It was clicked, or something in it was chosen.
    Chosen,
    /// Something was written into it. What a person wrote last, a date's
    /// half-typed day or text still being composed, is told only as the
    /// keyboard leaves, which may be because a dialog opened.
    Written,
}

impl Told {
    /// What a `WM_COMMAND` tells of, or `None` if nothing a component hears.
    const fn by_command(code: u32) -> Option<Self> {
        match code {
            // A list box's; a combo box's (`CBN_SELCHANGE`) is the same.
            BN_CLICKED | LBN_SELCHANGE | CBN_CLOSEUP => Some(Self::Chosen),
            EN_CHANGE => Some(Self::Written),
            _ => None,
        }
    }
}

/// Lets `tell` say to the component what `control` sent `hwnd`, its window:
/// the one place every notification of a native control passes on that way.
///
/// A control that a person could not use now (`uia::Reach`) tells nothing,
/// and shows what its node says again: an accessibility client asked it. The
/// system's own proxies click, choose and write behind an open modal dialog,
/// also where they then answer that they did not (U51k third review 1). Only
/// what a person wrote before that is still told, and it is known by its place:
/// the keyboard was there until now. (Not by the thread it comes from, as a
/// message another thread posted is handled like this one's own.)
fn control_tells(
    entry: &'static str,
    hwnd: HWND,
    control: HWND,
    told: Told,
    tell: impl FnOnce(&mut Runtime, rustnative_core::NodeId) + 'static,
) {
    if quiet() {
        return;
    }
    // Decided now, both: postponed, a dialog may have opened since a person's
    // click, and have the keyboard.
    let reach = super::uia::reachable(control);
    let usable = reach.enabled && reach.shown;
    let written = if told == Told::Written { input::told_keyboard() } else { None };
    let tell = move |runtime: &mut Runtime| {
        let Some(id) = runtime.renderer.registry.id_for_hwnd(control) else { return };
        // Windows keeps a person from writing there, and no client.
        let node = runtime.renderer.snapshot.get(id);
        let read_only =
            told == Told::Written && node.is_some_and(|node| node.accessibility.is_read_only());
        if !read_only && (usable || written == Some((hwnd, id))) {
            tell(runtime, id);
        } else {
            show_again(runtime, id);
        }
    };
    in_use(control, || with_runtime_when_free_for(entry, hwnd, control, tell));
}

/// The person chose a tab: report it, then make the control show whatever
/// the component decided (see `rendering::tabs` on why the control is
/// controlled).
fn tab_selected(runtime: &mut Runtime, id: rustnative_core::NodeId, control: HWND) {
    if let Some(index) = super::rendering::tabs::selection(control) {
        control_changed(runtime, id, Event::TabSelected { target: id, index });
    }
}

/// A person's change to a native control (`rendering::native_controls`):
/// report it, then put the control back to whatever the component decided.
fn control_changed(runtime: &mut Runtime, id: rustnative_core::NodeId, event: Event) {
    if runtime.dispatch_or_quit(event) {
        show_again(runtime, id);
    }
}

/// The number in the field `control` changed or, `done`, a person is done with
/// it: they pressed Enter, or the keyboard leaves.
///
/// While they type, a number the field permits is told, and one it does not,
/// the 5 on the way to 50 in a field from 10 on, is not; and what they typed
/// stays as it is, whatever the component answers. Once they are done, or where
/// the arrows or a client wrote the number, it is brought into the range and
/// told, and the field shows what the component decided. False once the
/// application failed.
fn number_typed(
    runtime: &mut Runtime,
    id: rustnative_core::NodeId,
    control: HWND,
    done: bool,
) -> bool {
    use super::rendering::native_controls;
    let node = runtime.renderer.snapshot.get(id);
    let Some(&rustnative_core::Control::Spinner { value, min, max }) =
        node.and_then(|node| node.control.as_ref())
    else {
        return true;
    };
    let typed = native_controls::half_typed(control);
    if done && !typed {
        return true;
    }
    let number = native_controls::number(&window_text(control));
    // (`clamp` panics at a range without a number.)
    let within = |number: i64| number.min(max).max(min);
    let told = runtime.input.told_number.take();
    let changed = |value| Event::ValueChanged { target: id, value };
    if typed && !done {
        let number = number.filter(|number| within(*number) == *number);
        runtime.input.told_number = number.map(|number| (id, number));
        return number.filter(|number| *number != value).is_none_or(|number| {
            native_controls::while_typing(control, || runtime.dispatch_or_quit(changed(number)))
        });
    }
    // Only the end of the typing is old news: the arrows can come back to the
    // number last typed after the component went on to another.
    let number = number.filter(|number| !done || told != Some((id, *number))).map(within);
    match number.filter(|number| *number != value) {
        Some(number) => control_changed(runtime, id, changed(number)),
        None => show_again(runtime, id),
    }
    runtime.error.is_none()
}

/// A person is done typing in `id`, if that is a number field. False once the
/// application failed: nothing more is told to it.
pub(crate) fn typing_done(runtime: &mut Runtime, id: rustnative_core::NodeId) -> bool {
    if let Some(&NativeObject::Control { hwnd, tag: "spinner", .. }) =
        runtime.renderer.registry.get(id)
    {
        return number_typed(runtime, id, hwnd, true);
    }
    true
}

/// Makes a native control show what its node says, after something else
/// changed it. The framework's own write: what the control sends about it is
/// muted.
fn show_again(runtime: &mut Runtime, id: rustnative_core::NodeId) {
    let renderer = &runtime.renderer;
    let (Some(object), Some(node)) = (renderer.registry.get(id), renderer.snapshot.get(id)) else {
        return;
    };
    match object {
        NativeObject::TabBar(hwnd) => {
            let shown = super::rendering::tabs::selection(*hwnd);
            if let Some(tabs) = node.tabs.as_ref().filter(|tabs| Some(tabs.selected()) != shown) {
                super::rendering::tabs::select(*hwnd, tabs.selected());
            }
        }
        NativeObject::Control { hwnd, companion, .. } => {
            if let Some(control) = &node.control {
                super::rendering::native_controls::show(*hwnd, *companion, control);
            }
        }
        NativeObject::TextInput(_) => {
            let written = super::rendering::controls::update_text(&renderer.registry, node);
            best_effort(written.is_ok(), "SetWindowTextW", "the field shows what was refused");
        }
        _ => {}
    }
}

/// The person changed their accent color (`WM_DWMCOLORIZATIONCOLORCHANGED`):
/// handled with the other settings changes, which re-read the host palette.
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;

/// A `WM_COMMAND` from a native control; `true` when it was one.
fn native_control_command(
    runtime: &mut Runtime,
    id: rustnative_core::NodeId,
    notification_code: u32,
    control: HWND,
    shown_checked: bool,
) -> bool {
    let Some(NativeObject::Control { tag, .. }) = runtime.renderer.registry.get(id) else {
        return false;
    };
    let tag = *tag;
    let node = runtime.renderer.snapshot.get(id);
    let read_only = node.is_some_and(|node| node.accessibility.is_read_only());
    let event = match (tag, notification_code) {
        ("check", BN_CLICKED) => {
            // A manual check box does not change itself: the new state is
            // the opposite of what it shows.
            Some(Event::Toggled { target: id, on: !shown_checked })
        }
        ("radio", BN_CLICKED) => Some(Event::Toggled { target: id, on: true }),
        // A link realized as clickable text (no Common Controls 6).
        ("link", BN_CLICKED) => {
            runtime.dispatch_or_quit(Event::Click { target: id });
            return true;
        }
        // One that is read only is looked through while it is open, and shows
        // what the component says as it closes.
        ("combobox", CBN_SELCHANGE) if read_only && input::read_only::is_open(control) => None,
        ("combobox", CBN_CLOSEUP) => {
            if read_only {
                show_again(runtime, id);
            }
            None
        }
        ("combobox", CBN_SELCHANGE) => Some(Event::SelectionChanged {
            target: id,
            index: super::rendering::native_controls::selection(control, false),
        }),
        ("listbox", LBN_SELCHANGE) => Some(Event::SelectionChanged {
            target: id,
            index: super::rendering::native_controls::selection(control, true),
        }),
        ("spinner", EN_CHANGE) => {
            number_typed(runtime, id, control, false);
            return true;
        }
        ("multiline", EN_CHANGE) => {
            // The text is the person's own: not written back, which would
            // move the caret.
            let value = super::rendering::native_controls::written_lines(control);
            runtime.dispatch_or_quit(Event::TextChanged { target: id, value });
            return true;
        }
        _ => None,
    };
    if let Some(event) = event {
        control_changed(runtime, id, event);
    }
    true
}

/// Routes a native control's notification (a button click, an edit
/// control's text change) back to the component that owns the control.
fn control_notification(
    runtime: &mut Runtime,
    id: rustnative_core::NodeId,
    notification_code: u32,
    control: HWND,
    shown_checked: bool,
) {
    if native_control_command(runtime, id, notification_code, control, shown_checked) {
        return;
    }
    if notification_code == BN_CLICKED {
        runtime.dispatch_or_quit(Event::Click { target: id });
        return;
    }
    if notification_code != EN_CHANGE {
        return;
    }
    // A text change this renderer itself wrote via `SetWindowTextW` never
    // arrives here: `controls::update_text` writes it `quietly`.
    let is_text_input = runtime
        .renderer
        .registry
        .get(id)
        .is_some_and(|object| matches!(object, NativeObject::TextInput(_)));
    if !is_text_input {
        return;
    }
    let value = window_text(control);
    runtime.dispatch_or_quit(Event::TextChanged { target: id, value });
}

/// Answers a `WM_CTLCOLOR*` message with the resolved foreground/background
/// of the control it concerns, returning `None` when this crate has no
/// realized style for that control and Win32's default painting should
/// stand.
fn control_color(runtime: &Runtime, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let control = lparam as HWND;
    let hdc = wparam as HDC;
    let id = runtime.renderer.registry.id_for_hwnd(control)?;
    let style = runtime.renderer.styles.get(id)?;
    // SAFETY: `hdc` is the `HDC` Win32 passed via `wparam` for this
    // control-color message, valid for the duration of this callback;
    // `TRANSPARENT` is a documented mode constant, not a pointer.
    //
    // All three setters return the *previous* color/mode rather than a
    // status code.
    unsafe {
        informational(SetTextColor(hdc, style.foreground));
        informational(SetBkColor(hdc, style.background));
        // `TRANSPARENT` is a small, fixed Win32 background-mode constant
        // (value `1`); it can never approach `i32::MAX`.
        #[expect(clippy::cast_possible_wrap, reason = "`TRANSPARENT` is the constant 1")]
        let transparent_mode = TRANSPARENT as i32;
        informational(SetBkMode(hdc, transparent_mode));
    }
    Some(style.background_brush as LRESULT)
}
