//! A timer that can be stopped at any time, also once it has fired.
//!
//! GLib forgets a one-shot source as it fires, and removing a source that is
//! gone panics (`SourceId::remove`). An id kept beside the timer is right
//! only if it goes at that moment, and not later in the work the timer
//! posts, which is discarded when the run is over (U43 re-review 1, R3). So
//! no other code in this crate keeps a `SourceId`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;

use super::callbacks::{callback, generation};

/// At most one pending call, stopped when this is dropped.
#[derive(Debug, Default)]
pub(crate) struct Timer(Rc<RefCell<Option<glib::SourceId>>>);

impl Timer {
    /// Whether the call is still to come.
    #[cfg(test)]
    pub(crate) fn is_set(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// Calls `then` after `delay`, in place of a call still to come. Nothing
    /// is called when the running backend is another one by then.
    pub(crate) fn set(&self, delay: Duration, then: impl FnOnce() + 'static) {
        self.stop();
        let slot = Rc::clone(&self.0);
        let made_under = generation();
        // Not bound to the backend itself, so that the slot is emptied
        // whichever runs, or none.
        let source = glib::timeout_add_local_once(
            delay,
            callback!(@unbound "timeout_add_local_once", None, || (), move || {
                slot.take();
                if made_under == generation() {
                    then();
                }
            }),
        );
        self.0.replace(Some(source));
    }

    pub(crate) fn stop(&self) {
        let pending = self.0.take();
        if let Some(source) = pending {
            source.remove();
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gtk::testing::{on_gtk, pump_for, pump_until};

    // U43 re-review 1, R3
    #[test]
    fn a_timer_can_be_stopped_before_and_after_it_fired() {
        on_gtk(|| {
            let fired = Rc::new(std::cell::Cell::new(0));
            let timer = Timer::default();
            let set = |delay: u64| {
                let fired = Rc::clone(&fired);
                timer.set(Duration::from_millis(delay), move || fired.set(fired.get() + 1));
            };
            set(1);
            assert!(timer.is_set());
            pump_until("the timer", Duration::from_secs(10), || fired.get() == 1);
            assert!(!timer.is_set());
            timer.stop();
            set(20);
            set(20);
            pump_for(Duration::from_millis(200));
            assert_eq!(fired.get(), 2, "one call at a time");
            set(20);
            timer.stop();
            pump_for(Duration::from_millis(100));
            assert_eq!(fired.get(), 2, "stopped");
        });
    }
}
