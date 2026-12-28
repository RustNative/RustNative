//! Where persisted bytes are kept.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::contracts::ServiceError;
use crate::lock::Lock;

/// The longest a store here waits for another writer before it gives up with
/// an error. A write holds the lock for milliseconds: only a process stopped
/// in the middle of one (in a debugger, frozen by the system) costs this.
pub(crate) const WRITER_WAIT: Duration = Duration::from_secs(2);

/// What [`StateStore::update`] does with the value it was shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateChange {
    /// Leaves it as it is; nothing is written.
    Keep,
    /// Stores this in its place.
    Save(Vec<u8>),
    /// Removes it.
    Remove,
    /// Sets it aside, as [`StateStore::quarantine`] does.
    SetAside,
}

thread_local! {
    /// Whether this thread is writing to a store, so inside an
    /// [`StateStore::update`]'s `change` when it asks to again.
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

/// This thread writes to a store until it is dropped.
pub(crate) struct Writing(());

impl Writing {
    /// # Errors
    ///
    /// This thread is writing to a store already: a `change` called back
    /// into one, which would wait for itself.
    pub(crate) fn enter() -> Result<Self, ServiceError> {
        if WRITING.replace(true) {
            return Err(ServiceError::new(
                "a state store was written to from inside the `change` of `StateStore::update`",
            ));
        }
        Ok(Self(()))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.set(false);
    }
}

/// Another writer had the store for all of [`WRITER_WAIT`].
pub(crate) fn busy() -> ServiceError {
    ServiceError::new(format!(
        "another writer kept the state store locked for {} s; nothing was written",
        WRITER_WAIT.as_secs()
    ))
}

/// Durable key-value storage for persisted state.
///
/// Synchronous, unlike [`crate::StorageService`]: state is read while a
/// component renders, which cannot wait. It is also read rarely (once per
/// key per run) and written in batches (see the module documentation), so
/// a synchronous store costs nothing an asynchronous one would save.
///
/// Keys are arbitrary UTF-8; a store maps them to its medium however it
/// likes (the hosts' file store names a file by a hash of the key, and keeps
/// the key in it).
///
/// Several windows, and several processes, can share one store. A value
/// computed from the stored one (a list with an item added) goes through
/// [`Self::update`]; a [`Self::load`] and a [`Self::save`] lose what another
/// writer saved between the two.
pub trait StateStore: Send + Sync {
    /// The bytes stored under `key`, or `None` if nothing is.
    ///
    /// # Errors
    ///
    /// The medium could not be read.
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError>;

    /// [`Self::load`] with a second argument that is told of a loss the value
    /// does not show: what was stored last was damaged, and this is the value
    /// before it. What it is told goes into the application's log, so it says
    /// where the damaged one is kept and nothing of what is in it. The next
    /// flush names the key with it, as every report of a flush does.
    ///
    /// A [`Persisted`](crate::Persisted) value loads through this. The
    /// default reports nothing, which is right for a store that never answers
    /// with an older value. A store that wraps another calls the other's.
    ///
    /// # Errors
    ///
    /// As [`Self::load`].
    fn load_reporting(
        &self,
        key: &str,
        _report: &mut dyn FnMut(ServiceError),
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        self.load(key)
    }

    /// Stores `value` under `key`, replacing what was there.
    ///
    /// # Errors
    ///
    /// The medium could not be written.
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError>;

    /// Removes `key`, if it is stored.
    ///
    /// # Errors
    ///
    /// The medium could not be written.
    fn remove(&self, key: &str) -> Result<(), ServiceError>;

    /// Shows `change` the value stored under `key` and does what it returns,
    /// as **one step**: no other `update`, `save`, `remove`, or `quarantine`
    /// of `key` comes between the two, from any thread or any process that
    /// shares the store.
    ///
    /// `change` is called at most once, and has been called when this is
    /// `Ok`. When this is an error the stored value is what it was, except
    /// where a write failed so late that it may have been made (as for
    /// [`Self::save`]): a change made again must do no harm.
    ///
    /// `change` runs while others wait, so it only computes. It must not
    /// call back into a state store: the stores here answer an `update`,
    /// `save`, `remove`, or `quarantine` made from it, of any key or store,
    /// with an error, never by waiting for themselves.
    ///
    /// There is no default: loading and then saving is not one step, and a
    /// store that did so would lose writes in silence. **A store that cannot
    /// keep the promise returns an error** and calls nothing. A store that
    /// wraps another calls the other's `update`.
    ///
    /// # Errors
    ///
    /// As [`Self::load`] and [`Self::save`]; another writer did not finish in
    /// time; `change` called back into a store; or this store cannot make a
    /// change in one step.
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError>;

    /// Sets the value under `key` aside, where nothing reads it but nothing
    /// deletes it either, so `key` then reads as nothing stored: what
    /// happens to a value its component can no longer read (its type
    /// changed shape), so that the next write does not destroy it.
    ///
    /// The default refuses, which keeps the value where it is and every
    /// write to `key` refused: a store that cannot set a value aside never
    /// loses it either.
    ///
    /// # Errors
    ///
    /// The value could not be moved, or this store cannot set values aside.
    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        Err(ServiceError::new(format!("this state store cannot set `{key}` aside")))
    }
}

/// A [`StateStore`] in memory, shared by its clones.
///
/// Useful in tests — two `Application`s built one after the other with
/// clones of the same store see each other's state, exactly as two runs of
/// a program see the same files — and for applications that want the
/// persistence API without persistence.
///
/// # Example
///
/// ```
/// use rustnative_core::{MemoryStateStore, StateStore};
///
/// let store = MemoryStateStore::new();
/// let same = store.clone();
/// store.save("greeting", b"hello")?;
/// assert_eq!(same.load("greeting")?.as_deref(), Some(&b"hello"[..]));
/// # Ok::<(), rustnative_core::ServiceError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct MemoryStateStore {
    values: Arc<Lock<HashMap<String, Vec<u8>>>>,
    quarantined: Arc<Lock<HashMap<String, Vec<u8>>>>,
    /// Held by whoever writes, for the whole of an update.
    // ponytail: one for every key; one a key if writers ever wait on it.
    writer: Arc<Lock<()>>,
}

impl MemoryStateStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `write` while no one else writes.
    fn writing<T>(&self, write: impl FnOnce() -> T) -> Result<T, ServiceError> {
        let _writing = Writing::enter()?;
        let _turn = self.writer.try_lock_for(WRITER_WAIT).ok_or_else(busy)?;
        Ok(write())
    }

    fn put(&self, key: &str, value: Vec<u8>) {
        self.values.lock().insert(key.to_owned(), value);
    }

    fn take(&self, key: &str) -> Option<Vec<u8>> {
        self.values.lock().remove(key)
    }

    fn put_aside(&self, key: &str) {
        if let Some(value) = self.take(key) {
            self.quarantined.lock().insert(key.to_owned(), value);
        }
    }

    /// Every stored key, sorted — for tests asserting what was written.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        let mut keys = self.values.lock().keys().cloned().collect::<Vec<_>>();
        keys.sort();
        keys
    }

    /// The value last set aside under `key` ([`StateStore::quarantine`]).
    #[must_use]
    pub fn quarantined(&self, key: &str) -> Option<Vec<u8>> {
        self.quarantined.lock().get(key).cloned()
    }
}

impl StateStore for MemoryStateStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Ok(self.values.lock().get(key).cloned())
    }

    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.writing(|| self.put(key, value.to_vec()))
    }

    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.writing(|| drop(self.take(key)))
    }

    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.writing(|| {
            // Its own statement: `change` may load, which locks the values.
            let stored = self.values.lock().get(key).cloned();
            match change(stored.as_deref()) {
                StateChange::Keep => {}
                StateChange::Save(value) => self.put(key, value),
                StateChange::Remove => drop(self.take(key)),
                StateChange::SetAside => self.put_aside(key),
            }
        })
    }

    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        self.writing(|| self.put_aside(key))
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::lock::call_out;

    // E.2 beyond the scheduler (U35 fix round 1, review L2)
    #[test]
    fn a_wake_sent_while_a_state_store_is_written_is_caught() {
        let store = MemoryStateStore::new();
        let mut caught = false;
        store
            .update("key", &mut |_| {
                caught = std::panic::catch_unwind(|| call_out("a wake")).is_err();
                StateChange::Keep
            })
            .unwrap();
        assert!(caught, "the store's lock is one `call_out` sees");
        call_out("the store let go");
    }
}
