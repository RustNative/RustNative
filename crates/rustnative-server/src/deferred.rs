//! Deferred writes: requests a client queued while offline and sends
//! later — the service worker's offline server calls and the native data
//! layer's offline mutations (`rustnative_data::mutation`) — share one
//! contract with the server (`L7-F6`, `L8-F8`):
//!
//! - **An idempotency key.** A write carries [`IDEMPOTENCY_KEY`], random
//!   and fixed when the write is made, the same on every attempt. The
//!   server runs a key once per owner (below) within [`WINDOW`]: a request
//!   repeating a key it has answered gets the stored answer (marked
//!   [`REPLAYED`]); one repeating a key still running gets `409` with
//!   `Retry-After` — not an answer: the run may yet fail, so the client
//!   keeps the write and tries again; one repeating a key with another
//!   method, path, or body gets `422`. So a write whose response was lost
//!   on the way back, and which the client therefore queued and sent again,
//!   has one effect.
//!   - An answer is kept to repeat when it is at most 64 KiB and not
//!     streamed, while the store's answer budget lasts (the oldest kept
//!     answers are dropped first). A repeat whose answer was not kept — too
//!     large, streamed, dropped for the budget, or a run cut short (the
//!     client left, or the handler panicked) — gets `409` marked
//!     [`REPLAYED`] with no answer: the write ran (at most once), and the
//!     client learns only that.
//!   - A `5xx` answer is not kept: the key is released, so a retry runs
//!     the write again (a handler that failed is taken not to have
//!     committed).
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
//!     bounded by the requests in flight — `Security`'s connection cap when
//!     the service serves itself, or, for an application that mounts
//!     [`AppService`](crate::AppService) in its own server, that server's
//!     connection limits.
//! - **An owner.** Every response that is not shared-cacheable (a write's
//!   answer, a `no-store` or `private` page) names its owner in [`OWNER`],
//!   and a queued write carries the owner it was queued under. The server
//!   refuses, with `403` and before anything runs, a write whose owner is
//!   not the request's own: a write queued under one person never runs in
//!   the next person's session on a shared device. The owner is an
//!   HMAC-SHA256 digest of who is signed in — the bearer token's principal,
//!   else the session's, else "signed out" — or, without the framework's
//!   sessions, of the request's cookies (all but the CSRF cookie). The key
//!   is derived from the session key (`Sessions`), else the bearer-token
//!   key (`Authentication::tokens`), else the key given to
//!   `ServerApp::owner_key`, else a random key made when the service
//!   starts.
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
//! again.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::{HeaderValue, StatusCode, header};
use sha2::{Digest, Sha256};

use crate::request::RequestContext;
use crate::response::Response;

/// The header carrying a write's idempotency key.
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// The header naming the owner: on responses, the request's; on a queued
/// write, the owner it was queued under.
pub const OWNER: &str = "x-rn-owner";

/// The header marking an answer repeated from a write that already ran.
pub const REPLAYED: &str = "x-rn-replayed";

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
    /// The key has run; its answer, if it was kept.
    Answered(Answer),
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
    /// Its body; `None`: the write ran, and its answer was not kept.
    pub body: Option<Bytes>,
}

/// How a claimed write ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// It ran and was answered.
    Answered(Answer),
    /// It did not commit (a `5xx`): the key may run again.
    Released,
    /// It was cut short: it may have had its effect, so it does not run
    /// again, and there is no answer to repeat.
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
pub trait DeferredStore: Send + Sync {
    /// Claims `key` of `owner` for a write whose method, path, and body
    /// hash to `fingerprint`. `bucket` is who the key counts against when
    /// the store must make room: the owner, for a signed-in person; the
    /// client's address, for everyone not signed in (who share one owner).
    /// A [`Claim::Run`] must be settled.
    fn claim(&self, owner: &str, bucket: &str, key: &str, fingerprint: [u8; 32]) -> Claim;

    /// Settles a key this store answered [`Claim::Run`] for.
    fn settle(&self, owner: &str, key: &str, outcome: Outcome);
}

/// The bounds of a [`MemoryStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Keys held at once. Keys older than [`WINDOW`] are forgotten first;
    /// past this many inside it a settled key is forgotten early (counted
    /// in [`Stats::forgotten`]): the oldest of a bucket over its fair share,
    /// else the oldest of all (see the [module documentation](self)). Only
    /// running keys may take the store past it, one per write in flight
    /// (bounded by the serving server's connection limits).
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
        if let Some(entry) = self.entries.remove(&id) {
            if let Slot::Done(answer) = &entry.slot {
                self.answer_bytes -= body_len(answer);
            }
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
            eprintln!(
                "rustnative-server: deferred writes: the key record is full; {} keys forgotten \
                 inside their window so far (raise Limits::keys, or give a shared store)",
                self.forgotten
            );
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
    fn claim(&self, owner: &str, bucket: &str, key: &str, fingerprint: [u8; 32]) -> Claim {
        self.claim_at(Instant::now(), owner, bucket, key, fingerprint)
    }

    fn settle(&self, owner: &str, key: &str, outcome: Outcome) {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        let id = (owner.to_owned(), key.to_owned());
        let seq = match record.entries.get(&id) {
            Some(Entry { slot: Slot::Running, seq, .. }) => *seq,
            _ => return,
        };
        let slot = match outcome {
            Outcome::Released => Slot::Released,
            Outcome::Interrupted => {
                Slot::Done(Answer { status: StatusCode::CONFLICT, content_type: None, body: None })
            }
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
    }
}

/// The key an owner digest is made under.
#[derive(Clone)]
pub(crate) struct OwnerKey(pub(crate) [u8; 32]);

/// A principal a bearer token authenticated, as canonical JSON.
#[derive(Clone)]
pub(crate) struct TokenPrincipal(pub(crate) String);

/// The owner key derived from a secret (a session or token key).
pub(crate) fn derive_key(secret: &[u8; 32]) -> [u8; 32] {
    let mut out = [0; 32];
    if let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) {
        mac.update(b"rustnative deferred-write owner");
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    out
}

/// The owner of `request`: who is signed in, as a keyed digest; `fallback`
/// is the key when no middleware named one.
pub(crate) fn owner(request: &RequestContext, fallback: &[u8; 32]) -> String {
    let session = request.value::<crate::auth::session::Session>();
    let who = if let Some(TokenPrincipal(principal)) = request.value() {
        format!("principal:{principal}")
    } else if let Some(session) = session {
        session
            .get::<serde_json::Value>(crate::auth::PRINCIPAL_KEY)
            .map_or_else(|| "signed out".to_owned(), |principal| format!("principal:{principal}"))
    } else {
        let mut cookies: Vec<&str> = request
            .header("cookie")
            .unwrap_or_default()
            .split(';')
            .map(str::trim)
            .filter(|pair| {
                !pair.is_empty() && !pair.starts_with(&format!("{}=", crate::security::CSRF_COOKIE))
            })
            .collect();
        cookies.sort_unstable();
        format!("cookies:{}", cookies.join("; "))
    };
    let key = request.value::<OwnerKey>().map_or(fallback, |key| &key.0);
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else { return String::new() };
    mac.update(who.as_bytes());
    mac.finalize().into_bytes()[..16].iter().fold(String::with_capacity(32), |mut hex, byte| {
        #[expect(clippy::let_underscore_must_use, reason = "writing into a `String` cannot fail")]
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The bucket a write's key counts against in the store
/// ([`DeferredStore::claim`]): the owner, for a signed-in person; for
/// everyone not signed in — who share one owner, or mint one per request
/// by changing a cookie — the client's address (an IPv6 one by its /64,
/// as the rate limiter counts it). Behind a proxy that is not loopback,
/// the address is the proxy's unless it is in `Security::trusted_proxies`:
/// then every client not signed in shares one bucket.
pub(crate) fn bucket(request: &RequestContext, owner: &str) -> String {
    let signed_in = request.value::<TokenPrincipal>().is_some()
        || request.value::<crate::auth::session::Session>().is_some_and(|session| {
            session.get::<serde_json::Value>(crate::auth::PRINCIPAL_KEY).is_some()
        });
    match request.client_address() {
        Some(address) if !signed_in => {
            format!("address:{}", crate::security::client_bucket(address))
        }
        _ => format!("owner:{owner}"),
    }
}

/// What a write's key is checked against: its method, path, query and body.
pub(crate) fn fingerprint(method: &str, path: &str, query: &str, body: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [method.as_bytes(), path.as_bytes(), query.as_bytes()] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.update(body);
    hash.finalize().into()
}

/// The answer to a claim that does not run.
pub(crate) fn answer(claim: Claim) -> Option<Response> {
    let mut response = match claim {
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
        Claim::Answered(Answer { status, content_type, body: Some(body) }) => {
            let mut response = Response::new(body);
            *response.status_mut() = status;
            if let Some(kind) = content_type {
                response.headers_mut().insert(header::CONTENT_TYPE, kind);
            }
            response
        }
        Claim::Answered(Answer { body: None, .. }) => json(
            StatusCode::CONFLICT,
            "duplicate: this write has already run, and its answer was not kept",
        ),
    };
    response.headers_mut().insert(REPLAYED, HeaderValue::from_static("1"));
    Some(response)
}

/// Settles a claimed key when dropped unsettled: the request was cut short
/// (the client left, or the handler panicked), so the write counts as run.
pub(crate) struct Settle<'a> {
    pub(crate) store: &'a dyn DeferredStore,
    pub(crate) owner: String,
    pub(crate) key: Option<String>,
}

impl Settle<'_> {
    /// Settles with the answer `response` (streamed: not kept; `5xx`:
    /// released).
    pub(crate) fn answered(&mut self, response: &Response, streaming: bool) {
        let Some(key) = self.key.take() else { return };
        let outcome = if response.status().is_server_error() {
            Outcome::Released
        } else {
            Outcome::Answered(Answer {
                status: response.status(),
                content_type: response.headers().get(header::CONTENT_TYPE).cloned(),
                body: (!streaming).then(|| response.body().clone()),
            })
        };
        self.store.settle(&self.owner, &key, outcome);
    }
}

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.store.settle(&self.owner, &key, Outcome::Interrupted);
        }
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
                store.settle("o", key, Outcome::Interrupted);
            }
            claim
        };
        assert!(matches!(run(start, "old"), Claim::Run { forgot: false }));
        let later = start + Duration::from_secs(60);
        assert!(matches!(run(later, "newer"), Claim::Run { forgot: false }));
        let inside = start + WINDOW;
        assert!(matches!(run(inside, "old"), Claim::Answered(_)), "kept inside the window");
        let past = start + WINDOW + Duration::from_secs(1);
        assert!(matches!(run(past, "newer"), Claim::Answered(_)), "the newer key is kept");
        assert_eq!(store.stats().keys, 1, "the old key was forgotten");
        assert_eq!(store.stats().forgotten, 0, "not counted as forgotten early");
        assert!(matches!(run(past, "old"), Claim::Run { .. }), "and runs as new");
    }

    fn small(keys: usize) -> MemoryStore {
        MemoryStore::with_limits(Limits { keys, answer_bytes: 1 << 20, answer: 1024 })
    }

    /// Claims `key` in `bucket` (its own owner) and settles it.
    fn write(store: &MemoryStore, bucket: &str, key: &str) {
        let claim = store.claim(bucket, bucket, key, [0; 32]);
        assert!(matches!(claim, Claim::Run { .. }), "a live write always runs");
        store.settle(bucket, key, Outcome::Interrupted);
    }

    fn kept(store: &MemoryStore, bucket: &str, key: &str) -> bool {
        matches!(store.claim(bucket, bucket, key, [0; 32]), Claim::Answered(_) | Claim::Running)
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
            let claim = store.claim("running", "running", &format!("r-{n}"), [0; 32]);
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
        let started = store.claim("a", "a", "running", [0; 32]);
        assert!(matches!(started, Claim::Run { .. }));
        write(&store, "b", "settled-1");
        write(&store, "b", "settled-2");
        write(&store, "c", "new");
        assert!(matches!(store.claim("a", "a", "running", [0; 32]), Claim::Running));
        assert!(!kept(&store, "b", "settled-1"), "the oldest settled key went");
        // Only running keys left: the store holds one more, forgets none.
        let full = small(2);
        for key in ["x", "y", "z"] {
            let claim = full.claim("a", "a", key, [0; 32]);
            assert!(matches!(claim, Claim::Run { forgot: false }), "{key} runs");
        }
        assert_eq!(full.stats().keys, 3);
        assert_eq!(full.stats().forgotten, 0);
    }
}
