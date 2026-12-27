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
//! - **A message runs once per request, and has no key**: sent again, it runs
//!   again. So `503` means that no message ran, and may be sent again. `500`
//!   means that it ran and its reply cannot be written; [`answer_headers`]
//!   then mark the answer as one to a write that ran, and `Endpoint::write`
//!   and the service worker do not send it again.
//! - **Who may ask**: every message passes the application's [`Authorize`]
//!   check first, with the actor id and the request's `Authorization`
//!   header; a refused request is `403` and reaches no actor.
//! - **Instances**: each request starts an instance from storage, handles
//!   its one message, and ends — the instance lives as long as the request,
//!   which is what an edge host guarantees. Storage that cannot be read is
//!   `503`, never an empty state.
//! - **Storage**: the host's key-value store ([`KvBackend`], on `wasm32-wasip1`, through the
//!   `rn_kv` import): `actor/{id}/{key}` for values, `alarm/{id}` for the
//!   alarm. On a provider, its per-object storage takes the same three
//!   operations.
//! - **Alarms**: the host's scheduler calls `POST {prefix}{id}/alarm`; the
//!   alarm runs if it is due, and is cleared once handled: at least once
//!   (a crash between handling and clearing runs it again on the next
//!   call). It needs no credentials: it runs nothing that is not due.
//!
//! [`answer`] is the adapter over any [`Backend`], so the same actor code
//! is exercised natively and on the edge.

use std::sync::Arc;

use rustnative_server::serverless::kv;
use rustnative_server::serverless::path::{self, ActorPath};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::actor::{Actor, ActorContext, Backend, Storage};
use crate::clock::WallClock;

/// Who may send a message to an actor: given the actor id and the
/// request's `Authorization` header, whether the request may go through.
pub type Authorize = dyn Fn(&str, Option<&str>) -> bool;

/// One request for an actor.
#[derive(Debug, Clone, Copy)]
pub struct EdgeRequest<'a> {
    /// The method.
    pub method: &'a str,
    /// The path as it was sent, percent-encoded ([`path::sent`]).
    pub path: &'a str,
    /// The `Authorization` header, if any.
    pub authorization: Option<&'a str>,
    /// The body.
    pub body: &'a [u8],
}

/// The headers of an [`answer`] of `status`. They tell the clients that look
/// at them (`rustnative_server::deferred`) not to send a message again that
/// has run: by itself a `500` says to them that it may.
#[must_use]
pub const fn answer_headers(status: u16) -> &'static [(&'static str, &'static str)] {
    use rustnative_server::deferred::{FIRST_STATUS, REPLAYED};
    match status {
        500 => &[(REPLAYED, "1"), (FIRST_STATUS, "500")],
        _ => &[],
    }
}

/// Answers one request for an actor: its status and JSON body, to be sent
/// with its [`answer_headers`]. `backend`
/// must also implement alarm reads, through [`AlarmClock`]. A message goes
/// through only if `authorize` allows it.
///
/// It waits on the calling thread until the request is answered: an edge
/// host runs one request in one instance.
pub fn answer<A>(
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
    rustnative_server::serverless::block_on(answered::<A>(backend, prefix, request, authorize))
}

async fn answered<A>(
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
    let error =
        |status: u16, message: &str| (status, serde_json::json!({ "error": message }).to_string());
    let (id, action) = match path::actor(request.path, prefix) {
        ActorPath::Actor { id, action } => (id, action),
        ActorPath::Refused => return error(400, "not an actor id"),
        ActorPath::Elsewhere => return error(404, "not an actor path"),
    };
    let id = id.as_str();
    if request.method != "POST" {
        return error(405, "actors take POST");
    }
    let storage_backend: Arc<dyn Backend> = backend.clone().as_backend();
    let storage = Storage::new(storage_backend, id);
    let context = ActorContext::new(id.to_owned(), storage.clone());
    match action.as_deref() {
        None => {
            if !authorize(id, request.authorization) {
                return error(403, "not allowed to message this actor");
            }
            let Ok(message) = serde_json::from_slice::<A::Message>(request.body) else {
                return error(400, "not a message this actor takes");
            };
            let mut actor = match A::start(id, &storage).await {
                Ok(actor) => actor,
                Err(failure) => return error(503, &failure.to_string()),
            };
            let reply = actor.handle(message, &context).await;
            match serde_json::to_string(&reply) {
                Ok(reply) => (200, reply),
                Err(failure) => {
                    rustnative_core::log::error(&format!(
                        "rustnative-durable: actor {id:?} handled a message, but its reply cannot \
                         be written: {}",
                        rustnative_core::log::json_error(&failure)
                    ));
                    error(500, "the message was handled, but its reply cannot be written")
                }
            }
        }
        Some("alarm") => {
            // The alarm is cleared only after it has been handled, and only
            // if the actor did not set another meanwhile: a storage error
            // (503) leaves it for the scheduler's next call.
            let at = match backend.due_alarm(id, WallClock::SYSTEM.now_i64()).await {
                Ok(Some(at)) => at,
                Ok(None) => return (200, serde_json::json!({ "fired": false }).to_string()),
                Err(failure) => return error(503, &failure.to_string()),
            };
            let mut actor = match A::start(id, &storage).await {
                Ok(actor) => actor,
                Err(failure) => return error(503, &failure.to_string()),
            };
            actor.alarm(&context).await;
            if let Err(failure) = backend.finish_alarm(id, at).await {
                return error(503, &failure.to_string());
            }
            (200, serde_json::json!({ "fired": true }).to_string())
        }
        Some(_) => error(404, "no such actor action"),
    }
}

/// A [`Backend`] whose alarms the adapter can read: an alarm that is due
/// is handled, then cleared, so it fires at least once.
#[async_trait::async_trait]
pub trait AlarmClock: Backend {
    /// The time `actor`'s alarm is set for, if it is due at `now`.
    ///
    /// # Errors
    ///
    /// The store could not be read, or the stored time is not a time.
    async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, crate::StorageError>;

    /// Clears `actor`'s alarm, if it is still the one set for `at`.
    ///
    /// # Errors
    ///
    /// The store refused.
    async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), crate::StorageError>;

    /// This, as a plain backend.
    fn as_backend(self: Arc<Self>) -> Arc<dyn Backend>;
}

/// Actors' storage in the edge host's key-value store. What the host could
/// not read or write is an error, never an empty state.
pub struct KvBackend;

impl From<kv::KvError> for crate::StorageError {
    fn from(error: kv::KvError) -> Self {
        Self(error.to_string())
    }
}

#[async_trait::async_trait]
impl Backend for KvBackend {
    async fn get(&self, actor: &str, key: &str) -> Result<Option<String>, crate::StorageError> {
        kv::get(&format!("actor/{actor}/{key}"))?
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|_| crate::StorageError(format!("the value at {key:?} is not text")))
            })
            .transpose()
    }

    async fn put(&self, actor: &str, key: &str, value: &str) -> Result<(), crate::StorageError> {
        Ok(kv::set(&format!("actor/{actor}/{key}"), value.as_bytes())?)
    }

    async fn set_alarm(&self, actor: &str, at: i64) -> Result<(), crate::StorageError> {
        Ok(kv::set(&format!("alarm/{actor}"), at.to_string().as_bytes())?)
    }
}

#[async_trait::async_trait]
impl AlarmClock for KvBackend {
    async fn due_alarm(&self, actor: &str, now: i64) -> Result<Option<i64>, crate::StorageError> {
        let Some(bytes) = kv::get(&format!("alarm/{actor}"))? else { return Ok(None) };
        let at = String::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| crate::StorageError(format!("the alarm of {actor:?} is not a time")))?;
        Ok((at <= now).then_some(at))
    }

    async fn finish_alarm(&self, actor: &str, at: i64) -> Result<(), crate::StorageError> {
        // ponytail: a read then a delete; the host routes one request per
        // actor id at a time, so nothing sets the alarm in between.
        if self.due_alarm(actor, i64::MAX).await? == Some(at) {
            kv::delete(&format!("alarm/{actor}"))?;
        }
        Ok(())
    }

    fn as_backend(self: Arc<Self>) -> Arc<dyn Backend> {
        self
    }
}

/// Serves actor type `A` for this run's one request (WAGI): the request
/// from the CGI variables and standard input, the reply on standard
/// output. Each message must pass `authorize`.
#[cfg(target_os = "wasi")]
#[must_use]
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
    let mut body = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut body);
    let backend: Arc<dyn AlarmClock> = Arc::new(KvBackend);
    let request = EdgeRequest {
        method: &method,
        path: &path,
        authorization: authorization.as_deref(),
        body: &body,
    };
    let (status, reply) = answer::<A>(&backend, prefix, &request, authorize);
    let mut out = std::io::stdout().lock();
    let headers: String =
        answer_headers(status).iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    let _ = write!(
        out,
        "Status: {status}\r\ncontent-type: application/json\r\ncache-control: no-store\r\n{headers}\r\n{reply}"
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
    use crate::StorageError;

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
        EdgeRequest { method: "POST", path, authorization: Some("Bearer ada"), body }
    }

    fn ada_only(_: &str, authorization: Option<&str>) -> bool {
        authorization == Some("Bearer ada")
    }

    #[test]
    fn each_request_is_an_instance_that_finds_its_storage() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let ask =
            |path, body| answer::<Counter>(&backend, "/actors/", &post(path, body), &ada_only);
        assert_eq!(ask("/actors/a", b"2"), (200, "2".into()));
        assert_eq!(ask("/actors/a", b"3"), (200, "5".into()));
        assert_eq!(ask("/actors/b", b"1"), (200, "1".into()));
        assert_eq!(ask("/actors/a/alarm", b"").1, r#"{"fired":true}"#);
        assert_eq!(ask("/actors/a/alarm", b"").1, r#"{"fired":false}"#);
        assert_eq!(ask("/actors/a", b"1"), (200, "1".into()));
        let get = EdgeRequest { method: "GET", ..post("/actors/a", b"") };
        assert_eq!(answer::<Counter>(&backend, "/actors/", &get, &ada_only).0, 405);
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
            |body| answer::<Unwritable>(&backend, "/actors/", &post("/actors/a", body), &ada_only);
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
            let (status, reply) = std::thread::scope(|scope| scope.spawn(run).join()).unwrap();
            let headers = answer_headers(status).iter();
            let headers = headers.map(|(name, value)| ((*name).into(), (*value).into()));
            Ok(HttpResponse::new(status, headers.collect(), reply.into_bytes()))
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
        // What did not run may be sent again.
        assert_eq!(answer_headers(503), []);
    }

    // L9-F35: a message from a requester the application refuses reaches
    // no actor.
    #[test]
    fn a_refused_requester_reaches_no_actor() {
        let backend: Arc<dyn AlarmClock> = Arc::new(Memory::default());
        let stranger = EdgeRequest { authorization: Some("Bearer eve"), ..post("/actors/a", b"5") };
        assert_eq!(answer::<Counter>(&backend, "/actors/", &stranger, &ada_only).0, 403);
        let anonymous = EdgeRequest { authorization: None, ..post("/actors/a", b"5") };
        assert_eq!(answer::<Counter>(&backend, "/actors/", &anonymous, &ada_only).0, 403);
        let ada = post("/actors/a", b"1");
        assert_eq!(answer::<Counter>(&backend, "/actors/", &ada, &ada_only), (200, "1".into()));
    }

    // U49 W1: who may ask, the storage and the alarm are of one actor,
    // however its id is spelled and whichever path the host gives.
    #[test]
    fn an_actor_is_the_same_one_however_its_id_is_sent() {
        let memory = Arc::new(Memory::default());
        let backend: Arc<dyn AlarmClock> = memory.clone();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&asked);
        let note = move |id: &str, _: Option<&str>| {
            noted.lock().unwrap().push(id.to_owned());
            true
        };
        let ask = |variable: &str, value: &str, body: &[u8]| {
            let path = path::sent(|name| (name == variable).then(|| value.into()));
            answer::<Counter>(&backend, "/actors/", &post(&path, body), &note)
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
            assert_eq!(std::mem::take(&mut *asked.lock().unwrap()), [id; 3]);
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
        assert!(asked.lock().unwrap().is_empty(), "refused before anyone is asked");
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
            answer::<Counter>(&backend, "/actors/", &post("/actors/a", b"1"), &ada_only);
        assert_eq!(status, 503, "{body}");
        assert!(body.contains("busy"), "{body}");
        // I2 (U14 review): its due alarm is kept, not cleared before the
        // actor could start (`finish_alarm` panics if it is called).
        let (status, body) =
            answer::<Counter>(&backend, "/actors/", &post("/actors/a/alarm", b""), &ada_only);
        assert_eq!(status, 503, "{body}");
    }

    // L9-F30: the same through the host's own store. A native build has no
    // host, and answers as one that fails: -2 to every call.
    #[test]
    fn a_host_that_fails_to_read_starts_no_instance() {
        let backend: Arc<dyn AlarmClock> = Arc::new(KvBackend);
        for path in ["/actors/a", "/actors/a/alarm"] {
            let (status, body) =
                answer::<Counter>(&backend, "/actors/", &post(path, b"1"), &ada_only);
            assert_eq!(status, 503, "{path}: {body}");
            assert!(body.contains("key-value store"), "{path}: {body}");
        }
        block_on(async {
            assert!(KvBackend.put("a", "count", "1").await.is_err());
            assert!(KvBackend.set_alarm("a", 0).await.is_err());
            assert!(KvBackend.finish_alarm("a", 0).await.is_err());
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
            answer::<Rearms>(&backend, "/actors/", &request, &ada_only).1,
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
