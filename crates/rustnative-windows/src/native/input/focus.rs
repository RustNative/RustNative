//! The interaction-state machine (focus, hover, press) layered on top of
//! native controls.

use std::cell::Cell;

use rustnative_core::{Event, KeyCode, KeyModifiers, NodeId, TreeSnapshot};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_ENABLEDPOPUP, GetWindow, UIS_CLEAR, UISF_HIDEACCEL, UISF_HIDEFOCUS,
};

use super::super::context::{ancestor, root_window};
use super::super::runtime::Runtime;
use super::super::uia::reachable;
use super::super::util::{focus_window, focused_window};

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
    let next = renderer.snapshot.next_focus(&runtime.input.focus_place, backwards, |node| {
        renderer.registry.get(node.id).is_some()
    });
    if let Some(next) = next {
        focus_by_key(runtime, next);
    }
}

/// Goes from the radio button `focused`, which `key` was pressed on, to the
/// next of its container's and has it chosen; whether there was one. Not when
/// what the component did about the key took the keyboard elsewhere, as to a
/// dialog: that keeps it.
pub(crate) fn choose_next_radio(
    runtime: &mut Runtime,
    focused: NodeId,
    key: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    if focused_node(runtime) != Some(focused) {
        return false;
    }
    let renderer = &runtime.renderer;
    let next = renderer
        .snapshot
        .next_radio(focused, key, modifiers, |node| renderer.registry.get(node.id).is_some());
    let Some(next) = next else { return false };
    focus_by_key(runtime, next);
    sync_focus(runtime);
    runtime.dispatch_or_quit(Event::Toggled { target: next, on: true });
    true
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

/// Tells the component where the keyboard is now.
///
/// Not in a window behind an open dialog, where no person can put it: an
/// accessibility client did, and it goes back to the dialog.
pub(crate) fn sync_focus(runtime: &mut Runtime) {
    let window = runtime.window;
    let behind = !reachable(window).enabled && root_window(focused_window()) == window;
    if behind {
        // SAFETY: a live window; answers itself without a dialog, which
        // takes no keyboard while it is disabled.
        focus_window(unsafe { GetWindow(ancestor(window, GA_ROOT), GW_ENABLEDPOPUP) });
    }
    let next = if behind { None } else { focused_node(runtime) };
    if next.is_some() || told_keyboard().is_some_and(|(at, _)| at == window) {
        KEYBOARD.with(|keyboard| keyboard.set(next.map(|node| (window, node))));
    }
    if next == runtime.focused {
        return;
    }

    if let Some(previous) = runtime.focused.take() {
        if let Err(error) = runtime.dispatch(Event::FocusLost { target: previous }) {
            runtime.error = Some(error);
            return;
        }
        runtime.renderer.set_control_state(previous, interaction_state(runtime, previous));
    }

    runtime.focused = next;
    runtime.input.focus_place.follow(&runtime.renderer.snapshot, next);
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
