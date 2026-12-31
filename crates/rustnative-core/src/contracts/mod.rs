//! What every service speaks: the error a contract answers with, and HTTP.
//!
//! The contracts of one service are written in terms of these
//! ([`crate::product`] fetches flags through [`HttpService`], and
//! [`crate::persistence`] fails with a [`ServiceError`]), and
//! [`crate::services::Services`] holds them all, so these are above both.
//! They are public in [`crate::services`].

mod caller;
mod public_key;
mod redirect;

pub use caller::CallerHeaders;
pub use public_key::subject_public_key_info;
pub use redirect::{in_the_clear, origin, same_origin};

use std::error::Error;
use std::fmt;
use std::time::{Duration, Instant};

use crate::AppError;

/// An error returned by a platform service implementation.
///
/// Two are equal when their kinds and their messages are, whatever they came
/// from.
#[derive(Debug, Clone)]
pub struct ServiceError {
    kind: ServiceErrorKind,
    message: String,
    source: Option<AppError>,
}

/// What an application can tell apart about a [`ServiceError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ServiceErrorKind {
    /// The service is not there: this session has none, or what provides it
    /// never answered. Nothing was read or changed, and every call answers
    /// so until the person's session has one: an application does without it
    /// (asks for a password again) and does not take what it stored for lost.
    Unavailable,
    /// Anything else; the message says what.
    Other,
}

impl ServiceError {
    /// Creates a service error carrying `message`, of the kind
    /// [`ServiceErrorKind::Other`].
    pub fn new(message: impl Into<String>) -> Self {
        Self { kind: ServiceErrorKind::Other, message: message.into(), source: None }
    }

    /// Creates the error of a service that is not there
    /// ([`ServiceErrorKind::Unavailable`]).
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self { kind: ServiceErrorKind::Unavailable, ..Self::new(message) }
    }

    /// An error that says what `source` says, and came from it
    /// ([`Self::with_source`]). It has the kind of a `source` that is itself
    /// a service's error, and [`ServiceErrorKind::Other`] of any other.
    pub fn from_error(source: impl Into<AppError>) -> Self {
        let source = source.into();
        let kind = source.as_error().downcast_ref().map_or(ServiceErrorKind::Other, Self::kind);
        Self { kind, ..Self::new(source.to_string()) }.with_source(source)
    }

    /// This error, which came from `source`: its [`Error::source`]. The kind
    /// stays what it is, whatever `source` is: where the service is not there,
    /// start from [`Self::unavailable`].
    ///
    /// Whoever shows or logs an error may walk its causes. Do not give one
    /// here whose text holds what a person typed or a secret: a JSON error
    /// (it quotes the value), an address with its query.
    #[must_use]
    pub fn with_source(mut self, source: impl Into<AppError>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// What kind of failure this is.
    #[must_use]
    pub const fn kind(&self) -> ServiceErrorKind {
        self.kind
    }
}

impl PartialEq for ServiceError {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.message == other.message
    }
}

impl Eq for ServiceError {}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for ServiceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_ref().map(|source| source.as_error() as _)
    }
}

/// A validated HTTP method. `Other` covers verbs this enum doesn't name yet
/// (e.g. `WebDAV` extensions); it is built only by [`Method::parse`], so it
/// is always an RFC 9110 token and cannot carry a space or a line break
/// into a request line.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `DELETE`.
    Delete,
    /// `PATCH`.
    Patch,
    /// `HEAD`.
    Head,
    /// `OPTIONS`.
    Options,
    /// A verb this enum does not name explicitly.
    Other(ExtensionMethod),
}

/// A verb [`Method`] does not name, checked to be an RFC 9110 token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionMethod(String);

impl ExtensionMethod {
    /// The verb.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Method {
    /// The method `verb` names: one of the named variants when it is one
    /// (exact, uppercase), otherwise [`Method::Other`].
    ///
    /// # Errors
    ///
    /// `verb` is not an RFC 9110 token (empty, or a space, control
    /// character, or separator in it).
    pub fn parse(verb: &str) -> Result<Self, ServiceError> {
        Ok(match verb {
            "GET" => Self::Get,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "DELETE" => Self::Delete,
            "PATCH" => Self::Patch,
            "HEAD" => Self::Head,
            "OPTIONS" => Self::Options,
            other if is_token(other) => Self::Other(ExtensionMethod(other.to_owned())),
            other => return Err(ServiceError::new(format!("{other:?} is not an HTTP method"))),
        })
    }

    /// Returns the method's canonical uppercase HTTP verb string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::Other(verb) => verb.as_str(),
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// RFC 9110 `token`: what a method and a header name must be.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// Checks one header of an outgoing request (`L6-F5`, `L3-F36`): the name
/// is an RFC 9110 token, and the value has no control character but tab —
/// in particular no CR or LF, which a transport that writes headers as
/// text (`WinHttpAddRequestHeaders`, an HTTP/1 request head) would read as
/// the start of another header. [`HttpRequest::header`] applies it, and so
/// does any transport that takes headers from elsewhere.
///
/// # Errors
///
/// Which of the two is wrong.
pub fn check_header(name: &str, value: &str) -> Result<(), ServiceError> {
    if !is_token(name) {
        return Err(ServiceError::new(format!("{name:?} is not an HTTP header name")));
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(ServiceError::new(format!(
            "the value of header `{name}` has a control character (a line break would start another header)"
        )));
    }
    Ok(())
}

/// The header a write carries its idempotency key in, the same on every
/// attempt. Like [`OWNER`] it is for the origin the write is made to:
/// [`is_origin_header`].
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// The header naming the owner: on an answer, the request's; on a queued
/// write, the owner it was queued under.
pub const OWNER: &str = "x-rn-owner";

/// The header (`1`) on a queued write that was made while no one was signed
/// in, by a client that has no [`OWNER`] to name for that.
pub const SIGNED_OUT: &str = "x-rn-signed-out";

/// The headers that carry credentials: with the other headers of
/// [`is_origin_header`], [`Redirects::Follow`] drops them when a redirect
/// leads to another origin (scheme, host, or port).
pub const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "proxy-authorization", "cookie"];

/// Whether header `name` carries credentials ([`CREDENTIAL_HEADERS`],
/// matched case-insensitively).
#[must_use]
pub fn is_credential_header(name: &str) -> bool {
    CREDENTIAL_HEADERS.iter().any(|credential| credential.eq_ignore_ascii_case(name))
}

/// Whether header `name` is only for the origin a request is made to: one
/// that carries credentials ([`is_credential_header`]), and a write's
/// idempotency key and owner ([`IDEMPOTENCY_KEY`], [`OWNER`], or
/// [`SIGNED_OUT`] for no owner), which another host has no use for and which
/// say who is asking. None is sent to another origin ([`same_origin`]), not
/// by `rustnative_data::Endpoint` and not by a redirect.
#[must_use]
pub fn is_origin_header(name: &str) -> bool {
    is_credential_header(name)
        || [IDEMPOTENCY_KEY, OWNER, SIGNED_OUT].iter().any(|own| own.eq_ignore_ascii_case(name))
}

/// Headers as `Debug` prints them: of one that carries credentials
/// ([`is_credential_header`]) or gives them (`Set-Cookie`), the name alone.
struct Printed<'a>(&'a [(String, String)]);

impl fmt::Debug for Printed<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self.0.iter().map(|(name, value)| {
            let hidden = is_credential_header(name) || name.eq_ignore_ascii_case("set-cookie");
            (name, if hidden { crate::secret::REDACTED } else { value.as_str() })
        });
        formatter.debug_list().entries(headers).finish()
    }
}

/// What a request does when the server answers with a redirect
/// (`L3-F36`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Redirects {
    /// Follow at most [`HttpRequest::MAX_REDIRECTS`] redirects; a request
    /// that would need more fails. A redirect from `https` to `http` is not
    /// followed: the request fails. A redirect to another origin (scheme,
    /// host, or port) is followed without the headers that are for the
    /// request's own origin ([`is_origin_header`]), so a bearer token
    /// (`BearerAuth`'s included) and a write's idempotency key never reach a
    /// host they were not meant for; a `303`, or a `301`/`302`
    /// answering a `POST`, is followed as a `GET` without the body, as
    /// browsers do. The default.
    ///
    /// The browser differs: its `fetch` follows up to its own limit of 20
    /// and applies the Fetch rules (it drops `Authorization` on a
    /// cross-origin redirect, and a page cannot set `Cookie` or
    /// `Proxy-Authorization` at all; an idempotency key and an owner go
    /// along, if the other origin's CORS answer allows them). `WinHTTP` and Android's connection do
    /// not follow redirects themselves; their backends do, by these rules.
    #[default]
    Follow,
    /// Follow none: the redirect response itself is the answer. In the
    /// browser, `fetch` exposes no redirect response, so the answer there is
    /// status 0 with no headers or body.
    Stop,
}

/// An outgoing HTTP request.
///
/// Encapsulated (private fields + a constructor/builder) rather than a
/// plain-field struct: unlike this crate's geometry/color value types, a
/// request has a meaningful "this came from `HttpRequest::get`, so its
/// method and body are consistent" shape worth protecting, and it is the
/// kind of type application code constructs but never needs to
/// destructure/pattern-match field-by-field (contrast with
/// `crate::reconcile::TreeNode`, which every backend does need to
/// destructure).
///
/// Every request carries the limits each backend enforces (`L3-F36`): a
/// total [`timeout`](Self::timeout) (default [`Self::DEFAULT_TIMEOUT`]), a
/// cap on the response body it buffers
/// ([`max_response_bytes`](Self::max_response_bytes), default
/// [`Self::DEFAULT_MAX_RESPONSE_BYTES`]), and a [`Redirects`] policy. Its
/// headers are checked as they are added ([`check_header`]), so no request
/// can carry a line break into a transport.
///
/// Migration (2026-10, `U05`): [`header`](Self::header) returns a
/// `Result` (add `?`), an extension verb is made with [`Method::parse`]
/// instead of `Method::Other(String)`, and requests that never set the
/// new limits get the defaults above where they had none before.
///
/// `Debug` prints the value of a header that carries credentials
/// ([`CREDENTIAL_HEADERS`]) as `[redacted]`. It prints the rest: a key in the
/// URL, in the body, or in a header of the application's own is in it.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: Duration,
    max_response_bytes: usize,
    redirects: Redirects,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { method, url, headers, body, timeout, max_response_bytes, redirects } = self;
        formatter
            .debug_struct("HttpRequest")
            .field("method", method)
            .field("url", url)
            .field("headers", &Printed(headers))
            .field("body", body)
            .field("timeout", timeout)
            .field("max_response_bytes", max_response_bytes)
            .field("redirects", redirects)
            .finish()
    }
}

impl HttpRequest {
    /// How long a request may take in all unless it says otherwise: 30
    /// seconds.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
    /// The largest response body a request buffers unless it says
    /// otherwise: 16 MiB.
    pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 << 20;
    /// The most redirects [`Redirects::Follow`] follows.
    pub const MAX_REDIRECTS: u32 = 5;

    /// Creates a `GET` request to `url` with no headers or body.
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::Get, url)
    }

    /// Creates a request using `method` to `url` with no headers or body.
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout: Self::DEFAULT_TIMEOUT,
            max_response_bytes: Self::DEFAULT_MAX_RESPONSE_BYTES,
            redirects: Redirects::Follow,
        }
    }

    /// Appends one header.
    ///
    /// # Errors
    ///
    /// The header fails [`check_header`]: a name that is not a token, or a
    /// value with a line break or another control character.
    pub fn header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, ServiceError> {
        let (name, value) = (name.into(), value.into());
        check_header(&name, &value)?;
        self.headers.push((name, value));
        Ok(self)
    }

    /// Sets the request body.
    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Sets how long the whole request may take, from connecting to the
    /// last byte of the response, through every redirect; past it the
    /// request fails. `Duration::MAX` is as good as no limit.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the largest response body to accept; a longer one fails the
    /// request instead of being buffered.
    #[must_use]
    pub const fn max_response_bytes(mut self, limit: usize) -> Self {
        self.max_response_bytes = limit;
        self
    }

    /// Sets what a redirect does.
    #[must_use]
    pub const fn redirects(mut self, redirects: Redirects) -> Self {
        self.redirects = redirects;
        self
    }

    /// Returns the request's method.
    #[must_use]
    pub const fn method(&self) -> &Method {
        &self.method
    }

    /// Returns the request's target URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the request's headers, in the order they were added.
    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// Returns the request's raw body bytes.
    #[must_use]
    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }

    /// How long the request may take in all.
    #[must_use]
    pub const fn time_limit(&self) -> Duration {
        self.timeout
    }

    /// When the request must have ended, if it starts at `now`: its time
    /// limit later, or a year later where that is sooner. No request takes
    /// a year, and a time further off than the clock counts, which
    /// `Duration::MAX` leads to, is one it cannot say.
    #[must_use]
    pub fn deadline_from(&self, now: Instant) -> Instant {
        const YEAR: Duration = Duration::from_hours(8760);
        now.checked_add(self.timeout.min(YEAR)).unwrap_or(now)
    }

    /// The largest response body the request accepts.
    #[must_use]
    pub const fn response_limit(&self) -> usize {
        self.max_response_bytes
    }

    /// What a redirect does.
    #[must_use]
    pub const fn redirect_policy(&self) -> Redirects {
        self.redirects
    }
}

/// A received HTTP response.
///
/// `Debug` prints the value of `Set-Cookie`, and of the headers it hides in an
/// [`HttpRequest`], as `[redacted]`.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { status, headers, body } = self;
        formatter
            .debug_struct("HttpResponse")
            .field("status", status)
            .field("headers", &Printed(headers))
            .field("body", body)
            .finish()
    }
}

impl HttpResponse {
    /// Creates a response from its status code, headers, and body.
    #[must_use]
    pub const fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self { status, headers, body }
    }

    /// Returns the response's HTTP status code.
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    /// Returns the response's headers.
    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// Returns the response's raw body bytes.
    #[must_use]
    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }
}

/// Executes a single HTTP request.
///
/// `#[async_trait::async_trait]` lets this stay a plain `async fn` in the
/// trait and in every impl below; the macro desugars each into a
/// `fn(...) -> Pin<Box<dyn Future<...> + Send>>` so the trait remains
/// `dyn`-compatible for `Arc<dyn HttpService>` (see [`Services`](crate::Services)) — no
/// hand-written `Box::pin(async move { ... })` at every call site. This is
/// the one place this crate's service layer takes a dependency on the
/// `async-trait` macro's desugaring choice; see "Why not a
/// `ServiceFuture<T>` type alias" on [`Services`](crate::Services) for the alternative that was considered
/// and rejected.
///
/// (`trait_variant::make` was tried first here and reverted: it desugars
/// `async fn` into `-> impl Future<...> + Send` instead of a boxed future,
/// which is *not* `dyn`-compatible — exactly wrong for a trait this crate
/// needs to store as `Arc<dyn _>`.)
#[async_trait::async_trait]
pub trait HttpService: Send + Sync {
    /// Executes `request` and returns the response, or a [`ServiceError`]
    /// if the request could not be completed.
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError>;
}

/// Certificate pinning as declared policy (`PLAN.md` Milestone 47, `C34`):
/// for each pinned host, the public keys its certificate may be for, each as
/// the SHA-256 digest of the certificate's subject public key info
/// ([`subject_public_key_info`]). An [`HttpService`] that enforces pins (on
/// Windows, `rustnative_windows::WinHttp`) refuses a connection to a pinned
/// host whose certificate is for none of its keys, before anything of the
/// request is sent. A host with no pins is checked by the system's trust
/// store alone.
///
/// A key outlives its certificates: one renewed for the same key passes. A
/// key can be lost all the same, so each host has at least two: the one it
/// uses, and one that is kept elsewhere until it is needed. A server that
/// moves to that one is still reached by every application already out.
///
/// ```
/// use rustnative_core::{CertificatePins, HostPins};
///
/// let (key, backup) = ([7_u8; 32], [8_u8; 32]);
/// let pins = CertificatePins::new().pin("api.example.com", key, backup)?;
/// assert_eq!(pins.lookup("API.example.com."), HostPins::Pinned(vec![key, backup]));
/// assert_eq!(pins.lookup("other.example.com"), HostPins::NotPinned);
/// assert_eq!(pins.lookup("api%2Eexample.com"), HostPins::NotPlain);
/// # Ok::<(), rustnative_core::ServiceError>(())
/// ```
///
/// One key alone does not build:
///
/// ```compile_fail,E0061
/// use rustnative_core::CertificatePins;
///
/// let pins = CertificatePins::new().pin("api.example.com", [7_u8; 32]);
/// ```
///
/// The digest of the key in `server.pem`, and of a private key kept for
/// later, which has no certificate yet:
///
/// ```text
/// openssl x509 -in server.pem -noout -pubkey | openssl pkey -pubin -outform der | openssl dgst -sha256
/// openssl pkey -in backup-key.pem -pubout -outform der | openssl dgst -sha256
/// ```
///
/// A host has one normal form here: ASCII letters in lower case, digits, `-`
/// and `_` between single dots, without the one dot that may end it; or an
/// IP address, an IPv6 one with or without its brackets. Anything else may
/// become a pinned name on its way to the connection (a percent-encoded or
/// full-width character does), so a client with pins connects to no such
/// host. Write an internationalized name in its ASCII form (`xn--…`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CertificatePins {
    pins: Vec<(String, [[u8; 32]; 2])>,
}

/// What [`CertificatePins::lookup`] knows of a host. Matched in full by each
/// client, so that none leaves a case out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPins {
    /// It may present only a certificate for a key with one of these SHA-256
    /// digests ([`subject_public_key_info`]), over TLS, and no redirect of its
    /// own is followed.
    Pinned(Vec<[u8; 32]>),
    /// It has no pins: the system's trust store decides alone.
    NotPinned,
    /// It is not written plainly, so it may be a pinned host: refuse it
    /// before connecting. Never the answer where there are no pins at all.
    NotPlain,
}

/// The one form a host is stored and looked up in, if it has one
/// ([`CertificatePins`]).
fn plain_host(host: &str) -> Option<String> {
    let bare = host.strip_prefix('[').and_then(|host| host.strip_suffix(']')).unwrap_or(host);
    if let Ok(address) = bare.parse::<std::net::Ipv6Addr>() {
        // One mapped from IPv4 connects to that.
        return Some(address.to_canonical().to_string());
    }
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let plain = host.split('.').all(|label| {
        !label.is_empty()
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    // What ends in a number is an address to a resolver, also `127.1` and
    // `0x7f000001`.
    let last = host.rsplit('.').next().unwrap_or_default();
    let number = last.starts_with("0x") || last.bytes().all(|byte| byte.is_ascii_digit());
    let named = !number || host.parse::<std::net::Ipv4Addr>().is_ok();
    (plain && named).then_some(host)
}

impl CertificatePins {
    /// No pins.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allows `host` to present a certificate for the key whose subject
    /// public key info has the SHA-256 digest `key`, or for the one with
    /// `backup`, which it does not use yet. Those already pinned for it stay.
    ///
    /// # Errors
    ///
    /// `host` is not a plain host, so the pins would never apply; or `backup`
    /// is `key` again, so there would be none once that key is lost.
    pub fn pin(
        mut self,
        host: &str,
        key: [u8; 32],
        backup: [u8; 32],
    ) -> Result<Self, ServiceError> {
        let plain = plain_host(host)
            .ok_or_else(|| ServiceError::new(format!("{host:?} is not a plain host to pin")))?;
        if key == backup {
            return Err(ServiceError::new(format!(
                "the backup pin of {host:?} is its pin again: it names another key, one not in use"
            )));
        }
        self.pins.push((plain, [key, backup]));
        Ok(self)
    }

    /// The hosts that have pins, in their normal form.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        self.pins.iter().map(|(host, _)| host.as_str())
    }

    /// What `host` may present. Ask with the very text handed to the
    /// connection, on the first request and on every redirect.
    #[must_use]
    pub fn lookup(&self, host: &str) -> HostPins {
        if self.pins.is_empty() {
            return HostPins::NotPinned;
        }
        let Some(host) = plain_host(host) else { return HostPins::NotPlain };
        let digests: Vec<_> = self
            .pins
            .iter()
            .filter(|(pinned, _)| *pinned == host)
            .flat_map(|(_, digests)| *digests)
            .collect();
        if digests.is_empty() { HostPins::NotPinned } else { HostPins::Pinned(digests) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_or_response_prints_no_credential() {
        let named = ["Authorization", "proxy-authorization", "COOKIE", "Set-Cookie"];
        let headers = named.map(|name| (name.to_owned(), "hunter2".to_owned()));
        let request = headers
            .iter()
            .cloned()
            .try_fold(HttpRequest::get("https://example.com"), |request, (name, value)| {
                request.header(name, value)
            })
            .and_then(|request| request.header("accept", "text/plain"))
            .unwrap();
        let response = HttpResponse::new(200, headers.to_vec(), Vec::new());
        for printed in [format!("{request:?}"), format!("{response:#?}")] {
            assert!(!printed.contains("hunter2"), "{printed}");
            assert!(named.iter().all(|name| printed.contains(name)), "{printed}");
        }
        assert!(format!("{request:?}").contains("text/plain"), "the others are printed");
    }

    // U44's review A1: a host written another way had no pins, and was
    // connected to.
    #[test]
    fn a_pinned_host_is_pinned_however_it_is_written() {
        let (key, backup) = ([7; 32], [8; 32]);
        let pins = ["api.example.com.", "[2001:DB8:0::1]", "10.0.0.1", "xn--bcher-kva.example"]
            .into_iter()
            .try_fold(CertificatePins::new(), |pins, host| pins.pin(host, key, backup))
            .unwrap();
        assert_eq!(
            pins.hosts().collect::<Vec<_>>(),
            ["api.example.com", "2001:db8::1", "10.0.0.1", "xn--bcher-kva.example"]
        );
        for host in [
            "api.example.com",
            "API.Example.com",
            "api.example.com.",
            "2001:db8::1",
            "[2001:db8:0:0::1]",
            "10.0.0.1",
            "10.0.0.1.",
            "[::ffff:10.0.0.1]",
            "XN--bcher-kva.example",
        ] {
            assert_eq!(pins.lookup(host), HostPins::Pinned(vec![key, backup]), "{host}");
        }
        for host in ["example.com", "x.api.example.com", "my_host", "localhost", "::1", "10.0.0.2"]
        {
            assert_eq!(pins.lookup(host), HostPins::NotPinned, "{host}");
        }
        for host in [
            "",
            ".",
            "api.example.com..",
            ".api.example.com",
            "api..example.com",
            "api%2Eexample.com",
            "api\u{3002}example.com",
            "api\u{ff0e}example.com",
            "\u{ff41}pi.example.com",
            "b\u{fc}cher.example",
            "api.example.com\\x",
            "api.example.com:443",
            "me@api.example.com",
            "api.example.com ",
            "[api.example.com]",
            "[::1",
            "fe80::1%1",
            "10.1",
            "0x0a000001",
            "167772161",
            "010.0.0.1",
        ] {
            assert_eq!(pins.lookup(host), HostPins::NotPlain, "{host:?}");
            assert!(CertificatePins::new().pin(host, key, backup).is_err(), "{host:?} pinned");
            assert_eq!(CertificatePins::new().lookup(host), HostPins::NotPinned, "{host:?}");
        }
    }

    // L6-F33, CRY-5: with one key pinned, its loss locks every application
    // out, and a pin given twice is one.
    #[test]
    fn a_host_is_pinned_to_two_keys_that_differ() {
        let pin = |pins: CertificatePins, key, backup| {
            pins.pin("api.example.com", [key; 32], [backup; 32])
        };
        let error = pin(CertificatePins::new(), 1, 1).unwrap_err().to_string();
        assert!(error.contains("api.example.com") && error.contains("another key"), "{error}");
        let pins = pin(CertificatePins::new(), 1, 2).and_then(|pins| pin(pins, 3, 4)).unwrap();
        let all = [1, 2, 3, 4].map(|key| [key; 32]).to_vec();
        assert_eq!(pins.lookup("api.example.com"), HostPins::Pinned(all));
    }

    #[test]
    fn http_request_builder_round_trips() {
        let request = HttpRequest::get("https://example.test")
            .header("accept", "text/plain")
            .unwrap()
            .body(b"hi".to_vec());
        assert_eq!(request.method(), &Method::Get);
        assert_eq!(request.url(), "https://example.test");
        assert_eq!(request.headers(), &[("accept".to_owned(), "text/plain".to_owned())]);
        assert_eq!(request.body_bytes(), b"hi");
        assert_eq!(request.time_limit(), HttpRequest::DEFAULT_TIMEOUT);
        assert_eq!(request.redirect_policy(), Redirects::Follow);
    }

    // L3-F36: `timeout(Duration::MAX)`, the plain way to ask for no limit,
    // is past what an `Instant` counts to, and every such request panicked.
    #[test]
    fn a_request_without_a_limit_has_a_far_deadline() {
        let now = Instant::now();
        let ends =
            |limit| HttpRequest::get("https://example.test").timeout(limit).deadline_from(now);
        assert_eq!(ends(Duration::from_millis(1500)), now + Duration::from_millis(1500));
        assert_eq!(ends(Duration::ZERO), now);
        assert!(ends(Duration::MAX) > now + Duration::from_hours(2400));
    }

    #[test]
    fn a_header_with_a_line_break_is_refused() {
        // L6-F5, L3-F36
        for (name, value) in [
            ("x-a", "1\r\nX-Injected: yes"),
            ("x-a", "1\nX"),
            ("x-a", "1\rX"),
            ("x-a", "\0"),
            ("x a", "1"),
            ("x:a", "1"),
            ("", "1"),
            ("x\r\ny", "1"),
        ] {
            assert!(
                HttpRequest::get("https://example.test").header(name, value).is_err(),
                "{name:?}: {value:?}"
            );
        }
        assert!(HttpRequest::get("https://example.test").header("x-a", "a\tb ü").is_ok());
    }

    #[test]
    fn an_extension_method_is_a_token() {
        assert_eq!(
            Method::parse("PROPFIND").map(|m| m.as_str().to_owned()),
            Ok("PROPFIND".to_owned())
        );
        assert_eq!(Method::parse("GET"), Ok(Method::Get));
        for bad in ["", "GET / HTTP/1.1\r\nX: y", "A B", "A\n"] {
            assert!(Method::parse(bad).is_err(), "{bad:?}");
        }
    }
}
