//! The application: routes, state, middleware, and the security pipeline,
//! as a `tower::Service` — served on its own listener or mounted inside an
//! existing service.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::panic::Location;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use http_body_util::{BodyExt, Limited};
use rustnative_core::Route;
use rustnative_core::panic::{catch, catch_async, is_cancellation, panic_message};

use crate::body::{Body, into_body};
use crate::config::Secret;
use crate::handler::{Guarded, MethodRouter};
use crate::request::{RequestContext, TypeMap};
use crate::response::{IntoResponse, Response, ServerError};
use crate::scope::{RequestScope, ScopeGuard};
use crate::security::{
    CSRF_COOKIE, Cookie, CspNonce, CsrfToken, RateLimiter, Security, check_csrf, constant_time_eq,
    random_token, secure_headers,
};

/// Runs on each request for a route, before its handler: may attach values
/// (a session, a principal) or refuse the request.
///
/// Middleware that asks who is there (a cookie, the session, a value, the
/// address, a header) may be a guard, so a page behind it is not kept for
/// offline use unless its route says so
/// ([`MethodRouter::kept_on_device`]). [`turns_nobody_away`] is for one that
/// is none.
pub type Before = Arc<dyn Fn(&mut RequestContext) -> Result<(), ServerError> + Send + Sync>;

/// `middleware`, which asks who is there and refuses nobody for it: it attaches
/// a value, or notes something down. A page behind it counts as one that
/// everybody may open. The framework's own (`Sessions`, `Authentication`) are
/// so already.
///
/// That is a promise, and nobody can check it beforehand: around a guard, this
/// leaves the pages of those it lets in on their devices, for whoever is there
/// next. So put it around no middleware that answers one person otherwise than
/// another. The first time this one does (a redirect, or a `4xx` but for
/// `400` and `429`), the error log says so, and it counts as a guard from then
/// on, until the server starts again. What was kept before stays kept.
///
/// ```
/// use std::sync::Arc;
/// use rustnative_server::app::turns_nobody_away;
/// use rustnative_server::ServerApp;
///
/// #[derive(Clone)]
/// struct Theme(String);
///
/// let app = ServerApp::new().before(turns_nobody_away(Arc::new(|request| {
///     let theme = request.cookie("theme").unwrap_or("light").to_owned();
///     request.insert(Theme(theme));
///     Ok(())
/// })));
/// # drop(app);
/// ```
#[must_use]
pub fn turns_nobody_away(middleware: Before) -> Before {
    let broken = AtomicBool::new(false);
    vouched(move |request| {
        let outcome = middleware(request);
        if outcome.as_ref().is_err_and(turns_away) && !broken.swap(true, Ordering::Relaxed) {
            rustnative_core::log::error(
                "rustnative-server: middleware in `turns_nobody_away` turned somebody away: it \
                 counts as a guard from now on, and no page behind it is kept for offline use \
                 unless its route says `.kept_on_device()`",
            );
        }
        (outcome, !broken.load(Ordering::Relaxed))
    })
}

/// Whether `error` is an answer to one person and not to another.
fn turns_away(error: &ServerError) -> bool {
    let status = error.status();
    status.is_redirection()
        || status.is_client_error()
            && !matches!(status, StatusCode::BAD_REQUEST | StatusCode::TOO_MANY_REQUESTS)
}

/// [`turns_nobody_away`] for the framework's own middleware: a bearer token
/// that is not valid is refused, and says nothing about the pages.
pub(crate) fn asks_only(
    middleware: impl Fn(&mut RequestContext) -> Result<(), ServerError> + Send + Sync + 'static,
) -> Before {
    vouched(move |request| (middleware(request), true))
}

/// `middleware`, whose reads of the request count only where it says that it
/// may be a guard.
fn vouched(
    middleware: impl Fn(&mut RequestContext) -> (Result<(), ServerError>, bool) + Send + Sync + 'static,
) -> Before {
    Arc::new(move |request: &mut RequestContext| {
        let read = std::mem::take(&mut request.personal);
        let (outcome, open) = middleware(request);
        if open || read.read() {
            request.personal = read;
        }
        outcome
    })
}

/// Runs on every answer, once, just before it leaves: the handler's, a
/// refusal, the health and metrics pages, an asset, a `500` for a panic, a
/// `503` for a handler that took too long. It may change the response (add a
/// header, set a cookie). [`RequestContext::outcome`] says how the request
/// was answered.
///
/// It may see a request that no [`Before`] saw (one for no route, or over
/// the rate limit), so a value `Before` attaches may be missing:
///
/// ```
/// use std::sync::Arc;
/// use rustnative_server::app::After;
///
/// #[derive(Clone)]
/// struct Tenant(String);
///
/// let after: After = Arc::new(|request, response| {
///     let Some(Tenant(name)) = request.value::<Tenant>() else { return };
///     if let Ok(name) = name.parse() {
///         response.headers_mut().insert("x-tenant", name);
///     }
/// });
/// # drop(after);
/// ```
///
/// An answer that is an error (`4xx` or `5xx`) stays one: a status set to
/// anything else is put back. A success may be made an error. After an
/// [`Outcome::Interrupted`] request the handler may still be running, so do
/// not act on what it can still write through a value they share.
///
/// Middleware that panics makes the answer a `500`, and what the middleware
/// before it had put on the answer is lost with it, a session cookie
/// included. A deferred write is settled by what leaves here, not by what
/// its handler returned (`crate::deferred`).
///
/// A sign-out waits here for its turn to write. If that takes longer than
/// the deadline once more, the answer is a `503` and the middleware behind
/// it does not run. The person is then still signed in, unless the write had
/// begun: that is finished, and they are signed out.
///
/// Migration, 2026-12: it ran only after a handler had answered.
pub type After = Arc<dyn Fn(&RequestContext, &mut Response) + Send + Sync>;

/// What an [`After`] of the framework's own has still to wait for, and what it
/// does to the answer then. [`AppService::leave`] awaits it before the next
/// middleware, so waiting (for a turn to write) holds no thread.
#[derive(Clone)]
pub(crate) struct Later(Arc<std::sync::Mutex<Option<Waiting>>>);

type Waiting = Pin<Box<dyn Future<Output = Change> + Send>>;
type Change = Box<dyn FnOnce(&mut Response) + Send>;

impl Later {
    /// Has `response` wait for `work`, then changed by what that answers.
    /// Once for each middleware: a second one takes the place of the first.
    pub(crate) fn on<C: FnOnce(&mut Response) + Send + 'static>(
        response: &mut Response,
        work: impl Future<Output = C> + Send + 'static,
    ) {
        let work: Waiting = Box::pin(async move { Box::new(work.await) as Change });
        response.extensions_mut().insert(Self(Arc::new(std::sync::Mutex::new(Some(work)))));
    }

    async fn take_place(response: &mut Response) -> Result<(), ServerError> {
        let Some(Self(waiting)) = response.extensions_mut().remove() else { return Ok(()) };
        let waiting = waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let Some(waiting) = waiting else { return Ok(()) };
        let change = catch_async(waiting)
            .await
            .map_err(|_| ServerError::internal("a middleware panicked"))?;
        caught(|| {
            change(response);
            Ok(())
        })
    }
}

/// How a request was answered, for [`After`] middleware
/// ([`RequestContext::outcome`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// By its handler (whatever the status), the cache, or a page of the
    /// server's own (health, metrics, an asset).
    Answered,
    /// By a refusal; no handler ran.
    Refused,
    /// With the stored answer of the same deferred write
    /// (`crate::deferred`); no handler ran.
    Replayed,
    /// In place of the handler: by a `500` when it panicked, by a `503` when
    /// it took too long or the work it offloaded was dropped.
    Interrupted,
}

/// How an answer leaves (see [`AppService::leave`]).
struct Exit {
    outcome: Outcome,
    /// The page's script nonce; empty when no page was made.
    nonce: String,
    /// The forgery token to hand out.
    csrf: Option<String>,
    /// Name the owner of deferred writes on it.
    owner: bool,
    /// The owner before the handler ran, once that is known.
    came: Option<String>,
    /// The deferred write's key had been forgotten.
    forgot: bool,
    /// It keeps the headers it has (an asset).
    own_headers: bool,
    /// The deferred write it answers, to settle by what leaves.
    settle: Option<crate::deferred::Settle>,
}

impl Exit {
    const fn plain(outcome: Outcome) -> Self {
        Self {
            outcome,
            nonce: String::new(),
            csrf: None,
            owner: false,
            came: None,
            forgot: false,
            own_headers: false,
            settle: None,
        }
    }
}

/// Why a request reaches no route: the error it is answered with, and how
/// after-middleware is told that came about.
pub(crate) struct Unhandled(ServerError, Outcome);

impl From<ServerError> for Unhandled {
    fn from(error: ServerError) -> Self {
        Self(error, Outcome::Refused)
    }
}

/// The request as it was before its handler began, kept outside the task
/// that answers it. Whoever takes it sends the answer through
/// [`AppService::leave`], so an answer leaves once.
type Kept = std::sync::Mutex<Option<RequestContext>>;

fn take(kept: &Kept) -> Option<RequestContext> {
    kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// Runs a middleware; one that panics is a `500`, and one whose offloaded
/// work was dropped is a `503`.
pub(crate) fn caught(work: impl FnOnce() -> Result<(), ServerError>) -> Result<(), ServerError> {
    catch(false, work).unwrap_or_else(|payload| Err(panicked(&*payload, "a middleware panicked")))
}

/// The answer in place of what unwound with `payload`: a `500` that says
/// `what`, or a `503` where its offloaded work was dropped.
fn panicked(payload: &(dyn std::any::Any + Send), what: &str) -> ServerError {
    if is_cancellation(payload) {
        ServerError::new(StatusCode::SERVICE_UNAVAILABLE, panic_message(payload))
    } else {
        ServerError::internal(what)
    }
}

/// Makes `response` the answer to a `HEAD` request, which has no body
/// whatever its status is (RFC 9110 section 9.3.2).
pub(crate) fn without_body(response: &mut Response) {
    *response.body_mut() = Bytes::new();
    response.extensions_mut().remove::<crate::body::Streaming>();
}

/// Whether `response` gives the browser another session's cookie, or takes its
/// away.
fn sets_session(response: &Response) -> bool {
    let name = crate::security::cookie_name(crate::security::SESSION_COOKIE).as_bytes();
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|cookie| cookie.as_bytes().strip_prefix(name))
        .any(|rest| rest.starts_with(b"="))
}

fn is_error(status: StatusCode) -> bool {
    status.is_client_error() || status.is_server_error()
}

#[cfg(feature = "serve")]
/// Answers a request that asks to switch protocols (a WebSocket): the
/// request as the connection received it, and the client's address (the
/// peer, or the address a trusted proxy forwarded, as the rate limit
/// resolves it). The handler returns the `101` response and takes the
/// upgraded connection with `hyper::upgrade::on`. The request has a
/// [`LiveImages`](crate::LiveImages) among its extensions: the application's
/// image store, for a live session's frames.
pub type Upgrade = Arc<
    dyn Fn(http::Request<hyper::body::Incoming>, Option<std::net::IpAddr>) -> http::Response<Body>
        + Send
        + Sync,
>;

#[cfg(feature = "serve")]
/// What answers one request that switches protocols.
type Upgrading = Box<
    dyn FnOnce(http::Request<hyper::body::Incoming>) -> Result<http::Response<Body>, ServerError>
        + Send,
>;

/// A route as the application lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteInfo {
    /// Its pattern.
    pub pattern: String,
    /// Its methods.
    pub methods: Vec<Method>,
    /// Who may use it (`public`, or a policy's name).
    pub access: &'static str,
}

/// Who may read `/metrics` and `/openapi.json`.
enum Operations {
    /// No one: they are not served.
    Closed,
    /// Whoever presents the token.
    Token(Secret<String>),
    /// Anyone.
    Public,
}

/// A server application; see the crate documentation.
pub struct ServerApp {
    pub(crate) routes: Vec<(Route, Arc<str>, MethodRouter<Guarded>)>,
    pub(crate) state: Arc<TypeMap>,
    security: Security,
    prefix: String,
    /// With the place in the source that added it.
    pub(crate) before: Vec<(Before, &'static Location<'static>)>,
    after: Vec<After>,
    readiness: Vec<(String, Arc<dyn Fn() -> bool + Send + Sync>)>,
    report: Vec<String>,
    operations: Vec<crate::openapi::Operation>,
    openapi: Option<(String, String)>,
    operations_access: Operations,
    extra: Vec<(String, Arc<dyn Fn() -> Response + Send + Sync>)>,
    cache: crate::cache::ResponseCache,
    #[cfg(feature = "serve")]
    upgrades: Vec<(String, Upgrade)>,
    pub(crate) web: Arc<crate::web::WebAssets>,
    deferred: Option<Arc<dyn crate::deferred::DeferredStore>>,
    owner_key: Option<Secret<[u8; 32]>>,
}

impl Default for ServerApp {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerApp {
    /// An application with the strict security defaults and no routes.
    #[must_use]
    pub fn new() -> Self {
        Self {
            routes: Vec::new(),
            state: Arc::default(),
            security: Security::default(),
            prefix: String::new(),
            before: Vec::new(),
            after: Vec::new(),
            readiness: Vec::new(),
            report: Vec::new(),
            operations: Vec::new(),
            openapi: None,
            operations_access: Operations::Closed,
            extra: Vec::new(),
            cache: crate::cache::ResponseCache::new(),
            deferred: None,
            owner_key: None,
            #[cfg(feature = "serve")]
            upgrades: Vec::new(),
            web: Arc::default(),
        }
        // Under `rustnative dev web`: source maps, and pages that follow
        // the rebuilds.
        .development_if(rustnative_core::dev::is_dev())
    }

    fn development_if(self, on: bool) -> Self {
        if on { self.development() } else { self }
    }

    #[cfg(feature = "serve")]
    /// Answers protocol upgrades (a WebSocket) at `path` with `handler`,
    /// on the application's own listener. The handler must check what it
    /// needs (the `Origin`, a session); the application's middleware does
    /// not run for an upgrade. One that panics is answered with a `500`.
    /// [`MethodRouter::upgrade`] is for one that people sign in to.
    #[must_use]
    pub fn upgrade(mut self, path: &str, handler: Upgrade) -> Self {
        self.upgrades.push((format!("{}{path}", self.prefix), handler));
        self
    }

    /// The response cache (to invalidate tags when data changes).
    #[must_use]
    pub fn response_cache(&self) -> crate::cache::ResponseCache {
        self.cache.clone()
    }

    /// Serves the cache's state at `GET /__cache` to principals `Pol`
    /// allows.
    #[must_use]
    pub fn cache_inspection<P, Pol>(self) -> Self
    where
        P: Clone + Send + Sync + 'static,
        Pol: crate::auth::Policy<P>,
    {
        let cache = self.cache.clone();
        self.route(
            "/__cache",
            crate::get(move || {
                let cache = cache.clone();
                async move { crate::response::Json(cache.entries()) }
            })
            .authorized::<P, Pol>(),
        )
    }

    /// Describes an operation for the API schema.
    #[must_use]
    pub fn describe(mut self, operation: crate::openapi::Operation) -> Self {
        self.operations.push(operation);
        self
    }

    /// Serves `/metrics` and `/openapi.json` to requests that present `token`
    /// (`Authorization: Bearer …`, what Prometheus sends for a scrape's
    /// `authorization`), and answers `401` to any other. Without this or
    /// [`Self::serve_operations_publicly`] both are `404` (`L9-F41`;
    /// migration, 2026-12: they answered anyone).
    #[must_use]
    pub fn operations_token(mut self, token: Secret<String>) -> Self {
        self.operations_access = Operations::Token(token);
        self
    }

    /// Serves `/metrics` and `/openapi.json` to anyone who reaches the port,
    /// in place of an [`Self::operations_token`]: for an API that publishes
    /// its schema, or a port only the operator reaches.
    #[must_use]
    pub fn serve_operations_publicly(mut self) -> Self {
        self.operations_access = Operations::Public;
        self
    }

    /// Makes the API schema, served at `/openapi.json` as
    /// [`Self::operations_token`] or [`Self::serve_operations_publicly`]
    /// says.
    #[must_use]
    pub fn openapi(mut self, title: &str, version: &str) -> Self {
        self.openapi = Some((title.to_owned(), version.to_owned()));
        self
    }

    /// The API schema document.
    #[must_use]
    pub fn openapi_document(&self, title: &str, version: &str) -> serde_json::Value {
        crate::openapi::document(title, version, &self.routes(), &self.operations)
    }

    /// Serves a fixed public resource at `path` (a sitemap, `robots.txt`),
    /// built when requested.
    #[must_use]
    pub fn resource(
        mut self,
        path: &str,
        build: impl Fn() -> Response + Send + Sync + 'static,
    ) -> Self {
        self.extra.push((path.to_owned(), Arc::new(build)));
        self
    }

    /// Adds a route. It must say who may use it (see [`crate::handler`]).
    ///
    /// # Panics
    ///
    /// If `pattern` is not a valid route pattern — a mistake in the
    /// source, found when the application is built.
    #[must_use]
    #[allow(clippy::panic, reason = "an invalid pattern is a source mistake, caught at startup")]
    pub fn route(mut self, pattern: &str, router: MethodRouter<Guarded>) -> Self {
        let route = Route::parse(pattern)
            .unwrap_or_else(|error| panic!("route pattern {pattern:?}: {error}"));
        self.routes.push((route, pattern.into(), router));
        self
    }

    /// Registers application state, which handlers take as `State<T>`.
    #[must_use]
    pub fn state<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        Arc::make_mut(&mut self.state).insert(value);
        self
    }

    /// Declares the capabilities the application's pages use, which opens
    /// their features, and only theirs, in the `Permissions-Policy`.
    #[must_use]
    pub fn capabilities(mut self, capabilities: &[rustnative_core::Capability]) -> Self {
        self.security.capabilities = capabilities.to_vec();
        self
    }

    /// Replaces the security settings.
    #[must_use]
    pub fn security(mut self, security: Security) -> Self {
        self.security = security;
        self
    }

    /// Serves the application below `prefix` (`/app`), for mounting inside
    /// another service; paths outside it are `404`.
    #[must_use]
    pub fn prefix(mut self, prefix: &str) -> Self {
        prefix.trim_end_matches('/').clone_into(&mut self.prefix);
        self
    }

    /// Records the idempotency keys of deferred writes in `store`
    /// (`crate::deferred`) instead of this process's memory: what a
    /// service run as several instances, or one that must deduplicate
    /// across restarts, needs.
    #[must_use]
    pub fn deferred_store(mut self, store: Arc<dyn crate::deferred::DeferredStore>) -> Self {
        self.deferred = Some(store);
        self
    }

    /// The key deferred-write owners are digested under when neither
    /// sessions nor bearer tokens give one (`crate::deferred`); without it
    /// the service makes a random key when it starts, so every owner
    /// changes on a restart. The images live sessions show are named by a
    /// key derived from it too (`LiveServer::mount`), sessions or not, and the
    /// digests in the admin surface's forms are keyed so: without it, a form
    /// from before a restart is refused as old.
    #[must_use]
    pub fn owner_key(mut self, key: &Secret<[u8; 32]>) -> Self {
        self.owner_key = Some(crate::deferred::derive_key(key));
        self
    }

    /// Adds middleware that runs before the handler (see [`Before`]).
    #[must_use]
    #[track_caller]
    pub fn before(mut self, middleware: Before) -> Self {
        self.before.push((middleware, Location::caller()));
        self
    }

    /// Adds middleware that runs on every answer, in the order added (see
    /// [`After`]).
    #[must_use]
    pub fn after(mut self, middleware: After) -> Self {
        self.after.push(middleware);
        self
    }

    /// Adds a readiness check `/readyz` runs.
    #[must_use]
    pub fn readiness(
        mut self,
        name: &str,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.readiness.push((name.to_owned(), Arc::new(check)));
        self
    }

    /// Records a line for the startup report (see [`Self::report`]).
    #[must_use]
    pub fn note(mut self, line: impl Into<String>) -> Self {
        self.report.push(line.into());
        self
    }

    /// The routes, for the API schema and the admin surface.
    #[must_use]
    pub fn routes(&self) -> Vec<RouteInfo> {
        self.routes
            .iter()
            .map(|(_, pattern, router)| RouteInfo {
                pattern: pattern.to_string(),
                methods: router.methods().into_iter().cloned().collect(),
                access: router.access,
            })
            .collect()
    }

    /// What was configured, and why (`C40`): each feature-driven default,
    /// whether it is on, and what turned it on.
    #[must_use]
    pub fn report(&self) -> Vec<String> {
        let security = &self.security;
        let mut lines = vec![
            format!("body limit: {} bytes (default 1 MiB)", security.body_limit),
            format!(
                "listener: at most {} connections; {}s for headers or while idle, {}s for a body, {}s for a handler; {}s for requests in flight at shutdown",
                security.max_connections,
                security.header_timeout.as_secs(),
                security.body_timeout.as_secs(),
                security.handler_timeout.as_secs(),
                security.shutdown_grace.as_secs()
            ),
            match security.rate_limit {
                Some((count, window)) => format!("rate limit: {count} per {}s per client", window.as_secs()),
                None => "rate limit: off (turned off by the application)".into(),
            },
            format!("request forgery protection: {}", if security.csrf { "on" } else { "off" }),
            "security headers: content security policy with a nonce, nosniff, frame denial, referrer policy".into(),
            format!("permissions policy: {}", crate::security::permissions_policy(&security.capabilities)),
            format!("strict transport security: {}", if security.hsts { "on" } else { "off" }),
            format!(
                "health: {}",
                if cfg!(feature = "health") { "/healthz and /readyz (feature `health`)" } else { "off (feature `health` not enabled)" }
            ),
            format!(
                "metrics: {}",
                match self.operations_access {
                    _ if !cfg!(feature = "metrics") => "off (feature `metrics` not enabled)",
                    Operations::Closed => "off (no `operations_token`)",
                    Operations::Token(_) => "/metrics, with the operations token",
                    Operations::Public => "/metrics, to anyone (`serve_operations_publicly`)",
                }
            ),
            format!("routes: {}", self.routes.len()),
        ];
        lines.extend(self.report.iter().cloned());
        lines
    }

    /// The application as a service, to serve or to mount.
    #[must_use]
    pub fn into_service(self) -> AppService {
        let deferred = self.deferred.clone().unwrap_or_else(|| {
            Arc::new(crate::deferred::MemoryStore::default())
                as Arc<dyn crate::deferred::DeferredStore>
        });
        let owner_key_configured = self.owner_key.is_some();
        let owner_key = self.owner_key.clone().unwrap_or_else(|| {
            let mut key = [0; 32];
            crate::security::fill_random(&mut key);
            Secret::new(key)
        });
        let secret = crate::deferred::derive_key_for(&owner_key, b"rustnative live image names");
        self.web.name_live_images_by(&secret);
        AppService(Arc::new(Inner {
            app: self,
            limiter: Arc::default(),
            deferred,
            owner_key,
            owner_key_warned: AtomicBool::new(owner_key_configured),
            not_kept: Mutex::default(),
            requests: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            micros: AtomicU64::new(0),
            at_work: tokio::sync::watch::channel(0).0,
            #[cfg(feature = "serve")]
            ends: tokio::sync::broadcast::channel(crate::upgrade::ENDS).0,
        }))
    }

    /// Attaches to `context` what every request has before the middleware
    /// runs: its forgery token, the script nonce, and where the application is
    /// mounted. The token, whether it is new, and the nonce.
    pub(crate) fn introduce(&self, context: &mut RequestContext) -> (String, bool, String) {
        let existing = context.cookie_unnoted(CSRF_COOKIE).map(str::to_owned);
        let issued = existing.is_none();
        let csrf = existing.unwrap_or_else(|| random_token(24));
        let nonce = random_token(16);
        context.insert(CsrfToken(csrf.clone()));
        context.insert(CspNonce(nonce.clone()));
        context.insert(crate::request::MountPrefix(self.prefix.clone()));
        (csrf, issued, nonce)
    }

    /// `path` below the prefix the application is mounted at, if it is.
    fn below<'a>(&self, path: &'a str) -> Option<&'a str> {
        match path.strip_prefix(self.prefix.as_str()) {
            Some("") => Some("/"),
            Some(below) if below.starts_with('/') => Some(below),
            _ => None,
        }
    }

    /// The route that answers `path`, with its parameters and their order.
    fn route_of(&self, path: &str) -> Option<(usize, rustnative_core::RouteParams, Vec<String>)> {
        self.routes.iter().enumerate().find_map(|(index, (route, ..))| {
            let names = route.parameter_names().into_iter().map(str::to_owned).collect();
            Some((index, route.matches(path)?, names))
        })
    }
}

pub(crate) struct Inner {
    pub(crate) app: ServerApp,
    limiter: Arc<RateLimiter>,
    deferred: Arc<dyn crate::deferred::DeferredStore>,
    pub(crate) owner_key: Secret<[u8; 32]>,
    /// Whether the warning that owners fall back to this process's random
    /// key has been given (or is not needed: a key was configured).
    owner_key_warned: AtomicBool,
    /// The routes of which a development run has said why their page is not
    /// kept for offline use.
    not_kept: Mutex<std::collections::HashSet<usize>>,
    requests: AtomicU64,
    errors: AtomicU64,
    micros: AtomicU64,
    /// How many requests are being answered, those whose client has left
    /// included ([`AtWork`]).
    at_work: tokio::sync::watch::Sender<usize>,
    /// The ids of the sessions that end here.
    #[cfg(feature = "serve")]
    pub(crate) ends: tokio::sync::broadcast::Sender<String>,
}

/// One request being answered, or other work that a shutdown waits for, until
/// this is dropped.
pub(crate) struct AtWork(Arc<Inner>);

impl AtWork {
    pub(crate) fn new(inner: &Arc<Inner>) -> Self {
        inner.at_work.send_modify(|count| *count += 1);
        Self(Arc::clone(inner))
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.at_work.send_modify(|count| *count -= 1);
    }
}

/// A running application: a `tower::Service` over `http` requests.
#[derive(Clone)]
pub struct AppService(pub(crate) Arc<Inner>);

impl AppService {
    /// The longest request body the application takes.
    pub(crate) fn body_limit(&self) -> usize {
        self.0.app.security.body_limit
    }

    /// `error` in place of an answer that has already left
    /// [`Self::handle`], or where there is no request to answer: with the
    /// headers every answer has, and no after-middleware.
    pub(crate) fn refusal(&self, error: &ServerError) -> Response {
        let mut response = error.render(false);
        secure_headers(response.headers_mut(), &self.0.app.security, "", false);
        response
    }

    /// Answers `request`, whose body is already read. `client` is the
    /// peer's address when known (it keys the rate limit).
    pub async fn handle(
        &self,
        request: http::Request<Bytes>,
        client: Option<SocketAddr>,
    ) -> Response {
        self.handle_within(request.map(Ok), client, None).await
    }

    /// [`Self::handle`] with the handler's `deadline`, and the answer in place
    /// of a body, for one that could not be read or an upgrade that panicked:
    /// every path that answers a request comes through here, so the metrics
    /// count it.
    pub(crate) async fn handle_within(
        &self,
        request: http::Request<Result<Bytes, Unhandled>>,
        client: Option<SocketAddr>,
        deadline: Option<std::time::Duration>,
    ) -> Response {
        let started = Instant::now();
        let head = request.method() == Method::HEAD;
        let mut response = self.contained(request, client, deadline, started).await;
        if head {
            without_body(&mut response);
        }
        response
    }

    /// Counts a request that came at `started` and got `response`, whether or
    /// not its client is still there to read it.
    fn count(&self, started: Instant, response: &Response) {
        let inner = &self.0;
        inner.requests.fetch_add(1, Ordering::Relaxed);
        if response.status().is_server_error() {
            inner.errors.fetch_add(1, Ordering::Relaxed);
        }
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        inner.micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// Reads what `request` says about itself and has it answered: when there
    /// is a runtime, on a task of its own ([`Self::supervised`]), so a client
    /// that goes away takes neither the deadline nor after-middleware with
    /// it, and is counted.
    async fn contained(
        &self,
        request: http::Request<Result<Bytes, Unhandled>>,
        client: Option<SocketAddr>,
        deadline: Option<std::time::Duration>,
        started: Instant,
    ) -> Response {
        let app = &self.0.app;
        let (mut parts, body) = request.into_parts();
        let path = parts.uri.path();
        let below = app.below(path);
        let body = body
            .and_then(|body| below.map(|_| body).ok_or_else(|| ServerError::not_found().into()));
        let address = app.security.client_address(client.map(|peer| peer.ip()), &parts.headers);
        let mut context = RequestContext {
            path: below.unwrap_or(path).to_owned(),
            route: Arc::default(),
            query: parts.uri.query().unwrap_or_default().to_owned(),
            method: parts.method,
            headers: parts.headers,
            body: Bytes::new(),
            params: rustnative_core::RouteParams::default(),
            param_order: Vec::new(),
            state: Arc::clone(&app.state),
            values: TypeMap::default(),
            scope: RequestScope::default(),
            client,
            address,
            personal: crate::request::Personal::default(),
            outcome: None,
        };
        if let Some(limits) = parts.extensions.remove::<rustnative_web::HostLimits>() {
            context.insert(limits);
        }
        if tokio::runtime::Handle::try_current().is_err() {
            let kept = Kept::new(Some(context.copy()));
            let response = self.answer(context, body, &kept).await;
            self.count(started, &response);
            return response;
        }
        let service = self.clone();
        let at_work = AtWork::new(&self.0);
        let task = tokio::spawn(catch_async(async move {
            let _at_work = at_work;
            let response = service.supervised(context, body, deadline).await;
            service.count(started, &response);
            response
        }));
        task.await.ok().and_then(Result::ok).unwrap_or_else(|| {
            let response = self.refusal(&ServerError::internal("the answer was not made"));
            self.count(started, &response);
            response
        })
    }

    /// [`Self::answer`] on a task of its own, so a panicking handler is a
    /// `500` rather than a reset connection, and, with `deadline`, a handler
    /// slower than it is a `503` and is cancelled (`L9-F8`).
    async fn supervised(
        &self,
        context: RequestContext,
        body: Result<Bytes, Unhandled>,
        deadline: Option<std::time::Duration>,
    ) -> Response {
        let kept = Arc::new(Kept::new(Some(context.copy())));
        let (service, theirs) = (self.clone(), Arc::clone(&kept));
        let mut task =
            tokio::spawn(catch_async(async move { service.answer(context, body, &theirs).await }));
        let joined = match deadline {
            Some(deadline) => tokio::time::timeout(deadline, &mut task).await.ok(),
            None => Some((&mut task).await),
        };
        let context = take(&kept);
        let error = match joined {
            Some(Ok(Ok(response))) => return response,
            // Its offloaded work was dropped: cancelled, as below.
            Some(Ok(Err(payload))) if is_cancellation(&*payload) => {
                ServerError::new(StatusCode::SERVICE_UNAVAILABLE, panic_message(&*payload))
            }
            Some(_) => ServerError::internal("the handler panicked"),
            None => {
                // The answer was made in time and is on its way out: it is
                // not answered a second time, but not waited for without
                // end either.
                if context.is_none() {
                    let wait = deadline.unwrap_or_default();
                    if let Ok(Ok(Ok(response))) = tokio::time::timeout(wait, &mut task).await {
                        return response;
                    }
                }
                task.abort();
                ServerError::new(StatusCode::SERVICE_UNAVAILABLE, "The request took too long")
            }
        };
        let Some(mut context) = context else { return self.refusal(&error) };
        self.leave(&mut context, error.render(false), Exit::plain(Outcome::Interrupted)).await
    }

    /// Answers the request `context` describes.
    async fn answer(
        &self,
        mut context: RequestContext,
        body: Result<Bytes, Unhandled>,
        kept: &Kept,
    ) -> Response {
        let mut exit = Exit::plain(Outcome::Refused);
        let response = self.pipeline(&mut context, body, kept, &mut exit).await;
        if take(kept).is_none() {
            // Too late: a `503` was sent, and nobody reads this one. A
            // deferred write counts as cut short, unless it failed.
            return response;
        }
        self.leave(&mut context, response, exit).await
    }

    /// The one way out: every answer passes here once. After-middleware in
    /// the order it was added, then what the server itself says on it.
    async fn leave(
        &self,
        context: &mut RequestContext,
        mut response: Response,
        exit: Exit,
    ) -> Response {
        let app = &self.0.app;
        context.outcome = Some(exit.outcome);
        let mut own_headers = exit.own_headers;
        for middleware in &app.after {
            let status = response.status();
            let ran = caught(|| {
                middleware(context, &mut response);
                Ok(())
            });
            let ran = match ran {
                Ok(()) => Later::take_place(&mut response).await,
                refused => refused,
            };
            if let Err(error) = ran {
                response = error.render(false);
                own_headers = false;
            } else if is_error(status) && !is_error(response.status()) {
                *response.status_mut() = status;
            }
        }
        // Now that it is recorded: whoever holds a connection of that session
        // asks again. Of one that another takes the place of only later: the
        // browser may not have the new cookie yet.
        #[cfg(feature = "serve")]
        if let Some(ended) = context
            .values
            .get::<crate::auth::session::Session>()
            .and_then(crate::auth::session::Session::signed_out)
        {
            // An error is that nobody has a connection to end.
            drop(self.0.ends.send(ended));
        }
        if let Some(settle) = exit.settle {
            settle.left(&response);
        }
        // The owner now: signing in or out changed it. That, and a refusal, are
        // one person's, so no cache may keep the answer, and it names who is
        // there: the worker would believe in the one before, and show their
        // pages offline. A session's cookie alone is no sign of it: it is set
        // again where a handler keeps something in the session, and once after
        // its key was replaced.
        let owner = exit.owner.then(|| crate::deferred::owner(context, &self.0.owner_key));
        let changed = exit.came.is_some() && owner.is_some() && exit.came != owner;
        // Without the cookie that says so the browser has the session it had:
        // a sign-out that could not be recorded, say. Nobody is named then.
        let owner = owner.filter(|_| !changed || sets_session(&response));
        let of_one_person =
            matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
                || changed;
        if of_one_person {
            response
                .headers_mut()
                .entry(header::CACHE_CONTROL)
                .or_insert(HeaderValue::from_static("no-store"));
        }
        if let Some(owner) = owner {
            // Only on answers no shared cache keeps: a cached answer must
            // not name one person's owner to another (whose worker would
            // then drop their queued writes).
            let shared = matches!(context.method, Method::GET | Method::HEAD)
                && !response
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| {
                        value.split(',').any(|directive| {
                            let name = directive.split('=').next().unwrap_or_default().trim();
                            name.eq_ignore_ascii_case("no-store")
                                || name.eq_ignore_ascii_case("private")
                        })
                    });
            if let (false, Ok(value)) = (shared, HeaderValue::from_str(&owner)) {
                response.headers_mut().insert(crate::deferred::OWNER, value);
            }
        }
        if exit.forgot {
            response.headers_mut().insert(crate::deferred::FORGOT, HeaderValue::from_static("1"));
        }
        if !own_headers {
            let wasm = response.extensions().get::<crate::security::WasmPage>().is_some();
            secure_headers(response.headers_mut(), &app.security, &exit.nonce, wasm);
        }
        if let Some(csrf) = exit.csrf {
            let cookie = Cookie::new(CSRF_COOKIE, csrf).map(|c| c.readable_by_script().strict());
            if let Some(value) =
                cookie.ok().and_then(|cookie| HeaderValue::from_str(&cookie.to_string()).ok())
            {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
        }
        response
    }

    /// Makes the answer, up to where it leaves; `exit` says how it does.
    #[allow(clippy::too_many_lines, reason = "the request pipeline, one step after another")]
    async fn pipeline(
        &self,
        context: &mut RequestContext,
        body: Result<Bytes, Unhandled>,
        kept: &Kept,
        exit: &mut Exit,
    ) -> Response {
        let app = &self.0.app;
        let wants_json =
            context.headers.get(header::ACCEPT).and_then(|value| value.to_str().ok()).is_some_and(
                |accept| accept.contains("application/json") && !accept.contains("text/html"),
            );
        let fail = |error: ServerError| error.render(wants_json);
        let body = match body {
            Ok(body) => body,
            Err(Unhandled(error, outcome)) => {
                exit.outcome = outcome;
                return fail(error);
            }
        };
        if let Some(limit) = app.security.rate_limit {
            let key = crate::security::bucket_name(context.address);
            // An image a live frame named is asked for because it did.
            let image = app.web.image(&context.path);
            let invited = image.is_some_and(|(name, _)| self.0.limiter.invited(&key, name));
            if let Some(wait) =
                (!invited).then(|| self.0.limiter.take(&key, limit)).and_then(Result::err)
            {
                let mut response =
                    fail(ServerError::new(StatusCode::TOO_MANY_REQUESTS, "Too many requests"));
                if let Ok(value) = HeaderValue::from_str(&wait.as_secs().max(1).to_string()) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
                return response;
            }
        }
        if body.len() > app.security.body_limit {
            return fail(ServerError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "The request is too large",
            ));
        }

        if let Some(response) = self.operational(&context.path, &context.headers) {
            if response.status() != StatusCode::UNAUTHORIZED {
                exit.outcome = Outcome::Answered;
            }
            return response;
        }
        // An asset keeps the headers it was built with: a worker script
        // takes its policy from its own response, and the page's
        // policy is the one it must run under.
        if let Some(response) = app.web.asset(&context.path, &app.prefix) {
            exit.outcome = Outcome::Answered;
            exit.own_headers = true;
            return response;
        }
        // A server call from a page of another build: the page reloads
        // rather than speak an old wire format.
        if context.path.starts_with("/_fn/") {
            let ours =
                app.web.version.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let theirs =
                context.headers.get("x-rn-fn-version").and_then(|value| value.to_str().ok());
            if let (Some(ours), Some(theirs)) = (ours, theirs)
                && ours != theirs
            {
                return (
                    StatusCode::CONFLICT,
                    crate::response::Json(
                        serde_json::json!({ "error": "version", "version": ours }),
                    ),
                )
                    .into_response();
            }
        }

        let Some((index, params, order)) = app.route_of(&context.path) else {
            return fail(ServerError::not_found());
        };
        let (_, pattern, router) = &app.routes[index];
        #[cfg(feature = "serve")]
        if router.handlers.is_empty() && !router.upgrades.is_empty() {
            return fail(ServerError::new(StatusCode::UPGRADE_REQUIRED, "Open a WebSocket here"));
        }
        let Some(handler) = router.handler(&context.method) else {
            let mut response =
                fail(ServerError::new(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed"));
            let allow =
                router.methods().iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
            if let Ok(value) = HeaderValue::from_str(&allow) {
                response.headers_mut().insert(header::ALLOW, value);
            }
            return response;
        };

        context.route = Arc::clone(pattern);
        context.params = params;
        context.param_order = order;
        context.body = body;
        let (csrf, issued, nonce) = app.introduce(context);
        #[cfg(feature = "db")]
        context.insert(crate::deferred::AppKey(self.0.owner_key.clone()));

        // Middleware that asked who is there: it may be the page's guard.
        let mut asked = None;
        for (middleware, place) in &app.before {
            if let Err(error) = caught(|| middleware(context)) {
                // Before the session is read nobody knows who is there: told by
                // the cookies, the same person would be somebody else to the
                // worker, which drops their queued calls then.
                exit.owner = context.values.get::<crate::auth::session::Session>().is_some();
                return fail(error);
            }
            asked = asked.or_else(|| context.personal.read().then_some(*place));
        }
        // What `before` middleware did, for the answer to a request whose
        // handler does not finish: apart from the handler, which may still
        // be writing to its session then.
        if let Some(kept) = &mut *kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            kept.route = Arc::clone(&context.route);
            kept.params = context.params.clone();
            kept.param_order.clone_from(&context.param_order);
            kept.values = context.values.clone();
            if let Some(session) = context
                .values
                .get::<crate::auth::session::Session>()
                .map(crate::auth::session::Session::detached)
            {
                kept.values.insert(session);
            }
        }
        // Deferred writes (`crate::deferred`): every answer no shared cache
        // keeps names its owner, and a write queued under another owner is
        // refused before anything runs (`L7-F6`, `L8-F8`).
        let owner_key = &self.0.owner_key;
        let owner = crate::deferred::owner(context, owner_key);
        exit.came = Some(owner.clone());
        if crate::deferred::is_anothers(context, &owner) {
            exit.owner = true;
            return fail(ServerError::new(
                StatusCode::FORBIDDEN,
                "owner: this write was queued by someone else",
            ));
        }
        if let Some(gate) = &router.gate
            && let Err(error) = caught(|| gate(context))
        {
            exit.owner = true;
            return fail(error);
        }
        if app.security.csrf
            && !router.csrf_exempt
            && let Err(error) = check_csrf(context)
        {
            return fail(error);
        }
        // A write repeating an idempotency key runs once (`L7-F6`, `L8-F8`).
        if context.method != Method::GET
            && context.method != Method::HEAD
            && let Some(key) = context.headers.get(crate::deferred::IDEMPOTENCY_KEY)
        {
            let Some(key) = key.to_str().ok().filter(|key| !key.is_empty() && key.len() <= 128)
            else {
                return fail(ServerError::bad_request("The idempotency key is not valid"));
            };
            let fingerprint = crate::deferred::fingerprint(
                context.method.as_str(),
                &context.path,
                &context.query,
                &context.body,
            );
            // A deferred write whose owner neither sessions, bearer
            // tokens, nor `owner_key` keyed: the per-process key, which
            // several instances do not share (`crate::deferred`).
            if context.value::<crate::deferred::OwnerKey>().is_none()
                && !self.0.owner_key_warned.swap(true, Ordering::Relaxed)
            {
                rustnative_core::log::error(
                    "rustnative-server: deferred writes: no ServerApp::owner_key is configured, \
                         and neither sessions nor bearer tokens key this write's owner, so owners \
                         are keyed by a random key made for this process; a service run as \
                         several instances must configure the same owner_key on each \
                         (rustnative_server::deferred)",
                );
            }
            let bucket = crate::deferred::bucket(context, &owner);
            let claim = match self.0.deferred.claim(&owner, &bucket, key, fingerprint) {
                Ok(claim) => claim,
                Err(error) => {
                    exit.owner = true;
                    return crate::deferred::unclaimed(&error);
                }
            };
            let forgot = matches!(claim, crate::deferred::Claim::Run { forgot: true });
            let replayed = matches!(
                claim,
                crate::deferred::Claim::Answered(_) | crate::deferred::Claim::Interrupted
            );
            if let Some(response) = crate::deferred::answer(claim) {
                if replayed {
                    exit.outcome = Outcome::Replayed;
                }
                exit.owner = true;
                return response;
            }
            exit.forgot = forgot;
            exit.settle = Some(crate::deferred::Settle::new(
                Arc::clone(&self.0.deferred),
                owner.clone(),
                key.to_owned(),
            ));
        }

        // Cached public GETs: the handler's output is reused as it was.
        let cache_key = (context.method == Method::GET && router.access == "public")
            .then_some(router.cache)
            .flatten()
            .map(|(tags, ttl)| {
                (crate::cache::key(&context.path, &context.query, &context.headers), tags, ttl)
            });
        // `context` stays for the answer; the handler gets the request.
        let after_context = context.copy();
        let mut handed = std::mem::replace(context, after_context);
        let guard = ScopeGuard(context.scope.clone());
        let cached = cache_key.as_ref().and_then(|(key, _, _)| app.cache.get(key));
        let hit = cached.is_some();
        let caching = cache_key.is_some();
        // Before the handler reads: see `ResponseCache::invalidate`.
        let fill =
            cache_key.filter(|_| !hit).map(|(key, tags, ttl)| app.cache.fill(key, tags, ttl));
        let request = crate::web::request_info(context, &nonce, &csrf, &owner);
        let explain = app.web.explain.load(Ordering::Relaxed)
            && context.query.split('&').any(|pair| pair == "_rn_explain");
        // What the handler reads decides whether its output may be shared;
        // what the middleware before it read does not.
        let personal = crate::request::Personal::default();
        handed.personal = personal.clone();
        let mut response = if let Some(response) = cached {
            response
        } else {
            let response = handler(handed).await;
            if explain {
                crate::web::explain(&app.web, &app.prefix, response, request)
            } else {
                let shared = (!personal.read()).then(|| {
                    // `GET` answers `HEAD`.
                    let head = context.method == Method::HEAD;
                    let method = if head { Method::GET } else { context.method.clone() };
                    (method, crate::cache::key(&context.path, &context.query, &context.headers))
                });
                // The worker may keep what nobody is turned away from.
                let open = router.gate.is_none() && asked.is_none();
                let keep = shared.is_some() && (open || router.kept_on_device);
                if let (true, false, None, Some(place)) =
                    (shared.is_some(), keep, &router.gate, asked)
                {
                    self.say_not_kept(index, pattern, place, &response);
                }
                crate::web::render_pending(&app.web, &app.prefix, response, request, shared, keep)
                    .await
            }
        };
        drop(guard);
        let streaming = response.extensions().get::<crate::body::Streaming>().is_some();
        if caching && !streaming {
            if let Some(fill) = fill.filter(|_| !personal.read()) {
                fill.put(&response);
            }
            response
                .headers_mut()
                .insert("x-cache", HeaderValue::from_static(if hit { "hit" } else { "miss" }));
        }

        let unanswered = response.extensions().get::<crate::response::Unanswered>().is_some();
        if let Some(error) = response.extensions().get::<ServerError>().cloned() {
            // For what the client takes. The headers are as the handler left them,
            // and the status, if it says that something failed: an error is not
            // sent as a success, nor what could not be made as anything else.
            // What is shown goes by the error's own status.
            let status = response.status();
            let fails = status.is_client_error() || status.is_server_error();
            let mut headers = std::mem::take(response.headers_mut());
            // They may have been meant for what did not come about.
            let lost = crate::cache::share_with_nobody(&mut headers);
            if !lost.is_empty() && rustnative_core::dev::is_dev() {
                rustnative_core::log::error(&format!(
                    "rustnative-server: the answer of {pattern} is an error, which no cache may \
                     give to others, so what its handler set in {} is not sent (docs/server.md, \
                     \"Routes and handlers\")",
                    lost.iter().map(http::HeaderName::as_str).collect::<Vec<_>>().join(", ")
                ));
            }
            response = error.render(wants_json);
            if fails && !unanswered {
                *response.status_mut() = status;
            }
            crate::response::keep_headers(headers, &mut response);
        }
        if let Some(settle) = &mut exit.settle {
            settle.handled(&response, unanswered);
        }
        exit.outcome = Outcome::Answered;
        exit.owner = true;
        exit.nonce = nonce;
        exit.csrf = issued.then_some(csrf);
        response
    }

    /// In a development run of an offline application, says once for each
    /// route that its page is not kept because of the middleware added at
    /// `place`, and what helps.
    fn say_not_kept(&self, index: usize, route: &str, place: &Location<'_>, page: &Response) {
        if !self.0.app.web.says_what_is_not_kept(page)
            || !self.0.not_kept.lock().unwrap_or_else(PoisonError::into_inner).insert(index)
        {
            return;
        }
        rustnative_core::log::error(&format!(
            "rustnative-server: {route} is not kept for offline use: the middleware added at \
             {place} asked who is there, so it may be a guard. If it turns nobody away, put \
             `turns_nobody_away` around it; if it does, and the page may stay on the device, \
             give its route `.kept_on_device()` (docs/web/offline.md; said once for each route)"
        ));
    }

    /// `/healthz`, `/readyz`, and `/metrics`.
    fn operational(&self, path: &str, headers: &http::HeaderMap) -> Option<Response> {
        let inner = &self.0;
        if let Some((_, build)) = inner.app.extra.iter().find(|(candidate, _)| candidate == path) {
            return Some(build());
        }
        if matches!(path, "/openapi.json" | "/metrics") {
            match &inner.app.operations_access {
                Operations::Closed => return None,
                Operations::Public => {}
                Operations::Token(token) => {
                    let presented = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.strip_prefix("Bearer "))
                        .unwrap_or_default();
                    // An empty token is a setting that is missing, not a
                    // password.
                    if token.expose().is_empty()
                        || !constant_time_eq(presented.as_bytes(), token.expose().as_bytes())
                    {
                        let mut response = ServerError::unauthorized().render(false);
                        response.headers_mut().insert(
                            header::WWW_AUTHENTICATE,
                            HeaderValue::from_static("Bearer realm=\"operations\""),
                        );
                        return Some(response);
                    }
                }
            }
        }
        if path == "/openapi.json"
            && let Some((title, version)) = &inner.app.openapi
        {
            let document = inner.app.openapi_document(title, version);
            return Some(crate::response::Json(document).into_response());
        }
        match path {
            "/healthz" if cfg!(feature = "health") => Some("ok".into_response()),
            "/readyz" if cfg!(feature = "health") => {
                let checks = inner.app.readiness.iter();
                let failing: Vec<&str> =
                    checks.filter(|(_, check)| !check()).map(|(name, _)| name.as_str()).collect();
                if failing.is_empty() {
                    return Some("ready".into_response());
                }
                // Which check failed is the operator's to know, not every
                // caller's (`L9-F41`).
                rustnative_core::log::error(&format!(
                    "rustnative-server: not ready: {}",
                    failing.join(", ")
                ));
                Some((StatusCode::SERVICE_UNAVAILABLE, "not ready").into_response())
            }
            "/metrics" if cfg!(feature = "metrics") => {
                let requests = inner.requests.load(Ordering::Relaxed);
                let errors = inner.errors.load(Ordering::Relaxed);
                let micros = inner.micros.load(Ordering::Relaxed);
                #[allow(clippy::cast_precision_loss, reason = "a metric, not an account")]
                let seconds = micros as f64 / 1_000_000.0;
                let text = format!(
                    "# TYPE http_requests_total counter\nhttp_requests_total {requests}\n\
                     # TYPE http_server_errors_total counter\nhttp_server_errors_total {errors}\n\
                     # TYPE http_request_duration_seconds_sum counter\nhttp_request_duration_seconds_sum {seconds}\n"
                );
                let mut response = text.into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; version=0.0.4"),
                );
                Some(response)
            }
            _ => None,
        }
    }

    #[cfg(feature = "serve")]
    /// Serves the application on `listener` until `shutdown` completes.
    /// Then it stops accepting, lets the requests in flight finish — for up
    /// to [`Security::shutdown_grace`], after which the rest are cut off —
    /// and returns. Those whose client has gone away finish too: every
    /// request that this application is answering is waited for, however it
    /// came.
    ///
    /// The listener keeps its resource limits ([`Security::max_connections`],
    /// [`Security::header_timeout`], [`Security::body_timeout`]), and an
    /// accept error that a peer or a passing shortage of file descriptors
    /// caused is waited out rather than returned.
    ///
    /// # Errors
    ///
    /// The listener itself is unusable.
    pub async fn serve(
        self,
        listener: tokio::net::TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> std::io::Result<()> {
        let security = &self.0.app.security;
        let slots = Arc::new(tokio::sync::Semaphore::new(security.max_connections));
        let (stopping, stop) = tokio::sync::watch::channel(false);
        let mut connections = tokio::task::JoinSet::new();
        let mut shutdown = std::pin::pin!(shutdown);
        let result = loop {
            while connections.try_join_next().is_some() {}
            let (stream, peer) = tokio::select! {
                accepted = crate::listen::accept(&listener) => match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => break Err(error),
                },
                () = &mut shutdown => break Ok(()),
            };
            // At the ceiling the connection is closed as it arrives.
            let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else { continue };
            let service = self.clone();
            let mut stop = stop.clone();
            connections.spawn(catch_async(async move {
                let _slot = slot;
                let deadline = service.0.app.security.body_timeout;
                let header_timeout = service.0.app.security.header_timeout;
                let io = hyper_util::rt::TokioIo::new(crate::listen::WriteDeadline::new(
                    stream,
                    header_timeout,
                    service.0.app.security.min_send_rate,
                ));
                let answer = move |mut request: http::Request<hyper::body::Incoming>| {
                    let service = service.clone();
                    async move {
                        let client = service
                            .0
                            .app
                            .security
                            .client_address(Some(peer.ip()), request.headers());
                        if let Some(handler) = service.upgrade_for(&request, client, peer) {
                            let security = &service.0.app.security;
                            // An upgrade counts against the client's rate
                            // limit like any request (`L9-F8`).
                            let key = crate::security::bucket_name(client);
                            if let Some(limit) = security.rate_limit
                                && service.0.limiter.take(&key, limit).is_err() {
                                    let refused = request.map(|_| {
                                        Err(ServerError::new(
                                            StatusCode::TOO_MANY_REQUESTS,
                                            "Too many requests",
                                        )
                                        .into())
                                    });
                                    let response =
                                        service.handle_within(refused, Some(peer), None).await;
                                    return Ok::<_, Infallible>(into_body(response));
                                }
                            let app = &service.0.app;
                            let limiter = Arc::clone(&service.0.limiter);
                            let images = app
                                .web
                                .live_images(&app.prefix, move |name| limiter.invite(&key, name));
                            request.extensions_mut().insert(images);
                            return Ok(service.upgraded(handler, request, peer).await);
                        }
                        Ok(service.collect_and_handle(request, Some(peer), Some(deadline)).await)
                    }
                };
                // hyper's header deadline is one deadline for each request's
                // whole head, the first or the next on a kept-alive
                // connection, and a client that takes too little of its
                // answer is cut off: a quiet connection gives its slot back.
                let connection = hyper::server::conn::http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(header_timeout)
                    .serve_connection(io, hyper::service::service_fn(answer))
                    .with_upgrades();
                let mut connection = std::pin::pin!(connection);
                tokio::select! {
                    _ = connection.as_mut() => {}
                    _ = async { stop.wait_for(|stopping| *stopping).await.is_ok() } => {
                        // The request in flight finishes; no other starts.
                        connection.as_mut().graceful_shutdown();
                        #[expect(clippy::let_underscore_must_use, reason = "the server is stopping; a connection that ends in error while it drains has no one left to answer")]
                        let _ = connection.await;
                    }
                }
            }));
        };
        drop(listener);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a send fails only when no receiver is left, and then no connection is left to stop"
        )]
        let _ = stopping.send(true);
        let grace = self.0.app.security.shutdown_grace;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a grace that runs out is handled on the next line: `shutdown` aborts what is left"
        )]
        let _ = tokio::time::timeout(grace, async {
            while connections.join_next().await.is_some() {}
            drop(self.0.at_work.subscribe().wait_for(|count| *count == 0).await);
        })
        .await;
        connections.shutdown().await;
        result
    }

    #[cfg(feature = "serve")]
    /// What answers `request`, if it is one that switches protocols: an
    /// upgrade at its path, or one of the route a page is at.
    fn upgrade_for(
        &self,
        request: &http::Request<hyper::body::Incoming>,
        client: Option<std::net::IpAddr>,
        peer: SocketAddr,
    ) -> Option<Upgrading> {
        let app = &self.0.app;
        let path = request.uri().path();
        if let Some((_, handler)) = app.upgrades.iter().find(|(own, _)| path == own) {
            let handler = Arc::clone(handler);
            return Some(Box::new(move |request| Ok(handler(request, client))));
        }
        if request.method() != Method::GET || !request.headers().contains_key(header::UPGRADE) {
            return None;
        }
        let path = app.below(path)?;
        let (route, params, param_order) = app.route_of(path)?;
        let (query, name) = crate::upgrade::named(request.uri().query().unwrap_or_default());
        let (_, handler) = app.routes[route].2.upgrades.iter().find(|(own, _)| own == name)?;
        let handler = Arc::clone(handler);
        let admission = crate::upgrade::Admission {
            service: self.clone(),
            route,
            path: path.to_owned(),
            query,
            params,
            param_order,
            headers: request.headers().clone(),
            peer,
            address: client,
        };
        Some(Box::new(move |request| handler(request, admission)))
    }

    #[cfg(feature = "serve")]
    /// What `handler` answers to `request`, which asks to switch protocols;
    /// one that panics is a `500` like any other, and not a connection that
    /// ends without a word (`L9-F8`).
    async fn upgraded(
        &self,
        handler: Upgrading,
        request: http::Request<hyper::body::Incoming>,
        peer: SocketAddr,
    ) -> http::Response<Body> {
        let mut refused = http::Request::new(());
        *refused.method_mut() = request.method().clone();
        *refused.uri_mut() = request.uri().clone();
        *refused.headers_mut() = request.headers().clone();
        let unhandled = match catch(false, || handler(request)) {
            Ok(Ok(response)) => return response,
            Ok(Err(error)) => error.into(),
            Err(payload) => {
                Unhandled(panicked(&*payload, "the upgrade handler panicked"), Outcome::Interrupted)
            }
        };
        let refused = refused.map(|()| Err(unhandled));
        into_body(self.handle_within(refused, Some(peer), None).await)
    }

    async fn collect_and_handle<B>(
        &self,
        request: http::Request<B>,
        client: Option<SocketAddr>,
        deadline: Option<std::time::Duration>,
    ) -> http::Response<Body>
    where
        B: http_body::Body + Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let (parts, body) = request.into_parts();
        // The deadline is the application's own listener's: a host the
        // application is mounted in keeps its own timers.
        let body = collect(body, self.body_limit(), deadline)
            .await
            .map_err(|(status, message)| ServerError::new(status, message).into());
        // On the application's own listener the handler has its deadline too.
        let deadline = deadline.map(|_| self.0.app.security.handler_timeout);
        let request = http::Request::from_parts(parts, body);
        into_body(self.handle_within(request, client, deadline).await)
    }
}

/// Reads a request's `body`: at most `limit` bytes, within `deadline` when
/// there is one. The error is the refusal to answer with: too large only
/// when the limit was what stopped it; a client that went away mid-body is
/// a bad request (`L9-F41`).
pub(crate) async fn collect<B>(
    body: B,
    limit: usize,
    deadline: Option<std::time::Duration>,
) -> Result<Bytes, (StatusCode, &'static str)>
where
    B: http_body::Body + Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let collect = Limited::new(body, limit).collect();
    let collected = match deadline {
        Some(deadline) => tokio::time::timeout(deadline, collect)
            .await
            .map_err(|_| (StatusCode::REQUEST_TIMEOUT, "The request took too long"))?,
        None => collect.await,
    };
    match collected {
        Ok(body) => Ok(body.to_bytes()),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => {
            Err((StatusCode::PAYLOAD_TOO_LARGE, "The request is too large"))
        }
        Err(_) => Err((StatusCode::BAD_REQUEST, "The request's body could not be read")),
    }
}

impl<B> tower_service::Service<http::Request<B>> for AppService
where
    B: http_body::Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let service = self.clone();
        let client = request.extensions().get::<SocketAddr>().copied();
        Box::pin(async move { Ok(service.collect_and_handle(request, client, None).await) })
    }
}
