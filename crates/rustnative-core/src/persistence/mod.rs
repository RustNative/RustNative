//! State that outlives the process: component state restored on the next
//! launch, buffered in memory and written out at the moments the platform
//! says the application might stop.
//!
//! # The pieces
//!
//! - A [`StateStore`] is where bytes go: [`MemoryStateStore`] here, the
//!   crash-safe [`crate::services::FileStateStore`] every desktop and mobile
//!   backend wraps. It is set on
//!   [`crate::Services`] so it is present from the very first render — a
//!   component reading its saved state never sees a default first and the
//!   real value a render later.
//! - [`crate::ComponentContext::persisted`] gives a component a
//!   [`Persisted`] value under a key of its choosing. The full key is the
//!   component's **key path** — its window's state key
//!   ([`crate::Window::with_state_key`], `main` for a primary window not
//!   given one), then the chain of child keys from the window's root, which
//!   is stable across runs, unlike a runtime component id — plus that key,
//!   so two instances of the same component in different places, or in two
//!   windows, never collide.
//! - Writes are **buffered**: [`Persisted::set`] costs a serialization and
//!   a map insert, never a disk write. The buffer is flushed by
//!   [`crate::Application::flush_state`], which the platform backend calls
//!   before delivering [`crate::Lifecycle::Suspending`] or
//!   [`crate::Lifecycle::Terminating`] and when the last window closes. In
//!   between, [`crate::Application::save_when_due`] saves a changed value
//!   [`SAVE_DELAY`] after it changed, on a thread, so that no key press waits
//!   for the disk; every later flush waits for that thread, so a value never
//!   overtakes a newer one and the end of a run misses none.
//!
//! Values are serialized as JSON: readable when a state file needs
//! debugging, and tolerant of a field added in a later version (with
//! `#[serde(default)]`). For changes beyond that, wrap the store in
//! `rustnative_data::VersionedStore`, which keeps a version with every value
//! and migrates it on load.
//!
//! # Nothing is lost to an error
//!
//! - A value that no longer deserializes (its type changed shape) is set
//!   aside with [`StateStore::quarantine`] — kept, not overwritten — and
//!   reported; the component gets its default.
//! - A key whose load *fails* (a file locked by a scanner, a value from a
//!   newer version) is not treated as absent: the component shows its
//!   default, but a write to that key is refused, so a value computed from
//!   the default never replaces the real one, and the load is retried.
//! - A store that finds the last value damaged and answers with the one
//!   before it says so ([`StateStore::load_reporting`]), with the place where
//!   the damaged one is kept.
//! - All three are reported as the error of the next flush, which backends log.
//! - What a closing window could not store is kept and tried again, and a
//!   window that opens with the same state key goes on with it: it shows the
//!   latest value, not the older one that is stored.
//! - A value the store refuses, or panics for, is tried again after 3 s,
//!   then after pauses that double up to 48 s. Each pause may take
//!   [`SAVE_DELAY`] more: the application may hear only then that the store
//!   refused. Other values do not wait for it.
//!
//! # Several writers
//!
//! Windows of one process, and processes of one application, can share a
//! store. [`StateStore::update`] changes a stored value in one step for all of
//! them. A [`Persisted`] value is the state of one component and is replaced
//! whole: of two processes that show the same component, the last to write
//! wins, so what both add to (a queue, a table) belongs in
//! `rustnative_data`'s `QueryClient` and `LocalTable`, which add through
//! `update`. A value is set aside, and one from an earlier version moved, only
//! if what is stored is still what was read.
//!
//! # Migration note (`StateStore::update`, 2026-12, U46)
//!
//! **Breaking**: [`StateStore::update`] is a required method, so a store of
//! your own does not build until it has one.
//!
//! - A store that wraps another calls the other's `update` (changing the
//!   bytes on the way in and out if it encodes them).
//! - A store of its own does the load, the `change`, and the write under the
//!   lock its `save` and `remove` take, which other processes must see if they
//!   share it: a database transaction, or a file lock as
//!   [`crate::services::FileStateStore`] takes.
//! - A store that has no such lock returns an error. Offline mutations are
//!   then kept in memory and reported unsaved
//!   (`rustnative_data::MutationStatus::unsaved`), and tables are not saved.
//!   Do not load and then save: that is the lost write the method is for.
//!
//! Code that loads a value, changes it, and saves it should call `update`.
//! Writing to a store from `change` is an error.
//!
//! # Migration note (key paths)
//!
//! Key paths used to start with the root component's
//! `std::any::type_name`, which changes when the type is renamed or moved
//! and is not stable across compiler versions (L3-F10), and which two
//! windows of one root type shared (L3-RP4). They now start with the
//! window's state key. State saved under the old keys is not read: an
//! application that must keep it can copy each `<type name>/…` key to
//! `main/…` (or its window's key) in its store before the first run of the
//! new version. A secondary window persists only when given a key.

mod persisted;
mod process;
#[cfg(test)]
mod saving_tests;
mod schedule;
mod store;

pub use persisted::Persisted;
pub(crate) use persisted::{StateCache, StateWrites};
#[doc(hidden)]
pub use process::{begin_another_process, process_number};
pub use schedule::SAVE_DELAY;
pub use store::{MemoryStateStore, StateChange, StateStore};
pub(crate) use store::{WRITER_WAIT, Writing, busy};
