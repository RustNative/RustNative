//! Mutations: changes sent to a server, shown optimistically, rolled back
//! when rejected, and queued while offline (`PLAN.md` Milestone 47).
//!
//! A [`Mutation`] is data — a kind and a JSON payload — so a mutation made
//! while offline can be written to durable storage and sent after the
//! application restarts. The code that sends each kind is registered once
//! with [`QueryClient::register_mutation`].
//!
//! # Lifecycle
//!
//! 1. The mutation's optimistic updates apply to the cached queries at once.
//! 2. **Online**, it is sent. Accepted, the queries it names are
//!    invalidated. Rejected, the optimistic updates are rolled back and the
//!    queries invalidated. In conflict with the server's version, the
//!    client's [`ConflictPolicy`] decides.
//! 3. **Offline** (or when sending finds the server unreachable), it joins
//!    the offline queue, persisted in the [`StateStore`] given to
//!    [`QueryClient::with_offline_queue`]. Coming back online
//!    ([`QueryClient::set_online`]) sends the queue in order.
//!
//! # Deferred writes
//!
//! A queued mutation follows the same contract as the Web backend's offline
//! server calls (`rustnative_server::deferred`; `L8-F8`):
//!
//! - **An idempotency key** ([`MutationRequest::key`]), random and fixed
//!   when the mutation is made, the same on every attempt — after a lost
//!   response, after a restart. A handler sends it as the
//!   `idempotency-key` header, and a `RustNative` server runs the write once.
//! - **An owner** ([`Owner`], named with [`QueryClient::set_owner`]): who
//!   was signed in when the mutation was made. For a signed-in person it is
//!   the owner a `RustNative` server names in the `x-rn-owner` header of
//!   its answers; a handler sends it back as `x-rn-owner`
//!   ([`MutationRequest::owner`]), and the server refuses, unrun, a write
//!   whose owner is not the request's. On the client:
//!   - [`Owner::Unknown`] is the default: until the application names the
//!     owner (it has restored its session, say), nothing is sent and
//!     nothing is dropped; mutations made meanwhile belong to the first
//!     owner named.
//!   - A mutation is sent only while the owner it was made under is the
//!     owner named now: one person's queue is never sent for another.
//!   - Naming another owner after a known one — signing out, or in as
//!     someone else — drops the previous owner's queued mutations unsent.
//!     Naming one after [`Owner::Unknown`] (at startup) drops nothing.
//! - **An expiry**: a mutation still queued [`QUEUE_LIFETIME`] (a day)
//!   after it was made is dropped unsent; a `RustNative` server keeps a key
//!   longer than that (`rustnative_core::server_fn::DEFERRED_MARGIN`).
//!
//! # Migration (2026-12)
//!
//! [`MutationRequest`] gains `key` and `owner`, [`QueuedMutation`] gains
//! `key`, `owner`, and `expires`, and [`MutationStatus`] gains `dropped` and
//! `unsaved` (struct literals must name them; `Default` covers the
//! status). A queue stored by an earlier version has no keys or expiry: it
//! is dropped unsent on upgrade (counted in `dropped`), as a write without a
//! key could run twice. Until the application calls
//! [`QueryClient::set_owner`], queued mutations are held, not sent.
//!
//! Dropped mutations are counted in [`MutationStatus::dropped`]. A queue the
//! store could not read is never overwritten: a transient read error is
//! retried at the next change ([`MutationStatus::unsaved`] meanwhile), and a
//! stored queue that does not decode is set aside
//! ([`StateStore::quarantine`]) before a new one is written (`L8-F7`).
//!
//! [`StateStore`]: rustnative_core::StateStore

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustnative_core::StateStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::query::{Erased, LocalFuture, QueryClient, QueryKey};

/// Where the offline queue is kept in the state store.
pub const OFFLINE_QUEUE_KEY: &str = "rustnative.data.offline-mutations";

/// How long a mutation may wait in the offline queue.
pub const QUEUE_LIFETIME: Duration = rustnative_core::server_fn::DEFERRED_LIFETIME;

/// The first delay before a mutation answered "not yet" is sent again; it
/// doubles with each such answer in a row, up to [`NOT_YET_MOST`].
const NOT_YET_FIRST: Duration = Duration::from_secs(5);

/// The longest delay before a mutation answered "not yet" is sent again.
const NOT_YET_MOST: Duration = Duration::from_secs(60 * 60);

/// The mutations' progress, as components observe it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MutationStatus {
    /// Mutations sent and not yet answered.
    pub pending: usize,
    /// Mutations waiting in the offline queue.
    pub queued: usize,
    /// Mutations the server rejected, since the client was made.
    pub rejected: usize,
    /// Whether the client believes the network is reachable.
    pub online: bool,
    /// Mutations dropped unsent, since the client was made: expired, or
    /// queued under an owner who is no longer signed in.
    pub dropped: usize,
    /// Whether the offline queue's last change could not be written to the
    /// store (or the stored queue could not be read yet); it is kept in
    /// memory and written at the next change.
    pub unsaved: bool,
}

impl Default for MutationStatus {
    fn default() -> Self {
        Self { pending: 0, queued: 0, rejected: 0, online: true, dropped: 0, unsaved: false }
    }
}

/// Why the server did not accept a mutation.
#[derive(Debug, Clone, PartialEq)]
pub enum MutationError {
    /// It will never be accepted as it is.
    Rejected(String),
    /// It conflicts with the server's current version, which is attached.
    Conflict {
        /// The server's version.
        server: Value,
    },
    /// The server could not be reached: the mutation is queued.
    Unreachable(String),
    /// The server has not run it yet and may later: it is busy or failing
    /// (`429`, `5xx`), or an earlier attempt of it is still running (a
    /// `RustNative` server's `409` with `Retry-After`; that run may yet
    /// fail). The mutation is kept and sent again after a growing delay
    /// (5 s, doubling, at most an hour); the mutations after it wait.
    NotYet(String),
}

/// How a conflict with the server's version is resolved.
#[derive(Clone, Copy)]
pub enum ConflictPolicy {
    /// The server's version stands: the mutation is dropped and rolled back.
    ServerWins,
    /// The mutation is sent again with [`MutationRequest::force`] set.
    ClientWins,
    /// The payload is merged with the server's version by the function, and
    /// the result sent with [`MutationRequest::force`] set.
    Merge(fn(client: &Value, server: &Value) -> Value),
}

impl fmt::Debug for ConflictPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ServerWins => "ServerWins",
            Self::ClientWins => "ClientWins",
            Self::Merge(_) => "Merge",
        })
    }
}

/// What a mutation handler is asked to send.
#[derive(Debug, Clone, PartialEq)]
pub struct MutationRequest {
    /// The mutation's kind.
    pub kind: String,
    /// Its payload.
    pub payload: Value,
    /// Whether to overwrite the server's version (after a conflict).
    pub force: bool,
    /// The mutation's idempotency key, the same on every attempt: send it
    /// as the `idempotency-key` header.
    pub key: String,
    /// The owner it was made under, as the server named it: send it as the
    /// `x-rn-owner` header (`None`: it was made signed out).
    ///
    /// Map the answer to the result: a success is `Ok`; `429`, a `5xx`,
    /// and a `409` with `Retry-After` (the write is still running from an
    /// earlier attempt, whose answer was lost) are
    /// [`MutationError::NotYet`] — never a rejection, which would drop a
    /// write that has not run.
    pub owner: Option<String>,
}

/// Who is signed in, as the client knows it ([`QueryClient::set_owner`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owner {
    /// Not known yet: nothing is sent, nothing is dropped.
    #[default]
    Unknown,
    /// No one is signed in.
    SignedOut,
    /// Someone is signed in: the owner the server named for them (the
    /// `x-rn-owner` header of a `RustNative` server's answers).
    Principal(String),
}

/// A mutation waiting in the offline queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedMutation {
    /// The mutation's kind.
    pub kind: String,
    /// Its payload.
    pub payload: Value,
    /// The queries to invalidate once it is sent.
    pub invalidates: Vec<QueryKey>,
    /// Its idempotency key ([`MutationRequest::key`]).
    #[serde(default)]
    pub key: String,
    /// The owner it was made under ([`QueryClient::set_owner`]).
    #[serde(default)]
    pub owner: Owner,
    /// When it expires, in milliseconds since the Unix epoch; a mutation
    /// stored without one (by an earlier version) has expired.
    #[serde(default)]
    pub expires: u64,
}

type Optimistic = Box<dyn FnOnce(Option<Erased>) -> Option<Erased>>;
type Handler = Rc<dyn Fn(MutationRequest) -> LocalFuture<Result<(), MutationError>>>;

/// A change to send; see the [module documentation](self).
pub struct Mutation {
    kind: String,
    payload: Value,
    optimistic: Vec<(QueryKey, Optimistic)>,
    invalidates: Vec<QueryKey>,
}

impl fmt::Debug for Mutation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mutation")
            .field("kind", &self.kind)
            .field("payload", &self.payload)
            .finish_non_exhaustive()
    }
}

impl Mutation {
    /// A mutation of `kind` carrying `payload`.
    pub fn new(kind: impl Into<String>, payload: impl Serialize) -> Self {
        Self {
            kind: kind.into(),
            payload: serde_json::to_value(payload).unwrap_or(Value::Null),
            optimistic: Vec::new(),
            invalidates: Vec::new(),
        }
    }

    /// Changes the query `key`'s cached `D` at once, before the server
    /// answers; rolled back if the server rejects the mutation.
    #[must_use]
    pub fn optimistic<D: Clone + 'static>(
        mut self,
        key: impl Into<QueryKey>,
        change: impl FnOnce(&mut D) + 'static,
    ) -> Self {
        self.optimistic.push((
            key.into(),
            Box::new(move |current: Option<Erased>| {
                let mut data = current?.downcast_ref::<D>()?.clone();
                change(&mut data);
                Some(Rc::new(data) as Erased)
            }),
        ));
        self
    }

    /// Invalidates the queries under `prefix` once the mutation is settled.
    #[must_use]
    pub fn invalidates(mut self, prefix: impl Into<QueryKey>) -> Self {
        self.invalidates.push(prefix.into());
        self
    }
}

pub(crate) struct Mutations {
    handlers: HashMap<String, Handler>,
    conflict: ConflictPolicy,
    queue: VecDeque<QueuedMutation>,
    store: Option<Arc<dyn StateStore>>,
    /// Whether the stored queue has been read (always, without a store).
    loaded: bool,
    owner: Owner,
    /// The keys of mutations made in this run while the owner was unknown:
    /// the first owner named adopts them.
    unowned: std::collections::HashSet<String>,
    replaying: bool,
    /// Answers of "not yet" in a row, for the delay before the next try.
    not_yet: u32,
    /// Whether the application has been told its queue is held.
    told_held: bool,
}

impl Mutations {
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

impl Default for Mutations {
    fn default() -> Self {
        Self {
            handlers: HashMap::new(),
            conflict: ConflictPolicy::ServerWins,
            queue: VecDeque::new(),
            store: None,
            loaded: true,
            owner: Owner::Unknown,
            unowned: std::collections::HashSet::new(),
            replaying: false,
            not_yet: 0,
            told_held: false,
        }
    }
}

/// Now, in milliseconds since the Unix epoch.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// A fresh idempotency key: 128 bits, unique, not secret.
fn fresh_key() -> String {
    use std::fmt::Write as _;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    let mut key = String::with_capacity(32);
    for part in 0..2_u8 {
        // Each `RandomState` is seeded randomly by the standard library.
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(part);
        hasher.write_u64(count);
        hasher.write_u128(nanos);
        #[expect(clippy::let_underscore_must_use, reason = "writing into a `String` cannot fail")]
        let _ = write!(key, "{:016x}", hasher.finish());
    }
    key
}

/// The optimistic values a mutation replaced, to restore on rejection.
type Snapshots = Vec<(QueryKey, Option<Erased>)>;

enum Outcome {
    Settled,
    Queue,
    /// Kept, and tried again after the delay.
    Later,
}

impl QueryClient {
    /// Registers the code that sends mutations of `kind`. It runs on the
    /// executor, off the UI thread.
    pub fn register_mutation<F, Fut>(&self, kind: impl Into<String>, send: F)
    where
        F: Fn(MutationRequest) -> Fut + 'static,
        Fut: Future<Output = Result<(), MutationError>> + Send + 'static,
    {
        // Weak: the handler lives in the client, and must not keep it alive.
        let client = Rc::downgrade(&self.inner);
        let handler: Handler = Rc::new(move |request| {
            let running = client
                .upgrade()
                .and_then(|inner| QueryClient { inner }.background())
                .map(|background| background.offload(send(request)));
            Box::pin(async move {
                match running {
                    Some(running) => running.await,
                    None => Err(MutationError::Unreachable("the client is not attached".into())),
                }
            })
        });
        self.inner.mutations.borrow_mut().handlers.insert(kind.into(), handler);
    }

    /// Queues mutations made while offline in `store`, which keeps them
    /// across restarts; mutations a previous run left queued are loaded now.
    /// Conflicts are resolved by `policy`.
    ///
    /// A queue the store fails to read is read again at the next change
    /// rather than overwritten, and one that does not decode is set aside
    /// ([`StateStore::quarantine`]) (`L8-F7`).
    #[must_use]
    pub fn with_offline_queue(self, store: Arc<dyn StateStore>, policy: ConflictPolicy) -> Self {
        {
            let mut mutations = self.inner.mutations.borrow_mut();
            mutations.store = Some(store);
            mutations.loaded = false;
            mutations.conflict = policy;
        }
        let loaded = self.load_queue();
        let queued = self.inner.mutations.borrow().queue.len();
        self.inner.cache.update(move |cache| {
            cache.mutations.queued = queued;
            cache.mutations.unsaved = !loaded;
        });
        self
    }

    /// Reads the stored queue ahead of what is queued in memory (which is
    /// newer); whether it is read — `false` leaves the store untouched.
    fn load_queue(&self) -> bool {
        let Some(store) = self.inner.mutations.borrow().store.clone() else { return true };
        let stored = match store.load(OFFLINE_QUEUE_KEY) {
            Err(_) => return false,
            Ok(None) => VecDeque::new(),
            Ok(Some(bytes)) => {
                if let Ok(stored) = serde_json::from_slice::<VecDeque<QueuedMutation>>(&bytes) {
                    stored
                } else {
                    // Another version's format: kept aside, never lost.
                    if store.quarantine(OFFLINE_QUEUE_KEY).is_err() {
                        return false;
                    }
                    VecDeque::new()
                }
            }
        };
        let mut mutations = self.inner.mutations.borrow_mut();
        let newer = std::mem::replace(&mut mutations.queue, stored);
        mutations.queue.extend(newer);
        mutations.loaded = true;
        true
    }

    /// Names who is signed in; see the [module documentation](self).
    /// Mutations are sent only while the owner they were made under is the
    /// owner named; naming another owner after a known one drops the
    /// previous owner's queued mutations (signing out clears the queue), and
    /// naming one after [`Owner::Unknown`] drops nothing and adopts the
    /// mutations made meanwhile.
    pub fn set_owner(&self, owner: Owner) {
        let (dropped, changed) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let previous = std::mem::replace(&mut mutations.owner, owner);
            let before = mutations.queue.len();
            let changed = previous != mutations.owner;
            if previous == Owner::Unknown {
                let unowned = std::mem::take(&mut mutations.unowned);
                let current = mutations.owner.clone();
                for queued in &mut mutations.queue {
                    if queued.owner == Owner::Unknown && unowned.contains(&queued.key) {
                        queued.owner = current.clone();
                    }
                }
            } else if changed {
                mutations.queue.retain(|queued| queued.owner != previous);
            }
            (before - mutations.queue.len(), changed)
        };
        if dropped > 0 {
            self.inner.cache.update(move |cache| cache.mutations.dropped += dropped);
        }
        if changed {
            self.persist_queue();
            if self.is_online() {
                self.replay_offline();
            }
        }
    }

    /// Binds the client to the tree's background work. A client used by a
    /// component through [`Self::use_query`] is bound already; one that only
    /// mutates is bound with this.
    pub fn bind(&self, background: rustnative_core::Background) {
        self.attach(background);
    }

    /// The mutations waiting in the offline queue, oldest first.
    #[must_use]
    pub fn queued_mutations(&self) -> Vec<QueuedMutation> {
        self.inner.mutations.borrow().queue.iter().cloned().collect()
    }

    /// Applies `mutation`'s optimistic updates and sends it, or queues it
    /// while offline; see the [module documentation](self).
    pub fn mutate(&self, mutation: Mutation) {
        let Mutation { kind, payload, optimistic, invalidates } = mutation;
        let mut snapshots = Snapshots::new();
        for (key, change) in optimistic {
            let before = self.erased(&key);
            let after = change(before.clone());
            if after.is_some() {
                self.set_erased(&key, after);
                snapshots.push((key, before));
            }
        }
        let owner = self.inner.mutations.borrow().owner.clone();
        let queued = QueuedMutation {
            kind,
            payload,
            invalidates,
            key: fresh_key(),
            owner: owner.clone(),
            expires: now_millis()
                .saturating_add(u64::try_from(QUEUE_LIFETIME.as_millis()).unwrap_or(u64::MAX)),
        };
        if owner == Owner::Unknown {
            // Not sent until the owner is known; the first owner named
            // adopts it.
            let mut mutations = self.inner.mutations.borrow_mut();
            if !std::mem::replace(&mut mutations.told_held, true) {
                rustnative_core::log::error(
                    "rustnative-data: mutations are held, not sent, until the application names \
                     who is signed in (QueryClient::set_owner); held ones expire after a day",
                );
            }
            mutations.unowned.insert(queued.key.clone());
            drop(mutations);
            self.enqueue(queued);
        } else if self.is_online() {
            self.send(queued, snapshots, false);
        } else {
            self.enqueue(queued);
        }
    }

    /// Writes the queue to the store — after reading the stored one, if
    /// that has not succeeded yet, so it is never overwritten unread.
    fn persist_queue(&self) {
        let loaded = self.inner.mutations.borrow().loaded || self.load_queue();
        let mutations = self.inner.mutations.borrow();
        let queued = mutations.queue.len();
        let saved = loaded
            && mutations.store.as_ref().is_none_or(|store| {
                serde_json::to_vec(&mutations.queue)
                    .is_ok_and(|bytes| store.save(OFFLINE_QUEUE_KEY, &bytes).is_ok())
            });
        drop(mutations);
        self.inner.cache.update(move |cache| {
            cache.mutations.queued = queued;
            cache.mutations.unsaved = !saved;
        });
    }

    fn enqueue(&self, mutation: QueuedMutation) {
        self.inner.mutations.borrow_mut().queue.push_back(mutation);
        self.persist_queue();
    }

    fn send(&self, mutation: QueuedMutation, snapshots: Snapshots, replay: bool) {
        let Some(background) = self.background() else {
            if !replay {
                self.enqueue(mutation);
            }
            self.inner.mutations.borrow_mut().replaying = false;
            return;
        };
        self.inner.cache.update(|cache| cache.mutations.pending += 1);
        let client = self.clone();
        background.spawn_local(async move {
            let outcome = client.deliver(&mutation, &snapshots).await;
            client.inner.cache.update(|cache| cache.mutations.pending -= 1);
            match outcome {
                Outcome::Settled => {
                    client.inner.mutations.borrow_mut().not_yet = 0;
                    if replay {
                        // Removed from the queue only now that it is sent,
                        // so a run that ends mid-send sends it next time.
                        client
                            .inner
                            .mutations
                            .borrow_mut()
                            .queue
                            .retain(|queued| queued.key != mutation.key);
                        client.persist_queue();
                        client.replay_next();
                    }
                }
                Outcome::Queue => {
                    if !replay {
                        client.enqueue(mutation);
                    }
                    client.inner.mutations.borrow_mut().replaying = false;
                    client.inner.cache.update(|cache| cache.mutations.online = false);
                }
                Outcome::Later => {
                    if !replay {
                        client.enqueue(mutation);
                    }
                    let delay = {
                        let mut mutations = client.inner.mutations.borrow_mut();
                        mutations.replaying = false;
                        let delay = NOT_YET_FIRST
                            .saturating_mul(2_u32.saturating_pow(mutations.not_yet))
                            .min(NOT_YET_MOST);
                        mutations.not_yet = mutations.not_yet.saturating_add(1);
                        delay
                    };
                    if let Some(background) = client.background() {
                        let again = client.clone();
                        background.clone().spawn_local(async move {
                            background.sleep(delay).await;
                            if again.is_online() {
                                again.replay_offline();
                            }
                        });
                    }
                }
            }
        });
    }

    async fn deliver(&self, mutation: &QueuedMutation, snapshots: &Snapshots) -> Outcome {
        let (handler, policy) = {
            let mutations = self.inner.mutations.borrow();
            (mutations.handlers.get(&mutation.kind).cloned(), mutations.conflict)
        };
        let Some(handler) = handler else {
            rustnative_core::log::error(&format!(
                "rustnative-data: no handler registered for mutation {:?}",
                mutation.kind
            ));
            self.reject(mutation, snapshots);
            return Outcome::Settled;
        };
        let mut request = MutationRequest {
            kind: mutation.kind.clone(),
            payload: mutation.payload.clone(),
            force: false,
            key: mutation.key.clone(),
            owner: match &mutation.owner {
                Owner::Principal(owner) => Some(owner.clone()),
                Owner::Unknown | Owner::SignedOut => None,
            },
        };
        loop {
            match handler(request.clone()).await {
                Ok(()) => {
                    self.invalidate_all(&mutation.invalidates);
                    return Outcome::Settled;
                }
                Err(MutationError::Unreachable(_)) => return Outcome::Queue,
                Err(MutationError::NotYet(_)) => return Outcome::Later,
                Err(MutationError::Conflict { server }) if !request.force => match policy {
                    ConflictPolicy::ServerWins => {
                        self.reject(mutation, snapshots);
                        return Outcome::Settled;
                    }
                    ConflictPolicy::ClientWins => request.force = true,
                    ConflictPolicy::Merge(merge) => {
                        request.payload = merge(&request.payload, &server);
                        request.force = true;
                    }
                },
                Err(MutationError::Rejected(_) | MutationError::Conflict { .. }) => {
                    self.reject(mutation, snapshots);
                    return Outcome::Settled;
                }
            }
        }
    }

    fn reject(&self, mutation: &QueuedMutation, snapshots: &Snapshots) {
        for (key, before) in snapshots.iter().rev() {
            self.set_erased(key, before.clone());
        }
        self.inner.cache.update(|cache| cache.mutations.rejected += 1);
        self.invalidate_all(&mutation.invalidates);
    }

    fn invalidate_all(&self, prefixes: &[QueryKey]) {
        for prefix in prefixes {
            self.invalidate(prefix.clone());
        }
    }

    /// Sends the offline queue, one mutation at a time, in order.
    pub(crate) fn replay_offline(&self) {
        {
            let mut mutations = self.inner.mutations.borrow_mut();
            if mutations.replaying {
                return;
            }
            mutations.replaying = true;
        }
        self.replay_next();
    }

    /// Sends the oldest mutation queued under the owner signed in now,
    /// first dropping the expired ones.
    fn replay_next(&self) {
        let now = now_millis();
        let (expired, next) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let before = mutations.queue.len();
            mutations.queue.retain(|queued| queued.expires > now);
            let expired = before - mutations.queue.len();
            let owner = mutations.owner.clone();
            // Nothing is sent while the owner is unknown.
            let next = (owner != Owner::Unknown)
                .then(|| mutations.queue.iter().find(|queued| queued.owner == owner).cloned())
                .flatten();
            (expired, next)
        };
        if expired > 0 {
            self.inner.cache.update(move |cache| cache.mutations.dropped += expired);
            self.persist_queue();
        }
        match next {
            Some(mutation) => {
                // Its optimistic update was applied when it was made (or
                // lost with the previous run); a rejection now can only
                // invalidate.
                self.send(mutation, Snapshots::new(), true);
            }
            None => self.inner.mutations.borrow_mut().replaying = false,
        }
    }
}
