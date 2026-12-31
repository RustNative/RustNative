//! Native input: keyboard translation and focus (Milestone 11), and the
//! advanced input system (Milestone 25) — pointers, capture, wheels,
//! gestures, IME composition, clipboard events, drag-and-drop, and game
//! controllers.
//!
//! Each concern is its own module and owns its own slice of per-window
//! state, gathered in [`InputState`] on the window's `Runtime`. None of them
//! knows about rendering beyond reading the realized tree (to find which
//! node is under a native window and what input it declared), and none of
//! them mutates component state: everything reaches a component as an
//! `Event` through `Runtime::dispatch`.

pub(crate) mod clipboard;
pub(crate) mod drop_target;
mod focus;
pub(crate) mod gamepad;
pub(crate) mod ime;
mod keys;
pub(crate) mod opened;
pub(crate) mod pointer;
pub(crate) mod read_only;

pub(crate) use focus::{
    focus_next, focused_node, go_in_group, press_button, set_hovered, set_pressed, sync_focus,
    takes_keys, told_keyboard, window_deactivated, window_enabled, window_focused,
    window_minimized,
};
pub(crate) use keys::{key_code, modifiers};

use rustnative_core::InputRequest;

use super::runtime::Runtime;

/// One window's advanced-input bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct InputState {
    pub(crate) pointer: pointer::PointerState,
    /// Where each node that draws its own text says its caret is.
    pub(crate) carets: std::collections::HashMap<rustnative_core::NodeId, rustnative_core::Rect>,
    pub(crate) drag: drop_target::DragState,
    pub(crate) gamepad: gamepad::GamepadInputState,
    /// Where the next Tab goes on from, also when the focused node is gone.
    pub(crate) focus_place: rustnative_core::FocusPlace,
    /// What had the keyboard when the window lost it to a dialog or another
    /// window; none while the window has it.
    pub(crate) kept: Option<focus::Kept>,
    /// The last node that had focus. A window that is activated again gives
    /// it back, which is no move and scrolls nothing.
    pub(crate) last_focused: Option<rustnative_core::NodeId>,
    /// The first half of a surrogate pair `WM_CHAR` delivered, waiting for
    /// the second, with the node it was typed into (L6-F22). Dropped when
    /// focus moves.
    pub(crate) high_surrogate: Option<(Option<rustnative_core::NodeId>, u16)>,
    /// The number field a person is typing in and the number last told of
    /// it, which is not told again when they are done.
    pub(crate) told_number: Option<(rustnative_core::NodeId, i64)>,
    pub(crate) pastes: clipboard::Pastes,
}

/// Applies the input requests components made during the dispatch that
/// just finished.
pub(crate) fn apply_requests(runtime: &mut Runtime, requests: Vec<InputRequest>) {
    for request in requests {
        match request {
            InputRequest::SetDropEffect(effect) => runtime.input.drag.effect = effect,
            InputRequest::EndComposition { node } => ime::end_composition(runtime, node),
            InputRequest::SetCaretArea { node, area } => ime::set_caret_area(runtime, node, area),
            InputRequest::Focus { node, from } => focus::give(runtime, node, from),
            other => pointer::apply_request(runtime, other),
        }
    }
}

/// Reconciles input state with a freshly rendered tree: forgets nodes that
/// no longer exist, notes where focus is, and starts or stops controller
/// polling.
pub(crate) fn after_render(runtime: &mut Runtime) {
    let kept = runtime.input.kept.and_then(|kept| kept.node);
    let focused = focus::focused_node(runtime).or(runtime.focused).or(kept);
    runtime.input.focus_place.follow(&runtime.renderer.snapshot, focused);
    pointer::prune(runtime);
    let snapshot = &runtime.renderer.snapshot;
    runtime.input.carets.retain(|node, _| snapshot.contains(*node));
    gamepad::sync_timer(runtime);
}
