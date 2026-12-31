//! Stateful actors: an identity, one instance at a time handling one
//! message at a time, private durable storage, and alarms.
//!
//! The contract is [`Actor`], with [`Storage`] over a [`Backend`]. It runs
//! in two places:
//!
//! - `LocalActorSystem` (feature `local`): actors in this process, their
//!   storage in SQLite, for development and single-node deployments. An
//!   actor with no work is evicted; its next message starts a new instance,
//!   which finds its storage as the last instance left it.
//! - [`crate::edge`]: an actor per request on an edge host, which routes
//!   each actor id to one instance at a time; its storage is the host's
//!   key-value store.
//!
//! A storage read that fails is an error, never an empty value: an actor
//! that cannot read its state does not start, so it cannot overwrite the
//! state it could not read.
//!
//! **Alarms and storage, in `LocalActorSystem`.** What [`Actor::alarm`]
//! stores, and the alarm it sets, are written with the end of the alarm, in
//! one transaction: an alarm that is delivered again finds the state as it
//! was before the delivery that did not finish, so its effect on the state
//! happens once. An effect outside (a mail, a request) may happen again;
//! give it a key made from the state. Migration (2026-12): a write in
//! `alarm` was durable when `put` returned, and an alarm that was handled
//! but could not be cleared was handled again on top of it. At the edge,
//! whose store has no transactions, that is still so for an alarm; what a
//! message with an idempotency key does there is stored at once
//! ([`edge`](crate::edge)).
//!
//! An alarm that is not handled (its handler panics, its storage cannot be
//! read, its end cannot be stored) waits 2, 4, 8, … seconds, an hour at
//! most, before it is delivered again; setting it starts over (migration,
//! 2026-12: it was delivered again by the next `fire_alarms`).

use std::collections::BTreeMap;
#[cfg(feature = "local")]
use std::collections::HashMap;
#[cfg(feature = "local")]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(feature = "local")]
use std::task::Poll;
use std::time::Duration;

use crate::clock::{WallClock, ms_i64};
#[cfg(feature = "local")]
use rusqlite::OptionalExtension as _;
use rustnative_core::AppError;
#[cfg(feature = "local")]
use rustnative_core::panic::{catch_async, is_cancellation};
#[cfg(feature = "local")]
use rustnative_server::db::{Db, DbError, OwnTables, again_while_locked, transaction_while_locked};
#[cfg(feature = "local")]
use rustnative_server::jobs::Jobs;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
#[cfg(feature = "local")]
use tokio::sync::{mpsc, oneshot};

/// An actor's identity.
pub type ActorId = String;

/// Storage refused a read or a write, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError(pub AppError);

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "storage: {}", self.0)
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_error())
    }
}

#[cfg(feature = "local")]
impl From<DbError> for StorageError {
    fn from(error: DbError) -> Self {
        Self(error.into())
    }
}

/// Where actors keep their state: each actor's values by key (as JSON),
/// and its alarm.
///
/// A call whose future is dropped has either had its effect whole, or has
/// none. If it still takes effect, it does so before any later call for the
/// same actor, a read too.
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    /// `actor`'s value at `key`, or `None` if nothing is stored there.
    ///
    /// # Errors
    ///
    /// The store could not be read.
    async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError>;

    /// Stores `value` at `key` for `actor`. After it returns, a `get`
    /// through the same storage sees the value. It is durable when it
    /// returns, unless the adapter holds back what a message or an alarm
    /// writes. Then all of it is stored together before the message is
    /// answered as handled, or the alarm counts as handled; or none of it
    /// is, and the message or the alarm has failed.
    ///
    /// # Errors
    ///
    /// The store refused.
    async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError>;

    /// Sets `actor`'s alarm for `at` (milliseconds since the epoch): durable
    /// as [`Self::put`] is.
    ///
    /// # Errors
    ///
    /// The store refused.
    async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError>;
}

/// An actor's private, durable key-value storage.
#[derive(Clone)]
pub struct Storage {
    backend: Arc<dyn Backend>,
    actor: String,
}

impl Storage {
    /// `actor`'s storage in `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn Backend>, actor: impl Into<String>) -> Self {
        Self { backend, actor: actor.into() }
    }

    /// A stored value, or `None` if nothing is stored at `key`.
    ///
    /// # Errors
    ///
    /// The store could not be read, or the stored value is not a `T`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, StorageError> {
        self.backend
            .get(&self.actor, key)
            .await?
            .map(|text| {
                serde_json::from_str(&text).map_err(|error| {
                    // Not the error itself: it quotes the value.
                    let error = rustnative_core::log::json_error(&error);
                    StorageError(format!("the value at {key:?}: {error}").into())
                })
            })
            .transpose()
    }

    /// Stores a value, durably, before returning. In [`Actor::alarm`] of a
    /// `LocalActorSystem`, and at the edge in [`Actor::handle`] of a message
    /// with an idempotency key, the write waits for the handler's end, with
    /// which it is stored: until then only the actor reads it, and it is gone
    /// if the handler panics, the end cannot be stored, or the process stops. So do
    /// nothing there that relies on it being stored, such as a request to
    /// another server that names it.
    ///
    /// `value` is read by the call, not by the wait, so it need not be
    /// shared among threads (a `Cell` in it is no obstacle). Nothing is
    /// stored until the answer is awaited.
    ///
    /// # Errors
    ///
    /// It does not serialize, or the store refused.
    pub fn put<T: Serialize>(
        &self,
        key: &str,
        value: &T,
    ) -> impl Future<Output = Result<(), StorageError>> + Send {
        let text =
            serde_json::to_string(value).map_err(|error| StorageError(error.to_string().into()));
        async move { self.backend.put(&self.actor, key, &text?).await }
    }
}

/// Actors' storage in SQLite. Its writes wait for their turn without a
/// thread, and the calls for one actor through one `SqliteBackend` take
/// effect in the order they were made: one that is dropped as it is written
/// is seen by the next.
#[cfg(feature = "local")]
pub struct SqliteBackend {
    db: Db,
    under_way: UnderWay,
}

/// How many writes for each actor were asked for and are not done.
#[cfg(feature = "local")]
type UnderWay = Arc<Mutex<HashMap<ActorId, usize>>>;

/// One of them. The write itself holds it, and nothing waits for it: a call
/// that is kept and no longer polled may not hold up the others.
#[cfg(feature = "local")]
struct Writing {
    actor: ActorId,
    under_way: UnderWay,
}

#[cfg(feature = "local")]
impl Writing {
    fn of(under_way: &UnderWay, actor: &str) -> Self {
        let mut writes = under_way.lock().unwrap_or_else(PoisonError::into_inner);
        *writes.entry(actor.into()).or_default() += 1;
        Self { actor: actor.into(), under_way: Arc::clone(under_way) }
    }
}

#[cfg(feature = "local")]
impl Drop for Writing {
    fn drop(&mut self) {
        let mut writes = self.under_way.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = writes.get_mut(&self.actor) {
            *count -= 1;
            if *count == 0 {
                writes.remove(&self.actor);
            }
        }
    }
}

#[cfg(feature = "local")]
const TABLES: OwnTables = OwnTables {
    name: "actors",
    format: 1,
    // An alarm being delivered is leased, so a second `fire_alarms` does not
    // deliver it again, and a crash before it is handled delivers it again
    // once the lease expires: whose the lease is, and how often in a row its
    // holder did not handle the alarm.
    create: "CREATE TABLE IF NOT EXISTS _actor_storage (
            actor TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (actor, key)
        );
        CREATE TABLE IF NOT EXISTS _actor_alarms (
            actor TEXT PRIMARY KEY, at INTEGER NOT NULL, lease_until INTEGER NOT NULL DEFAULT 0,
            lease TEXT, failures INTEGER NOT NULL DEFAULT 0
        );",
    deleted: Some("what every actor has stored, and its alarm, are lost"),
};

#[cfg(feature = "local")]
impl SqliteBackend {
    /// Storage in `db`, creating its tables. Call it once, at the start: it
    /// waits for its turn to write on the calling thread.
    ///
    /// # Errors
    ///
    /// The tables cannot be created, or are in another format
    /// ([`DbError::Refused`]; nothing was changed).
    pub fn new(db: Db) -> Result<Self, DbError> {
        {
            let mut connection = db.blocking_writer()?;
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            TABLES.open(&transaction)?;
            transaction.commit()?;
        }
        Ok(Self { db, under_way: UnderWay::default() })
    }

    /// Runs `work`, one statement or one transaction, for `actor`, whose
    /// writes are under way until it is done, also when the caller is gone.
    async fn write<T, F>(&self, actor: &str, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut rusqlite::Connection) -> Result<T, DbError> + Send + 'static,
    {
        let writing = Writing::of(&self.under_way, actor);
        self.db
            .write(move |connection| {
                let _writing = writing;
                work(connection)
            })
            .await
    }

    /// Whether the alarm set for `at` is still to be handled.
    async fn has_alarm(&self, actor: &str, at: i64) -> Result<bool, DbError> {
        let actor = actor.to_owned();
        let has = "SELECT EXISTS (SELECT 1 FROM _actor_alarms WHERE actor = ?1 AND at = ?2)";
        let look = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| {
                Ok(connection.query_row(has, rusqlite::params![actor, at], |row| row.get(0))?)
            })
        };
        self.db.run(look).await
    }

    /// The alarm set for `at` was handled: clears it and stores what its
    /// handler did, both or neither. `false`, and neither, when another
    /// delivery of it finished first.
    async fn finish_alarm(&self, actor: &str, at: i64, done: Unsaved) -> Result<bool, DbError> {
        let id = actor.to_owned();
        let finish = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                let cleared = transaction.execute(
                    "DELETE FROM _actor_alarms WHERE actor = ?1 AND at = ?2",
                    rusqlite::params![id, at],
                )?;
                if cleared == 0 {
                    return Ok(false);
                }
                for (key, value) in &done.values {
                    transaction.execute(PUT, [&id, key, value])?;
                }
                if let Some(next) = done.alarm {
                    transaction.execute(SET_ALARM, rusqlite::params![id, next])?;
                }
                Ok(true)
            })
        };
        self.write(actor, finish).await
    }

    /// `firing` was not handled: the alarm is delivered again, at once when
    /// it never reached its actor, else after a wait that doubles. Nothing
    /// changes when its lease ran out and the alarm is another delivery's.
    async fn release_alarm(&self, actor: &str, firing: &Firing, reached: bool, clock: &WallClock) {
        let wait = if reached { ms_i64(Jobs::backoff(firing.failures + 1)) } else { 0 };
        let (id, at, lease, clock) =
            (actor.to_owned(), firing.at, firing.lease.clone(), clock.clone());
        let release = move |connection: &mut rusqlite::Connection| {
            again_while_locked(|| {
                let until = clock.now_i64().saturating_add(wait);
                Ok(connection.execute(
                    "UPDATE _actor_alarms
                     SET lease = NULL, lease_until = ?4, failures = failures + ?5
                     WHERE actor = ?1 AND at = ?2 AND lease = ?3",
                    rusqlite::params![id, at, lease, until, reached],
                )?)
            })
        };
        let released = self.write(actor, release).await;
        // A lease that cannot be released runs out on its own, and the
        // alarm is delivered again then.
        if let Err(error) = released {
            rustnative_core::log::error(&format!(
                "rustnative-durable: actors: the alarm of {actor} at {} was not released ({error}); it fires again when its lease runs out",
                firing.at
            ));
        }
    }
}

#[cfg(feature = "local")]
const PUT: &str = "INSERT INTO _actor_storage (actor, key, value) VALUES (?1, ?2, ?3)
    ON CONFLICT (actor, key) DO UPDATE SET value = excluded.value";
#[cfg(feature = "local")]
const SET_ALARM: &str = "INSERT INTO _actor_alarms (actor, at) VALUES (?1, ?2)
    ON CONFLICT (actor) DO UPDATE
    SET at = excluded.at, lease = NULL, lease_until = 0, failures = 0";

/// One delivery of an alarm.
#[cfg(feature = "local")]
struct Firing {
    /// What the alarm was set for.
    at: i64,
    /// The token its lease is held by.
    lease: String,
    /// How many deliveries before it were not handled.
    failures: u32,
}

#[cfg(feature = "local")]
#[async_trait::async_trait]
impl Backend for SqliteBackend {
    async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError> {
        let wanted = [actor.to_owned(), key.to_owned()];
        let read = move |connection: &rusqlite::Connection| {
            let sql = "SELECT value FROM _actor_storage WHERE actor = ?1 AND key = ?2";
            let value = connection.query_row(sql, wanted, |row| row.get::<_, String>(0));
            value.optional().map_err(DbError::from)
        };
        let behind = {
            let writes = self.under_way.lock().unwrap_or_else(PoisonError::into_inner);
            writes.contains_key(actor)
        };
        // Behind the writes that are under way, though a caller may be gone:
        // the writers' queue keeps the order.
        if behind {
            return Ok(self.db.write(move |connection| read(connection)).await?);
        }
        let connection = self.db.get()?;
        Ok(read(&connection)?)
    }

    async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError> {
        let row = [actor.to_owned(), key.to_owned(), value.to_owned()];
        self.write(actor, move |connection| Ok(connection.execute(PUT, row)?)).await?;
        Ok(())
    }

    async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
        let id = actor.to_owned();
        let set = move |connection: &mut rusqlite::Connection| {
            Ok(connection.execute(SET_ALARM, rusqlite::params![id, at])?)
        };
        self.write(actor, set).await?;
        Ok(())
    }
}

/// What a handler stored, and the alarm it set, while its writes wait.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Unsaved {
    pub(crate) values: BTreeMap<String, String>,
    pub(crate) alarm: Option<i64>,
}

/// The storage of one actor id: `store`, but what the actor stores between
/// [`Self::hold`] and [`Self::take`] or `end` waits. Every [`Storage`] of the actor
/// goes through it, one kept from [`Actor::start`] too.
pub(crate) struct Held<B: ?Sized> {
    store: Arc<B>,
    writes: Mutex<Writes>,
}

/// What becomes of a write.
enum Writes {
    /// It is stored at once.
    Stored,
    /// It waits here.
    Wait(Unsaved),
    /// What waited was taken to be stored with the end of the message, and
    /// this is from a task the handler left behind.
    Refused,
}

impl Writes {
    /// From now on `next`; what waited until now.
    fn turn(&mut self, next: Self) -> Unsaved {
        match std::mem::replace(self, next) {
            Self::Wait(unsaved) => unsaved,
            Self::Stored | Self::Refused => Unsaved::default(),
        }
    }
}

impl<B: ?Sized> Held<B> {
    pub(crate) const fn new(store: Arc<B>) -> Self {
        Self { store, writes: Mutex::new(Writes::Stored) }
    }

    fn writes(&self) -> MutexGuard<'_, Writes> {
        self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes wait from now on.
    pub(crate) fn hold(&self) {
        *self.writes() = Writes::Wait(Unsaved::default());
    }

    /// What waited. Later writes are refused.
    pub(crate) fn take(&self) -> Unsaved {
        self.writes().turn(Writes::Refused)
    }

    /// Has `store` store what waited. Later writes are stored at once, but
    /// behind that: none is let by before `store` has been polled, which
    /// gives it its place in the queue of those who write.
    #[cfg(feature = "local")]
    async fn end<F: Future>(&self, store: impl FnOnce(Unsaved) -> F) -> F::Output {
        let mut store = Some(store);
        let begin = std::future::poll_fn(|context| {
            let Some(store) = store.take() else { return Poll::Pending };
            let mut writes = self.writes();
            let waited = writes.turn(Writes::Stored);
            let mut storing = Box::pin(store(waited));
            let first = storing.as_mut().poll(context);
            Poll::Ready((storing, first))
        });
        match begin.await {
            (_, Poll::Ready(stored)) => stored,
            (storing, Poll::Pending) => storing.await,
        }
    }

    /// Whether `write` waits, and is not to be stored now.
    fn waits(&self, write: impl FnOnce(&mut Unsaved)) -> Result<bool, StorageError> {
        match &mut *self.writes() {
            Writes::Stored => Ok(false),
            Writes::Wait(unsaved) => {
                write(unsaved);
                Ok(true)
            }
            Writes::Refused => {
                Err(StorageError("the message has ended, and stores nothing more".into()))
            }
        }
    }
}

#[async_trait::async_trait]
impl<B: Backend + ?Sized> Backend for Held<B> {
    async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError> {
        let unsaved = match &*self.writes() {
            Writes::Wait(unsaved) => unsaved.values.get(key).cloned(),
            Writes::Stored | Writes::Refused => None,
        };
        if unsaved.is_some() { Ok(unsaved) } else { self.store.get(actor, key).await }
    }

    async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError> {
        let write = |unsaved: &mut Unsaved| {
            unsaved.values.insert(key.to_owned(), value.to_owned());
        };
        if self.waits(write)? { Ok(()) } else { self.store.put(actor, key, value).await }
    }

    async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
        let waits = self.waits(|unsaved| unsaved.alarm = Some(at))?;
        if waits { Ok(()) } else { self.store.set_alarm(actor, at).await }
    }
}

/// Why an actor did not answer a message.
#[cfg(feature = "local")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AskError {
    /// Its storage could not be read, so it did not start.
    Storage(StorageError),
    /// As many messages as its mailbox holds are waiting: the message was
    /// not taken ([`LocalActorSystem::limits`]).
    MailboxFull,
    /// This many actors are running, the limit: the message was not taken
    /// ([`LocalActorSystem::limits`]).
    TooManyActors(usize),
    /// It panicked, in its handler or as it started.
    Panicked,
    /// Work it had offloaded, in its handler or as it started, was dropped.
    Cancelled,
    /// It stopped before replying.
    Stopped,
    /// It was evicted again before it took the message.
    NotStarted,
}

#[cfg(feature = "local")]
impl AskError {
    /// Of an actor that unwound with `payload`.
    fn unwound(payload: &(dyn std::any::Any + Send)) -> Self {
        if is_cancellation(payload) { Self::Cancelled } else { Self::Panicked }
    }
}

#[cfg(feature = "local")]
impl std::fmt::Display for AskError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(error) => write!(formatter, "{error}"),
            Self::MailboxFull => formatter.write_str("the actor's mailbox is full"),
            Self::TooManyActors(running) => {
                write!(formatter, "{running} actors are running, the limit")
            }
            Self::Panicked => formatter.write_str("the actor panicked"),
            Self::Cancelled => {
                formatter.write_str("offloaded work was dropped before it ran to completion")
            }
            Self::Stopped => formatter.write_str("the actor stopped"),
            Self::NotStarted => formatter.write_str("the actor could not be started"),
        }
    }
}

#[cfg(feature = "local")]
impl std::error::Error for AskError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

/// What an actor can reach while handling a message.
pub struct ActorContext {
    id: ActorId,
    storage: Storage,
    clock: WallClock,
}

impl ActorContext {
    /// The context of actor `id`, with `storage`.
    #[must_use]
    pub const fn new(id: ActorId, storage: Storage) -> Self {
        Self { id, storage, clock: WallClock::SYSTEM }
    }

    /// Its identity.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Its storage.
    #[must_use]
    pub const fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Sets the alarm, so that [`Actor::alarm`] runs `delay` from now. The
    /// alarm is durable: one set before a restart still fires.
    ///
    /// # Errors
    ///
    /// The store refused.
    pub async fn set_alarm(&self, delay: Duration) -> Result<(), StorageError> {
        let at = self.clock.now_i64().saturating_add(ms_i64(delay));
        self.storage.backend.set_alarm(&self.id, at).await
    }
}

/// An actor.
#[async_trait::async_trait]
pub trait Actor: Send + 'static {
    /// What it receives.
    type Message: Send + 'static;
    /// What it answers.
    type Reply: Send + 'static;

    /// A fresh instance for `id`, loading what it needs from `storage`.
    ///
    /// # Errors
    ///
    /// Its storage could not be read: the instance does not start, and the
    /// messages for it are answered with the error.
    async fn start(id: &str, storage: &Storage) -> Result<Self, StorageError>
    where
        Self: Sized;

    /// Handles one message. No other message is handled meanwhile.
    async fn handle(&mut self, message: Self::Message, context: &ActorContext) -> Self::Reply;

    /// The alarm fired. In `LocalActorSystem`, what this stores is written
    /// when it returns, together with the end of the alarm.
    async fn alarm(&mut self, _context: &ActorContext) {}
}

#[cfg(feature = "local")]
type Envelope<A> = (<A as Actor>::Message, oneshot::Sender<Result<<A as Actor>::Reply, AskError>>);

#[cfg(feature = "local")]
enum Input<A: Actor> {
    Message(Envelope<A>),
    Alarm(Firing),
}

/// An actor id's mailbox, and its turn: the lock each instance of the id
/// holds for its whole life, so that a new instance starts only once the
/// previous one (still handling what was sent before its eviction) ends.
#[cfg(feature = "local")]
struct Slot<A: Actor> {
    sender: mpsc::Sender<Input<A>>,
    turn: Arc<tokio::sync::Mutex<()>>,
}

#[cfg(feature = "local")]
type Mailboxes<A> = Arc<Mutex<HashMap<ActorId, Slot<A>>>>;

/// Actors of type `A`, in this process.
///
/// Each actor's mailbox is bounded (1024 messages by default), and so is
/// the number of actors running at once (10 000): past either, `ask`
/// refuses at once rather than queueing without limit
/// ([`LocalActorSystem::limits`]). A message whose handler panics is
/// answered with an error, and the actor restarts from its storage.
#[cfg(feature = "local")]
pub struct LocalActorSystem<A: Actor> {
    backend: Arc<SqliteBackend>,
    db: Db,
    running: Mailboxes<A>,
    idle: Duration,
    mailbox: usize,
    actors: usize,
    clock: WallClock,
}

#[cfg(feature = "local")]
impl<A: Actor> Clone for LocalActorSystem<A> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            db: self.db.clone(),
            running: Arc::clone(&self.running),
            idle: self.idle,
            mailbox: self.mailbox,
            actors: self.actors,
            clock: self.clock.clone(),
        }
    }
}

/// How long an alarm being delivered is held before it is delivered again.
#[cfg(feature = "local")]
const ALARM_LEASE_MS: i64 = 60_000;

#[cfg(feature = "local")]
impl<A: Actor> LocalActorSystem<A> {
    /// A system storing in `db`. It evicts an actor after `idle` without
    /// messages.
    ///
    /// # Errors
    ///
    /// The tables cannot be created.
    pub fn new(db: Db, idle: Duration) -> Result<Self, DbError> {
        let backend = Arc::new(SqliteBackend::new(db.clone())?);
        Ok(Self {
            backend,
            db,
            running: Arc::default(),
            idle,
            mailbox: 1024,
            actors: 10_000,
            clock: WallClock::SYSTEM,
        })
    }

    /// Uses `clock` (milliseconds since the epoch) instead of the system's,
    /// for tests of alarms.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = WallClock::given(clock);
        self
    }

    /// At most `mailbox` messages wait for one actor, and at most `actors`
    /// actors run at once (each at least 1).
    #[must_use]
    pub fn limits(mut self, mailbox: usize, actors: usize) -> Self {
        self.mailbox = mailbox.max(1);
        self.actors = actors.max(1);
        self
    }

    fn mailbox(&self, id: &str) -> Result<mpsc::Sender<Input<A>>, AskError> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = running.get(id).filter(|slot| !slot.sender.is_closed()) {
            return Ok(slot.sender.clone());
        }
        // An evicted instance still draining keeps its slot (and its turn).
        running.retain(|_, slot| !slot.sender.is_closed() || slot.turn.try_lock().is_err());
        if running.len() >= self.actors {
            return Err(AskError::TooManyActors(running.len()));
        }
        let turn = running.get(id).map_or_else(Arc::default, |slot| Arc::clone(&slot.turn));
        let (sender, receiver) = mpsc::channel::<Input<A>>(self.mailbox);
        running.insert(id.to_owned(), Slot { sender: sender.clone(), turn: Arc::clone(&turn) });
        let sqlite = Arc::clone(&self.backend);
        let store = Arc::new(Held::new(sqlite));
        let backend: Arc<dyn Backend> = store.clone();
        let mut context = ActorContext::new(id.to_owned(), Storage::new(backend, id));
        context.clock = self.clock.clone();
        let task = ActorTask {
            context,
            receiver,
            running: Arc::clone(&self.running),
            sender: sender.clone(),
            turn,
            store,
            idle: self.idle,
        };
        tokio::spawn(catch_async(task.run()));
        Ok(sender)
    }

    /// Sends `message` to actor `id`, starting it if needed, and waits for
    /// its reply.
    ///
    /// # Errors
    ///
    /// The actor's storage could not be read, its mailbox is full, too
    /// many actors are running, its handler panicked, or it stopped before
    /// replying.
    pub async fn ask(&self, id: &str, message: A::Message) -> Result<A::Reply, AskError> {
        let (reply, answer) = oneshot::channel();
        let mut input = Input::Message((message, reply));
        // An actor that has just been evicted is started again.
        for _ in 0..2 {
            match self.mailbox(id)?.try_send(input) {
                Ok(()) => return answer.await.map_err(|_| AskError::Stopped)?,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    return Err(AskError::MailboxFull);
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => input = returned,
            }
        }
        Err(AskError::NotStarted)
    }

    /// How many actors are running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|slot| !slot.sender.is_closed())
            .count()
    }

    /// Delivers the alarms that are due; call it on a timer. An alarm is
    /// deleted once its actor has handled it, together with what the actor
    /// stored meanwhile, so one that a crash interrupts is delivered again
    /// on the state before it, and one the actor sets again while handling
    /// is kept. One that its actor does not handle waits longer each time
    /// (see the module). Returns how many it delivered. Dropped halfway, it
    /// leaves an alarm it had just taken to be delivered when its lease runs
    /// out, after a minute.
    ///
    /// # Errors
    ///
    /// SQLite refused.
    pub async fn fire_alarms(&self) -> Result<usize, DbError> {
        let now = self.clock.now_i64();
        let due = self.db.run(move |connection| {
            let due = "SELECT actor, at FROM _actor_alarms WHERE at <= ?1 AND lease_until <= ?1";
            again_while_locked(|| {
                let mut statement = connection.prepare(due)?;
                let rows = statement.query_map([now], |row| Ok((row.get(0)?, row.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<(String, i64)>>>()?)
            })
        });
        let due = due.await?;
        let mut delivered = 0;
        for (actor, at) in due {
            let Some(firing) = self.claim_alarm(&actor, at).await? else { continue };
            let unsent = match self.mailbox(&actor) {
                Ok(mailbox) => match mailbox.try_send(Input::Alarm(firing)) {
                    Ok(()) => None,
                    Err(
                        mpsc::error::TrySendError::Full(input)
                        | mpsc::error::TrySendError::Closed(input),
                    ) => Some(input),
                },
                Err(_) => Some(Input::Alarm(firing)),
            };
            match unsent {
                None => delivered += 1,
                Some(Input::Alarm(firing)) => {
                    self.backend.release_alarm(&actor, &firing, false, &self.clock).await;
                }
                Some(Input::Message(_)) => {}
            }
        }
        Ok(delivered)
    }

    /// Takes the lease of an alarm that is due, from the time it is written:
    /// the clock is read once this may write, not before it waited for that.
    /// `None` when it is no longer due.
    async fn claim_alarm(&self, actor: &str, at: i64) -> Result<Option<Firing>, DbError> {
        let (id, clock) = (actor.to_owned(), self.clock.clone());
        let claim = move |connection: &mut rusqlite::Connection| {
            transaction_while_locked(connection, |transaction| {
                let now = clock.now_i64();
                let until = now.saturating_add(ALARM_LEASE_MS);
                let lease = rustnative_server::random_token(16);
                let failures = transaction
                    .query_row(
                        "UPDATE _actor_alarms SET lease = ?3, lease_until = ?5
             WHERE actor = ?1 AND at = ?2 AND lease_until <= ?4 RETURNING failures",
                        rusqlite::params![id, at, lease, now, until],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(failures.map(|failures| Firing { at, lease, failures }))
            })
        };
        self.backend.write(actor, claim).await
    }
}

/// One actor's loop: its only thread of execution.
#[cfg(feature = "local")]
struct ActorTask<A: Actor> {
    context: ActorContext,
    receiver: mpsc::Receiver<Input<A>>,
    running: Mailboxes<A>,
    sender: mpsc::Sender<Input<A>>,
    turn: Arc<tokio::sync::Mutex<()>>,
    store: Arc<Held<SqliteBackend>>,
    idle: Duration,
}

#[cfg(feature = "local")]
impl<A: Actor> ActorTask<A> {
    async fn run(mut self) {
        // One instance of the id at a time: wait for the previous one.
        let turn = Arc::clone(&self.turn).lock_owned().await;
        let mut actor = None;
        loop {
            match tokio::time::timeout(self.idle, self.receiver.recv()).await {
                Ok(Some(input)) => self.handle(&mut actor, input).await,
                Ok(None) => break,
                Err(_) => {
                    // Evicted: once closed, the mailbox takes nothing new
                    // (a sender then starts the next instance, which waits
                    // for this turn), and what was already sent is handled.
                    self.receiver.close();
                    while let Some(input) = self.receiver.recv().await {
                        self.handle(&mut actor, input).await;
                    }
                    break;
                }
            }
        }
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.get(&self.context.id).is_some_and(|slot| slot.sender.same_channel(&self.sender))
        {
            running.remove(&self.context.id);
        }
        drop(running);
        drop(turn);
    }

    /// It was not handled, and is delivered again.
    async fn release(&self, firing: &Firing) {
        let (id, clock) = (&self.context.id, &self.context.clock);
        self.store.store.release_alarm(id, firing, true, clock).await;
    }

    /// Whether the alarm is still to be handled. A slow one may have been
    /// sent again when its lease ran out, and be done by now.
    async fn is_due(&self, firing: &Firing) -> bool {
        let (id, at) = (&self.context.id, firing.at);
        let error = match self.store.store.has_alarm(id, at).await {
            Ok(due) => return due,
            Err(error) => error,
        };
        rustnative_core::log::error(&format!(
            "rustnative-durable: actors: the alarm of {id} at {at} was not read ({error}); it fires again"
        ));
        self.release(firing).await;
        false
    }

    /// Runs the alarm; `false` when the instance is to be started again from
    /// storage.
    async fn alarm(&self, instance: &mut A, firing: &Firing) -> bool {
        let (id, sqlite, at) = (&self.context.id, &self.store.store, firing.at);
        self.store.hold();
        let handled = catch_async(instance.alarm(&self.context)).await;
        let whole = handled.is_ok();
        let end = |done| async move {
            if whole { Some(sqlite.finish_alarm(id, at, done).await) } else { None }
        };
        match self.store.end(end).await {
            // `false`: another process handled it meanwhile.
            Some(Ok(first)) => return first,
            Some(Err(error)) => rustnative_core::log::error(&format!(
                "rustnative-durable: actors: the end of the alarm of {id} at {at} was not stored ({error}), nor what it did; it fires again"
            )),
            None => {}
        }
        self.release(firing).await;
        false
    }

    async fn handle(&self, actor: &mut Option<A>, input: Input<A>) {
        if let Input::Alarm(firing) = &input {
            if !self.is_due(firing).await {
                return;
            }
        }
        if actor.is_none() {
            // Called inside: it may panic before it returns its future. One
            // that panicked is one that failed, and the mailbox goes on.
            let started =
                catch_async(async { A::start(&self.context.id, &self.context.storage).await });
            let started = match started.await {
                Ok(started) => started.map_err(AskError::Storage),
                Err(payload) => Err(AskError::unwound(&*payload)),
            };
            match started {
                Ok(started) => *actor = Some(started),
                Err(error) => {
                    match input {
                        Input::Message((_, reply)) => {
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "the receiver may have hung up, and then no one is waiting for the answer"
                            )]
                            let _ = reply.send(Err(error));
                        }
                        Input::Alarm(firing) => self.release(&firing).await,
                    }
                    return;
                }
            }
        }
        let Some(instance) = actor.as_mut() else { return };
        match input {
            Input::Message((message, reply)) => {
                let handled = catch_async(instance.handle(message, &self.context)).await;
                if handled.is_err() {
                    // Its in-memory state may be half changed: start again
                    // from storage.
                    *actor = None;
                }
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(handled.map_err(|payload| AskError::unwound(&*payload)));
            }
            Input::Alarm(firing) => {
                if !self.alarm(instance, &firing).await {
                    *actor = None;
                }
            }
        }
    }
}

#[cfg(all(test, feature = "local"))]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;

    // What waited was taken, and its place in the writers' queue came later:
    // a write of a task the alarm left behind could stand before it, and the
    // alarm's older value was stored over the newer one.
    #[tokio::test]
    async fn a_task_an_alarm_left_behind_stores_after_the_alarm() {
        let sqlite = SqliteBackend::new(Db::memory("actor-left-behind", 2).unwrap()).unwrap();
        sqlite.set_alarm("a", 7).await.unwrap();
        let held = Arc::new(Held::new(Arc::new(sqlite)));
        held.hold();
        held.put("a", "count", "the alarm's").await.unwrap();
        let (late, runtime) = (Arc::clone(&held), tokio::runtime::Handle::current());
        let mut left_behind = None;
        let end = held.end(|done| {
            let (say, said) = std::sync::mpsc::channel::<()>();
            left_behind = Some(std::thread::spawn(move || {
                say.send(()).unwrap();
                runtime.block_on(late.put("a", "count", "the later one")).unwrap();
                drop(say);
            }));
            said.recv().unwrap();
            // One that is let by ends, and this hears it.
            let heard = said.recv_timeout(Duration::from_millis(200));
            assert_eq!(heard, Err(RecvTimeoutError::Timeout), "it was let by");
            held.store.finish_alarm("a", 7, done)
        });
        assert!(end.await.unwrap());
        left_behind.unwrap().join().unwrap();
        assert_eq!(held.get("a", "count").await.unwrap().as_deref(), Some("the later one"));
    }
}
