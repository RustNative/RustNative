//! The wall clock that leases, timers and retention are read against: the
//! system's, or one a test moves.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The one place this crate reads the time of day. Each queue and engine has
/// one (`with_clock`); clones of a given one move together.
#[derive(Clone, Default)]
pub(crate) struct WallClock(Option<Arc<AtomicU64>>);

impl WallClock {
    /// The system's.
    pub(crate) const SYSTEM: Self = Self(None);

    /// One that says what `clock` holds, in milliseconds since the epoch.
    #[cfg(feature = "local")]
    pub(crate) const fn given(clock: Arc<AtomicU64>) -> Self {
        Self(Some(clock))
    }

    /// Milliseconds since the epoch.
    pub(crate) fn now(&self) -> u64 {
        self.0.as_ref().map_or_else(
            || SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, ms),
            |clock| clock.load(Ordering::SeqCst),
        )
    }

    /// [`Self::now`], as SQLite stores it.
    pub(crate) fn now_i64(&self) -> i64 {
        i64::try_from(self.now()).unwrap_or(i64::MAX)
    }
}

/// `duration` in milliseconds.
pub(crate) fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `duration` in milliseconds, as SQLite stores it.
pub(crate) fn ms_i64(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
