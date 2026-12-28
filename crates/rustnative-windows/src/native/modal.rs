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

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

use super::context::window_state;
use super::util::{enable_window, is_window, post};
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
}

impl Over {
    /// A window of this crate over `owner`, which is disabled. On `owner`'s
    /// thread, as the drop is too.
    pub(crate) fn window(owner: HWND) -> Self {
        let over = Self::open(owner, false);
        enable_window(owner, false);
        over
    }

    /// A dialog of the system's, which disables `owner` itself.
    pub(crate) fn system(owner: HWND) -> Self {
        Self::open(owner, true)
    }

    fn open(owner: HWND, system: bool) -> Self {
        let owner = owner as isize;
        let mut table = table();
        let dialogs = table.entry(owner).or_insert_with(|| Dialogs {
            before: !window_state(owner as HWND).0,
            ..Dialogs::default()
        });
        *if system { &mut dialogs.system } else { &mut dialogs.windows } += 1;
        Self { owner, system }
    }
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
