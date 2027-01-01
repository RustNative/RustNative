//! The one timer that has the application save what it persisted
//! (`Application::save_when_due`, which decides when).
//!
//! It is the run's, not a window's: a timer of the thread, with a procedure
//! of its own, so that it outlives every window that closes. Whether it is
//! armed is known in one place, [`ARMED`], which the procedure empties as it
//! fires; every reconciliation of the run (`WindowRegistry::sync`, after
//! everything the application did) sets it again, so one that could not be
//! set is asked for with the next event.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{Clock as _, SystemClock};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::SetTimer;

use super::context::{HostRef, answering, when_free};
use super::message_loop::guarded;
use super::runtime::{WindowRegistry, sync_registry};
use super::util::kill_timer;
use super::win32::best_effort;

/// A timer that has not fired.
struct Armed {
    /// Its [`SaveTimer`]'s own number, which is forgotten with this.
    id: Rc<Cell<usize>>,
    /// On [`SystemClock`].
    at: Duration,
    registry: HostRef<WindowRegistry>,
    /// The window whose panic policy applies: any of the run's.
    window: HWND,
}

thread_local! {
    /// The timers of this thread's runs that have not fired, by the number
    /// Windows gave them.
    static ARMED: RefCell<HashMap<usize, Armed>> = RefCell::new(HashMap::new());
}

#[cfg(test)]
thread_local! {
    /// Makes `SetTimer` fail on this thread, as when the process has no USER
    /// handle left.
    pub(crate) static NO_TIMERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// At most one timer, stopped when this is dropped.
#[derive(Default)]
pub(crate) struct SaveTimer {
    /// The number of the timer while it is armed, and 0 while none is:
    /// Windows gives the number of one that is over to another, which may be
    /// another run's.
    id: Rc<Cell<usize>>,
}

impl SaveTimer {
    /// When it fires, on [`SystemClock`], while it is armed.
    pub(crate) fn at(&self) -> Option<Duration> {
        ARMED.with_borrow(|armed| armed.get(&self.id.get()).map(|armed| armed.at))
    }

    /// Has it fire `at` that time on [`SystemClock`], or not at all.
    pub(crate) fn set(
        &mut self,
        at: Option<Duration>,
        registry: HostRef<WindowRegistry>,
        window: HWND,
    ) {
        if self.at() == at {
            return;
        }
        self.stop();
        let Some(at) = at else { return };
        // Rounded up: one that fired early would find nothing due.
        let wait = at.saturating_sub(SystemClock.now()).as_millis().saturating_add(1);
        let id = start(u32::try_from(wait).unwrap_or(u32::MAX));
        best_effort(id != 0, "SetTimer(save)", "the next event asks for it again");
        if id != 0 {
            self.id.set(id);
            let armed = Armed { id: Rc::clone(&self.id), at, registry, window };
            ARMED.with_borrow_mut(|timers| timers.insert(id, armed));
        }
    }

    fn stop(&mut self) {
        end(self.id.get());
    }
}

impl Drop for SaveTimer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn start(wait: u32) -> usize {
    #[cfg(test)]
    if NO_TIMERS.get() {
        return 0;
    }
    // SAFETY: a timer of this thread, whose number Windows chooses; the
    // procedure is this module's.
    unsafe { SetTimer(std::ptr::null_mut(), 0, wait, Some(fired)) }
}

/// Stops timer `id`, if it is still armed.
fn end(id: usize) -> Option<Armed> {
    let armed = ARMED.with_borrow_mut(|armed| armed.remove(&id))?;
    armed.id.set(0);
    // One of this thread, that `start` made, so of no window.
    kill_timer(std::ptr::null_mut(), id);
    Some(armed)
}

/// The window timer `id` was armed with, or none.
fn window_of(id: usize) -> HWND {
    ARMED.with_borrow(|armed| armed.get(&id).map_or(std::ptr::null_mut(), |armed| armed.window))
}

/// Fires once, though Windows' timers repeat. A message that was queued
/// before its timer was stopped finds nothing.
extern "system" fn fired(_: HWND, _: u32, id: usize, _: u32) {
    guarded(
        "save timer",
        window_of(id),
        || (),
        || {
            if let Some(Armed { registry, window, .. }) = end(id) {
                // The run is over if this is discarded, and only then
                // (`context::discard_postponed`), so `registry` is alive.
                answering(|| when_free("save timer", window, move || sync_registry(registry)));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // U51k third review 6: Windows gives a number again once its timer is
    // over (after 32,511 others here), and a run whose timer had fired took
    // another run's timer for its own, and stopped it.
    #[test]
    fn a_timer_that_fired_is_not_the_next_one_with_its_number() {
        // None of these fires, which is all that would use it.
        let registry = HostRef::<WindowRegistry>::nowhere();
        let window = std::ptr::null_mut();
        let soon = Some(SystemClock.now() + Duration::from_secs(600));
        let (mut first, mut other) = (SaveTimer::default(), SaveTimer::default());
        first.set(soon, registry, window);
        let number = first.id.get();
        assert!(end(number).is_some(), "as when it fires");
        assert_eq!(first.at(), None);
        for _ in 0..100_000 {
            other.set(None, registry, window);
            other.set(soon, registry, window);
            if other.id.get() == number {
                break;
            }
        }
        assert_eq!(other.id.get(), number, "Windows never gave the number again");
        assert_eq!(first.at(), None, "it is not armed");
        first.set(None, registry, window);
        drop(first);
        assert_eq!(other.at(), soon, "the other one is still");
    }
}
