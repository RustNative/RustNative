//! The application's life as Windows reports it, and the persisted state
//! that has to be on disk before each step of it.
//!
//! | Windows says | The application hears | State |
//! |---|---|---|
//! | `WM_QUERYENDSESSION` (sign-out or shutdown asked) | nothing | flushed |
//! | `WM_ENDSESSION` (it goes ahead) | `Lifecycle::Terminating` | flushed before and after |
//! | `WM_POWERBROADCAST` / `PBT_APMSUSPEND` | `Lifecycle::Suspending` | flushed before and after |
//! | `WM_POWERBROADCAST` / `PBT_APMRESUMEAUTOMATIC` | `Lifecycle::Resuming` | — |
//! | the low-memory resource notification (`native::memory_watch`) | `Lifecycle::LowMemory` | flushed before and after |
//! | the last window closed (the loop ends) | `Lifecycle::Terminating` | flushed before and after |
//! | a changed value has waited long enough (`native::save_timer`) | nothing | written on a thread, as `Application::save_when_due` decides |
//!
//! "The application" is every window's root, the primary's first, as
//! `Application::lifecycle` promises. One whose windows are still up after
//! `WM_ENDSESSION` hears `Lifecycle::Terminating` again as its loop ends.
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
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetWindowPlacement, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, SW_SHOWMAXIMIZED,
    SW_SHOWNORMAL, SetWindowPlacement, WINDOWPLACEMENT,
};

use super::context::{ancestor, when_free, with_runtime};
use super::message_loop::guarded;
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

/// Reports a lifecycle step to the application whose window `hwnd` is, once
/// no callback holds its state: to every window's root, the primary's first,
/// flushing persisted state before it and again after the components answered
/// it, as `Application::lifecycle` does (L3-F4). The system may not wait for
/// the next save after a suspend or a session end.
///
/// The flushes and the order are kept here rather than by
/// `Application::lifecycle` so that each window's event goes through its
/// `Runtime::dispatch`, which re-renders and applies what the component did
/// in answer. A panic is that window's, and keeps nothing from the others nor
/// the second flush; one of the store is an error of the flush.
pub(crate) fn tell(hwnd: HWND, lifecycle: Lifecycle) {
    when_free("lifecycle", hwnd, move || tell_now(hwnd, lifecycle));
}

fn tell_now(hwnd: HWND, lifecycle: Lifecycle) {
    let write = |when: &'static str| {
        let flushed = with_runtime(hwnd, |runtime| {
            runtime.with_application(rustnative_core::Application::flush_state)
        });
        best_effort(matches!(flushed, None | Some(Ok(()))), when, "the writes stay buffered");
    };
    write("flush_state(lifecycle)");
    for window in super::runtime::windows_beside(hwnd) {
        guarded(
            "lifecycle",
            window,
            || (),
            || {
                with_runtime(window, |runtime| {
                    if runtime.stage == super::runtime::Stage::Open {
                        runtime.dispatch_or_quit(rustnative_core::Event::Lifecycle(lifecycle));
                    }
                });
            },
        );
    }
    write("flush_state(lifecycle answer)");
}

/// [`tell`], for a message Windows sends to each of the application's
/// top-level windows: one of them answers for all, so nothing is told twice.
/// That is the primary window, or the first other one where the primary is a
/// child of a host's window; the primary all the same if there is no other,
/// which its `native::ear` tells.
pub(crate) fn hear(hwnd: HWND, lifecycle: Lifecycle) {
    when_free("lifecycle", hwnd, move || {
        let speaks = super::runtime::windows_beside(hwnd)
            .into_iter()
            .find(|window| ancestor(*window, GA_ROOT) == *window);
        if speaks.is_none_or(|speaks| speaks == hwnd) {
            tell_now(hwnd, lifecycle);
        }
    });
}

/// `WM_POWERBROADCAST`: the machine is going to sleep or waking up.
pub(crate) fn power_broadcast(hwnd: HWND, event: u32) {
    match event {
        PBT_APMSUSPEND => hear(hwnd, Lifecycle::Suspending),
        PBT_APMRESUMEAUTOMATIC => hear(hwnd, Lifecycle::Resuming),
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

/// Saves the primary window's placement; called as it closes. A store that
/// panics is one that refuses, as wherever core writes to it: the window
/// still goes, and the run ends with it.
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
        let kept = rustnative_core::panic::guarded("a save", true, || {
            store.save(PLACEMENT_KEY, &bytes).is_ok()
        });
        best_effort(
            kept.unwrap_or(false),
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
