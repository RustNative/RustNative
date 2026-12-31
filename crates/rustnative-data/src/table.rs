//! Live queries over local storage (`PLAN.md` Milestone 47, `C31`).
//!
//! # The repository pattern
//!
//! The network writes to local storage; the UI reads from it. A screen
//! showing a list reads a [`LocalTable::live`] query, which re-renders it
//! whenever the rows it selects change — whoever changed them. Fetching is
//! then only a matter of keeping the table filled: a [`PagingSource`]
//! loads the pages a virtualized list needs and has not got (it fills
//! gaps), and writes them into the table. Offline, the list shows what the
//! table holds; online, it fills in.
//!
//! # When a persisted table is saved (`L8-F16`)
//!
//! A save writes the whole table: what is stored, with the rows changed since
//! the last save put in or taken out, in one step ([`StateStore::update`]).
//! So two tables under one key, in two windows or two processes, keep each
//! other's rows; of two changes to one row the last saved stays. A table does
//! not show what another saved until it is opened again. If the stored table
//! is gone, or no longer decodes, all of this one's rows are saved.
//!
//! The first change of a UI-thread turn is
//! saved before the call that made it returns; the changes after it in the
//! same turn are saved together when the turn ends, so a loop of
//! [`LocalTable::upsert`] over `N` rows writes twice, not `N` times. A
//! process killed before the turn ends loses those later changes;
//! [`LocalTable::flush`] saves them at once.
//!
//! The turn ends when its remaining tasks have run: that can be after the
//! next input and paint. When the component tree is dropped first, its tasks
//! are dropped with it, which saves too.
//!
//! A save that fails (or panics) is reported in the framework's log and still
//! owed. The next change tries again, and so does [`LocalTable::flush`], which
//! returns the error; without either it is tried again after 5 s, then after
//! pauses that double up to 30 s, and once more when the component tree is
//! dropped. Where the system ends the process without that (a Windows session
//! that ends, an Android application put away and then killed), a save refused
//! shortly before is lost: call [`LocalTable::flush`] on
//! [`Lifecycle::Suspending`](rustnative_core::Lifecycle::Suspending) and
//! [`Lifecycle::Terminating`](rustnative_core::Lifecycle::Terminating).
//!
//! A change that was refused counts from when it is saved, so it can replace a
//! later one of another table to the same row. To empty a table, remove its
//! rows, not its key in the store: a save still owed writes all of them again.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use rustnative_core::{Background, ComponentContext, ServiceError, StateStore, Store};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::mutation::{STORE_MOST, growing};
use crate::query::{LocalFuture, QueryError};
use crate::stored;

/// A row of a [`LocalTable`].
pub trait Row: Clone + PartialEq + Serialize + DeserializeOwned + 'static {
    /// Its primary key.
    fn id(&self) -> String;
}

/// A table of rows, in memory and optionally in the state store, whose
/// queries are live; see the [module documentation](self).
///
/// A persisted table saves the first change of a UI-thread turn at once and
/// the later ones together when the turn ends. A process killed before then
/// loses those later ones; call [`Self::flush`] to save them now.
pub struct LocalTable<T: Row> {
    rows: Store<BTreeMap<String, T>>,
    persist: Option<Rc<Persist<T>>>,
}

/// Where a table is kept, and whether a save is owed there.
struct Persist<T: Row> {
    rows: Store<BTreeMap<String, T>>,
    store: Arc<dyn StateStore>,
    key: String,
    background: Background,
    /// Whether the end of this turn is already awaited.
    turn: Cell<bool>,
    /// Whether a refused save already waits to be tried again.
    waits: Cell<bool>,
    /// The rows changed or removed since they were last saved.
    changed: RefCell<BTreeSet<String>>,
}

impl<T: Row> Persist<T> {
    /// Saves a change to the rows `ids` now, or with the others at the end of
    /// this turn.
    fn changed(self: &Rc<Self>, ids: impl IntoIterator<Item = String>) {
        self.changed.borrow_mut().extend(ids);
        if !self.turn.replace(true) {
            // Made before the first save, which may panic: the turn ends, and
            // what is owed is tried again, all the same.
            let end = EndOfTurn(Rc::clone(self));
            self.try_flush();
            self.background.spawn_local(async move { drop(end) });
        }
    }

    fn flush(&self) -> Result<(), ServiceError> {
        // Taken out only once saved: what was not is still owed.
        let changed = self.changed.borrow().clone();
        if changed.is_empty() {
            return Ok(());
        }
        // Never an empty stand-in for rows that did not serialize (L8-F7).
        let bytes = |rows: &BTreeMap<String, T>| {
            serde_json::to_vec(rows).map(Some).map_err(|error| ServiceError::new(error.to_string()))
        };
        stored::change(&*self.store, &self.key, decode::<T>, |stored| {
            self.rows.read(|rows| {
                let Some(mut stored) = stored else { return bytes(rows) };
                for id in &changed {
                    match rows.get(id) {
                        Some(row) => stored.insert(id.clone(), row.clone()),
                        None => stored.remove(id),
                    };
                }
                bytes(&stored)
            })
        })?;
        self.changed.borrow_mut().clear();
        Ok(())
    }

    fn try_flush(&self) {
        if let Err(error) = self.flush() {
            rustnative_core::log::error(&format!(
                "rustnative-data: could not save table {}: {error}",
                self.key
            ));
        }
    }

    /// The same, where a panic must not go on: while another unwinds, it
    /// would end the process.
    fn try_flush_contained(&self) {
        if rustnative_core::panic::catch(true, || self.try_flush()).is_err() {
            rustnative_core::log::error(&format!(
                "rustnative-data: saving table {} panicked",
                self.key
            ));
        }
    }

    /// Tries again until nothing is owed: the next change may never come.
    fn try_again_later(self: &Rc<Self>) {
        if self.changed.borrow().is_empty() || self.waits.replace(true) {
            return;
        }
        let last = LastTry(Rc::clone(self));
        self.background.spawn_local(async move {
            let persist = &last.0;
            let mut refused = 0;
            while !persist.changed.borrow().is_empty() {
                refused += 1;
                persist.background.sleep(growing(refused).min(STORE_MOST)).await;
                persist.try_flush_contained();
            }
        });
    }
}

/// The rows of a stored table.
fn decode<T: Row>(bytes: &[u8]) -> Result<BTreeMap<String, T>, String> {
    serde_json::from_slice(bytes).map_err(|error| rustnative_core::log::json_error(&error))
}

/// Saves what is owed when dropped: when the turn's task runs, or when it is
/// dropped unrun because the component tree is gone.
struct EndOfTurn<T: Row>(Rc<Persist<T>>);

impl<T: Row> Drop for EndOfTurn<T> {
    fn drop(&mut self) {
        self.0.turn.set(false);
        self.0.try_flush_contained();
        self.0.try_again_later();
    }
}

/// Saves what is still owed when dropped: when the task that tries again is
/// dropped before it could, because the component tree is gone.
struct LastTry<T: Row>(Rc<Persist<T>>);

impl<T: Row> Drop for LastTry<T> {
    fn drop(&mut self) {
        self.0.waits.set(false);
        self.0.try_flush_contained();
    }
}

impl<T: Row> Clone for LocalTable<T> {
    fn clone(&self) -> Self {
        Self { rows: self.rows.clone(), persist: self.persist.clone() }
    }
}

impl<T: Row> PartialEq for LocalTable<T> {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}

impl<T: Row> fmt::Debug for LocalTable<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalTable").field("rows", &self.rows).finish_non_exhaustive()
    }
}

impl<T: Row> LocalTable<T> {
    /// An in-memory table.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self { rows: Store::new(name, BTreeMap::new()), persist: None }
    }

    /// A table kept in `store` under `key`, loaded from it now; `background`
    /// says when a turn ends (see the [module documentation](self)).
    ///
    /// A stored table that no longer decodes (its row type changed shape)
    /// is set aside with [`StateStore::quarantine`] and the table starts
    /// empty, so the next save does not destroy it (L8-F7).
    ///
    /// # Errors
    ///
    /// The store could not be read, or the undecodable value could not be
    /// set aside: a table that would start empty and then save over the
    /// stored one is never made.
    pub fn persisted(
        name: &str,
        store: Arc<dyn StateStore>,
        key: impl Into<String>,
        background: &Background,
    ) -> Result<Self, ServiceError> {
        let key = key.into();
        let rows = match store.load(&key)? {
            None => BTreeMap::new(),
            Some(bytes) => {
                if let Ok(rows) = decode::<T>(&bytes) {
                    rows
                } else {
                    // Read again as it is set aside: another process may have
                    // stored one that decodes since.
                    let mut rows = BTreeMap::new();
                    stored::change(&*store, &key, decode::<T>, |stored| {
                        rows = stored.unwrap_or_default();
                        Ok(None)
                    })?;
                    rows
                }
            }
        };
        let rows = Store::new(name, rows);
        let persist = Persist {
            rows: rows.clone(),
            store,
            key,
            background: background.clone(),
            turn: Cell::new(false),
            waits: Cell::new(false),
            changed: RefCell::default(),
        };
        Ok(Self { rows, persist: Some(Rc::new(persist)) })
    }

    fn save(&self, ids: impl IntoIterator<Item = String>) {
        if let Some(persist) = &self.persist {
            persist.changed(ids);
        }
    }

    /// Saves the changes that are not saved yet now — before the process
    /// exits, say.
    ///
    /// # Errors
    ///
    /// The store could not be written, or the rows did not serialize; the
    /// changes are still owed.
    pub fn flush(&self) -> Result<(), ServiceError> {
        self.persist.as_ref().map_or(Ok(()), |persist| persist.flush())
    }

    /// Inserts `row`, or replaces the row with its id.
    ///
    /// Queries show it at once. A persisted table has usually stored it when
    /// this returns, or when the turn ends (see the
    /// [module documentation](self)), but the store may have refused it, which
    /// only the log says: it is known to be stored once [`Self::flush`] returned
    /// `Ok`. The same holds for [`Self::upsert_all`] and [`Self::remove`].
    pub fn upsert(&self, row: T) {
        let id = row.id();
        let changed = id.clone();
        self.rows.update(move |rows| {
            rows.insert(id, row);
        });
        self.save([changed]);
    }

    /// Inserts or replaces every row of `new`, in one update.
    pub fn upsert_all(&self, new: impl IntoIterator<Item = T>) {
        let new = new.into_iter().map(|row| (row.id(), row)).collect::<Vec<_>>();
        let changed = new.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        self.rows.update(move |rows| rows.extend(new));
        self.save(changed);
    }

    /// Removes the row with `id`.
    pub fn remove(&self, id: &str) {
        let removed = id.to_owned();
        self.rows.update(move |rows| {
            rows.remove(&removed);
        });
        self.save([id.to_owned()]);
    }

    /// The row with `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<T> {
        self.rows.read(|rows| rows.get(id).cloned())
    }

    /// How many rows it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.read(BTreeMap::len)
    }

    /// Whether it holds no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The rows `filter` keeps, in `order` — re-rendering the component
    /// rendering with `context` when, and only when, that result changes.
    /// Feed it to a virtual list.
    pub fn live<M: Send + 'static>(
        &self,
        context: &mut ComponentContext<'_, M>,
        filter: impl Fn(&T) -> bool + 'static,
        order: fn(&T, &T) -> Ordering,
    ) -> Vec<T> {
        context.select(&self.rows, move |rows| {
            let mut kept = rows.values().filter(|row| filter(row)).cloned().collect::<Vec<_>>();
            kept.sort_by(order);
            kept
        })
    }
}

type FetchPage<T> = Rc<dyn Fn(usize) -> LocalFuture<Result<Vec<T>, QueryError>>>;

/// Loads the pages of a remote list that a window of it needs, into a
/// [`LocalTable`], skipping the pages already loaded; see the [module
/// documentation](self).
pub struct PagingSource<T: Row> {
    table: LocalTable<T>,
    page_size: usize,
    fetch: FetchPage<T>,
    background: Background,
    loaded: Rc<RefCell<BTreeSet<usize>>>,
    loading: Rc<RefCell<BTreeSet<usize>>>,
    /// How often [`Self::refresh`] was called.
    refreshes: Rc<Cell<u64>>,
}

impl<T: Row> fmt::Debug for PagingSource<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PagingSource")
            .field("loaded", &self.loaded.borrow())
            .finish_non_exhaustive()
    }
}

impl<T: Row + Send> PagingSource<T> {
    /// A source filling `table` a page of `page_size` rows at a time, page
    /// `n` fetched by `fetch(n)` off the UI thread.
    pub fn new<F, Fut>(
        table: LocalTable<T>,
        page_size: usize,
        background: &Background,
        fetch: F,
    ) -> Self
    where
        F: Fn(usize) -> Fut + 'static,
        Fut: Future<Output = Result<Vec<T>, QueryError>> + Send + 'static,
    {
        let runner = background.clone();
        let fetch: FetchPage<T> = Rc::new(move |page| Box::pin(runner.offload(fetch(page))));
        Self {
            table,
            page_size: page_size.max(1),
            fetch,
            background: background.clone(),
            loaded: Rc::new(RefCell::new(BTreeSet::new())),
            loading: Rc::new(RefCell::new(BTreeSet::new())),
            refreshes: Rc::default(),
        }
    }

    /// Loads every page overlapping `rows` (a virtual list's visible range)
    /// that is neither loaded nor loading.
    pub fn ensure(&self, rows: Range<usize>) {
        if rows.is_empty() {
            return;
        }
        let first = rows.start / self.page_size;
        let last = (rows.end - 1) / self.page_size;
        for page in first..=last {
            if self.loaded.borrow().contains(&page) || !self.loading.borrow_mut().insert(page) {
                continue;
            }
            let running = (self.fetch)(page);
            let table = self.table.clone();
            let loaded = Rc::clone(&self.loaded);
            let loading = Rc::clone(&self.loading);
            let refreshes = Rc::clone(&self.refreshes);
            let asked = refreshes.get();
            self.background.spawn_local(async move {
                let outcome = running.await;
                if refreshes.get() != asked {
                    return; // asked for before a refresh: it may be older
                }
                loading.borrow_mut().remove(&page);
                match outcome {
                    Ok(rows) => {
                        table.upsert_all(rows);
                        loaded.borrow_mut().insert(page);
                    }
                    Err(error) => rustnative_core::log::error(&format!(
                        "rustnative-data: page {page} failed: {error}"
                    )),
                }
            });
        }
    }

    /// The pages loaded so far.
    #[must_use]
    pub fn loaded_pages(&self) -> Vec<usize> {
        self.loaded.borrow().iter().copied().collect()
    }

    /// Forgets which pages are loaded, so the next [`Self::ensure`] fetches
    /// them again (the rows stay in the table until replaced). A page still
    /// loading is forgotten too: what it brings may be older than the reason
    /// to refresh, so it is dropped (`L8-F13`).
    pub fn refresh(&self) {
        self.refreshes.set(self.refreshes.get() + 1);
        self.loading.borrow_mut().clear();
        self.loaded.borrow_mut().clear();
    }
}
