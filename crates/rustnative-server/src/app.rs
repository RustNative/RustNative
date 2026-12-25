//! The application: routes, state, middleware, and the security pipeline,
//! as a `tower::Service` — served on its own listener or mounted inside an
//! existing service.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use http_body_util::{BodyExt, Limited};
use rustnative_core::Route;
use rustnative_core::panic::{catch_async, is_cancellation, panic_message};

use crate::body::{Body, into_body};
use crate::handler::{Guarded, MethodRouter};
use crate::request::{RequestContext, TypeMap};
use crate::response::{IntoResponse, Response, ServerError};
use crate::scope::{RequestScope, ScopeGuard};
use crate::security::{
    CSRF_COOKIE, Cookie, CspNonce, CsrfToken, RateLimiter, Security, check_csrf, random_token,
    secure_headers,
};

/// Runs before routing: may attach values (a session, a principal) or
/// refuse the request.
pub type Before = Arc<dyn Fn(&mut RequestContext) -> Result<(), ServerError> + Send + Sync>;

/// Runs after the handler: may change the response (set a cookie).
pub type After = Arc<dyn Fn(&RequestContext, &mut Response) + Send + Sync>;

#[cfg(feature = "serve")]
/// Answers a request that asks to switch protocols (a WebSocket): the
/// request as the connection received it, and the client's address (the
/// peer, or the address a trusted proxy forwarded, as the rate limit
/// resolves it). The handler returns the `101` response and takes the
/// upgraded connection with `hyper::upgrade::on`.
pub type Upgrade = Arc<
    dyn Fn(http::Request<hyper::body::Incoming>, Option<std::net::IpAddr>) -> http::Response<Body>
        + Send
        + Sync,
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

/// A server application; see the crate documentation.
pub struct ServerApp {
    routes: Vec<(Route, Arc<str>, MethodRouter<Guarded>)>,
    state: TypeMap,
    security: Security,
    prefix: String,
    before: Vec<Before>,
    after: Vec<After>,
    readiness: Vec<(String, Arc<dyn Fn() -> bool + Send + Sync>)>,
    report: Vec<String>,
    operations: Vec<crate::openapi::Operation>,
    openapi: Option<(String, String)>,
    extra: Vec<(String, Arc<dyn Fn() -> Response + Send + Sync>)>,
    cache: crate::cache::ResponseCache,
    #[cfg(feature = "serve")]
    upgrades: Vec<(String, Upgrade)>,
    pub(crate) web: Arc<crate::web::WebAssets>,
    deferred: Option<Arc<dyn crate::deferred::DeferredStore>>,
    owner_key: Option<[u8; 32]>,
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
            state: TypeMap::default(),
            security: Security::default(),
            prefix: String::new(),
            before: Vec::new(),
            after: Vec::new(),
            readiness: Vec::new(),
            report: Vec::new(),
            operations: Vec::new(),
            openapi: None,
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
    /// not run for an upgrade.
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

    /// Serves the API schema at `/openapi.json`.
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
        self.state.insert(value);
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
    /// changes on a restart.
    #[must_use]
    pub fn owner_key(mut self, key: &crate::config::Secret<[u8; 32]>) -> Self {
        self.owner_key = Some(crate::deferred::derive_key(key.expose()));
        self
    }

    /// Adds middleware that runs before routing.
    #[must_use]
    pub fn before(mut self, middleware: Before) -> Self {
        self.before.push(middleware);
        self
    }

    /// Adds middleware that runs after the handler.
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
                if cfg!(feature = "metrics") { "/metrics (feature `metrics`)" } else { "off (feature `metrics` not enabled)" }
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
        let owner_key = self.owner_key.unwrap_or_else(|| {
            let mut key = [0; 32];
            if getrandom::getrandom(&mut key).is_err() {
                // No randomness: every owner digest still differs by who is
                // signed in; only its secrecy is lost.
                key = crate::deferred::derive_key(&[0; 32]);
            }
            key
        });
        AppService(Arc::new(Inner {
            app: self,
            limiter: RateLimiter::default(),
            deferred,
            owner_key,
            owner_key_warned: AtomicBool::new(owner_key_configured),
            requests: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            micros: AtomicU64::new(0),
        }))
    }
}

pub(crate) struct Inner {
    pub(crate) app: ServerApp,
    limiter: RateLimiter,
    deferred: Arc<dyn crate::deferred::DeferredStore>,
    owner_key: [u8; 32],
    /// Whether the warning that owners fall back to this process's random
    /// key has been given (or is not needed: a key was configured).
    owner_key_warned: AtomicBool,
    requests: AtomicU64,
    errors: AtomicU64,
    micros: AtomicU64,
}

/// A running application: a `tower::Service` over `http` requests.
#[derive(Clone)]
pub struct AppService(pub(crate) Arc<Inner>);

impl AppService {
    /// Answers `request`, whose body is already read. `client` is the
    /// peer's address when known (it keys the rate limit).
    pub async fn handle(
        &self,
        request: http::Request<Bytes>,
        client: Option<SocketAddr>,
    ) -> Response {
        self.handle_within(request, client, None).await
    }

    /// [`Self::handle`] with the handler's `deadline`: every path that
    /// answers a request comes through here, so the metrics count it.
    async fn handle_within(
        &self,
        request: http::Request<Bytes>,
        client: Option<SocketAddr>,
        deadline: Option<std::time::Duration>,
    ) -> Response {
        let started = Instant::now();
        let response = self.contained(request, client, deadline).await;
        let inner = &self.0;
        inner.requests.fetch_add(1, Ordering::Relaxed);
        if response.status().is_server_error() {
            inner.errors.fetch_add(1, Ordering::Relaxed);
        }
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        inner.micros.fetch_add(micros, Ordering::Relaxed);
        response
    }

    /// [`Self::answer`] on a task of its own when there is a runtime, so a
    /// panicking handler is a `500` rather than a reset connection, and,
    /// with `deadline`, a handler slower than it is a `503` and is
    /// cancelled (`L9-F8`).
    async fn contained(
        &self,
        request: http::Request<Bytes>,
        client: Option<SocketAddr>,
        deadline: Option<std::time::Duration>,
    ) -> Response {
        if tokio::runtime::Handle::try_current().is_err() {
            return self.answer(request, client).await;
        }
        let service = self.clone();
        let task = tokio::spawn(catch_async(async move { service.answer(request, client).await }));
        let abort = task.abort_handle();
        let joined = match deadline {
            Some(deadline) => tokio::time::timeout(deadline, task).await.ok(),
            None => Some(task.await),
        };
        let mut response = match joined {
            Some(Ok(Ok(response))) => return response,
            // Its offloaded work was dropped: cancelled, as below.
            Some(Ok(Err(payload))) if is_cancellation(&*payload) => {
                ServerError::new(StatusCode::SERVICE_UNAVAILABLE, panic_message(&*payload))
                    .render(false)
            }
            Some(_) => ServerError::internal("the handler panicked").render(false),
            None => {
                abort.abort();
                ServerError::new(StatusCode::SERVICE_UNAVAILABLE, "The request took too long")
                    .render(false)
            }
        };
        secure_headers(response.headers_mut(), &self.0.app.security, "", false);
        response
    }

    #[allow(clippy::too_many_lines, reason = "the request pipeline, one step after another")]
    async fn answer(&self, request: http::Request<Bytes>, client: Option<SocketAddr>) -> Response {
        let app = &self.0.app;
        let (parts, body) = request.into_parts();
        let wants_json =
            parts.headers.get(header::ACCEPT).and_then(|value| value.to_str().ok()).is_some_and(
                |accept| accept.contains("application/json") && !accept.contains("text/html"),
            );
        // Every early answer carries the security headers too (`L9-F41`).
        let early = |mut response: Response| {
            secure_headers(response.headers_mut(), &app.security, "", false);
            response
        };
        let fail = |error: ServerError| early(error.render(wants_json));

        let Some(path) = parts.uri.path().strip_prefix(app.prefix.as_str()) else {
            return fail(ServerError::not_found());
        };
        let path = if path.is_empty() { "/".to_owned() } else { path.to_owned() };
        if !path.starts_with('/') {
            return fail(ServerError::not_found());
        }

        let address = app.security.client_address(client.map(|peer| peer.ip()), &parts.headers);
        if let Some(limit) = app.security.rate_limit {
            let key = address.map_or_else(
                || "unknown".to_owned(),
                |address| crate::security::client_bucket(address).to_string(),
            );
            if let Err(wait) = self.0.limiter.take(&key, limit) {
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

        if let Some(response) = self.operational(&path) {
            return early(response);
        }
        // An asset keeps the headers it was built with: a worker script
        // takes its policy from its own response, and the page's
        // policy is the one it must run under.
        if let Some(response) = app.web.asset(&path, &app.prefix) {
            return response;
        }
        // A server call from a page of another build: the page reloads
        // rather than speak an old wire format.
        if path.starts_with("/_fn/") {
            let ours =
                app.web.version.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let theirs = parts.headers.get("x-rn-fn-version").and_then(|value| value.to_str().ok());
            if let (Some(ours), Some(theirs)) = (ours, theirs) {
                if ours != theirs {
                    let mut response = (
                        StatusCode::CONFLICT,
                        crate::response::Json(
                            serde_json::json!({ "error": "version", "version": ours }),
                        ),
                    )
                        .into_response();
                    secure_headers(response.headers_mut(), &app.security, "", false);
                    return response;
                }
            }
        }

        let Some((params, order, pattern, router)) =
            app.routes.iter().find_map(|(route, pattern, router)| {
                Some((
                    route.matches(&path)?,
                    route.parameter_names().into_iter().map(str::to_owned).collect(),
                    pattern,
                    router,
                ))
            })
        else {
            return fail(ServerError::not_found());
        };
        let Some(handler) = router.handler(&parts.method) else {
            let mut response =
                fail(ServerError::new(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed"));
            let allow =
                router.methods().iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
            if let Ok(value) = HeaderValue::from_str(&allow) {
                response.headers_mut().insert(header::ALLOW, value);
            }
            return response;
        };

        let scope = RequestScope::default();
        let mut context = RequestContext {
            method: parts.method.clone(),
            path,
            route: Arc::clone(pattern),
            query: parts.uri.query().unwrap_or_default().to_owned(),
            headers: parts.headers,
            body,
            params,
            param_order: order,
            state: Arc::new(app.state.clone()),
            values: TypeMap::default(),
            scope: scope.clone(),
            client,
            address,
            personal: crate::request::Personal::default(),
        };
        let existing = context.cookie_unnoted(CSRF_COOKIE).map(str::to_owned);
        let issued = existing.is_none();
        let csrf = existing.unwrap_or_else(|| random_token(24));
        let nonce = random_token(16);
        context.insert(CsrfToken(csrf.clone()));
        context.insert(CspNonce(nonce.clone()));
        if let Some(limits) = parts.extensions.get::<rustnative_web::HostLimits>() {
            context.insert(limits.clone());
        }

        for middleware in &app.before {
            if let Err(error) = middleware(&mut context) {
                return fail(error);
            }
        }
        // Deferred writes (`crate::deferred`): every answer no shared cache
        // keeps names its owner, and a write queued under another owner is
        // refused before anything runs (`L7-F6`, `L8-F8`).
        let owner_key = &self.0.owner_key;
        let owner = crate::deferred::owner(&context, owner_key);
        // Only on answers no shared cache keeps: a cached answer must not
        // name one person's owner to another (whose worker would then drop
        // their queued writes).
        let with_owner = |mut response: Response, owner: &str| {
            let shared = matches!(parts.method, Method::GET | Method::HEAD)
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
            if !shared {
                if let Ok(value) = HeaderValue::from_str(owner) {
                    response.headers_mut().insert(crate::deferred::OWNER, value);
                }
            }
            response
        };
        if context
            .headers
            .get(crate::deferred::OWNER)
            .is_some_and(|theirs| theirs.as_bytes() != owner.as_bytes())
        {
            return with_owner(
                fail(ServerError::new(
                    StatusCode::FORBIDDEN,
                    "owner: this write was queued by someone else",
                )),
                &owner,
            );
        }
        if let Some(gate) = &router.gate {
            if let Err(error) = gate(&mut context) {
                return fail(error);
            }
        }
        if app.security.csrf && !router.csrf_exempt {
            if let Err(error) = check_csrf(&context) {
                return fail(error);
            }
        }
        // A write repeating an idempotency key runs once (`L7-F6`, `L8-F8`).
        let mut settle = crate::deferred::Settle {
            store: self.0.deferred.as_ref(),
            owner: owner.clone(),
            key: None,
        };
        let mut forgot = false;
        if context.method != Method::GET && context.method != Method::HEAD {
            if let Some(key) = context.headers.get(crate::deferred::IDEMPOTENCY_KEY) {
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
                    eprintln!(
                        "rustnative-server: deferred writes: no ServerApp::owner_key is configured, \
                         and neither sessions nor bearer tokens key this write's owner, so owners \
                         are keyed by a random key made for this process; a service run as \
                         several instances must configure the same owner_key on each \
                         (rustnative_server::deferred)"
                    );
                }
                let bucket = crate::deferred::bucket(&context, &owner);
                let claim = self.0.deferred.claim(&owner, &bucket, key, fingerprint);
                forgot = matches!(claim, crate::deferred::Claim::Run { forgot: true });
                if let Some(mut response) = crate::deferred::answer(claim) {
                    secure_headers(response.headers_mut(), &app.security, "", false);
                    return with_owner(response, &owner);
                }
                settle.key = Some(key.to_owned());
            }
        }

        let head = context.method == Method::HEAD;
        // Cached public GETs: the handler's output is reused as it was.
        let cache_key = (context.method == Method::GET && router.access == "public")
            .then_some(router.cache)
            .flatten()
            .map(|(tags, ttl)| {
                (crate::cache::key(&context.path, &context.query, &context.headers), tags, ttl)
            });
        let after_context = RequestContext {
            method: context.method.clone(),
            path: context.path.clone(),
            route: Arc::clone(&context.route),
            query: context.query.clone(),
            headers: context.headers.clone(),
            body: Bytes::new(),
            params: context.params.clone(),
            param_order: context.param_order.clone(),
            state: Arc::clone(&context.state),
            values: context.values.clone(),
            scope: scope.clone(),
            client,
            address,
            personal: crate::request::Personal::default(),
        };
        let guard = ScopeGuard(scope);
        let cached = cache_key.as_ref().and_then(|(key, _, _)| app.cache.get(key));
        let hit = cached.is_some();
        let request = crate::web::request_info(&after_context, &nonce, &csrf, &owner);
        let explain = app.web.explain.load(Ordering::Relaxed)
            && after_context.query.split('&').any(|pair| pair == "_rn_explain");
        // What the handler reads decides whether its output may be shared;
        // what the middleware before it read does not.
        let personal = crate::request::Personal::default();
        context.personal = personal.clone();
        let mut response = if let Some(response) = cached {
            response
        } else {
            let response = handler(context).await;
            if explain {
                crate::web::explain(&app.web, &app.prefix, response, request)
            } else {
                let shared = (!personal.read()).then(|| {
                    crate::cache::key(
                        &after_context.path,
                        &after_context.query,
                        &after_context.headers,
                    )
                });
                crate::web::render_pending(&app.web, &app.prefix, response, request, shared).await
            }
        };
        drop(guard);
        let streaming = response.extensions().get::<crate::body::Streaming>().is_some();
        if let Some((key, tags, ttl)) = cache_key.filter(|_| !streaming) {
            if !hit && !personal.read() {
                app.cache.put(key, &response, tags, ttl);
            }
            response
                .headers_mut()
                .insert("x-cache", HeaderValue::from_static(if hit { "hit" } else { "miss" }));
        }

        if let Some(error) = response.extensions().get::<ServerError>().cloned() {
            response = error.render(wants_json);
        }
        settle.answered(&response, streaming);
        for middleware in &app.after {
            middleware(&after_context, &mut response);
        }
        // The owner after the handler: signing in or out changes it.
        let mut response = with_owner(response, &crate::deferred::owner(&after_context, owner_key));
        if forgot {
            response.headers_mut().insert(crate::deferred::FORGOT, HeaderValue::from_static("1"));
        }
        let wasm = response.extensions().get::<crate::security::WasmPage>().is_some();
        secure_headers(response.headers_mut(), &app.security, &nonce, wasm);
        if issued {
            let cookie = Cookie::new(CSRF_COOKIE, csrf).map(|c| c.readable_by_script().strict());
            if let Some(value) =
                cookie.ok().and_then(|cookie| HeaderValue::from_str(&cookie.to_string()).ok())
            {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
        }
        if head {
            *response.body_mut() = Bytes::new();
            response.extensions_mut().remove::<crate::body::Streaming>();
        }
        response
    }

    /// `/healthz`, `/readyz`, and `/metrics`.
    fn operational(&self, path: &str) -> Option<Response> {
        let inner = &self.0;
        if let Some((_, build)) = inner.app.extra.iter().find(|(candidate, _)| candidate == path) {
            return Some(build());
        }
        if path == "/openapi.json" {
            if let Some((title, version)) = &inner.app.openapi {
                let document = inner.app.openapi_document(title, version);
                return Some(crate::response::Json(document).into_response());
            }
        }
        match path {
            "/healthz" if cfg!(feature = "health") => Some("ok".into_response()),
            "/readyz" if cfg!(feature = "health") => {
                let failing = inner
                    .app
                    .readiness
                    .iter()
                    .filter(|(_, check)| !check())
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>();
                Some(if failing.is_empty() {
                    "ready".into_response()
                } else {
                    (StatusCode::SERVICE_UNAVAILABLE, format!("not ready: {}", failing.join(", ")))
                        .into_response()
                })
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
    /// and returns.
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
                let io = hyper_util::rt::TokioIo::new(crate::stall::WriteDeadline::new(
                    stream,
                    header_timeout,
                    service.0.app.security.min_send_rate,
                ));
                let answer = move |request: http::Request<hyper::body::Incoming>| {
                    let service = service.clone();
                    async move {
                        let upgrade = service
                            .0
                            .app
                            .upgrades
                            .iter()
                            .find(|(path, _)| request.uri().path() == path)
                            .map(|(_, handler)| Arc::clone(handler));
                        if let Some(handler) = upgrade {
                            let security = &service.0.app.security;
                            let client =
                                security.client_address(Some(peer.ip()), request.headers());
                            // An upgrade counts against the client's rate
                            // limit like any request (`L9-F8`).
                            if let Some(limit) = security.rate_limit {
                                let key = client.map_or_else(
                                    || "unknown".to_owned(),
                                    |address| crate::security::client_bucket(address).to_string(),
                                );
                                if service.0.limiter.take(&key, limit).is_err() {
                                    let mut response = ServerError::new(
                                        StatusCode::TOO_MANY_REQUESTS,
                                        "Too many requests",
                                    )
                                    .render(false);
                                    secure_headers(response.headers_mut(), security, "", false);
                                    return Ok::<_, Infallible>(into_body(response));
                                }
                            }
                            return Ok(handler(request, client));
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
        let _ =
            tokio::time::timeout(grace, async { while connections.join_next().await.is_some() {} })
                .await;
        connections.shutdown().await;
        result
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
        let limit = self.0.app.security.body_limit;
        let collect = Limited::new(body, limit).collect();
        // The deadline is the application's own listener's: a host the
        // application is mounted in keeps its own timers.
        let collected = match deadline {
            Some(deadline) => tokio::time::timeout(deadline, collect).await.ok(),
            None => Some(collect.await),
        };
        let refused = |status: StatusCode, message: &str| {
            let mut response = ServerError::new(status, message).render(false);
            secure_headers(response.headers_mut(), &self.0.app.security, "", false);
            response
        };
        let response = match collected {
            Some(Ok(collected)) => {
                let request = http::Request::from_parts(parts, collected.to_bytes());
                match deadline {
                    // On the application's own listener the handler has its
                    // deadline too.
                    Some(_) => {
                        let handler = self.0.app.security.handler_timeout;
                        self.handle_within(request, client, Some(handler)).await
                    }
                    None => self.handle(request, client).await,
                }
            }
            // Too large only when the limit was what stopped it; a client
            // that went away mid-body is a bad request (`L9-F41`).
            Some(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                refused(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large")
            }
            Some(Err(_)) => {
                refused(StatusCode::BAD_REQUEST, "The request's body could not be read")
            }
            None => refused(StatusCode::REQUEST_TIMEOUT, "The request took too long"),
        };
        into_body(response)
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
