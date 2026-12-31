//! The sync service: local-first collections replicated through a server.
//!
//! A [`SyncedCollection`] answers reads and writes from its local copy,
//! offline or not, and keeps what it changed until [`SyncedCollection::sync`]
//! pushes it and pulls what others changed. Conflicts are settled by the
//! collection's declared [`ConflictPolicy`]. A replica may pull only what a
//! [`Filter`] selects (partial replication). Records carry their schema
//! version: a newer server upgrades an older client's writes, and sends an
//! older client records it can read or tells it to upgrade.
//!
//! The server does not let a client's word about a write decide more than
//! it should:
//!
//! - Every push and pull names the principal making it, and each
//!   collection's [`Access`] decides, per record, whether that principal may
//!   read or write it. A record's owner is the principal that created it.
//!   Under [`Access::Owner`] each principal has its own namespace of ids, so
//!   a write cannot tell whether another principal uses an id.
//! - A write keeps its writer's hybrid logical clock stamp, so last writer
//!   wins follows the order edits were written in, whichever reaches the
//!   server first; but the server clamps the stamp to at most its own wall
//!   time plus its clock's drift bound, so a forged far-future stamp wins
//!   for that long at most. The stamps of the
//!   [`LwwRegister`](crate::LwwRegister)s and [`LwwMap`](crate::LwwMap)s in
//!   the value are clamped too, under every policy; a stamp of the
//!   application's own in a value is not known to be one.
//! - A write's `base` must be the sequence the server gave the record the
//!   writer last saw; any other value is outdated.
//! - A write that is refused is not lost: the replica keeps it as a
//!   [`Conflict`] until the application settles it.
//! - The server's records have an epoch. A replica that finds a new epoch
//!   reads everything again; it keeps its own writes not yet accepted, and
//!   drops its copies of everything the server lacks, all at once when it has
//!   read the last page. A server that keeps
//!   its records in memory starts a new epoch each time, with nothing; one
//!   given a database (`SyncServer::with_database`, `server` feature)
//!   carries on with its records, their owners and its epoch.
//! - Records are numbered per collection, and under [`Access::Owner`] per
//!   principal in it, so no number tells a principal of writes it could not
//!   read. Under [`Access::Rule`] the principals share one numbering: a gap
//!   tells one that something it may not read was written, not what or whose.
//!
//! What stays with the application under last writer wins: an edit loses to
//! any edit with a later stamp, so a device whose clock is behind loses to
//! edits made before its own, for as far as it is behind. A device moves its
//! clock past every stamp it is sent, and after a restart past those it holds,
//! but only within its drift bound (60 s): one further behind than that adopts
//! none, and keeps losing until its clock is set. [`SyncReport::skewed`] counts
//! them: tell the person to check the clock.
//!
//! Migrating from the earlier protocol: [`SyncServer::collection`] takes an
//! [`Access`]; [`SyncServer::push`] and [`SyncServer::pull`] take the
//! principal; [`InMemory::new`] takes the principal it acts as; `Push` and
//! `Pull` carry the epoch, and `PullReply::Changes` the epoch, `reset`, and
//! `more`. A snapshot without a `format` number is refused.
//!
//! Migration, 2026-12: [`SyncServer::push`] and [`SyncServer::pull`] return
//! a `Result`: a database may fail, and then nothing was stored.
//! `SyncServer::sequence` is gone, for there is no number of all writes any
//! more. [`SyncServer::subscribe`] takes the principal and the collection,
//! and [`HttpSync::wait`](crate::http::HttpSync::wait) the collection; it
//! answers a [`Waited`] where it answered a number. `/_sync/wait` is a
//! `POST` with a [`Wait`]: a client from before is refused there, and syncs
//! as it does without it. [`SyncError::TooLarge`] is new, for a `413`, which
//! was [`SyncError::Unreachable`]. A [`PushReply`] may answer for the first of
//! the writes only: push the rest again, as [`SyncedCollection::sync`] does.
//! It has a field `epoch`, which code that builds one names
//! ([`SyncServer::epoch`]).
//!
//! Migration, 2026-12, whose a snapshot is: [`SyncedCollection::snapshot`]
//! names the owner given to [`SyncedCollection::set_owner`], and
//! [`SyncedCollection::restore`] takes only one of the same. An application
//! that people sign in to calls `set_owner` before it restores, and keeps a
//! file for each. One that nobody signs in to calls
//! [`SyncedCollection::restore_unowned`] in place of `restore`, which takes no
//! snapshot without an owner and answers [`SyncError::NoOwner`]. So it does for
//! each one from before: give it to `restore_unowned` if you know whose it is,
//! and what was not sent yet is kept. [`SyncError::AnotherOwner`] and `NoOwner`
//! are new.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::AppError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::{Hlc, HlcClock};
use crate::store::{Memory, Records, Shelf, Stored};

/// A replicated record.
pub trait Record: Serialize + DeserializeOwned + Clone + PartialEq + Send + Sync + 'static {
    /// Its collection's name.
    const COLLECTION: &'static str;
    /// Its schema version.
    const VERSION: u32 = 1;

    /// Its id.
    fn id(&self) -> String;

    /// Brings a record written at an older schema `from` to this one.
    ///
    /// # Errors
    ///
    /// When there is no path from `from`.
    fn upgrade(from: u32, value: Value) -> Result<Value, AppError> {
        if from == Self::VERSION {
            Ok(value)
        } else {
            Err(format!("no upgrade from version {from}").into())
        }
    }
}

/// A merge of two record values: the server's, then the writer's.
pub type MergeFn = Arc<dyn Fn(&Value, &Value) -> Value + Send + Sync>;

/// How a collection settles two writes to the same record.
#[derive(Clone)]
#[non_exhaustive]
pub enum ConflictPolicy {
    /// The server's copy wins: a write based on an outdated copy is refused
    /// and the writer gets the server's.
    ServerAuthority,
    /// The later-written edit wins, by its writer's hybrid logical clock
    /// stamp (clamped by the server to its own time plus the drift bound),
    /// whichever edit reaches the server first.
    LastWriterWins,
    /// Both are combined by a function of the two values (server's first).
    /// A stamp in them that the function compares, other than in an
    /// [`LwwRegister`](crate::LwwRegister) or [`LwwMap`](crate::LwwMap), is
    /// as the writer gave it, however far in the future: the function has to
    /// bound it, or one writer wins for good.
    Merge(MergeFn),
}

impl std::fmt::Debug for ConflictPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ServerAuthority => "ServerAuthority",
            Self::LastWriterWins => "LastWriterWins",
            Self::Merge(_) => "Merge",
        })
    }
}

/// What a principal asks to do with a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Receive it in a pull (or a refusal's copy of it).
    Read,
    /// Create, change, or delete it.
    Write,
}

/// A rule deciding `(principal, owner, operation)`: whether the principal
/// may do the operation on a record the owner created.
pub type AccessRule = Arc<dyn Fn(&str, &str, Operation) -> bool + Send + Sync>;

/// Who may read and write each record of a collection. A record's owner is
/// the principal that created it; it never changes.
#[derive(Clone)]
#[non_exhaustive]
pub enum Access {
    /// Only a record's owner reads and writes it.
    Owner,
    /// Every principal the route lets in reads and writes every record.
    Everyone,
    /// The rule decides, record by record.
    Rule(AccessRule),
}

impl Access {
    fn allows(&self, principal: &str, owner: &str, operation: Operation) -> bool {
        match self {
            Self::Owner => principal == owner,
            Self::Everyone => true,
            Self::Rule(rule) => rule(principal, owner, operation),
        }
    }
}

impl std::fmt::Debug for Access {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Owner => "Owner",
            Self::Everyone => "Everyone",
            Self::Rule(_) => "Rule",
        })
    }
}

/// The most changes one pull answers with; the replica pulls again for the
/// rest ([`PullReply::Changes::more`]).
pub const PAGE: usize = 1_000;

/// About the most bytes of JSON in the changes of one push, of its answer, and
/// of the answer to one pull: half of what a server takes in a request by
/// default. One change alone may be larger: it travels by itself, if the
/// server takes it ([`SyncedCollection::too_large`]).
pub const PAGE_BYTES: usize = 512 * 1024;

/// How many bytes `change` is on its way.
fn bytes(change: &Change) -> usize {
    struct Count(usize);

    impl std::io::Write for Count {
        fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(part.len());
            Ok(part.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count(0);
    serde_json::to_writer(&mut count, change).map_or(usize::MAX, |()| count.0)
}

/// One write, as it travels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The collection.
    pub collection: String,
    /// The record.
    pub id: String,
    /// Its new value, or `None` for a deletion.
    pub value: Option<Value>,
    /// When it was written, by the writer's clock; once accepted, as the
    /// server kept it (clamped to the server's time plus its drift bound).
    pub stamp: Hlc,
    /// The schema version it was written at.
    pub version: u32,
    /// The server sequence of the copy the write was based on (server
    /// authority accepts the write only if that is still the record's
    /// sequence, in the server's current epoch).
    pub base: u64,
    /// The server's sequence number, once accepted.
    #[serde(default)]
    pub sequence: u64,
}

impl Change {
    /// What a refused writer is told when it may not see the server's copy,
    /// or there is none: the record does not exist for it.
    fn absent(&self) -> Self {
        Self {
            collection: self.collection.clone(),
            id: self.id.clone(),
            value: None,
            stamp: Hlc::default(),
            version: self.version,
            base: 0,
            sequence: 0,
        }
    }
}

/// Which records a replica wants: those whose `field` equals `value`. A
/// preference, not access control: [`Access`] decides what a replica may
/// receive at all. A record that was changed and is not wanted is told of
/// without its value, as a deletion is: the replica may hold it as it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    /// The field.
    pub field: String,
    /// The value it must have.
    pub value: Value,
}

impl Filter {
    fn matches(&self, change: &Change) -> bool {
        // A deletion always travels: the replica may hold the record.
        change.value.as_ref().is_none_or(|value| value.get(&self.field) == Some(&self.value))
    }
}

/// A push.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Push {
    /// The writes.
    pub changes: Vec<Change>,
    /// The writer's schema version for each collection.
    pub versions: BTreeMap<String, u32>,
    /// The server epoch the writes' bases come from (0: none yet).
    #[serde(default)]
    pub epoch: u64,
}

/// A pull.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pull {
    /// The collection.
    pub collection: String,
    /// The last sequence the replica has.
    pub since: u64,
    /// What it wants (all, without one).
    pub filter: Option<Filter>,
    /// Its schema version.
    pub version: u32,
    /// The server epoch `since` comes from (0: none yet).
    #[serde(default)]
    pub epoch: u64,
}

/// The server's answer to a push: every write is either accepted or
/// refused, or in neither list when the answer to the ones before it was
/// already as large as one may be ([`PAGE_BYTES`]). Nothing was done with
/// those: they are to be pushed again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushReply {
    /// Writes accepted, with the server's sequence numbers and stamps.
    pub accepted: Vec<Change>,
    /// Writes refused, each answered by the server's copy, or by a deletion
    /// when the writer may not see the copy or there is none (an unknown
    /// collection, a write it may not make, a schema with no upgrade).
    pub refused: Vec<Change>,
    /// The epoch of the server that answered, which the sequence numbers are
    /// of (0: one from before 2026-12, which does not say it).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub epoch: u64,
}

/// Whether it is zero, as an epoch that was not told is: no server has that.
fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// The server's answer to a pull.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PullReply {
    /// The changes since, and the new cursor.
    Changes {
        /// The changes, at most [`PAGE`].
        changes: Vec<Change>,
        /// The sequence to pull from next.
        cursor: u64,
        /// The server's epoch.
        epoch: u64,
        /// The pull named another epoch, so these are the changes since
        /// the start: the replica's copy is to be rebuilt from them.
        reset: bool,
        /// More changes are waiting: pull again from `cursor`.
        more: bool,
    },
    /// The replica's schema is too old to read what the server holds.
    NeedsUpgrade {
        /// The oldest version the server can serve.
        minimum: u32,
    },
}

/// Asks to be told when a collection has something new.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    /// The collection.
    pub collection: String,
    /// The last sequence the replica has ([`SyncedCollection::cursor`]).
    pub since: u64,
    /// The server epoch `since` comes from ([`SyncedCollection::epoch`]).
    #[serde(default)]
    pub epoch: u64,
}

/// The answer to a [`Wait`]: there is something to pull when the epoch is
/// another one, or the sequence is not the one asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waited {
    /// The server's epoch.
    pub epoch: u64,
    /// The sequence of the newest record that the principal may read; 0 when
    /// none is as new as the one asked about, so that an older copy of the
    /// records was put back and the replica has to read them again.
    pub sequence: u64,
}

/// Why a sync did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncError {
    /// The transport failed (offline), with its error; nothing was lost.
    Unreachable(AppError),
    /// The server needs a newer application.
    NeedsUpgrade(u32),
    /// A record or snapshot could not be read or written.
    Decode(String),
    /// The server takes no request as large as this one (`413`). A
    /// [`SyncedCollection`] sends less at a time then.
    TooLarge,
    /// The snapshot is of another person's collection, or of a named person's
    /// where this one has no owner ([`SyncedCollection::set_owner`]).
    /// Nothing of it was taken. Keep it: it has what that person wrote and
    /// did not send.
    AnotherOwner,
    /// The snapshot does not say whose it is, as one from before December 2026
    /// or of a collection without an owner. Nothing of it was taken. An
    /// application that people sign in to names the person
    /// ([`SyncedCollection::set_owner`]); one without sign-in calls
    /// [`SyncedCollection::restore_unowned`].
    NoOwner,
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(error) => write!(formatter, "the server is unreachable: {error}"),
            Self::NeedsUpgrade(minimum) => {
                write!(formatter, "update the application (schema {minimum} or later)")
            }
            Self::Decode(error) => write!(formatter, "a record could not be read: {error}"),
            Self::TooLarge => formatter.write_str("the server takes no request as large as this"),
            Self::AnotherOwner => formatter.write_str("the snapshot is another owner's"),
            Self::NoOwner => formatter.write_str(
                "the snapshot does not say whose it is. Where people sign in, call `set_owner` \
                 before `snapshot` and `restore`; where nobody does, call `restore_unowned`",
            ),
        }
    }
}

impl std::error::Error for SyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreachable(error) => Some(error.as_error()),
            // A JSON error is text with the values taken out.
            Self::NeedsUpgrade(_)
            | Self::Decode(_)
            | Self::TooLarge
            | Self::AnotherOwner
            | Self::NoOwner => None,
        }
    }
}

/// How a replica talks to the server.
#[async_trait::async_trait]
pub trait SyncTransport: Send + Sync {
    /// Sends writes.
    async fn push(&self, push: Push) -> Result<PushReply, SyncError>;
    /// Asks for changes.
    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError>;
}

struct CollectionState {
    policy: ConflictPolicy,
    access: Access,
    version: u32,
    minimum_readable: u32,
    upgrade: Arc<dyn Fn(u32, Value) -> Result<Value, AppError> + Send + Sync>,
    /// The database knows of it: see `SyncServer::with_database`.
    #[cfg(feature = "server")]
    stored: bool,
}

impl CollectionState {
    /// Under [`Access::Owner`] every principal has its own namespace: an id
    /// another principal uses is neither visible nor taken, so a write
    /// cannot tell whether it exists.
    fn shelf(&self, principal: &str, collection: &str) -> Shelf {
        let namespace = if self.shared() { "" } else { principal };
        (collection.to_owned(), namespace.to_owned())
    }

    const fn shared(&self) -> bool {
        !matches!(self.access, Access::Owner)
    }

    /// Whether `principal` may read a record of `owner`.
    fn readable(&self, principal: &str, owner: &str) -> bool {
        self.access.allows(principal, owner, Operation::Read)
    }
}

/// The stamp after `stamp`.
const fn successor(stamp: Hlc) -> Hlc {
    match stamp.counter.checked_add(1) {
        Some(counter) => Hlc { counter, ..stamp },
        None => Hlc { wall: stamp.wall.saturating_add(1), counter: 0, ..stamp },
    }
}

/// Moves the stamp of every last-writer-wins register in `value` (alone, or
/// an entry of a map) back to wall time `limit` if it is past it, as the
/// stamp of a write is. A register is known by its JSON, `value` beside a
/// `stamp` that is an [`Hlc`], whatever else is there: serde passes over
/// fields it does not know, and a register is read in no other form. The ids
/// of a sequence are left as they are: they name elements, and two would
/// become one.
fn clamp_registers(value: &mut Value, limit: u64) {
    match value {
        Value::Array(items) => {
            for item in items {
                clamp_registers(item, limit);
            }
        }
        Value::Object(fields) => {
            if fields.contains_key("value")
                && let Some(Value::Object(stamp)) = fields.get_mut("stamp")
            {
                let is = |part: &str| stamp.get(part).is_some_and(Value::is_u64);
                let is_stamp = is("counter") && is("replica");
                let wall = stamp.get("wall").and_then(Value::as_u64);
                if is_stamp && wall.is_some_and(|wall| wall > limit) {
                    stamp.insert("wall".to_owned(), limit.into());
                    stamp.insert("counter".to_owned(), 0.into());
                }
            }
            for field in fields.values_mut() {
                clamp_registers(field, limit);
            }
        }
        _ => {}
    }
}

/// Where the records are.
enum Store {
    Memory(Memory),
    #[cfg(feature = "server")]
    Database(rustnative_server::db::Db),
}

/// The server side of sync: every collection's current records, in
/// sequence order, with who owns each.
pub struct SyncServer {
    collections: BTreeMap<String, CollectionState>,
    store: Store,
    epoch: u64,
    clock: HlcClock,
    /// Who waits for a write, by the shelf it would be on.
    waiting: BTreeMap<Shelf, tokio::sync::watch::Sender<()>>,
}

impl Default for SyncServer {
    fn default() -> Self {
        Self::new()
    }
}

/// A fresh, nonzero epoch: random, or the time if the random source fails
/// (two servers starting in the same nanosecond is the lesser risk).
fn fresh_epoch() -> u64 {
    let mut bytes = [0u8; 8];
    let random = getrandom::fill(&mut bytes).map_or(0, |()| u64::from_le_bytes(bytes));
    if random != 0 {
        return random;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX).max(1))
}

impl SyncServer {
    /// This server, reading time from `clock` (a `ManualClock` in a test):
    /// its wall time and drift bound limit how far ahead a writer's stamp
    /// may be.
    #[must_use]
    pub fn with_clock(mut self, clock: HlcClock) -> Self {
        self.clock = clock;
        self
    }

    /// A server with no collections, in a new epoch.
    #[must_use]
    pub fn new() -> Self {
        Self {
            collections: BTreeMap::new(),
            store: Store::Memory(Memory::new()),
            epoch: fresh_epoch(),
            clock: HlcClock::new(0),
            waiting: BTreeMap::new(),
        }
    }

    /// Keeps the records, their owners and the epoch in `db`, so that a
    /// restart loses nothing, and a write sent again after one keeps its
    /// first owner. Call it after [`Self::collection`]. Without it they are
    /// in memory.
    ///
    /// Several servers may have one database. Each hears of its own writes
    /// only: whoever waits at another one ([`Self::subscribe`]) hears of
    /// them when the wait runs out.
    ///
    /// After a backup is put back, delete the row of `_sync_server` before
    /// the start: replicas have read past what is there, and a new epoch
    /// makes them read it again.
    ///
    /// # Errors
    ///
    /// The tables cannot be made or read; a collection was stored under
    /// [`Access::Owner`] and is served otherwise now, or the reverse; or this
    /// server has accepted writes already, which would be lost.
    #[cfg(feature = "server")]
    pub fn with_database(
        mut self,
        db: rustnative_server::db::Db,
    ) -> Result<Self, rustnative_server::db::DbError> {
        if matches!(&self.store, Store::Memory(records) if !records.is_empty()) {
            return Err(rustnative_server::db::DbError::Refused(
                "the sync server holds records in memory already, and they would be lost: call \
                 `SyncServer::with_database` before the first push"
                    .to_owned(),
            ));
        }
        let served: Vec<_> =
            self.collections.iter().map(|(name, state)| (name.as_str(), state.shared())).collect();
        self.epoch = crate::store::database::open(&db, self.epoch, &served)?;
        for state in self.collections.values_mut() {
            state.stored = true;
        }
        self.store = Store::Database(db);
        Ok(self)
    }

    /// Serves collection `T` with `policy` and `access`; replicas older
    /// than `minimum_readable` are told to upgrade.
    #[must_use]
    pub fn collection<T: Record>(
        mut self,
        policy: ConflictPolicy,
        minimum_readable: u32,
        access: Access,
    ) -> Self {
        self.collections.insert(
            T::COLLECTION.to_owned(),
            CollectionState {
                policy,
                access,
                version: T::VERSION,
                minimum_readable,
                upgrade: Arc::new(T::upgrade),
                #[cfg(feature = "server")]
                stored: false,
            },
        );
        self
    }

    /// The epoch of this server's records: a replica can tell by it that its
    /// cursor came from other records.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Hears of each write accepted from now on that `principal` may have to
    /// pull from `collection` (server push: look at [`Self::newest`], and
    /// sync). `None` for a collection that is not served.
    ///
    /// Under [`Access::Owner`] that is a write of the principal's own;
    /// otherwise any write to the collection, which `principal` may not be
    /// allowed to read. [`Self::newest`] says.
    pub fn subscribe(
        &mut self,
        principal: &str,
        collection: &str,
    ) -> Option<tokio::sync::watch::Receiver<()>> {
        let on = self.collections.get(collection)?.shelf(principal, collection);
        // ponytail: looks at every shelf waited for on each new wait; count
        // the receivers per shelf past some ten thousand waiting principals.
        self.waiting.retain(|_, waiting| waiting.receiver_count() > 0);
        let waiting = self.waiting.entry(on);
        Some(waiting.or_insert_with(|| tokio::sync::watch::channel(()).0).subscribe())
    }

    /// The newest record that `principal` may read in the collection `wait`
    /// names. A collection that is not served has nothing new.
    ///
    /// # Errors
    ///
    /// The database refused.
    pub fn newest(&self, principal: &str, wait: &Wait) -> Result<Waited, SyncError> {
        let mut waited = Waited { epoch: self.epoch, sequence: wait.since };
        let Some(state) = self.collections.get(&wait.collection) else { return Ok(waited) };
        let on = state.shelf(principal, &wait.collection);
        let readable = |owner: &str| state.readable(principal, owner);
        let newest = self.read(state, |records| records.newest(&on, wait.since, &readable))?;
        waited.sequence = newest.unwrap_or(0);
        Ok(waited)
    }

    /// Runs `work` over the records, to read them.
    fn read<T>(
        &self,
        #[cfg_attr(
            not(feature = "server"),
            expect(unused_variables, reason = "only a database has to know the collection")
        )]
        state: &CollectionState,
        work: impl FnOnce(&dyn Records) -> Result<T, SyncError>,
    ) -> Result<T, SyncError> {
        match &self.store {
            Store::Memory(records) => work(records),
            #[cfg(feature = "server")]
            Store::Database(db) => {
                known(state)?;
                let connection = db.get().map_err(crate::store::database::failed)?;
                work(&crate::store::database::Rows(&connection))
            }
        }
    }

    /// Applies a push from `principal` (the application's stable id for
    /// the signed-in user). Every write is accepted or refused, up to the one
    /// that makes the answer as large as one may be ([`PushReply`]).
    ///
    /// A write keeps the stamp its writer gave it, so last writer wins
    /// follows the order edits were written in, but the stamp is clamped to
    /// at most this server's wall time plus its clock's drift bound: a
    /// forged far-future stamp wins for that long at most. So are the stamps
    /// of the last-writer-wins registers and maps inside its value.
    ///
    /// # Errors
    ///
    /// The database refused: nothing of the push was stored, and it can be
    /// sent again. In memory it does not fail. Nothing is stored either way
    /// when a merge or an upgrade of the application's panics.
    ///
    /// With a database it waits for its turn to write on the calling thread:
    /// in async code, call it on the blocking pool, as `http::mount` does.
    pub fn push(&mut self, principal: &str, push: Push) -> Result<PushReply, SyncError> {
        let limit =
            self.clock.now().wall.saturating_add(
                u64::try_from(self.clock.max_drift().as_millis()).unwrap_or(u64::MAX),
            );
        let settling = Settling { collections: &self.collections, epoch: self.epoch, limit };
        let (reply, written) = match &mut self.store {
            Store::Memory(records) => {
                let (reply, settled) = settling.push(&*records, principal, push)?;
                (reply, keep(records, settled)?)
            }
            #[cfg(feature = "server")]
            Store::Database(db) => {
                use crate::store::database::{Rows, failed};
                for change in &push.changes {
                    self.collections.get(&change.collection).map_or(Ok(()), known)?;
                }
                let mut connection = db.blocking_writer().map_err(failed)?;
                // The write lock before the first read: another server on
                // the file does not write between them.
                let transaction = connection
                    .transaction_with_behavior(
                        rustnative_server::db::rusqlite::TransactionBehavior::Immediate,
                    )
                    .map_err(failed)?;
                let mut records = Rows(&transaction);
                let (reply, settled) = settling.push(&records, principal, push)?;
                let written = keep(&mut records, settled)?;
                transaction.commit().map_err(failed)?;
                (reply, written)
            }
        };
        for on in written {
            if let Some(waiting) = self.waiting.get(&on) {
                waiting.send_replace(());
            }
        }
        Ok(reply)
    }

    /// Answers a pull from `principal`: the records it may read, newer than
    /// its cursor, at most [`PAGE`] and [`PAGE_BYTES`] at a time.
    ///
    /// # Errors
    ///
    /// The database refused. In memory it does not fail.
    pub fn pull(&self, principal: &str, pull: &Pull) -> Result<PullReply, SyncError> {
        let mut reset = pull.epoch != self.epoch;
        let epoch = self.epoch;
        let Some(state) = self.collections.get(&pull.collection) else {
            let cursor = if reset { 0 } else { pull.since };
            return Ok(PullReply::Changes {
                changes: Vec::new(),
                cursor,
                epoch,
                reset,
                more: false,
            });
        };
        if pull.version < state.minimum_readable {
            return Ok(PullReply::NeedsUpgrade { minimum: state.minimum_readable });
        }
        let on = state.shelf(principal, &pull.collection);
        let readable = |owner: &str| state.readable(principal, owner);
        self.read(state, |records| {
            // The record it read last is gone, and none is newer: an older
            // copy of the records was put back, or the principal may not read
            // that one any more.
            reset |= pull.since > 0 && records.newest(&on, pull.since, &readable)?.is_none();
            // The cursor is the last record that this principal may read,
            // whether its filter wants it or not. One it may not read is
            // looked at again by the next pull, and never told of.
            let mut cursor = if reset { 0 } else { pull.since };
            let (mut changes, mut size, mut more) = (Vec::new(), 0_usize, false);
            // Who begins to read holds nothing that its filter could have let go.
            // One at 0 in this epoch may: what it wrote, and was accepted.
            let begins = reset;
            records.after(&on, cursor, &readable, &mut |Stored { mut change, .. }| {
                let wanted = pull.filter.as_ref().is_none_or(|filter| filter.matches(&change));
                if !wanted {
                    change.value = None;
                }
                let sent = wanted || !begins;
                if sent {
                    size = size.saturating_add(bytes(&change));
                }
                if changes.len() == PAGE || (size > PAGE_BYTES && !changes.is_empty()) {
                    more = true;
                    return false;
                }
                cursor = change.sequence;
                if sent {
                    changes.push(change);
                }
                true
            })?;
            Ok(PullReply::Changes { changes, cursor, epoch, reset, more })
        })
    }
}

/// Refuses a collection that the database has not been told of.
#[cfg(feature = "server")]
fn known(state: &CollectionState) -> Result<(), SyncError> {
    if state.stored {
        return Ok(());
    }
    Err(SyncError::Unreachable(
        "this collection was added after `SyncServer::with_database`".into(),
    ))
}

/// What a push makes of the records of one shelf, before any of it is kept.
struct Settled {
    records: BTreeMap<String, Stored>,
    /// The highest sequence, with these.
    last: u64,
}

/// Keeps what a push made of the records, and answers the shelves that
/// changed.
fn keep(
    records: &mut dyn Records,
    settled: BTreeMap<Shelf, Settled>,
) -> Result<Vec<Shelf>, SyncError> {
    let mut written = Vec::with_capacity(settled.len());
    for (on, settled) in settled {
        for stored in settled.records.into_values() {
            records.put(&on, stored)?;
        }
        written.push(on);
    }
    Ok(written)
}

/// What a push is settled by, beside the records.
struct Settling<'a> {
    collections: &'a BTreeMap<String, CollectionState>,
    epoch: u64,
    /// The latest wall time a stamp may have.
    limit: u64,
}

impl Settling<'_> {
    /// Settles each write of `push` against `records` and the writes before
    /// it. Keeps nothing: the application's merge and upgrade run in here,
    /// and one that panics must leave no part of the push behind.
    fn push(
        &self,
        records: &dyn Records,
        principal: &str,
        push: Push,
    ) -> Result<(PushReply, BTreeMap<Shelf, Settled>), SyncError> {
        let mut settled = BTreeMap::<Shelf, Settled>::new();
        let mut reply = PushReply { accepted: Vec::new(), refused: Vec::new(), epoch: self.epoch };
        let bases_trusted = push.epoch == self.epoch;
        let (mut size, mut counted) = (0_usize, (0, 0));
        for mut change in push.changes {
            let news = reply.accepted[counted.0..].iter().chain(&reply.refused[counted.1..]);
            size = news.map(bytes).fold(size, usize::saturating_add);
            counted = (reply.accepted.len(), reply.refused.len());
            // A refusal carries the server's copy, however small the write.
            if size >= PAGE_BYTES {
                break;
            }
            let Some(state) = self.collections.get(&change.collection) else {
                reply.refused.push(change.absent());
                continue;
            };
            let on = state.shelf(principal, &change.collection);
            let earlier = settled.get(&on).and_then(|on_it| on_it.records.get(&change.id));
            let mut existing = match earlier {
                Some(earlier) => Some(earlier.clone()),
                None => records.get(&on, &change.id)?,
            };
            // One stored before the server looked into values recovers here.
            if let Some(value) = existing.as_mut().and_then(|stored| stored.change.value.as_mut()) {
                clamp_registers(value, self.limit);
            }
            let owner =
                existing.as_ref().map_or(principal, |stored| stored.owner.as_str()).to_owned();
            let readable =
                existing.as_ref().is_none_or(|stored| state.readable(principal, &stored.owner));
            let refusal = existing
                .as_ref()
                .filter(|_| readable)
                .map_or_else(|| change.absent(), |stored| stored.change.clone());
            if !state.access.allows(principal, &owner, Operation::Write) {
                reply.refused.push(refusal);
                continue;
            }
            // A write from an older schema is brought up to date first.
            if change.version < state.version {
                if let Some(value) = change.value.take() {
                    let Ok(upgraded) = (state.upgrade)(change.version, value) else {
                        reply.refused.push(refusal);
                        continue;
                    };
                    change.value = Some(upgraded);
                }
                change.version = state.version;
            }
            if let Some(value) = &mut change.value {
                clamp_registers(value, self.limit);
            }
            let stamp = if change.stamp.wall > self.limit {
                Hlc { wall: self.limit, counter: 0, replica: change.stamp.replica }
            } else {
                change.stamp
            };
            let (value, stamp) = match (&state.policy, &existing) {
                (_, None) => (change.value, stamp),
                (ConflictPolicy::LastWriterWins, Some(current)) => {
                    // The later-written edit wins, whichever reaches the
                    // server first.
                    if stamp <= current.change.stamp {
                        reply.refused.push(refusal);
                        continue;
                    }
                    (change.value, stamp)
                }
                (ConflictPolicy::ServerAuthority, Some(current)) => {
                    if !(bases_trusted && change.base == current.change.sequence) {
                        reply.refused.push(refusal);
                        continue;
                    }
                    (change.value, stamp.max(successor(current.change.stamp)))
                }
                (ConflictPolicy::Merge(merge), Some(current)) => {
                    // A merge sends its result back, so a writer that may
                    // not read the record may not merge into it.
                    if !readable {
                        reply.refused.push(refusal);
                        continue;
                    }
                    let value = match (&current.change.value, &change.value) {
                        (Some(server), Some(client)) => Some(merge(server, client)),
                        (_, client) => client.clone(),
                    };
                    (value, stamp.max(successor(current.change.stamp)))
                }
            };
            let base = existing.as_ref().map_or(0, |stored| stored.change.sequence);
            let on_it = match settled.entry(on) {
                Entry::Occupied(on_it) => on_it.into_mut(),
                Entry::Vacant(first) => {
                    let last = records.last(first.key())?;
                    first.insert(Settled { records: BTreeMap::new(), last })
                }
            };
            on_it.last = on_it.last.saturating_add(1);
            let accepted = Change { value, stamp, base, sequence: on_it.last, ..change };
            let stored = Stored { change: accepted.clone(), owner };
            on_it.records.insert(accepted.id.clone(), stored);
            reply.accepted.push(accepted);
        }
        Ok((reply, settled))
    }
}

/// A transport to a server in the same process, acting as one principal,
/// which can be taken offline (for tests and examples). It answers on the
/// thread that asks, also when the server keeps its records in a database.
#[derive(Clone)]
pub struct InMemory {
    server: Arc<Mutex<SyncServer>>,
    principal: String,
    online: Arc<std::sync::atomic::AtomicBool>,
}

impl InMemory {
    /// A transport to `server`, signed in as `principal`.
    #[must_use]
    pub fn new(server: Arc<Mutex<SyncServer>>, principal: impl Into<String>) -> Self {
        Self {
            server,
            principal: principal.into(),
            online: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    /// Goes offline or back online.
    pub fn set_online(&self, online: bool) {
        self.online.store(online, std::sync::atomic::Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), SyncError> {
        if self.online.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            Err(SyncError::Unreachable("offline".into()))
        }
    }
}

#[async_trait::async_trait]
impl SyncTransport for InMemory {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.check()?;
        self.server.lock().unwrap_or_else(PoisonError::into_inner).push(&self.principal, push)
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.check()?;
        self.server.lock().unwrap_or_else(PoisonError::into_inner).pull(&self.principal, &pull)
    }
}

/// The format of a [`SyncedCollection::snapshot`], in its `format`.
const FORMAT: u64 = 2;

/// The one before, which is the same but for the `owner`, which it lacks.
const WITHOUT_OWNER: u64 = 1;

/// The records a replica holds, with what it has not sent yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Local {
    records: BTreeMap<String, Change>,
    pending: BTreeMap<String, Change>,
    cursor: u64,
    /// The server epoch `cursor` and the records' sequences come from.
    #[serde(default)]
    epoch: u64,
    /// The server's records as read again so far. Kept beside the old ones,
    /// which stay what the replica holds until the last page is here: a sync
    /// that is cut off, or an app that is closed, leaves no mix of the two,
    /// and the next sync goes on from the page it had (L9-F28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rebuild: Option<Rebuild>,
    /// The server had more to send when a sync was cut off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    more: bool,
    /// What the server refused, by record, for the application to settle.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    conflicts: BTreeMap<String, Change>,
    /// The filter the records were read with, or are being read again with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter: Option<Filter>,
}

/// Everything a server has, as far as it was read.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Rebuild {
    records: BTreeMap<String, Change>,
    cursor: u64,
    epoch: u64,
    /// They are the same records with the same numbers, read for another
    /// filter: what is based on the old copies is based on these.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    same: bool,
}

impl Local {
    /// The sequence of the server's copy that a write of `id` made now is
    /// based on. A write that waits stands in that copy's place, and has its
    /// number: the next one is based on the same.
    fn base(&self, id: &str) -> u64 {
        match self.pending.get(id) {
            Some(waiting) => waiting.base,
            None => self.records.get(id).map_or(0, |current| current.sequence),
        }
    }

    /// Begins to read everything again. A replica that has read nothing from
    /// a server has nothing to show meanwhile and nothing to mix, so it takes
    /// the pages as they come. Its own writes that a server accepted lose
    /// their numbers until a page has them: it may have been another server.
    fn start_over(&mut self) {
        if (self.epoch, self.cursor) != (0, 0) {
            self.rebuild = Some(Rebuild::default());
            return;
        }
        for change in self.records.values_mut() {
            change.sequence = 0;
        }
        for change in self.pending.values_mut() {
            change.base = 0;
        }
    }

    /// Begins to read everything again if `filter` is not the one the records
    /// were read with: what it wants may be older than the cursor.
    fn read_with(&mut self, filter: Option<&Filter>) {
        if self.filter.as_ref() == filter {
            return;
        }
        self.filter = filter.cloned();
        if (self.epoch, self.cursor) == (0, 0) {
            return;
        }
        // One that had begun for another server's records is still for those.
        let same = self.rebuild.as_ref().is_none_or(|rebuild| rebuild.same);
        let epoch = if same { self.epoch } else { 0 };
        self.rebuild = Some(Rebuild { epoch, same, ..Rebuild::default() });
    }

    /// The epoch that the pending writes' bases come from. Those of records
    /// that are read again as another server's may have the same number (an
    /// older copy was put back), and no server has epoch 0: so none of them is
    /// taken for a match.
    fn bases_from(&self) -> u64 {
        match &self.rebuild {
            Some(rebuild) if !rebuild.same => 0,
            _ => self.epoch,
        }
    }

    /// Puts the records read again in the place of the old ones. A local
    /// write not yet sent stays: it is settled at its push.
    fn finish(&mut self, rebuild: Rebuild, round: &mut Round) {
        let Rebuild { mut records, cursor, epoch, same } = rebuild;
        for (id, change) in &mut self.pending {
            let copy = records.remove(id);
            if !same {
                // Its base is a sequence of the old records, unless this sync
                // brought the new server the copy it was made on.
                change.base = copy.filter(|copy| round.has(copy)).map_or(0, |copy| copy.sequence);
            }
        }
        round.report.received += records.len();
        records.extend(self.pending.iter().map(|(id, change)| (id.clone(), change.clone())));
        (self.records, self.cursor, self.epoch) = (records, cursor, epoch);
    }

    /// Settles what no page of a reading had. A server is silent about what
    /// the filter does not want, and a deletion is passed over: of a record
    /// that this same server answered a push with, the number stays, for the
    /// next write is based on it. Not one past the cursor, which is the newest
    /// that there is to read: an older copy of the records was put back, and
    /// the number will be another write's. Drops what else a first reading did
    /// not have: accepted by a server that is gone (a record that was read has
    /// a number).
    fn settle_unread(&mut self, round: &Round) {
        let newest = self.cursor;
        for copy in round.copies(self.epoch).filter(|copy| copy.sequence <= newest) {
            if let Some(waits) = self.pending.get_mut(&copy.id) {
                if waits.base == 0 {
                    waits.base = copy.sequence;
                }
            } else if self.records.get(&copy.id).is_none_or(|held| held.sequence == 0) {
                self.records.insert(copy.id.clone(), copy.clone());
            }
        }
        let pending = &self.pending;
        self.records.retain(|id, change| change.sequence > 0 || pending.contains_key(id));
    }
}

/// A local-first replicated collection of `T`.
pub struct SyncedCollection<T: Record> {
    local: Local,
    /// Whose it is ([`Self::set_owner`]).
    owner: Option<String>,
    /// Written records that the server did not take, each alone in a push.
    /// Not in the snapshot: a restart tries them again, for the server's
    /// limit may be another by then.
    too_large: BTreeSet<String>,
    /// The most bytes in a push of several writes: less than [`PAGE_BYTES`]
    /// once the server refused as much. Not in the snapshot either.
    part: usize,
    /// How often it was restored: an answer to a request made before is none
    /// for what is here now.
    restored: u64,
    /// Held by the one [`Self::sync_shared`] that runs. A new one for another
    /// owner: whoever holds or awaits the old one syncs for the owner before.
    turn: Arc<tokio::sync::Mutex<()>>,
    clock: Arc<HlcClock>,
    filter: Option<Filter>,
    _record: std::marker::PhantomData<fn() -> T>,
}

/// A local write that the server refused ([`SyncedCollection::conflicts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict<T> {
    /// The record.
    pub id: String,
    /// What was written here.
    pub wrote: Wrote<T>,
}

/// What a [`Conflict`] is about.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Wrote<T> {
    /// The record as it was written.
    Record(T),
    /// The record was deleted.
    Deletion,
    /// The record as it was written, by an earlier version of the
    /// application, whose value this one cannot read
    /// ([`Record::upgrade`] failed): a person's text may be in it.
    Unreadable {
        /// The value.
        value: Value,
        /// The schema version it was written at.
        version: u32,
    },
}

/// A sync under way. Between a request and its answer the collection may be
/// written to, so what was sent is kept here to tell it from what is there.
#[derive(Default)]
struct Round {
    report: SyncReport,
    /// The [`SyncedCollection::turn`] of the collection it is about.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The [`SyncedCollection::restored`] it is about.
    restored: u64,
    /// The written records that are still to be sent.
    waiting: VecDeque<String>,
    /// What the last push had in it, by record, and about how many bytes.
    sent: BTreeMap<String, Change>,
    size: usize,
    /// The server's copies that the pushes were answered with, by record,
    /// without their values, each with the epoch of the server: what is
    /// written here meanwhile is based on them, also when the pull after them
    /// starts over.
    kept: BTreeMap<String, (u64, Change)>,
}

/// A request to the server.
enum Ask {
    Push(Push),
    Pull(Pull),
}

/// The answer to an [`Ask`].
enum Answer {
    Push(Result<PushReply, SyncError>),
    Pull(Result<PullReply, SyncError>),
}

impl Round {
    /// Whether `copy` is the server's copy that a push was answered with.
    fn has(&self, copy: &Change) -> bool {
        self.kept.get(&copy.id).is_some_and(|(_, kept)| kept.stamp == copy.stamp)
    }

    /// Remembers `copy`, which a push was answered with in `epoch`.
    fn keep(&mut self, copy: &Change, epoch: u64) {
        let (stamp, sequence) = (copy.stamp, copy.sequence);
        let kept = Change { stamp, sequence, ..copy.absent() };
        self.kept.insert(copy.id.clone(), (epoch, kept));
    }

    /// Trusts none of the numbers any more: an older copy of the server's
    /// records was put back, in the same epoch, and may give them again.
    fn distrust(&mut self) {
        for (of, _) in self.kept.values_mut() {
            *of = 0;
        }
    }

    /// The copies that the server of `epoch` answered with. The number of
    /// another server's is the one of another record here.
    fn copies(&self, epoch: u64) -> impl Iterator<Item = &Change> {
        self.kept.values().filter(move |(of, _)| *of == epoch).map(|(_, copy)| copy)
    }
}

impl Ask {
    async fn to(self, transport: &dyn SyncTransport) -> Answer {
        match self {
            Self::Push(push) => Answer::Push(transport.push(push).await),
            Self::Pull(pull) => Answer::Pull(transport.pull(pull).await),
        }
    }
}

/// What one sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Local writes the server accepted.
    pub sent: usize,
    /// Local writes the server refused (its copy, or the record's absence,
    /// is now local; [`SyncedCollection::conflicts`] has what was written).
    pub refused: usize,
    /// Remote changes applied.
    pub received: usize,
    /// Stamps from the server this replica's clock refused to adopt (more
    /// than its drift bound ahead: one of the two clocks is wrong). The
    /// records were still applied.
    pub skewed: usize,
}

impl<T: Record> SyncedCollection<T> {
    /// An empty collection on the replica `clock` belongs to. Its
    /// conflict policy is the server's declaration for the collection
    /// ([`SyncServer::collection`]), so every replica settles alike.
    #[must_use]
    pub fn new(clock: Arc<HlcClock>) -> Self {
        Self {
            local: Local::default(),
            owner: None,
            too_large: BTreeSet::new(),
            part: PAGE_BYTES,
            restored: 0,
            turn: Arc::default(),
            clock,
            filter: None,
            _record: std::marker::PhantomData,
        }
    }

    /// Replicates only what `filter` selects. A record that another device
    /// changes so that it is not selected any more leaves this replica, as a
    /// deleted one does. With another filter than a restored
    /// [`Self::snapshot`] was read with, the next sync reads everything again.
    #[must_use]
    pub fn filtered(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Names whose collection this is: whoever is signed in, by a name that is
    /// one person's, such as the one a `RustNative` server gives in the
    /// `x-rn-owner` header of its answers. Call it before [`Self::restore`].
    /// Where nobody signs in it is not needed: such an application calls
    /// [`Self::restore_unowned`].
    ///
    /// The rule is that of `rustnative_data`'s `QueryClient::set_owner`. The
    /// first owner named takes over what is here already. **Naming another one
    /// after that starts over**: nothing of the previous owner's is shown or
    /// sent, and a sync under way ends. What of theirs is to be there when they
    /// come back, they have in a [`Self::snapshot`] made before.
    pub fn set_owner(&mut self, owner: impl Into<String>) {
        let owner = owner.into();
        if self.owner.as_ref().is_some_and(|known| *known != owner) {
            self.put_in_place(Local::default());
            // A sync under way has the transport of the owner before.
            self.turn = Arc::default();
        }
        self.owner = Some(owner);
    }

    /// Begins with `local` instead of what is here.
    fn put_in_place(&mut self, local: Local) {
        self.local = local;
        self.too_large.clear();
        self.part = PAGE_BYTES;
        self.restored += 1;
    }

    /// The local copy, serialized, to persist (offline survives a restart). It
    /// says whose it is ([`Self::set_owner`]), and nobody else's collection
    /// takes it. Keep one for each person, under a name of theirs: one written
    /// over another's loses what that person did not send yet.
    ///
    /// # Errors
    ///
    /// The copy does not serialize.
    pub fn snapshot(&self) -> Result<Value, SyncError> {
        let mut snapshot = serde_json::to_value(&self.local)
            .map_err(|error| SyncError::Decode(error.to_string()))?;
        snapshot["format"] = FORMAT.into();
        if let Some(owner) = &self.owner {
            snapshot["owner"] = owner.as_str().into();
        }
        Ok(snapshot)
    }

    /// Restores a [`Self::snapshot`] of this collection's owner
    /// ([`Self::set_owner`]), and moves the clock past the stamps in it, within
    /// its drift bound: an edit made now is later than those. An application
    /// that nobody signs in to calls [`Self::restore_unowned`] instead.
    ///
    /// # Errors
    ///
    /// [`SyncError::AnotherOwner`] and [`SyncError::NoOwner`]: it is somebody
    /// else's, or does not say whose, also where this collection has no owner
    /// either. `snapshot` is not one, or has another format than this version
    /// writes. The local copy is left as it was.
    pub fn restore(&mut self, snapshot: Value) -> Result<(), SyncError> {
        self.restore_from(snapshot, false)
    }

    /// As [`Self::restore`], and takes a snapshot that does not say whose it is
    /// as well. For an application that nobody signs in to, this is the one to
    /// call.
    ///
    /// Where people do sign in, such a snapshot is from before December 2026,
    /// or was made before the owner was named. It is then taken for this
    /// collection's owner's, and the next [`Self::snapshot`] says so. Only the
    /// application can know that it is. If several people may have used it on
    /// this device, ask whose it is or leave it: what is in it is shown to
    /// whoever is here now, and what was not sent is sent as theirs.
    ///
    /// # Errors
    ///
    /// As [`Self::restore`], but for [`SyncError::NoOwner`].
    pub fn restore_unowned(&mut self, snapshot: Value) -> Result<(), SyncError> {
        self.restore_from(snapshot, true)
    }

    fn restore_from(&mut self, snapshot: Value, unowned: bool) -> Result<(), SyncError> {
        let without = "it is from a version before the first release. Delete the file or the \
                       state it is kept in; the server's records come back with the next sync, \
                       writes that were never sent do not";
        let format = snapshot.get("format");
        if format.and_then(Value::as_u64) != Some(WITHOUT_OWNER) {
            crate::format::check(format, FORMAT, "the replica's snapshot", without)
                .map_err(SyncError::Decode)?;
        }
        match snapshot.get("owner") {
            Some(Value::String(owner)) if self.owner.as_ref() == Some(owner) => {}
            Some(Value::String(_)) => return Err(SyncError::AnotherOwner),
            Some(_) => {
                let why = "the owner in the replica's snapshot is no text";
                return Err(SyncError::Decode(why.to_owned()));
            }
            None if !unowned => return Err(SyncError::NoOwner),
            None => {}
        }
        let local = serde_json::from_value(snapshot)
            .map_err(|error| SyncError::Decode(rustnative_core::log::json_error(&error)))?;
        self.put_in_place(local);
        // The next edit is later than what the person sees, as before the
        // restart: the clock is new, and knows of none of it.
        let read_again = self.local.rebuild.iter().flat_map(|rebuild| rebuild.records.values());
        for change in
            self.local.records.values().chain(self.local.pending.values()).chain(read_again)
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a stamp past the drift bound is not adopted, as when it arrived"
            )]
            let _ = self.clock.observe(change.stamp);
        }
        Ok(())
    }

    /// Moves this replica's clock past a stamp from the server, counting
    /// in `report` a stamp beyond the clock's drift bound (not adopted; the
    /// record is still applied).
    fn adopt(&self, stamp: Hlc, report: &mut SyncReport) {
        if self.clock.observe(stamp).is_err() {
            report.skewed += 1;
        }
    }

    fn decode(change: &Change) -> Option<T> {
        let value = change.value.clone()?;
        let value = if change.version < T::VERSION {
            T::upgrade(change.version, value).ok()?
        } else {
            value
        };
        serde_json::from_value(value).ok()
    }

    /// A record.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<T> {
        self.local.records.get(id).and_then(Self::decode)
    }

    /// Every record, by id.
    #[must_use]
    pub fn list(&self) -> Vec<T> {
        self.local.records.values().filter_map(Self::decode).collect()
    }

    /// Writes `record` locally; it is sent at the next sync.
    ///
    /// # Errors
    ///
    /// The record does not serialize (nothing is written: a value that
    /// cannot be stored must never read as a deletion).
    pub fn put(&mut self, record: &T) -> Result<(), SyncError> {
        let value =
            serde_json::to_value(record).map_err(|error| SyncError::Decode(error.to_string()))?;
        let change = Change {
            collection: T::COLLECTION.into(),
            id: record.id(),
            value: Some(value),
            stamp: self.clock.now(),
            version: T::VERSION,
            base: self.local.base(&record.id()),
            sequence: 0,
        };
        self.wrote(change);
        Ok(())
    }

    /// Deletes `id` locally; the deletion is sent at the next sync.
    pub fn delete(&mut self, id: &str) {
        let change = Change {
            collection: T::COLLECTION.into(),
            id: id.to_owned(),
            value: None,
            stamp: self.clock.now(),
            version: T::VERSION,
            base: self.local.base(id),
            sequence: 0,
        };
        self.wrote(change);
    }

    fn wrote(&mut self, change: Change) {
        self.too_large.remove(&change.id);
        self.local.records.insert(change.id.clone(), change.clone());
        self.local.pending.insert(change.id.clone(), change);
    }

    /// Writes not yet accepted.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.local.pending.len()
    }

    /// The records written here that the server does not take, as one of them
    /// alone is more than it accepts in a request: tell the person, by name.
    /// Each stays as it was written, and [`Self::pending`]; what others write to
    /// it does not arrive. It is sent again once it is written again (with less
    /// in it), and after a restart. The others are not held up.
    #[must_use]
    pub const fn too_large(&self) -> &BTreeSet<String> {
        &self.too_large
    }

    /// The local writes that the server refused, each with what was written,
    /// so that a person's text is not lost: put it again, show it beside the
    /// server's copy ([`Self::get`]), or let it go. There is one for a record,
    /// the newest, but a refused deletion does not take the place of a text.
    /// Each stays, in a [`Self::snapshot`] too, until
    /// [`Self::dismiss_conflict`]. A refused write that says what the server's
    /// copy says is none. (One that was accepted, but whose answer was lost,
    /// is sent again and refused: it may be here if the server changed its
    /// value as it took it.)
    #[must_use]
    pub fn conflicts(&self) -> Vec<Conflict<T>> {
        let conflicts = self.local.conflicts.iter();
        conflicts
            .map(|(id, change)| {
                let wrote = match &change.value {
                    None => Wrote::Deletion,
                    Some(value) => match Self::decode(change) {
                        Some(record) => Wrote::Record(record),
                        None => Wrote::Unreadable { value: value.clone(), version: change.version },
                    },
                };
                Conflict { id: id.clone(), wrote }
            })
            .collect()
    }

    /// Forgets the conflict of the record `id`: it is settled.
    pub fn dismiss_conflict(&mut self, id: &str) {
        self.local.conflicts.remove(id);
    }

    /// Whether the replica has everything the server had when a sync last
    /// reached it. `false` before the first one, and after one that was cut off
    /// between two pages: a first sync shows what has arrived so far, a later
    /// one what the replica had. One that failed before its first page changes
    /// nothing here.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.local.epoch != 0 && !self.local.more && self.local.rebuild.is_none()
    }

    /// The server sequence this replica has read up to.
    #[must_use]
    pub const fn cursor(&self) -> u64 {
        self.local.cursor
    }

    /// The server epoch [`Self::cursor`] comes from (0 before the first
    /// sync).
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.local.epoch
    }

    /// A sync that begins now.
    fn begin(&self) -> Round {
        let waiting = self.local.pending.keys().filter(|id| !self.too_large.contains(*id));
        Round {
            turn: Arc::clone(&self.turn),
            restored: self.restored,
            waiting: waiting.cloned().collect(),
            ..Round::default()
        }
    }

    /// Settles `answer`, the one to the last request of `round`, and says what
    /// to ask next: nothing when the sync is over. It is over as well when
    /// this is not the collection it began with, but one that was put in its
    /// place meanwhile: the answer is none for this one, and the transport may
    /// be another person's.
    fn next(
        &mut self,
        round: &mut Round,
        answer: Option<Answer>,
    ) -> Result<Option<Ask>, SyncError> {
        if !Arc::ptr_eq(&round.turn, &self.turn) {
            return Ok(None);
        }
        if let Some(answer) = answer
            && self.answered(round, answer)?
        {
            return Ok(None);
        }
        Ok(Some(self.ask(round)))
    }

    /// The next request of `round`: a push of the local writes, as many at a
    /// time as a request takes, until each was sent once; then a pull.
    fn ask(&mut self, round: &mut Round) -> Ask {
        if round.restored != self.restored {
            *round = self.begin();
        }
        round.sent.clear();
        round.size = 0;
        for change in round.waiting.iter().filter_map(|id| self.local.pending.get(id)) {
            let with_it = round.size.saturating_add(bytes(change));
            if with_it > self.part && !round.sent.is_empty() {
                break;
            }
            round.size = with_it;
            round.sent.insert(change.id.clone(), change.clone());
        }
        if !round.sent.is_empty() {
            return Ask::Push(Push {
                changes: round.sent.values().cloned().collect(),
                versions: BTreeMap::from([(T::COLLECTION.to_owned(), T::VERSION)]),
                epoch: self.local.bases_from(),
            });
        }
        self.local.read_with(self.filter.as_ref());
        let (since, epoch) = match &self.local.rebuild {
            Some(rebuild) => (rebuild.cursor, rebuild.epoch),
            None => (self.local.cursor, self.local.epoch),
        };
        Ask::Pull(Pull {
            collection: T::COLLECTION.into(),
            since,
            filter: self.filter.clone(),
            version: T::VERSION,
            epoch,
        })
    }

    /// Settles the answer to the last request of `round`, and says whether it
    /// was the last one. Each is settled before the next request: one that
    /// fails undoes none before it.
    fn answered(&mut self, round: &mut Round, answer: Answer) -> Result<bool, SyncError> {
        if round.restored != self.restored {
            return Ok(false);
        }
        match answer {
            Answer::Push(Ok(reply)) => {
                let before = round.waiting.len();
                let answers = || reply.accepted.iter().chain(&reply.refused);
                let settled = answers().map(|change| change.id.clone()).collect::<BTreeSet<_>>();
                round.waiting.retain(|id| !settled.contains(id));
                if round.waiting.len() == before {
                    // It answered for none of them; the next sync asks again.
                    round.waiting.clear();
                }
                self.settle(reply, round);
            }
            // This server's limit is a lower one.
            Answer::Push(Err(SyncError::TooLarge)) if round.sent.len() > 1 => {
                self.part = round.size / 2;
            }
            Answer::Push(Err(SyncError::TooLarge)) => {
                for id in round.sent.keys() {
                    round.waiting.retain(|waits| waits != id);
                    if !self.rewritten(id, round) {
                        self.too_large.insert(id.clone());
                    }
                }
            }
            Answer::Push(Err(error)) | Answer::Pull(Err(error)) => return Err(error),
            Answer::Pull(Ok(PullReply::NeedsUpgrade { minimum })) => {
                return Err(SyncError::NeedsUpgrade(minimum));
            }
            Answer::Pull(Ok(PullReply::Changes { changes, cursor, epoch, reset, more })) => {
                if reset {
                    let rebuild = self.local.rebuild.as_ref();
                    if rebuild.map_or(self.local.epoch, |rebuild| rebuild.epoch) == epoch {
                        round.distrust();
                    }
                    self.local.start_over();
                }
                self.page(changes, round);
                if let Some(rebuild) = &mut self.local.rebuild {
                    (rebuild.cursor, rebuild.epoch) = (cursor, epoch);
                } else {
                    (self.local.cursor, self.local.epoch) = (cursor, epoch);
                }
                self.local.more = more;
                if !more {
                    if let Some(rebuild) = self.local.rebuild.take() {
                        self.local.finish(rebuild, round);
                    }
                    self.local.settle_unread(round);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether the record `id` was written again since `round` sent it.
    fn rewritten(&self, id: &str, round: &Round) -> bool {
        let sent = round.sent.get(id).map(|sent| sent.stamp);
        self.local.pending.get(id).is_some_and(|waits| Some(waits.stamp) != sent)
    }

    /// Takes a page of what the server has.
    fn page(&mut self, changes: Vec<Change>, round: &mut Round) {
        for change in &changes {
            self.adopt(change.stamp, &mut round.report);
        }
        let Local { records, pending, rebuild, .. } = &mut self.local;
        let held = rebuild.as_mut().map(|rebuild| &mut rebuild.records);
        let rebuilds = held.is_some();
        let held = held.unwrap_or(records);
        for change in changes {
            // Gone, or not wanted, and never here. Without a filter the first
            // is kept: a write under that id is based on it.
            let nothing = change.value.is_none() && !held.contains_key(&change.id);
            if nothing && self.filter.is_some() {
                continue;
            }
            let waits = pending.get_mut(&change.id).filter(|_| !rebuilds);
            // A local write not yet sent is settled at its push.
            if let Some(waits) = waits {
                if round.has(&change) {
                    waits.base = change.sequence;
                }
                continue;
            }
            held.insert(change.id.clone(), change);
            round.report.received += usize::from(!rebuilds);
        }
    }

    /// Keeps the server's copy of a record that was written here. The server
    /// does not ask for the filter then, and may not tell of the record again.
    fn keep(&mut self, mut change: Change) {
        if self.filter.as_ref().is_some_and(|filter| !filter.matches(&change)) {
            change.value = None;
        }
        self.local.records.insert(change.id.clone(), change);
    }

    fn settle(&mut self, reply: PushReply, round: &mut Round) {
        let epoch = reply.epoch;
        for accepted in reply.accepted {
            self.adopt(accepted.stamp, &mut round.report);
            round.report.sent += 1;
            round.keep(&accepted, epoch);
            if self.rewritten(&accepted.id, round) {
                self.follows(&accepted);
                continue;
            }
            self.local.pending.remove(&accepted.id);
            self.keep(accepted);
        }
        for refused in reply.refused {
            self.adopt(refused.stamp, &mut round.report);
            if self.rewritten(&refused.id, round) {
                // The newer write is settled at its own push. The server may
                // have had this one already, and only its answer was lost.
                if round.sent.get(&refused.id).is_some_and(|sent| sent.value == refused.value) {
                    round.keep(&refused, epoch);
                    self.follows(&refused);
                }
                continue;
            }
            round.keep(&refused, epoch);
            if let Some(wrote) = self.local.pending.remove(&refused.id) {
                let conflicts = &mut self.local.conflicts;
                let text_waits = wrote.value.is_none() && conflicts.contains_key(&wrote.id);
                if wrote.value != refused.value && !text_waits {
                    conflicts.insert(refused.id.clone(), wrote);
                }
            }
            self.keep(refused);
            round.report.refused += 1;
        }
    }

    /// Bases the write that waits on `kept`, the server's copy of the one that
    /// it was made on.
    fn follows(&mut self, kept: &Change) {
        if let Some(waits) = self.local.pending.get_mut(&kept.id) {
            waits.base = kept.sequence;
        }
    }

    /// Pushes local writes and pulls remote ones, every page of them.
    ///
    /// When the server is in a new epoch (its records are others), the replica reads
    /// everything again and keeps only what the new server sent and its own
    /// writes not yet accepted (which it sends as usual). It never sends
    /// back copies of records the server lost: those may be someone
    /// else's, older than the lost ones, or deleted since.
    ///
    /// Until the last page of such a reading is here, the replica goes on
    /// showing what it had; a first sync, which had nothing, shows the pages
    /// as they arrive. A sync that fails half-way goes on from there at the
    /// next one, also after a restart of the app from a [`Self::snapshot`]
    /// taken in between; [`Self::is_complete`] is `false` until then.
    ///
    /// The collection cannot be read or written until this is done, which may
    /// take as long as the network does. An application that shows it
    /// meanwhile uses [`Self::sync_shared`].
    ///
    /// # Errors
    ///
    /// The transport failed (the writes stay pending, the pages read are
    /// kept), or the server needs a newer application.
    pub async fn sync(&mut self, transport: &dyn SyncTransport) -> Result<SyncReport, SyncError> {
        let mut round = self.begin();
        let mut answer = None;
        while let Some(ask) = self.next(&mut round, answer)? {
            answer = Some(ask.to(transport).await);
        }
        Ok(round.report)
    }

    /// [`Self::sync`] for a collection that is used meanwhile: it is locked to
    /// make a request and to settle the answer, and never while one waits for
    /// the server. What is written in between stays as it is written, and
    /// [`Self::pending`] until the next sync. One sync runs at a time; another
    /// one that is asked for waits, and then syncs what is left.
    ///
    /// To open another person's copy, or another file's, put a new collection
    /// in the place of this one: a sync that is under way ends then, and takes
    /// nothing into the new one. One that waited for it ends too, with an empty
    /// report: sync the new one with a call of its own. Naming another owner
    /// ([`Self::set_owner`]) ends them in the same way. After a
    /// [`Self::restore`] into this one it goes on over the same `transport`,
    /// and sends what waits in the snapshot: restore only a copy of the same
    /// person here.
    ///
    /// # Errors
    ///
    /// As [`Self::sync`].
    pub async fn sync_shared(
        collection: &Mutex<Self>,
        transport: &dyn SyncTransport,
    ) -> Result<SyncReport, SyncError> {
        let lock = || collection.lock().unwrap_or_else(PoisonError::into_inner);
        let turn = Arc::clone(&lock().turn);
        let _turn = turn.lock().await;
        let mut round = lock().begin();
        if !Arc::ptr_eq(&round.turn, &turn) {
            // Another one was put in its place while this waited.
            return Ok(round.report);
        }
        let mut answer = None;
        loop {
            // The lock is let go before the request is sent.
            let next = lock().next(&mut round, answer);
            let Some(ask) = next? else { return Ok(round.report) };
            answer = Some(ask.to(transport).await);
        }
    }
}
