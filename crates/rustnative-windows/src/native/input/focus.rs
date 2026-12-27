//! The interaction-state machine (focus, hover, press) layered on top of
//! native controls.

use rustnative_core::{Event, NodeId, TreeSnapshot};
use windows_sys::Win32::UI::WindowsAndMessaging::{UIS_CLEAR, UISF_HIDEACCEL, UISF_HIDEFOCUS};

use super::super::runtime::Runtime;
use super::super::util::{focus_window, focused_window};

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
    let Some(next_id) = next else { return };
    if let Some(object) = runtime.renderer.registry.get(next_id) {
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

pub(crate) fn sync_focus(runtime: &mut Runtime) {
    let next = focused_node(runtime);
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
