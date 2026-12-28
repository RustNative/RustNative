//! The application's life as Windows reports it, and the persisted state
//! that has to be on disk before each step of it.
//!
//! | Windows says | The application hears | State |
//! |---|---|---|
//! | `WM_QUERYENDSESSION` (sign-out, shutdown) | `Lifecycle::Terminating` | flushed before and after |
//! | `WM_POWERBROADCAST` / `PBT_APMSUSPEND` | `Lifecycle::Suspending` | flushed before and after |
//! | `WM_POWERBROADCAST` / `PBT_APMRESUMEAUTOMATIC` | `Lifecycle::Resuming` | — |
//! | the low-memory resource notification (`native::memory_watch`) | `Lifecycle::LowMemory` | flushed before and after |
//! | the last window closed (the loop ends) | `Lifecycle::Terminating` | flushed before and after |
//! | a changed value has waited long enough (`native::save_timer`) | nothing | written on a thread, as `Application::save_when_due` decides |
//!
//! An application whose windows are still up when Windows has said that the
//! session ends hears `Lifecycle::Terminating` again as they close.
//!
//! "Before and after": before the event, so what was written is on disk
//! even if Windows does not wait; after it, so what the components write
//! in answer (a draft saved on `Terminating`) is too (L3-F4).
//!
//! The save in the last row is what bounds how much a crash can lose: what a
//! component saved a second and a half ago is on disk, without every
//! keystroke costing a disk write, and no key press waits for a slow disk.
//! The flushes are made here, because Windows or the process waits for them;
//! each waits for that thread first.
//!
//! The primary window's placement (position, size, maximized) is saved in
//! the same store when it closes and restored when it next opens — on the
//! monitor it was on, if that monitor is still there.

use rustnative_core::{Lifecycle, StateStore, WindowId};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, SW_SHOWMAXIMIZED, SW_SHOWNORMAL,
    SetWindowPlacement, WINDOWPLACEMENT,
};

use super::runtime::Runtime;
use super::win32::best_effort;

/// The key the primary window's placement is saved under.
const PLACEMENT_KEY: &str = "rust-native/window-placement/primary";

/// What was found under [`PLACEMENT_KEY`] as the window opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredPlacement {
    /// A placement, or none.
    Known,
    /// The store could not say: this window's does not replace what may be
    /// there.
    Unread,
}

/// Writes what waits to be written before it returns: the session may end.
pub(crate) fn flush(runtime: &Runtime) {
    let flushed = runtime.with_application(rustnative_core::Application::flush_state);
    best_effort(flushed.is_ok(), "flush_state", "the writes stay buffered and are retried");
    // The session may go on, and what was refused with it: the timer is set.
    runtime.request_window_sync();
}

/// Reports a lifecycle step to the application, flushing persisted state
/// before it and again after the components answered it, as
/// `Application::lifecycle` does (L3-F4): the system may not wait for the
/// next save after a suspend or a session end.
pub(crate) fn notify(runtime: &mut Runtime, lifecycle: Lifecycle) {
    let flushed = runtime.with_application(rustnative_core::Application::flush_state);
    best_effort(flushed.is_ok(), "flush_state(lifecycle)", "the writes stay buffered");
    // The flushes are done here rather than by `Application::lifecycle` so
    // the event goes through `Runtime::dispatch`, which re-renders and
    // applies what the component did in answer.
    runtime.dispatch_or_quit(rustnative_core::Event::Lifecycle(lifecycle));
    let flushed = runtime.with_application(rustnative_core::Application::flush_state);
    best_effort(flushed.is_ok(), "flush_state(lifecycle answer)", "the writes stay buffered");
}

/// `WM_POWERBROADCAST`: the machine is going to sleep or waking up.
pub(crate) fn power_broadcast(runtime: &mut Runtime, event: u32) {
    match event {
        PBT_APMSUSPEND => notify(runtime, Lifecycle::Suspending),
        PBT_APMRESUMEAUTOMATIC => notify(runtime, Lifecycle::Resuming),
        _ => {}
    }
}

/// The primary window's placement, as saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Placement {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    maximized: bool,
}

fn store(runtime: &Runtime) -> Option<std::sync::Arc<dyn StateStore>> {
    runtime.with_application(|application| application.services().state_store().cloned())
}

/// Saves the primary window's placement; called as it closes.
pub(crate) fn save_placement(runtime: &Runtime) {
    // An embedded root's placement is the host's to keep, and one that could
    // not be read is the person's: this window's is a default (L3-F17).
    if runtime.window_id != WindowId::PRIMARY
        || runtime.embedded
        || runtime.stored_placement == StoredPlacement::Unread
    {
        return;
    }
    let Some(store) = store(runtime) else {
        return;
    };
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(u32::MAX),
        ..WINDOWPLACEMENT::default()
    };
    // SAFETY: `runtime.window` is live (this runs before it is destroyed);
    // `placement` is initialized with its length and exclusively borrowed.
    if unsafe { GetWindowPlacement(runtime.window, &raw mut placement) } == 0 {
        return;
    }
    let normal = placement.rcNormalPosition;
    let saved = Placement {
        left: normal.left,
        top: normal.top,
        right: normal.right,
        bottom: normal.bottom,
        maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
    };
    if let Ok(bytes) = serde_json::to_vec(&saved) {
        best_effort(
            store.save(PLACEMENT_KEY, &bytes).is_ok(),
            "save(window placement)",
            "the window opens at its default place next time",
        );
    }
}

/// Restores the primary window's saved placement, if it has one and it is
/// still on a connected monitor. Returns whether it did (and so showed the
/// window). One that cannot be read is kept as it is
/// ([`StoredPlacement::Unread`]).
pub(crate) fn restore_placement(runtime: &mut Runtime) -> bool {
    if runtime.window_id != WindowId::PRIMARY {
        return false;
    }
    let stored = match store(runtime).map_or(Ok(None), |store| store.load(PLACEMENT_KEY)) {
        Ok(stored) => stored,
        Err(error) => {
            runtime.stored_placement = StoredPlacement::Unread;
            rustnative_core::log::error(&format!(
                "rustnative: the window's saved placement could not be read ({error}); it opens at \
                 its default place, and what is saved is kept"
            ));
            return false;
        }
    };
    let Some(saved) = stored.and_then(|bytes| serde_json::from_slice::<Placement>(&bytes).ok())
    else {
        return false;
    };
    let normal =
        RECT { left: saved.left, top: saved.top, right: saved.right, bottom: saved.bottom };
    // A window saved on a monitor that has since been disconnected would
    // come back somewhere nobody can see it; the default place is better.
    // SAFETY: `normal` is a plain value borrowed for the call.
    if unsafe { MonitorFromRect(&raw const normal, MONITOR_DEFAULTTONULL) }.is_null()
        || normal.right <= normal.left
        || normal.bottom <= normal.top
    {
        return false;
    }
    let placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(u32::MAX),
        flags: 0,
        showCmd: if saved.maximized { SW_SHOWMAXIMIZED as u32 } else { SW_SHOWNORMAL as u32 },
        ptMinPosition: POINT { x: -1, y: -1 },
        ptMaxPosition: POINT { x: -1, y: -1 },
        rcNormalPosition: normal,
    };
    // SAFETY: `runtime.window` is live; `placement` is fully initialized
    // and borrowed for the call.
    unsafe { SetWindowPlacement(runtime.window, &raw const placement) != 0 }
}

/// The saved placement, for tests.
#[cfg(test)]
pub(crate) fn saved_placement(store: &dyn StateStore) -> Option<(RECT, bool)> {
    let saved: Placement = serde_json::from_slice(&store.load(PLACEMENT_KEY).ok()??).ok()?;
    Some((
        RECT { left: saved.left, top: saved.top, right: saved.right, bottom: saved.bottom },
        saved.maximized,
    ))
}

/// Whether `hwnd` is the window lifecycle notifications are reported for:
/// the primary one, so a multi-window application hears each step once.
pub(crate) fn is_primary(runtime: &Runtime) -> bool {
    runtime.window_id == WindowId::PRIMARY
}
