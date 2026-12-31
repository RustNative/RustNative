//! Actors on an edge host (Web milestone K, `C46`): the [`Actor`] contract
//! in the WAGI shape, as an edge platform runs a stateful object.
//!
//! - **Routing**: the host routes every request for one actor id to one
//!   instance at a time (`rustnative serve wagi --actors /actors/`; on a
//!   provider, its per-object routing). The adapter answers
//!   `POST {prefix}{id}` with the message as JSON, and replies with the
//!   actor's reply as JSON. The id is the path's segment, decoded once
//!   ([`path::actor`], which the emulator's turns use too); one that is
//!   empty, not UTF-8, or holds a `/` or a control character is `400`.
//! - **A message sent again** runs again, unless it has an idempotency key
//!   ([`EdgeRequest::key`]): then it runs once, and a repeat gets the first
//!   answer. See [below](#a-message-with-a-key).
//!   - `503` means that the actor could not be read, that a write was
//!     refused, or that nobody could say who may ask. A message with a key did
//!     not run for this request; one without may have stored a part. It may be
//!     sent again.
//!   - `500` means that it ran and its reply cannot be written. The answer is
//!     marked as one to a write that ran ([`EdgeAnswer::headers`]), so
//!     `Endpoint::write` and the service worker do not send it again.
//! - **Who may ask**: every message passes the application's [`Authorize`]
//!   check first, with the actor id and the request's `Authorization`
//!   header; a refused request is `403` and reaches no actor. One that could
//!   not be checked is `503`, and reaches none either.
//! - **Instances**: each request starts an instance from storage, handles
//!   its one message, and ends — the instance lives as long as the request,
//!   which is what an edge host guarantees. Storage that cannot be read is
//!   `503`, never an empty state.
//! - **Storage**: the host's key-value store ([`KvBackend`], on `wasm32-wasip1`, through the
//!   `rn_kv` import): `actor/{id}/{key}` for values, `alarm/{id}` for the
//!   alarm, `replay/{id}` and `replay/{id}/{digest of the key}` for the messages that had
//!   a key. On a provider, its per-object storage takes the same operations;
//!   what it must give is said at [`AlarmClock`].
//! - **Alarms**: the host's scheduler calls `POST {prefix}{id}/alarm`; the
//!   alarm runs if it is due, and is cleared once handled: at least once
//!   (a crash between handling and clearing runs it again on the next
//!   call). It needs no credentials: it runs nothing that is not due.
//!
//! # A message with a key
//!
//! The key is the server's (`rustnative_server::deferred`): the header
//! `idempotency-key`, random and the same on every attempt, which an
//! `Endpoint` called by a mutation's handler sends. The message's effect on
//! the actor's storage, its key, and its answer are stored **in one write**,
//! so there is no moment at which one is there without the others:
//!
//! 1. While the message runs, what the actor stores and the alarm it sets
//!    wait in memory, where only the actor reads them.
//! 2. One write of the actor's record holds all of it: the key, a digest of
//!    the message, the answer, and the waiting writes. Before it nothing has
//!    happened; from then on all of it has. A task the handler left behind
//!    stores nothing more: its write is an error.
//! 3. The waiting writes and the answer are copied to keys of their own, and
//!    the record forgets them.
//! 4. Each later request for the actor, an alarm or a message without a key
//!    too, first finishes the copying if it was cut off. A copied alarm is
//!    the first thing written, but one whose copying was cut off before that
//!    is not known to the host's scheduler until the next request.
//!
//! What this means:
//!
//! - A repeat gets the first answer, marked `x-rn-replayed`, with its status
//!   in `x-rn-first-status`. A reply larger than [`REPLY_BYTES`], or one that
//!   could not be written, is not kept: the repeat gets `409` with the same
//!   marks. The same key with another message is `422`, and nothing runs.
//! - **A key counts for one actor, not for one person**: the adapter knows
//!   who asks only by a header that changes when a token is renewed. The
//!   application's [`Authorize`] is asked each time first. So whoever may
//!   send to an actor, and knows a key, can be given its kept answer.
//! - A key is kept for `rustnative_server::deferred::WINDOW`, and an actor
//!   keeps [`KEYS`] of them. One forgotten earlier to make room would run
//!   again; that is logged, and the answer that made room says
//!   `x-rn-dedupe-forgot`.
//! - **All that one message writes has to fit in one value of the host's
//!   store**, beside its reply and the list of the actor's keys (about 22 KB
//!   when full). A store that refuses it answers `503`, with the reason in the
//!   log, and nothing has happened, however often it is sent again. Without a
//!   key each write is a value of its own.
//! - An effect outside the actor's storage (a payment, a mail) can happen
//!   twice when the run is cut off before the one write. Pass a key on.
//! - It costs three writes and one or two reads more than the same message
//!   without a key; and each request without one costs one read more, of the
//!   record.
//!
//! [`answer`] is the adapter over any [`Backend`], so the same actor code
//! is exercised natively and on the edge.
//!
//! Migration, 2026-12 (breaking): [`EdgeRequest`] has a `key`, [`answer`]
//! returns an [`EdgeAnswer`], whose headers must be sent, and an
//! [`AlarmClock`] keeps notes.

mod replay;

use std::sync::Arc;

use rustnative_core::AppError;
use rustnative_server::deferred::{FIRST_STATUS, FORGOT, REPLAYED};
use rustnative_server::serverless::kv;
use rustnative_server::serverless::path::{self, ActorPath};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::actor::{Actor, ActorContext, Backend, Held, Storage, StorageError};
use crate::clock::WallClock;

pub use replay::{KEYS, REPLY_BYTES};

/// Who may send a message to an actor: given the actor id and the
/// request's `Authorization` header, whether the request may go through.
///
/// An error when that could not be found out: the message reaches no actor and
/// is answered `503`, so that it is sent again, and the reason is logged. Do
/// not answer `false` for it: a `403` is a queued write's last answer.
pub type Authorize = dyn Fn(&str, Option<&str>) -> Result<bool, AppError>;

/// One request for an actor. `Debug` prints that there is an `authorization`
/// and a `key`, and not which, and of the body only its length.
#[derive(Clone, Copy)]
pub struct EdgeRequest<'a> {
    /// The method.
    pub method: &'a str,
    /// The path as it was sent, percent-encoded ([`path::sent`]).
    pub path: &'a str,
    /// The `Authorization` header, if any.
    pub authorization: Option<&'a str>,
    /// The `idempotency-key` header, if any: see the
    /// [module documentation](self#a-message-with-a-key).
    pub key: Option<&'a str>,
    /// The body.
    pub body: &'a [u8],
}

impl std::fmt::Debug for EdgeRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { method, path, authorization, key, body } = self;
        f.debug_struct("EdgeRequest")
            .field("method", method)
            .field("path", path)
            .field("authorization", &authorization.map(|_| "[redacted]"))
            .field("key", &key.map(|_| "[redacted]"))
            .field("body", &format_args!("{} bytes", body.len()))
            .finish()
    }
}

/// The answer to an [`EdgeRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeAnswer {
    /// The status.
    pub status: u16,
    /// The body, as JSON.
    pub body: String,
    /// The headers to send with it, beside the content type. They tell a
    /// client whether the message ran (`rustnative_server::deferred`): by
    /// itself a `500` says that it may be sent again.
    pub headers: Vec<(&'static str, String)>,
}

impl EdgeAnswer {
    const fn new(status: u16, body: String) -> Self {
        Self { status, body, headers: Vec::new() }
    }

    fn error(status: u16, message: &str) -> Self {
        Self::new(status, serde_json::json!({ "error": message }).to_string())
    }

    /// Marks it as the answer to a message that ran, and was answered
    /// `first` when it did.
    fn ran(mut self, first: u16) -> Self {
        self.headers.extend([(REPLAYED, "1".to_owned()), (FIRST_STATUS, first.to_string())]);
        self
    }
}

/// Answers one request for an actor. `backend` also reads alarms and keeps
/// notes ([`AlarmClock`]). A message goes through only if `authorize` allows
/// it.
///
/// It waits on the calling thread until the request is answered: an edge
/// host runs one request in one instance.
pub fn answer<A>(
    backend: &Arc<dyn AlarmClock>,
    prefix: &str,
    request: &EdgeRequest<'_>,
    authorize: &Authorize,
) -> EdgeAnswer
where
    A: Actor,
    A::Message: DeserializeOwned,
    A::Reply: Serialize,
{
    rustnative_server::serverless::block_on(answered::<A>(backend, prefix, request, authorize))
}

async fn answered<A>(
    backend: &Arc<dyn AlarmClock>,
    prefix: &str,
    request: &EdgeRequest<'_>,
    authorize: &Authorize,
) -> EdgeAnswer
where
    A: Actor,
    A::Message: DeserializeOwned,
    A::Reply: Serialize,
{
    let (id, action) = match path::actor(request.path, prefix) {
        ActorPath::Actor { id, action } => (id, action),
        ActorPath::Refused => return EdgeAnswer::error(400, "not an actor id"),
        ActorPath::Elsewhere => return EdgeAnswer::error(404, "not an actor path"),
    };
    let id = id.as_str();
    if request.method != "POST" {
        return EdgeAnswer::error(405, "actors take POST");
    }
    let answered = match action.as_deref() {
        None => {
            match authorize(id, request.authorization) {
                Ok(true) => {}
                Ok(false) => return EdgeAnswer::error(403, "not allowed to message this actor"),
                Err(error) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-durable: who may message actor {id:?} could not be found \
                         out, so a message did not reach it: {error}"
                    ));
                    return EdgeAnswer::error(503, "try again later");
                }
            }
            let Ok(message) = serde_json::from_slice::<A::Message>(request.body) else {
                return EdgeAnswer::error(400, "not a message this actor takes");
            };
            match request.key {
                Some(key) if replay::is_key(key) => {
                    once::<A>(backend, id, message, key, request.body).await
                }
                Some(_) => return EdgeAnswer::error(400, "the idempotency key is not valid"),
                None => plain::<A>(backend, id, message).await,
            }
        }
        Some("alarm") => alarm::<A>(backend, id).await,
        Some(_) => return EdgeAnswer::error(404, "no such actor action"),
    };
    answered.unwrap_or_else(|failure| EdgeAnswer::error(503, &failure.to_string()))
}

/// An instance of the actor handles `message`: the answer, and whether the
/// reply can be given again.
async fn handle<A>(
    id: &str,
    storage: &Storage,
    message: A::Message,
) -> Result<(EdgeAnswer, bool), StorageError>
where
    A: Actor,
    A::Reply: Serialize,
{
    let context = ActorContext::new(id.to_owned(), storage.clone());
    let mut actor = A::start(id, storage).await?;
    let reply = actor.handle(message, &context).await;
    Ok(match serde_json::to_string(&reply) {
        Ok(reply) => {
            let kept = reply.len() <= REPLY_BYTES;
            (EdgeAnswer::new(200, reply), kept)
        }
        Err(failure) => {
            rustnative_core::log::error(&format!(
                "rustnative-durable: actor {id:?} handled a message, but its reply cannot be \
                 written: {}",
                rustnative_core::log::json_error(&failure)
            ));
            let error = "the message was handled, but its reply cannot be written";
            (EdgeAnswer::error(500, error).ran(500), false)
        }
    })
}

/// [`handle`]s `message`, which has no key: each of its writes is stored by
/// itself.
async fn plain<A>(
    backend: &Arc<dyn AlarmClock>,
    id: &str,
    message: A::Message,
) -> Result<EdgeAnswer, StorageError>
where
    A: Actor,
    A::Reply: Serialize,
{
    replay::recover(backend.as_ref(), id).await?;
    let storage = Storage::new(Arc::clone(backend).as_backend(), id);
    Ok(handle::<A>(id, &storage, message).await?.0)
}

/// [`handle`]s `message` unless `key` has run; what it does is stored with
/// the key and the answer, all or nothing.
async fn once<A>(
    backend: &Arc<dyn AlarmClock>,
    id: &str,
    message: A::Message,
    key: &str,
    body: &[u8],
) -> Result<EdgeAnswer, StorageError>
where
    A: Actor,
    A::Reply: Serialize,
{
    let key = &replay::name(key);
    let record = replay::recover(backend.as_ref(), id).await?;
    let digest = rustnative_server::deferred::fingerprint("POST", id, "", body);
    if let Some(kept) = replay::kept(backend.as_ref(), id, key).await? {
        return Ok(kept.answer(&digest));
    }
    let held = Arc::new(Held::new(Arc::clone(backend)));
    held.hold();
    let (mut answer, whole) = handle::<A>(id, &Storage::new(held.clone(), id), message).await?;
    let reply = whole.then(|| answer.body.clone());
    let kept = replay::Kept::new(digest, answer.status, reply);
    let now = WallClock::SYSTEM.now_i64();
    // A task the handler left behind runs while this is stored.
    let effect = held.take();
    let forgot = replay::commit(backend.as_ref(), id, record, key, kept, effect, now)
        .await
        .inspect_err(|failure| {
            rustnative_core::log::error(&format!(
                "rustnative-durable: what a message with a key did to actor {id:?} was not \
                 stored, nor its answer; it may be sent again ({failure})"
            ));
        })?;
    if forgot {
        answer.headers.push((FORGOT, "1".to_owned()));
    }
    Ok(answer)
}

/// Runs the actor's alarm, if it is due. It is cleared only after it has been
/// handled, and only if the actor did not set another meanwhile: an error
/// leaves it for the scheduler's next call.
async fn alarm<A: Actor>(
    backend: &Arc<dyn AlarmClock>,
    id: &str,
) -> Result<EdgeAnswer, StorageError> {
    replay::recover(backend.as_ref(), id).await?;
    let due = backend.due_alarm(id, WallClock::SYSTEM.now_i64()).await?;
    if let Some(at) = due {
        let storage = Storage::new(Arc::clone(backend).as_backend(), id);
        let context = ActorContext::new(id.to_owned(), storage.clone());
        let mut actor = A::start(id, &storage).await?;
        actor.alarm(&context).await;
        backend.finish_alarm(id, at).await?;
    }
    Ok(EdgeAnswer::new(200, serde_json::json!({ "fired": due.is_some() }).to_string()))
}

/// A [`Backend`] whose alarms the adapter can read, and in which it keeps
/// notes: an alarm that is due is handled, then cleared, so it fires at least
/// once.
///
/// **What a host's store must give**, so that a message with an idempotency
/// key takes effect once
/// ([module documentation](self#a-message-with-a-key)):
///
/// - One write ([`Self::note`]) is stored whole and durably before it
///   returns, or not at all. One that reports an error after all is found by
///   the next request.
/// - Requests for one actor run one at a time, and each sees what the one
///   before it wrote.
/// - A limit on the size of one value is a limit on what one such message can
///   write. The store must refuse a larger one, not shorten it.
/// - What it takes inside a note it must also take by itself, under its own
///   name: a copy that is refused for good stops the actor, which then answers
///   `503` to every request, its alarm's too. A limit on the length of a name
///   is such a limit: keep ids, and the keys an actor stores under, below it.
#[async_trait::async_trait]
pub trait AlarmClock: Backend {
    /// The time `actor`'s alarm is set for, if it is due at `now`.
    ///
    /// # Errors
    ///
    /// The store could not be read, or the stored time is not a time.
    async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, StorageError>;

    /// Clears `actor`'s alarm, if it is still the one set for `at`.
    ///
    /// # Errors
    ///
    /// The store refused.
    async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError>;

    /// The note `name` the adapter keeps of `actor`, apart from the actor's
    /// own values, or `None`.
    ///
    /// # Errors
    ///
    /// The store could not be read.
    async fn noted(&self, actor: &str, name: &str) -> Result<Option<String>, StorageError>;

    /// Stores the note `name` of `actor`; `None` deletes it, if it is there.
    /// `name` is empty, or 64 hexadecimal digits.
    ///
    /// # Errors
    ///
    /// The store refused.
    async fn note(&self, actor: &str, name: &str, note: Option<&str>) -> Result<(), StorageError>;

    /// This, as a plain backend.
    fn as_backend(self: Arc<Self>) -> Arc<dyn Backend>;
}

/// Actors' storage in the edge host's key-value store. What the host could
/// not read or write is an error, never an empty state.
pub struct KvBackend;

impl From<kv::KvError> for StorageError {
    fn from(error: kv::KvError) -> Self {
        Self(error.into())
    }
}

#[async_trait::async_trait]
impl Backend for KvBackend {
    async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError> {
        kv::get(&format!("actor/{actor}/{key}"))?
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|_| StorageError(format!("the value at {key:?} is not text").into()))
            })
            .transpose()
    }

    async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError> {
        Ok(kv::set(&format!("actor/{actor}/{key}"), value.as_bytes())?)
    }

    async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
        Ok(kv::set(&format!("alarm/{actor}"), at.to_string().as_bytes())?)
    }
}

#[async_trait::async_trait]
impl AlarmClock for KvBackend {
    async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, StorageError> {
        let Some(bytes) = kv::get(&format!("alarm/{actor}"))? else { return Ok(None) };
        let at = String::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| StorageError(format!("the alarm of {actor:?} is not a time").into()))?;
        Ok((at <= now).then_some(at))
    }

    async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
        // ponytail: a read then a delete; the host routes one request per
        // actor id at a time, so nothing sets the alarm in between.
        if self.due_alarm(actor, i64::MAX).await? == Some(at) {
            kv::delete(&format!("alarm/{actor}"))?;
        }
        Ok(())
    }

    async fn noted(&self, actor: &str, name: &str) -> Result<Option<String>, StorageError> {
        kv::get(&note_key(actor, name))?
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|_| StorageError(format!("the note {name:?} is not text").into()))
            })
            .transpose()
    }

    async fn note(&self, actor: &str, name: &str, note: Option<&str>) -> Result<(), StorageError> {
        let key = note_key(actor, name);
        match note {
            Some(note) => kv::set(&key, note.as_bytes())?,
            None => kv::delete(&key)?,
        }
        Ok(())
    }

    fn as_backend(self: Arc<Self>) -> Arc<dyn Backend> {
        self
    }
}

/// Where a note is: an actor id holds no `/`, so no two share a key.
fn note_key(actor: &str, name: &str) -> String {
    if name.is_empty() { format!("replay/{actor}") } else { format!("replay/{actor}/{name}") }
}

/// Serves actor type `A` for this run's one request (WAGI): the request
/// from the CGI variables and standard input, the reply on standard
/// output. Each message must pass `authorize`.
#[cfg(target_os = "wasi")]
#[must_use = "the process ends with this code"]
pub fn serve<A>(prefix: &str, authorize: &Authorize) -> std::process::ExitCode
where
    A: Actor,
    A::Message: DeserializeOwned,
    A::Reply: Serialize,
{
    use std::io::{Read, Write};
    let method = std::env::var("REQUEST_METHOD").unwrap_or_default();
    let path = path::requested();
    let authorization = std::env::var("HTTP_AUTHORIZATION").ok();
    // One that is not text is a key all the same, and none that is taken.
    let key =
        std::env::var_os("HTTP_IDEMPOTENCY_KEY").map(|key| key.to_string_lossy().into_owned());
    let mut body = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut body);
    let backend: Arc<dyn AlarmClock> = Arc::new(KvBackend);
    let request = EdgeRequest {
        method: &method,
        path: &path,
        authorization: authorization.as_deref(),
        key: key.as_deref(),
        body: &body,
    };
    let EdgeAnswer { status, body, headers } = answer::<A>(&backend, prefix, &request, authorize);
    let headers: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    let mut out = std::io::stdout().lock();
    let _ = write!(
        out,
        "Status: {status}\r\ncontent-type: application/json\r\ncache-control: no-store\r\n{headers}\r\n{body}"
    );
    let _ = out.flush();
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError};
    use rustnative_data::{Endpoint, HttpClient, MutationError};
    use rustnative_server::serverless::block_on;

    use super::*;

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, String>>);

    #[async_trait::async_trait]
    impl Backend for Memory {
        async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, StorageError> {
            Ok(self.0.lock().unwrap().get(&format!("{actor}/{key}")).cloned())
        }
        async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), StorageError> {
            self.0.lock().unwrap().insert(format!("{actor}/{key}"), value.to_owned());
            Ok(())
        }
        async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
            self.0.lock().unwrap().insert(format!("alarm/{actor}"), at.to_string());
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl AlarmClock for Memory {
        async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, StorageError> {
            let map = self.0.lock().unwrap();
            Ok(map
                .get(&format!("alarm/{actor}"))
                .and_then(|at| at.parse::<i64>().ok())
                .filter(|at| *at <= now))
        }
        async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), StorageError> {
            let mut map = self.0.lock().unwrap();
            if map.get(&format!("alarm/{actor}")) == Some(&at.to_string()) {
                map.remove(&format!("alarm/{actor}"));
            }
            Ok(())
        }
        async fn noted(&self, actor: &str, name: &str) -> Result<Option<String>, StorageError> {
            Ok(self.0.lock().unwrap().get(&format!("replay/{actor}/{name}")).cloned())
        }
        async fn note(
            &self,
            actor: &str,
            name: &str,
            note: Option<&str>,
        ) -> Result<(), StorageError> {
            let key = format!("replay/{actor}/{name}");
            let mut map = self.0.lock().unwrap();
            match note {
                Some(note) => map.insert(key, note.to_owned()),
                None => map.remove(&key),
            };
            Ok(())
        }
        fn as_backend(self: Arc<Self>) -> Arc<dyn Backend> {
            self
        }
    }

    struct Counter(u32);

    #[async_trait::async_trait]
    impl Actor for Counter {
        type Message = u32;
        type Reply = u32;
        async fn start(_: &str, storage: &Storage) -> Result<Self, StorageError> {
            Ok(Self(storage.get("count").await?.unwrap_or_default()))
        }
        async fn handle(&mut self, add: u32, context: &ActorContext) -> u32 {
            self.0 += add;
            context.storage().put("count", &self.0).await.unwrap();
            context.set_alarm(std::time::Duration::ZERO).await.unwrap();
            self.0
        }
        async fn alarm(&mut self, context: &ActorContext) {
            context.storage().put("count", &0).await.unwrap();
        }
    }

    fn post<'a>(path: &'a str, body: &'a [u8]) -> EdgeRequest<'a> {
        EdgeRequest { method: "POST", path, authorization: Some("Bearer ada"), key: None, body }
    }

    #[test]
    fn a_request_prints_no_authorization_key_or_body() {
        let request = EdgeRequest { key: Some("k-1"), ..post("/actors/a", b"\"Eve\"") };
        let printed = format!("{request:?}");
        assert!(printed.contains("/actors/a") && printed.contains("[redacted]"), "{printed}");
        assert!(printed.contains("5 bytes"), "{printed}");
        for hidden in ["ada", "k-1", "Eve", "69"] {
            assert!(!printed.contains(hidden), "{hidden}: {printed}");
        }
    }

    /// The status and the body of an answer.
    fn asked<A>(
        backend: &Arc<dyn AlarmClock>,
        prefix: &str,
        request: &EdgeRequest<'_>,
        authorize: &Authorize,
    ) -> (u16, String)
    where
        A: Actor,
        A::Message: DeserializeOwned,
        A::Reply: Serialize,
    {
        let EdgeAnswer { status, body, .. } = answer::<A>(backend, prefix, request, authorize);
        (status, body)
    }

    #[allow(clippy::unnecessary_wraps, reason = "an `Authorize`")]
    fn ada_only(_: &str, authorization: Option<&str>) -> Result<bool, AppError> {
        Ok(authorization == Some("Bearer ada"))
    }

    #[test]
    fn each_request_is_an_instance_that_finds_its_storage() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let ask = |path, body| asked::<Counter>(&backend, "/actors/", &post(path, body), &ada_only);
        assert_eq!(ask("/actors/a", b"2"), (200, "2".into()));
        assert_eq!(ask("/actors/a", b"3"), (200, "5".into()));
        assert_eq!(ask("/actors/b", b"1"), (200, "1".into()));
        assert_eq!(ask("/actors/a/alarm", b"").1, r#"{"fired":true}"#);
        assert_eq!(ask("/actors/a/alarm", b"").1, r#"{"fired":false}"#);
        assert_eq!(ask("/actors/a", b"1"), (200, "1".into()));
        let get = EdgeRequest { method: "GET", ..post("/actors/a", b"") };
        assert_eq!(asked::<Counter>(&backend, "/actors/", &get, &ada_only).0, 405);
        assert_eq!(ask("/actors/a", br#""x""#).0, 400);
    }

    /// Counts, and replies with what JSON cannot hold: a map whose keys are
    /// tuples.
    struct Unwritable;

    #[async_trait::async_trait]
    impl Actor for Unwritable {
        type Message = u32;
        type Reply = HashMap<(u32, u32), u32>;
        async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
            Ok(Self)
        }
        async fn handle(&mut self, add: u32, context: &ActorContext) -> Self::Reply {
            context.storage().put("count", &add).await.unwrap();
            HashMap::from([((add, add), add)])
        }
    }

    // L8-F7 (sibling): the requester was told 200 and `null`.
    #[test]
    fn a_reply_that_cannot_be_written_is_an_error_not_a_null() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let ask =
            |body| asked::<Unwritable>(&backend, "/actors/", &post("/actors/a", body), &ada_only);
        let (status, reply) = ask(b"2");
        assert_eq!(status, 500, "{reply}");
        assert!(reply.contains("was handled"), "{reply}");
        assert_eq!(block_on(backend.get("a", "count")).unwrap().as_deref(), Some("2"));
    }

    /// An edge host in front of [`Unwritable`], counting what it is sent.
    struct EdgeHost(Arc<dyn AlarmClock>, Mutex<u32>);

    #[async_trait::async_trait]
    impl HttpService for EdgeHost {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
            *self.1.lock().unwrap() += 1;
            let message = post("/actors/a", b"2");
            assert!(request.url().ends_with(message.path), "{}", request.url());
            // Each request is an instance, with a runtime of its own.
            let run = || answer::<Unwritable>(&self.0, "/actors/", &message, &ada_only);
            let EdgeAnswer { status, body, headers } =
                std::thread::scope(|scope| scope.spawn(run).join()).unwrap();
            let headers = headers.into_iter().map(|(name, value)| (name.into(), value));
            Ok(HttpResponse::new(status, headers.collect(), body.into_bytes()))
        }
    }

    // A plain 500 means "not yet" to a mutation's handler: the message was
    // sent again, and ran again, until the mutation expired.
    #[tokio::test]
    async fn a_message_that_ran_is_not_sent_again_for_its_unwritable_reply() {
        const ADD: Endpoint<u32, ()> = Endpoint::post("actors/a");
        let host = Arc::new(EdgeHost(Arc::new(Memory::default()), Mutex::default()));
        let client = HttpClient::new(host.clone(), "https://edge.example.com/");
        let sent = ADD.write(&client, &[], Some(&2)).await;
        assert!(matches!(sent, Err(MutationError::OutcomeUnknown(_))), "{sent:?}");
        assert_eq!(*host.1.lock().unwrap(), 1);
    }

    // L9-F35: a message from a requester the application refuses reaches
    // no actor.
    #[test]
    fn a_refused_requester_reaches_no_actor() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let stranger = EdgeRequest { authorization: Some("Bearer eve"), ..post("/actors/a", b"5") };
        assert_eq!(asked::<Counter>(&backend, "/actors/", &stranger, &ada_only).0, 403);
        let anonymous = EdgeRequest { authorization: None, ..post("/actors/a", b"5") };
        assert_eq!(asked::<Counter>(&backend, "/actors/", &anonymous, &ada_only).0, 403);
        let ada = post("/actors/a", b"1");
        assert_eq!(asked::<Counter>(&backend, "/actors/", &ada, &ada_only), (200, "1".into()));
    }

    // Found in review: with a yes and a no only, a database that was down made
    // a `403` of it, which a queued write takes as its last answer.
    #[test]
    fn a_requester_who_could_not_be_checked_reaches_no_actor_and_may_come_again() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let down = |_: &str, _: Option<&str>| Err("the tokens' database is down".into());
        let ada = post("/actors/a", b"5");
        let (status, body) = asked::<Counter>(&backend, "/actors/", &ada, &down);
        assert_eq!(status, 503);
        assert!(!body.contains("database"), "the reason is the log's: {body}");
        let next = post("/actors/a", b"1");
        assert_eq!(asked::<Counter>(&backend, "/actors/", &next, &ada_only), (200, "1".into()));
    }

    // U49 W1: who may ask, the storage and the alarm are of one actor,
    // however its id is spelled and whichever path the host gives.
    #[test]
    fn an_actor_is_the_same_one_however_its_id_is_sent() {
        let memory = Arc::new(Memory::default());
        let backend: Arc<dyn AlarmClock> = memory.clone();
        let for_whom = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&for_whom);
        let note = move |id: &str, _: Option<&str>| {
            noted.lock().unwrap().push(id.to_owned());
            Ok(true)
        };
        let ask = |variable: &str, value: &str, body: &[u8]| {
            let path = path::sent(|name| (name == variable).then(|| value.into()));
            asked::<Counter>(&backend, "/actors/", &post(&path, body), &note)
        };
        let raw = "X_RAW_PATH_INFO";
        for (id, spellings) in [
            ("café", ["/actors/caf%C3%A9", "/actors/%63af%c3%a9"]),
            ("a@b", ["/actors/a@b", "/actors/a%40b"]),
            ("a%2Fb", ["/actors/a%252Fb", "/actors/%61%252Fb"]),
        ] {
            let decoded = format!("/actors/{id}");
            assert_eq!(ask(raw, spellings[0], b"1"), (200, "1".into()), "{id}");
            assert_eq!(ask(raw, spellings[1], b"1"), (200, "2".into()), "{id}");
            assert_eq!(ask("PATH_INFO", &decoded, b"1"), (200, "3".into()), "{id}");
            assert_eq!(std::mem::take(&mut *for_whom.lock().unwrap()), [id; 3]);
            assert!(memory.0.lock().unwrap().contains_key(&format!("alarm/{id}")), "{id}");
            let alarm = format!("{}/alarm", spellings[1]);
            assert_eq!(ask(raw, &alarm, b"").1, r#"{"fired":true}"#, "{id}");
        }
        let stored = memory.0.lock().unwrap().clone();
        for refused in ["a%2Fb", "", "a%", "%FF", "a%0Ab", "a%00", "/alarm"] {
            let (status, body) = ask(raw, &format!("/actors/{refused}"), b"1");
            assert_eq!(status, 400, "{refused:?}: {body}");
        }
        // A host that gives only the decoded path has lost that it was
        // `%2F`: no actor takes that message either.
        assert_eq!(ask("PATH_INFO", "/actors/a/b", b"1").0, 404);
        assert_eq!(*memory.0.lock().unwrap(), stored);
        assert!(for_whom.lock().unwrap().is_empty(), "refused before anyone is asked");
    }

    struct Unreadable;

    #[async_trait::async_trait]
    impl Backend for Unreadable {
        async fn get(&self, _: &str, _: &str) -> Result<Option<String>, StorageError> {
            Err(StorageError("the disk is busy".into()))
        }
        async fn put(&self, _: &str, _: &str, _: &str) -> Result<(), StorageError> {
            panic!("an actor that could not read its state wrote it")
        }
        async fn set_alarm(&self, _: &str, _: i64) -> Result<(), StorageError> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl AlarmClock for Unreadable {
        async fn due_alarm(&self, _: &str, _: i64) -> Result<Option<i64>, StorageError> {
            Ok(Some(0))
        }
        async fn finish_alarm(&self, _: &str, _: i64) -> Result<(), StorageError> {
            panic!("an alarm whose actor could not start was cleared")
        }
        async fn noted(&self, _: &str, _: &str) -> Result<Option<String>, StorageError> {
            Err(StorageError("the disk is busy".into()))
        }
        async fn note(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), StorageError> {
            panic!("a note that could not be read was written")
        }
        fn as_backend(self: Arc<Self>) -> Arc<dyn Backend> {
            self
        }
    }

    // L9-F30: unreadable storage is an error, not an empty state that the
    // next write would overwrite.
    #[test]
    fn unreadable_storage_starts_no_instance() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Unreadable);
        let (status, body) =
            asked::<Counter>(&backend, "/actors/", &post("/actors/a", b"1"), &ada_only);
        assert_eq!(status, 503, "{body}");
        assert!(body.contains("busy"), "{body}");
        // I2 (U14 review): its due alarm is kept, not cleared before the
        // actor could start (`finish_alarm` panics if it is called).
        let (status, body) =
            asked::<Counter>(&backend, "/actors/", &post("/actors/a/alarm", b""), &ada_only);
        assert_eq!(status, 503, "{body}");
    }

    // L9-F30: the same through the host's own store. A native build has no
    // host, and answers as one that fails: -2 to every call.
    #[test]
    fn a_host_that_fails_to_read_starts_no_instance() {
        let backend: Arc<dyn AlarmClock> = Arc::new(KvBackend);
        for path in ["/actors/a", "/actors/a/alarm"] {
            let (status, body) =
                asked::<Counter>(&backend, "/actors/", &post(path, b"1"), &ada_only);
            assert_eq!(status, 503, "{path}: {body}");
            assert!(body.contains("key-value store"), "{path}: {body}");
        }
        block_on(async {
            assert!(KvBackend.put("a", "count", "1").await.is_err());
            assert!(KvBackend.set_alarm("a", 0).await.is_err());
            assert!(KvBackend.finish_alarm("a", 0).await.is_err());
            assert!(KvBackend.noted("a", "k").await.is_err(), "not a message that never ran");
            assert!(KvBackend.note("a", "k", Some("{}")).await.is_err());
            assert!(KvBackend.note("a", "k", None).await.is_err());
        });
    }

    // I2 (U14 review): an alarm the actor sets again while handling the
    // due one is kept.
    #[test]
    fn an_alarm_set_again_while_handling_is_kept_on_the_edge() {
        let memory = Arc::new(Memory::default());
        block_on(async {
            memory.set_alarm("a", 0).await.unwrap();
            memory.put("a", "count", "1").await.unwrap();
        });
        let backend: Arc<dyn AlarmClock> = memory.clone();
        let request = post("/actors/a/alarm", b"");
        assert_eq!(
            asked::<Rearms>(&backend, "/actors/", &request, &ada_only).1,
            r#"{"fired":true}"#
        );
        assert!(memory.0.lock().unwrap().contains_key("alarm/a"), "the new alarm is kept");
    }

    struct Rearms;

    #[async_trait::async_trait]
    impl Actor for Rearms {
        type Message = ();
        type Reply = ();
        async fn start(_: &str, _: &Storage) -> Result<Self, StorageError> {
            Ok(Self)
        }
        async fn handle(&mut self, (): (), _: &ActorContext) {}
        async fn alarm(&mut self, context: &ActorContext) {
            context.set_alarm(std::time::Duration::from_secs(3600)).await.unwrap();
        }
    }
}
