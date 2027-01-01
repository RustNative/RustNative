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
//! A payload that JSON cannot hold (a map whose keys are tuples, say) stops
//! the mutation before any of this: [`QueryClient::mutate`] returns a
//! [`PayloadError`], and nothing is shown, stored, or sent.
//!
//! 1. The mutation's optimistic updates apply to the cached queries at once.
//!    Until it is settled no fetch replaces them: the server may have
//!    answered before the change. Where there is nothing to replace (the
//!    query is still loading, or was collected with the mutation on its
//!    way), an answer is taken, and the updates made on top of it.
//! 2. It joins the queue, and is written to the [`StateStore`] given to
//!    [`QueryClient::with_offline_queue`]. It leaves both once it is
//!    settled, so a run that ends in between leaves it for the next one.
//! 3. **Online**, the queue is sent, **one mutation at a time, in the order
//!    they were made**: a mutation waits for the ones before it. Accepted,
//!    the queries it names, and those it updated optimistically, are
//!    invalidated. Rejected, the optimistic updates are rolled back and the
//!    queries invalidated. In conflict with the server's version, the
//!    client's [`ConflictPolicy`] decides. When the server cannot say whether
//!    it ran ([`MutationError::OutcomeUnknown`]), it is not sent again: it is
//!    rolled back as a rejected one is, and the queries show what the server
//!    has. [`MutationStatus::unknown`] counts these.
//! 4. **Not accepted yet**, it stays the first of the queue, and nothing
//!    overtakes it. It is sent again after a growing delay (5 s, doubling, at
//!    most an hour): when the server was not reached
//!    ([`MutationError::Unreachable`]; the client then shows itself offline,
//!    and coming back online sends it at once), when it answered "not yet"
//!    ([`MutationError::NotYet`]), when something the handler needed first
//!    failed ([`MutationError::NotSent`]), and when it did not answer within
//!    the send limit ([`QueryClient::with_send_limit`]). [`Cache::held_up`]
//!    says which mutation, why, and how often, so an application can show it
//!    and offer to give it up ([`QueryClient::discard`]).
//! 5. **Told that it is offline** ([`QueryClient::set_online`]), the client
//!    sends nothing until it is told otherwise. It still takes over what
//!    others left, and no other client of the process sends that then: tell
//!    all of them the same.
//! 6. **Without a handler for its kind** (a new version renamed it, say, or
//!    registers it late), it stays in the queue, unsent, until one is
//!    registered, which starts it, or until it expires. It is the one
//!    exception to the order: what is made after it overtakes it, unless it
//!    may be about the same thing. See [below](#a-kind-without-a-handler).
//!
//! All this runs in the component tree that used the client last, and goes on
//! in another when that one ends; without a tree, mutations are stored, and
//! sent when one attaches. See [`query`](crate::query).
//!
//! # A kind without a handler
//!
//! What the queue knows of a mutation's subject is the queries it names:
//! those it [invalidates](Mutation::invalidates) and those it
//! [updates](Mutation::optimistic). Two mutations **may be about the same
//! thing** when a query of one is a query of the other, or above or below it
//! (`todos` and `todos/1`), and when one of them names none, as nobody can tell
//! then. So, while a mutation has no handler:
//!
//! - A later one that may be about the same thing waits for it. Sent first, it
//!   would be overwritten by the older change later on. What may be about the
//!   same thing as one that waits so waits too.
//! - Every other one is sent, in order.
//! - One that names no queries holds up everything made after it. Name them.
//! - Another client of this process, or another process, that has the handler
//!   sends it. Until then no client holds it: each lists it. A client looks
//!   for such ones every ten minutes, if it has no reason to look earlier.
//!
//! No hold lasts: a mutation expires [`QUEUE_LIFETIME`] after it was made, by
//! the system's clock, and there is none without an expiry. It is dropped then,
//! unsent, as any other, and what waited for it is sent, unless it has expired
//! too: what was made soon after it has as little time left. Where the clock
//! was ahead when the mutation was made and is set back later, the hold lasts
//! longer than a day, by as much.
//!
//! [`MutationStatus::unhandled`] counts them,
//! [`QueryClient::unhandled_mutations`] lists them, both without those that
//! another client of this process sends, and [`Cache::waiting`] says what waits
//! for which, those included. The log names each such kind once, in the turn
//! after the queue is loaded and a tree is there. The application can
//! register a handler of the old kind, make another kind of one
//! ([`QueryClient::rename_mutation`]), or drop it ([`QueryClient::discard`]).
//! A version before 2026-12 on the same store still rejects them.
//!
//! # Deferred writes
//!
//! A mutation, made online or not, follows the same contract as the Web
//! backend's offline server calls (`rustnative_server::deferred`; `L8-F8`):
//!
//! - **An idempotency key** ([`MutationRequest::key`]), random and fixed
//!   when the mutation is made, the same on every attempt — after a lost
//!   response, after a restart — so a `RustNative` server runs the write
//!   once. An [`Endpoint`](crate::Endpoint) called by the handler sends it
//!   as the `idempotency-key` header, without the handler doing anything:
//!   - Each distinct request has a key of its own. A handler's first write
//!     has the mutation's; the second, the same with `.2` after it, and so
//!     on, in the order the handler sends them, which must be the same on
//!     every attempt. A request repeated by the handler (its own retry, say)
//!     repeats its key, so two writes meant to happen twice must differ.
//!   - The forced request after a conflict ([`ConflictPolicy`]) is another
//!     request: its key is the first one's with `-forced` after it.
//!   - **A handler that sends its write another way must send the key
//!     itself.** Every mutation is sent again when the application ended
//!     before its answer, so without the key it can run twice.
//! - **An owner** ([`Owner`], named with [`QueryClient::set_owner`]): who
//!   was signed in when the mutation was made. For a signed-in person it is
//!   the owner a `RustNative` server names in the `x-rn-owner` header of
//!   its answers; it is sent back as `x-rn-owner`, as the key is
//!   ([`MutationRequest::owner`]), and the server refuses, unrun, a write
//!   whose owner is not the request's. One made signed out says so
//!   (`x-rn-signed-out`), and is refused once someone is signed in to the
//!   session, as when another process that shares it signed them in: it is
//!   rejected and rolled back. On the client:
//!   - [`Owner::Unknown`] is the default: until the application names the
//!     owner (it has restored its session, say), nothing is sent and
//!     nothing is dropped; mutations made meanwhile belong to the first
//!     owner named.
//!   - A mutation is sent only while the owner it was made under is the
//!     owner named now: one person's queue is never sent for another.
//!   - Naming another owner after a known one — signing out, or in as
//!     someone else — drops everything of the previous owner's: see
//!     [`QueryClient::set_owner`]. Naming one after [`Owner::Unknown`] (at
//!     startup) drops nothing, so what someone else's run left queued stays
//!     stored until it expires, or until they sign in again.
//! - **An expiry**: a mutation still queued [`QUEUE_LIFETIME`] (a day)
//!   after it was made is dropped unsent and rolled back; a `RustNative`
//!   server keeps a key longer than that
//!   (`rustnative_core::server_fn::DEFERRED_MARGIN`).
//!
//! # Several clients on one store
//!
//! Each client (one per window, say) sends the mutations it made, in its
//! order; between two clients there is none, as between two devices. What a
//! client left when it was dropped or its last tree ended, and what an
//! earlier run left, is taken over by the next client of that owner that
//! changes its queue, reconnects, or starts. A client whose mutations were
//! taken over sends what it makes next after them. Where two clients share
//! what was left, as only one of them has a handler for some of it, a mutation
//! taken over waits for the other client's earlier ones that may be about the
//! same thing: a client looks every 10 s whether those have been sent. No
//! client writes over another's entries, in this process or in another one:
//! each changes the stored queue in one step ([`StateStore::update`]).
//!
//! **Two processes** on one store share its queue: either sends the oldest
//! mutation, one at a time between them. In the step that picks a mutation, a
//! process claims it for 30 s ([`StateStore::update`] shows it to one of
//! them only), and renews the claim every 10 s while it sends. **A handler
//! begins only on a claim that has not lapsed**: a process that was suspended
//! after it claimed a mutation, and before it sent it, claims it again, or
//! leaves it to the one that has it by then. The store is asked right before
//! the future the handler returned is first polled, and not again:
//!
//! - What the handler does before its first byte leaves (it renews a token,
//!   say), its own retries, and its second write are not checked.
//! - A handler can be called, and its future dropped unpolled, more than once
//!   for one attempt. What it does before it returns the future is repeated.
//!
//! A claim that lapsed, its process having ended, may be taken over, so the
//! mutation is sent again under the same key. That is also so for a process
//! that did not renew its claim in time while its request was on its way: it
//! was suspended, its UI thread stood still for some 20 s, it could not write
//! to the store, or the system clock was set by more than ten seconds. Both
//! have then sent it. A server that honours the key runs it once; **one that
//! ignores keys can see that write twice**, as it can after a lost answer.
//!
//! A claim is judged by the system clock, so **a store that two machines
//! share is not supported**: where their clocks differ, both send. Give each
//! machine a store of its own.
//!
//! # Migration (2026-12)
//!
//! - The closure of [`Mutation::optimistic`] is a `Fn`, not an `FnOnce`: it
//!   can run again. One that moved a captured value into the data clones it.
//! - [`QueryClient::queued_mutations`] has the mutation being sent too, and
//!   none of another owner's.
//! - A client that finds the server unreachable tries again by itself, after
//!   a growing delay; [`QueryClient::set_online`]`(false)` stops that. An
//!   error of [`Endpoint::write`](crate::Endpoint::write) that is not the
//!   transport's is no longer [`MutationError::Unreachable`].
//! - **Handlers must honour the key for mutations made online too.** A
//!   mutation made online used to be in memory alone; it is now stored, and
//!   sent again by the next run if this one ends before the answer. A
//!   handler using an [`Endpoint`](crate::Endpoint) does; any other sends
//!   [`MutationRequest::key`].
//! - Mutations are sent one at a time, in the order they were made. They
//!   used to be sent together while online.
//! - After a conflict the forced request has its own key. A handler still
//!   tells the server to overwrite, from [`MutationRequest::force`].
//! - Naming another owner after a known one empties the query cache and
//!   cancels what is in flight.
//! - [`MutationRequest`] gains `key` and `owner`, [`QueuedMutation`] gains
//!   `key`, `owner`, `expires`, and `force`, and [`MutationStatus`] gains
//!   `dropped` and `unsaved` (struct literals must name them; `Default`
//!   covers the status). So do `updates` in [`QueuedMutation`] and
//!   `unhandled` in [`MutationStatus`].
//! - A mutation whose kind has no handler is kept until one is registered. It
//!   used to be rejected.
//! - **Breaking:** [`QueryClient::mutate`] returns a
//!   `Result<(), `[`PayloadError`]`>`: a payload that JSON cannot hold is
//!   refused. It used to be sent as `null`, as if that were the write. Keep
//!   what the person entered, and tell them.
//! - [`MutationError`] gains `OutcomeUnknown` and `NotSent` (a `match` on it
//!   must name them), and [`MutationStatus`] gains `unknown`.
//!   [`Endpoint::write`](crate::Endpoint::write) used to take a write whose
//!   first answer the server had not kept for accepted.
//! - The server's version in [`MutationError::Conflict`], and the second
//!   argument of [`ConflictPolicy::Merge`], are an `Option`: `None` when the
//!   answer had no version in it, which used to look like a `null` one. The
//!   function returns an `Option` too: `Some` of what it returned before, or
//!   `None` to reject the mutation. Without the server's version, a merge
//!   that cannot be done safely must be able to refuse, as it would overwrite
//!   what it has not seen.
//! - A queue stored by an earlier version has no keys or expiry: it is
//!   dropped unsent on upgrade (counted in `dropped`), as a write without a
//!   key could run twice. Until the application calls
//!   [`QueryClient::set_owner`], queued mutations are held, not sent.
//!
//! # The stored queue
//!
//! The store holds `{"version":2,"written":{…},"mutations":[…]}`, oldest
//! first. Version 1 was the bare list, and is still read. The mutation being
//! sent has a `claim`; an earlier version ignores that and `written`.
//!
//! Dropped mutations are counted in [`MutationStatus::dropped`]. A queue the
//! store could not read is never overwritten: a read or write error is
//! logged, and retried at the next change and after a delay of half a minute
//! at most ([`MutationStatus::unsaved`] meanwhile; when a mutation waits for
//! it, [`Cache::held_up`] has the store's error). A stored queue that does not
//! decode is set aside ([`StateStore::quarantine`]) before a new one is
//! written (`L8-F7`); one entry that does not decode stays where it is,
//! unsent, until it expires (at once, when it has no expiry to read).
//!
//! **A queue that the store lost is put back.** `written` names the last
//! writes, so a running client sees that the stored queue is gone, or is one
//! from before (its file was deleted, or damaged and the previous one read).
//! That is logged, and what this process made, or found stored when it
//! started, is stored again from memory:
//!
//! - What another process made is left to that one.
//! - What a sign-out dropped, or the person gave up, in whichever process, is
//!   not put back. It is noted under a key of its own, without a name, until it
//!   would have expired.
//! - A mutation that another process sent since this one last looked cannot be
//!   told from a lost one. It is sent again, under the same key; so is one that
//!   is on its way elsewhere.
//! - What no running client remembers is lost.
//! - **A loss cannot always be told from sending**, and the mutations it took
//!   are then gone, unsent: when the store went back to an older queue, and
//!   others wrote more than 16 times before a client that knew the newer one
//!   looked; or when an earlier version of this crate, which does not keep
//!   `written`, wrote in between. The log says how many are not there any more.
//!
//! # Wiping the queue
//!
//! **Removing [`OFFLINE_QUEUE_KEY`] from the store wipes nothing while a
//! client runs**: that is a store that lost the queue. In each window, and in
//! each process:
//!
//! - [`QueryClient::set_owner`] with another owner ([`Owner::SignedOut`], say)
//!   drops everything of the person who was named before;
//! - or [`QueryClient::discard`], for each of
//!   [`QueryClient::queued_mutations`], keeps them signed in.
//!
//! Either is final: a store that loses the queue afterwards, or goes back to
//! the one before, does not bring them back. (One that loses everything, the
//! note of what was dropped too, does in a process where the person is still
//! named and which was not told; they are sent as that person, from there.)
//!
//! [`StateStore`]: rustnative_core::StateStore
//! [`Cache::held_up`]: crate::Cache::held_up
//! [`Cache::waiting`]: crate::Cache::waiting

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rustnative_core::log::json_error;
use rustnative_core::{ServiceError, StateStore, TaskHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::Carrying;
use crate::query::{AttachmentId, Erased, LocalFuture, QueryClient, QueryKey, Timer, caught};
use crate::stored;

/// Where the offline queue is kept in the state store.
pub const OFFLINE_QUEUE_KEY: &str = "rustnative.data.offline-mutations";

/// Where the mutations that a sign-out dropped, or the person gave up, are
/// noted. Apart from the queue: when the store loses that, or goes back to an
/// older one, every process sees by it that they are not to be sent.
#[doc(hidden)]
pub const DROPPED_KEY: &str = "rustnative.data.offline-mutations.dropped";

/// The version of [`Dropped`] this version writes.
const DROPPED_VERSION: u32 = 1;

/// What is stored under [`DROPPED_KEY`]. It names nobody.
#[derive(Serialize, Deserialize)]
struct Dropped {
    version: u32,
    /// The first keys, and when each mutation expires, and its note with it.
    dropped: BTreeMap<String, u64>,
}

fn decode_dropped(bytes: &[u8]) -> Result<BTreeMap<String, u64>, String> {
    let stored = serde_json::from_slice::<Dropped>(bytes).map_err(|error| json_error(&error))?;
    if stored.version != DROPPED_VERSION {
        return Err(format!("it is a note of version {}", stored.version));
    }
    Ok(stored.dropped)
}

/// Notes in `store` what `owed` gives up, and what only the store knows of the
/// person who signed out; all that has been given up.
fn note_dropped(
    store: &dyn StateStore,
    owed: &mut [Change],
    now: u64,
) -> Result<BTreeMap<String, u64>, ServiceError> {
    let gives_up = owed.iter().any(|change| matches!(change, Change::GiveUp(..)));
    if gives_up {
        let queue = store.load(OFFLINE_QUEUE_KEY)?;
        // One that does not decode is set aside when the queue is changed.
        if let Some(Ok(stored)) = queue.map(|queue| decode_queue(&queue)) {
            for change in &mut *owed {
                change.note(&stored.mutations);
            }
        }
    } else {
        match store.load(DROPPED_KEY)?.map(|bytes| decode_dropped(&bytes)) {
            None => return Ok(BTreeMap::new()),
            Some(Ok(dropped)) => return Ok(dropped),
            Some(Err(_)) => {} // set aside, and said, below
        }
    }
    let mut dropped = BTreeMap::new();
    stored::change(store, DROPPED_KEY, decode_dropped, |stored| {
        dropped = stored.unwrap_or_default();
        let known = dropped.len();
        for change in &*owed {
            if let Change::GiveUp(_, keys) = change {
                dropped.extend(keys.iter().map(|(key, expires)| (key.clone(), *expires)));
            }
        }
        if dropped.len() == known {
            return Ok(None);
        }
        dropped.retain(|_, expires| *expires > now);
        let note = Dropped { version: DROPPED_VERSION, dropped: dropped.clone() };
        serde_json::to_vec(&note).map(Some).map_err(|error| ServiceError::new(error.to_string()))
    })?;
    Ok(dropped)
}

/// The version of the stored queue this version writes (`docs/formats.md`).
const QUEUE_VERSION: u32 = 2;

/// The stored queue.
#[derive(Serialize, Deserialize)]
struct StoredQueue<Q> {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written: Option<History>,
    mutations: Q,
}

/// Which writes the stored queue is the outcome of. A client that has seen one
/// of them sees by it that the store has since lost the queue, or gone back to
/// an older one ([`Mutations::restore`]): without it, a mutation that is not
/// there any more would look sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct History {
    /// The queue's own name: one begun anew has another.
    queue: String,
    /// How many times it has been written.
    count: u64,
    /// The names of the last of those writes, the newest last.
    last: Vec<String>,
    /// Whether it was begun over a queue of an earlier version, which names no
    /// writes. Who saw another one before cannot tell whether anything was
    /// lost, and nothing is said to be.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    renamed: bool,
}

impl History {
    // ponytail: how many writes of others a client may miss and still tell
    // that the store went back before the last one it saw; more, and it logs
    // that it cannot.
    const KEPT: usize = 16;

    /// Whether this is `seen`, or came after it. `None` when that cannot be
    /// told: one of them names no writes, or was begun over one that names
    /// none, or there were more writes since than are kept.
    fn follows(&self, seen: &Self) -> Option<bool> {
        if self.queue.is_empty() || seen.queue.is_empty() {
            return None;
        }
        if self.queue != seen.queue {
            return if self.renamed { None } else { Some(false) };
        }
        let Some(since) = self.count.checked_sub(seen.count) else { return Some(false) };
        let since = usize::try_from(since).unwrap_or(usize::MAX);
        self.last.iter().rev().nth(since).map(|write| Some(write) == seen.last.last())
    }

    /// With one more write.
    fn and_one(mut self) -> Self {
        self.count = self.count.saturating_add(1);
        self.last.push(fresh_key().split_off(24));
        let old = self.last.len().saturating_sub(Self::KEPT);
        self.last.drain(..old);
        self
    }

    /// Of a queue that is begun.
    fn begun() -> Self {
        Self { queue: fresh_key().split_off(16), ..Self::default() }
    }
}

/// Reads a stored queue of any version so far; or why it is none.
fn decode_queue(bytes: &[u8]) -> Result<StoredQueue<Vec<Entry>>, String> {
    // Version 1 was the bare list.
    if bytes.trim_ascii_start().starts_with(b"[") {
        let mutations = serde_json::from_slice(bytes).map_err(|error| json_error(&error))?;
        return Ok(StoredQueue { version: 1, written: None, mutations });
    }
    let stored = serde_json::from_slice::<StoredQueue<Vec<Entry>>>(bytes)
        .map_err(|error| json_error(&error))?;
    if stored.version != QUEUE_VERSION {
        return Err(format!("it is a queue of version {}", stored.version));
    }
    Ok(stored)
}

/// How long a mutation may wait in the offline queue.
pub const QUEUE_LIFETIME: Duration = rustnative_core::server_fn::DEFERRED_LIFETIME;

/// The first delay before a mutation answered "not yet" is sent again; it
/// doubles with each such answer in a row, up to [`NOT_YET_MOST`].
const NOT_YET_FIRST: Duration = Duration::from_secs(5);

/// The longest delay before a mutation answered "not yet" is sent again.
const NOT_YET_MOST: Duration = Duration::from_hours(1);

/// The longest delay before a store that failed is asked again: it is on this
/// computer, and mended long before a server that is down.
pub(crate) const STORE_MOST: Duration = Duration::from_secs(30);

/// How long a handler may take, unless [`QueryClient::with_send_limit`] says
/// otherwise: four requests of the default time limit.
const SEND_LIMIT: Duration = Duration::from_secs(120);

/// How long a process's claim to send a mutation lasts, unless renewed.
const LEASE: Duration = Duration::from_secs(30);

/// How often a claim is renewed while the mutation is sent, and another
/// process's progress looked at.
const RENEW: Duration = Duration::from_secs(10);

/// How often a client with nothing to wait for looks at the stored queue: what
/// another left there, unable to send it, may be this one's to send.
const IDLE: Duration = Duration::from_mins(10);

/// The mutations' progress, as components observe it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MutationStatus {
    /// Mutations sent and not yet answered: one at most, as they are sent
    /// one at a time.
    pub pending: usize,
    /// Mutations waiting to be sent.
    pub queued: usize,
    /// Those of [`Self::queued`] whose kind has no handler
    /// ([`QueryClient::unhandled_mutations`]).
    pub unhandled: usize,
    /// Mutations the server rejected, since the client was made or another
    /// owner was named.
    pub rejected: usize,
    /// Mutations that failed because no one can say whether they had their
    /// effect ([`MutationError::OutcomeUnknown`]), since the client was made
    /// or another owner was named. Not counted in [`Self::rejected`].
    pub unknown: usize,
    /// Whether the client believes the network is reachable.
    pub online: bool,
    /// Mutations that expired unsent, since the client was made or another
    /// owner was named. Not counted: what a sign-out drops, and what
    /// [`QueryClient::discard`] does.
    pub dropped: usize,
    /// Whether the offline queue's last change could not be written to the
    /// store (or the stored queue could not be read yet); it is kept in
    /// memory and written at the next change, or after a delay of half a
    /// minute at most.
    pub unsaved: bool,
}

impl Default for MutationStatus {
    fn default() -> Self {
        Self {
            pending: 0,
            queued: 0,
            unhandled: 0,
            rejected: 0,
            unknown: 0,
            online: true,
            dropped: 0,
            unsaved: false,
        }
    }
}

/// The mutation that the rest of the queue waits for, when sending it has
/// failed ([`Cache::held_up`](crate::Cache::held_up)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldUp {
    /// Its key, for [`QueryClient::discard`].
    pub key: String,
    /// Why the last attempt failed.
    pub error: String,
    /// How many attempts in a row have. One that the state store kept from
    /// beginning is none.
    pub attempts: u32,
}

/// A queued mutation that is not sent before another one, which has no handler
/// in this client ([`Cache::waiting`](crate::Cache::waiting)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// Its key.
    pub key: String,
    /// The key of the one it waits for: made before it, and maybe about the
    /// same thing, or as one between them that waits too. It is one of
    /// [`QueryClient::unhandled_mutations`], or another client of this process
    /// sends it.
    pub waits_for: String,
    /// The kind of that one, which has no handler in this client.
    pub kind: String,
}

/// Why the server did not accept a mutation.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum MutationError {
    /// It will never be accepted as it is.
    Rejected(String),
    /// It conflicts with the server's current version. It was refused, so it
    /// had no effect.
    Conflict {
        /// The server's version; `None` when the server did not say. (A
        /// version that is `null` is `Some(Value::Null)`.)
        server: Option<Value>,
    },
    /// It was sent before, and the server cannot say whether that had its
    /// effect: it was cut off, or failed after it may have changed something.
    /// Sent again under its key it only gets the same answer, and under
    /// another key it could run twice, so it is not sent again, whatever the
    /// [`ConflictPolicy`]. It leaves the queue, is rolled back, and its
    /// queries are fetched again ([`MutationStatus::unknown`]).
    OutcomeUnknown(String),
    /// The server could not be reached: the client is offline, and the
    /// mutation is kept and sent again as after [`Self::NotYet`], or as soon
    /// as [`QueryClient::set_online`] says that the network is back.
    Unreachable(String),
    /// As far as is known it was not sent: something the handler needed first
    /// failed (a signature from another service, say), or its client is not set
    /// up to send it (a base URL that is wrong). That says nothing about the
    /// server, so the client goes on showing itself online or offline as it
    /// did. The mutation is kept and sent again as after [`Self::NotYet`].
    NotSent(String),
    /// The server was reached, has not run it yet, and may later: it is busy
    /// or failing (`429`, `5xx`), or an earlier attempt of it is still running (a
    /// `RustNative` server's `409` with `Retry-After`; that run may yet
    /// fail). The mutation is kept and sent again after a growing delay
    /// (5 s, doubling, at most an hour); the mutations after it wait.
    NotYet(String),
}

/// How a conflict with the server's version is resolved.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum ConflictPolicy {
    /// The server's version stands: the mutation is dropped and rolled back.
    ServerWins,
    /// The mutation is sent again with [`MutationRequest::force`] set, as a
    /// new request under its own key. The handler must tell the server to
    /// overwrite.
    ClientWins,
    /// The payload is merged with the server's version by the function, and
    /// the result sent with [`MutationRequest::force`] set. The server's
    /// version is `None` when its answer had none in it: what is sent then
    /// overwrites a version the function has not seen. When it cannot merge
    /// safely it returns `None`, and the mutation is rejected and rolled back.
    /// The function must be deterministic: after a crash it can run again, and
    /// what it returns is sent under the same key as the first time.
    Merge(fn(client: &Value, server: Option<&Value>) -> Option<Value>),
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
    /// The request's idempotency key, the same on every attempt; the forced
    /// request after a conflict has its own. An
    /// [`Endpoint`](crate::Endpoint) sends it; a handler that sends the
    /// write another way sends it as the `idempotency-key` header.
    pub key: String,
    /// The owner it was made under, as the server named it (`None`: it was
    /// made signed out). An [`Endpoint`](crate::Endpoint) sends it; another
    /// way, send it as the `x-rn-owner` header, and `x-rn-signed-out: 1` for
    /// `None`.
    ///
    /// Map the answer to the result as
    /// [`Endpoint::write`](crate::Endpoint::write) does: a success is `Ok`;
    /// `429`, a `5xx`, and a `409` with `Retry-After` (the write is still
    /// running from an earlier attempt, whose answer was lost) are
    /// [`MutationError::NotYet`] — never a rejection, which would drop a
    /// write that has not run. An answer marked `x-rn-replayed` is to a write
    /// that ran before, and its `x-rn-first-status` says how that ended.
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
    /// The queries it updated optimistically. After a restart nothing is left
    /// of the updates, but it is still about these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<QueryKey>,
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
    /// Whether it overwrites the server's version, a conflict having been
    /// resolved ([`MutationRequest::force`]).
    #[serde(default)]
    pub force: bool,
}

impl QueuedMutation {
    /// Whether both may be about the same thing: a query of one is one of the
    /// other's, or above or below it, or one of them names none.
    fn may_be_about(&self, other: &Self) -> bool {
        let of = |queued: &Self| [&queued.invalidates[..], &queued.updates].concat();
        let (ours, theirs) = (of(self), of(other));
        ours.is_empty()
            || theirs.is_empty()
            || ours.iter().any(|one| {
                theirs.iter().any(|other| one.starts_with(other) || other.starts_with(one))
            })
    }
}

/// What an optimistic update makes of a query's data; `None` when there is
/// none of its type.
type Apply = Rc<dyn Fn(Option<&Erased>) -> Option<Erased>>;
/// What a handler answered, or the message of its panic.
type Handled = Result<Result<(), MutationError>, String>;
type Handler = Rc<dyn Fn(MutationRequest, Turn) -> LocalFuture<Result<Handled, NotBegun>>>;

/// The request was not begun, as it was not known to be this process's to
/// begin ([`Turn::has_come`]): for this error of the store, or, with none, as
/// the store has no claim of it that will do.
struct NotBegun(Option<String>);

/// Why [`QueryClient::mutate`] refused a mutation: JSON cannot hold its
/// payload. Nothing of it was shown, stored, or sent.
#[derive(Debug)]
pub struct PayloadError {
    kind: String,
    source: serde_json::Error,
}

impl PayloadError {
    /// The kind of the refused mutation.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }
}

impl fmt::Display for PayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a mutation of kind {:?} cannot be sent: {}", self.kind, self.source)
    }
}

impl std::error::Error for PayloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// A change to send; see the [module documentation](self).
pub struct Mutation {
    kind: String,
    /// Or why it has none, for [`QueryClient::mutate`] to say.
    payload: Result<Value, serde_json::Error>,
    optimistic: Vec<(QueryKey, Apply)>,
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
    /// A mutation of `kind` carrying `payload`. One that JSON cannot hold is
    /// refused by [`QueryClient::mutate`]. A `NaN` or an infinite number in it
    /// is not: `serde_json` writes `null` for those. A server refuses that
    /// for an `f64`, but reads it as `None` for an `Option<f64>`.
    pub fn new(kind: impl Into<String>, payload: impl Serialize) -> Self {
        Self {
            kind: kind.into(),
            payload: serde_json::to_value(payload),
            optimistic: Vec::new(),
            invalidates: Vec::new(),
        }
    }

    /// Changes the query `key`'s cached `D` at once, before the server
    /// answers; rolled back if the server rejects the mutation.
    ///
    /// Until the mutation is settled, `change` can run again: on the first
    /// answer to a query that had no data (still loading, or no longer
    /// kept), and without a change made before it that was rolled back. It
    /// must make the same change each time, and nothing else.
    #[must_use]
    pub fn optimistic<D: Clone + 'static>(
        mut self,
        key: impl Into<QueryKey>,
        change: impl Fn(&mut D) + 'static,
    ) -> Self {
        self.optimistic.push((
            key.into(),
            Rc::new(move |current: Option<&Erased>| {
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

/// A process's right to send a mutation, for as long as it renews it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Claim {
    by: String,
    /// When it lapses, in milliseconds since the Unix epoch.
    until: u64,
}

impl Claim {
    /// Whether it has not lapsed. One that ends much later than any made now
    /// could is from before the clock was set back; one a little later is
    /// not, as clocks are also corrected by a little.
    fn is_live(&self, now: u64) -> bool {
        now < self.until && self.until <= now.saturating_add(2 * millis(LEASE))
    }
}

/// Asked at the last moment before a request of the mutation `key` begins.
/// The mutation is claimed before that, and the computer may have slept since,
/// or the clock been set: another process may have it by then. Only the store
/// knows; what this process remembers of its claim can look live again when
/// the clock is set back. The claim in the store can be an old one too, if the
/// store went back to the queue from before the mutation was given up.
#[derive(Clone)]
struct Turn {
    process: Arc<Process>,
    store: Option<Arc<dyn StateStore>>,
    key: String,
    /// [`Mutations::alone`]
    alone: Arc<AtomicBool>,
}

impl Turn {
    /// Whether the request may begin now: the store has a live claim of this
    /// process on the mutation, which will not end before it is renewed, and
    /// no note that it was given up.
    fn has_come(&self) -> Result<(), NotBegun> {
        let Some(store) = &self.store else { return Ok(()) };
        let queue = match store.load(OFFLINE_QUEUE_KEY) {
            Ok(Some(queue)) => decode_queue(&queue).map(|stored| stored.mutations),
            Ok(None) => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        };
        // After the queue: what is given up is noted before it leaves that.
        let given_up = match store.load(DROPPED_KEY) {
            Ok(Some(note)) => {
                decode_dropped(&note).map(|dropped| dropped.contains_key(first_key(&self.key)))
            }
            Ok(None) => Ok(false),
            Err(error) => Err(error.to_string()),
        };
        let known = match &queue {
            Ok(queue) => queue.iter().find(|entry| entry.is(&self.key)).and_then(Entry::known),
            Err(_) => None,
        };
        let now = self.process.now();
        let may = known.map_or_else(
            || self.alone.load(Ordering::SeqCst),
            |known| {
                known.claim.as_ref().is_some_and(|claim| {
                    claim.by == self.process.id
                        && claim.is_live(now)
                        && claim.until > now.saturating_add(millis(RENEW))
                }) && given_up == Ok(false)
            },
        );
        if may { Ok(()) } else { Err(NotBegun(queue.err().or(given_up.err()))) }
    }
}

/// A mutation as it is stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Known {
    #[serde(flatten)]
    mutation: QueuedMutation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<Claim>,
}

impl Known {
    /// Whether a process other than `process` is sending it.
    fn is_claimed_elsewhere(&self, process: &str, now: u64) -> bool {
        self.claim.as_ref().is_some_and(|claim| claim.is_live(now) && claim.by != process)
    }
}

/// An entry of the stored queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum Entry {
    Known(Known),
    /// One this version cannot read. It stays where it is, unsent, until it
    /// expires, so it costs the entries around it nothing. One without an
    /// expiry that can be read has expired.
    Unreadable(Value),
}

impl Entry {
    fn known(&self) -> Option<&Known> {
        match self {
            Self::Known(known) => Some(known),
            Self::Unreadable(_) => None,
        }
    }

    fn mutation(&self) -> Option<&QueuedMutation> {
        self.known().map(|known| &known.mutation)
    }

    fn expires(&self) -> u64 {
        match self {
            Self::Known(known) => known.mutation.expires,
            Self::Unreadable(value) => value.get("expires").and_then(Value::as_u64).unwrap_or(0),
        }
    }

    /// Whether it is dropped unsent: not while it is being sent.
    fn has_expired(&self, now: u64) -> bool {
        let sending = self.known().and_then(|known| known.claim.as_ref());
        self.expires() <= now && !sending.is_some_and(|claim| claim.is_live(now))
    }

    fn is(&self, key: &str) -> bool {
        self.mutation().is_some_and(|queued| queued.key == key)
    }

    /// Whether it is the write made as `key`, before or after a conflict.
    fn is_write(&self, key: &str) -> bool {
        self.mutation().is_some_and(|queued| first_key(&queued.key) == first_key(key))
    }
}

/// What the key of a forced request has after the first request's.
const FORCED: &str = "-forced";

fn first_key(key: &str) -> &str {
    key.strip_suffix(FORCED).unwrap_or(key)
}

/// One change to the queue. The stored queue is only ever changed by these,
/// in one step, never replaced by what one client remembers: a second
/// client's entries stay (`L8-F8`). Making one twice is making it once.
#[derive(Debug, Clone)]
enum Change {
    /// Last, so the queue is in the order the mutations were made.
    Add(QueuedMutation),
    /// The mutation under the key becomes another request, in its place,
    /// unless another process has taken it over.
    Replace(String, QueuedMutation),
    Remove(String),
    /// The mutations under these first keys, with when they expire: one that the
    /// person gave up, or, on signing out, all of the owner's. What the store alone knew of is added the
    /// first time the store is asked, and the owner taken away, so that what
    /// the same person has made since stays.
    GiveUp(Option<Owner>, BTreeMap<String, u64>),
    /// The mutations under these keys, made while nobody was named, are the
    /// owner's.
    Name(HashSet<String>, Owner),
}

impl Change {
    /// Notes the keys of what a sign-out gives up of `queue`.
    fn note(&mut self, queue: &[Entry]) {
        if let Self::GiveUp(Some(owner), keys) = self {
            let dropped = queue.iter().filter_map(Entry::mutation);
            let dropped = dropped.filter(|queued| queued.owner == *owner);
            keys.extend(dropped.map(|one| (first_key(&one.key).to_owned(), one.expires)));
        }
    }

    /// Makes it for `process`.
    fn apply(&self, queue: &mut Vec<Entry>, process: &Process) {
        match self {
            Self::Add(queued) => {
                // Its place is kept by what a conflict made of it, too.
                if !queue.iter().any(|entry| entry.is_write(&queued.key)) {
                    queue.push(Entry::Known(Known { mutation: queued.clone(), claim: None }));
                }
            }
            Self::Replace(key, with) => {
                let now = process.now();
                for entry in queue {
                    if let Entry::Known(known) = entry
                        && known.mutation.key == *key
                        && !known.is_claimed_elsewhere(&process.id, now)
                    {
                        known.mutation = with.clone();
                    }
                }
            }
            Self::Remove(key) => queue.retain(|entry| !entry.is(key)),
            Self::GiveUp(_, keys) => drop_from(queue, keys),
            Self::Name(keys, owner) => {
                for entry in queue {
                    if let Entry::Known(Known { mutation, .. }) = entry
                        && mutation.owner == Owner::Unknown
                        && keys.contains(&mutation.key)
                    {
                        mutation.owner = owner.clone();
                    }
                }
            }
        }
    }
}

/// Takes the mutations under the first keys `dropped` out of `queue`.
fn drop_from(queue: &mut Vec<Entry>, dropped: &BTreeMap<String, u64>) {
    queue.retain(|entry| {
        entry.mutation().is_none_or(|queued| !dropped.contains_key(first_key(&queued.key)))
    });
}

/// What the clients of one process share. Public only for the tests that run
/// the clients of several processes in one.
#[doc(hidden)]
#[derive(Debug)]
pub struct Process {
    /// Its name in a [`Claim`].
    id: String,
    /// Which living client sends each mutation, by key; only one that has a
    /// tree to send it in. Locked while a stored queue is changed, so two
    /// clients of a process do so one after the other, on whatever threads
    /// they are.
    held: Mutex<BTreeMap<String, u64>>,
    /// The mutations it puts back when the store has lost them, by first key:
    /// those that its clients made, or found stored when they first looked,
    /// until one of them sees that it has left the queue. What another process
    /// makes is left to that one, which knows what became of it.
    ours: Mutex<HashSet<String>>,
    /// How far its clock is ahead of the system's, in milliseconds: nothing,
    /// but in a test.
    ahead: AtomicI64,
}

impl Process {
    /// Another process than any so far.
    #[must_use]
    pub fn another() -> Arc<Self> {
        Arc::new(Self {
            id: fresh_key(),
            held: Mutex::default(),
            ours: Mutex::default(),
            ahead: AtomicI64::new(0),
        })
    }

    /// Its name in the claims it makes.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Sets its clock so many seconds ahead of the system's, or behind it.
    pub fn set_clock_ahead(&self, seconds: i64) {
        self.ahead.store(seconds.saturating_mul(1000), Ordering::SeqCst);
    }

    /// Now, in milliseconds since the Unix epoch.
    #[must_use]
    pub fn now(&self) -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, millis);
        now.saturating_add_signed(self.ahead.load(Ordering::SeqCst))
    }

    /// The one that this runs in: one for all, unless a test harness restarts
    /// the application inside it.
    fn this() -> Arc<Self> {
        static THIS: OnceLock<Arc<Process>> = OnceLock::new();
        thread_local! {
            static RESTARTED: RefCell<(u64, Option<Arc<Process>>)> =
                const { RefCell::new((0, None)) };
        }
        let number = rustnative_core::persistence::process_number();
        if number == 0 {
            return Arc::clone(THIS.get_or_init(Self::another));
        }
        RESTARTED.with_borrow_mut(|(of, process)| {
            if *of != number {
                (*of, *process) = (number, None);
            }
            Arc::clone(process.get_or_insert_with(Self::another))
        })
    }
}

/// The queue as it is stored.
fn encode_queue(mutations: &[Entry], written: &History) -> Result<Vec<u8>, ServiceError> {
    let written = Some(written.clone());
    serde_json::to_vec(&StoredQueue { version: QUEUE_VERSION, written, mutations })
        .map_err(|error| ServiceError::new(error.to_string()))
}

/// Claims the mutation `key` for `process`, or renews its claim; whether that
/// changed `queue`.
fn claim(queue: &mut [Entry], key: &str, process: &str, now: u64) -> bool {
    let known = queue.iter_mut().find_map(|entry| match entry {
        Entry::Known(known) if known.mutation.key == key => Some(known),
        _ => None,
    });
    let Some(known) = known.filter(|known| !known.is_claimed_elsewhere(process, now)) else {
        return false;
    };
    let fresh = known.claim.as_ref().is_some_and(|claim| {
        claim.by == process
            && claim.is_live(now)
            && claim.until > now.saturating_add(millis(LEASE.saturating_sub(RENEW)))
    });
    if !fresh {
        let until = now.saturating_add(millis(LEASE));
        known.claim = Some(Claim { by: process.to_owned(), until });
    }
    !fresh
}

/// What a client does later, once a delay has run out: one of each at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Alarm {
    /// The store failed: try it again.
    Save,
    /// The oldest mutation was not accepted yet: send it again. The queue
    /// waits until then.
    Retry,
    /// The mutation being sent has had no answer for too long.
    Limit,
    /// The stored queue may have changed, a claim is to be renewed, or a
    /// mutation expires.
    Look,
}

/// The mutation being sent. The client has the sending itself, and a task of
/// one tree polls it: when that tree ends, a task of another goes on with it.
struct Busy {
    /// Tells it from a later one.
    id: u64,
    attachment: AttachmentId,
    mutation: QueuedMutation,
    /// `None` while it is polled.
    work: Option<LocalFuture<(QueuedMutation, Outcome)>>,
    task: Option<TaskHandle>,
}

/// One optimistic update of an unsettled mutation.
struct Update {
    /// The key its mutation was made under; compared with [`Self::is_of`].
    made: String,
    key: QueryKey,
    change: Apply,
    /// What it replaced, to restore on rejection, and what it put there. The
    /// same when there was nothing to change.
    before: Option<Erased>,
    after: Option<Erased>,
}

impl Update {
    /// Whether the mutation `key` made it: the same one before and after a
    /// conflict, which another process may have met.
    fn is_of(&self, key: &str) -> bool {
        first_key(&self.made) == first_key(key)
    }
}

/// The mutation that was not accepted yet, while the queue waits for it.
/// [`Alarm::Retry`] and [`Cache::held_up`](crate::Cache::held_up) are about it
/// too: [`Mutations::commit`] ends all three once it is not the one waited
/// for, and nothing else has to.
struct Tried {
    /// Its first key.
    key: String,
    /// Attempts in a row that left it in the queue.
    attempts: u32,
}

pub(crate) struct Mutations {
    handlers: HashMap<String, Handler>,
    conflict: ConflictPolicy,
    /// The queue: as it is stored, with the changes owed to the store.
    queue: Vec<Entry>,
    /// The keys in `queue` that another client of this process sends.
    elsewhere: HashSet<String>,
    /// The changes to `queue` that the store does not have yet.
    owed: Vec<Change>,
    store: Option<Arc<dyn StateStore>>,
    /// The stored queue this client last saw; `None` when none was stored.
    seen: Option<History>,
    /// Whether it has ever looked.
    looked: bool,
    /// What its last write took out or changed, for as long as nobody has
    /// written after it: a store that goes back one write has it again.
    newest: Vec<Change>,
    /// Why the store could not be read or written last time, if it could not.
    unsaved: Option<String>,
    /// Why the store could not be asked for a [`Turn`], as the log was told,
    /// since one last began.
    unasked_why: Option<String>,
    /// Failures to save in a row, for the delay before the next try.
    unsaved_tries: u32,
    process: Arc<Process>,
    /// This client, in [`Process::held`].
    holder: u64,
    owner: Owner,
    /// The keys of mutations made in this run while the owner was unknown:
    /// the first owner named adopts them.
    unowned: HashSet<String>,
    /// The first keys of the mutations this client made that are still in
    /// the queue. When its trees end another client may take them over, and
    /// the ones it makes next must not overtake them.
    made: HashSet<String>,
    /// The first keys of others that this client waits for, while they are in
    /// the queue: those that it found without a handler, as another client may
    /// have one, and those before what it took over ([`Self::before`]).
    others: HashSet<String>,
    /// The updates of every unsettled mutation, in the order they were made.
    optimistic: Vec<Update>,
    busy: Option<Busy>,
    /// Whether the store has never had the mutation being sent, so that nobody
    /// else can send it. Another one for each sending.
    alone: Arc<AtomicBool>,
    /// The first keys of mutations that the store is owed and may have all the
    /// same: a write can be made and still fail ([`StateStore::update`]).
    doubted: HashSet<String>,
    sends: u64,
    limit: Duration,
    /// Each alarm that is set, and its delay.
    alarms: BTreeMap<Alarm, (Duration, Timer)>,
    tried: Option<Tried>,
    /// Whether the application said that the network is not reachable.
    told_offline: bool,
    /// Whether the application has been told its queue is held.
    told_held: bool,
    /// The kinds that the log was told have no handler.
    told_unhandled: HashSet<String>,
}

impl Default for Mutations {
    fn default() -> Self {
        static HOLDERS: AtomicU64 = AtomicU64::new(0);
        Self {
            handlers: HashMap::new(),
            conflict: ConflictPolicy::ServerWins,
            queue: Vec::new(),
            elsewhere: HashSet::new(),
            owed: Vec::new(),
            store: None,
            seen: None,
            looked: false,
            newest: Vec::new(),
            unsaved: None,
            unasked_why: None,
            unsaved_tries: 0,
            process: Process::this(),
            holder: HOLDERS.fetch_add(1, Ordering::Relaxed),
            owner: Owner::Unknown,
            unowned: HashSet::new(),
            made: HashSet::new(),
            others: HashSet::new(),
            optimistic: Vec::new(),
            busy: None,
            alone: Arc::default(),
            doubted: HashSet::new(),
            sends: 0,
            limit: SEND_LIMIT,
            alarms: BTreeMap::new(),
            tried: None,
            told_offline: false,
            told_held: false,
            told_unhandled: HashSet::new(),
        }
    }
}

impl Drop for Mutations {
    fn drop(&mut self) {
        self.release();
        if self.owed.is_empty() {
            return;
        }
        self.commit(false, false);
        if let Some(why) = &self.unsaved {
            rustnative_core::log::error(&format!(
                "rustnative-data: the offline queue's last {} changes could not be stored, and \
                 end with their client: {why}",
                self.owed.len()
            ));
        }
    }
}

/// What [`Mutations::commit`] found.
#[derive(Default)]
struct Committed {
    /// The mutation to send now, claimed for this process.
    next: Option<QueuedMutation>,
    /// How many expired mutations it dropped that are the person's to know
    /// of: not another's.
    expired: usize,
    /// The keys of mutations with optimistic updates that have left the
    /// queue unsent by this client.
    lost: Vec<String>,
    /// Whether the queue no longer waits for the mutation that was
    /// [`Tried`].
    passed: bool,
    /// When to look at the stored queue again.
    look: Option<Duration>,
}

impl Mutations {
    /// Lets another client send what this one held.
    fn release(&self) {
        self.process.held.lock().retain(|_, holder| *holder != self.holder);
    }

    fn sending(&self) -> Option<&str> {
        self.busy.as_ref().map(|busy| busy.mutation.key.as_str())
    }

    /// The mutations of the owner named now that no other client of this
    /// process sends. While nobody is named, those made in this run.
    fn own(&self) -> impl Iterator<Item = &QueuedMutation> {
        self.queue.iter().filter_map(Entry::mutation).filter(move |queued| {
            !self.elsewhere.contains(&queued.key)
                && if self.owner == Owner::Unknown {
                    self.unowned.contains(&queued.key)
                } else {
                    queued.owner == self.owner
                }
        })
    }

    fn has_handler(&self, queued: &QueuedMutation) -> bool {
        self.handlers.contains_key(&queued.kind)
    }

    /// Whether this client may hold it, for no other to send.
    fn can_send(&self, queued: &QueuedMutation) -> bool {
        queued.owner == self.owner && self.owner != Owner::Unknown && self.has_handler(queued)
    }

    /// Those of [`Self::own`] that no handler can send.
    fn unhandled(&self) -> impl Iterator<Item = &QueuedMutation> {
        self.own().filter(|queued| !self.has_handler(queued))
    }

    /// Whether an unsettled mutation has an optimistic update on `key`.
    pub(crate) fn is_optimistic(&self, key: &QueryKey) -> bool {
        self.optimistic.iter().any(|update| update.key == *key)
    }

    /// Makes `change` to the queue in memory; the store is owed it.
    fn owe(&mut self, mut change: Change) {
        change.note(&self.queue);
        match &change {
            Change::Add(queued) => {
                self.process.ours.lock().insert(first_key(&queued.key).to_owned());
            }
            Change::Remove(key) => {
                self.process.ours.lock().remove(first_key(key));
            }
            Change::Replace(..) | Change::Name(..) | Change::GiveUp(..) => {}
        }
        change.apply(&mut self.queue, &self.process);
        // What the store never had is not added first.
        self.owed.retain(|one| match (one, &change) {
            (Change::Add(queued), Change::Remove(key)) => first_key(&queued.key) != first_key(key),
            (Change::Add(queued), Change::GiveUp(_, keys)) => {
                !keys.contains_key(first_key(&queued.key))
            }
            _ => true,
        });
        self.owed.push(change);
    }

    /// Whether the store has never had the mutation `key`, so that nobody
    /// else can send it.
    fn is_ours_alone(&self, key: &str) -> bool {
        let mut owed = self.owed.iter();
        owed.any(|one| matches!(one, Change::Add(new) if first_key(&new.key) == first_key(key)))
    }

    /// Finds out which of the mutations owed to `store` a write that failed
    /// has made there after all. If it cannot be asked, any of them.
    fn doubt(&mut self, store: &dyn StateStore) {
        let stored = match store.load(OFFLINE_QUEUE_KEY) {
            Ok(None) => return,
            Ok(Some(queue)) => decode_queue(&queue).map(|stored| stored.mutations),
            Err(error) => Err(error.to_string()),
        };
        for change in &self.owed {
            let Change::Add(new) = change else { continue };
            let is_new = |entry: &Entry| entry.is_write(&new.key);
            if stored.as_ref().map_or(true, |stored| stored.iter().any(is_new)) {
                self.doubted.insert(first_key(&new.key).to_owned());
            }
        }
    }

    /// Whether this process has the claim on the mutation `key`, as far as the
    /// last step on the store told.
    fn has_claimed(&self, key: &str) -> bool {
        let mut queue = self.queue.iter().filter(|entry| entry.is(key)).filter_map(Entry::known);
        queue.any(|known| known.claim.as_ref().is_some_and(|claim| claim.by == self.process.id))
    }

    /// Whether the queue may send a mutation now.
    fn is_ready(&self) -> bool {
        self.busy.is_none() && self.owner != Owner::Unknown && !self.told_offline
    }

    /// The oldest mutation in `queue` that this client is to send, or to wait
    /// for: another process may be sending it, expired or not, or, when this
    /// client made it, another client. One without a handler is passed over,
    /// and so is what may be about the same thing as one that is. What no
    /// client holds yet waits as it will once this one does
    /// ([`Self::before`]).
    fn front<'a>(
        &self,
        queue: &'a [Entry],
        held: &BTreeMap<String, u64>,
        now: u64,
    ) -> Option<&'a Known> {
        let behind = self.behind(queue, now);
        let found = queue.iter().enumerate().filter_map(|(at, entry)| {
            let known = entry.known().filter(|known| self.is_due(known, now))?;
            let queued = &known.mutation;
            let taken = held.contains_key(&queued.key);
            let waits = !taken && self.has_handler(queued) && !self.has_made(queued);
            waits.then_some((at, queued))
        });
        let before = found.flat_map(|(at, queued)| self.before(&queue[..at], held, queued));
        let before = before.map(|one| one.key.as_str()).collect::<HashSet<_>>();
        queue.iter().filter_map(Entry::known).find(|known| {
            let queued = &known.mutation;
            self.is_due(known, now)
                && (self.holds(held, &queued.key)
                    || self.has_made(queued)
                    || self.others.contains(first_key(&queued.key))
                    || before.contains(queued.key.as_str()))
                && (known.is_claimed_elsewhere(&self.process.id, now)
                    || !behind.contains_key(queued.key.as_str()))
        })
    }

    fn has_made(&self, queued: &QueuedMutation) -> bool {
        self.made.contains(first_key(&queued.key))
    }

    /// Those of `earlier` that `queued`, which this client did not make and no
    /// client holds yet, waits for once this one holds it: another client's,
    /// maybe about the same thing. Whoever left them all, an earlier run, say,
    /// made them in this order, and a client takes only what it has a handler
    /// for.
    fn before<'a>(
        &self,
        earlier: &'a [Entry],
        held: &BTreeMap<String, u64>,
        queued: &QueuedMutation,
    ) -> impl Iterator<Item = &'a QueuedMutation> {
        earlier.iter().filter_map(Entry::mutation).filter(move |one| {
            one.owner == queued.owner && !self.holds(held, &one.key) && one.may_be_about(queued)
        })
    }

    /// Whether it is the owner's, and has not expired, or is being sent.
    fn is_due(&self, known: &Known, now: u64) -> bool {
        let being_sent = known.claim.as_ref().is_some_and(|claim| claim.is_live(now));
        known.mutation.owner == self.owner && (known.mutation.expires > now || being_sent)
    }

    /// The mutations in `queue` that are not to be sent, by key, each with the
    /// one that has no handler: itself, or one made before it, which it, or one
    /// that waits so, may be about the same thing as.
    ///
    /// It always ends: every entry expires, and what waits for one goes on
    /// then.
    // ponytail: each is compared with all that wait before it; group them by
    // query if someone keeps thousands.
    fn behind<'a>(&self, queue: &'a [Entry], now: u64) -> BTreeMap<&'a str, &'a QueuedMutation> {
        let mut passed = Vec::<(&QueuedMutation, &QueuedMutation)>::new();
        for known in queue.iter().filter_map(Entry::known).filter(|known| self.is_due(known, now)) {
            let queued = &known.mutation;
            let before = || {
                let before = passed.iter().find(|(before, _)| before.may_be_about(queued));
                before.map(|(_, unhandled)| *unhandled)
            };
            let unhandled = if self.has_handler(queued) { before() } else { Some(queued) };
            passed.extend(unhandled.map(|unhandled| (queued, unhandled)));
        }
        passed.into_iter().map(|(queued, unhandled)| (queued.key.as_str(), unhandled)).collect()
    }

    /// What [`Cache::waiting`](crate::Cache::waiting) shows.
    fn waiting(&self) -> Vec<Waiting> {
        let behind = self.behind(&self.queue, self.process.now());
        let waiting = self.own().filter(|queued| self.has_handler(queued));
        let waiting = waiting.filter_map(|queued| {
            let unhandled = behind.get(queued.key.as_str())?;
            Some(Waiting {
                key: queued.key.clone(),
                waits_for: unhandled.key.clone(),
                kind: unhandled.kind.clone(),
            })
        });
        waiting.collect()
    }

    /// Whether `front` is the mutation this client has tried to send.
    fn is_tried(&self, front: &QueuedMutation) -> bool {
        self.tried.as_ref().is_some_and(|tried| tried.key == first_key(&front.key))
    }

    /// The mutation at the [front](Self::front) of `queue`, when it is this
    /// client's to send now.
    fn next(
        &self,
        queue: &[Entry],
        held: &BTreeMap<String, u64>,
        now: u64,
    ) -> Option<QueuedMutation> {
        let front = self.front(queue, held, now)?;
        let queued = &front.mutation;
        let waits = self.alarms.contains_key(&Alarm::Retry) && self.is_tried(queued);
        let free = queued.expires > now
            && self.holds(held, &queued.key)
            && !front.is_claimed_elsewhere(&self.process.id, now);
        (free && !waits).then(|| queued.clone())
    }

    /// Whether no other client of this process sends the mutation `key`.
    fn holds(&self, held: &BTreeMap<String, u64>, key: &str) -> bool {
        held.get(key).is_none_or(|holder| *holder == self.holder)
    }

    /// Makes the owed changes to the stored queue and takes over what it
    /// then holds. When `ready`, also claims the next mutation to send, in
    /// the same step: no two processes, and no two clients of this one,
    /// claim the same. A client without a tree (not `attached`) holds none.
    fn commit(&mut self, attached: bool, ready: bool) -> Committed {
        let process = Arc::clone(&self.process);
        let mut held = process.held.lock();
        let mut done = Committed::default();
        // Read where the queue is this client's alone, never before: another
        // process may have claimed a mutation while this one waited.
        let mut now = 0;
        let mut queue = std::mem::take(&mut self.queue);
        let remembered = queue.iter().filter_map(Entry::mutation);
        let remembered: Vec<_> = remembered.map(|one| first_key(&one.key).to_owned()).collect();
        self.unsaved = None;
        let saved = if let Some(store) = self.store.clone() {
            let (mut read, mut owed) = (Vec::new(), std::mem::take(&mut self.owed));
            // The queue as it is stored after this step, and whether by it.
            let (mut history, mut wrote) = (None, false);
            let dropped = note_dropped(&*store, &mut owed, process.now());
            for change in &mut owed {
                if let Change::GiveUp(owner, _) = change {
                    *owner = None;
                }
            }
            let saved = dropped.and_then(|dropped| {
                drop_from(&mut queue, &dropped);
                stored::change(&*store, OFFLINE_QUEUE_KEY, decode_queue, |stored| {
                    now = process.now();
                    let stored = stored.map(|stored| {
                        read = stored.mutations;
                        // As an earlier version stored it: seen, but by no name.
                        stored.written.unwrap_or_default()
                    });
                    let lost = self.has_lost(stored.as_ref());
                    if lost.is_none() {
                        self.tell_unsure(&read, &queue, &owed);
                    }
                    let put_back = lost == Some(true) && self.restore(&mut read, &queue);
                    history = stored.filter(|_| !put_back);
                    for change in &owed {
                        change.apply(&mut read, &process);
                    }
                    let undropped = read.len();
                    drop_from(&mut read, &dropped);
                    let cut = read.len() != undropped;
                    let unexpired = read.len();
                    done.expired = self.expire(&mut read, now);
                    let expired = read.len() != unexpired;
                    done.next = if ready { self.next(&read, &held, now) } else { None };
                    let sending =
                        done.next.as_ref().map(|next| next.key.as_str()).or(self.sending());
                    let claimed =
                        sending.is_some_and(|key| claim(&mut read, key, &process.id, now));
                    if owed.is_empty() && !cut && !expired && !claimed && !put_back {
                        return Ok(None);
                    }
                    // One without a name is an earlier version's: named now.
                    let next = match history.take() {
                        Some(known) if !known.queue.is_empty() => known,
                        unnamed => History { renamed: unnamed.is_some(), ..History::begun() },
                    };
                    let next = next.and_one();
                    let queue = encode_queue(&read, &next)?;
                    (history, wrote) = (Some(next), true);
                    Ok(Some(queue))
                })
            });
            self.owed = owed;
            self.unsaved = saved.as_ref().err().map(ToString::to_string);
            if saved.is_ok() {
                queue = read;
                if wrote {
                    self.newest.clone_from(&self.owed);
                    // What was added is remembered, and put back if it is still
                    // to be. What was given up is noted elsewhere.
                    self.newest
                        .retain(|change| !matches!(change, Change::Add(_) | Change::GiveUp(..)));
                } else if history != self.seen {
                    self.newest.clear();
                }
                self.seen = history;
                self.keep_ours(&queue, remembered);
            } else {
                if wrote {
                    self.doubt(&*store);
                }
                now = process.now();
                // Counted once the store has dropped them.
                self.expire(&mut queue, now);
                done.expired = 0;
                // Not one that is stored: it could not be claimed.
                let next = if ready { self.next(&queue, &held, now) } else { None };
                done.next = next.filter(|next| self.is_ours_alone(&next.key));
            }
            saved.is_ok()
        } else {
            now = process.now();
            done.expired = self.expire(&mut queue, now);
            done.next = if ready { self.next(&queue, &held, now) } else { None };
            true
        };
        self.queue = queue;
        let unhandled = self.unhandled().map(|queued| first_key(&queued.key).to_owned());
        let unhandled = unhandled.collect::<Vec<_>>();
        self.others.extend(unhandled);
        let queue = &self.queue;
        let is_queued = |made: &String| queue.iter().any(|entry| entry.is_write(made));
        self.made.retain(is_queued);
        self.others.retain(is_queued);
        // So that it does not expire while it is sent, saved or not.
        let sending = done.next.as_ref().map(|next| next.key.as_str()).or(self.sending());
        if let Some(key) = sending.map(str::to_owned) {
            if done.next.is_some() {
                self.alone = Arc::default();
            }
            let alone = !saved && self.is_ours_alone(&key);
            let alone = alone && !self.doubted.contains(first_key(&key));
            self.alone.store(alone, Ordering::SeqCst);
            claim(&mut self.queue, &key, &process.id, now);
        }
        // One that another process sends is the front even without a handler
        // here, as after a rename: it is `unhandled` then, and not held up.
        let waits = self.front(&self.queue, &held, now).is_some_and(|front| {
            self.is_tried(&front.mutation)
                && self.holds(&held, &front.mutation.key)
                && self.has_handler(&front.mutation)
        });
        done.passed = !waits && self.tried.take().is_some();
        if saved {
            self.owed.clear();
            self.doubted.clear();
            self.unsaved_tries = 0;
        }
        self.hold(&mut held, attached, saved);
        drop(held);
        // Expired, dropped by another client's sign-out, or settled by the
        // client that took it over: what they show is not this one's to say.
        for update in &self.optimistic {
            if !self.queue.iter().any(|entry| entry.is_write(&update.made))
                && !done.lost.contains(&update.made)
            {
                done.lost.push(update.made.clone());
            }
        }
        done.look = self.look(done.next.is_some(), now);
        done
    }

    /// Whether the store has lost what this client saw in it, now that it has
    /// `stored`: the queue is gone, or is another, or one from before. `None`
    /// when that cannot be told.
    fn has_lost(&self, stored: Option<&History>) -> Option<bool> {
        let Some(seen) = &self.seen else { return Some(false) };
        stored.map_or(Some(true), |stored| stored.follows(seen).map(|follows| !follows))
    }

    /// Logs how many of this process's mutations in `queue`, which it
    /// remembers, are not `stored` any more, when nobody can tell whether they
    /// were sent or lost.
    fn tell_unsure(&self, stored: &[Entry], queue: &[Entry], owed: &[Change]) {
        let ours = self.process.ours.lock();
        let queue = queue.iter().filter_map(Entry::mutation);
        let gone = queue.filter(|queued| {
            let is_new = |one: &Change| matches!(one, Change::Add(new) if new.key == queued.key);
            ours.contains(first_key(&queued.key))
                && !stored.iter().any(|entry| entry.is_write(&queued.key))
                && !owed.iter().any(is_new)
        });
        let gone = gone.count();
        if gone > 0 {
            rustnative_core::log::error(&format!(
                "rustnative-data: {gone} of this process's mutations are not in the stored queue \
                 any more; it has been written too often since, or by an earlier version, to tell \
                 whether they were sent or lost"
            ));
        }
    }

    /// Puts back into `stored`, a queue that is not the one this client saw,
    /// what is this process's in `queue`, which it remembers: last, and in the
    /// order it was made. Whether that changed it.
    ///
    /// Nobody can tell a mutation that the store lost from one that another
    /// process has sent, or the person given up there, since this client last
    /// looked. So such a one is sent again, under the same key.
    fn restore(&self, stored: &mut Vec<Entry>, queue: &[Entry]) -> bool {
        let before = stored.len();
        let mut lost = 0_usize;
        let ours = self.process.ours.lock();
        for entry in queue {
            let Some(key) = entry.mutation().map(|queued| queued.key.as_str()) else { continue };
            if stored.iter().any(|stored| stored.is_write(key)) {
                continue;
            }
            if !ours.contains(first_key(key)) {
                lost += 1;
                continue;
            }
            stored.push(entry.clone());
        }
        drop(ours);
        let put_back = stored.len() - before;
        for change in &self.newest {
            change.apply(stored, &self.process);
        }
        if put_back + lost > 0 {
            rustnative_core::log::error(&format!(
                "rustnative-data: the store lost the offline queue, or has an older one: \
                 {put_back} of this process's mutations are put back, and {lost} of others' are \
                 left to them"
            ));
        }
        put_back > 0 || !self.newest.is_empty()
    }

    /// Notes what is this process's to put back, now that `queue` is stored:
    /// what this client finds there when it first looks, and no more what has
    /// left it since it `remembered` it.
    fn keep_ours(&mut self, queue: &[Entry], remembered: Vec<String>) {
        let mut ours = self.process.ours.lock();
        if !std::mem::replace(&mut self.looked, true) {
            let found = queue.iter().filter_map(Entry::mutation);
            ours.extend(found.map(|queued| first_key(&queued.key).to_owned()));
        }
        for key in remembered {
            if !queue.iter().any(|entry| entry.is_write(&key)) {
                ours.remove(&key);
            }
        }
    }

    /// Drops what has expired from `queue`, once the owner is known; how many
    /// of them were not another person's.
    fn expire(&self, queue: &mut Vec<Entry>, now: u64) -> usize {
        if self.owner == Owner::Unknown {
            return 0;
        }
        let mut told = 0;
        queue.retain(|entry| {
            let expired = entry.has_expired(now);
            let anothers = entry
                .mutation()
                .is_some_and(|queued| queued.owner != self.owner && queued.owner != Owner::Unknown);
            told += usize::from(expired && !anothers);
            !expired
        });
        told
    }

    /// Holds what no other client of this process does, and lets go of what
    /// has left the store and of what this one cannot send any more: another
    /// client, or another process, may have [renamed] it.
    ///
    /// [renamed]: QueryClient::rename_mutation
    fn hold(&mut self, held: &mut BTreeMap<String, u64>, attached: bool, saved: bool) {
        let holder = self.holder;
        self.elsewhere.clear();
        let mut first = Vec::new();
        for (at, entry) in self.queue.iter().enumerate() {
            let Some(queued) = entry.mutation() else { continue };
            match held.get(&queued.key) {
                Some(by) if *by != holder => {
                    self.elsewhere.insert(queued.key.clone());
                }
                // One it cannot send is left to whoever can.
                None if attached && self.can_send(queued) => {
                    if !self.has_made(queued) {
                        let before = self.before(&self.queue[..at], held, queued);
                        first.extend(before.map(|one| first_key(&one.key).to_owned()));
                    }
                    held.insert(queued.key.clone(), holder);
                }
                _ => {}
            }
        }
        self.others.extend(first);
        // Only once the store no longer has it: so no client sends one that
        // another has just finished sending, or is sending still.
        if saved {
            let keeps = |queued: &QueuedMutation| {
                self.can_send(queued) || self.sending() == Some(queued.key.as_str())
            };
            held.retain(|key, by| {
                let mut queued = self.queue.iter().filter(|entry| entry.is(key));
                *by != holder || (attached && queued.any(|one| one.mutation().is_some_and(keeps)))
            });
        }
    }

    /// When the stored queue is to be looked at again without a reason of
    /// this client's own.
    fn look(&self, sends: bool, now: u64) -> Option<Duration> {
        let renew = (self.store.is_some() && (sends || self.busy.is_some())).then_some(RENEW);
        // Another process may send the mutation this one has tried, too.
        let tried = (self.store.is_some() && self.tried.is_some()).then_some(LEASE);
        // Or one that has no handler here, and may have one there.
        let known = self.owner != Owner::Unknown;
        let unhandled = self.store.is_some() && known && self.unhandled().next().is_some();
        let unhandled = unhandled.then_some(LEASE);
        // Another client's or process's to send, and shown or waited for here:
        // its end is seen in the store.
        let shown = self.optimistic.iter().map(|update| &update.made);
        let followed = shown.chain(&self.made).chain(&self.others).any(|made| {
            let written = self.queue.iter().filter(|entry| entry.is_write(made));
            written.filter_map(Entry::known).any(|known| {
                known.is_claimed_elsewhere(&self.process.id, now)
                    || self.elsewhere.contains(&known.mutation.key)
            })
        });
        let entries = self.queue.iter().filter(|_| known).flat_map(|entry| {
            // This process's own, too: one that expired is dropped only then.
            let claim = entry.known().and_then(|known| known.claim.as_ref());
            let until = claim.filter(|claim| claim.is_live(now)).map(|claim| claim.until);
            [Some(entry.expires()), until]
        });
        let entries = entries.flatten().filter(|at| *at > now).map(|at| {
            Duration::from_millis(at - now).clamp(Duration::from_secs(1), QUEUE_LIFETIME)
        });
        let idle = (self.store.is_some() && known).then_some(IDLE);
        let waits = entries.chain(renew).chain(tried).chain(unhandled).chain(idle);
        waits.chain(followed.then_some(RENEW)).min()
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The delay after `times` failures in a row: doubled for each, up to
/// [`NOT_YET_MOST`].
pub(crate) fn growing(times: u32) -> Duration {
    NOT_YET_FIRST.saturating_mul(2_u32.saturating_pow(times.saturating_sub(1))).min(NOT_YET_MOST)
}

/// A fresh idempotency key: 128 bits, unique, not secret.
fn fresh_key() -> String {
    use std::fmt::Write as _;
    use std::hash::{BuildHasher, Hasher};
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

enum Outcome {
    Sent,
    Rejected,
    /// The server cannot say whether it had its effect.
    Unknown,
    /// The server could not be reached, for this reason.
    Offline(String),
    /// The server answered that it cannot accept it yet, for this reason.
    NotYet(String),
    /// There was no answer, for this reason: tried again after a delay.
    Later(String),
    /// It was not begun, as the store could not be asked, or told, whose it is
    /// to send, for this reason: tried again after a short delay.
    Unstored(String),
    /// It left the queue while it was being sent, or another process has
    /// taken it over.
    Gone,
}

/// Whether both are nothing, or the same data.
fn same_data(one: Option<&Erased>, other: Option<&Erased>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => Rc::ptr_eq(one, other),
        (None, None) => true,
        _ => false,
    }
}

/// What `change` makes of `before`, which it leaves alone when there is
/// nothing to change, or when it panics.
fn changed_again(change: &Apply, before: Option<&Erased>) -> Option<Erased> {
    match rustnative_core::panic::catch(true, || change(before)) {
        Ok(after) => after.or_else(|| before.cloned()),
        Err(panic) => {
            rustnative_core::log::error(&format!(
                "rustnative-data: an optimistic update panicked when it was made again, and is \
                 not shown: {}",
                rustnative_core::panic::panic_message(&*panic)
            ));
            before.cloned()
        }
    }
}

impl QueryClient {
    /// Registers the code that sends mutations of `kind`. It runs on the
    /// executor, off the UI thread. A write it sends with
    /// [`Endpoint::write`](crate::Endpoint::write) or
    /// [`Endpoint::call`](crate::Endpoint::call) carries the mutation's
    /// idempotency key and owner; one it sends another way must carry
    /// [`MutationRequest::key`] itself, or it can run twice. Send from the
    /// future, not before returning it: one that another process has the
    /// mutation of by then is dropped unpolled.
    ///
    /// A handler that panics rejects its mutation. One that has not answered
    /// within the [send limit](Self::with_send_limit) is cancelled, and its
    /// mutation sent again later.
    ///
    /// Mutations of `kind` that waited for a handler are sent now; see the
    /// [module documentation](self#a-kind-without-a-handler).
    pub fn register_mutation<F, Fut>(&self, kind: impl Into<String>, send: F)
    where
        F: Fn(MutationRequest) -> Fut + 'static,
        Fut: Future<Output = Result<(), MutationError>> + Send + 'static,
    {
        // Weak: the handler lives in the client, and must not keep it alive.
        let client = Rc::downgrade(&self.inner);
        let handler: Handler = Rc::new(move |request, turn| {
            let background = client.upgrade().and_then(|inner| QueryClient { inner }.background());
            let Some(background) = background else {
                let detached = MutationError::NotSent("the client is not attached".into());
                return Box::pin(std::future::ready(Ok(Ok(Err(detached)))));
            };
            if let Err(not_begun) = turn.has_come() {
                return Box::pin(std::future::ready(Err(not_begun)));
            }
            let (key, owner) = (request.key.clone(), request.owner.clone());
            match rustnative_core::panic::catch(true, || send(request)) {
                // Its panics are caught inside, so that one out here is not
                // the handler's.
                Ok(sending) => {
                    let sending = Carrying::new(key, owner, sending);
                    let sending = caught(move || sending);
                    // Again, as the executor may come to it much later.
                    Box::pin(background.offload(async move {
                        turn.has_come()?;
                        Ok(sending.await)
                    }))
                }
                Err(panic) => {
                    let panic = rustnative_core::panic::panic_message(&*panic);
                    Box::pin(std::future::ready(Ok(Err(panic))))
                }
            }
        });
        // Its own statement: the handler it replaces is dropped with nothing
        // borrowed.
        let replaced = self.inner.mutations.borrow_mut().handlers.insert(kind.into(), handler);
        drop(replaced);
        // Without a tree nothing is sent, and attaching one looks.
        if self.current().is_some() {
            self.advance();
        }
    }

    /// Queues mutations in `store`, which keeps them across restarts;
    /// mutations a previous run left queued are loaded now, and those made
    /// before this call are stored. Conflicts are resolved by `policy`.
    ///
    /// A queue the store fails to read is read again later rather than
    /// overwritten, and one that does not decode is set aside
    /// ([`StateStore::quarantine`]) (`L8-F7`).
    #[must_use]
    pub fn with_offline_queue(self, store: Arc<dyn StateStore>, policy: ConflictPolicy) -> Self {
        {
            let mut mutations = self.inner.mutations.borrow_mut();
            if mutations.store.is_none() {
                let made = mutations.queue.iter().filter_map(Entry::mutation).cloned();
                mutations.owed = made.map(Change::Add).collect();
            }
            mutations.store = Some(store);
            (mutations.seen, mutations.looked) = (None, false);
            mutations.newest.clear();
            mutations.conflict = policy;
        }
        self.advance();
        self
    }

    /// Makes the client one of `process`; called before
    /// [`Self::with_offline_queue`]. For tests only.
    #[doc(hidden)]
    #[must_use]
    pub fn in_process(self, process: Arc<Process>) -> Self {
        self.inner.mutations.borrow_mut().process = process;
        self
    }

    /// How long a mutation's handler may take to answer (two minutes unless
    /// this is called), conflicts included. After that it is cancelled, and
    /// the mutation treated as [`MutationError::NotYet`]: a server that did
    /// run it knows its key.
    #[must_use]
    pub fn with_send_limit(self, limit: Duration) -> Self {
        self.inner.mutations.borrow_mut().limit = limit;
        self
    }

    /// Brings the queue and the store together, and sends the next mutation
    /// if it can be sent now. Everything that changes what the queue waits
    /// for ends here; nothing else starts sending.
    pub(crate) fn advance(&self) {
        let current = self.current().map(|(attachment, _)| attachment);
        let (done, limit, save) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let ready = current.is_some() && mutations.is_ready();
            let told = mutations.unsaved.clone();
            let done = mutations.commit(current.is_some(), ready);
            if let (Some(attachment), Some(queued)) = (current, &done.next) {
                mutations.sends += 1;
                let id = mutations.sends;
                let work: LocalFuture<_> = Box::pin(self.clone().deliver(id, queued.clone()));
                mutations.busy = Some(Busy {
                    id,
                    attachment,
                    mutation: queued.clone(),
                    work: Some(work),
                    task: None,
                });
            }
            let save = mutations.unsaved.is_some() && !mutations.alarms.contains_key(&Alarm::Save);
            if save && current.is_some() {
                mutations.unsaved_tries = mutations.unsaved_tries.saturating_add(1);
            }
            let delay = growing(mutations.unsaved_tries).min(STORE_MOST);
            if let Some(why) = mutations.unsaved.as_ref().filter(|why| told.as_ref() != Some(why)) {
                rustnative_core::log::error(&format!(
                    "rustnative-data: the offline queue could not be read or stored, and is kept \
                     in memory: {why}"
                ));
            }
            (done, mutations.limit, save.then_some(delay))
        };
        if done.passed {
            self.set_alarm(Alarm::Retry, None);
            self.show_held_up(None);
        }
        if done.next.is_some() {
            self.set_alarm(Alarm::Limit, Some(limit));
            self.run_delivery();
        }
        if save.is_some() {
            self.set_alarm(Alarm::Save, save);
        }
        self.set_alarm(Alarm::Look, done.look);
        for made in done.lost.iter().rev() {
            self.roll_back(made);
        }
        if done.expired > 0 {
            self.inner.cache.update(move |cache| cache.mutations.dropped += done.expired);
        }
        self.show_mutations();
        self.tell_unhandled();
    }

    /// Logs each kind in the queue that has no handler, whoever it is of, once:
    /// after this turn, in which one may still be registered. So the developer
    /// hears of it when the queue is loaded, not when it is sent, offline and
    /// before anybody signs in.
    fn tell_unhandled(&self) {
        fn untold(mutations: &Mutations) -> Option<String> {
            let queued = mutations.queue.iter().filter_map(Entry::mutation);
            let mut unhandled = queued.filter(|queued| !mutations.has_handler(queued));
            let untold = unhandled.find(|one| !mutations.told_unhandled.contains(&one.kind));
            untold.map(|queued| queued.kind.clone())
        }
        if untold(&self.inner.mutations.borrow()).is_none() {
            return;
        }
        let Some((_, background)) = self.current() else { return };
        let client = Rc::downgrade(&self.inner);
        background.spawn_local(async move {
            let Some(inner) = client.upgrade() else { return };
            let mut mutations = inner.mutations.borrow_mut();
            while let Some(kind) = untold(&mutations) {
                rustnative_core::log::error(&format!(
                    "rustnative-data: the offline queue has a mutation of kind {kind:?}, and this \
                     client has no handler for that: it is kept until one is registered here, \
                     another client that has one sends it, or it expires, and what may be about \
                     the same thing waits for it \
                     (QueryClient::register_mutation, QueryClient::rename_mutation)"
                ));
                mutations.told_unhandled.insert(kind);
            }
        });
    }

    /// Sets `alarm` to ring after `delay`, in the tree used last, or
    /// silences it. Without a tree it is not set: attaching one calls
    /// [`Self::advance`].
    fn set_alarm(&self, alarm: Alarm, delay: Option<Duration>) {
        let previous = self.inner.mutations.borrow_mut().alarms.remove(&alarm);
        if let Some((_, timer)) = previous {
            timer.task.cancel();
        }
        let (Some(delay), Some((attachment, background))) = (delay, self.current()) else { return };
        // Weak: a delay of a day does not keep the client.
        let client = Rc::downgrade(&self.inner);
        let sleep = background.sleep(delay);
        let task = background.spawn_upkeep(async move {
            sleep.await;
            if let Some(inner) = client.upgrade() {
                QueryClient { inner }.ring(alarm);
            }
        });
        let timer = Timer { attachment, task };
        self.inner.mutations.borrow_mut().alarms.insert(alarm, (delay, timer));
    }

    fn ring(&self, alarm: Alarm) {
        let late = {
            let mut mutations = self.inner.mutations.borrow_mut();
            mutations.alarms.remove(&alarm);
            let sending = mutations.busy.as_ref().filter(|_| alarm == Alarm::Limit);
            sending.map(|busy| (busy.id, busy.mutation.clone(), mutations.limit))
        };
        match late {
            Some((id, queued, limit)) => {
                self.settle(id, &queued, Outcome::Later(format!("no answer within {limit:?}")));
            }
            None => self.advance(),
        }
    }

    /// Has the tree used last poll the mutation being sent.
    fn run_delivery(&self) {
        let Some((attachment, background)) = self.current() else { return };
        let id = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let Some(busy) = &mut mutations.busy else { return };
            busy.attachment = attachment;
            busy.id
        };
        let client = self.clone();
        let task = background.spawn_local(async move {
            std::future::poll_fn(|context| client.poll_delivery(id, context)).await;
        });
        if let Some(busy) = &mut self.inner.mutations.borrow_mut().busy
            && busy.id == id
            && busy.attachment == attachment
        {
            busy.task = Some(task);
        }
    }

    /// Polls the sending `id` with nothing borrowed.
    fn poll_delivery(&self, id: u64, context: &mut Context<'_>) -> Poll<()> {
        let taken = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let Some(busy) = mutations.busy.as_mut().filter(|busy| busy.id == id) else {
                return Poll::Ready(()); // settled, or cancelled
            };
            busy.work.take()
        };
        let Some(mut work) = taken else {
            // Another tree's task is in the middle of it.
            context.waker().wake_by_ref();
            return Poll::Pending;
        };
        if let Poll::Ready((queued, outcome)) = work.as_mut().poll(context) {
            drop(work);
            self.settle(id, &queued, outcome);
            return Poll::Ready(());
        }
        let mut mutations = self.inner.mutations.borrow_mut();
        if let Some(busy) = mutations.busy.as_mut().filter(|busy| busy.id == id) {
            busy.work = Some(work);
            return Poll::Pending;
        }
        // Cancelled while it was polled: dropped with nothing borrowed.
        drop(mutations);
        drop(work);
        Poll::Ready(())
    }

    /// Shows components the mutations' progress.
    fn show_mutations(&self) {
        let (pending, queued, unhandled, unsaved, waiting) = {
            let mutations = self.inner.mutations.borrow();
            let sending = mutations.sending();
            let waiting = mutations.own().filter(|queued| Some(queued.key.as_str()) != sending);
            let unhandled = mutations.unhandled().count();
            let pending = usize::from(sending.is_some());
            let unsaved = mutations.unsaved.is_some();
            (pending, waiting.count(), unhandled, unsaved, mutations.waiting())
        };
        self.inner.cache.update(move |cache| {
            cache.mutations.pending = pending;
            cache.mutations.queued = queued;
            cache.mutations.unhandled = unhandled;
            cache.waiting = waiting;
            cache.mutations.unsaved = unsaved;
        });
    }

    fn show_held_up(&self, held_up: Option<HeldUp>) {
        self.inner.cache.update(move |cache| cache.held_up = held_up);
    }

    /// Names who is signed in; see the [module documentation](self).
    ///
    /// Mutations are sent only while the owner they were made under is the
    /// owner named. Naming one after [`Owner::Unknown`] drops no data and
    /// adopts the mutations made meanwhile. **Naming another owner after a
    /// known one starts over**: nothing of the previous owner's is shown,
    /// sent, or kept.
    ///
    /// - The cache is emptied. The components observing a query render again,
    ///   and it is fetched again with the fetch that render gives it.
    /// - Fetches and mutations in flight are cancelled: their answers are
    ///   not stored, and they are not sent again. A request the server has
    ///   already received may still run there.
    /// - The previous owner's queued mutations are dropped, from the store
    ///   too. While it refuses, [`MutationStatus::unsaved`] is true; if the
    ///   application ends before it accepts, they are still there for the
    ///   next run, which sends them only when that owner signs in again. What
    ///   the same person makes after signing in again is not dropped, however
    ///   late the store accepts. If the store cannot be read when this is
    ///   called, what this client had not seen yet (another process's) stays,
    ///   too. A process that was not told of this, and still names that owner,
    ///   does not bring back what was dropped, but sends what is made there.
    /// - [`MutationStatus::dropped`], [`MutationStatus::rejected`], and
    ///   [`Cache::held_up`](crate::Cache::held_up) start from nothing.
    /// - The images the previous owner fetched are removed from the disk cache
    ///   of every [`ImageLoader`](crate::ImageLoader) made with the client.
    ///   Another owner is never shown one of them, removed or not: each is
    ///   kept for the owner it was fetched for. What was fetched while the
    ///   owner was unknown is removed once one is named.
    ///
    /// What the client does not hold is the application's to clear: its
    /// [`LocalTable`](crate::LocalTable)s, a
    /// [`ResponseCache`](crate::ResponseCache), and the
    /// [`HttpClient`](crate::HttpClient) with the previous person's token,
    /// which a new one replaces in the queries, in an
    /// [`ImageLoader`](crate::ImageLoader), and in
    /// [`Self::register_mutation`]. Do both in one turn of the UI thread (one
    /// event handler, say), in either order: nothing is asked or sent before
    /// the turn ends.
    pub fn set_owner(&self, owner: Owner) {
        let previous = {
            let mut mutations = self.inner.mutations.borrow_mut();
            if mutations.owner == owner {
                return;
            }
            std::mem::replace(&mut mutations.owner, owner.clone())
        };
        self.remove_images_of(&previous);
        if previous == Owner::Unknown {
            let mut mutations = self.inner.mutations.borrow_mut();
            let unowned = std::mem::take(&mut mutations.unowned);
            if !unowned.is_empty() {
                mutations.owe(Change::Name(unowned, owner));
            }
        } else {
            let ended = {
                let mut mutations = self.inner.mutations.borrow_mut();
                mutations.owe(Change::GiveUp(Some(previous), BTreeMap::new()));
                (mutations.busy.take(), std::mem::take(&mut mutations.optimistic))
            };
            // The application's: dropped with nothing borrowed.
            drop(ended);
            self.set_alarm(Alarm::Limit, None);
            self.inner.cache.update(|cache| {
                cache.mutations.dropped = 0;
                cache.mutations.rejected = 0;
                cache.mutations.unknown = 0;
            });
            self.start_over();
        }
        self.advance();
    }

    /// The owner named last.
    pub(crate) fn owner(&self) -> Owner {
        self.inner.mutations.borrow().owner.clone()
    }

    /// Binds the client to the tree's background work. A client used by a
    /// component through [`Self::use_query`] is bound already; one that only
    /// mutates is bound with this.
    pub fn bind(&self, background: rustnative_core::Background) {
        self.attach(background);
    }

    /// The mutations in the queue, oldest first, with the one being sent:
    /// those of the owner named now (or made in this run, while nobody is),
    /// without those another client of this process sends. While the store
    /// fails, one that another client has sent can still be listed.
    #[must_use]
    pub fn queued_mutations(&self) -> Vec<QueuedMutation> {
        self.inner.mutations.borrow().own().cloned().collect()
    }

    /// Those of [`Self::queued_mutations`] whose kind has no handler
    /// registered with this client, oldest first
    /// ([`MutationStatus::unhandled`]). They wait for one until they expire;
    /// see the [module documentation](self#a-kind-without-a-handler).
    #[must_use]
    pub fn unhandled_mutations(&self) -> Vec<QueuedMutation> {
        self.inner.mutations.borrow().unhandled().cloned().collect()
    }

    /// Makes the mutation `key` (one of [`Self::unhandled_mutations`]) one of
    /// `kind` with `payload`, in its place in the queue, and sends it if that
    /// kind has a handler. `false` when it is not one of them, or another
    /// process is sending it.
    ///
    /// For a version that renamed a kind, or changed what it carries. It keeps
    /// its idempotency key, as an earlier version may have sent it: a
    /// `RustNative` server that ran it then refuses this other request (`422`),
    /// and does not run it twice. The mutation is then
    /// [rejected](MutationStatus::rejected) and rolled back, though the first
    /// request had its effect: what is shown is right again once the queries
    /// it names have been asked for anew.
    ///
    /// Another client of this process may be sending it as it was, which this
    /// one sees up to half a minute late. Then this is `true`, and the answer
    /// to that request settles the renamed mutation too.
    #[must_use]
    pub fn rename_mutation(&self, key: &str, kind: impl Into<String>, payload: Value) -> bool {
        let renamed = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let queued = mutations.unhandled().find(|one| first_key(&one.key) == first_key(key));
            let Some(queued) = queued.cloned() else { return false };
            let renamed = QueuedMutation { kind: kind.into(), payload, ..queued };
            mutations.owe(Change::Replace(renamed.key.clone(), renamed.clone()));
            renamed
        };
        self.advance();
        // As it is stored: not so when another process had claimed it.
        self.inner.mutations.borrow().own().any(|queued| *queued == renamed)
    }

    /// Takes the mutation `key` (one of [`Self::queued_mutations`]) out of
    /// the queue and rolls back its optimistic updates; `false` when it is
    /// not there. The mutations after it are sent.
    ///
    /// For the person to give up one that is
    /// [held up](crate::Cache::held_up). If it was being sent, the request is
    /// cancelled, but a server that has it already may still run it. A key
    /// read before a conflict still names the mutation after it.
    #[must_use]
    pub fn discard(&self, key: &str) -> bool {
        let first = first_key(key);
        let (sending, key) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let queued = mutations.own().find(|queued| first_key(&queued.key) == first);
            let queued = queued.map(|queued| (queued.key.clone(), queued.expires));
            let Some((key, expires)) = queued else { return false };
            // As either request: another process may have met the conflict.
            mutations.owe(Change::GiveUp(None, BTreeMap::from([(first.to_owned(), expires)])));
            (mutations.busy.take_if(|busy| first_key(&busy.mutation.key) == first), key)
        };
        if sending.is_some() {
            self.set_alarm(Alarm::Limit, None);
        }
        drop(sending);
        self.roll_back(&key);
        self.advance();
        true
    }

    /// Applies `mutation`'s optimistic updates and queues it, to be sent
    /// after the ones made before it: at once, when none is waiting and the
    /// network is reachable. See the [module documentation](self).
    ///
    /// # Errors
    ///
    /// JSON cannot hold the payload. The mutation is not made: no query
    /// changes, and nothing is stored or sent.
    pub fn mutate(&self, mutation: Mutation) -> Result<(), PayloadError> {
        let Mutation { kind, payload, optimistic, invalidates } = mutation;
        let payload = match payload {
            Ok(payload) => payload,
            Err(source) => return Err(PayloadError { kind, source }),
        };
        let made = fresh_key();
        let mut updates = Vec::new();
        for (key, change) in optimistic {
            let before = self.erased(&key);
            let after = change(before.as_ref()).or_else(|| before.clone());
            if !same_data(before.as_ref(), after.as_ref()) {
                self.set_erased(&key, after.clone());
            }
            updates.push(Update { made: made.clone(), key, change, before, after });
        }
        {
            let mut mutations = self.inner.mutations.borrow_mut();
            let queued = QueuedMutation {
                kind,
                payload,
                invalidates,
                updates: updates.iter().map(|update| update.key.clone()).collect(),
                key: made,
                owner: mutations.owner.clone(),
                expires: mutations.process.now().saturating_add(millis(QUEUE_LIFETIME)),
                force: false,
            };
            if queued.owner == Owner::Unknown {
                // Not sent until the owner is known; the first owner named
                // adopts it.
                if !std::mem::replace(&mut mutations.told_held, true) {
                    rustnative_core::log::error(
                        "rustnative-data: mutations are held, not sent, until the application \
                         names who is signed in (QueryClient::set_owner); held ones expire after \
                         a day",
                    );
                }
                mutations.unowned.insert(queued.key.clone());
            }
            mutations.made.insert(queued.key.clone());
            mutations.optimistic.extend(updates);
            mutations.owe(Change::Add(queued));
        }
        self.advance();
        Ok(())
    }

    /// The tree of attachment `id`, the client's no more, polled the mutation
    /// being sent and slept for the alarms: the tree used last goes on with
    /// both. Without one the sending is cancelled, and the mutation, which is
    /// still in the queue, is sent again when a tree attaches.
    pub(crate) fn mutations_detached(&self, id: AttachmentId) {
        let last = self.current().is_none();
        let (silenced, ended, moves) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let mut silenced = Vec::new();
            mutations.alarms.retain(|alarm, (delay, timer)| {
                if timer.attachment == id {
                    silenced.push((*alarm, *delay));
                }
                timer.attachment != id
            });
            let ended = if last { mutations.busy.take() } else { None };
            if last {
                mutations.release();
            }
            let moves = mutations.busy.as_ref().is_some_and(|busy| busy.attachment == id);
            (silenced, ended, moves)
        };
        drop(ended);
        for (alarm, delay) in silenced {
            self.set_alarm(alarm, Some(delay));
        }
        if moves {
            self.run_delivery();
        }
        self.show_mutations();
    }

    pub(crate) fn told_online(&self, online: bool) {
        self.inner.mutations.borrow_mut().told_offline = !online;
    }

    /// The network is reachable again: a delay that was running out has no
    /// more reason to.
    pub(crate) fn reconnected(&self) {
        if let Some(tried) = &mut self.inner.mutations.borrow_mut().tried {
            tried.attempts = 0;
        }
        self.set_alarm(Alarm::Retry, None);
        self.advance();
    }

    /// Sends `queued`, and what a conflict makes of it.
    async fn deliver(self, id: u64, mut queued: QueuedMutation) -> (QueuedMutation, Outcome) {
        // Looked up when it is first polled: after the turn that started it.
        let (handler, policy, mut turn) = {
            let mutations = self.inner.mutations.borrow();
            let turn = Turn {
                process: Arc::clone(&mutations.process),
                store: mutations.store.clone(),
                key: queued.key.clone(),
                alone: Arc::clone(&mutations.alone),
            };
            (mutations.handlers.get(&queued.kind).cloned(), mutations.conflict, turn)
        };
        // Never: one without is not sent, and none is ever taken away. Were it
        // so, it would stay in the queue.
        let Some(handler) = handler else { return (queued, Outcome::Gone) };
        let mut refused = 0;
        loop {
            let request = MutationRequest {
                kind: queued.kind.clone(),
                payload: queued.payload.clone(),
                force: queued.force,
                key: queued.key.clone(),
                owner: match &queued.owner {
                    Owner::Principal(owner) => Some(owner.clone()),
                    Owner::Unknown | Owner::SignedOut => None,
                },
            };
            let answer = match caught(|| handler(request, turn.clone())).await {
                Ok(Ok(answer)) => answer,
                // Its claim lapsed before it began, say: this renews it, unless
                // another process has taken the mutation over.
                Ok(Err(NotBegun(why))) => {
                    refused += 1;
                    self.tell_unasked(why.as_deref());
                    self.advance();
                    let again = turn.has_come();
                    // Once: what the UI thread can ask, the executor may not.
                    if again.is_ok() && refused < 2 {
                        continue;
                    }
                    let mutations = self.inner.mutations.borrow();
                    if !mutations.has_claimed(&queued.key) {
                        return (queued, Outcome::Gone);
                    }
                    let why = again.err().and_then(|again| again.0).or(why);
                    let why = why.or_else(|| mutations.unsaved.clone());
                    let why = why.unwrap_or_else(|| "its claim ran out twice".to_owned());
                    return (queued, Outcome::Unstored(why));
                }
                // The work was dropped unfinished: the tree it was sent from
                // ended, and its executor with it. It says nothing about the
                // mutation.
                Err(dropped) => return (queued, Outcome::Later(dropped)),
            };
            self.inner.mutations.borrow_mut().unasked_why = None;
            refused = 0;
            let server = match answer {
                Ok(Ok(())) => return (queued, Outcome::Sent),
                Ok(Err(MutationError::Unreachable(why))) => return (queued, Outcome::Offline(why)),
                Ok(Err(MutationError::NotYet(why))) => return (queued, Outcome::NotYet(why)),
                Ok(Err(MutationError::NotSent(why))) => return (queued, Outcome::Later(why)),
                Ok(Err(MutationError::Conflict { server })) if !queued.force => server,
                Ok(Err(MutationError::Conflict { .. })) => return (queued, Outcome::Rejected),
                Ok(Err(MutationError::Rejected(why))) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-data: mutation {:?} was rejected: {why}",
                        queued.kind
                    ));
                    return (queued, Outcome::Rejected);
                }
                Ok(Err(MutationError::OutcomeUnknown(why))) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-data: whether mutation {:?} had its effect is not known: {why}",
                        queued.kind
                    ));
                    return (queued, Outcome::Unknown);
                }
                Err(panic) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-data: the handler of mutation {:?} panicked, so it is \
                         rejected: {panic}",
                        queued.kind
                    ));
                    return (queued, Outcome::Rejected);
                }
            };
            let payload = match policy {
                ConflictPolicy::ServerWins => return (queued, Outcome::Rejected),
                ConflictPolicy::ClientWins => queued.payload.clone(),
                ConflictPolicy::Merge(merge) => {
                    match rustnative_core::panic::catch(true, || {
                        merge(&queued.payload, server.as_ref())
                    }) {
                        Ok(Some(merged)) => merged,
                        Ok(None) => {
                            rustnative_core::log::error(&format!(
                                "rustnative-data: mutation {:?} was rejected: its merge refused",
                                queued.kind
                            ));
                            return (queued, Outcome::Rejected);
                        }
                        Err(panic) => {
                            rustnative_core::log::error(&format!(
                                "rustnative-data: merging mutation {:?} panicked, so it is \
                                 rejected: {}",
                                queued.kind,
                                rustnative_core::panic::panic_message(&*panic)
                            ));
                            return (queued, Outcome::Rejected);
                        }
                    }
                }
            };
            // Another request, so another key: the server repeats its answer
            // to the first one's. Made from that key, so that a run that ends
            // before the change is stored makes the same one again, and
            // stored before it is sent.
            let forced = QueuedMutation {
                payload,
                force: true,
                key: format!("{}{FORCED}", queued.key),
                ..queued.clone()
            };
            if !self.supersede(id, &queued.key, &forced) {
                return (queued, Outcome::Gone);
            }
            turn.key.clone_from(&forced.key);
            queued = forced;
        }
    }

    /// Logs why the store could not be asked, unless it was the same before.
    fn tell_unasked(&self, why: Option<&str>) {
        let Some(why) = why else { return };
        let mut mutations = self.inner.mutations.borrow_mut();
        if mutations.unasked_why.as_deref() != Some(why) {
            mutations.unasked_why = Some(why.to_owned());
            rustnative_core::log::error(&format!(
                "rustnative-data: a mutation waits, as the store could not be asked whether it \
                 is still this process's to send: {why}"
            ));
        }
    }

    /// Puts `with` in the place of the mutation `key` being sent; `false`
    /// when that has left the queue, or another process has taken it over.
    fn supersede(&self, id: u64, key: &str, with: &QueuedMutation) -> bool {
        {
            let mut mutations = self.inner.mutations.borrow_mut();
            let Some(busy) = mutations.busy.as_mut().filter(|busy| busy.id == id) else {
                return false;
            };
            busy.mutation = with.clone();
            mutations.owe(Change::Replace(key.to_owned(), with.clone()));
        }
        self.advance();
        self.inner.mutations.borrow().has_claimed(&with.key)
    }

    /// The sending `id` of `queued` came to `outcome`.
    fn settle(&self, id: u64, queued: &QueuedMutation, outcome: Outcome) {
        let ended = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let Some(busy) = mutations.busy.take_if(|busy| busy.id == id) else {
                return; // its owner signed out, or it was discarded
            };
            busy
        };
        drop(ended);
        self.set_alarm(Alarm::Limit, None);
        let answered = matches!(outcome, Outcome::Sent | Outcome::Rejected | Outcome::Unknown);
        if answered {
            // Out of the queue only now, so a run that ends mid-send sends it
            // next time.
            self.inner.mutations.borrow_mut().owe(Change::Remove(queued.key.clone()));
        }
        match outcome {
            Outcome::Sent => {
                let (settled, others) = {
                    let mut mutations = self.inner.mutations.borrow_mut();
                    let updates = std::mem::take(&mut mutations.optimistic);
                    updates.into_iter().partition::<Vec<_>, _>(|update| update.is_of(&queued.key))
                };
                self.inner.mutations.borrow_mut().optimistic = others;
                // An answer that came while it was on its way was dropped
                // (`settle_fetch`), so ask again.
                self.invalidate_where(|key| settled.iter().any(|update| update.key == *key));
                self.invalidate_all(&queued.invalidates);
            }
            Outcome::Rejected | Outcome::Unknown => {
                self.roll_back(&queued.key);
                let unknown = matches!(outcome, Outcome::Unknown);
                self.inner.cache.update(move |cache| {
                    cache.mutations.unknown += usize::from(unknown);
                    cache.mutations.rejected += usize::from(!unknown);
                });
                self.invalidate_all(&queued.invalidates);
            }
            Outcome::Offline(why) => {
                if self.is_online() {
                    rustnative_core::log::error(&format!(
                        "rustnative-data: mutation {:?} is queued, the server was not reached: \
                         {why}",
                        queued.kind
                    ));
                }
                self.inner.cache.update(|cache| cache.mutations.online = false);
                self.try_again(queued, why);
            }
            Outcome::NotYet(why) => {
                // The server was reached. The mutation keeps its delay.
                if !self.is_online() && !self.inner.mutations.borrow().told_offline {
                    self.came_online();
                }
                self.try_again(queued, why);
            }
            Outcome::Later(why) => self.try_again(queued, why),
            Outcome::Unstored(why) => self.ask_again(queued, why),
            Outcome::Gone => {}
        }
        // The client was wrong about the network, unless the application
        // knows better.
        if answered && !self.is_online() && !self.inner.mutations.borrow().told_offline {
            self.set_online(true);
        }
        self.advance();
    }

    /// The oldest mutation, `queued`, stays: it is sent again after a
    /// growing delay, and the ones after it wait.
    fn try_again(&self, queued: &QueuedMutation, error: String) {
        let attempts = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let key = first_key(&queued.key).to_owned();
            let before = mutations.tried.take().filter(|tried| tried.key == key);
            let attempts = before.map_or(0, |tried| tried.attempts).saturating_add(1);
            mutations.tried = Some(Tried { key, attempts });
            attempts
        };
        self.show_held_up(Some(HeldUp { key: queued.key.clone(), error, attempts }));
        self.set_alarm(Alarm::Retry, Some(growing(attempts)));
    }

    /// The same for a mutation that the store kept from being sent: no attempt,
    /// and no reason for the delay a server is given.
    fn ask_again(&self, queued: &QueuedMutation, error: String) {
        let (attempts, delay) = {
            let mut mutations = self.inner.mutations.borrow_mut();
            let key = first_key(&queued.key).to_owned();
            let before = mutations.tried.take().filter(|tried| tried.key == key);
            let attempts = before.map_or(0, |tried| tried.attempts);
            mutations.tried = Some(Tried { key, attempts });
            (attempts, growing(mutations.unsaved_tries).min(STORE_MOST))
        };
        self.show_held_up(Some(HeldUp { key: queued.key.clone(), error, attempts }));
        self.set_alarm(Alarm::Retry, Some(delay));
    }

    /// Makes the pending updates of `key` again, on the answer that has just
    /// been stored for it: it is from before them.
    pub(crate) fn reapply(&self, key: &QueryKey) {
        let mut shown = self.erased(key);
        let stored = shown.clone();
        self.with_updates(|updates| {
            for update in updates.iter_mut().filter(|update| update.key == *key) {
                update.before.clone_from(&shown);
                shown = changed_again(&update.change, shown.as_ref());
                update.after.clone_from(&shown);
            }
        });
        if !same_data(stored.as_ref(), shown.as_ref()) {
            self.set_erased(key, shown);
        }
    }

    /// Undoes the updates of the mutation `made`, and asks for the truth.
    /// Those made after it stay, made again without it.
    ///
    /// Data that is newer than an update (a fetch's, `set_data`'s) is not
    /// replaced by what was there before both.
    fn roll_back(&self, made: &str) {
        let mut undone = Vec::new();
        loop {
            let last = {
                let mut mutations = self.inner.mutations.borrow_mut();
                let last = mutations.optimistic.iter().rposition(|update| update.is_of(made));
                last.map(|at| (at, mutations.optimistic.remove(at)))
            };
            let Some((at, Update { key, mut before, mut after, .. })) = last else { break };
            let linked = self.with_updates(|updates| {
                for later in updates.iter_mut().skip(at).filter(|later| later.key == key) {
                    if !same_data(later.before.as_ref(), after.as_ref()) {
                        return false; // written in between
                    }
                    after.clone_from(&later.after);
                    later.before.clone_from(&before);
                    before = changed_again(&later.change, before.as_ref());
                    later.after.clone_from(&before);
                }
                true
            });
            let shown = self.erased(&key);
            if linked
                && same_data(shown.as_ref(), after.as_ref())
                && !same_data(shown.as_ref(), before.as_ref())
            {
                self.set_erased(&key, before);
            }
            undone.push(key);
        }
        // A fetch the update outdated was dropped, so ask again.
        self.invalidate_where(|cached| undone.contains(cached));
    }

    /// Runs `change`, which calls the application's code, on the pending
    /// updates, with nothing borrowed.
    fn with_updates<R>(&self, change: impl FnOnce(&mut Vec<Update>) -> R) -> R {
        let mut updates = std::mem::take(&mut self.inner.mutations.borrow_mut().optimistic);
        let result = change(&mut updates);
        let mut mutations = self.inner.mutations.borrow_mut();
        updates.append(&mut mutations.optimistic);
        mutations.optimistic = updates;
        result
    }

    fn invalidate_all(&self, prefixes: &[QueryKey]) {
        for prefix in prefixes {
            self.invalidate(prefix.clone());
        }
    }
}
