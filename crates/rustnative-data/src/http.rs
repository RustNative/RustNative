//! An HTTP client with an interceptor chain and declared endpoints
//! (`PLAN.md` Milestone 47, `C34`).
//!
//! [`HttpClient`] wraps any [`HttpService`] — the host's (on Windows,
//! `rustnative_windows::WinHttp`, which enforces certificate pins) or a
//! test's — and passes every request through its [`Interceptor`]s in
//! order. The standard ones:
//!
//! - [`BearerAuth`]: adds the access token to requests to the client's own
//!   origin, and on a 401 refreshes it once and tries again;
//! - [`Retry`]: tries idempotent requests again after a transport failure or
//!   a 5xx;
//! - [`Logging`]: records the latest exchanges, without their queries;
//! - [`ResponseCache`]: revalidates `GET`s with their `ETag` and answers a
//!   304 from the cache.
//!
//! An [`Endpoint`] declares one operation of an API — method, path, and
//! the request and response types — and turns it into a typed call.
//!
//! # Credentials stay with their origin (`L8-F12`)
//!
//! [`HttpClient::url`] passes an absolute URL through, so a request can
//! name any host (a "next page" link in an answer, say). An interceptor
//! that adds a credential asks [`Next::to_own_origin`] first; [`BearerAuth`]
//! does, and sends a foreign origin no token.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use parking_lot::Mutex;
use rustnative_core::secret::Secret;
use rustnative_core::services::{IDEMPOTENCY_KEY, OWNER, SIGNED_OUT, origin, same_origin};
use rustnative_core::{HttpRequest, HttpResponse, HttpService, Method, ServiceError};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::mutation::MutationError;

/// A boxed, `Send` future — what a token refresh returns.
pub type SendFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// One link of an [`HttpClient`]'s chain.
#[async_trait::async_trait]
pub trait Interceptor: Send + Sync {
    /// Handles `request`, passing it on with `next.run(request)` (as often
    /// as it likes) or answering it itself.
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError>;

    /// Whether it must see a request as it is sent, after every other
    /// interceptor changed it: [`HttpClient::with`] keeps such an
    /// interceptor after the others, whatever order they are added in.
    fn sees_final_request(&self) -> bool {
        false
    }
}

/// The rest of the chain after an interceptor.
#[derive(Clone, Copy)]
pub struct Next<'a> {
    chain: &'a [Arc<dyn Interceptor>],
    service: &'a dyn HttpService,
    base: &'a str,
    /// How far the request last got; 0 when it was not sent at all.
    came_to: &'a AtomicU8,
}

/// The transport failed: the server was not reached.
const NOT_REACHED: u8 = 1;
/// The server answered, whatever an interceptor made of it.
const ANSWERED: u8 = 2;

impl fmt::Debug for Next<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next").field("remaining", &self.chain.len()).finish_non_exhaustive()
    }
}

impl Next<'_> {
    /// Whether `url` has the origin (scheme, host, and port) of the client's
    /// base URL: only such a request may carry the application's
    /// credentials (`L8-F12`). A URL whose host could be read two ways (one
    /// with `user@`, a backslash, or a space before the path) has no origin,
    /// and is never the client's own. Where the base is empty or a path, as
    /// in a browser, a plain path is: one `/`, and then neither another nor a
    /// `\`, which a browser reads as the start of a host.
    #[must_use]
    pub fn to_own_origin(&self, url: &str) -> bool {
        is_own(self.base, url)
    }

    /// Passes `request` to the next interceptor, or to the service after the
    /// last.
    ///
    /// # Errors
    ///
    /// Whatever the rest of the chain, or the service, fails with.
    pub async fn run(self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        if let Some((first, rest)) = self.chain.split_first() {
            return first.intercept(request, Next { chain: rest, ..self }).await;
        }
        let outcome = self.service.execute(request).await;
        let came_to = if outcome.is_err() { NOT_REACHED } else { ANSWERED };
        self.came_to.store(came_to, Ordering::Relaxed);
        outcome
    }
}

/// Whether a request to `url` stays with the server of a client based at
/// `base`: the one answer for its credentials, idempotency keys, and owners.
fn is_own(base: &str, url: &str) -> bool {
    same_origin(base, url) || (is_relative(base) && is_plain_path(url))
}

/// Whether requests to `base` go to the page's own server, in a browser.
fn is_relative(base: &str) -> bool {
    base.is_empty() || is_plain_path(base)
}

/// Why a client based at `base` does not send.
fn no_origin(base: &str) -> String {
    format!(
        "the client's base URL {:?} has no origin (a scheme and a host, without `user@`), so it is \
         not known which requests may carry the access token or an idempotency key",
        loggable(base)
    )
}

/// Whether `url` is a path and can name no host. A browser drops tabs and
/// line ends before it looks for `//`, so no control character is allowed.
fn is_plain_path(url: &str) -> bool {
    url.strip_prefix('/').is_some_and(|rest| !rest.starts_with(['/', '\\']))
        && !url.contains(char::is_control)
}

/// Whether `host` is this machine, which nothing on the network can read
/// the traffic of.
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "[::1]"
        || host.parse::<std::net::Ipv4Addr>().is_ok_and(|address| address.is_loopback())
}

/// An [`HttpService`] with interceptors; see the [module
/// documentation](self). It is itself an `HttpService`, so it composes.
#[derive(Clone)]
pub struct HttpClient {
    service: Arc<dyn HttpService>,
    chain: Vec<Arc<dyn Interceptor>>,
    base: String,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient")
            .field("base", &self.base)
            .field("interceptors", &self.chain.len())
            .finish_non_exhaustive()
    }
}

impl HttpClient {
    /// A client sending through `service`, with URLs relative to `base`.
    pub fn new(service: Arc<dyn HttpService>, base: impl Into<String>) -> Self {
        Self { service, chain: Vec::new(), base: base.into() }
    }

    /// Adds `interceptor` after the ones already added: the first added
    /// sees a request first and its response last. One that
    /// [sees the final request](Interceptor::sees_final_request) (a
    /// [`ResponseCache`]) stays after every one that does not.
    #[must_use]
    pub fn with(mut self, interceptor: impl Interceptor + 'static) -> Self {
        let at = if interceptor.sees_final_request() {
            self.chain.len()
        } else {
            self.chain.partition_point(|added| !added.sees_final_request())
        };
        self.chain.insert(at, Arc::new(interceptor));
        self
    }

    /// `path` resolved against the base URL. An absolute `http` or `https`
    /// URL is itself, whatever its host; see the [module
    /// documentation](self) for what such a request does not carry.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}/{}", self.base.trim_end_matches('/'), path.trim_start_matches('/'))
        }
    }

    /// Whether it can be told which requests are this client's own: its base
    /// has an origin, or is relative to the page's.
    fn knows_its_own(&self) -> Result<(), ServiceError> {
        if origin(&self.base).is_some() || is_relative(&self.base) {
            return Ok(());
        }
        Err(ServiceError::new(no_origin(&self.base)))
    }

    /// Sends `request`; `came_to` then says how far it got.
    async fn send(
        &self,
        request: HttpRequest,
        came_to: &AtomicU8,
    ) -> Result<HttpResponse, ServiceError> {
        let (chain, service) = (self.chain.as_slice(), &*self.service);
        Next { chain, service, base: &self.base, came_to }.run(request).await
    }
}

#[async_trait::async_trait]
impl HttpService for HttpClient {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.send(request, &AtomicU8::new(0)).await
    }
}

/// What the mutation whose handler is being polled on this thread gives the
/// requests the handler makes (`L8-F8`).
struct Carried {
    key: String,
    owner: Option<String>,
    /// The distinct writes sent so far: method, URL, and body.
    sent: Vec<(String, Vec<u8>)>,
}

thread_local! {
    static CARRIED: RefCell<Option<Carried>> = const { RefCell::new(None) };
    /// The [`BearerAuth`]s (by address) whose refresh is being polled.
    static REFRESHING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Exchanges a value with [`CARRIED`], and back when dropped, by a panic too.
struct Swapped<'a>(&'a mut Option<Carried>);

impl<'a> Swapped<'a> {
    fn new(with: &'a mut Option<Carried>) -> Self {
        CARRIED.with_borrow_mut(|carried| std::mem::swap(carried, with));
        Self(with)
    }
}

impl Drop for Swapped<'_> {
    fn drop(&mut self) {
        CARRIED.with_borrow_mut(|carried| std::mem::swap(carried, self.0));
    }
}

/// A mutation handler's future: what it sends through an [`Endpoint`]
/// carries the mutation's key and owner, whatever thread polls it.
pub(crate) struct Carrying<T> {
    carried: Option<Carried>,
    running: SendFuture<T>,
}

impl<T> Carrying<T> {
    pub(crate) fn new(
        key: String,
        owner: Option<String>,
        running: impl Future<Output = T> + Send + 'static,
    ) -> Self {
        Self { carried: Some(Carried { key, owner, sent: Vec::new() }), running: Box::pin(running) }
    }
}

impl<T> Future for Carrying<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        let Self { carried, running } = &mut *self;
        let _swapped = Swapped::new(carried);
        running.as_mut().poll(context)
    }
}

/// `request` with the idempotency key and owner of the mutation it is a
/// write of, if it is one's. Each distinct write has its own key, the same
/// on every attempt; a repeated one repeats its key.
fn carrying(request: HttpRequest) -> Result<HttpRequest, ServiceError> {
    if matches!(request.method(), Method::Get | Method::Head) {
        return Ok(request);
    }
    let headers = CARRIED.with_borrow_mut(|carried| {
        let carried = carried.as_mut()?;
        let write =
            (format!("{} {}", request.method(), request.url()), request.body_bytes().to_vec());
        let place = carried.sent.iter().position(|sent| *sent == write).unwrap_or_else(|| {
            carried.sent.push(write);
            carried.sent.len() - 1
        });
        let key = match place {
            0 => carried.key.clone(),
            place => format!("{}.{}", carried.key, place + 1),
        };
        Some((key, carried.owner.clone()))
    });
    let Some((key, owner)) = headers else { return Ok(request) };
    let request = request.header(IDEMPOTENCY_KEY, key)?;
    match owner {
        Some(owner) => request.header(OWNER, owner),
        // Not a value of `x-rn-owner`: an older server would compare it with
        // the owner it names those signed out, and refuse all they made.
        None => request.header(SIGNED_OUT, "1"),
    }
}

/// `request` with header `name` set to `value`, its limits kept.
fn with_header(
    request: &HttpRequest,
    name: &str,
    value: &str,
) -> Result<HttpRequest, ServiceError> {
    let mut copy = HttpRequest::new(request.method().clone(), request.url())
        .timeout(request.time_limit())
        .max_response_bytes(request.response_limit())
        .redirects(request.redirect_policy());
    for (header, existing) in request.headers() {
        if !header.eq_ignore_ascii_case(name) {
            copy = copy.header(header.clone(), existing.clone())?;
        }
    }
    Ok(copy.header(name, value)?.body(request.body_bytes().to_vec()))
}

/// Adds a bearer token to requests to the client's own origin, and
/// refreshes it when the server answers 401.
///
/// - **One origin.** A request to another origin than the client's base URL
///   passes through without the token, and its 401 refreshes nothing
///   (`L8-F12`). A client whose base URL has no origin (it has no scheme, or
///   a `user@`) has no requests of its own: each fails, saying so, rather
///   than going out without the token.
/// - **Not in the clear.** With an `http` base URL, a request fails instead
///   of sending the token for anyone on the network to read, unless the host
///   is this machine or [`Self::allow_plain_http`] was called.
/// - **One refresh at a time.** Requests answered 401 while a refresh runs
///   wait for it and share its outcome, so a refresh token that works once
///   is used once (`L8-F16`). A request answered 401 after that refresh
///   failed starts another.
/// - **One person.** The token is whoever's it was made with. On signing out
///   or in as someone else, make a new `BearerAuth` and a new
///   [`HttpClient`], and give it to the queries and mutation handlers: a
///   request still running in the old one keeps the old token.
///
/// `refresh` should not send through the client this belongs to: were that
/// request answered 401, it would wait for itself. That request fails
/// instead, as long as `refresh` awaits it itself, on no other task.
pub struct BearerAuth {
    state: Mutex<TokenState>,
    refresh: Box<dyn Fn() -> SendFuture<Result<String, ServiceError>> + Send + Sync>,
    waiting: Arc<Waiting>,
    plain_http: bool,
}

struct TokenState {
    token: Secret<String>,
    /// How many refreshes have finished.
    refreshes: u64,
    /// Why the last one failed, if it did.
    failed: Option<ServiceError>,
    running: Running,
}

/// The one refresh that may be running.
enum Running {
    No,
    Yes(SendFuture<Result<String, ServiceError>>),
    /// One waiting request is polling it now; whether another one tried to.
    Polled(bool),
}

/// The tasks waiting for the refresh. It wakes all of them: the one that
/// polled last may be gone.
#[derive(Default)]
struct Waiting(Mutex<Vec<Waker>>);

impl Wake for Waiting {
    fn wake(self: Arc<Self>) {
        let wakers = std::mem::take(&mut *self.0.lock());
        for waker in wakers {
            waker.wake();
        }
    }
}

/// Marks the refresh as being polled on this thread, and lets the next
/// request refresh anew if that panics.
struct Polling<'a>(&'a BearerAuth);

impl<'a> Polling<'a> {
    fn new(auth: &'a BearerAuth) -> Self {
        REFRESHING.with_borrow_mut(|refreshing| refreshing.push(auth.address()));
        Self(auth)
    }
}

impl Drop for Polling<'_> {
    fn drop(&mut self) {
        REFRESHING.with_borrow_mut(Vec::pop);
        if std::thread::panicking() {
            self.0.state.lock().running = Running::No;
            Arc::clone(&self.0.waiting).wake();
        }
    }
}

impl fmt::Debug for BearerAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerAuth").finish_non_exhaustive()
    }
}

impl BearerAuth {
    /// Starts with `token`; `refresh` gets a new one.
    pub fn new(
        token: impl Into<String>,
        refresh: impl Fn() -> SendFuture<Result<String, ServiceError>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            state: Mutex::new(TokenState {
                token: Secret::new(token.into()),
                refreshes: 0,
                failed: None,
                running: Running::No,
            }),
            refresh: Box::new(refresh),
            waiting: Arc::default(),
            plain_http: false,
        }
    }

    /// Sends the token over plain `http` to hosts other than this machine
    /// too, where anyone on the network can read it.
    #[must_use]
    pub fn allow_plain_http(mut self) -> Self {
        self.plain_http = true;
        self
    }

    /// The token to use after a 401 to a request sent when `seen` refreshes
    /// had finished: from the refresh that finished since, the one running,
    /// or a new one.
    async fn refreshed(&self, mut seen: u64) -> Result<Secret<String>, ServiceError> {
        let mut joined = false;
        std::future::poll_fn(|context| self.poll_refresh(&mut seen, &mut joined, context)).await
    }

    fn address(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    /// `joined`: whether this request already waits for the refresh after
    /// `seen`.
    fn poll_refresh(
        &self,
        seen: &mut u64,
        joined: &mut bool,
        context: &Context<'_>,
    ) -> Poll<Result<Secret<String>, ServiceError>> {
        if REFRESHING.with_borrow(|refreshing| refreshing.contains(&self.address())) {
            return Poll::Ready(Err(ServiceError::new(
                "the request that refreshes the access token was itself answered 401: send it \
                 through a client without this BearerAuth",
            )));
        }
        let running = {
            let mut state = self.state.lock();
            if state.refreshes != *seen {
                match &state.failed {
                    None => return Poll::Ready(Ok(state.token.clone())),
                    Some(error) if *joined => return Poll::Ready(Err(error.clone())),
                    // It failed for others, before this request knew that it
                    // needs one: it may succeed now.
                    Some(_) => *seen = state.refreshes,
                }
            }
            *joined = true;
            {
                let mut waiting = self.waiting.0.lock();
                if !waiting.iter().any(|waker| waker.will_wake(context.waker())) {
                    waiting.push(context.waker().clone());
                }
            }
            match std::mem::replace(&mut state.running, Running::Polled(false)) {
                Running::No => None,
                Running::Yes(running) => Some(running),
                Running::Polled(_) => {
                    state.running = Running::Polled(true);
                    return Poll::Pending;
                }
            }
        };
        // The state is not locked here: `refresh` is the application's code.
        let polling = Polling::new(self);
        // Nor is the refresh a write of the mutation that happens to poll it.
        let mut nothing = None;
        let swapped = Swapped::new(&mut nothing);
        let mut running = running.unwrap_or_else(|| (self.refresh)());
        let waker = Waker::from(Arc::clone(&self.waiting));
        let polled = running.as_mut().poll(&mut Context::from_waker(&waker));
        drop(swapped);
        drop(polling);
        let mut state = self.state.lock();
        let Poll::Ready(outcome) = polled.map_ok(Secret::new) else {
            let missed = matches!(
                std::mem::replace(&mut state.running, Running::Yes(running)),
                Running::Polled(true)
            );
            drop(state);
            if missed {
                // Whoever tried meanwhile may have used up the wake.
                waker.wake();
            }
            return Poll::Pending;
        };
        state.running = Running::No;
        state.refreshes += 1;
        state.failed = outcome.as_ref().err().cloned();
        if let Ok(token) = &outcome {
            state.token.clone_from(token);
        }
        drop(state);
        waker.wake();
        Poll::Ready(outcome)
    }
}

#[async_trait::async_trait]
impl Interceptor for BearerAuth {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        if origin(next.base).is_none() {
            return Err(ServiceError::new(no_origin(next.base)));
        }
        if !next.to_own_origin(request.url()) {
            return next.run(request).await;
        }
        let in_the_clear = origin(request.url())
            .is_some_and(|(scheme, host, _)| scheme == "http" && !is_loopback(&host));
        if in_the_clear && !self.plain_http {
            return Err(ServiceError::new(
                "the access token is not sent over plain http; use an https base URL, or \
                 BearerAuth::allow_plain_http",
            ));
        }
        let (token, seen) = {
            let state = self.state.lock();
            (state.token.clone(), state.refreshes)
        };
        let response = next
            .run(with_header(&request, "Authorization", &format!("Bearer {}", token.expose()))?)
            .await?;
        if response.status() != 401 {
            return Ok(response);
        }
        let fresh = self.refreshed(seen).await?;
        next.run(with_header(&request, "Authorization", &format!("Bearer {}", fresh.expose()))?)
            .await
    }
}

/// Tries idempotent requests again after a transport failure or a 5xx.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// How many times to try again.
    pub attempts: u32,
}

#[async_trait::async_trait]
impl Interceptor for Retry {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        let idempotent =
            matches!(request.method(), Method::Get | Method::Put | Method::Delete | Method::Head);
        let mut tries = 0;
        loop {
            let outcome = next.run(request.clone()).await;
            let failed = match &outcome {
                Ok(response) => response.status() >= 500,
                Err(_) => true,
            };
            if !failed || !idempotent || tries >= self.attempts {
                return outcome;
            }
            tries += 1;
        }
    }
}

/// Records the latest [`Self::KEPT`] exchanges as `METHOD url -> status`.
///
/// A query string often carries a token or personal data, so a URL is
/// recorded as `https://host/path?…`, without what a `user:password@`
/// before the host says either (`L8-F16`).
#[derive(Debug, Clone, Default)]
pub struct Logging {
    log: Arc<Mutex<VecDeque<String>>>,
}

impl Logging {
    /// How many exchanges are kept; the oldest is dropped for a new one.
    pub const KEPT: usize = 1000;

    /// An empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The exchanges kept, oldest first.
    #[must_use]
    pub fn entries(&self) -> Vec<String> {
        self.log.lock().iter().cloned().collect()
    }
}

/// `url` without its query, its fragment, and any `user:password@`.
fn loggable(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let (head, rest) = url.split_at(end);
    // Without a scheme too: a base URL that is wrong is quoted in an error.
    let (before, after) = head.split_at(head.find("//").map_or(0, |slashes| slashes + 2));
    let (authority, path) = after.split_at(after.find('/').unwrap_or(after.len()));
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let head = format!("{before}{host}{path}");
    if rest.is_empty() { head } else { format!("{head}?…") }
}

#[async_trait::async_trait]
impl Interceptor for Logging {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        let line = format!("{} {}", request.method(), loggable(request.url()));
        let outcome = next.run(request).await;
        let result = match &outcome {
            Ok(response) => response.status().to_string(),
            // A failure's text may name the URL it failed on.
            Err(error) => {
                let text = error.to_string();
                let words = text.split(' ').map(|word| {
                    if word.contains("://") || word.contains('?') {
                        loggable(word)
                    } else {
                        word.to_owned()
                    }
                });
                format!("error: {}", words.collect::<Vec<_>>().join(" "))
            }
        };
        let mut log = self.log.lock();
        if log.len() == Self::KEPT {
            log.pop_front();
        }
        log.push_back(format!("{line} -> {result}"));
        drop(log);
        outcome
    }
}

/// Revalidates `GET`s with the `ETag` of the cached response, and answers
/// a 304 with the cached response.
///
/// A response is cached for the exact request that got it, headers included,
/// so one sent with another access token (or `Accept`, or language) neither
/// uses it nor sends its `ETag` (`L8-F16`); the cache comes after every
/// other interceptor, whatever order they are added in, so it sees the
/// headers they add. It is one person's cache in memory, so it keeps
/// `private` responses; it keeps nothing when the request or the response
/// says `no-store`. Past [`Self::DEFAULT_CAPACITY`] responses (or
/// [`Self::with_capacity`]), or [`Self::MAX_BYTES`] in all, the ones used
/// longest ago are dropped.
///
/// **It does not see what the host adds**, such as the cookies of the
/// host's own cookie store. Where those say who is asking, call
/// [`Self::clear`] when someone signs in or out.
#[derive(Clone)]
pub struct ResponseCache {
    entries: Arc<Mutex<CacheEntries>>,
    capacity: usize,
}

impl fmt::Debug for ResponseCache {
    /// Not what it keeps: the headers of a request have its access token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponseCache").field("capacity", &self.capacity).finish_non_exhaustive()
    }
}

/// A request's URL and headers.
type CacheKey = (String, Vec<(String, String)>);

#[derive(Default)]
struct CacheEntries {
    /// Each with its `ETag` and when it was last used.
    by_request: HashMap<CacheKey, (String, HttpResponse, u64)>,
    uses: u64,
    /// The size of everything kept.
    bytes: usize,
}

/// About how much memory one entry takes.
fn size((url, headers): &CacheKey, response: &HttpResponse) -> usize {
    let text = |headers: &[(String, String)]| {
        headers.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>()
    };
    url.len() + text(headers) + text(response.headers()) + response.body_bytes().len()
}

impl CacheEntries {
    fn remove(&mut self, key: &CacheKey) {
        if let Some((_, response, _)) = self.by_request.remove(key) {
            self.bytes -= size(key, &response);
        }
    }
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }
}

impl ResponseCache {
    /// How many responses a cache keeps unless told otherwise.
    pub const DEFAULT_CAPACITY: usize = 256;

    /// How many bytes of responses a cache keeps, whatever its capacity.
    pub const MAX_BYTES: usize = 32 * 1024 * 1024;

    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache keeping at most `capacity` responses.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self { entries: Arc::default(), capacity }
    }

    /// Forgets every response.
    pub fn clear(&self) {
        *self.entries.lock() = CacheEntries::default();
    }

    fn insert(&self, key: CacheKey, etag: String, response: HttpResponse) {
        let mut entries = self.entries.lock();
        entries.remove(&key);
        let bytes = size(&key, &response);
        if self.capacity == 0 || bytes > Self::MAX_BYTES {
            return;
        }
        // ponytail: a scan for the oldest of a few hundred; an ordered index
        // if caches grow to many thousands.
        while entries.by_request.len() >= self.capacity || entries.bytes + bytes > Self::MAX_BYTES {
            let oldest = entries.by_request.iter().min_by_key(|(_, (_, _, used))| *used);
            let Some(oldest) = oldest.map(|(key, _)| key.clone()) else { break };
            entries.remove(&oldest);
        }
        entries.bytes += bytes;
        entries.uses += 1;
        let used = entries.uses;
        entries.by_request.insert(key, (etag, response, used));
    }
}

/// Whether `headers` forbid storing the message they belong to.
pub(crate) fn no_store(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
        .flat_map(|(_, value)| value.split(','))
        .any(|directive| directive.trim().eq_ignore_ascii_case("no-store"))
}

#[async_trait::async_trait]
impl Interceptor for ResponseCache {
    async fn intercept(
        &self,
        request: HttpRequest,
        next: Next<'_>,
    ) -> Result<HttpResponse, ServiceError> {
        if !matches!(request.method(), Method::Get) || no_store(request.headers()) {
            return next.run(request).await;
        }
        let key = (request.url().to_owned(), request.headers().to_vec());
        let cached = {
            let mut entries = self.entries.lock();
            entries.uses += 1;
            let uses = entries.uses;
            entries.by_request.get_mut(&key).map(|(etag, response, used)| {
                *used = uses;
                (etag.clone(), response.clone())
            })
        };
        let request = match &cached {
            Some((etag, _)) => with_header(&request, "If-None-Match", etag)?,
            None => request,
        };
        let response = next.run(request).await?;
        if response.status() == 304 {
            if let Some((_, cached)) = cached {
                return Ok(cached);
            }
        }
        if response.status() == 200 {
            let etag = response
                .headers()
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
                .map(|(_, value)| value.clone());
            match etag {
                Some(etag) if !no_store(response.headers()) => {
                    self.insert(key, etag, response.clone());
                }
                // What was cached is no longer the answer.
                _ => {
                    self.entries.lock().remove(&key);
                }
            }
        }
        Ok(response)
    }

    fn sees_final_request(&self) -> bool {
        true
    }
}

/// One declared operation of an API: a typed call (`C34`).
///
/// The path may hold `{name}` placeholders, filled from the parameters. A
/// value is data, never syntax: it is percent-encoded, so it can neither add
/// a segment nor start a query (`L8-F12`).
///
/// ```
/// use rustnative_data::Endpoint;
///
/// #[derive(serde::Deserialize)]
/// struct Todo { title: String }
///
/// const TODO: Endpoint<(), Todo> = Endpoint::get("todos/{id}");
/// assert_eq!(TODO.path(&[("id", "7")]), Ok("todos/7".to_owned()));
/// assert_eq!(TODO.path(&[("id", "a/b?c")]), Ok("todos/a%2Fb%3Fc".to_owned()));
/// assert!(TODO.path(&[("id", "..")]).is_err());
/// ```
pub struct Endpoint<Req, Res> {
    method: fn() -> Method,
    path: &'static str,
    _types: PhantomData<fn(Req) -> Res>,
}

impl<Req, Res> fmt::Debug for Endpoint<Req, Res> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", (self.method)(), self.path)
    }
}

impl<Req, Res> Endpoint<Req, Res> {
    /// A `GET` of `path`.
    #[must_use]
    pub const fn get(path: &'static str) -> Self {
        Self { method: || Method::Get, path, _types: PhantomData }
    }

    /// A `POST` to `path`.
    #[must_use]
    pub const fn post(path: &'static str) -> Self {
        Self { method: || Method::Post, path, _types: PhantomData }
    }

    /// A `PUT` to `path`.
    #[must_use]
    pub const fn put(path: &'static str) -> Self {
        Self { method: || Method::Put, path, _types: PhantomData }
    }

    /// A `DELETE` of `path`.
    #[must_use]
    pub const fn delete(path: &'static str) -> Self {
        Self { method: || Method::Delete, path, _types: PhantomData }
    }

    /// The path with its placeholders filled, each value percent-encoded.
    ///
    /// # Errors
    ///
    /// A placeholder has no parameter; or, before the query, a value is
    /// empty or a segment comes out as `.` or `..` — either would name
    /// another endpoint, and percent-encoding does not help: a URL parser
    /// reads `%2E%2E` as `..` too.
    pub fn path(&self, parameters: &[(&str, &str)]) -> Result<String, ServiceError> {
        let refused = |why: String| ServiceError::new(format!("{self:?}: {why}"));
        let mut path = String::with_capacity(self.path.len());
        let mut rest = self.path;
        while let Some((literal, after)) = rest.split_once('{') {
            path.push_str(literal);
            let (name, after) = after
                .split_once('}')
                .ok_or_else(|| refused("a placeholder is not closed".to_owned()))?;
            let (_, value) = parameters
                .iter()
                .find(|(given, _)| *given == name)
                .ok_or_else(|| refused(format!("no value for {{{name}}}")))?;
            if value.is_empty() && !path.contains('?') {
                return Err(refused(format!("{{{name}}} is empty")));
            }
            push_encoded(&mut path, value);
            rest = after;
        }
        path.push_str(rest);
        let segments = path.split(['?', '#']).next().unwrap_or("");
        if segments.split('/').any(|segment| matches!(segment, "." | "..")) {
            return Err(refused("a path segment is . or ..".to_owned()));
        }
        Ok(path)
    }
}

/// Appends `value` with every byte outside RFC 3986's unreserved set
/// percent-encoded.
fn push_encoded(path: &mut String, value: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            path.push(char::from(byte));
        } else {
            path.push('%');
            path.push(char::from(HEX[usize::from(byte >> 4)]));
            path.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
}

impl<Req: Serialize, Res> Endpoint<Req, Res> {
    fn request(
        &self,
        client: &HttpClient,
        parameters: &[(&str, &str)],
        body: Option<&Req>,
    ) -> Result<HttpRequest, ServiceError> {
        client.knows_its_own()?;
        let mut request = HttpRequest::new((self.method)(), client.url(&self.path(parameters)?))
            .header("Accept", "application/json")?;
        if let Some(body) = body {
            let bytes =
                serde_json::to_vec(body).map_err(|error| ServiceError::new(error.to_string()))?;
            request = request.header("Content-Type", "application/json")?.body(bytes);
        }
        // An endpoint may name another host, which the key is nothing to and
        // the owner is no business of.
        if is_own(&client.base, request.url()) { carrying(request) } else { Ok(request) }
    }

    /// Calls the endpoint for a mutation
    /// ([`QueryClient::register_mutation`](crate::QueryClient::register_mutation)),
    /// and says what the answer means for it. Like [`Self::call`] from a
    /// handler, it sends the mutation's idempotency key and owner.
    ///
    /// # Errors
    ///
    /// - [`MutationError::Unreachable`]: the transport failed.
    /// - [`MutationError::NotYet`]: the server answered `408`, `425`, `429`, a
    ///   `5xx`, or a `409` with `Retry-After` (an earlier attempt still runs);
    ///   or it answered and an interceptor then failed, as when an access
    ///   token could not be refreshed.
    /// - [`MutationError::NotSent`]: an interceptor failed before it passed
    ///   the request on, as [`BearerAuth`] does when the client is not set up
    ///   to send it the token, or the client's base URL is neither one with an
    ///   origin, nor empty, nor a path, so that it is not known whether the
    ///   write may carry its key. An update of the application can put
    ///   either right, so the write is kept.
    /// - [`MutationError::Conflict`]: another `409`, with its body as the
    ///   server's version (`None` when that is not JSON).
    /// - [`MutationError::OutcomeUnknown`]: the write was sent before, and the
    ///   server cannot say whether that had its effect.
    /// - [`MutationError::Rejected`]: anything else but a 2xx, or the
    ///   parameters do not fill the path ([`Self::path`]).
    ///
    /// A `RustNative` server marks the answer to a write it has run before with
    /// `x-rn-replayed`, and names the status of the first answer in
    /// `x-rn-first-status`: a `409` stands for a first answer it did not keep.
    /// That status then decides, whatever the answer's own is, and only the
    /// headers are read for it. A 2xx or 3xx is `Ok`, a `409` a conflict, and
    /// any other 4xx a rejection:
    /// also `408`, `425` and `429`, as the same key only gets the same answer
    /// again. A `5xx`, `interrupted`, and a `409` that names no first status
    /// are [`MutationError::OutcomeUnknown`]. An older server names none: any
    /// other answer of its is then read by its own status.
    pub async fn write(
        &self,
        client: &HttpClient,
        parameters: &[(&str, &str)],
        body: Option<&Req>,
    ) -> Result<(), MutationError> {
        client.knows_its_own().map_err(|error| MutationError::NotSent(error.to_string()))?;
        let request = self
            .request(client, parameters, body)
            .map_err(|error| MutationError::Rejected(error.to_string()))?;
        let came_to = AtomicU8::new(0);
        let response = client.send(request, &came_to).await.map_err(|error| {
            let why = error.to_string();
            match came_to.load(Ordering::Relaxed) {
                NOT_REACHED => MutationError::Unreachable(why),
                ANSWERED => MutationError::NotYet(why),
                _ => MutationError::NotSent(why),
            }
        })?;
        let header = |wanted: &str| {
            let mut headers = response.headers().iter();
            headers
                .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
                .map(|(_, value)| value.as_str())
        };
        // `rustnative_server::deferred`: the answer to a key that ran before.
        let replayed = header("x-rn-replayed").is_some();
        let mut status = response.status();
        if replayed {
            let first = header("x-rn-first-status");
            let known = match first {
                Some(first) => first.parse::<u16>().ok().filter(|known| (200..600).contains(known)),
                // An older server: a `409` can stand for any first answer.
                None => (status != 409).then_some(status),
            };
            let Some(known) = known else {
                return Err(MutationError::OutcomeUnknown(format!(
                    "{self:?} ran before, and its first status is {first:?}"
                )));
            };
            status = known;
        }
        let answered =
            format!("{self:?} answered {status}{}", if replayed { " when it ran" } else { "" });
        match status {
            200..=299 => Ok(()),
            // Not a live one: a proxy or a sign-in page may have sent it.
            300..=399 if replayed => Ok(()),
            500..=599 if replayed => Err(MutationError::OutcomeUnknown(answered)),
            408 | 425 | 429 | 500..=599 if !replayed => Err(MutationError::NotYet(answered)),
            409 if !replayed && header("retry-after").is_some() => {
                Err(MutationError::NotYet(answered))
            }
            409 => Err(MutationError::Conflict {
                server: serde_json::from_slice(response.body_bytes()).ok(),
            }),
            _ => Err(MutationError::Rejected(answered)),
        }
    }
}

impl<Req: Serialize, Res: DeserializeOwned> Endpoint<Req, Res> {
    /// Calls the endpoint through `client`.
    ///
    /// Called by a mutation's handler (in its own future, not in a task it
    /// spawns), a write carries the mutation's idempotency key and owner
    /// ([`mutation`](crate::mutation)), so a server that honours them runs it
    /// once however often it is sent. [`Self::write`] also turns the answer
    /// into the mutation's outcome.
    ///
    /// # Errors
    ///
    /// The parameters do not fill the path ([`Self::path`]), the client's base
    /// URL is one that [`Self::write`] sends nothing for, the transport
    /// failed, the server answered other than 2xx, or the body was not a
    /// `Res`.
    pub async fn call(
        &self,
        client: &HttpClient,
        parameters: &[(&str, &str)],
        body: Option<&Req>,
    ) -> Result<Res, ServiceError> {
        let response = client.execute(self.request(client, parameters, body)?).await?;
        if !(200..300).contains(&response.status()) {
            return Err(ServiceError::new(format!("{self:?} answered {}", response.status())));
        }
        let body = if response.body_bytes().is_empty() {
            b"null".as_slice()
        } else {
            response.body_bytes()
        };
        serde_json::from_slice(body)
            .map_err(|error| ServiceError::new(rustnative_core::log::json_error(&error)))
    }
}
