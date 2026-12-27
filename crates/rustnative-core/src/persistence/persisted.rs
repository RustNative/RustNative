//! The write buffer between components and a [`StateStore`], and the typed
//! handle a component reads and writes through.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::schedule::{SAVE_DELAY, Waiting};
use super::store::{StateChange, StateStore, busy};
use crate::contracts::ServiceError;

/// One window's buffered view of the state store: what has been read (so a
/// key is loaded from the medium once per run), and what has been written
/// and not yet flushed.
///
/// A key whose load failed is *unreadable*, which is not the same as
/// absent: its component was given its default without knowing what is
/// stored, so a write to it is refused rather than allowed to replace the
/// real value (L3-F17), and the load is tried again on every read until it
/// succeeds. A key whose stored bytes no longer deserialize and could not
/// be set aside is *undecodable*: its writes are refused until a read
/// deserializes or the bytes are set aside. Every such failure, every value
/// set aside, and every value the store lost ([`StateStore::load_reporting`])
/// is reported by the next [`Self::flush`].
#[derive(Default)]
pub(crate) struct StateCache {
    store: Option<Arc<dyn StateStore>>,
    /// What each key read as or was written as; `None` is nothing stored.
    values: HashMap<String, Option<Vec<u8>>>,
    unreadable: BTreeSet<String>,
    undecodable: BTreeSet<String>,
    /// What is not known to be in the store, and when it goes there.
    dirty: BTreeMap<String, Waiting>,
    /// What went wrong since the last flush, one report per key.
    problems: BTreeMap<String, ServiceError>,
    /// The key path root state is now under, and the one it was under
    /// before keys were window state keys (the root type's name): a key
    /// absent under the new root is read once from the old one (L3-F10).
    legacy: Option<(String, String)>,
    /// New key → the old key its value was read from, removed once the
    /// value is saved under the new one, and the value read.
    migrated: BTreeMap<String, (String, Vec<u8>)>,
    /// Why this window's values are not persisted although the application
    /// has a store: reported the first time one is used.
    unpersisted: Option<String>,
    /// The writes [`Self::take_writes`] gave out, until they are settled.
    writing: Option<Writing>,
}

/// Writes being made away from the cache they were buffered in.
struct Writing {
    keys: BTreeMap<String, Waiting>,
    /// What was made of them; closed without an answer if the store panicked.
    made: mpsc::Receiver<StateCache>,
    /// When to look what became of them.
    look: Duration,
}

/// Buffered writes taken from an application, to be made on any thread by
/// [`Self::write`]. Until they are, every flush of that application waits.
#[must_use = "the writes are made by `write`"]
#[derive(Debug)]
pub(crate) struct StateWrites(Vec<(StateCache, mpsc::Sender<StateCache>)>);

impl StateWrites {
    pub(crate) fn new(
        parts: impl IntoIterator<Item = (StateCache, mpsc::Sender<StateCache>)>,
    ) -> Option<Self> {
        let parts = parts.into_iter().collect::<Vec<_>>();
        (!parts.is_empty()).then_some(Self(parts))
    }

    /// Makes the writes, in the order [`crate::Application::flush_state`]
    /// would.
    ///
    /// # Errors
    ///
    /// The first write that failed. The rest were made, and the failed ones
    /// wait again.
    pub(crate) fn write(self) -> Result<(), ServiceError> {
        let mut first_error = None;
        for (mut part, made) in self.0 {
            if let Err(error) = part.flush() {
                first_error.get_or_insert(error);
            }
            // Refused only when the application has gone.
            drop(made.send(part));
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl fmt::Debug for StateCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateCache")
            .field("store", &self.store.is_some())
            .field("cached", &self.values.len())
            .field("unreadable", &self.unreadable)
            .field("undecodable", &self.undecodable)
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl StateCache {
    pub(crate) fn new(store: Option<Arc<dyn StateStore>>) -> Self {
        Self { store, ..Self::default() }
    }

    /// A cache that also reads, once, what an earlier version stored under
    /// the key path root `old` for a key now under `new`.
    pub(crate) fn with_legacy_root(mut self, new: String, old: String) -> Self {
        self.legacy = Some((new, old));
        self
    }

    /// A cache with no store, for a window that cannot persist (`why`),
    /// reported the first time one of its components uses a value.
    pub(crate) fn unpersisted(why: String) -> Self {
        Self { unpersisted: Some(why), ..Self::default() }
    }

    /// Loads `key` from the store into the cache, or marks it unreadable.
    fn load(&mut self, key: &str) -> Option<Vec<u8>> {
        let loaded = self.load_stored(key);
        let loaded = match loaded {
            Ok(None) => self.load_legacy(key),
            other => other,
        };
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
                        ServiceError::new(format!(
                            "persisted state `{key}` could not be read, so its default is shown \
                             and writes to it are refused: {error}"
                        ))
                        .with_source(error),
                    );
                }
                None
            }
        }
    }

    /// What the store has under `key`. A loss it tells of on the way is
    /// reported.
    fn load_stored(&mut self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        let Some(store) = self.store.clone() else { return Ok(None) };
        store.load_reporting(key, &mut |lost| {
            let said = format!("persisted state `{key}` lost its last change: {lost}");
            self.report(key, ServiceError::new(said).with_source(lost));
        })
    }

    /// What an earlier version stored for `key` under the legacy root; a
    /// value found is buffered under `key`, so the next flush saves it there
    /// and then removes the old key.
    fn load_legacy(&mut self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        let Some((new, old)) = &self.legacy else { return Ok(None) };
        let Some(rest) = key.strip_prefix(new.as_str()) else { return Ok(None) };
        if !(rest.starts_with('/') || rest.starts_with('#')) {
            return Ok(None);
        }
        let old_key = format!("{old}{rest}");
        let Some(value) = self.load_stored(&old_key)? else { return Ok(None) };
        self.dirty.entry(key.to_owned()).or_default().change();
        self.migrated.insert(key.to_owned(), (old_key, value.clone()));
        Ok(Some(value))
    }

    /// Reports, once, that this window does not persist.
    fn note_unpersisted(&mut self) {
        if let Some(why) = self.unpersisted.take() {
            // Not under the value's key, where the next report of the value
            // would replace it.
            self.report(&why.clone(), ServiceError::new(why));
        }
    }

    /// The bytes under `key`: the buffered value if there is one, otherwise
    /// the store's (read once, then remembered). An unreadable key reads as
    /// nothing, so its component shows its default rather than failing.
    fn read(&mut self, key: &str) -> Option<Vec<u8>> {
        self.note_unpersisted();
        match self.values.get(key) {
            Some(value) => value.clone(),
            None => self.load(key),
        }
    }

    fn write(&mut self, key: &str, value: Option<Vec<u8>>) {
        self.note_unpersisted();
        if self.unreadable.contains(key) || self.undecodable.contains(key) {
            // The value was computed from a default shown in place of what
            // is stored: refused. Loading an unreadable key again lets the
            // next render show the real value, after which writes go
            // through; an undecodable one stays refused until it decodes
            // or is set aside.
            if self.unreadable.contains(key) {
                self.load(key);
            }
            self.report(
                key,
                ServiceError::new(format!(
                    "a write to persisted state `{key}` was refused: what is stored could not be \
                     read, and the write would have replaced it unseen"
                )),
            );
            return;
        }
        if self.values.get(key) == Some(&value) {
            return;
        }
        self.values.insert(key.to_owned(), value);
        self.dirty.entry(key.to_owned()).or_default().change();
    }

    /// `key`'s stored value deserialized: writes to it are allowed again.
    fn decoded(&mut self, key: &str) {
        self.undecodable.remove(key);
    }

    /// Sets the stored value of `key` aside because it is unusable
    /// (`why`), so it is kept and reported, and `key` reads as nothing.
    fn set_aside(&mut self, key: &str, why: &str) {
        // Not while a write to the same key is on its way.
        self.settle(true);
        if self.dirty.contains_key(key) && !self.migrated.contains_key(key) {
            // Bytes this run wrote and has not stored: nothing to keep.
            return;
        }
        let mut replaced = false;
        let outcome = self.store.as_ref().map_or(Ok(()), |store| {
            // A migrated value is still only under its old key.
            let stored_under = self.migrated.get(key).map_or(key, |(old_key, _)| old_key);
            let read = self.values.get(key).and_then(Option::as_deref);
            store.update(stored_under, &mut |stored| {
                // Another process may have stored one that can be read since.
                replaced = stored.is_some() && stored != read;
                if replaced { StateChange::Keep } else { StateChange::SetAside }
            })
        });
        let report = match outcome {
            Ok(()) if replaced => {
                // Read again at the next render.
                self.values.remove(key);
                self.dirty.remove(key);
                self.migrated.remove(key);
                return;
            }
            Ok(()) => {
                self.values.insert(key.to_owned(), None);
                self.dirty.remove(key);
                self.migrated.remove(key);
                self.undecodable.remove(key);
                ServiceError::new(format!(
                    "persisted state `{key}` {why}; it was set aside and the default applies"
                ))
            }
            Err(error) => {
                self.undecodable.insert(key.to_owned());
                self.dirty.remove(key);
                self.migrated.remove(key);
                ServiceError::new(format!(
                    "persisted state `{key}` {why}, and could not be set aside ({error}); \
                     writes to it are refused"
                ))
                .with_source(error)
            }
        };
        self.report(key, report);
    }

    /// A window opens again on the buffer that the one before it left: only
    /// what is not known to be stored counts. Everything else is read again,
    /// as another process may have changed it, and what could not be read is
    /// refused and reported only if it still cannot be.
    pub(crate) fn reopen(&mut self) {
        let Self { values, dirty, writing, unreadable, undecodable, .. } = self;
        unreadable.clear();
        undecodable.clear();
        values.retain(|key, _| {
            dirty.contains_key(key)
                || writing.as_ref().is_some_and(|writing| writing.keys.contains_key(key))
        });
    }

    fn report(&mut self, key: &str, problem: ServiceError) {
        self.problems.insert(key.to_owned(), problem);
    }

    /// Whether there are writes not yet known to be in the store.
    pub(crate) fn is_dirty(&self) -> bool {
        !self.dirty.is_empty() || self.writing.is_some()
    }

    /// When something here has to be done next: a value saved, or a look at
    /// what became of the writes taken before. `None` when nothing waits.
    pub(crate) fn next_save(&mut self, now: Duration) -> Option<Duration> {
        self.settle(false);
        if self.store.is_none() && self.problems.is_empty() {
            // Nowhere to write to: the buffer *is* the storage.
            self.dirty.clear();
        }
        // Also while others are being written, so that what changes then
        // does not wait longer.
        let due = self.dirty.values_mut().map(|waiting| waiting.due(now)).min();
        let Some(writing) = &mut self.writing else { return due };
        if writing.look <= now {
            writing.look = now.saturating_add(SAVE_DELAY);
        }
        Some(writing.look)
    }

    /// Takes the buffered writes once one of them is due, to be made without
    /// this cache: a part of it with what they need. `None` when none is, or
    /// the writes taken before are still being made: there is one set at a
    /// time, so an older value never follows a newer one into the store.
    pub(crate) fn take_writes(&mut self, now: Duration) -> Option<(Self, mpsc::Sender<Self>)> {
        let due = self.next_save(now)? <= now;
        if !due || self.writing.is_some() {
            return None;
        }
        let (keys, later) = std::mem::take(&mut self.dirty)
            .into_iter()
            .partition::<BTreeMap<_, _>, _>(|(_, waiting)| waiting.goes_along(now));
        self.dirty = later;
        let mut part = Self {
            store: self.store.clone(),
            problems: std::mem::take(&mut self.problems),
            ..Self::default()
        };
        for key in keys.keys() {
            if let Some(value) = self.values.get(key) {
                part.values.insert(key.clone(), value.clone());
            }
            if let Some(old_key) = self.migrated.get(key) {
                part.migrated.insert(key.clone(), old_key.clone());
            }
        }
        part.dirty.clone_from(&keys);
        let (sender, made) = mpsc::channel();
        self.writing = Some(Writing { keys, made, look: now.saturating_add(SAVE_DELAY) });
        Some((part, sender))
    }

    /// Takes back what came of the writes given out, and with `wait` waits
    /// for it: what could not be stored is buffered again. `false` while
    /// they are still being made.
    fn settle(&mut self, wait: bool) -> bool {
        let Some(writing) = self.writing.take() else { return true };
        let made = if wait {
            writing.made.recv().ok()
        } else {
            match writing.made.try_recv() {
                Ok(part) => Some(part),
                Err(mpsc::TryRecvError::Disconnected) => None,
                Err(mpsc::TryRecvError::Empty) => {
                    self.writing = Some(writing);
                    return false;
                }
            }
        };
        let left = match made {
            Some(part) => {
                for key in writing.keys.keys() {
                    if !part.migrated.contains_key(key) {
                        self.migrated.remove(key);
                    }
                }
                part.dirty
            }
            // Nobody made them, though a thread was to: tried again later,
            // and not at once.
            None => writing.keys.into_iter().map(|(key, asked)| (key, asked.refuse())).collect(),
        };
        for (key, asked) in left {
            self.dirty
                .entry(key)
                .and_modify(|waiting| *waiting = waiting.after(asked))
                .or_insert(asked);
        }
        true
    }

    /// Writes every buffered change to the store, after those that
    /// [`Self::take_writes`] gave out.
    ///
    /// A key whose write fails stays buffered, so the next flush tries it
    /// again; the first error is reported after every other key has been
    /// attempted, so one bad key does not hold back the rest, nor does a
    /// store that panics, which is an error like any other. When another
    /// writer has the store, the rest stay buffered too: this runs on the UI
    /// thread, and each key would wait for that writer again. Every load
    /// that failed, write refused, value set aside, or window that does not
    /// persist since the last flush is reported first, all in one error.
    pub(crate) fn flush(&mut self) -> Result<(), ServiceError> {
        self.settle(true);
        let problems = std::mem::take(&mut self.problems);
        let messages = problems.values().map(ToString::to_string).collect::<Vec<_>>();
        let mut first_error = problems.into_values().next().map(|first| match messages.len() {
            1 => first,
            // The first of them stands for the cause.
            _ => ServiceError::new(messages.join("; ")).with_source(first),
        });
        let Some(store) = self.store.clone() else {
            // Nowhere to write to: the buffer *is* the storage.
            self.dirty.clear();
            return first_error.map_or(Ok(()), Err);
        };
        let mut keys = std::mem::take(&mut self.dirty).into_iter();
        while let Some((key, waiting)) = keys.next() {
            // The migration record is kept until the old key is gone, so a
            // failed removal is tried again with the next flush.
            let migrated = self.migrated.get(&key).cloned();
            let write = || match (self.values.get(&key), &migrated) {
                // Only moved here, not changed: what another process has
                // stored here since is newer.
                (Some(Some(value)), Some((_, read))) if value == read => {
                    store.update(&key, &mut |stored| match stored {
                        Some(_) => StateChange::Keep,
                        None => StateChange::Save(value.clone()),
                    })
                }
                (Some(Some(value)), _) => store.save(&key, value),
                (Some(None) | None, _) => store.remove(&key),
            };
            // The store is the application's. What it panicked over, and
            // what comes after that, waits here and nowhere else.
            let outcome = crate::panic::guarded("a save", true, || {
                write()?;
                migrated.as_ref().map_or(Ok(()), |(old_key, _)| store.remove(old_key))
            })
            .unwrap_or_else(|panic| {
                Err(ServiceError::new(format!("the state store panicked: {panic}"))
                    .with_source(panic))
            });
            if outcome.is_ok() {
                self.migrated.remove(&key);
            }
            if let Err(error) = outcome {
                self.dirty.insert(key, waiting.refuse());
                let held = error == busy();
                first_error.get_or_insert(error);
                if held {
                    self.dirty.extend(keys.map(|(key, waiting)| (key, waiting.put_back())));
                    break;
                }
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
        // `T`'s own code runs with the cache free: it may use another value
        // of this window.
        let bytes = self.cache.borrow_mut().read(&self.key);
        let Some(bytes) = bytes else { return self.default.clone() };
        match serde_json::from_slice(&bytes) {
            Ok(value) => {
                self.cache.borrow_mut().decoded(&self.key);
                value
            }
            Err(error) => {
                let why = crate::log::json_error(&error);
                let why = format!("no longer deserializes ({why})");
                self.cache.borrow_mut().set_aside(&self.key, &why);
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
        let bytes = serde_json::to_vec(value);
        let mut cache = self.cache.borrow_mut();
        match bytes {
            Ok(bytes) => cache.write(&self.key, Some(bytes)),
            Err(error) => cache.report(
                &self.key,
                ServiceError::new(format!(
                    "persisted state `{}` could not be serialized: {error}",
                    self.key
                )),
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

    /// All that waits, whenever it is due.
    fn taken(cache: &RefCell<StateCache>) -> Option<StateWrites> {
        cache.borrow_mut().next_save(Duration::ZERO);
        StateWrites::new(cache.borrow_mut().take_writes(Duration::MAX))
    }

    thread_local! {
        /// Another value of the window [`Counted`] is in.
        static OTHER: RefCell<Option<Persisted<u32>>> = const { RefCell::new(None) };
    }

    /// Counts in [`OTHER`] each time it is written, read, or copied.
    struct Counted(u32);

    fn count() {
        let other = OTHER.with(|other| other.borrow().clone());
        if let Some(other) = other {
            other.set(&(other.get() + 1));
        }
    }

    impl Clone for Counted {
        fn clone(&self) -> Self {
            count();
            Self(self.0)
        }
    }

    impl Serialize for Counted {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            count();
            serializer.serialize_u32(self.0)
        }
    }

    impl<'de> serde::Deserialize<'de> for Counted {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            count();
            u32::deserialize(deserializer).map(Self)
        }
    }

    #[test]
    fn a_value_may_use_another_as_it_is_written_and_read() {
        let cache = cache(&MemoryStateStore::new());
        let other = Persisted::new("a/other".to_owned(), 0_u32, Rc::clone(&cache));
        OTHER.with(|cell| cell.replace(Some(other.clone())));
        let value = Persisted::new("a/counted".to_owned(), Counted(7), cache);
        assert_eq!(value.get().0, 7, "the default, copied");
        value.set(&Counted(8));
        assert_eq!(value.get().0, 8);
        assert_eq!(other.get(), 3);
        OTHER.with(RefCell::take);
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
        // U46, after U36 N2: hosts log this, and it quoted the value.
        assert!(reported.to_string().contains("Data error at line 1"), "{reported}");
        assert!(!reported.to_string().contains("not a number"), "{reported}");
        value.set(&8);
        value.cache.borrow_mut().flush().unwrap();
        assert_eq!(store.load("a/name").unwrap().as_deref(), Some(&b"8"[..]));
        assert!(store.quarantined("a/name").is_some(), "still kept");
    }

    // L3-F18: what cannot be written is reported, and takes nothing with it.
    #[test]
    fn a_value_that_cannot_be_serialized_is_reported_and_the_last_one_stays() {
        use std::collections::BTreeMap;
        let store = MemoryStateStore::new();
        // JSON has no key that is a pair.
        let value = Persisted::new("a/cells".to_owned(), BTreeMap::new(), cache(&store));
        value.set(&BTreeMap::new());
        value.cache.borrow_mut().flush().unwrap();
        value.set(&BTreeMap::from([((1u8, 2u8), 3u8)]));
        assert_eq!(value.get(), BTreeMap::new());
        let reported = value.cache.borrow_mut().flush().unwrap_err().to_string();
        assert!(reported.contains("`a/cells` could not be serialized"), "{reported}");
        assert_eq!(store.load("a/cells").unwrap().as_deref(), Some(&b"{}"[..]));
    }

    #[test]
    fn a_buffer_opened_again_reads_again_what_it_had_no_change_of() {
        let store = MemoryStateStore::new();
        let cache = cache(&store);
        let [read, changed] =
            ["read", "changed"].map(|key| Persisted::new(key.to_owned(), 0, Rc::clone(&cache)));
        assert_eq!(read.get(), 0);
        changed.set(&1);
        cache.borrow_mut().reopen();
        store.save("read", b"2").unwrap();
        store.save("changed", b"3").unwrap();
        assert_eq!((read.get(), changed.get()), (2, 1));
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the read only primes the cache; its value is not under test"
        )]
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
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            let mut refused = Ok(());
            self.inner.update(key, &mut |stored| match change(stored) {
                StateChange::Save(_)
                    if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) =>
                {
                    refused = Err(ServiceError::new("disk full"));
                    StateChange::Keep
                }
                other => other,
            })?;
            refused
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

    /// A store that another writer has until `free`.
    struct Taken {
        inner: MemoryStateStore,
        free: std::sync::atomic::AtomicBool,
        waits: std::sync::atomic::AtomicUsize,
    }

    impl Taken {
        fn turn(&self) -> Result<(), ServiceError> {
            if self.free.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            self.waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(busy())
        }
    }

    impl StateStore for Taken {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.turn()?;
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.turn()?;
            self.inner.remove(key)
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            self.turn()?;
            self.inner.update(key, change)
        }
    }

    // U46 re-review 2 P5: every changed key waited for the other writer, two
    // seconds each, on the UI thread.
    #[test]
    fn a_flush_waits_for_another_writer_once_not_once_a_key() {
        let inner = MemoryStateStore::new();
        let store = Taken { inner: inner.clone(), free: false.into(), waits: 0.into() };
        let store = Arc::new(store);
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store.clone()))));
        for key in ["a", "b", "c"] {
            Persisted::new(key.to_owned(), 0u8, Rc::clone(&cache)).set(&9);
        }
        let error = cache.borrow_mut().flush().unwrap_err();
        assert_eq!(error, busy());
        assert_eq!(store.waits.load(std::sync::atomic::Ordering::SeqCst), 1);
        store.free.store(true, std::sync::atomic::Ordering::SeqCst);
        cache.borrow_mut().flush().unwrap();
        for key in ["a", "b", "c"] {
            assert_eq!(inner.load(key).unwrap().as_deref(), Some(&b"9"[..]), "{key} is not lost");
        }
    }

    /// A store whose saves wait to be let through, as on a slow disk.
    struct Slow {
        inner: MemoryStateStore,
        gate: std::sync::Mutex<mpsc::Receiver<()>>,
    }

    impl Slow {
        /// Until the test lets go of its end, for good.
        fn wait(&self) {
            assert_eq!(self.gate.lock().unwrap().recv(), Err(mpsc::RecvError));
        }
    }

    impl StateStore for Slow {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.wait();
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.inner.remove(key)
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            self.wait();
            self.inner.update(key, change)
        }
    }

    // U43 re-review 1
    #[test]
    #[cfg_attr(
        miri,
        ignore = "a thread waits for a `parking_lot` lock, whose system call Miri refuses"
    )]
    fn a_flush_waits_for_the_writes_given_out_and_the_newest_value_stays() {
        let inner = MemoryStateStore::new();
        let (open, gate) = mpsc::channel();
        let store = Arc::new(Slow { inner: inner.clone(), gate: gate.into() });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        let value = Persisted::new("k".to_owned(), 0u8, Rc::clone(&cache));
        value.set(&1);
        let writes = taken(&cache).expect("one write");
        let thread = std::thread::spawn(move || writes.write());
        value.set(&2);
        assert!(taken(&cache).is_none(), "one set at a time");
        assert!(cache.borrow().is_dirty());
        assert_eq!(inner.load("k").unwrap(), None, "nobody waited for the store");
        drop(open);
        cache.borrow_mut().flush().unwrap();
        assert_eq!(inner.load("k").unwrap().as_deref(), Some(&b"2"[..]));
        assert!(!cache.borrow().is_dirty());
        thread.join().unwrap().unwrap();
    }

    // U43 re-review 1
    #[test]
    fn writes_given_out_that_fail_or_are_dropped_are_buffered_again() {
        let inner = MemoryStateStore::new();
        let store = Arc::new(FailingOnce { inner: inner.clone(), failed: false.into() });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        Persisted::new("k".to_owned(), 0u8, Rc::clone(&cache)).set(&9);
        drop(taken(&cache).expect("one write"));
        let writes = taken(&cache).expect("taken again");
        assert!(writes.write().is_err());
        let writes = taken(&cache).expect("and again");
        writes.write().unwrap();
        assert!(taken(&cache).is_none());
        assert!(!cache.borrow().is_dirty(), "settled");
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
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(ServiceError::new("the file is locked"));
            }
            self.inner.update(key, change)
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

    /// A store that cannot set values aside: the trait's default.
    struct NoQuarantine(MemoryStateStore);

    impl StateStore for NoQuarantine {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            self.0.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.0.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.0.remove(key)
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            let mut refused = Ok(());
            self.0.update(key, &mut |stored| match change(stored) {
                StateChange::SetAside => {
                    refused = Err(ServiceError::new("cannot set aside"));
                    StateChange::Keep
                }
                other => other,
            })?;
            refused
        }
    }

    // L3-F18 (review I3): with no way to set a value aside, an undecodable
    // value is never overwritten, however many writes follow.
    #[test]
    fn an_undecodable_value_a_store_cannot_set_aside_is_never_overwritten() {
        let inner = MemoryStateStore::new();
        inner.save("a/n", b"\"not a number\"").unwrap();
        let store = Arc::new(NoQuarantine(inner.clone()));
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        let value = Persisted::new("a/n".to_owned(), 1u32, Rc::clone(&cache));
        assert_eq!(value.get(), 1);
        value.set(&2);
        value.set(&3);
        assert!(cache.borrow_mut().flush().is_err(), "reported");
        value.set(&4);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the failure was asserted above; this flush only retries"
        )]
        let _ = cache.borrow_mut().flush();
        assert_eq!(inner.load("a/n").unwrap().as_deref(), Some(&b"\"not a number\""[..]));
    }

    // L3-RP4: what could not be read in the window before was refused in the
    // next one too, though another process had taken it away.
    #[test]
    fn a_window_that_opens_again_judges_anew_what_could_not_be_read() {
        let inner = MemoryStateStore::new();
        inner.save("w/n", b"\"not a number\"").unwrap();
        let store = Arc::new(NoQuarantine(inner.clone()));
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        let value = Persisted::new("w/n".to_owned(), 1u32, Rc::clone(&cache));
        assert_eq!(value.get(), 1);
        assert!(cache.borrow_mut().flush().is_err(), "it could not be set aside");
        inner.remove("w/n").unwrap();
        cache.borrow_mut().reopen();
        assert_eq!(value.get(), 1);
        value.set(&2);
        cache.borrow_mut().flush().expect("nothing is there to keep");
        assert_eq!(inner.load("w/n").unwrap().as_deref(), Some(&b"2"[..]));

        let store = Arc::new(UnreadableOnce { inner, failed: false.into() });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store.clone()))));
        let value = Persisted::new("w/n".to_owned(), 1u32, Rc::clone(&cache));
        for window in ["first", "second"] {
            store.failed.store(false, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(value.get(), 1);
            assert!(cache.borrow_mut().flush().is_err(), "reported in the {window} window");
            cache.borrow_mut().reopen();
        }
        assert_eq!(value.get(), 2);
    }

    #[test]
    fn a_window_that_does_not_persist_says_so_beside_what_else_went_wrong() {
        let cache = StateCache::unpersisted("`About` does not persist".to_owned());
        let cache = Rc::new(RefCell::new(cache));
        // No key of a map in JSON.
        let value =
            Persisted::new("n".to_owned(), HashMap::<(u8, u8), u8>::new(), Rc::clone(&cache));
        assert!(value.get().is_empty());
        value.set(&HashMap::from([((1, 2), 3)]));
        let told = cache.borrow_mut().flush().unwrap_err().to_string();
        assert!(told.contains("`About` does not persist"), "{told}");
        assert!(told.contains("`n` could not be serialized"), "{told}");
    }

    // L3-F10 migration: a value saved under the root type's name is read
    // under the window's key once, then moved there.
    #[test]
    fn a_value_under_the_old_root_is_migrated_to_the_new_one() {
        let store = MemoryStateStore::new();
        store.save("app::Root/list#scroll", b"120").unwrap();
        let cache = StateCache::new(Some(Arc::new(store.clone())))
            .with_legacy_root("main".to_owned(), "app::Root".to_owned());
        let cache = Rc::new(RefCell::new(cache));
        let value = Persisted::new("main/list#scroll".to_owned(), 0u32, Rc::clone(&cache));
        assert_eq!(value.get(), 120);
        cache.borrow_mut().flush().unwrap();
        assert_eq!(store.keys(), ["main/list#scroll"], "moved, not copied");
        assert_eq!(store.load("main/list#scroll").unwrap().as_deref(), Some(&b"120"[..]));
    }

    // ERR-1
    #[test]
    fn a_load_that_failed_is_reported_with_the_stores_own_error() {
        let store = UnreadableOnce { inner: MemoryStateStore::new(), failed: false.into() };
        let cache = Rc::new(RefCell::new(StateCache::new(Some(Arc::new(store)))));
        assert_eq!(Persisted::new("k".to_owned(), 0u8, Rc::clone(&cache)).get(), 0);
        let error = cache.borrow_mut().flush().unwrap_err();
        let cause = std::error::Error::source(&error).and_then(|cause| cause.downcast_ref());
        assert_eq!(cause, Some(&ServiceError::new("the file is locked")), "{error}");
    }

    #[test]
    fn every_problem_since_the_last_flush_is_reported() {
        let store = MemoryStateStore::new();
        store.save("a", b"x").unwrap();
        store.save("b", b"y").unwrap();
        let cache = Rc::new(RefCell::new(StateCache::new(Some(Arc::new(store)))));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the read only primes the cache; its value is not under test"
        )]
        let _ = Persisted::new("a".to_owned(), 0u8, Rc::clone(&cache)).get();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the read only primes the cache; its value is not under test"
        )]
        let _ = Persisted::new("b".to_owned(), 0u8, Rc::clone(&cache)).get();
        let error = cache.borrow_mut().flush().unwrap_err().to_string();
        assert!(error.contains("`a`") && error.contains("`b`"), "{error}");
    }

    /// A store whose first `remove` fails.
    struct RemoveFailsOnce {
        inner: MemoryStateStore,
        failed: std::sync::atomic::AtomicBool,
    }

    impl StateStore for RemoveFailsOnce {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(ServiceError::new("the file is locked"));
            }
            self.inner.remove(key)
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            self.inner.update(key, change)
        }
    }

    /// A store another process saves to just after each load of it.
    struct Overtaken {
        inner: MemoryStateStore,
        saves: std::sync::Mutex<Option<(&'static str, &'static [u8])>>,
    }

    impl StateStore for Overtaken {
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
            let loaded = self.inner.load(key)?;
            if loaded.is_some() {
                if let Some((key, value)) = self.saves.lock().unwrap().take() {
                    self.inner.save(key, value)?;
                }
            }
            Ok(loaded)
        }
        fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
            self.inner.save(key, value)
        }
        fn remove(&self, key: &str) -> Result<(), ServiceError> {
            self.inner.remove(key)
        }
        fn update(
            &self,
            key: &str,
            change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
        ) -> Result<(), ServiceError> {
            self.inner.update(key, change)
        }
        fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
            self.inner.quarantine(key)
        }
    }

    #[test]
    fn a_value_another_process_stored_meanwhile_is_not_set_aside() {
        // U46 (H2, the same shape): what was set aside was whatever was
        // stored by then, not the value that did not decode.
        let inner = MemoryStateStore::new();
        inner.save("n", b"\"not a number\"").unwrap();
        let saves = std::sync::Mutex::new(Some(("n", &b"7"[..])));
        let store = Arc::new(Overtaken { inner: inner.clone(), saves });
        let cache = Rc::new(RefCell::new(StateCache::new(Some(store))));
        let value = Persisted::new("n".to_owned(), 0u32, Rc::clone(&cache));
        assert_eq!(value.get(), 0);
        assert_eq!(inner.quarantined("n"), None);
        assert_eq!(value.get(), 7, "read again");
    }

    #[test]
    fn a_value_moved_to_its_new_key_does_not_replace_a_newer_one_there() {
        // U46 (H2, the same shape): another process moved it first, and has
        // changed it since.
        let inner = MemoryStateStore::new();
        inner.save("app::Root#n", b"5").unwrap();
        let saves = std::sync::Mutex::new(Some(("main#n", &b"6"[..])));
        let store = Arc::new(Overtaken { inner: inner.clone(), saves });
        let cache = StateCache::new(Some(store))
            .with_legacy_root("main".to_owned(), "app::Root".to_owned());
        let cache = Rc::new(RefCell::new(cache));
        assert_eq!(Persisted::new("main#n".to_owned(), 0u32, Rc::clone(&cache)).get(), 5);
        cache.borrow_mut().flush().unwrap();
        assert_eq!(inner.load("main#n").unwrap().as_deref(), Some(&b"6"[..]));
        assert_eq!(inner.keys(), ["main#n"], "the old key is gone");
    }

    #[test]
    fn a_failed_removal_of_the_old_key_is_tried_again() {
        let inner = MemoryStateStore::new();
        inner.save("app::Root#n", b"5").unwrap();
        let store = Arc::new(RemoveFailsOnce { inner: inner.clone(), failed: false.into() });
        let cache = StateCache::new(Some(store))
            .with_legacy_root("main".to_owned(), "app::Root".to_owned());
        let cache = Rc::new(RefCell::new(cache));
        assert_eq!(Persisted::new("main#n".to_owned(), 0u32, Rc::clone(&cache)).get(), 5);
        assert!(cache.borrow_mut().flush().is_err(), "the failed removal is reported");
        cache.borrow_mut().flush().unwrap();
        assert_eq!(inner.keys(), ["main#n"], "the old key went on the retry");
    }
}
