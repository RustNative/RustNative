//! Schema migration for persisted state (`PLAN.md` Milestone 47): so
//! Milestone 30's persisted values survive an application update that
//! changes their shape.
//!
//! Each [`Migrations::step`] moves a value from one version to the next
//! (`up`) and back (`down`). A [`VersionedStore`] wraps the application's
//! [`StateStore`] and applies them transparently: it writes every value in
//! an envelope carrying its version, and brings every value it reads up to
//! the latest version before handing it to the component that persisted
//! it. [`Migrations::dry_run`] reports what a migration would do to a
//! store without writing anything.
//!
//! ```
//! use rustnative_data::Migrations;
//! use serde_json::json;
//!
//! let migrations = Migrations::new()
//!     // Version 2 split `name` into `first` and `last`.
//!     .step(
//!         2,
//!         |mut v| {
//!             let name = v["name"].as_str().unwrap_or_default().to_owned();
//!             let (first, last) = name.split_once(' ').unwrap_or((&name, ""));
//!             v = json!({ "first": first, "last": last });
//!             Ok(v)
//!         },
//!         |v| Ok(json!({ "name": format!("{} {}", v["first"].as_str().unwrap_or(""), v["last"].as_str().unwrap_or("")) })),
//!     );
//!
//! let old = json!({ "name": "Ada Lovelace" });
//! let new = migrations.migrate(old.clone(), 1, 2).unwrap();
//! assert_eq!(new, json!({ "first": "Ada", "last": "Lovelace" }));
//! assert_eq!(migrations.migrate(new, 2, 1).unwrap(), old);
//! ```

use std::fmt;
use std::sync::Arc;

use rustnative_core::{AppError, ServiceError, StateChange, StateStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;

type Transform = fn(Value) -> Result<Value, AppError>;

#[derive(Clone, Copy)]
struct Step {
    version: u32,
    up: Transform,
    down: Transform,
}

/// An ordered list of migrations; see the [module documentation](self).
#[derive(Clone, Default)]
pub struct Migrations {
    steps: Vec<Step>,
}

impl fmt::Debug for Migrations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Migrations").field("latest", &self.latest()).finish()
    }
}

/// Why a migration failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationError {
    /// The version the failing step moves to or from.
    pub version: u32,
    /// What went wrong: the step's own error.
    pub error: AppError,
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "migration to or from version {} failed: {}", self.version, self.error)
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_error())
    }
}

impl Migrations {
    /// No migrations: every value is version 1.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the step to `version` from the one before it. Steps are added in
    /// order, starting at 2.
    ///
    /// # Panics
    ///
    /// If `version` is not one more than the latest step's.
    #[must_use]
    pub fn step(mut self, version: u32, up: Transform, down: Transform) -> Self {
        assert_eq!(version, self.latest() + 1, "migration steps are added in order");
        self.steps.push(Step { version, up, down });
        self
    }

    /// The latest version.
    #[must_use]
    pub fn latest(&self) -> u32 {
        self.steps.last().map_or(1, |step| step.version)
    }

    /// Moves `value` from version `from` to version `to`, up or down.
    ///
    /// # Errors
    ///
    /// A step failed, or a version is unknown.
    pub fn migrate(&self, mut value: Value, from: u32, to: u32) -> Result<Value, MigrationError> {
        let latest = self.latest();
        for version in [from, to] {
            if version == 0 || version > latest {
                return Err(MigrationError { version, error: "unknown version".into() });
            }
        }
        if from < to {
            for step in self.steps.iter().filter(|step| step.version > from && step.version <= to) {
                value = (step.up)(value)
                    .map_err(|error| MigrationError { version: step.version, error })?;
            }
        } else {
            for step in
                self.steps.iter().rev().filter(|step| step.version <= from && step.version > to)
            {
                value = (step.down)(value)
                    .map_err(|error| MigrationError { version: step.version, error })?;
            }
        }
        Ok(value)
    }

    /// What migrating each of `keys` in `store` to `to` would do, without
    /// writing anything. A key under which nothing is stored is left out; one
    /// that the store could not read is not: its [`Planned::from`] is `None`,
    /// and its outcome says why.
    #[must_use]
    pub fn dry_run(&self, store: &dyn StateStore, keys: &[&str], to: u32) -> Vec<Planned> {
        keys.iter()
            .filter_map(|key| {
                let (from, outcome) = match store.load(key).transpose()? {
                    Ok(bytes) => match open(&bytes) {
                        Some((from, value)) => (Some(from), self.migrate(value, from, to)),
                        None => (Some(1), Err(not_json(1))),
                    },
                    Err(error) => {
                        let said = format!("the stored value could not be read: {error}");
                        let error = ServiceError::new(said).with_source(error).into();
                        (None, Err(MigrationError { version: to, error }))
                    }
                };
                Some(Planned { key: (*key).to_owned(), from, to, outcome })
            })
            .collect()
    }
}

/// What migrating one stored value would do.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    /// Its key.
    pub key: String,
    /// Its version now; `None` when it could not be read (2026-12; it was a
    /// `u32`, and such a key was left out).
    pub from: Option<u32>,
    /// The version it would move to.
    pub to: u32,
    /// The value it would become, or why it cannot.
    pub outcome: Result<Value, MigrationError>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    #[serde(rename = "$version")]
    version: u32,
    value: Value,
}

/// A stored value's version and value. A value written before versioning
/// (no envelope) is version 1. `None` for bytes that are not JSON at all,
/// which no migration can read (L8-F6).
fn open(bytes: &[u8]) -> Option<(u32, Value)> {
    if let Ok(envelope) = serde_json::from_slice::<Envelope>(bytes) {
        return Some((envelope.version, envelope.value));
    }
    serde_json::from_slice(bytes).ok().map(|value| (1, value))
}

fn not_json(version: u32) -> MigrationError {
    MigrationError { version, error: "the stored value is not JSON".into() }
}

fn newer(key: &str, version: u32, latest: u32) -> ServiceError {
    ServiceError::new(format!(
        "`{key}` was written by a newer version (schema {version}, this one knows {latest})"
    ))
}

/// A [`StateStore`] that versions what it stores and migrates what it
/// loads; see the [module documentation](self).
///
/// Once there are migrations, values must be JSON: [`StateStore::save`]
/// refuses anything else rather than store it as `null` (with none, see
/// below).
///
/// **What this version cannot read, it does not destroy.** That is a value
/// written by a *newer* version of the application (after the person rolls
/// back an update: going forward again finds it intact), one that a
/// migration step fails on, and bytes that are not JSON once there are
/// steps. `load`, `save`, `update`, and `remove` are all errors for such a
/// key and leave it as it is. To give the key up, call
/// [`StateStore::quarantine`], which keeps the value aside.
///
/// Bytes that are not JSON (GTK's window placement is the text `800 600 0`)
/// pass through untouched while there is nothing to migrate (no steps):
/// `save` stores them as they are and `load` returns them as they are. Once
/// there are steps, no migration can read them.
///
/// `save` and `remove` look at what is stored and change it in one step, so
/// they need a store that can ([`StateStore::update`]).
pub struct VersionedStore {
    inner: Arc<dyn StateStore>,
    migrations: Migrations,
}

impl fmt::Debug for VersionedStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VersionedStore")
            .field("migrations", &self.migrations)
            .finish_non_exhaustive()
    }
}

impl VersionedStore {
    /// Wraps `inner`, migrating by `migrations`.
    #[must_use]
    pub fn new(inner: Arc<dyn StateStore>, migrations: Migrations) -> Self {
        Self { inner, migrations }
    }
}

impl VersionedStore {
    /// What `bytes`, stored under `key`, are to this version.
    fn opened(&self, key: &str, bytes: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let latest = self.migrations.latest();
        let Some((version, value)) = open(bytes) else {
            // Not JSON (L8-F6): with nothing to migrate it is the value as
            // saved; otherwise no step can read it.
            if latest == 1 {
                return Ok(bytes.to_vec());
            }
            let error = not_json(1);
            return Err(ServiceError::new(format!("`{key}`: {error}")).with_source(error));
        };
        if version > latest {
            // Written by a newer version of the application: not ours to
            // read, and so not ours to replace (L3-F17, L8-F6).
            return Err(newer(key, version, latest));
        }
        let value =
            self.migrations.migrate(value, version, latest).map_err(ServiceError::from_error)?;
        serde_json::to_vec(&value).map_err(|error| ServiceError::new(error.to_string()))
    }

    /// `value` as it is stored: with its version.
    fn sealed(&self, key: &str, value: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let version = self.migrations.latest();
        match serde_json::from_slice(value) {
            Ok(value) => serde_json::to_vec(&Envelope { version, value })
                .map_err(|error| ServiceError::new(error.to_string())),
            // Opaque bytes with nothing to migrate pass through (see above).
            Err(_) if version == 1 => Ok(value.to_vec()),
            Err(_) => {
                Err(ServiceError::new(format!("`{key}` is not JSON, so it cannot be versioned")))
            }
        }
    }
}

impl StateStore for VersionedStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.load_reporting(key, &mut |_| {})
    }

    fn load_reporting(
        &self,
        key: &str,
        report: &mut dyn FnMut(ServiceError),
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        let stored = self.inner.load_reporting(key, report)?;
        stored.map(|bytes| self.opened(key, &bytes)).transpose()
    }

    /// Never over a value this version cannot read, whatever the caller did
    /// with the failed load (L8-F6): an [`Self::update`], so what `load`
    /// refuses is what this refuses, and another process cannot store such a
    /// value in between (U46).
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.update(key, &mut |_| StateChange::Save(value.to_vec()))
    }

    /// The one way in that replaces or removes a stored value, and only one
    /// that `Self::opened` could read.
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        let mut refused = Ok(());
        self.inner.update(key, &mut |stored| {
            let changed =
                stored.map(|bytes| self.opened(key, bytes)).transpose().and_then(|value| {
                    match change(value.as_deref()) {
                        StateChange::Save(value) => self.sealed(key, &value).map(StateChange::Save),
                        other => Ok(other),
                    }
                });
            changed.unwrap_or_else(|error| {
                refused = Err(error);
                StateChange::Keep
            })
        })?;
        refused
    }

    /// Never a value this version cannot read, as [`Self::save`].
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.update(key, &mut |_| StateChange::Remove)
    }

    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        self.inner.quarantine(key)
    }
}
