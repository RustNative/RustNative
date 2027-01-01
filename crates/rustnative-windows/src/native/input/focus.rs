//! The interaction-state machine (focus, hover, press) layered on top of
//! native controls.

use std::cell::Cell;

use rustnative_core::{Event, KeyCode, KeyModifiers, NodeId, NodeKind, TreeSnapshot};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_ENABLEDPOPUP, UIS_CLEAR, UISF_HIDEACCEL, UISF_HIDEFOCUS, WM_NULL,
};

use super::super::context::{
    ancestor, root_window, with_runtime_when_free, with_runtime_when_free_for,
};
use super::super::runtime::Runtime;
use super::super::uia::reachable;
use super::super::util::{active_window, focus_window, focused_window, post, related_window};
use super::super::win32::best_effort;

thread_local! {
    /// The window and the node that a component of this thread was last told
    /// has the keyboard, to be read while the state is held elsewhere.
    static KEYBOARD: Cell<Option<(HWND, NodeId)>> = const { Cell::new(None) };
}

/// Where the keyboard is as far as any component here has been told.
pub(crate) fn told_keyboard() -> Option<(HWND, NodeId)> {
    KEYBOARD.with(Cell::get)
}

pub(crate) fn focused_node(runtime: &Runtime) -> Option<NodeId> {
    let focus = focused_window();
    if focus.is_null() { None } else { runtime.renderer.registry.id_for_hwnd(focus) }
}

/// Whether the keyboard may be in `id`: neither it nor anything it is in is
/// disabled or hidden.
pub(crate) fn takes_keys(snapshot: &TreeSnapshot, id: NodeId) -> bool {
    snapshot.get(id).is_some_and(|node| !node.disabled) && !snapshot.is_effectively_hidden(id)
}

pub(crate) fn focus_next(runtime: &mut Runtime, backwards: bool) {
    // Start from where focus *actually* is, not from the last value the
    // framework recorded. `runtime.focused` is refreshed by `sync_focus`
    // after a dispatched message, so the two normally agree — but native
    // focus can also move without one (application code calling `SetFocus`,
    // or the window manager activating the window), and traversing from a
    // stale position makes the first Tab appear to do nothing.
    let current = focused_node(runtime).or(runtime.focused);
    runtime.input.focus_place.follow(&runtime.renderer.snapshot, current);
    let renderer = &runtime.renderer;
    let next = renderer.snapshot.next_focus(
        &runtime.input.focus_place,
        backwards,
        |node| renderer.registry.get(node.id).is_some(),
        |node| renderer.in_view(node.id),
    );
    if let Some(next) = next {
        focus_by_key(runtime, next);
    }
}

/// Goes from `focused`, which `key` was pressed on, to the next of the radio
/// buttons, tabs or tools beside it and has it chosen, if that is what the
/// focus does there; whether there was one. Not when
/// what the component did about the key took the keyboard elsewhere, as to a
/// dialog: that keeps it. (Where the component hid the button, the system gave
/// the keyboard to a container it is in.)
pub(crate) fn go_in_group(
    runtime: &mut Runtime,
    focused: NodeId,
    key: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    let renderer = &runtime.renderer;
    let taken = focused_node(runtime).filter(|at| *at != focused).is_some_and(|at| {
        renderer.snapshot.get(at).is_some_and(|node| node.accessibility.is_focusable())
    });
    if taken || root_window(focused_window()) != runtime.window {
        return false;
    }
    let window = runtime.window_id;
    let direction = runtime.with_application(|application| application.layout_direction(window));
    let renderer = &runtime.renderer;
    let next = renderer.snapshot.next_in_group(
        focused,
        key,
        modifiers,
        direction,
        |node| renderer.registry.get(node.id).is_some(),
        |node| renderer.in_view(node.id),
    );
    let Some((next, chosen)) = next else { return false };
    // A dialog it opened is not up before this key has been handled.
    if runtime.with_application(|application| application.has_dialog(window)) {
        return false;
    }
    focus_by_key(runtime, next);
    sync_focus(runtime);
    // Nor behind one that it opened as this got the focus.
    let covered = runtime.with_application(|application| application.has_dialog(window));
    if let Some(chosen) = chosen.filter(|_| !covered) {
        runtime.dispatch_or_quit(chosen);
    }
    true
}

/// Clicks the button `focused`, which `key` was pressed on, if that is Enter;
/// whether it did. The system's button answers Space alone: Enter is for its
/// dialog manager, which is not in use here. Not when what the component did
/// about the key took the keyboard elsewhere, or opened a dialog.
pub(crate) fn press_button(
    runtime: &mut Runtime,
    focused: NodeId,
    key: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    let snapshot = &runtime.renderer.snapshot;
    let button = snapshot.get(focused).is_some_and(|node| node.kind == NodeKind::Button);
    if key != KeyCode::Enter
        || modifiers != KeyModifiers::default()
        || !button
        || !takes_keys(snapshot, focused)
        || focused_node(runtime) != Some(focused)
    {
        return false;
    }
    let window = runtime.window_id;
    if runtime.with_application(|application| application.has_dialog(window)) {
        return false;
    }
    runtime.dispatch_or_quit(Event::Click { target: focused });
    true
}

/// Gives `node` the keyboard, as a component asked
/// ([`rustnative_core::InputRequest::Focus`]) when it was at `from`: once
/// nothing holds the state, as the focus that asks may still be on its way to
/// the component. Not if the person is elsewhere by then, in this window or in
/// another, which a `SetFocus` here would take them from.
pub(crate) fn give(runtime: &Runtime, node: NodeId, from: Option<NodeId>) {
    with_runtime_when_free("give_focus", runtime.window, move |runtime| {
        let snapshot = &runtime.renderer.snapshot;
        let at = focused_node(runtime);
        // The row that is left may take no focus any more: only the current
        // one does. And a container that takes none has it from the system,
        // once the node that had it is gone.
        let takes = |at| snapshot.get(at).is_some_and(|node| node.accessibility.is_focusable());
        if root_window(focused_window()) == runtime.window
            && (at == from || from.is_none() && !at.is_some_and(takes))
            && takes_keys(snapshot, node)
        {
            focus_by_key(runtime, node);
            sync_focus(runtime);
        }
    });
}

/// Gives `id` the keyboard, for a key that was pressed.
fn focus_by_key(runtime: &Runtime, id: NodeId) {
    if let Some(object) = runtime.renderer.registry.get(id) {
        focus_window(object.hwnd());
    }
    // Keyboard navigation shows the focus rectangle (and accelerator
    // underlines), as the system's dialog manager does on Tab: without
    // this, a window activated by the mouse keeps them hidden.
    // SAFETY: `runtime.window` is this runtime's live window; the
    // parameters are the documented `WM_CHANGEUISTATE` packing.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            runtime.window,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_CHANGEUISTATE,
            ((UISF_HIDEFOCUS | UISF_HIDEACCEL) << 16 | UIS_CLEAR) as usize,
            0,
        );
    }
}

/// What had the keyboard in a window that lost it, to be given back
/// ([`give_back`]): Windows gives it to the window itself.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kept {
    /// The control, or a window inside it or beside it that is no node's.
    hwnd: HWND,
    pub(super) node: Option<NodeId>,
}

/// Remembers what in `window` has the keyboard now, as long as the window is
/// without it. Returns whether the keyboard is in the window.
fn keep(window: HWND) -> bool {
    let hwnd = focused_window();
    let here = root_window(hwnd) == window;
    // The window itself has it until it is given back (`give_back`), which a
    // window that is left again at once, or is behind another dialog, never
    // came to: what had it before is still the one.
    if here && hwnd != window {
        with_runtime_when_free_for("keep_focus", window, hwnd, move |runtime| {
            remember(runtime, hwnd);
        });
    }
    here
}

/// Has the keyboard given back to `hwnd`, which is in `runtime`'s window.
fn remember(runtime: &mut Runtime, hwnd: HWND) {
    let node = runtime.renderer.registry.id_for_hwnd(hwnd);
    runtime.input.kept = Some(Kept { hwnd, node });
}

/// Gives the keyboard back to what had it before `runtime`'s window lost it,
/// once the window is active and nothing else in it has the keyboard. What is
/// gone, disabled or hidden by then is not given it, and Tab goes on as after
/// any focused control that is.
fn give_back(runtime: &mut Runtime) {
    let window = runtime.window;
    // (A tree embedded in a host's window is in the active one.)
    if active_window() != ancestor(window, GA_ROOT) || !reachable(window).enabled {
        return;
    }
    let at = focused_window();
    if !at.is_null() && at != window {
        // Somebody put it there; in this window, `sync_focus` forgets the rest.
        return;
    }
    // Remembered until the next message finds the keyboard there
    // (`sync_focus`): Windows restores a minimized window step by step, and
    // gives the keyboard to the window itself once more on the way.
    let Some(kept) = runtime.input.kept else { return };
    let renderer = &runtime.renderer;
    let to = match kept.node {
        Some(node) if takes_keys(&renderer.snapshot, node) => {
            renderer.registry.get(node).map(super::super::registry::NativeObject::hwnd)
        }
        Some(_) => None,
        None => Some(kept.hwnd).filter(|hwnd| {
            let reach = reachable(*hwnd);
            root_window(*hwnd) == window && reach.enabled && reach.shown
        }),
    };
    if to.is_none() {
        runtime.input.kept = None;
        runtime.input.focus_place.follow(&renderer.snapshot, None);
    }
    focus_window(to.unwrap_or(window));
}

/// `window` was disabled, by a dialog that opens over it, or enabled again.
///
/// The keyboard leaves it now, not when the dialog takes it: what a person
/// half typed is still told as theirs, and whatever is written there from now
/// on, by an accessibility client, is not. Known at once, and told to the
/// component as soon as the state is free: a dialog opened inside a callback
/// runs its own loop there.
pub(crate) fn window_enabled(window: HWND, enabled: bool) {
    if !enabled {
        if keep(window) {
            focus_window(std::ptr::null_mut());
        }
        if told_keyboard().is_some_and(|(told, _)| told == window) {
            KEYBOARD.with(|keyboard| keyboard.set(None));
        }
    }
    with_runtime_when_free("sync_focus", window, move |runtime| {
        // A dialog that never showed took the keyboard nowhere. After one
        // that did, the window is not active yet (`window_focused`).
        if enabled {
            give_back(runtime);
        }
        sync_focus(runtime);
    });
}

/// `window` is no longer the active one: another of this program is, or of
/// another.
pub(crate) fn window_deactivated(window: HWND) {
    keep(window);
}

/// `runtime`'s window was minimized, which took the keyboard from what was
/// last told to have it before any message said so.
pub(crate) fn window_minimized(runtime: &mut Runtime) {
    if runtime.input.kept.is_none() && focused_window().is_null() {
        let object = runtime.focused.and_then(|node| runtime.renderer.registry.get(node));
        let hwnd = object.map(super::super::registry::NativeObject::hwnd);
        runtime.input.kept = hwnd.map(|hwnd| Kept { hwnd, node: runtime.focused });
    }
}

/// `window` itself has the keyboard, as Windows gives it to a window that is
/// activated, whatever had it before.
///
/// The component is told where it is after the messages that are here already:
/// the click that activated the window, or whoever moved the keyboard into a
/// window that was not active, may have it elsewhere by then.
pub(crate) fn window_focused(window: HWND) {
    with_runtime_when_free("give_back", window, move |runtime| {
        if runtime.input.kept.is_some() {
            give_back(runtime);
            let posted = post(window, WM_NULL);
            best_effort(posted, "PostMessageW(WM_NULL)", "told with the next message");
        }
    });
}

/// Tells the component where the keyboard is now.
///
/// Not in a window behind an open dialog, where no person can put it: an
/// accessibility client did, and it goes back to the dialog.
pub(crate) fn sync_focus(runtime: &mut Runtime) {
    let window = runtime.window;
    let behind = !reachable(window).enabled && root_window(focused_window()) == window;
    if behind {
        let at = focused_window();
        // `SetFocus` is refused below a disabled window (measured), so in a
        // control it is where the person left it: a dialog of another thread
        // disables the window before that is told (`window_enabled`).
        if at != window {
            remember(runtime, at);
        }
        // (The window itself without a dialog, which takes no keyboard while it
        // is disabled.)
        focus_window(related_window(ancestor(window, GA_ROOT), GW_ENABLEDPOPUP));
    }
    let next = if behind { None } else { focused_node(runtime) };
    if next.is_some() || told_keyboard().is_some_and(|(at, _)| at == window) {
        KEYBOARD.with(|keyboard| keyboard.set(next.map(|node| (window, node))));
    }
    let at = focused_window();
    if next.is_some() || at != window && root_window(at) == window {
        runtime.input.kept = None;
    }
    if next == runtime.focused {
        return;
    }

    if let Some(previous) = runtime.focused.take() {
        if !super::super::message_loop::typing_done(runtime, previous) {
            return;
        }
        if let Err(error) = runtime.dispatch(Event::FocusLost { target: previous }) {
            runtime.error = Some(error);
            return;
        }
        runtime.renderer.set_control_state(previous, interaction_state(runtime, previous));
    }

    runtime.focused = next;
    // The window without the keyboard still has a place to go on from.
    let kept = runtime.input.kept.and_then(|kept| kept.node);
    runtime.input.focus_place.follow(&runtime.renderer.snapshot, next.or(kept));
    // Half a character typed into the old target is nobody's.
    runtime.input.high_surrogate = None;
    if let Some(current) = next {
        if let Err(error) = runtime.dispatch(Event::FocusGained { target: current }) {
            runtime.error = Some(error);
        } else {
            runtime.renderer.set_control_state(current, interaction_state(runtime, current));
        }
        let moved = runtime.input.last_focused.replace(current) != Some(current);
        // What is pressed is seen already, and must not move from under the
        // pointer.
        if moved && runtime.pressed.is_none() {
            reveal_focused(runtime);
        }
    }
}

/// Scrolls the containers around the focused node so that it is seen: Win32
/// moves the focus without looking whether the control shows.
fn reveal_focused(runtime: &mut Runtime) {
    if let Some(focused) = runtime.focused {
        runtime.renderer.reveal(focused);
        // It may have reached rows of a virtual list not realized yet.
        super::super::virtual_list::after_render(runtime);
    }
}

pub(crate) fn interaction_state(runtime: &Runtime, id: NodeId) -> rustnative_core::ControlState {
    if runtime.pressed == Some(id) {
        rustnative_core::ControlState::Pressed
    } else if runtime.hovered == Some(id) {
        rustnative_core::ControlState::Hovered
    } else if runtime.focused == Some(id) {
        rustnative_core::ControlState::Focused
    } else {
        rustnative_core::ControlState::Normal
    }
}

fn refresh_interaction_style(runtime: &mut Runtime, id: NodeId) {
    runtime.renderer.set_control_state(id, interaction_state(runtime, id));
}

pub(crate) fn set_hovered(runtime: &mut Runtime, next: Option<NodeId>) {
    let previous = runtime.hovered;
    if previous == next {
        return;
    }
    runtime.hovered = next;
    if let Some(previous) = previous {
        refresh_interaction_style(runtime, previous);
    }
    if let Some(current) = next {
        refresh_interaction_style(runtime, current);
    }
}

pub(crate) fn set_pressed(runtime: &mut Runtime, next: Option<NodeId>) {
    let previous = runtime.pressed;
    if previous == next {
        return;
    }
    runtime.pressed = next;
    if let Some(previous) = previous {
        refresh_interaction_style(runtime, previous);
    }
    if let Some(current) = next {
        refresh_interaction_style(runtime, current);
    }
}
