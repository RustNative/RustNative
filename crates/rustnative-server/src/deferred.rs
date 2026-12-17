//! Deferred writes: requests a client queued while offline and sends
//! later — the service worker's offline server calls and the native data
//! layer's offline mutations (`rustnative_data::mutation`) — share one
//! contract with the server (`L7-F6`, `L8-F8`):
//!
//! - **An idempotency key.** A write carries [`IDEMPOTENCY_KEY`], random
//!   and fixed when the write is made, the same on every attempt. The
//!   server runs a key once per owner (below) within [`WINDOW`]: a request
//!   repeating a key it has answered gets the stored answer (marked
//!   [`REPLAYED`]); one repeating a key still running gets `409`; one
//!   repeating a key with another method, path, or body gets `422`. So a
//!   write whose response was lost on the way back, and which the client
//!   therefore queued and sent again, has one effect.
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
//!   - A key is never forgotten inside its window. When the store is full
//!     — overall, or for one owner, so one client cannot crowd out the
//!     others — a write with a new key is refused with `503` and
//!     `Retry-After`, unrun, and the client keeps it queued.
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
//!   - The cookie digest changes whenever any cookie does (an analytics or
//!     load-balancer cookie included), which also refuses the writes queued
//!     before; an application without sessions should keep its cookies
//!     stable or use sessions.
//! - **An expiry.** A client drops a queued write unsent once it is older
//!   than a day — inside [`WINDOW`], so a write is never delivered after
//!   the server may have forgotten its key.
//!
//! The record of keys is a [`DeferredStore`]. The default, [`MemoryStore`],
//! is one process's memory: **a service run as several instances, or one
//! that must deduplicate across restarts (a deploy is when clients come
//! back), needs a shared store** given to `ServerApp::deferred_store`;
//! otherwise a write replayed to another instance, or after a restart, runs
//! again.

use std::collections::{HashMap, VecDeque};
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

/// How long the server remembers a key it has claimed.
pub const WINDOW: Duration = Duration::from_secs(48 * 60 * 60);

/// What claiming a key found.
#[derive(Debug, Clone)]
pub enum Claim {
    /// The key is new (or was released): run the write, then settle it.
    Run,
    /// The key is running now.
    Running,
    /// The key has run; its answer, if it was kept.
    Answered(Answer),
    /// The key was claimed for another method, path, or body.
    Mismatch,
    /// The store has no room for a new key; try again after this long.
    Full {
        /// When a key will have expired.
        retry_after: Duration,
    },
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
pub trait DeferredStore: Send + Sync {
    /// Claims `key` of `owner` for a write whose method, path, and body
    /// hash to `fingerprint`. A [`Claim::Run`] must be settled.
    fn claim(&self, owner: &str, key: &str, fingerprint: [u8; 32]) -> Claim;

    /// Settles a key this store answered [`Claim::Run`] for.
    fn settle(&self, owner: &str, key: &str, outcome: Outcome);
}

/// The bounds of a [`MemoryStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Keys held at once, all owners together.
    pub keys: usize,
    /// Keys held at once for one owner.
    pub keys_per_owner: usize,
    /// Bytes of kept answers, all together; past that the oldest kept
    /// answers are dropped (their keys stay).
    pub answer_bytes: usize,
    /// The largest answer kept.
    pub answer: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // About 200 bytes a key: 200 000 keys and 32 MiB of answers keep
        // the record under about 72 MiB.
        Self { keys: 200_000, keys_per_owner: 1_000, answer_bytes: 32 << 20, answer: 64 << 10 }
    }
}

enum Slot {
    Running,
    Released,
    Done(Answer),
}

struct Entry {
    at: Instant,
    fingerprint: [u8; 32],
    slot: Slot,
}

#[derive(Default)]
struct Record {
    entries: HashMap<(String, String), Entry>,
    per_owner: HashMap<String, usize>,
    /// Keys in the order they were claimed, to expire them.
    order: VecDeque<(Instant, String, String)>,
    /// Kept answers, oldest first, to drop for the budget.
    answers: VecDeque<(String, String)>,
    answer_bytes: usize,
}

/// The default [`DeferredStore`]: one process's memory, bounded by
/// [`Limits`]. A key is never forgotten inside [`WINDOW`]; when the store
/// is full, new keys are refused.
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
}

fn body_len(answer: &Answer) -> usize {
    answer.body.as_ref().map_or(0, Bytes::len)
}

impl Record {
    fn expire(&mut self, now: Instant) {
        while let Some((at, owner, key)) = self.order.front().cloned() {
            if now.duration_since(at) <= WINDOW {
                break;
            }
            self.order.pop_front();
            let id = (owner, key);
            if self.entries.get(&id).is_some_and(|entry| entry.at == at) {
                if let Some(entry) = self.entries.remove(&id) {
                    if let Slot::Done(answer) = &entry.slot {
                        self.answer_bytes -= body_len(answer);
                    }
                }
                if let Some(count) = self.per_owner.get_mut(&id.0) {
                    *count -= 1;
                    if *count == 0 {
                        self.per_owner.remove(&id.0);
                    }
                }
            }
        }
        // Kept answers are in about the order of their keys: the expired
        // ones gather at the front.
        while let Some(id) = self.answers.front() {
            if matches!(
                self.entries.get(id),
                Some(Entry { slot: Slot::Done(Answer { body: Some(_), .. }), .. })
            ) {
                break;
            }
            self.answers.pop_front();
        }
    }

    /// Drops the oldest kept answers until `room` more bytes fit `budget`.
    fn make_room(&mut self, room: usize, budget: usize) {
        while self.answer_bytes + room > budget {
            let Some(id) = self.answers.pop_front() else { break };
            if let Some(Entry { slot: Slot::Done(answer), .. }) = self.entries.get_mut(&id) {
                self.answer_bytes -= body_len(answer);
                answer.body = None;
            }
        }
    }
}

impl DeferredStore for MemoryStore {
    fn claim(&self, owner: &str, key: &str, fingerprint: [u8; 32]) -> Claim {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        record.expire(now);
        let id = (owner.to_owned(), key.to_owned());
        if let Some(entry) = record.entries.get_mut(&id) {
            if entry.fingerprint != fingerprint {
                return Claim::Mismatch;
            }
            return match &entry.slot {
                Slot::Running => Claim::Running,
                Slot::Done(answer) => Claim::Answered(answer.clone()),
                Slot::Released => {
                    entry.slot = Slot::Running;
                    Claim::Run
                }
            };
        }
        let mine = record.per_owner.get(owner).copied().unwrap_or(0);
        if record.entries.len() >= self.limits.keys || mine >= self.limits.keys_per_owner {
            // The oldest key expires first; until then there is no room.
            let oldest = record.order.front().map_or(now, |(at, _, _)| *at);
            let retry_after = WINDOW.saturating_sub(now.duration_since(oldest));
            return Claim::Full { retry_after };
        }
        record.entries.insert(id.clone(), Entry { at: now, fingerprint, slot: Slot::Running });
        *record.per_owner.entry(id.0.clone()).or_default() += 1;
        record.order.push_back((now, id.0, id.1));
        Claim::Run
    }

    fn settle(&self, owner: &str, key: &str, outcome: Outcome) {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        let id = (owner.to_owned(), key.to_owned());
        if !matches!(record.entries.get(&id), Some(Entry { slot: Slot::Running, .. })) {
            return;
        }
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
                    record.answers.push_back(id.clone());
                }
                Slot::Done(answer)
            }
        };
        if let Some(entry) = record.entries.get_mut(&id) {
            entry.slot = slot;
        }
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
        Claim::Run => return None,
        Claim::Running => {
            return Some(json(StatusCode::CONFLICT, "duplicate: this write is still running"));
        }
        Claim::Mismatch => {
            return Some(json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "this idempotency key was used for another request",
            ));
        }
        Claim::Full { retry_after } => {
            let mut response =
                json(StatusCode::SERVICE_UNAVAILABLE, "too many writes are remembered; try later");
            if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            return Some(response);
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
