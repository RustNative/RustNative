//! The write buffer between components and a [`StateStore`], and the typed
//! handle a component reads and writes through.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::store::StateStore;
use crate::services::ServiceError;

/// One window's buffered view of the state store: what has been read (so a
/// key is loaded from the medium once per run), and what has been written
/// and not yet flushed.
///
/// A key whose load failed is *unreadable*, which is not the same as
/// absent: its component was given its default without knowing what is
/// stored, so a write to it is refused rather than allowed to replace the
/// real value (L3-F17), and the load is tried again on every read until it
/// succeeds. Every such failure, and every value set aside because it no
/// longer deserializes, is reported by the next [`Self::flush`].
#[derive(Default)]
pub(crate) struct StateCache {
    store: Option<Arc<dyn StateStore>>,
    /// What each key read as or was written as; `None` is nothing stored.
    values: HashMap<String, Option<Vec<u8>>>,
    unreadable: BTreeSet<String>,
    dirty: BTreeSet<String>,
    /// What went wrong since the last flush, one report per key.
    problems: BTreeMap<String, ServiceError>,
}

impl fmt::Debug for StateCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateCache")
            .field("store", &self.store.is_some())
            .field("cached", &self.values.len())
            .field("unreadable", &self.unreadable)
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl StateCache {
    pub(crate) fn new(store: Option<Arc<dyn StateStore>>) -> Self {
        Self { store, ..Self::default() }
    }

    /// Loads `key` from the store into the cache, or marks it unreadable.
    fn load(&mut self, key: &str) -> Option<Vec<u8>> {
        let loaded = self.store.as_ref().map_or(Ok(None), |store| store.load(key));
        match loaded {
            Ok(value) => {
                self.unreadable.remove(key);
                self.values.insert(key.to_owned(), value.clone());
                value
            }
            Err(error) => {
                // ponytail: a key that stays unreadable is loaded again on
                // every read (once per render of its component).
                if self.unreadable.insert(key.to_owned()) {
                    self.report(
                        key,
                        format!(
                            "persisted state `{key}` could not be read, so its default is shown \
                             and writes to it are refused: {error}"
                        ),
                    );
                }
                None
            }
        }
    }

    /// The bytes under `key`: the buffered value if there is one, otherwise
    /// the store's (read once, then remembered). An unreadable key reads as
    /// nothing, so its component shows its default rather than failing.
    fn read(&mut self, key: &str) -> Option<Vec<u8>> {
        match self.values.get(key) {
            Some(value) => value.clone(),
            None => self.load(key),
        }
    }

    fn write(&mut self, key: &str, value: Option<Vec<u8>>) {
        if self.unreadable.contains(key) {
            // The value was computed from a default shown in place of what
            // is stored: refused. Loading again lets the next render show
            // the real value, after which writes go through.
            self.load(key);
            self.report(
                key,
                format!(
                    "a write to persisted state `{key}` was refused: what is stored could not be \
                     read, and the write would have replaced it unseen"
                ),
            );
            return;
        }
        if self.values.get(key) == Some(&value) {
            return;
        }
        self.values.insert(key.to_owned(), value);
        self.dirty.insert(key.to_owned());
    }

    /// Sets the stored value of `key` aside because it is unusable
    /// (`why`), so it is kept and reported, and `key` reads as nothing.
    fn set_aside(&mut self, key: &str, why: &str) {
        if self.dirty.contains(key) {
            // Bytes this run wrote and has not stored: nothing to keep.
            return;
        }
        let outcome = self.store.as_ref().map_or(Ok(()), |store| store.quarantine(key));
        let report = match outcome {
            Ok(()) => {
                self.values.insert(key.to_owned(), None);
                format!("persisted state `{key}` {why}; it was set aside and the default applies")
            }
            Err(error) => {
                self.unreadable.insert(key.to_owned());
                self.values.remove(key);
                format!(
                    "persisted state `{key}` {why}, and could not be set aside ({error}); \
                     writes to it are refused"
                )
            }
        };
        self.report(key, report);
    }

    fn report(&mut self, key: &str, problem: String) {
        self.problems.insert(key.to_owned(), ServiceError::new(problem));
    }

    /// Whether there are writes not yet in the store.
    pub(crate) fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Writes every buffered change to the store.
    ///
    /// A key whose write fails stays buffered, so the next flush tries it
    /// again; the first error is reported after every other key has been
    /// attempted, so one bad key does not hold back the rest. A load that
    /// failed, a refused write, or a value set aside since the last flush
    /// is reported here too, first.
    pub(crate) fn flush(&mut self) -> Result<(), ServiceError> {
        let mut first_error = std::mem::take(&mut self.problems).into_values().next();
        let Some(store) = self.store.clone() else {
            // Nowhere to write to: the buffer *is* the storage.
            self.dirty.clear();
            return first_error.map_or(Ok(()), Err);
        };
        for key in std::mem::take(&mut self.dirty) {
            let outcome = match self.values.get(&key) {
                Some(Some(value)) => store.save(&key, value),
                Some(None) | None => store.remove(&key),
            };
            if let Err(error) = outcome {
                self.dirty.insert(key);
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// A value a component keeps across runs (see [`crate::persistence`]).
///
/// Obtained from [`crate::ComponentContext::persisted`] on each render; the
/// handle is cheap and may be stored in the component for use in `update`.
///
/// # Example
///
/// ```
/// use std::sync::Arc;
///
/// use rustnative_core::{
///     Application, Component, ComponentContext, Event, MemoryStateStore, Node, NodeId,
///     Persisted, Services, Size, Window,
/// };
///
/// struct Counter {
///     count: Option<Persisted<u32>>,
/// }
///
/// impl Component for Counter {
///     type Props = ();
///     type Message = ();
///     fn new((): ()) -> Self { Self { count: None } }
///     fn props(&self) -> &() { &() }
///     fn set_props(&mut self, (): ()) {}
///     fn view(&self) -> Node { Node::label("unused", "") }
///
///     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
///         let count = context.persisted("count", 0u32);
///         let label = Node::button("add", format!("Clicked {} times", count.get()));
///         self.count = Some(count);
///         label
///     }
///
///     fn update(&mut self, event: Event) {
///         if let (Event::Click { .. }, Some(count)) = (event, &self.count) {
///             count.set(&(count.get() + 1));
///         }
///     }
/// }
///
/// let store = MemoryStateStore::new();
/// let run = |store: &MemoryStateStore| {
///     let services = Services::default().with_state_store(Arc::new(store.clone()));
///     Application::with_services(Counter::new(()), Window::new("c", Size::new(200, 80)), services)
/// };
///
/// let mut first = run(&store);
/// first.dispatch(Event::Click { target: NodeId::from_key("add") });
/// first.flush_state()?; // what the backend does before exiting
/// drop(first);
///
/// // A second run starts where the first left off.
/// let second = run(&store);
/// let Node::Button(button) = second.view() else { panic!("a button") };
/// assert_eq!(button.text(), "Clicked 1 times");
///
/// // The restored button, in markup:
/// assert_eq!(rustnative_core::rsx! { <Button key="add" text="Clicked 1 times" /> }, second.view());
/// # Ok::<(), rustnative_core::ServiceError>(())
/// ```
pub struct Persisted<T> {
    key: String,
    default: T,
    cache: Rc<RefCell<StateCache>>,
}

impl<T: Clone> Clone for Persisted<T> {
    fn clone(&self) -> Self {
        Self { key: self.key.clone(), default: self.default.clone(), cache: Rc::clone(&self.cache) }
    }
}

impl<T: fmt::Debug> fmt::Debug for Persisted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Persisted")
            .field("key", &self.key)
            .field("default", &self.default)
            .finish_non_exhaustive()
    }
}

impl<T> PartialEq for Persisted<T> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && Rc::ptr_eq(&self.cache, &other.cache)
    }
}

impl<T: Serialize + DeserializeOwned + Clone> Persisted<T> {
    pub(crate) fn new(key: String, default: T, cache: Rc<RefCell<StateCache>>) -> Self {
        Self { key, default, cache }
    }

    /// The full key this value is stored under: the owning component's key
    /// path, then the key it chose.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The current value, or the default if none was ever saved.
    ///
    /// What is stored but no longer deserializes as `T` (its type changed
    /// shape between versions) is set aside with
    /// [`crate::StateStore::quarantine`], kept rather than overwritten, and
    /// reported by the next flush; the default applies. What could not be
    /// read at all also reads as the default, and writes to it are refused
    /// until a read succeeds (see [`crate::persistence`]).
    #[must_use]
    pub fn get(&self) -> T {
        let mut cache = self.cache.borrow_mut();
        let Some(bytes) = cache.read(&self.key) else { return self.default.clone() };
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                cache.set_aside(&self.key, &format!("no longer deserializes ({error})"));
                self.default.clone()
            }
        }
    }

    /// Replaces the value. Buffered: written to the store at the next
    /// flush, not now.
    ///
    /// A value that cannot be serialized (a map with non-string keys, say)
    /// is not stored; the previous value stays, and the next flush reports
    /// it.
    pub fn set(&self, value: &T) {
        let mut cache = self.cache.borrow_mut();
        match serde_json::to_vec(value) {
            Ok(bytes) => cache.write(&self.key, Some(bytes)),
            Err(error) => cache.report(
                &self.key,
                format!("persisted state `{}` could not be serialized: {error}", self.key),
            ),
        }
    }

    /// Changes the value in place.
    pub fn update(&self, change: impl FnOnce(&mut T)) {
        let mut value = self.get();
        change(&mut value);
        self.set(&value);
    }

    /// Forgets the saved value, so the default applies again.
    pub fn clear(&self) {
        self.cache.borrow_mut().write(&self.key, None);
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::MemoryStateStore;
    use super::*;

    fn cache(store: &MemoryStateStore) -> Rc<RefCell<StateCache>> {
        Rc::new(RefCell::new(StateCache::new(Some(Arc::new(store.clone())))))
    }

    #[test]
    fn writes_are_buffered_until_flushed() {
        let store = MemoryStateStore::new();
        let value = Persisted::new("a/count".to_owned(), 0u32, cache(&store));
        value.set(&5);
        assert_eq!(value.get(), 5, "the buffer answers reads");
        assert!(store.keys().is_empty(), "nothing reached the store yet");
        value.cache.borrow_mut().flush().unwrap();
        assert_eq!(store.load("a/count").unwrap().as_deref(), Some(&b"5"[..]));
    }

    // L3-F18: the default applies, but what was stored is kept aside and
    // reported, and a later write cannot replace it.
    #[test]
    fn a_value_that_no_longer_deserializes_is_quarantined_and_reported() {
        let store = MemoryStateStore::new();
        store.save("a/name", b"\"a string, not a number\"").unwrap();
        let value = Persisted::new("a/name".to_owned(), 7u32, cache(&store));
        assert_eq!(value.get(), 7);
        assert_eq!(
            store.quarantined("a/name").as_deref(),
            Some(&b"\"a string, not a number\""[..]),
            "kept, not lost"
        );
        let reported = value.cache.borrow_mut().flush().unwrap_err();
        assert!(reported.to_string().contains("a/name"), "{reported}");
        value.set(&8);
        value.cache.borrow_mut().flush().unwrap();
        assert_eq!(store.load("a/name").unwrap().as_deref(), Some(&b"8"[..]));
        assert!(store.quarantined("a/name").is_some(), "still kept");
    }

    #[test]
    fn clearing_removes_the_key_from_the_store() {
        let store = MemoryStateStore::new();
        store.save("a/x", b"1").unwrap();
        let value = Persisted::new("a/x".to_owned(), 0u8, cache(&store));
        value.clear();
        assert_eq!(value.get(), 0);
        value.cache.borrow_mut().flush().unwrap();
        assert_eq!(store.keys(), [] as [&str; 0]);
    }

    #[test]
    fn writing_what_is_already_there_is_not_a_change() {
        let store = MemoryStateStore::new();
        store.save("a/x", b"3").unwrap();
        let value = Persisted::new("a/x".to_owned(), 0u8, cache(&store));
        let _ = value.get();
        value.set(&3);
        assert!(!value.cache.borrow().is_dirty(), "nothing to write back");
    }

    struct FailingOnce {
        inner: MemoryStateStore,
        failed: std::sync::atomic::AtomicBool,
    }

    impl StateStore for FailingOnce {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(ServiceError::new("disk full"));
            }
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.inner.remove(key)
        }
    }

    #[test]
    fn a_failed_write_stays_buffered_for_the_next_flush() {
        let inner = MemoryStateStore::new();
        let store = Arc::new(FailingOnce { inner: inner.clone(), failed: false.into() });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        Persisted::new("k".to_owned(), 0u8, Rc::clone(&cache)).set(&9);
        assert!(cache.borrow_mut().flush().is_err());
        assert!(cache.borrow().is_dirty(), "not lost");
        cache.borrow_mut().flush().unwrap();
        assert_eq!(inner.load("k").unwrap().as_deref(), Some(&b"9"[..]));
    }

    /// A store whose first `load` fails, as a file an antivirus scanner
    /// holds open does.
    struct UnreadableOnce {
        inner: MemoryStateStore,
        failed: std::sync::atomic::AtomicBool,
    }

    impl StateStore for UnreadableOnce {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(ServiceError::new("the file is locked"));
            }
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.inner.remove(key)
        }
    }

    // L3-F17
    #[test]
    fn a_failed_load_never_lets_a_write_replace_what_is_stored() {
        let inner = MemoryStateStore::new();
        inner.save("k", b"41").unwrap();
        let store = Arc::new(UnreadableOnce { inner: inner.clone(), failed: false.into() });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        let value = Persisted::new("k".to_owned(), 0u32, Rc::clone(&cache));
        assert_eq!(value.get(), 0, "unreadable: the component renders its default");
        value.set(&1);
        assert!(cache.borrow_mut().flush().is_err(), "the refused write is reported");
        assert_eq!(inner.load("k").unwrap().as_deref(), Some(&b"41"[..]), "the original stays");
        assert_eq!(value.get(), 41, "the load is retried");
        value.update(|count| *count += 1);
        cache.borrow_mut().flush().unwrap();
        assert_eq!(inner.load("k").unwrap().as_deref(), Some(&b"42"[..]));
    }
}
