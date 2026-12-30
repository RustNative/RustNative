//! Sync over HTTP: the client adapter over the core `HttpService` (so the
//! Windows application syncs through `WinHttp`), and — with the `server`
//! feature — the endpoints on a `rustnative_server` application:
//! `POST /_sync/push`, `POST /_sync/pull`, and `POST /_sync/wait`, a long
//! poll of one collection that answers as soon as the principal has
//! something new to read there (server push without a socket).
//!
//! Every body, asked and answered, is `{"format": 1, "body": …}`
//! ([`FORMAT`]): an application and a server from different releases talk to
//! each other. Either end refuses another number before it reads the rest;
//! the server does with a `415`, having stored nothing.

use rustnative_core::format::{OtherFormat, check};
use rustnative_core::secret::Secret;
use rustnative_core::{HttpRequest, HttpService, Method};

use crate::replica::{Pull, PullReply, Push, PushReply, SyncError, SyncTransport, Wait, Waited};

/// The format of the `/_sync/*` bodies, asked and answered
/// (`docs/formats.md`). A collection's own schema is
/// [`Pull::version`](crate::replica::Pull::version).
pub const FORMAT: u64 = 1;

/// What the other end is said to have sent.
const BODY: &str = "the sync body";

/// Says that the other end sent format `found`.
const fn other(found: u64) -> OtherFormat {
    OtherFormat { what: BODY, found: Some(found), reads: FORMAT }
}

/// A body as it is sent.
#[derive(serde::Serialize, serde::Deserialize)]
struct Enveloped<T> {
    format: u64,
    body: T,
}

/// The client adapter.
pub struct HttpSync {
    http: std::sync::Arc<dyn HttpService>,
    base: String,
    /// One of them may be the access token.
    headers: Vec<(String, Secret<String>)>,
}

impl HttpSync {
    /// Syncs with the server at `base` through `http`, sending `headers`
    /// (`Authorization: Bearer …`) with each request.
    #[must_use]
    pub fn new(
        http: std::sync::Arc<dyn HttpService>,
        base: &str,
        headers: Vec<(String, String)>,
    ) -> Self {
        let headers = headers.into_iter().map(|(name, value)| (name, Secret::new(value))).collect();
        Self { http, base: base.trim_end_matches('/').to_owned(), headers }
    }

    async fn post<T: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
    ) -> Result<R, SyncError> {
        let body = serde_json::to_vec(&Enveloped { format: FORMAT, body })
            .map_err(|error| SyncError::Decode(error.to_string()))?;
        let mut request = HttpRequest::new(Method::Post, format!("{}{path}", self.base))
            .header("content-type", "application/json")
            .map_err(|error| SyncError::Unreachable(error.into()))?
            .body(body);
        for (name, value) in &self.headers {
            request = request
                .header(name.clone(), value.expose().clone())
                .map_err(|error| SyncError::Unreachable(error.into()))?;
        }
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|error| SyncError::Unreachable(error.into()))?;
        // What was asked is JSON, so it is the format that was refused.
        if response.status() == 415 {
            return Err(SyncError::Unreachable(
                format!(
                    "it does not read sync bodies in format {FORMAT}, which this program writes: \
                 update the older of the two"
                )
                .into(),
            ));
        }
        if response.status() == 413 {
            return Err(SyncError::TooLarge);
        }
        if !(200..300).contains(&response.status()) {
            return Err(SyncError::Unreachable(
                format!("the server answered {}", response.status()).into(),
            ));
        }
        let answered = response.body_bytes();
        match serde_json::from_slice::<Enveloped<R>>(answered) {
            Ok(Enveloped { format: FORMAT, body }) => Ok(body),
            Ok(Enveloped { format, .. }) => Err(SyncError::Decode(other(format).to_string())),
            Err(error) => Err(SyncError::Decode(match check(BODY, answered, FORMAT) {
                Err(other) => other.to_string(),
                Ok(()) => rustnative_core::log::json_error(&error),
            })),
        }
    }

    /// Waits (up to the server's poll window) until `collection` has
    /// something newer than `since`, a sequence of server epoch `epoch`, for
    /// this principal to read. It answers at once when there is, or when the
    /// server is in another epoch: sync when the answer differs from what was
    /// asked, and wait again.
    ///
    /// # Errors
    ///
    /// The server is unreachable, or refused.
    pub async fn wait(
        &self,
        collection: &str,
        since: u64,
        epoch: u64,
    ) -> Result<Waited, SyncError> {
        self.post("/_sync/wait", &Wait { collection: collection.to_owned(), since, epoch }).await
    }
}

#[async_trait::async_trait]
impl SyncTransport for HttpSync {
    async fn push(&self, push: Push) -> Result<PushReply, SyncError> {
        self.post("/_sync/push", &push).await
    }

    async fn pull(&self, pull: Pull) -> Result<PullReply, SyncError> {
        self.post("/_sync/pull", &pull).await
    }
}

/// The server endpoints.
#[cfg(feature = "server")]
pub mod server {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use rustnative_core::panic::{catch, panic_message};
    use rustnative_server::auth::Principal;
    use rustnative_server::handler::{Guarded, MethodRouter};
    use rustnative_server::{
        FromRequest, Json, RequestContext, RequestScope, ServerApp, ServerError, post,
    };

    use super::{BODY, Enveloped, FORMAT, OtherFormat, check, other};
    use crate::replica::{Pull, Push, SyncError, SyncServer, Wait};

    /// What a request's envelope holds.
    struct Asked<T>(T);

    impl<T: serde::de::DeserializeOwned> FromRequest for Asked<T> {
        fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
            let refused = |other: OtherFormat| {
                ServerError::new(http::StatusCode::UNSUPPORTED_MEDIA_TYPE, other.to_string())
            };
            match Json::<Enveloped<T>>::from_request(request) {
                Ok(Json(Enveloped { format: FORMAT, body })) => Ok(Self(body)),
                Ok(Json(Enveloped { format, .. })) => Err(refused(other(format))),
                Err(error) => {
                    check(BODY, request.body(), FORMAT).map_err(refused)?;
                    Err(error)
                }
            }
        }
    }

    /// An answer in its envelope.
    fn answered<T>(body: T) -> Json<Enveloped<T>> {
        Json(Enveloped { format: FORMAT, body })
    }

    /// How long a wait that nothing answers lasts.
    const WINDOW: Duration = Duration::from_secs(25);

    /// Runs `work` with the server on a thread that may block, as a
    /// database's does, unless `scope`'s request ended before it began.
    async fn with<T: Send + 'static>(
        sync: &Arc<Mutex<SyncServer>>,
        scope: RequestScope,
        work: impl FnOnce(&mut SyncServer) -> Result<T, SyncError> + Send + 'static,
    ) -> Result<T, ServerError> {
        let sync = Arc::clone(sync);
        let done = tokio::task::spawn_blocking(move || {
            // Not left to Tokio, whose error holds the panic and drops it
            // wherever that is dropped.
            catch(false, || {
                let mut server = sync.lock().unwrap_or_else(PoisonError::into_inner);
                if scope.is_cancelled() {
                    return Err(SyncError::Unreachable("the request ended".into()));
                }
                work(&mut server)
            })
        });
        let done = done
            .await
            .map_err(|error| ServerError::internal(error.to_string()))?
            .map_err(|payload| ServerError::internal(panic_message(&*payload)))?;
        // Nothing was stored, so it can be sent again.
        done.map_err(|error| {
            ServerError::new(http::StatusCode::SERVICE_UNAVAILABLE, error.to_string())
        })
    }

    /// Adds the sync endpoints to `app`, each guarded by `guard`
    /// (`|router| router.signed_in::<User>()`). Each request is made
    /// as the request's `Principal<P>` (`401` without one), named by
    /// `identify` (the user's stable id), and the collection's
    /// [`Access`](crate::replica::Access) decides what it may read and
    /// write.
    #[must_use]
    pub fn mount<P: Clone + Send + Sync + 'static>(
        app: ServerApp,
        sync: &Arc<Mutex<SyncServer>>,
        guard: impl Fn(MethodRouter) -> MethodRouter<Guarded>,
        identify: impl Fn(&P) -> String + Send + Sync + 'static,
    ) -> ServerApp {
        let identify: Arc<dyn Fn(&P) -> String + Send + Sync> = Arc::new(identify);
        let (pushing, pulling, waiting) = (Arc::clone(sync), Arc::clone(sync), Arc::clone(sync));
        let (pusher, puller, waiter) = (Arc::clone(&identify), Arc::clone(&identify), identify);
        app.route(
            "/_sync/push",
            guard(post(
                move |Principal(principal): Principal<P>,
                      scope: RequestScope,
                      Asked(push): Asked<Push>| {
                    let (sync, who) = (Arc::clone(&pushing), pusher(&principal));
                    async move {
                        with(&sync, scope, move |server| server.push(&who, push))
                            .await
                            .map(answered)
                    }
                },
            )),
        )
        .route(
            "/_sync/pull",
            guard(post(
                move |Principal(principal): Principal<P>,
                      scope: RequestScope,
                      Asked(pull): Asked<Pull>| {
                    let (sync, who) = (Arc::clone(&pulling), puller(&principal));
                    async move {
                        with(&sync, scope, move |server| server.pull(&who, &pull))
                            .await
                            .map(answered)
                    }
                },
            )),
        )
        .route(
            "/_sync/wait",
            guard(post(
                move |Principal(principal): Principal<P>,
                      scope: RequestScope,
                      Asked(wait): Asked<Wait>| {
                    let (sync, who) = (Arc::clone(&waiting), waiter(&principal));
                    async move {
                        let until = tokio::time::Instant::now() + WINDOW;
                        // Before the first look, so no write falls between.
                        let (whose, collection) = (who.clone(), wait.collection.clone());
                        let mut written = with(&sync, scope.clone(), move |server| {
                            Ok(server.subscribe(&whose, &collection))
                        })
                        .await?;
                        loop {
                            let (who, asked) = (who.clone(), wait.clone());
                            let newest = with(&sync, scope.clone(), move |server| {
                                server.newest(&who, &asked)
                            })
                            .await?;
                            if newest.epoch != wait.epoch || newest.sequence != wait.since {
                                return Ok(answered(newest));
                            }
                            let heard = match &mut written {
                                Some(written) => {
                                    tokio::time::timeout_at(until, written.changed()).await
                                }
                                // Not served: nothing will be written.
                                None => {
                                    tokio::time::timeout_at(until, std::future::pending()).await
                                }
                            };
                            // The window closed, or the server was replaced:
                            // the replica finds the new epoch by its next one.
                            if !matches!(heard, Ok(Ok(()))) {
                                return Ok::<_, ServerError>(answered(newest));
                            }
                        }
                    }
                },
            )),
        )
    }
}
