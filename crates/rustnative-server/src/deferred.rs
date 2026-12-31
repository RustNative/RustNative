//! Deferred writes: requests a client queued while offline and sends
//! later — the service worker's offline server calls and the native data
//! layer's offline mutations (`rustnative_data::mutation`) — share one
//! contract with the server (`L7-F6`, `L8-F8`):
//!
//! - **An idempotency key.** A write carries [`IDEMPOTENCY_KEY`], random
//!   and fixed when the write is made, the same on every attempt. The
//!   server runs a key once per owner (below) within [`WINDOW`]: a request
//!   repeating a key it has answered gets the stored answer (marked
//!   [`REPLAYED`], and with the first answer's status in
//!   [`FIRST_STATUS`]); one repeating a key still running gets `409` with
//!   `Retry-After` — not an answer: the run may yet fail, so the client
//!   keeps the write and tries again; one repeating a key with another
//!   method, path, or body gets `422`. So a write whose response was lost
//!   on the way back, and which the client therefore queued and sent again,
//!   has one effect.
//!   - **A repeat gets the first answer when that can be given again**,
//!     whatever its status, with its content type and body and no other
//!     header. A refusal (`4xx`) that set a cookie is given again without
//!     it. An answer cannot be given again when it is a success that set a
//!     cookie (repeated, it would claim a sign-in the browser does not
//!     hold), a redirect (its address is not kept), a `5xx` that middleware
//!     made of a success or that stands for one no response could be made of
//!     (below), streamed, larger than 64 KiB, or dropped for the
//!     store's answer budget (the oldest go first).
//!   - **A repeat whose first answer cannot be given again gets `409`**,
//!     marked [`REPLAYED`], with that answer's status in [`FIRST_STATUS`]:
//!     `200`, `303`, `500`. A run cut short (the handler panicked, took too
//!     long, or lost its offloaded work) has none: it says `interrupted`. The body is for people to
//!     read; a client decides by the header. When the first answer was the
//!     application's own `409` the body is empty, for a client may take the
//!     body of a conflict for the server's version of the data.
//!   - A `5xx`, `408`, `425` or `429` of the handler's is not kept: the key
//!     is released, so a retry runs the write again. **The handler must not
//!     have committed anything when it answers one**: the server cannot
//!     see that it did. It does see a handler that is done and whose return
//!     value cannot be made a response (JSON that does not serialize, a
//!     [`Redirect`](crate::Redirect) that is refused, a page that does not
//!     render): that `500` is kept, and a repeat says `500`.
//!   - **A key is settled by the answer that leaves**, once
//!     after-middleware ([`crate::app::After`]) has run, because that is
//!     what the client was told. The handler succeeded and middleware made
//!     it a `5xx` (the session it signed out could not be ended): the write
//!     is not run again, and a repeat says `500`, never the success. The
//!     person is still signed in, and signs out with a new write.
//!     Middleware gave it another status: what left is kept in place of the
//!     handler's answer, a `429` too.
//!   - A write is never refused for want of room: a live call always
//!     runs. A key is kept for [`WINDOW`] — the clients' lifetime of a
//!     queued write plus a margin, after which no conforming client sends
//!     it — and is forgotten after it, oldest first. Keys count against a
//!     bucket: a signed-in person, or one client address of those not
//!     signed in. A store full inside the window forgets a settled key
//!     (one whose write has finished), never a running one while a settled
//!     one is left: the oldest of a bucket holding more than its fair share
//!     ([`Limits::keys`] over the buckets holding keys, at least
//!     [`FAIR_SHARE_FLOOR`]), else the oldest of all. So a client flooding
//!     from one address or account forgets its own keys first; **a flood
//!     from many addresses or accounts, larger than the store, shortens
//!     the window for everyone**, oldest keys first. The tradeoff: a key
//!     forgotten early is a write that would run again if it were
//!     replayed. Each is counted ([`Stats::forgotten`]), logged, and the
//!     answer whose write made room carries [`FORGOT`]. The defence is a
//!     store sized to the traffic ([`Limits::keys`]) and the rate limiter.
//!     When only running keys are left, the store holds one more rather
//!     than refuse a live call or forget a running key: running keys are
//!     bounded by the handlers at work. That is not the connection cap: a
//!     client that goes away frees its connection, and its handler runs on.
//!     It is the rate limit times `Security::handler_timeout` for each
//!     client address when the service serves itself; an application that
//!     mounts [`AppService`](crate::AppService) in its own server has no
//!     handler deadline here, and needs that server's.
//! - **An owner.** Every response that is not shared-cacheable (a write's
//!   answer, a `no-store` or `private` page, a `401` or `403`) names its owner
//!   in [`OWNER`], and a queued write carries the owner it was queued under.
//!   The server refuses, with `403` and before anything runs, a write whose
//!   owner is not the request's own: a write queued under one person never runs
//!   in the next person's session on a shared device. So when a session ends by
//!   its age, the writes its person had queued offline are dropped at the first
//!   answer that says so, though they may sign in again. A write marked
//!   [`SIGNED_OUT`] is refused so when someone is signed in; without a session
//!   or a bearer token no one is known to be, and it runs. One that names
//!   neither, as a client of your own may send it, is not checked: it runs as
//!   whoever is signed in when it arrives.
//!   The owner is an
//!   HMAC-SHA256 digest of who is signed in — the bearer token's principal,
//!   else the session's, else "signed out" — or, without the framework's
//!   sessions, of the request's cookies (all but the CSRF cookie). The key
//!   is derived from the session key (`Sessions`), else the bearer-token
//!   key (`Authentication::tokens`), else the key given to
//!   `ServerApp::owner_key`, else a random key made when the service
//!   starts.
//!   - **The owner is who was signed in when the write was queued, not whom
//!     the page was made for.** A tab left open from the person before sends
//!     as whoever has signed in since in another tab: online, as on any
//!     website with cookies, and queued as well. Where that matters (a
//!     payment, say), let the call name the person its page was made for,
//!     and have the handler refuse it when somebody else is signed in.
//!   - Rotating that key, or restarting a service with no configured key,
//!     changes every owner: writes queued before it are refused once and
//!     dropped by the client.
//!   - **A service run as several instances needs `ServerApp::owner_key`**
//!     (the same key on each), unless every write comes with the
//!     framework's sessions or bearer tokens, whose keys the instances
//!     share. With a per-process random key each instance names another
//!     owner for the same person: the worker drops its queue whenever an
//!     answer comes from another instance, and a replay reaching another
//!     instance is refused. The service logs a warning at its first
//!     deferred write keyed by its own random key.
//!   - The cookie digest changes whenever any cookie does (an analytics or
//!     load-balancer cookie included), which also refuses the writes queued
//!     before; an application without sessions should keep its cookies
//!     stable or use sessions.
//! - **An expiry.** A client drops a queued write unsent once it is older
//!   than `rustnative_core::server_fn::DEFERRED_LIFETIME` (a day) — inside
//!   [`WINDOW`], so a write is not delivered after the server may have
//!   forgotten its key.
//!
//! The record of keys is a [`DeferredStore`]. The default, [`MemoryStore`],
//! is one process's memory: **a service run as several instances, or one
//! that must deduplicate across restarts (a deploy is when clients come
//! back), needs a shared store** given to `ServerApp::deferred_store`;
//! otherwise a write replayed to another instance, or after a restart, runs
//! again. Such a store must let the claims of a process that died lapse
//! ([`DeferredStore::claim`]).
//!
//! Migration, 2026-12: every repeated answer has [`FIRST_STATUS`], and a
//! client decides by it, not by the body's text. A sign-in that is repeated,
//! or a write whose session could not be saved, gets `409` where it got the
//! first answer. A handler's `408`, `425` or `429` releases the key. A
//! [`DeferredStore`] answers [`Claim::Interrupted`] for a run settled as
//! [`Outcome::Interrupted`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use http::{HeaderValue, StatusCode, header};
use sha2::{Digest, Sha256};

use crate::config::Secret;
use crate::request::RequestContext;
use crate::response::{Response, ServerError};

pub use rustnative_core::services::{IDEMPOTENCY_KEY, OWNER, SIGNED_OUT};

/// The header marking an answer repeated from a write that already ran.
pub const REPLAYED: &str = "x-rn-replayed";

/// The header on every answer marked [`REPLAYED`]: the status of the first
/// answer as it left (`200`, `409`, `500`), or `interrupted` when the run was
/// cut short and may or may not have had its effect. `2xx` and `3xx`: the
/// write ran. `4xx`: it was refused. `5xx` and `interrupted`: unknown.
pub const FIRST_STATUS: &str = "x-rn-first-status";

/// How long the server keeps a key it has claimed: the clients' lifetime
/// of a queued write (`rustnative_core::server_fn::DEFERRED_LIFETIME`, a
/// day) plus a margin (`DEFERRED_MARGIN`). No conforming client sends a key
/// older than that, so the store may forget it.
pub const WINDOW: Duration = rustnative_core::server_fn::DEFERRED_LIFETIME
    .saturating_add(rustnative_core::server_fn::DEFERRED_MARGIN);

/// The header on an answer whose write the store made room for by
/// forgetting another key still inside [`WINDOW`] (see [`Limits::keys`]).
pub const FORGOT: &str = "x-rn-dedupe-forgot";

/// What claiming a key found.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Claim {
    /// The key is new (or was released): run the write, then settle it.
    Run {
        /// Whether the store forgot another key inside [`WINDOW`] to make
        /// room for this one (that key's write would run again if it were
        /// replayed).
        forgot: bool,
    },
    /// The key is running now: the client should try again later.
    Running,
    /// The key has run; its answer, as far as it was kept.
    Answered(Answer),
    /// The key's run was cut short ([`Outcome::Interrupted`]), or its claim
    /// lapsed.
    Interrupted,
    /// The key was claimed for another method, path, or body.
    Mismatch,
}

/// A kept answer.
#[derive(Debug, Clone)]
pub struct Answer {
    /// Its status.
    pub status: StatusCode,
    /// Its content type.
    pub content_type: Option<HeaderValue>,
    /// Its body; `None`: it cannot be given again, and a repeat is told the
    /// status only.
    pub body: Option<Bytes>,
}

/// How a claimed write ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// It ran and was answered; [`Claim::Answered`] from now on.
    Answered(Answer),
    /// Its handler answered a `5xx`, `408`, `425` or `429`, so it did not
    /// commit: the key may run again.
    Released,
    /// It was cut short: it may have had its effect, so it does not run
    /// again, and there is no answer to repeat; [`Claim::Interrupted`] from
    /// now on.
    Interrupted,
}

/// Where the server records idempotency keys: one process's memory by
/// default ([`MemoryStore`]); a store shared by every instance, and
/// surviving restarts, for a service that has several or restarts while
/// clients hold queued writes.
///
/// A store never refuses a write for want of room: a live call always
/// runs. When it must make room it forgets the oldest keys of the heaviest
/// `bucket` (and says so with [`Claim::Run`]'s `forgot`).
///
/// Both methods are called on the request's own task, and neither is async. A
/// store that waits for a database or a network holds up the other requests of
/// that thread: keep the wait short, with a time limit of its own, and on a
/// runtime of several threads do it inside `tokio::task::block_in_place`.
pub trait DeferredStore: Send + Sync {
    /// Claims `key` of `owner` for a write whose method, path, and body
    /// hash to `fingerprint`. `bucket` is who the key counts against when
    /// the store must make room: the owner, for a signed-in person; the
    /// client's address, for everyone not signed in (who share one owner).
    ///
    /// A [`Claim::Run`] is settled by the process that got it. When that
    /// process dies first, no one settles it, and the key would answer
    /// [`Claim::Running`] for as long as it is kept, with the client's whole
    /// queue waiting behind it. So **a store that outlives a process must
    /// let a claim lapse**: record when it was made, and once that is longer
    /// ago than any write runs (well past twice `Security::handler_timeout`)
    /// answer [`Claim::Interrupted`], never [`Claim::Run`], for the write
    /// may have had its effect. [`MemoryStore`], the only store shipped, dies
    /// with its process, and its claims with it, so it lets none lapse.
    ///
    /// # Errors
    ///
    /// It could not be asked, so nobody knows whether the write ran before.
    /// It does not run now: the client gets `503` with `Retry-After`, which
    /// is no answer to the write, so a queued one stays queued. The error is
    /// logged, and its status and text are not sent. Never answer
    /// [`Claim::Run`] for it, or a payment is made twice.
    fn claim(
        &self,
        owner: &str,
        bucket: &str,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Result<Claim, ServerError>;

    /// Settles a key this store answered [`Claim::Run`] for. One that lapsed
    /// meanwhile may take the outcome after all.
    ///
    /// # Errors
    ///
    /// It could not be recorded, which is logged. The write has ended and its
    /// client is answered all the same; the key stays claimed until the claim
    /// lapses, and a repeat is told what [`Self::claim`] then says.
    fn settle(&self, owner: &str, key: &str, outcome: Outcome) -> Result<(), ServerError>;
}

/// The bounds of a [`MemoryStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Keys held at once. Keys older than [`WINDOW`] are forgotten first;
    /// past this many inside it a settled key is forgotten early (counted
    /// in [`Stats::forgotten`]): the oldest of a bucket over its fair share,
    /// else the oldest of all (see the [module documentation](self)). Only
    /// running keys may take the store past it, one for each handler at work
    /// (see the [module documentation](self) for what bounds those).
    pub keys: usize,
    /// Bytes of kept answers, all together; past that the oldest kept
    /// answers are dropped (their keys stay).
    pub answer_bytes: usize,
    /// The largest answer kept.
    pub answer: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // About 300 bytes a key: a million keys (twelve writes a second
        // over the window) and 32 MiB of answers keep the record under
        // about 350 MiB.
        Self { keys: 1_000_000, answer_bytes: 32 << 20, answer: 64 << 10 }
    }
}

/// What a [`MemoryStore`] holds and has had to forget.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Keys held now.
    pub keys: usize,
    /// Bytes of answers kept now.
    pub answer_bytes: usize,
    /// Keys forgotten inside [`WINDOW`] to make room, since the store was
    /// made: each is a write that would run again if it were replayed.
    pub forgotten: u64,
}

/// The fewest keys a bucket's fair share is ([`Limits::keys`]): a bucket
/// holding no more is never singled out, whatever the number of buckets.
pub const FAIR_SHARE_FLOOR: usize = 16;

enum Slot {
    Running,
    Released,
    Interrupted,
    Done(Answer),
}

struct Entry {
    seq: u64,
    fingerprint: [u8; 32],
    slot: Slot,
}

type Id = (String, String);

/// One bucket's keys, oldest first: all of them, and the settled ones.
#[derive(Default)]
struct Held {
    all: BTreeSet<u64>,
    settled: BTreeSet<u64>,
}

/// A bucket's place in the order of weight: its key count, then the age of
/// its oldest key (an older bucket is heavier at equal count), then its
/// name.
type Weight = (usize, Reverse<u64>, String);

#[derive(Default)]
struct Record {
    entries: HashMap<Id, Entry>,
    /// Keys in the order they were claimed: when, whose, and the bucket.
    order: BTreeMap<u64, (Instant, Id, String)>,
    /// Settled keys (their write finished, or failed and was released),
    /// oldest first: those the store may forget early.
    settled: BTreeSet<u64>,
    /// Each bucket's keys.
    buckets: HashMap<String, Held>,
    /// The buckets by weight, to find the heaviest.
    weights: BTreeSet<Weight>,
    /// Keys with a kept answer, oldest first, to drop for the budget.
    answers: BTreeSet<u64>,
    answer_bytes: usize,
    next: u64,
    forgotten: u64,
}

/// The default [`DeferredStore`]: one process's memory, bounded by
/// [`Limits`]. A key is kept for [`WINDOW`] unless the store is full; a
/// write is never refused.
#[derive(Default)]
pub struct MemoryStore {
    limits: Limits,
    record: Mutex<Record>,
}

impl MemoryStore {
    /// A store bounded by `limits`.
    #[must_use]
    pub fn with_limits(limits: Limits) -> Self {
        Self { limits, record: Mutex::default() }
    }

    /// What the store holds, and how many keys it has had to forget early.
    #[must_use]
    pub fn stats(&self) -> Stats {
        let record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        Stats {
            keys: record.entries.len(),
            answer_bytes: record.answer_bytes,
            forgotten: record.forgotten,
        }
    }

    fn claim_at(
        &self,
        now: Instant,
        owner: &str,
        bucket: &str,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Claim {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        record.expire(now);
        let id = (owner.to_owned(), key.to_owned());
        if let Some(entry) = record.entries.get(&id) {
            if entry.fingerprint != fingerprint {
                return Claim::Mismatch;
            }
            let seq = entry.seq;
            return match &entry.slot {
                Slot::Running => Claim::Running,
                Slot::Interrupted => Claim::Interrupted,
                Slot::Done(answer) => Claim::Answered(answer.clone()),
                Slot::Released => {
                    record.set_running(seq);
                    Claim::Run { forgot: false }
                }
            };
        }
        let mut forgot = false;
        while record.entries.len() >= self.limits.keys.max(1) {
            if !record.forget_one(self.limits.keys) {
                break;
            }
            forgot = true;
        }
        let seq = record.next;
        record.next += 1;
        record.entries.insert(id.clone(), Entry { seq, fingerprint, slot: Slot::Running });
        record.order.insert(seq, (now, id, bucket.to_owned()));
        record.change(bucket, |held| {
            held.all.insert(seq);
        });
        Claim::Run { forgot }
    }
}

fn body_len(answer: &Answer) -> usize {
    answer.body.as_ref().map_or(0, Bytes::len)
}

impl Record {
    fn weight(name: &str, held: &Held) -> Option<Weight> {
        let oldest = *held.all.first()?;
        Some((held.all.len(), Reverse(oldest), name.to_owned()))
    }

    /// Changes `bucket`'s keys with `change`, keeping its weight current.
    fn change(&mut self, bucket: &str, change: impl FnOnce(&mut Held)) {
        let held = self.buckets.entry(bucket.to_owned()).or_default();
        if let Some(weight) = Self::weight(bucket, held) {
            self.weights.remove(&weight);
        }
        change(held);
        match Self::weight(bucket, held) {
            Some(weight) => {
                self.weights.insert(weight);
            }
            None => {
                self.buckets.remove(bucket);
            }
        }
    }

    fn bucket_of(&self, seq: u64) -> Option<String> {
        self.order.get(&seq).map(|(_, _, bucket)| bucket.clone())
    }

    /// The key claimed `seq`-th has finished (or been released): it may be
    /// forgotten early.
    fn set_settled(&mut self, seq: u64) {
        self.settled.insert(seq);
        if let Some(bucket) = self.bucket_of(seq) {
            self.change(&bucket, |held| {
                held.settled.insert(seq);
            });
        }
    }

    /// The key claimed `seq`-th runs again (it was released).
    fn set_running(&mut self, seq: u64) {
        if let Some(Entry { slot, .. }) =
            self.order.get(&seq).and_then(|(_, id, _)| self.entries.get_mut(id))
        {
            *slot = Slot::Running;
        }
        self.settled.remove(&seq);
        if let Some(bucket) = self.bucket_of(seq) {
            self.change(&bucket, |held| {
                held.settled.remove(&seq);
            });
        }
    }

    /// Forgets the key claimed `seq`-th.
    fn forget(&mut self, seq: u64) {
        let Some((_, id, bucket)) = self.order.remove(&seq) else { return };
        if let Some(entry) = self.entries.remove(&id)
            && let Slot::Done(answer) = &entry.slot
        {
            self.answer_bytes -= body_len(answer);
        }
        self.answers.remove(&seq);
        self.settled.remove(&seq);
        self.change(&bucket, |held| {
            held.all.remove(&seq);
            held.settled.remove(&seq);
        });
    }

    /// Forgets every key older than [`WINDOW`]: no client sends it again.
    fn expire(&mut self, now: Instant) {
        while let Some((&seq, (at, _, _))) = self.order.first_key_value() {
            if now.duration_since(*at) <= WINDOW {
                break;
            }
            self.forget(seq);
        }
    }

    /// Forgets one settled key inside its window to make room in a store
    /// of `capacity`: the oldest settled key of the heaviest bucket over its
    /// fair share that has one, else the oldest of all. `false`: only
    /// running keys are left, and none is forgotten.
    fn forget_one(&mut self, capacity: usize) -> bool {
        let share = (capacity / self.buckets.len().max(1)).max(FAIR_SHARE_FLOOR);
        // ponytail: walks the buckets over their share, heaviest first; a
        // flood of buckets each over share and each all running is rare.
        let heaviest = self
            .weights
            .iter()
            .rev()
            .take_while(|(count, _, _)| *count > share)
            .find_map(|(_, _, name)| self.buckets.get(name)?.settled.first().copied());
        let Some(seq) = heaviest.or_else(|| self.settled.first().copied()) else {
            return false;
        };
        self.forget(seq);
        self.forgotten += 1;
        if self.forgotten.is_power_of_two() {
            rustnative_core::log::error(&format!(
                "rustnative-server: deferred writes: the key record is full; {} keys forgotten \
                 inside their window so far (raise Limits::keys, or give a shared store)",
                self.forgotten
            ));
        }
        true
    }

    /// Drops the oldest kept answers until `room` more bytes fit `budget`.
    fn make_room(&mut self, room: usize, budget: usize) {
        while self.answer_bytes + room > budget {
            let Some(seq) = self.answers.pop_first() else { break };
            let Some((_, id, _)) = self.order.get(&seq) else { continue };
            if let Some(Entry { slot: Slot::Done(answer), .. }) = self.entries.get_mut(id) {
                self.answer_bytes -= body_len(answer);
                answer.body = None;
            }
        }
    }
}

impl DeferredStore for MemoryStore {
    fn claim(
        &self,
        owner: &str,
        bucket: &str,
        key: &str,
        fingerprint: [u8; 32],
    ) -> Result<Claim, ServerError> {
        Ok(self.claim_at(Instant::now(), owner, bucket, key, fingerprint))
    }

    fn settle(&self, owner: &str, key: &str, outcome: Outcome) -> Result<(), ServerError> {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        let id = (owner.to_owned(), key.to_owned());
        let seq = match record.entries.get(&id) {
            Some(Entry { slot: Slot::Running, seq, .. }) => *seq,
            _ => return Ok(()),
        };
        let slot = match outcome {
            Outcome::Released => Slot::Released,
            Outcome::Interrupted => Slot::Interrupted,
            Outcome::Answered(mut answer) => {
                let len = body_len(&answer);
                if len > self.limits.answer || len > self.limits.answer_bytes {
                    answer.body = None;
                } else if answer.body.is_some() {
                    record.make_room(len, self.limits.answer_bytes);
                    record.answer_bytes += len;
                    record.answers.insert(seq);
                }
                Slot::Done(answer)
            }
        };
        if let Some(entry) = record.entries.get_mut(&id) {
            entry.slot = slot;
        }
        record.set_settled(seq);
        Ok(())
    }
}

/// The key an owner digest is made under.
#[derive(Clone)]
pub(crate) struct OwnerKey(pub(crate) Secret<[u8; 32]>);

/// The key the application has when neither sessions nor tokens give an
/// [`OwnerKey`]: `ServerApp::owner_key`, or one made for this process. The
/// admin pages alone read it.
#[cfg(feature = "db")]
#[derive(Clone)]
pub(crate) struct AppKey(pub(crate) Secret<[u8; 32]>);

/// The principal of the bearer token that authenticated a request, as
/// canonical JSON of the token's own words.
#[derive(Clone)]
pub(crate) struct TokenPrincipal(pub(crate) String);

/// The owner key derived from a secret (a session or token key).
pub(crate) fn derive_key(secret: &Secret<[u8; 32]>) -> Secret<[u8; 32]> {
    derive_key_for(secret, b"rustnative deferred-write owner")
}

/// The key for `purpose` derived from a secret.
pub(crate) fn derive_key_for(secret: &Secret<[u8; 32]>, purpose: &[u8]) -> Secret<[u8; 32]> {
    let mut out = [0; 32];
    if let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.expose()) {
        mac.update(purpose);
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    Secret::new(out)
}

/// Whom `request` is signed in as, as canonical JSON of what the session or the
/// token says: a person who is read from that and written again may read
/// otherwise each time, since a `HashSet` has no order.
pub(crate) fn signed_in_as(request: &RequestContext) -> Option<String> {
    if let Some(TokenPrincipal(principal)) = request.value() {
        return Some(principal.clone());
    }
    let session = request.value::<crate::auth::session::Session>()?;
    let principal = session.get::<serde_json::Value>(crate::auth::PRINCIPAL_KEY)?;
    Some(principal.to_string())
}

/// The owner of `request`: who is signed in, as a keyed digest; `fallback`
/// is the key when no middleware named one.
pub(crate) fn owner(request: &RequestContext, fallback: &Secret<[u8; 32]>) -> String {
    let who = if let Some(principal) = signed_in_as(request) {
        format!("principal:{principal}").into_bytes()
    } else if request.value::<crate::auth::session::Session>().is_some() {
        b"signed out".to_vec()
    } else {
        let csrf = format!("{}=", crate::security::cookie_name(crate::security::CSRF_COOKIE));
        let mut cookies: Vec<&[u8]> = crate::request::cookies(request.headers())
            .filter(|cookie| !cookie.is_empty() && !cookie.starts_with(csrf.as_bytes()))
            .collect();
        cookies.sort_unstable();
        [&b"cookies:"[..], &cookies.join(&b"; "[..])].concat()
    };
    let key = request.value::<OwnerKey>().map_or(fallback, |key| &key.0);
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key.expose()) else { return String::new() };
    mac.update(&who);
    crate::security::hex(&mac.finalize().into_bytes()[..16])
}

/// Whether `request` was queued by someone else than `owner`, whose it is
/// now: it is refused.
pub(crate) fn is_anothers(request: &RequestContext, owner: &str) -> bool {
    let named = request.headers.get(OWNER);
    named.is_some_and(|theirs| theirs.as_bytes() != owner.as_bytes())
        || (request.headers.contains_key(SIGNED_OUT) && signed_in_as(request).is_some())
}

/// The bucket a write's key counts against in the store
/// ([`DeferredStore::claim`]): the owner, for a signed-in person; for
/// everyone not signed in — who share one owner, or mint one per request
/// by changing a cookie — the client's address (an IPv6 one by its /64,
/// as the rate limiter counts it). Behind a proxy that is not loopback,
/// the address is the proxy's unless it is in `Security::trusted_proxies`:
/// then every client not signed in shares one bucket.
pub(crate) fn bucket(request: &RequestContext, owner: &str) -> String {
    match request.client_address() {
        Some(address) if signed_in_as(request).is_none() => {
            format!("address:{}", crate::security::client_bucket(address))
        }
        _ => format!("owner:{owner}"),
    }
}

/// What a write's key is checked against: its method, path, query and body.
#[must_use]
pub fn fingerprint(method: &str, path: &str, query: &str, body: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [method.as_bytes(), path.as_bytes(), query.as_bytes()] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.update(body);
    hash.finalize().into()
}

/// The answer when the store could not say whether the write ran before: not
/// an answer to the write, so the client keeps it and tries again, whatever
/// status the store's error has.
pub(crate) fn unclaimed(error: &ServerError) -> Response {
    rustnative_core::log::error(&format!(
        "rustnative-server: deferred writes: the store could not be asked for a write's key, so \
         the write did not run: {error}"
    ));
    let mut response =
        json(StatusCode::SERVICE_UNAVAILABLE, "this write did not run: try again later");
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    response
}

/// The answer to a claim that does not run.
pub(crate) fn answer(claim: Claim) -> Option<Response> {
    let (mut response, first) = match claim {
        Claim::Run { .. } => return None,
        Claim::Running => {
            // Not an answer: the run may yet fail and release the key, so
            // the client keeps the write and tries again.
            let mut response = json(StatusCode::CONFLICT, "duplicate: this write is still running");
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return Some(response);
        }
        Claim::Mismatch => {
            return Some(json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "this idempotency key was used for another request",
            ));
        }
        Claim::Answered(Answer { status, content_type, body }) => {
            let response = match body {
                Some(body) => {
                    let mut response = Response::new(body);
                    *response.status_mut() = status;
                    if let Some(kind) = content_type {
                        response.headers_mut().insert(header::CONTENT_TYPE, kind);
                    }
                    response
                }
                // The application's own conflict: a client may take its body
                // for the server's version of the data, so it gets none.
                None if status == StatusCode::CONFLICT => {
                    let mut response = Response::new(Bytes::new());
                    *response.status_mut() = status;
                    response
                }
                None => json(
                    StatusCode::CONFLICT,
                    "duplicate: this write was answered before, and that answer cannot be given again",
                ),
            };
            (response, HeaderValue::from(status.as_u16()))
        }
        Claim::Interrupted => (
            json(
                StatusCode::CONFLICT,
                "duplicate: this write was cut short, and may or may not have taken effect",
            ),
            HeaderValue::from_static("interrupted"),
        ),
    };
    response.headers_mut().insert(REPLAYED, HeaderValue::from_static("1"));
    response.headers_mut().insert(FIRST_STATUS, first);
    Some(response)
}

/// A claimed key, settled when this is dropped: by the answer that left, or,
/// when none did (the handler panicked, took too long, or lost its offloaded
/// work), as interrupted, so the write counts as run.
pub(crate) struct Settle {
    store: Arc<dyn DeferredStore>,
    owner: String,
    key: String,
    /// What the handler answered, unless it failed.
    handled: Option<Answer>,
    outcome: Outcome,
}

impl Settle {
    pub(crate) fn new(store: Arc<dyn DeferredStore>, owner: String, key: String) -> Self {
        Self { store, owner, key, handled: None, outcome: Outcome::Interrupted }
    }

    /// The handler answered `response`: a `5xx`, or a "not now" (`408`,
    /// `425`, `429`), releases the key, whatever leaves in the end. Kept, the
    /// latter would be all that a client which waits and repeats ever gets.
    /// `unanswered`: the handler did not fail, but what it returned could not
    /// be made a response, so the `5xx` is kept.
    pub(crate) fn handled(&mut self, response: &Response, unanswered: bool) {
        if !unanswered && matches!(response.status().as_u16(), 408 | 425 | 429 | 500..=599) {
            self.outcome = Outcome::Released;
        } else {
            self.handled = Some(kept(response));
        }
    }

    /// `response` is what leaves, after-middleware having run: what a repeat
    /// is told. Of an error made from the handler's success (the session it
    /// signed out could not be ended), of a success whose cookies a repeat
    /// would not carry, and of a redirect without its address, that is the
    /// status alone.
    pub(crate) fn left(mut self, response: &Response) {
        let Some(mut answer) = self.handled.take() else { return };
        let status = response.status();
        if status != answer.status {
            answer = kept(response);
        }
        let whole = status.is_client_error()
            || (status.is_success() && !response.headers().contains_key(header::SET_COOKIE));
        if !whole {
            answer.body = None;
        }
        self.outcome = Outcome::Answered(answer);
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        let outcome = std::mem::replace(&mut self.outcome, Outcome::Interrupted);
        if let Err(error) = self.store.settle(&self.owner, &self.key, outcome) {
            rustnative_core::log::error(&format!(
                "rustnative-server: deferred writes: the store could not record how a write \
                 ended, so its key stays claimed until that lapses: {error}"
            ));
        }
    }
}

/// `response` as it is kept to repeat (streamed: without its body).
fn kept(response: &Response) -> Answer {
    let streaming = response.extensions().get::<crate::body::Streaming>().is_some();
    Answer {
        status: response.status(),
        content_type: response.headers().get(header::CONTENT_TYPE).cloned(),
        body: (!streaming).then(|| response.body().clone()),
    }
}

/// A JSON error answer.
pub(crate) fn json(status: StatusCode, message: &str) -> Response {
    let mut response =
        Response::new(Bytes::from(serde_json::json!({ "error": message }).to_string()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_kept_through_the_window_and_forgotten_after_it() {
        // Re-review R1 (b, c): kept for the clients' lifetime plus the
        // margin, then forgotten oldest first, even with room to spare.
        assert!(WINDOW > rustnative_core::server_fn::DEFERRED_LIFETIME);
        let store = MemoryStore::default();
        let start = Instant::now();
        let run = |at: Instant, key: &str| {
            let claim = store.claim_at(at, "o", "b", key, [0; 32]);
            if matches!(claim, Claim::Run { .. }) {
                store.settle("o", key, Outcome::Interrupted).unwrap();
            }
            claim
        };
        assert!(matches!(run(start, "old"), Claim::Run { forgot: false }));
        let later = start + Duration::from_secs(60);
        assert!(matches!(run(later, "newer"), Claim::Run { forgot: false }));
        let inside = start + WINDOW;
        assert!(matches!(run(inside, "old"), Claim::Interrupted), "kept inside the window");
        let past = start + WINDOW + Duration::from_secs(1);
        assert!(matches!(run(past, "newer"), Claim::Interrupted), "the newer key is kept");
        assert_eq!(store.stats().keys, 1, "the old key was forgotten");
        assert_eq!(store.stats().forgotten, 0, "not counted as forgotten early");
        assert!(matches!(run(past, "old"), Claim::Run { .. }), "and runs as new");
    }

    fn small(keys: usize) -> MemoryStore {
        MemoryStore::with_limits(Limits { keys, answer_bytes: 1 << 20, answer: 1024 })
    }

    /// Claims `key` in `bucket` (its own owner) and settles it.
    fn write(store: &MemoryStore, bucket: &str, key: &str) {
        let claim = store.claim(bucket, bucket, key, [0; 32]).unwrap();
        assert!(matches!(claim, Claim::Run { .. }), "a live write always runs");
        store.settle(bucket, key, Outcome::Interrupted).unwrap();
    }

    fn kept(store: &MemoryStore, bucket: &str, key: &str) -> bool {
        matches!(
            store.claim(bucket, bucket, key, [0; 32]).unwrap(),
            Claim::Interrupted | Claim::Running
        )
    }

    #[test]
    fn a_flood_from_many_light_buckets_spares_a_real_persons_recent_keys() {
        // Re-review 2, N1: hundreds of addresses each writing once fill the
        // store; a person with more keys than any of them, but within the
        // fair share, is not singled out: the oldest keys of all go, so
        // their recent ones stay.
        let store = small(100);
        for n in 0..10 {
            write(&store, "owner:ada", &format!("early-{n}"));
        }
        for n in 0..300 {
            write(&store, &format!("address:10.0.{}.{}", n / 256, n % 256), "flood");
        }
        for n in 0..5 {
            write(&store, "owner:ada", &format!("recent-{n}"));
        }
        for n in 300..350 {
            write(&store, &format!("address:10.0.{}.{}", n / 256, n % 256), "flood");
        }
        for n in 0..5 {
            assert!(kept(&store, "owner:ada", &format!("recent-{n}")), "recent-{n} was kept");
        }
        assert!(store.stats().forgotten > 0);
        assert_eq!(store.stats().keys, 100);
    }

    #[test]
    fn a_flood_from_one_bucket_forgets_its_own_keys_first() {
        let store = small(50);
        write(&store, "address:10.0.0.2", "mine");
        for n in 0..500 {
            write(&store, "address:10.0.0.1", &format!("flood-{n}"));
        }
        assert!(kept(&store, "address:10.0.0.2", "mine"));
        assert_eq!(store.stats().forgotten, 451);
    }

    #[test]
    fn a_heavy_bucket_of_running_keys_passes_the_turn_to_the_next_heavy_one() {
        // Re-review 3, M2: the heaviest bucket holds only running keys; the
        // next one over its fair share gives up its oldest settled key, not
        // a light bucket's older one.
        let store = small(40);
        write(&store, "light", "old");
        for n in 0..20 {
            let claim = store.claim("running", "running", &format!("r-{n}"), [0; 32]).unwrap();
            assert!(matches!(claim, Claim::Run { .. }));
        }
        for n in 0..19 {
            write(&store, "heavy", &format!("h-{n}"));
        }
        write(&store, "new", "one");
        assert!(kept(&store, "light", "old"), "the light bucket's key stays");
        assert!(!kept(&store, "heavy", "h-0"), "the heavy bucket's oldest went");
    }

    #[test]
    fn running_keys_outlive_settled_ones_and_never_refuse_a_write() {
        let store = small(3);
        let started = store.claim("a", "a", "running", [0; 32]).unwrap();
        assert!(matches!(started, Claim::Run { .. }));
        write(&store, "b", "settled-1");
        write(&store, "b", "settled-2");
        write(&store, "c", "new");
        assert!(matches!(store.claim("a", "a", "running", [0; 32]).unwrap(), Claim::Running));
        assert!(!kept(&store, "b", "settled-1"), "the oldest settled key went");
        // Only running keys left: the store holds one more, forgets none.
        let full = small(2);
        for key in ["x", "y", "z"] {
            let claim = full.claim("a", "a", key, [0; 32]).unwrap();
            assert!(matches!(claim, Claim::Run { forgot: false }), "{key} runs");
        }
        assert_eq!(full.stats().keys, 3);
        assert_eq!(full.stats().forgotten, 0);
    }
}
