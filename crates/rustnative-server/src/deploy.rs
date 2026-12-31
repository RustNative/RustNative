//! Deployment (`PLAN.md` Milestone 50): the adapter contract, a long-lived
//! local deployment with immutable revisions and percentage traffic
//! splitting, and infrastructure descriptions for containers.
//!
//! A [`Revision`] is one immutable build of the application, listening on
//! its own address. The [`TrafficSplitter`] is a small reverse proxy in
//! front of the revisions: it sends each client to a revision by weight
//! (the same client to the same revision, by a hash of its address), lets
//! a named revision be previewed with `x-revision` by whoever holds the
//! deployment's preview token, and moves traffic —
//! promote, roll back — without restarting anything. [`LocalAdapter`]
//! drives it for a [`Target`] — a long-lived server, a static host, a
//! function runtime, or an edge host (Web milestone K), each revision being
//! the server, `rustnative serve static`, `serve lambda`, or `serve wagi`
//! on its own port. [`container`] writes the descriptions a container
//! platform takes, and [`serverless`] the ones a function runtime (an AWS
//! SAM template) and an edge host (a Spin manifest) take.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use rustnative_core::AppError;
use rustnative_core::services::in_the_clear;
use serde::{Deserialize, Serialize};

use crate::config::Secret;
use crate::response::{Response, ServerError};

/// What a host allows each request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLimits {
    /// The longest a request may run.
    pub deadline: Option<Duration>,
    /// Memory, in megabytes.
    pub memory_mb: Option<u64>,
    /// The file system: `read-write`, `read-only`, or `none`.
    pub filesystem: String,
    /// The largest request payload.
    pub payload_bytes: Option<u64>,
}

/// Where a deployment runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Target {
    /// A long-lived server.
    #[default]
    Server,
    /// Static files on a static host or content network.
    Static,
    /// A function per request, on a function runtime (AWS Lambda's API).
    Function,
    /// A WebAssembly module per request, on an edge host (WAGI).
    Edge,
}

impl Target {
    /// Its name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Server => "local server",
            Self::Static => "static host",
            Self::Function => "function runtime",
            Self::Edge => "edge host",
        }
    }

    /// What its host allows each request: the defaults of the emulators,
    /// which follow the common providers'.
    #[must_use]
    pub fn limits(self) -> HostLimits {
        match self {
            Self::Server => HostLimits {
                deadline: None,
                memory_mb: None,
                filesystem: "read-write".into(),
                payload_bytes: Some(1024 * 1024),
            },
            Self::Static => HostLimits {
                deadline: None,
                memory_mb: None,
                filesystem: "none".into(),
                payload_bytes: Some(0),
            },
            Self::Function => HostLimits {
                deadline: Some(Duration::from_secs(10)),
                memory_mb: Some(128),
                // `/tmp`, per instance.
                filesystem: "read-write".into(),
                payload_bytes: Some(6 * 1024 * 1024),
            },
            Self::Edge => HostLimits {
                deadline: Some(Duration::from_secs(30)),
                memory_mb: Some(128),
                filesystem: "none".into(),
                payload_bytes: Some(6 * 1024 * 1024),
            },
        }
    }
}

/// One immutable build, serving at an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// Its name (`r3`, a commit hash).
    pub name: String,
    /// Where it listens: on this machine, unless
    /// [`TrafficSplitter::allow_plain_http`] was said.
    pub address: SocketAddr,
}

/// Where traffic goes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeploymentStatus {
    /// Every revision.
    pub revisions: Vec<Revision>,
    /// The share of traffic each named revision takes, in percent.
    pub weights: BTreeMap<String, u8>,
    /// The revision to roll back to.
    pub previous: Option<String>,
}

/// Why a deployment was not changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeployError {
    /// There is a revision of this name, and revisions are immutable.
    Exists(String),
    /// There is no revision of this name.
    NoRevision(String),
    /// There is no revision to go back to.
    NoPrevious,
    /// No other revision could serve this many percent of the clients, which
    /// the promotion would have left to nobody.
    NoOther(u8),
    /// The revision is on another machine, and what visitors send it, their
    /// cookies too, would go there unencrypted
    /// ([`TrafficSplitter::allow_plain_http`]).
    PlainText {
        /// That machine.
        host: std::net::IpAddr,
    },
    /// The target's own error.
    Other(AppError),
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists(name) => {
                write!(formatter, "revision {name} exists; revisions are immutable")
            }
            Self::NoRevision(name) => write!(formatter, "no revision {name}"),
            Self::NoPrevious => formatter.write_str("there is no previous revision"),
            Self::NoOther(percent) => write!(
                formatter,
                "no other revision serves the remaining {percent}% of clients; nothing was changed"
            ),
            Self::PlainText { host } => write!(
                formatter,
                "a revision on {host} would get visitors' requests, their cookies too, over plain \
                 http: allow it with `allow_plain_http`, or `rustnative deploy local start \
                 --allow-plain-http`, for a network that you trust"
            ),
            Self::Other(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for DeployError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Other(error) => Some(error.as_error()),
            Self::Exists(_)
            | Self::NoRevision(_)
            | Self::NoPrevious
            | Self::NoOther(_)
            | Self::PlainText { .. } => None,
        }
    }
}

/// What a deployment target does.
#[async_trait::async_trait]
pub trait DeploymentAdapter: Send + Sync {
    /// The target's name.
    fn name(&self) -> &str;
    /// What the target allows each request.
    fn limits(&self) -> HostLimits;
    /// Adds a revision, taking no traffic (a preview).
    ///
    /// # Errors
    ///
    /// The target refused.
    async fn deploy(&self, revision: Revision) -> Result<(), DeployError>;
    /// Sends `percent` of traffic to `revision`, the rest to the current one.
    ///
    /// # Errors
    ///
    /// No such revision, or no other one that could serve the rest of the
    /// clients; nothing is changed then.
    async fn promote(&self, revision: &str, percent: u8) -> Result<(), DeployError>;
    /// Sends all traffic back to the previous revision.
    ///
    /// # Errors
    ///
    /// There is none.
    async fn rollback(&self) -> Result<(), DeployError>;
    /// Where traffic goes.
    ///
    /// # Errors
    ///
    /// The target could not be asked. An empty [`DeploymentStatus`] says
    /// something else: that it has no revision.
    fn status(&self) -> Result<DeploymentStatus, DeployError>;
}

/// The reverse proxy in front of the revisions. Its listener keeps the
/// same resource limits as an application's own: the body limit, the
/// connection ceiling, and the header and body timeouts of a
/// [`crate::Security`] ([`Self::with_limits`]; the defaults otherwise).
///
/// A preview (`x-revision: <name>`) reaches a revision that takes no
/// traffic yet, so it is refused unless the request also presents the
/// preview token ([`Self::with_preview_token`]) as `x-preview-token`. A
/// splitter without one serves no previews.
///
/// It passes requests on over plain HTTP, so its revisions are on this machine
/// unless [`Self::allow_plain_http`] is said.
#[derive(Clone)]
pub struct TrafficSplitter {
    status: Arc<Mutex<DeploymentStatus>>,
    limits: Arc<crate::Security>,
    preview_token: Option<Secret<String>>,
    plain_http: bool,
}

impl Default for TrafficSplitter {
    fn default() -> Self {
        Self {
            status: Arc::default(),
            limits: Arc::new(crate::Security::default()),
            preview_token: None,
            plain_http: false,
        }
    }
}

fn bucket(key: &str) -> u8 {
    // FNV-1a: stable across processes, so a client keeps its revision.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    u8::try_from(hash % 100).unwrap_or(0)
}

impl TrafficSplitter {
    /// A splitter with no revisions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the listener's limits from `security`: `body_limit`,
    /// `max_connections`, `header_timeout`, `min_send_rate`, and `body_timeout`.
    #[must_use]
    pub fn with_limits(mut self, security: &crate::Security) -> Self {
        self.limits = Arc::new(security.clone());
        self
    }

    /// Serves previews to requests that present `token` as
    /// `x-preview-token`.
    #[must_use]
    pub fn with_preview_token(mut self, token: impl Into<String>) -> Self {
        self.preview_token = Some(Secret::new(token.into()));
        self
    }

    /// Takes revisions on other machines too. Anyone on the way to them can
    /// read what visitors send, their cookies too, and answer in the revision's
    /// place: for a network that you trust, such as a private one of containers.
    #[must_use]
    pub const fn allow_plain_http(mut self) -> Self {
        self.plain_http = true;
        self
    }

    /// Whether this splitter may send visitors to `address`.
    fn admits(&self, address: SocketAddr) -> Result<(), DeployError> {
        if !self.plain_http && in_the_clear(&format!("http://{address}")) {
            return Err(DeployError::PlainText { host: address.ip() });
        }
        Ok(())
    }

    /// Whether `presented` is this splitter's preview token.
    fn admits_preview(&self, presented: Option<&[u8]>) -> bool {
        match (&self.preview_token, presented) {
            (Some(token), Some(presented)) => {
                crate::constant_time_eq(presented, token.expose().as_bytes())
            }
            _ => false,
        }
    }

    /// Where traffic goes.
    #[must_use]
    pub fn status(&self) -> DeploymentStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn update(
        &self,
        change: impl FnOnce(&mut DeploymentStatus) -> Result<(), DeployError>,
    ) -> Result<(), DeployError> {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The revision a request goes to: the previewed one if it names one
    /// (`x-revision`), else by the client's bucket and the weights. It does
    /// not check the preview token; [`Self::forward`] does.
    #[must_use]
    pub fn choose(&self, client: &str, preview: Option<&str>) -> Option<Revision> {
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(name) = preview {
            return status.revisions.iter().find(|revision| revision.name == name).cloned();
        }
        let bucket = bucket(client);
        let mut floor = 0u16;
        for (name, weight) in &status.weights {
            floor += u16::from(*weight);
            if u16::from(bucket) < floor {
                return status.revisions.iter().find(|revision| &revision.name == name).cloned();
            }
        }
        None
    }

    /// Forwards `request` to the chosen revision, telling it the client's
    /// address in `x-forwarded-for`. That replaces what the client sent
    /// under this name, and every other field that says where a request came
    /// from (`forwarded`, `x-forwarded-…`, `x-real-ip`) is dropped, so a
    /// revision may believe them (migration, 2026-12: they were passed on).
    /// A request naming a revision in `x-revision` without the preview token
    /// is `403`. Neither header reaches the revision.
    ///
    /// What is about one connection stays on it, both ways: `connection`,
    /// the fields it names, and the rest of RFC 9110 section 7.6.1, so an
    /// upgrade (a `WebSocket`) does not pass. A request whose length is
    /// stated in two ways is `400`, and such an answer `502`.
    pub async fn forward(&self, mut request: http::Request<Bytes>, client: SocketAddr) -> Response {
        let headers = request.headers_mut();
        let presented = headers.remove("x-preview-token");
        let preview = headers.remove("x-revision");
        if crate::framing::of(headers).is_none() {
            return self.refusal(&ServerError::bad_request("The request's length is not clear"));
        }
        crate::framing::strip(headers);
        // The body is whole here: its length is written anew.
        headers.remove(http::header::CONTENT_LENGTH);
        let origins: Vec<_> = headers
            .keys()
            .filter(|name| {
                let name = name.as_str();
                name.starts_with("x-forwarded-") || matches!(name, "forwarded" | "x-real-ip")
            })
            .cloned()
            .collect();
        for name in origins {
            headers.remove(name);
        }
        if let Ok(value) = http::HeaderValue::from_str(&client.ip().to_string()) {
            headers.insert("x-forwarded-for", value);
        }
        let preview = match preview {
            None => None,
            Some(_)
                if !self.admits_preview(presented.as_ref().map(http::HeaderValue::as_bytes)) =>
            {
                return self.refusal(&ServerError::new(
                    http::StatusCode::FORBIDDEN,
                    "Previewing a revision needs this deployment's preview token",
                ));
            }
            Some(name) => Some(name.to_str().unwrap_or_default().to_owned()),
        };
        let Some(revision) = self.choose(&client.ip().to_string(), preview.as_deref()) else {
            return self.refusal(&ServerError::new(
                http::StatusCode::SERVICE_UNAVAILABLE,
                "No revision is serving",
            ));
        };
        match forward_to(revision.address, request).await {
            Ok(mut response) => {
                if let Ok(value) = http::HeaderValue::from_str(&revision.name) {
                    response.headers_mut().insert("x-served-by", value);
                }
                response
            }
            Err(error) => {
                let error = format!("revision {}: {error}", revision.name);
                self.refusal(&ServerError::new(http::StatusCode::BAD_GATEWAY, error))
            }
        }
    }

    /// `error` as the splitter's own answer, with the headers an
    /// application's has.
    fn refusal(&self, error: &ServerError) -> Response {
        let mut response = error.render(false);
        crate::security::secure_headers(response.headers_mut(), &self.limits, "", false);
        response
    }

    /// Serves the proxy on `listener`, until the listener itself fails.
    /// A request body over the body limit is `413`, and one slower than
    /// the body timeout `408`; an accept error a peer or a passing
    /// shortage caused is waited out.
    pub async fn serve(self, listener: tokio::net::TcpListener) {
        let slots = Arc::new(tokio::sync::Semaphore::new(self.limits.max_connections));
        while let Ok((stream, peer)) = crate::listen::accept(&listener).await {
            let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else { continue };
            let splitter = self.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let header_timeout = splitter.limits.header_timeout;
                // A peer that stops reading its answer gives its slot back.
                let io = hyper_util::rt::TokioIo::new(crate::listen::WriteDeadline::new(
                    stream,
                    header_timeout,
                    splitter.limits.min_send_rate,
                ));
                let service = hyper::service::service_fn(
                    move |request: http::Request<hyper::body::Incoming>| {
                        let splitter = splitter.clone();
                        async move {
                            let response = splitter.collect_and_forward(request, peer).await;
                            Ok::<_, std::convert::Infallible>(response.map(Full::new))
                        }
                    },
                );
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a connection that fails ends only itself; the listener keeps serving"
                )]
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(header_timeout)
                    .serve_connection(io, service)
                    .await;
            });
        }
    }

    async fn collect_and_forward(
        &self,
        request: http::Request<hyper::body::Incoming>,
        peer: SocketAddr,
    ) -> Response {
        let (parts, body) = request.into_parts();
        let limits = &self.limits;
        match crate::app::collect(body, limits.body_limit, Some(limits.body_timeout)).await {
            Ok(body) => self.forward(http::Request::from_parts(parts, body), peer).await,
            Err((status, message)) => self.refusal(&ServerError::new(status, message)),
        }
    }
}

/// The longest answer of a revision passed on: it is held in memory.
const LONGEST_ANSWER: usize = 64 * 1024 * 1024;

/// How long a revision has for its whole answer. A revision's own handler
/// deadline ([`crate::Security::handler_timeout`]) ends long before.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// `revision`'s answer to `request`, whole: one that is cut short, too
/// long, or too late is an error, and its connection is closed (`L9-F23`).
async fn forward_to(
    address: SocketAddr,
    request: http::Request<Bytes>,
) -> Result<Response, String> {
    tokio::time::timeout(ANSWER_TIMEOUT, exchange_with(address, request))
        .await
        .unwrap_or_else(|_| Err("the revision took too long".to_owned()))
}

async fn exchange_with(
    address: SocketAddr,
    request: http::Request<Bytes>,
) -> Result<Response, String> {
    let stream =
        tokio::net::TcpStream::connect(address).await.map_err(|error| error.to_string())?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .map_err(|error| error.to_string())?;
    tokio::spawn(connection);
    let (parts, body) = request.into_parts();
    let response = sender
        .send_request(http::Request::from_parts(parts, Full::new(body)))
        .await
        .map_err(|error| error.to_string())?;
    let (mut parts, body) = response.into_parts();
    if crate::framing::of(&parts.headers).is_none() {
        return Err("the answer's length is not clear".to_owned());
    }
    crate::framing::strip(&mut parts.headers);
    let body = http_body_util::Limited::new(body, LONGEST_ANSWER)
        .collect()
        .await
        .map_err(|error| error.to_string())?
        .to_bytes();
    Ok(http::Response::from_parts(parts, body))
}

/// A deployment on this machine: revisions are processes on local ports (or,
/// with [`Self::allow_plain_http`], elsewhere) behind a [`TrafficSplitter`] — servers, or, for the other targets, the
/// emulators serving each revision's artifact.
#[derive(Clone, Default)]
pub struct LocalAdapter {
    splitter: TrafficSplitter,
    target: Target,
}

impl LocalAdapter {
    /// An adapter over `splitter`, for a long-lived server.
    #[must_use]
    pub fn new(splitter: TrafficSplitter) -> Self {
        Self { splitter, target: Target::Server }
    }

    /// An adapter for `target`.
    #[must_use]
    pub fn for_target(target: Target) -> Self {
        Self { splitter: TrafficSplitter::new(), target }
    }

    /// This adapter, its splitter serving previews to requests that
    /// present `token` ([`TrafficSplitter::with_preview_token`]).
    #[must_use]
    pub fn with_preview_token(mut self, token: impl Into<String>) -> Self {
        self.splitter = self.splitter.with_preview_token(token);
        self
    }

    /// This adapter, its splitter taking revisions on other machines too
    /// ([`TrafficSplitter::allow_plain_http`]).
    #[must_use]
    pub fn allow_plain_http(mut self) -> Self {
        self.splitter = self.splitter.allow_plain_http();
        self
    }

    /// Its target.
    #[must_use]
    pub const fn target(&self) -> Target {
        self.target
    }
}

#[async_trait::async_trait]
impl DeploymentAdapter for LocalAdapter {
    fn name(&self) -> &'static str {
        self.target.name()
    }

    fn limits(&self) -> HostLimits {
        self.target.limits()
    }

    async fn deploy(&self, revision: Revision) -> Result<(), DeployError> {
        self.splitter.admits(revision.address)?;
        self.splitter.update(|status| {
            if status.revisions.iter().any(|existing| existing.name == revision.name) {
                return Err(DeployError::Exists(revision.name));
            }
            if status.weights.is_empty() {
                // The first revision takes all the traffic.
                status.weights.insert(revision.name.clone(), 100);
            }
            status.revisions.push(revision);
            Ok(())
        })
    }

    async fn promote(&self, revision: &str, percent: u8) -> Result<(), DeployError> {
        self.splitter.update(|status| {
            if !status.revisions.iter().any(|existing| existing.name == revision) {
                return Err(DeployError::NoRevision(revision.to_owned()));
            }
            // Who serves the rest: the heaviest of the others, also when the
            // promoted one is the heaviest itself; with no other serving, the
            // one a rollback goes to.
            let other = status
                .weights
                .iter()
                .filter(|(name, _)| *name != revision)
                .max_by_key(|(_, weight)| **weight)
                .map(|(name, _)| name.clone())
                .or_else(|| status.previous.clone().filter(|name| name != revision));
            let percent = percent.min(100);
            if percent < 100 && other.is_none() {
                return Err(DeployError::NoOther(100 - percent));
            }
            // A rollback goes to who served before the promoted one came in.
            // One that serves already changes nothing in that: taking all the
            // clients back from a canary must not make the canary the goal.
            let joins = !status.weights.contains_key(revision);
            status.weights.clear();
            status.weights.insert(revision.to_owned(), percent);
            if let Some(other) = other {
                if percent < 100 {
                    status.weights.insert(other.clone(), 100 - percent);
                }
                if joins {
                    status.previous = Some(other);
                }
            }
            Ok(())
        })
    }

    async fn rollback(&self) -> Result<(), DeployError> {
        self.splitter.update(|status| {
            let previous = status.previous.take().ok_or(DeployError::NoPrevious)?;
            status.weights.clear();
            status.weights.insert(previous, 100);
            Ok(())
        })
    }

    fn status(&self) -> Result<DeploymentStatus, DeployError> {
        Ok(self.splitter.status())
    }
}

#[derive(Deserialize)]
struct Promotion {
    revision: String,
    percent: u8,
}

/// Whether the control API on `port` may answer `request`: it names this
/// loopback listener in `Host` (a page whose name rebinds to 127.0.0.1
/// still sends its own), no browser page sent it (`Origin`,
/// `Sec-Fetch-Site`), and it presents `token` as a bearer token.
fn admit_control(
    request: &crate::RequestContext,
    port: u16,
    token: &Secret<String>,
) -> Result<(), ServerError> {
    let host = request.header("host").unwrap_or_default().to_ascii_lowercase();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err(ServerError::new(
            http::StatusCode::FORBIDDEN,
            "The control API answers only 127.0.0.1 and localhost",
        ));
    }
    let from_a_page = request.headers().contains_key(http::header::ORIGIN)
        || request.headers().get_all("sec-fetch-site").iter().any(|site| site != "none");
    if from_a_page {
        return Err(ServerError::new(
            http::StatusCode::FORBIDDEN,
            "The control API does not answer web pages",
        ));
    }
    let presented = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !crate::constant_time_eq(presented.as_bytes(), token.expose().as_bytes()) {
        return Err(ServerError::new(
            http::StatusCode::UNAUTHORIZED,
            "The control API needs this run's token",
        ));
    }
    Ok(())
}

impl LocalAdapter {
    /// The control API `rustnative deploy local` speaks, to serve on
    /// loopback port `port` only: `GET /status`, `GET /target` (its name
    /// and limits), `POST /revisions` (a [`Revision`]), `POST /promote`
    /// (`{ revision, percent }`), and `POST /rollback`.
    ///
    /// Whoever drives it decides where the public proxy sends every
    /// client, so every request must present `token` (`Authorization:
    /// Bearer`), name `127.0.0.1:<port>` or `localhost:<port>` as its
    /// `Host`, and carry no sign of coming from a web page; bodies must be
    /// `application/json`.
    #[must_use]
    pub fn control(&self, port: u16, token: impl Into<String>) -> crate::ServerApp {
        let (status, deploying, promoting, rolling) =
            (self.clone(), self.clone(), self.clone(), self.clone());
        let target = self.target;
        let token = Secret::<String>::new(token.into());
        crate::ServerApp::new()
            // The bearer token is the request-forgery defence: there are no
            // cookies to forge with.
            .security(crate::Security { csrf: false, hsts: false, ..crate::Security::default() })
            .before(Arc::new(move |request: &mut crate::RequestContext| {
                admit_control(request, port, &token)
            }))
            .route(
                "/target",
                crate::get(move || async move {
                    crate::Json(serde_json::json!({
                        "target": target,
                        "name": target.name(),
                        "limits": target.limits(),
                    }))
                })
                .public(),
            )
            .route(
                "/status",
                crate::get(move || {
                    let adapter = status.clone();
                    async move { crate::Json(adapter.splitter.status()) }
                })
                .public(),
            )
            .route(
                "/revisions",
                crate::post(move |crate::Json(revision): crate::Json<Revision>| {
                    let adapter = deploying.clone();
                    async move {
                        adapter
                            .deploy(revision)
                            .await
                            .map(|()| crate::Json(adapter.splitter.status()))
                            .map_err(|error| ServerError::bad_request(error.to_string()))
                    }
                })
                .public(),
            )
            .route(
                "/promote",
                crate::post(move |crate::Json(promotion): crate::Json<Promotion>| {
                    let adapter = promoting.clone();
                    async move {
                        adapter
                            .promote(&promotion.revision, promotion.percent)
                            .await
                            .map(|()| crate::Json(adapter.splitter.status()))
                            .map_err(|error| ServerError::bad_request(error.to_string()))
                    }
                })
                .public(),
            )
            .route(
                "/rollback",
                crate::post(move || {
                    let adapter = rolling.clone();
                    async move {
                        adapter
                            .rollback()
                            .await
                            .map(|()| crate::Json(adapter.splitter.status()))
                            .map_err(|error| ServerError::bad_request(error.to_string()))
                    }
                })
                .public(),
            )
    }

    /// The splitter this adapter drives.
    #[must_use]
    pub fn splitter(&self) -> TrafficSplitter {
        self.splitter.clone()
    }
}

/// Infrastructure descriptions for container platforms.
///
/// Every description keeps the root filesystem read-only and gives the
/// application one writable place for its state — the SQLite database, the
/// durable job queue, workflows, actors (`db` is a default feature) — at
/// [`DATA_DIR`](container::DATA_DIR) (or systemd's state directory), which is also the working
/// directory, so a relative database path such as `app.db` lands there and
/// [`crate::data_dir`] names it. That state belongs to one instance, so the
/// descriptions run one: move the state to a database the instances share
/// before raising the replica count. Images are tagged with the version,
/// never a moving tag, so a revision is what it says it is (Milestone 50).
pub mod container {
    use std::fmt::Write as _;

    /// Where a container keeps the application's state.
    pub const DATA_DIR: &str = "/data";

    /// What the descriptions describe.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Service {
        /// The application's name.
        pub name: String,
        /// Its binary's name.
        pub binary: String,
        /// Its version — the image's tag.
        pub version: String,
        /// The port it listens on.
        pub port: u16,
        /// Environment variables it needs (names only: values are the
        /// platform's secrets).
        pub environment: Vec<String>,
        /// Declared resources it binds (least privilege: only these).
        pub resources: Vec<String>,
    }

    /// A Dockerfile: the single statically linked artifact on a minimal
    /// base, running as an unprivileged user, with its state directory
    /// owned by that user and declared a volume.
    #[must_use]
    pub fn dockerfile(service: &Service) -> String {
        format!(
            "# syntax=docker/dockerfile:1.7\n\
             # Generated by `rustnative deploy export container`.\n\
             FROM gcr.io/distroless/cc-debian12:nonroot\n\
             COPY target/release/{binary} /app/{binary}\n\
             # The one writable place: the application's state, on a volume.\n\
             COPY --chown=nonroot:nonroot <<EOF {data}/.rustnative-data\n\
             The application's state directory.\n\
             EOF\n\
             WORKDIR {data}\n\
             VOLUME [\"{data}\"]\n\
             ENV RUSTNATIVE_DATA_DIR={data}\n\
             USER nonroot\n\
             # The application must listen on 0.0.0.0:{port}. On 127.0.0.1 nothing outside\n\
             # the container reaches it.\n\
             EXPOSE {port}\n\
             ENTRYPOINT [\"/app/{binary}\"]\n",
            binary = service.binary,
            port = service.port,
            data = DATA_DIR,
        )
    }

    /// A Compose file: the root filesystem read-only, the state on a named
    /// volume. It is written beside the Dockerfile in `deploy/`, and the
    /// image is built from the directory above, where `target/` is.
    #[must_use]
    pub fn compose(service: &Service) -> String {
        let mut environment = String::new();
        for name in &service.environment {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(environment, "      {name}: ${{{name}}}");
        }
        format!(
            "# Generated by `rustnative deploy export compose`.\n# The application must listen on 0.0.0.0:{port}, not on 127.0.0.1: give it that\n# address in the environment variable it reads its own from.\nservices:\n  {name}:\n    build: {{ context: .., dockerfile: deploy/Dockerfile }}\n    image: {name}:{version}\n    ports:\n      - \"{port}:{port}\"\n    read_only: true\n    cap_drop: [ALL]\n    security_opt: [\"no-new-privileges:true\"]\n    volumes:\n      - {name}-data:{data}\n    environment:\n      RUSTNATIVE_DATA_DIR: {data}\n{environment}volumes:\n  {name}-data: {{}}\n",
            name = service.name,
            version = service.version,
            port = service.port,
            data = DATA_DIR,
        )
    }

    /// A Kubernetes Deployment, its state's volume claim, and a Service.
    #[must_use]
    pub fn kubernetes(service: &Service) -> String {
        let mut environment = String::new();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(
            environment,
            "            - name: RUSTNATIVE_DATA_DIR\n              value: {DATA_DIR}"
        );
        for name in &service.environment {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(
                environment,
                "            - name: {name}\n              valueFrom:\n                secretKeyRef: {{ name: {app}-secrets, key: {name} }}",
                app = service.name
            );
        }
        format!(
            "# Generated by `rustnative deploy export kubernetes`.\n\
             # One replica: the state on its volume belongs to one instance. Move it to a\n\
             # database the instances share before raising `replicas`.\n\
             # The application must listen on 0.0.0.0:{port}, not on 127.0.0.1: give it that\n\
             # address in the environment variable it reads its own from.\n\
             apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  replicas: 1\n  strategy: {{ type: Recreate }}\n  selector:\n    matchLabels: {{ app: {name} }}\n  template:\n    metadata:\n      labels: {{ app: {name} }}\n    spec:\n      automountServiceAccountToken: false\n      securityContext:\n        runAsNonRoot: true\n        fsGroup: 65532\n        seccompProfile: {{ type: RuntimeDefault }}\n      containers:\n        - name: {name}\n          image: {name}:{version}\n          ports: [{{ containerPort: {port} }}]\n          readinessProbe: {{ httpGet: {{ path: /readyz, port: {port} }} }}\n          livenessProbe: {{ httpGet: {{ path: /healthz, port: {port} }} }}\n          securityContext:\n            readOnlyRootFilesystem: true\n            allowPrivilegeEscalation: false\n            capabilities: {{ drop: [ALL] }}\n          volumeMounts:\n            - {{ name: data, mountPath: {data} }}\n          env:\n{environment}      volumes:\n        - name: data\n          persistentVolumeClaim: {{ claimName: {name}-data }}\n---\napiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: {name}-data\nspec:\n  accessModes: [ReadWriteOnce]\n  resources: {{ requests: {{ storage: 1Gi }} }}\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: {name}\nspec:\n  selector: {{ app: {name} }}\n  ports: [{{ port: 80, targetPort: {port} }}]\n",
            name = service.name,
            version = service.version,
            port = service.port,
            data = DATA_DIR,
        )
    }

    /// A systemd unit: the system read-only to the service, its state in
    /// the service's own state directory.
    #[must_use]
    pub fn systemd(service: &Service) -> String {
        format!(
            "# Generated by `rustnative deploy export systemd`.\n[Unit]\nDescription={name}\nAfter=network-online.target\n\n[Service]\nExecStart=/opt/{name}/{binary}\nDynamicUser=yes\nNoNewPrivileges=yes\nProtectSystem=strict\nStateDirectory={name}\nWorkingDirectory=/var/lib/{name}\nEnvironment=RUSTNATIVE_DATA_DIR=/var/lib/{name}\nRestart=on-failure\nEnvironmentFile=-/etc/{name}/environment\n\n[Install]\nWantedBy=multi-user.target\n",
            name = service.name,
            binary = service.binary
        )
    }
}

/// Descriptions for the serverless targets' providers.
pub mod serverless {
    use std::fmt::Write as _;

    /// A function, as a function runtime deploys it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Function {
        /// The application's name.
        pub name: String,
        /// Where the staged function is (`target/web/lambda`, holding
        /// `bootstrap`).
        pub code: String,
        /// Its memory, in megabytes.
        pub memory_mb: u64,
        /// Its timeout, in seconds.
        pub timeout_s: u64,
        /// Environment variables it needs (names only: values are the
        /// platform's secrets).
        pub environment: Vec<String>,
    }

    /// An AWS SAM template: the function on the `provided.al2023` runtime
    /// (the binary is `bootstrap`), behind an HTTP API, with a preview
    /// alias and gradual traffic shifting — the provider's own preview,
    /// promotion, and rollback.
    #[must_use]
    pub fn sam(function: &Function) -> String {
        let mut environment = String::new();
        for name in &function.environment {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(environment, "          {name}: !Ref {}", parameter(name));
        }
        let mut parameters = String::new();
        for name in &function.environment {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ =
                writeln!(parameters, "  {}:\n    Type: String\n    NoEcho: true", parameter(name));
        }
        let variables = if environment.is_empty() {
            String::new()
        } else {
            format!("      Environment:\n        Variables:\n{environment}")
        };
        format!(
            "# Generated by `rustnative deploy export sam`.\n\
             AWSTemplateFormatVersion: '2010-09-09'\n\
             Transform: AWS::Serverless-2016-10-31\n\
             Description: {name}\n\
             Parameters:\n{parameters_or_empty}\
             Resources:\n  \
               App:\n    \
                 Type: AWS::Serverless::Function\n    \
                 Properties:\n      \
                   CodeUri: {code}\n      \
                   Handler: bootstrap\n      \
                   Runtime: provided.al2023\n      \
                   Architectures: [x86_64]\n      \
                   MemorySize: {memory}\n      \
                   Timeout: {timeout}\n      \
                   AutoPublishAlias: live\n      \
                   DeploymentPreference:\n        \
                     Type: Canary10Percent5Minutes\n\
             {variables}      \
                   Events:\n        \
                     Http:\n          \
                       Type: HttpApi\n\
             Outputs:\n  \
               Url:\n    \
                 Value: !Sub 'https://${{ServerlessHttpApi}}.execute-api.${{AWS::Region}}.amazonaws.com/'\n",
            name = function.name,
            parameters_or_empty =
                if parameters.is_empty() { "  {}\n".to_owned() } else { parameters },
            code = function.code,
            memory = function.memory_mb,
            timeout = function.timeout_s,
        )
    }

    /// `NOTES_DATA_KEY` as a template parameter's name: `NotesDataKey`.
    fn parameter(name: &str) -> String {
        name.split('_')
            .map(|word| {
                let lower = word.to_ascii_lowercase();
                let mut letters = lower.chars();
                letters.next().map_or_else(String::new, |first| {
                    first.to_ascii_uppercase().to_string() + letters.as_str()
                })
            })
            .collect()
    }

    /// An edge module, as an edge host deploys it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct EdgeModule {
        /// The application's name.
        pub name: String,
        /// The module (`target/web/wagi/<name>.wasm`).
        pub source: String,
        /// The hosts it may send HTTP requests to (`https://data.example`).
        pub outbound: Vec<String>,
        /// Environment variables it needs (`name = "{{ variable }}"`, so
        /// values come from the platform's variables).
        pub environment: Vec<String>,
    }

    /// A Spin manifest: the module under the WAGI executor on every route.
    #[must_use]
    pub fn spin(module: &EdgeModule) -> String {
        let component = module.name.replace('_', "-");
        let mut variables = String::new();
        let mut environment = String::new();
        for name in &module.environment {
            let lower = name.to_ascii_lowercase();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(variables, "{lower} = {{ required = true, secret = true }}");
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(environment, "{name} = \"{{{{ {lower} }}}}\", ");
        }
        let outbound =
            module.outbound.iter().map(|host| format!("\"{host}\"")).collect::<Vec<_>>().join(", ");
        format!(
            "# Generated by `rustnative deploy export spin`.\n\
             spin_manifest_version = 2\n\n\
             [application]\n\
             name = \"{name}\"\n\
             version = \"0.1.0\"\n\n\
             [variables]\n{variables}\n\
             [[trigger.http]]\n\
             route = \"/...\"\n\
             component = \"{component}\"\n\
             executor = {{ type = \"wagi\" }}\n\n\
             [component.{component}]\n\
             source = \"{source}\"\n\
             allowed_outbound_hosts = [{outbound}]\n\
             environment = {{ {environment} }}\n",
            name = module.name,
            source = module.source,
            environment = environment.trim_end_matches([',', ' ']),
        )
    }
}
