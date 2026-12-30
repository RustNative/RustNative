//! Device desired state: the cloud declares what a device's configuration
//! should be; the device reconciles towards it and reports what it is.
//!
//! The same idea as the UI reconciler, applied to a fleet:
//!
//! - [`Twin`] holds a device's desired and reported state, each versioned.
//! - A [`DeviceAgent`] on the device applies a newer desired state
//!   (through the application's [`Actuate`]) and reports the result. Offline,
//!   it keeps the last desired state it saw and its newest report; back
//!   online, it catches up — at most one application of the newest desire,
//!   however many it missed. It has the report until it is told that this was
//!   sent ([`DeviceAgent::sent`]), also across a restart if the application
//!   stores it.
//! - A change made on the device itself (a knob turned) is settled with
//!   the desired state by the declared [`DevicePolicy`].
//! - [`DeviceModel`] maps typed state to a standard device data model's
//!   resource paths (LwM2M/IPSO object/instance/resource); commissioning is
//!   the existing stacks' job (`docs/sync.md`).
//!
//! A stamp far ahead of the clock that reads it is not believed, on either
//! side: a device whose clock was wrong once would otherwise be deaf, or
//! unheard, until that time comes.
//!
//! Migrating: [`Twin::report`] takes the cloud's [`HlcClock`], and refuses a
//! report whose stamp is past its drift bound ([`DeviceError::Drift`]).
//! `DeviceAgent::take_reports` is [`DeviceAgent::report`], which leaves the
//! report where it is, and [`DeviceAgent::sent`] afterwards.

use std::collections::BTreeMap;

use rustnative_core::AppError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::{ClockDrift, DEFAULT_MAX_DRIFT, Hlc, HlcClock};

/// Why a device payload, a report, or a desired state was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceError {
    /// A state did not serialize.
    Encode(String),
    /// A payload is not a versioned state, or is one of another format.
    Decode(String),
    /// A report claims a desired version the cloud never declared (a
    /// forged or confused report must not read as converged).
    AheadOfDesired {
        /// The version the report claims.
        reported: u64,
        /// The newest version the cloud declared.
        desired: u64,
    },
    /// A report is stamped too far ahead of the cloud's clock: the device's
    /// clock is wrong. Taken, it would outrank every later report.
    Drift(ClockDrift),
    /// The device refused a state: [`Actuate::apply`]'s error.
    Refused(AppError),
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encode(error) => write!(formatter, "the state does not serialize: {error}"),
            Self::Decode(error) => write!(formatter, "the payload is not a device state: {error}"),
            Self::AheadOfDesired { reported, desired } => write!(
                formatter,
                "a report for desired version {reported}, but only {desired} was declared"
            ),
            Self::Drift(drift) => write!(formatter, "a report is not taken: {drift}"),
            Self::Refused(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for DeviceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Drift(drift) => Some(drift),
            Self::Refused(error) => Some(error.as_error()),
            // The JSON errors are text with the values taken out.
            Self::Encode(_) | Self::Decode(_) | Self::AheadOfDesired { .. } => None,
        }
    }
}

/// A versioned state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Versioned<T> {
    /// The state.
    pub value: T,
    /// Its version (desired: set by the cloud; reported: the desired
    /// version it reflects).
    pub version: u64,
    /// When it was written.
    pub stamp: Hlc,
}

/// A device's desired and reported state, as the cloud holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Twin<T> {
    /// What it should be.
    pub desired: Versioned<T>,
    /// What it last said it is.
    pub reported: Option<Versioned<T>>,
}

impl<T: Clone + PartialEq> Twin<T> {
    /// A twin desiring `value`.
    pub const fn new(value: T, stamp: Hlc) -> Self {
        Self { desired: Versioned { value, version: 1, stamp }, reported: None }
    }

    /// Declares a new desired state.
    pub fn desire(&mut self, value: T, stamp: Hlc) {
        self.desired = Versioned { value, version: self.desired.version + 1, stamp };
    }

    /// Records a report that arrived now, by the cloud's `clock`, unless it
    /// is stamped no later than the one held (a late duplicate, which is
    /// ignored). A held report that is itself stamped too far ahead, taken
    /// by an earlier version, gives way to the next one.
    ///
    /// # Errors
    ///
    /// The report claims a desired version newer than this twin's, or its
    /// stamp is further ahead of `clock` than its drift bound; it is not
    /// recorded. Tell the device's owner to set its clock.
    pub fn report(&mut self, reported: Versioned<T>, clock: &HlcClock) -> Result<(), DeviceError> {
        if reported.version > self.desired.version {
            return Err(DeviceError::AheadOfDesired {
                reported: reported.version,
                desired: self.desired.version,
            });
        }
        // The next desire is stamped after this report, too.
        clock.observe(reported.stamp).map_err(DeviceError::Drift)?;
        if self.reported.as_ref().is_none_or(|current| {
            reported.stamp > current.stamp || clock.check(current.stamp).is_err()
        }) {
            self.reported = Some(reported);
        }
        Ok(())
    }

    /// Whether the device has converged on the newest desire.
    #[must_use]
    pub fn converged(&self) -> bool {
        self.reported.as_ref().is_some_and(|reported| {
            reported.version == self.desired.version && reported.value == self.desired.value
        })
    }
}

/// How a device-local change is settled with the desired state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePolicy {
    /// The cloud's desire wins; a local change is undone at the next
    /// desired state.
    DesiredWins,
    /// The later of the two (by clock) wins. A local change stamped more
    /// than [`DEFAULT_MAX_DRIFT`] ahead of the device's present clock, as
    /// after a time when that clock was wrong, is not the later one.
    LastWriterWins,
}

/// What applies a state on the device.
pub trait Actuate<T> {
    /// Makes the device so; returns what it actually is (a device may clamp
    /// or refuse part of it).
    ///
    /// # Errors
    ///
    /// The hardware refused.
    fn apply(&mut self, desired: &T) -> Result<T, AppError>;
}

/// The device side.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAgent<T> {
    current: Versioned<T>,
    /// The report to send, if there is one. An agent that an earlier version
    /// stored may have more, the newest last.
    outbox: Vec<Versioned<T>>,
    applications: u32,
}

impl<T: Clone + PartialEq> DeviceAgent<T> {
    /// A device whose state is `initial`.
    pub fn new(initial: T, stamp: Hlc) -> Self {
        Self {
            current: Versioned { value: initial, version: 0, stamp },
            outbox: Vec::new(),
            applications: 0,
        }
    }

    /// Its state.
    pub const fn current(&self) -> &Versioned<T> {
        &self.current
    }

    /// How many times it has applied a desired state.
    pub const fn applications(&self) -> u32 {
        self.applications
    }

    /// A desired state arrived (or several did while offline; the newest
    /// is enough). Applies it if newer and the policy lets it, and queues
    /// the report.
    ///
    /// # Errors
    ///
    /// [`DeviceError::Refused`]: nothing is reported.
    pub fn reconcile(
        &mut self,
        desired: &Versioned<T>,
        policy: DevicePolicy,
        actuator: &mut impl Actuate<T>,
        now: Hlc,
    ) -> Result<(), DeviceError> {
        if desired.version <= self.current.version {
            return Ok(());
        }
        let drift = u64::try_from(DEFAULT_MAX_DRIFT.as_millis()).unwrap_or(u64::MAX);
        let believed = self.current.stamp.wall <= now.wall.saturating_add(drift);
        if policy == DevicePolicy::LastWriterWins && believed && self.current.stamp > desired.stamp
        {
            // The local change is newer: report it as the answer to this
            // desire, and let the cloud see what the device chose.
            self.current.version = desired.version;
            self.outbox = vec![self.current.clone()];
            return Ok(());
        }
        let actual = actuator.apply(&desired.value).map_err(DeviceError::Refused)?;
        self.applications += 1;
        self.current = Versioned { value: actual, version: desired.version, stamp: now };
        self.outbox = vec![self.current.clone()];
        Ok(())
    }

    /// A change made on the device itself.
    pub fn local_change(&mut self, value: T, now: Hlc) {
        self.current = Versioned { value, version: self.current.version, stamp: now };
        self.outbox = vec![self.current.clone()];
    }

    /// The report to send, if there is one: the newest, which says all that an
    /// earlier one did. It stays until [`Self::sent`] is told of it.
    pub fn report(&self) -> Option<&Versioned<T>> {
        self.outbox.last()
    }

    /// `report` was sent and need not be again. One that came after it stays:
    /// they are told apart by version and stamp, for a value may not be equal
    /// to itself (a sensor's `NaN`).
    pub fn sent(&mut self, report: &Versioned<T>) {
        let of = |report: &Versioned<T>| (report.version, report.stamp);
        if self.report().is_some_and(|newest| of(newest) == of(report)) {
            self.outbox.clear();
        }
    }
}

/// A mapping between typed state and a standard device data model.
pub trait DeviceModel: Sized {
    /// The state as resources, by path (`"3303/0/5700"`: IPSO temperature,
    /// instance 0, sensor value).
    fn to_resources(&self) -> BTreeMap<String, Value>;

    /// The state from resources.
    ///
    /// # Errors
    ///
    /// A required resource is missing or of the wrong type.
    fn from_resources(resources: &BTreeMap<String, Value>) -> Result<Self, AppError>;
}

/// The format of the payload that [`encode`] writes, in its `format`:
/// [`Versioned::version`] is the version of the state.
const FORMAT: u64 = 1;

/// Serializes a twin's desired state for a topic (`devices/<id>/desired`).
///
/// The payload is JSON: `{"format":1,"value":…,"version":…,"stamp":
/// {"wall":…,"counter":…,"replica":…}}`. `tests/fixtures/device/` freezes
/// it; a change to it takes the next format number.
///
/// # Errors
///
/// The state does not serialize.
pub fn encode<T: Serialize>(state: &Versioned<T>) -> Result<Vec<u8>, DeviceError> {
    #[derive(Serialize)]
    struct Payload<'a, T> {
        format: u64,
        #[serde(flatten)]
        state: &'a Versioned<T>,
    }
    serde_json::to_vec(&Payload { format: FORMAT, state })
        .map_err(|error| DeviceError::Encode(error.to_string()))
}

/// Reads a versioned state from a topic's payload.
///
/// # Errors
///
/// The payload is not one, or its format is not the one this version writes.
pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<Versioned<T>, DeviceError> {
    #[derive(Deserialize)]
    struct Numbered {
        format: Option<Value>,
    }
    let decode = |error| DeviceError::Decode(rustnative_core::log::json_error(&error));
    let numbered: Numbered = serde_json::from_slice(payload).map_err(decode)?;
    let without = "publish it again with this version";
    crate::format::check(numbered.format.as_ref(), FORMAT, "the device payload", without)
        .map_err(DeviceError::Decode)?;
    serde_json::from_slice(payload).map_err(decode)
}
