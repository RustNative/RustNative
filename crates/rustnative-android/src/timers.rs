//! Timers on the main looper (`RnBridge.schedule` → `nativeTimer`): what
//! the backend waits for: a gesture's long-press deadline, or the time to
//! save what the application persisted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rustnative_core::WindowId;

use crate::Error;
use crate::jni_host::{Arg, Class, call_static};
use crate::registry::WindowRegistry;

/// What a timer is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timer {
    /// A gesture recognizer's long-press deadline in a window.
    LongPress(WindowId),
    /// A live region that waits to be announced in a window.
    Announce(WindowId),
    /// The application is to be asked to save what it persisted, at this time
    /// on `SystemClock`.
    SaveState(Duration),
}

/// The timers an application waits for, which go with it: one that fires
/// after its application ended is not found in the next one's.
pub(crate) type Timers = HashMap<i64, Timer>;

/// Schedules `timer` after `wait`; returns its token.
pub(crate) fn schedule(
    registry: &mut WindowRegistry,
    timer: Timer,
    wait: Duration,
) -> Result<i64, Error> {
    // The process's, so that no two applications in it share a token.
    static NEXT: AtomicI64 = AtomicI64::new(1);
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    let millis = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
    call_static(Class::Bridge, "schedule", "(JJ)V", &[Arg::Long(token), Arg::Long(millis)])?;
    // Only now: one that could not be scheduled leaves nothing behind.
    registry.timers.insert(token, timer);
    Ok(token)
}

/// Timer `token` fired.
pub(crate) fn fired(registry: &mut WindowRegistry, token: i64) -> Result<(), Error> {
    match registry.timers.remove(&token) {
        Some(Timer::LongPress(window)) => {
            crate::input::pointer::long_press(registry, window, token)
        }
        Some(Timer::Announce(window)) => crate::accessibility::announce(registry, window, token),
        // What follows every work saves (`WindowRegistry::flow`).
        Some(Timer::SaveState(_)) | None => Ok(()),
    }
}
