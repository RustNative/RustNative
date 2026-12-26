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
//!   for that long at most.
//! - A write's `base` must be the sequence the server gave the record the
//!   writer last saw; any other value is outdated.
//! - The server has an epoch, chosen when it starts. A replica that finds a
//!   new epoch (the server restarted, or was restored) reads everything
//!   again; it keeps its own writes not yet accepted, and drops its copies
//!   of everything the new server lacks. The server keeps its records in
//!   memory only: a restart loses what it held.
//!
//! Migrating from the earlier protocol: [`SyncServer::collection`] takes an
//! [`Access`]; [`SyncServer::push`] and [`SyncServer::pull`] take the
//! principal; [`InMemory::new`] takes the principal it acts as; `Push` and
//! `Pull` carry the epoch, and `PullReply::Changes` the epoch, `reset`, and
//! `more`. A snapshot from before epochs restores with epoch 0: its first
//! sync reads everything again, and its pending writes to records the
//! server holds are refused under server authority (their base predates
//! the epoch).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::{Hlc, HlcClock};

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
    fn upgrade(from: u32, value: Value) -> Result<Value, String> {
        if from == Self::VERSION {
            Ok(value)
        } else {
            Err(format!("no upgrade from version {from}"))
        }
    }
}

/// A merge of two record values: the server's, then the writer's.
pub type MergeFn = Arc<dyn Fn(&Value, &Value) -> Value + Send + Sync>;

/// How a collection settles two writes to the same record.
#[derive(Clone)]
pub enum ConflictPolicy {
    /// The server's copy wins: a write based on an outdated copy is refused
    /// and the writer gets the server's.
    ServerAuthority,
    /// The later-written edit wins, by its writer's hybrid logical clock
    /// stamp (clamped by the server to its own time plus the drift bound),
    /// whichever edit reaches the server first.
    LastWriterWins,
    /// Both are combined by a function of the two values (server's first).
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
/// receive at all.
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
/// refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushReply {
    /// Writes accepted, with the server's sequence numbers and stamps.
    pub accepted: Vec<Change>,
    /// Writes refused, each answered by the server's copy, or by a deletion
    /// when the writer may not see the copy or there is none (an unknown
    /// collection, a write it may not make, a schema with no upgrade).
    pub refused: Vec<Change>,
}

/// The server's answer to a pull.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Why a sync did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// The transport failed (offline); nothing was lost.
    Unreachable(String),
    /// The server needs a newer application.
    NeedsUpgrade(u32),
    /// A record or snapshot could not be read or written.
    Decode(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(error) => write!(formatter, "the server is unreachable: {error}"),
            Self::NeedsUpgrade(minimum) => {
                write!(formatter, "update the application (schema {minimum} or later)")
            }
            Self::Decode(error) => write!(formatter, "a record could not be read: {error}"),
        }
    }
}

impl std::error::Error for SyncError {}

/// How a replica talks to the server.
#[async_trait::async_trait]
pub trait SyncTransport: Send + Sync {
    /// Sends writes.
    async fn push(&self, push: Push) -> Result<PushReply, SyncError>;
    /// Asks for changes.
    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError>;
}

/// A record as the server holds it: its latest change and its owner.
#[derive(Clone)]
struct Stored {
    change: Change,
    owner: String,
}

/// Where a record is kept: its owner's namespace under [`Access::Owner`]
/// (empty otherwise), and its id.
type Key = (String, String);

struct CollectionState {
    policy: ConflictPolicy,
    access: Access,
    version: u32,
    minimum_readable: u32,
    upgrade: Arc<dyn Fn(u32, Value) -> Result<Value, String> + Send + Sync>,
    records: BTreeMap<Key, Stored>,
    /// Record keys by their current sequence, so a pull reads only what is
    /// newer than its cursor.
    by_sequence: BTreeMap<u64, Key>,
}

impl CollectionState {
    /// Under [`Access::Owner`] every principal has its own namespace: an id
    /// another principal uses is neither visible nor taken, so a write
    /// cannot tell whether it exists.
    fn key(&self, principal: &str, id: &str) -> Key {
        let namespace = if matches!(self.access, Access::Owner) { principal } else { "" };
        (namespace.to_owned(), id.to_owned())
    }
}

/// The stamp after `stamp`.
const fn successor(stamp: Hlc) -> Hlc {
    match stamp.counter.checked_add(1) {
        Some(counter) => Hlc { counter, ..stamp },
        None => Hlc { wall: stamp.wall.saturating_add(1), counter: 0, ..stamp },
    }
}

/// The server side of sync: every collection's current records, in
/// sequence order, with who owns each.
pub struct SyncServer {
    collections: BTreeMap<String, CollectionState>,
    sequence: u64,
    epoch: u64,
    clock: HlcClock,
    notify: tokio::sync::broadcast::Sender<u64>,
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
            sequence: 0,
            epoch: fresh_epoch(),
            clock: HlcClock::new(0),
            notify: tokio::sync::broadcast::channel(64).0,
        }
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
                records: BTreeMap::new(),
                by_sequence: BTreeMap::new(),
            },
        );
        self
    }

    /// The latest sequence.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// This server's epoch: chosen when it was made, so a replica can tell
    /// a restarted server from the one its cursor came from.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// A receiver told the sequence after every accepted write (server
    /// push: a replica waiting on it syncs when something changed).
    #[must_use]
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<u64> {
        self.notify.subscribe()
    }

    /// Applies a push from `principal` (the application's stable id for
    /// the signed-in user). Every write is accepted or refused.
    ///
    /// A write keeps the stamp its writer gave it, so last writer wins
    /// follows the order edits were written in, but the stamp is clamped to
    /// at most this server's wall time plus its clock's drift bound: a
    /// forged far-future stamp wins for that long at most.
    pub fn push(&mut self, principal: &str, push: Push) -> PushReply {
        let mut reply = PushReply { accepted: Vec::new(), refused: Vec::new() };
        let bases_trusted = push.epoch == self.epoch;
        let limit =
            self.clock.now().wall.saturating_add(
                u64::try_from(self.clock.max_drift().as_millis()).unwrap_or(u64::MAX),
            );
        for mut change in push.changes {
            let Some(state) = self.collections.get_mut(&change.collection) else {
                reply.refused.push(change.absent());
                continue;
            };
            let key = state.key(principal, &change.id);
            let existing = state.records.get(&key).cloned();
            let owner =
                existing.as_ref().map_or(principal, |stored| stored.owner.as_str()).to_owned();
            let refusal = existing
                .as_ref()
                .filter(|stored| state.access.allows(principal, &stored.owner, Operation::Read))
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
            let stamp = if change.stamp.wall > limit {
                Hlc { wall: limit, counter: 0, replica: change.stamp.replica }
            } else {
                change.stamp
            };
            let readable = existing.as_ref().is_none_or(|stored| {
                state.access.allows(principal, &stored.owner, Operation::Read)
            });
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
            self.sequence += 1;
            let based_on = existing.as_ref().map_or(0, |stored| stored.change.sequence);
            let accepted =
                Change { value, stamp, base: based_on, sequence: self.sequence, ..change };
            state.by_sequence.remove(&based_on);
            state.by_sequence.insert(accepted.sequence, key.clone());
            state.records.insert(key, Stored { change: accepted.clone(), owner });
            reply.accepted.push(accepted);
        }
        if !reply.accepted.is_empty() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "no subscriber is listening, which is not an error"
            )]
            let _ = self.notify.send(self.sequence);
        }
        reply
    }

    /// Answers a pull from `principal`: the records it may read, newer than
    /// its cursor, at most [`PAGE`] at a time.
    #[must_use]
    pub fn pull(&self, principal: &str, pull: &Pull) -> PullReply {
        let reset = pull.epoch != self.epoch;
        let Some(state) = self.collections.get(&pull.collection) else {
            let (cursor, epoch) = (self.sequence, self.epoch);
            return PullReply::Changes { changes: Vec::new(), cursor, epoch, reset, more: false };
        };
        if pull.version < state.minimum_readable {
            return PullReply::NeedsUpgrade { minimum: state.minimum_readable };
        }
        let since = if reset { 0 } else { pull.since };
        let mut changes = Vec::new();
        let mut scanned = since;
        let mut more = false;
        for (&sequence, key) in state.by_sequence.range(since.saturating_add(1)..) {
            if changes.len() == PAGE {
                more = true;
                break;
            }
            scanned = sequence;
            let Some(stored) = state.records.get(key) else { continue };
            if state.access.allows(principal, &stored.owner, Operation::Read)
                && pull.filter.as_ref().is_none_or(|filter| filter.matches(&stored.change))
            {
                changes.push(stored.change.clone());
            }
        }
        let cursor = if more { scanned } else { self.sequence };
        PullReply::Changes { changes, cursor, epoch: self.epoch, reset, more }
    }
}

/// A transport to a server in the same process, acting as one principal,
/// which can be taken offline (for tests and examples).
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
        Ok(self.server.lock().unwrap_or_else(PoisonError::into_inner).push(&self.principal, push))
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.check()?;
        Ok(self.server.lock().unwrap_or_else(PoisonError::into_inner).pull(&self.principal, &pull))
    }
}

/// The records a replica holds, with what it has not sent yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Local {
    records: BTreeMap<String, Change>,
    pending: BTreeMap<String, Change>,
    cursor: u64,
    /// The server epoch `cursor` and the records' sequences come from.
    #[serde(default)]
    epoch: u64,
}

/// A local-first replicated collection of `T`.
pub struct SyncedCollection<T: Record> {
    local: Local,
    clock: Arc<HlcClock>,
    filter: Option<Filter>,
    _record: std::marker::PhantomData<fn() -> T>,
}

/// What one sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Local writes the server accepted.
    pub sent: usize,
    /// Local writes the server refused (its copy, or the record's absence,
    /// is now local).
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
        Self { local: Local::default(), clock, filter: None, _record: std::marker::PhantomData }
    }

    /// Replicates only what `filter` selects.
    #[must_use]
    pub fn filtered(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// The local copy, serialized, to persist (offline survives a restart).
    ///
    /// # Errors
    ///
    /// The copy does not serialize.
    pub fn snapshot(&self) -> Result<Value, SyncError> {
        serde_json::to_value(&self.local).map_err(|error| SyncError::Decode(error.to_string()))
    }

    /// Restores a [`Self::snapshot`].
    ///
    /// # Errors
    ///
    /// `snapshot` is not one; the local copy is left as it was.
    pub fn restore(&mut self, snapshot: Value) -> Result<(), SyncError> {
        self.local = serde_json::from_value(snapshot)
            .map_err(|error| SyncError::Decode(rustnative_core::log::json_error(&error)))?;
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
            base: self.local.records.get(&record.id()).map_or(0, |current| current.sequence),
            sequence: 0,
        };
        self.local.records.insert(change.id.clone(), change.clone());
        self.local.pending.insert(change.id.clone(), change);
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
            base: self.local.records.get(id).map_or(0, |current| current.sequence),
            sequence: 0,
        };
        self.local.records.insert(id.to_owned(), change.clone());
        self.local.pending.insert(id.to_owned(), change);
    }

    /// Writes not yet accepted.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.local.pending.len()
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

    /// Pushes local writes and pulls remote ones, every page of them.
    ///
    /// When the server is in a new epoch (it restarted), the replica reads
    /// everything again and keeps only what the new server sent and its own
    /// writes not yet accepted (which it sends as usual). It never sends
    /// back copies of records the server lost: those may be someone
    /// else's, older than the lost ones, or deleted since.
    ///
    /// # Errors
    ///
    /// The transport failed (the writes stay pending), or the server needs
    /// a newer application.
    pub async fn sync(&mut self, transport: &dyn SyncTransport) -> Result<SyncReport, SyncError> {
        let mut report = SyncReport::default();
        if !self.local.pending.is_empty() {
            let changes: Vec<Change> = self.local.pending.values().cloned().collect();
            let versions = BTreeMap::from([(T::COLLECTION.to_owned(), T::VERSION)]);
            let reply = transport.push(Push { changes, versions, epoch: self.local.epoch }).await?;
            for accepted in reply.accepted {
                self.adopt(accepted.stamp, &mut report);
                self.local.pending.remove(&accepted.id);
                self.local.records.insert(accepted.id.clone(), accepted);
                report.sent += 1;
            }
            for refused in reply.refused {
                self.adopt(refused.stamp, &mut report);
                self.local.pending.remove(&refused.id);
                self.local.records.insert(refused.id.clone(), refused);
                report.refused += 1;
            }
        }
        // The ids the server delivered since a reset: the rest it lacks.
        let mut rebuilt: Option<BTreeSet<String>> = None;
        loop {
            let pull = Pull {
                collection: T::COLLECTION.into(),
                since: self.local.cursor,
                filter: self.filter.clone(),
                version: T::VERSION,
                epoch: self.local.epoch,
            };
            match transport.pull(pull).await? {
                PullReply::NeedsUpgrade { minimum } => {
                    return Err(SyncError::NeedsUpgrade(minimum));
                }
                PullReply::Changes { changes, cursor, epoch, reset, more } => {
                    if reset {
                        rebuilt = Some(BTreeSet::new());
                    }
                    for change in changes {
                        self.adopt(change.stamp, &mut report);
                        if let Some(held) = rebuilt.as_mut() {
                            held.insert(change.id.clone());
                        }
                        // A local write not yet sent is settled at its push.
                        if !self.local.pending.contains_key(&change.id) {
                            self.local.records.insert(change.id.clone(), change);
                            report.received += 1;
                        }
                    }
                    self.local.cursor = cursor;
                    self.local.epoch = epoch;
                    if !more {
                        break;
                    }
                }
            }
        }
        if let Some(held) = rebuilt {
            let pending = &self.local.pending;
            self.local.records.retain(|id, _| held.contains(id) || pending.contains_key(id));
            // A pending write's base is a sequence of the old epoch.
            for change in self.local.pending.values_mut() {
                change.base = 0;
            }
        }
        Ok(report)
    }
}
