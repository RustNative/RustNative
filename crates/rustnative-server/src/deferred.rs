//! Deferred writes: requests a client queued while offline and sends
//! later — the service worker's offline server calls and the native data
//! layer's offline mutations (`rustnative_data::mutation`) — share one
//! contract with the server (`L7-F6`, `L8-F8`):
//!
//! - **An idempotency key.** A write carries [`IDEMPOTENCY_KEY`], random
//!   and fixed when the write is made, the same on every attempt. The
//!   server runs a key once: a request repeating a key it has answered
//!   gets the stored answer (marked [`REPLAYED`]), and one repeating a key
//!   still running gets `409`. So a write whose response was lost on the
//!   way back, and which the client therefore queued and sent again, has
//!   one effect. Keys are remembered per owner (below) for [`WINDOW`].
//! - **An owner.** A queued write carries [`OWNER`], the owner the server
//!   named when the write was made (every response of an offline-capable
//!   application carries it). The server refuses, with `403` and before
//!   anything runs, a write whose owner is not the request's own: a call
//!   queued under one person never runs in the next person's session on a
//!   shared device. The owner is a digest of the signed-in principal when
//!   the application uses the framework's sessions, and of the request's
//!   cookies (all but the CSRF cookie) otherwise.
//! - **An expiry.** A client drops a queued write unsent once it is older
//!   than a day — well inside [`WINDOW`], so a write is never delivered
//!   after the server has forgotten its key.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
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

/// How long the server remembers a key it has answered.
pub const WINDOW: Duration = Duration::from_secs(48 * 60 * 60);

/// How many answered keys are kept; past that the oldest go first.
const KEYS: usize = 4096;

/// The largest answer kept to repeat; a larger one is repeated as `409`.
const ANSWER: usize = 64 * 1024;

/// The owner of `request`: who is signed in, as an opaque digest.
pub(crate) fn owner(request: &RequestContext) -> String {
    let who = if let Some(session) = request.value::<crate::auth::session::Session>() {
        session
            .get::<serde_json::Value>(crate::auth::PRINCIPAL_KEY)
            .map(|principal| principal.to_string())
            .unwrap_or_default()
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
        cookies.join("; ")
    };
    let digest = Sha256::digest(who.as_bytes());
    digest[..16].iter().fold(String::with_capacity(32), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The claimed keys by id, and in the order they were claimed, with when.
type Slots = (HashMap<String, (Instant, Slot)>, VecDeque<(Instant, String)>);

enum Slot {
    Running,
    Done { status: StatusCode, kind: Option<HeaderValue>, body: Option<Bytes> },
}

/// The keys answered recently, per owner.
#[derive(Default)]
pub(crate) struct Replays {
    slots: Mutex<Slots>,
}

/// What a request with a key is to do.
pub(crate) enum Begin {
    /// Run: the key is new (finish it with [`Replays::finish`]).
    Run(String),
    /// Answer this instead of running.
    Answer(Response),
}

impl Replays {
    /// Claims `key` of `owner`, or the answer to give instead.
    pub(crate) fn begin(&self, owner: &str, key: &str) -> Begin {
        let id = format!("{owner}\n{key}");
        let mut guard = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let (slots, order) = &mut *guard;
        let now = Instant::now();
        while order.front().is_some_and(|(at, _)| now.duration_since(*at) > WINDOW)
            || order.len() >= KEYS
        {
            // ponytail: one process's memory; instances behind a load
            // balancer need a shared store to deduplicate across them.
            if let Some((at, old)) = order.pop_front() {
                if slots.get(&old).is_some_and(|(started, _)| *started == at) {
                    slots.remove(&old);
                }
            }
        }
        match slots.get(&id) {
            Some((_, Slot::Running)) => {
                Begin::Answer(json(StatusCode::CONFLICT, "duplicate: this write is still running"))
            }
            Some((_, Slot::Done { status, kind, body: Some(body) })) => {
                let mut response = Response::new(body.clone());
                *response.status_mut() = *status;
                if let Some(kind) = kind {
                    response.headers_mut().insert(header::CONTENT_TYPE, kind.clone());
                }
                response.headers_mut().insert(REPLAYED, HeaderValue::from_static("1"));
                Begin::Answer(response)
            }
            Some((_, Slot::Done { body: None, .. })) => {
                let mut response =
                    json(StatusCode::CONFLICT, "duplicate: this write has already run");
                response.headers_mut().insert(REPLAYED, HeaderValue::from_static("1"));
                Begin::Answer(response)
            }
            None => {
                slots.insert(id.clone(), (now, Slot::Running));
                order.push_back((now, id.clone()));
                Begin::Run(id)
            }
        }
    }

    /// Records `response` as the answer to the claimed `id`.
    pub(crate) fn finish(&self, id: &str, response: &Response, streaming: bool) {
        let mut guard = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, slot)) = guard.0.get_mut(id) {
            let body = response.body();
            *slot = Slot::Done {
                status: response.status(),
                kind: response.headers().get(header::CONTENT_TYPE).cloned(),
                body: (!streaming && body.len() <= ANSWER).then(|| body.clone()),
            };
        }
    }

    /// Marks the claimed `id` as run with no answer to repeat: its run was
    /// cut short (the client went away, or the handler panicked), perhaps
    /// after its effect, so a repeat is answered `409` rather than run
    /// again — at most once.
    pub(crate) fn interrupted(&self, id: &str) {
        let mut guard = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, slot @ Slot::Running)) = guard.0.get_mut(id) {
            *slot = Slot::Done { status: StatusCode::CONFLICT, kind: None, body: None };
        }
    }
}

/// Marks a claim whose run never finished (the request was dropped, or the
/// handler panicked) as run, so a repeat is not run a second time.
pub(crate) struct Claim<'a> {
    pub(crate) replays: &'a Replays,
    pub(crate) id: Option<String>,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            self.replays.interrupted(id);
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
