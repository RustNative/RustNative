//! Which dialogs are open over a window: a person can use it again once the
//! last of them is gone, whichever that is.
//!
//! Windows has one bit for it, and each dialog does with that what it knows
//! alone: one of the system's disables the window it is over and enables it
//! as it closes, whoever opened another meanwhile; and one that found the
//! window disabled leaves it so. So the dialogs are counted here ([`Over`]):
//! this crate's windows and what it opens of the system's. One that the
//! application opens itself is not counted; it is noticed where it was open
//! first.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use rustnative_core::WindowId;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, WM_APP};

use super::context::{
    ancestor, current_thread, is_framework_root, window_state, window_thread, with_runtime,
};
use super::util::{
    activate_window, active_window, enable_window, is_minimized, is_window, owner_of, post,
};
use super::win32::best_effort;

/// Posted to a window by a dialog that was over it on another thread and is
/// gone: [`settle`].
pub(crate) const WM_FRAMEWORK_DIALOG_GONE: u32 = WM_APP + 11;

/// The dialogs open over one window.
#[derive(Debug, Default)]
struct Dialogs {
    /// Windows of this crate.
    windows: usize,
    /// The system's, which this crate opened.
    system: usize,
    /// Whether the window was disabled before the first of them: by a dialog
    /// that is not counted, or by its host. Whoever it was enables it again.
    before: bool,
}

impl Dialogs {
    /// None is open any more. The entry stays until the window, which the last
    /// of them left disabled, is enabled: one that opens before that would
    /// take it for disabled by a stranger, and nobody would enable it.
    fn is_over(&self) -> bool {
        self.windows + self.system == 0
    }
}

/// By window, as `window_handles` has them; none without a dialog, once the
/// window is the person's again.
fn table() -> MutexGuard<'static, HashMap<isize, Dialogs>> {
    static TABLE: OnceLock<Mutex<HashMap<isize, Dialogs>>> = OnceLock::new();
    TABLE.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    /// Whether this thread enables a window here, and no dialog does.
    static ENABLING: Cell<bool> = const { Cell::new(false) };
}

/// One dialog over a window, from before it takes the window from the person
/// until this is dropped, also by a thread that ends with its dialog open.
#[derive(Debug)]
pub(crate) struct Over {
    owner: isize,
    /// The system's, on whatever thread; or a window of this crate, on the
    /// owner's.
    system: bool,
    /// Of a window of this crate: where the person is to be once it is gone.
    before: Option<Before>,
}

impl Over {
    /// A window of this crate over `owner`, which is disabled; `before` is from
    /// before that window could be the active one. On `owner`'s thread, as the
    /// drop is too.
    pub(crate) fn window(owner: HWND, before: Option<Before>) -> Self {
        let over = Self::open(owner, false, before);
        enable_window(owner, false);
        over
    }

    /// A dialog of the system's, which disables `owner` itself.
    pub(crate) fn system(owner: HWND) -> Self {
        Self::open(owner, true, None)
    }

    fn open(owner: HWND, system: bool, before: Option<Before>) -> Self {
        let owner = owner as isize;
        let mut table = table();
        let dialogs = table.entry(owner).or_insert_with(|| Dialogs {
            before: !window_state(owner as HWND).0,
            ..Dialogs::default()
        });
        *if system { &mut dialogs.system } else { &mut dialogs.windows } += 1;
        Self { owner, system, before }
    }

    /// Gives the person back the window they were in, as the `dialog`, a window
    /// of this crate, is about to be destroyed: the window this is over is
    /// enabled, if this is the last one over it. If the person is in `dialog`,
    /// or in what is over that and goes with it, the window they were in
    /// before is made the active one; where that is gone or takes nobody, the
    /// one this is over.
    ///
    /// Destroying the active window has Windows choose the next. It takes
    /// another window of this thread's first, whoever had the keyboard, and
    /// the one under the dialog only without such a one; and none where
    /// another program's window shows, in front or not: the keyboard is then
    /// nowhere. (Measured where this program was not in front.) Its own
    /// dialogs leave the window under them active.
    ///
    /// The windows hear of this before it returns: nothing may be borrowed,
    /// and `dialog` may be gone after it.
    pub(crate) fn give_back(self, dialog: HWND) {
        let (owner, before) = (self.owner as HWND, self.before);
        drop(self);
        if !person_is_in(dialog) {
            return;
        }
        // (A tree embedded in a host's window is in the one to activate.)
        let under = ancestor(owner, GA_ROOT);
        let before = before.and_then(Before::window).filter(|window| *window != under);
        let under = Some(under).filter(|window| window_state(owner).0 && takes_a_person(*window));
        if let Some(window) = before.or(under) {
            activate_window(window);
        }
    }

    /// Tells this that the dialog with the hold `gone`, the window `id`, goes.
    /// Whoever came from that came from where it remembers.
    pub(crate) fn hand_on(&mut self, id: WindowId, gone: &Self) {
        if self.before.is_some_and(|before| before.id == Some(id)) {
            self.before = gone.before;
        }
    }

    /// Has Windows give the handle of the window before to `hwnd`, as it may
    /// once that is gone.
    #[cfg(test)]
    pub(crate) fn reuse_handle_before(&mut self, hwnd: HWND) {
        self.before.as_mut().expect("a window before").hwnd = hwnd as isize;
    }
}

/// The window the person was in as a dialog opened. It may be gone since, and
/// its handle another window's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Before {
    hwnd: isize,
    /// None for a window that is none of this application's: a host's, or
    /// another application's of ours beside it, to which nothing is given.
    id: Option<WindowId>,
}

impl Before {
    /// The active window of this thread, if there is one; `id_of` is who knows
    /// this crate's.
    pub(crate) fn now(id_of: impl FnOnce(HWND) -> Option<WindowId>) -> Option<Self> {
        let hwnd = active_window();
        (!hwnd.is_null()).then(|| Self { hwnd: hwnd as isize, id: id_of(hwnd) })
    }

    /// The window, if it is that one still and a person can go on in it. One of
    /// this crate's is known by its id. Of a host's only the handle is known: it
    /// is not taken for a window of this crate's, but if the host's went and its
    /// handle is another window of the host's on this thread by now, for that.
    fn window(self) -> Option<HWND> {
        let hwnd = self.hwnd as HWND;
        // First, as the handle may be a window of another thread's by now, and
        // only one of this thread's may be asked for its records.
        if !takes_a_person(hwnd) {
            return None;
        }
        let same = match self.id {
            Some(id) => with_runtime(hwnd, |runtime| runtime.window_id) == Some(id),
            None => !is_framework_root(hwnd),
        };
        same.then_some(hwnd)
    }
}

/// Whether a person can go on in `window` once it is the active one, and this
/// thread may make it that.
fn takes_a_person(window: HWND) -> bool {
    window_state(window) == (true, true)
        && window_thread(window) == current_thread()
        && !is_minimized(window)
}

/// Whether the active window goes with `dialog`: it is that, or one over it, at
/// any height, with nothing of another thread's between. (A dialog of the
/// system's on a thread of its own stays, and the person in it or over it.)
fn person_is_in(dialog: HWND) -> bool {
    let mut at = active_window();
    while !at.is_null() && at != dialog {
        if window_thread(at) != current_thread() {
            return false;
        }
        at = owner_of(at);
    }
    !at.is_null()
}

impl Drop for Over {
    fn drop(&mut self) {
        let owner = self.owner as HWND;
        {
            let mut table = table();
            let Some(dialogs) = table.get_mut(&self.owner) else { return };
            *if self.system { &mut dialogs.system } else { &mut dialogs.windows } -= 1;
            if !dialogs.is_over() {
                return;
            }
            if dialogs.before || !is_window(owner) || window_state(owner).0 {
                table.remove(&self.owner);
                return;
            }
        }
        if self.system {
            // Before whoever waits for the dialog's answer hears of it.
            let posted = post(owner, WM_FRAMEWORK_DIALOG_GONE);
            if !posted {
                forget(owner);
            }
            best_effort(posted, "PostMessageW(dialog gone)", "the window stays disabled");
        } else {
            settle(owner);
        }
    }
}

/// The last dialog over `window` is gone and left it disabled: enables it,
/// unless another was opened since. (The keyboard, which Windows gives to the
/// window all the same, goes to one that is open then: `input::sync_focus`.)
/// On `window`'s thread.
pub(crate) fn settle(window: HWND) {
    if !table().get(&(window as isize)).is_some_and(Dialogs::is_over) {
        return;
    }
    if window_state(window).0 {
        forget(window);
        return;
    }
    // It is forgotten as it is enabled, in [`may_be_enabled`]. Forgotten here,
    // after that, it could be the entry of a dialog that has opened and closed
    // since, on another thread, and nobody would enable the window for it.
    ENABLING.with(|enabling| enabling.set(true));
    enable_window(window, true);
    ENABLING.with(|enabling| enabling.set(false));
}

/// Forgets that `window` was left disabled: it is enabled, or goes.
pub(crate) fn forget(window: HWND) {
    let mut table = table();
    if table.get(&(window as isize)).is_some_and(Dialogs::is_over) {
        table.remove(&(window as isize));
    }
}

/// `window` was enabled, by a dialog as it closes or by [`settle`]. Returns
/// whether a person may use it now, as no other dialog is over it. On
/// `window`'s thread.
pub(crate) fn may_be_enabled(window: HWND) -> bool {
    let mut table = table();
    let Some(dialogs) = table.get_mut(&(window as isize)) else { return true };
    if dialogs.is_over() {
        table.remove(&(window as isize));
        return true;
    }
    // One was opened, on another thread, since the last was gone.
    if ENABLING.with(Cell::get) {
        return false;
    }
    if std::mem::take(&mut dialogs.before) {
        return false;
    }
    // One of the system's enables it while it is still there, and counted:
    // Windows then makes it the active window again, and not another
    // program's.
    dialogs.windows == 0 && dialogs.system == 1
}
