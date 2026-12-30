//! Hybrid logical clocks: timestamps that follow wall time, never go
//! backwards, and order every event across replicas — the basis of
//! last-writer-wins.
//!
//! Wall time is the system's by default; [`HlcClock::with_clock`] reads it
//! from a `rustnative_core::Clock` instead (`Services::clock`, or a
//! `ManualClock` in a test), so a replica's stamps are as controllable as
//! every other time the framework reads.
//!
//! A remote stamp is adopted only within [`HlcClock::max_drift`] of this
//! replica's own wall time (the bound ε of the HLC paper), so one peer with
//! a broken or forged clock cannot drag every replica's stamps into the
//! future: last-writer-wins would otherwise become "the poisoner always
//! wins".
//!
//! Migrating: [`HlcClock::observe`] now returns a `Result` (the stamp was
//! too far ahead), and `HlcClock::skew` is gone: a test that needs one
//! device's clock to run ahead gives it [`HlcClock::with_clock`] and a
//! `ManualClock`.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};

/// A replica's identity.
pub type ReplicaId = u64;

/// A hybrid logical timestamp: wall milliseconds, a counter for events in
/// the same millisecond, and the replica (so two stamps are never equal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Default)]
pub struct Hlc {
    /// Milliseconds since the Unix epoch.
    pub wall: u64,
    /// Events within the millisecond.
    pub counter: u32,
    /// The replica that made it.
    pub replica: ReplicaId,
}

impl Hlc {
    /// The first stamp of `replica` after this one. When the counter is full,
    /// it moves to the next millisecond rather than repeat one.
    pub(crate) fn next(self, replica: ReplicaId) -> Self {
        match self.counter.checked_add(1) {
            Some(counter) => Self { wall: self.wall, counter, replica },
            None => Self { wall: self.wall.saturating_add(1), counter: 0, replica },
        }
    }
}

impl<'de> Deserialize<'de> for Hlc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            wall: u64,
            counter: u32,
            replica: ReplicaId,
        }
        let Fields { wall, counter, replica } = by_name(deserializer)?;
        Ok(Self { wall, counter, replica })
    }
}

/// A struct from the names of its fields. serde takes a list of its fields
/// in order as well: the sync server does not know a stamp by that, and
/// would let one from the future through (L9-F12).
pub(crate) fn by_name<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    struct ByName<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for ByName<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("fields by their names")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    // A binary format may have no names. (One inside a type that serde buffers,
    // an untagged enum say, is taken for readable: write such a type as JSON.)
    if deserializer.is_human_readable() {
        deserializer.deserialize_map(ByName(PhantomData))
    } else {
        T::deserialize(deserializer)
    }
}

/// How far ahead of this replica's wall time a remote stamp may be, by
/// default: one minute, generous for devices whose clocks are set by NTP.
pub const DEFAULT_MAX_DRIFT: Duration = Duration::from_secs(60);

/// A remote stamp further ahead of this replica's wall time than its
/// clock's bound; the clock did not move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockDrift {
    /// The stamp refused.
    pub remote: Hlc,
    /// This replica's wall time when it arrived, in Unix milliseconds.
    pub physical: u64,
}

impl std::fmt::Display for ClockDrift {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "a stamp from replica {} is {} ms ahead of this clock",
            self.remote.replica,
            self.remote.wall.saturating_sub(self.physical)
        )
    }
}

impl std::error::Error for ClockDrift {}

/// A replica's hybrid logical clock (named apart from
/// `rustnative_core::Clock`, the monotonic source it can read from).
pub struct HlcClock {
    replica: ReplicaId,
    last: std::sync::Mutex<Hlc>,
    max_drift: u64,
    /// A core clock and the Unix time its zero stands for; `None` reads the
    /// system's wall clock.
    source: Option<(Arc<dyn rustnative_core::Clock>, Duration)>,
}

impl std::fmt::Debug for HlcClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HlcClock")
            .field("replica", &self.replica)
            .field("last", &self.last)
            .field("max_drift_ms", &self.max_drift)
            .field("from_core_clock", &self.source.is_some())
            .finish_non_exhaustive()
    }
}

impl HlcClock {
    /// A clock for `replica`.
    #[must_use]
    pub fn new(replica: ReplicaId) -> Self {
        Self {
            replica,
            last: std::sync::Mutex::new(Hlc { wall: 0, counter: 0, replica }),
            max_drift: millis(DEFAULT_MAX_DRIFT),
            source: None,
        }
    }

    /// A clock for `replica` reading `clock`, whose zero is Unix time
    /// `epoch` — `Services::clock` with the wall time read once at start,
    /// or a `ManualClock` that a test advances.
    #[must_use]
    pub fn with_clock(
        replica: ReplicaId,
        clock: Arc<dyn rustnative_core::Clock>,
        epoch: Duration,
    ) -> Self {
        Self { source: Some((clock, epoch)), ..Self::new(replica) }
    }

    /// This clock's replica.
    #[must_use]
    pub const fn replica(&self) -> ReplicaId {
        self.replica
    }

    /// This clock, adopting remote stamps at most `drift` ahead of its own
    /// wall time ([`DEFAULT_MAX_DRIFT`] otherwise).
    #[must_use]
    pub fn with_max_drift(mut self, drift: Duration) -> Self {
        self.max_drift = millis(drift);
        self
    }

    /// How far ahead of this replica's wall time a remote stamp may be.
    #[must_use]
    pub fn max_drift(&self) -> Duration {
        Duration::from_millis(self.max_drift)
    }

    fn physical(&self) -> u64 {
        let since = match &self.source {
            Some((clock, epoch)) => epoch.saturating_add(clock.now()),
            None => SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default(),
        };
        millis(since)
    }

    /// A stamp for a local event: later than every stamp this clock made
    /// or adopted.
    pub fn now(&self) -> Hlc {
        let physical = self.physical();
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *last = if physical > last.wall {
            Hlc { wall: physical, counter: 0, replica: self.replica }
        } else {
            last.next(self.replica)
        };
        *last
    }

    /// Whether a stamp received from another replica may be believed. The
    /// clock does not move.
    ///
    /// # Errors
    ///
    /// The stamp is more than [`Self::max_drift`] ahead of this replica's
    /// wall time.
    pub fn check(&self, remote: Hlc) -> Result<(), ClockDrift> {
        let physical = self.physical();
        if remote.wall > physical.saturating_add(self.max_drift) {
            return Err(ClockDrift { remote, physical });
        }
        Ok(())
    }

    /// Advances past a stamp received from another replica, so the next
    /// local stamp orders after it.
    ///
    /// # Errors
    ///
    /// As [`Self::check`]; the clock is left as it was.
    pub fn observe(&self, remote: Hlc) -> Result<(), ClockDrift> {
        self.check(remote)?;
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if remote.wall > last.wall || (remote.wall == last.wall && remote.counter > last.counter) {
            *last = Hlc { wall: remote.wall, counter: remote.counter, replica: self.replica };
        }
        Ok(())
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_core_clock_drives_the_wall_time() {
        let manual = rustnative_core::ManualClock::new();
        let clock = HlcClock::with_clock(3, Arc::new(manual.clone()), Duration::from_secs(1_000));
        assert_eq!(clock.now(), Hlc { wall: 1_000_000, counter: 0, replica: 3 });
        assert_eq!(clock.now().counter, 1, "the same millisecond counts up");
        manual.advance(Duration::from_millis(5));
        assert_eq!(clock.now(), Hlc { wall: 1_000_005, counter: 0, replica: 3 });
        manual.set(Duration::ZERO);
        assert!(clock.now().wall >= 1_000_005, "a clock set back never goes backwards");
    }
}
