//! Secure-by-default request handling (`docs/server/security-checklist.md`):
//! request-forgery protection, a strict content security policy with a
//! per-response nonce, secure cookie defaults, rate limiting, a request
//! size limit, and security headers. Each is on unless an application
//! turns it off, and each has a test.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use http::{HeaderMap, HeaderValue, Method};

use crate::request::RequestContext;
use crate::response::ServerError;

/// `bytes` random bytes, URL-safe base64.
///
/// # Panics
///
/// If the operating system has no randomness to give, which no request
/// should be answered without.
#[must_use]
pub fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    fill_random(&mut buffer);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer)
}

/// Fills `buffer` with random bytes, or panics, as [`random_token`] does.
#[allow(clippy::expect_used, reason = "a server without randomness must not answer")]
pub(crate) fn fill_random(buffer: &mut [u8]) {
    getrandom::getrandom(buffer).expect("the operating system's random source");
}

/// `bytes` in lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
        #[expect(clippy::let_underscore_must_use, reason = "writing into a `String` cannot fail")]
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The security settings; [`Security::default`] is the strict set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Security {
    /// The largest request body accepted (default 1 MiB); larger is `413`.
    pub body_limit: usize,
    /// Requests per client per window before `429` (default 120 a minute).
    /// One for an image a live session's frame just named is not counted.
    /// An IPv6 client counts by its /64. Past 100 000 clients all being
    /// limited at once, new clients share one bucket until some refill.
    pub rate_limit: Option<(u32, Duration)>,
    /// Unsafe methods need the request-forgery token (default on).
    pub csrf: bool,
    /// `Strict-Transport-Security` (default one year, with subdomains).
    pub hsts: bool,
    /// Cross-origin isolation (`COOP`/`COEP`), off by default: it breaks
    /// embedding third-party resources, so an application opts in.
    pub cross_origin_isolation: bool,
    /// The capabilities the application's pages use: each opens its
    /// powerful features to the application's own origin in the
    /// `Permissions-Policy`; every other powerful feature stays closed
    /// (`C69-1`).
    pub capabilities: Vec<rustnative_core::Capability>,
    /// The proxies whose `X-Forwarded-For` is believed (default: loopback,
    /// so a proxy on the same machine — `rustnative deploy local`, a local
    /// nginx — is). A request arriving from one of these is keyed by the
    /// nearest address in its `X-Forwarded-For` that is not itself a
    /// trusted proxy; from anywhere else, by its peer address, so a client
    /// cannot choose its own rate-limit bucket. An entry may carry a port
    /// (`203.0.113.7:4711`, `[2001:db8::1]:4711`). One that is no address
    /// (`unknown`) ends the search, and the request is keyed by its peer
    /// address: what stands before it is the client's to choose (migration,
    /// 2026-12: it was skipped). Add the load balancer's addresses when the
    /// server runs behind one.
    pub trusted_proxies: Vec<std::net::IpAddr>,
    /// The most connections the application's own listener serves at once
    /// (default 1024); one more is closed as it arrives. A connection
    /// upgraded to a WebSocket leaves the count: its handler bounds those. So
    /// does one whose client goes away, though its handler runs on for up to
    /// [`Self::handler_timeout`]: the rate limit bounds how many a client
    /// leaves behind.
    pub max_connections: usize,
    /// How long a client has to send a request's headers, on the
    /// application's own listener and the deploy proxy (default 30 s): one
    /// deadline for the whole head, however slowly it trickles. A kept-alive
    /// connection that sends no next request within the same time is closed
    /// and its slot freed. The same time is the window for
    /// [`Self::min_send_rate`]: both bound how long a peer may keep the
    /// server waiting on it, so one setting serves both.
    pub header_timeout: Duration,
    /// The fewest bytes a second a client must take of its response while
    /// the server waits on it (default 4 KiB), on the application's own
    /// listener and the deploy proxy. The waiting is counted in windows of
    /// [`Self::header_timeout`]; a client that takes less in one, including
    /// one that reads nothing, is disconnected and its slot freed. Time
    /// with nothing to send, as between the events of a stream, never
    /// counts. `0` still disconnects a client that takes nothing at all.
    ///
    /// On Linux a client whose line has a few times this speed can be
    /// disconnected too, for the system takes a response in lumps: in tests,
    /// some lines of 8 and 16 KiB a second were (`docs/server.md`).
    pub min_send_rate: u64,
    /// How long a client has to send a request's body, on the
    /// application's own listener (default 30 s); slower is `408`.
    pub body_timeout: Duration,
    /// How long a handler has to answer, on the application's own listener
    /// (default 60 s); slower is `503`, and the handler is cancelled. A
    /// streamed body may go on after it: the deadline is for the answer to
    /// start.
    pub handler_timeout: Duration,
    /// How long the application's own listener waits, once told to stop,
    /// for the requests in flight to finish, those whose client has gone away
    /// included (default 10 s).
    pub shutdown_grace: Duration,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            body_limit: 1024 * 1024,
            rate_limit: Some((120, Duration::from_secs(60))),
            csrf: true,
            hsts: true,
            cross_origin_isolation: false,
            capabilities: Vec::new(),
            trusted_proxies: vec![
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            ],
            max_connections: 1024,
            header_timeout: Duration::from_secs(30),
            min_send_rate: 4096,
            body_timeout: Duration::from_secs(30),
            handler_timeout: Duration::from_secs(60),
            shutdown_grace: Duration::from_secs(10),
        }
    }
}

impl Security {
    /// The client a request came from: the peer, or — when the peer is a
    /// trusted proxy — the nearest untrusted address it forwarded. `None`
    /// when the host told the application nothing about the peer.
    #[must_use]
    pub fn client_address(
        &self,
        peer: Option<std::net::IpAddr>,
        headers: &HeaderMap,
    ) -> Option<std::net::IpAddr> {
        let peer = peer?;
        if !self.trusted_proxies.contains(&peer) {
            return Some(peer);
        }
        // From the server's end: each trusted proxy adds the address it was
        // spoken to from, and only what trusted ones added is true.
        for value in headers.get_all("x-forwarded-for").iter().rev() {
            for entry in value.as_bytes().rsplit(|byte| *byte == b',') {
                let Some(address) = forwarded_address(entry) else { return Some(peer) };
                if !self.trusted_proxies.contains(&address) {
                    return Some(address);
                }
            }
        }
        Some(peer)
    }
}

/// The address an `X-Forwarded-For` entry gives, with or without a port.
fn forwarded_address(entry: &[u8]) -> Option<std::net::IpAddr> {
    let entry = std::str::from_utf8(entry).ok()?.trim();
    let bare = entry.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(entry);
    bare.parse()
        .ok()
        .or_else(|| entry.parse::<std::net::SocketAddr>().ok().map(|with_port| with_port.ip()))
}

/// The rate-limit bucket `address` counts against: an IPv4 address alone,
/// an IPv6 address by its /64 — one host is commonly given a whole /64, so
/// keying by the full address would give it 2^64 buckets (`L9-F54`) — and
/// an IPv4 address a dual-stack socket reports as IPv6 as itself.
#[must_use]
pub fn client_bucket(address: std::net::IpAddr) -> std::net::IpAddr {
    use std::net::IpAddr;
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
            IpAddr::V4,
        ),
    }
}

/// The name of the rate limiter's bucket for the client at `address`.
pub(crate) fn bucket_name(address: Option<std::net::IpAddr>) -> String {
    address.map_or_else(|| "unknown".to_owned(), |address| client_bucket(address).to_string())
}

/// The per-response content-security-policy nonce: a `<script>` or
/// `<style>` the page writes itself carries it (`nonce="…"`), and nothing
/// else runs. Its `Debug` does not print it.
#[derive(Clone, PartialEq, Eq)]
pub struct CspNonce(pub String);

impl std::fmt::Debug for CspNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CspNonce").field(&redacted(&self.0)).finish()
    }
}

/// What a `Debug` prints for a secret: whether there is one.
const fn redacted(value: &str) -> &'static str {
    if value.is_empty() { "" } else { "[redacted]" }
}

impl crate::request::FromRequest for CspNonce {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        request.value::<Self>().cloned().ok_or_else(|| ServerError::internal("no CSP nonce"))
    }
}

/// The request-forgery token to put in a form (`<input type="hidden"
/// name="_csrf" value="…">`) or send as `X-CSRF-Token`. Its `Debug` does
/// not print it.
#[derive(Clone, PartialEq, Eq)]
pub struct CsrfToken(pub String);

impl std::fmt::Debug for CsrfToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CsrfToken").field(&redacted(&self.0)).finish()
    }
}

impl crate::request::FromRequest for CsrfToken {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        request.value::<Self>().cloned().ok_or_else(|| ServerError::internal("no CSRF token"))
    }
}

/// The cookie that carries the request-forgery token. In a page the runtime
/// reads it (`csrfToken` in `rn.js`), by the same rule as [`cookie_name`].
pub(crate) const CSRF_COOKIE: &str = "__Host-csrf";

/// The session's cookie (public as `auth::session::COOKIE`).
pub(crate) const SESSION_COOKIE: &str = "__Host-session";

/// What the cookie `name` is called in this run. A browser takes a `__Host-`
/// cookie from this host alone, over `https`; Safari takes none over
/// `http://localhost`, though it keeps other `Secure` cookies there. So under
/// `rustnative dev`, and never in a release build, the framework's own two
/// begin with `dev-` instead. Nothing of the request decides it: whoever sent
/// that could choose the name a sibling domain can set.
pub(crate) fn cookie_name(name: &str) -> &str {
    if !rustnative_core::dev::is_dev() {
        return name;
    }
    match name {
        CSRF_COOKIE => "dev-csrf",
        SESSION_COOKIE => "dev-session",
        _ => name,
    }
}

/// Whether a method changes something (and so needs the token).
pub(crate) fn is_unsafe(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE)
}

/// Double-submit check: an unsafe request must carry the token its cookie
/// holds, in `X-CSRF-Token` or the form's `_csrf` field. A request that
/// presents a bearer token *and no cookies at all* carries no ambient
/// credential, so it is not a forgery risk and is exempt; one that also
/// carries cookies is checked like any other, because a page on another
/// site can add an `Authorization` header to a credentialed request
/// wherever cross-origin requests are allowed.
pub(crate) fn check_csrf(request: &RequestContext) -> Result<(), ServerError> {
    if !is_unsafe(request.method()) {
        return Ok(());
    }
    if request.header("authorization").is_some_and(|value| value.starts_with("Bearer "))
        && !request.headers().contains_key(http::header::COOKIE)
    {
        return Ok(());
    }
    let Some(expected) = request.cookie(CSRF_COOKIE) else {
        return Err(ServerError::forbidden());
    };
    let submitted = request.header("x-csrf-token").map(str::to_owned).or_else(|| {
        let text = std::str::from_utf8(request.body()).ok()?;
        crate::request::form_pairs(text)
            .ok()?
            .into_iter()
            .find_map(|(key, value)| (key == "_csrf").then_some(value))
    });
    match submitted {
        Some(submitted) if constant_time_eq(submitted.as_bytes(), expected.as_bytes()) => Ok(()),
        _ => Err(ServerError::forbidden()),
    }
}

/// Compares without leaking where the first difference is: the one
/// comparison the runtime's inspection server and the development agent
/// also use, backed by `subtle`.
pub use rustnative_core::secret::constant_time_eq;

/// A `Set-Cookie` value with secure defaults: `Secure`, `HttpOnly`,
/// `SameSite=Lax`, `Path=/`. Its name and value are checked when it is
/// made, so neither can add an attribute (`L9-F5`; migration, 2026-10:
/// [`Cookie::new`] and [`Cookie::removal`] return a `Result`).
///
/// ```
/// use rustnative_server::Cookie;
///
/// let cookie = Cookie::new("theme", "dark").unwrap().to_string();
/// assert_eq!(cookie, "theme=dark; Path=/; Secure; HttpOnly; SameSite=Lax");
/// ```
///
/// Its `Debug` does not print the value; `to_string` does.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    name: String,
    value: String,
    http_only: bool,
    same_site: &'static str,
    max_age: Option<Duration>,
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cookie")
            .field("name", &self.name)
            .field("value", &redacted(&self.value))
            .field("http_only", &self.http_only)
            .field("same_site", &self.same_site)
            .field("max_age", &self.max_age)
            .finish()
    }
}

impl Cookie {
    /// A cookie with the secure defaults.
    ///
    /// # Errors
    ///
    /// `name` is not an RFC 6265 token, or `value` holds a character a
    /// cookie value cannot (`;`, `,`, a space, `"`, `\`, or a control
    /// character), which could add attributes such as `Domain` (`L9-F5`).
    /// A value that may hold them is encoded first (base64, as the session
    /// seal is).
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Result<Self, ServerError> {
        let (name, value) = (name.into(), value.into());
        let name = cookie_name(&name).to_owned();
        // RFC 6265 `cookie-name` is an RFC 2616 token: printable ASCII
        // but separators.
        let token = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&byte));
        if !token {
            return Err(ServerError::internal(format!("{name:?} is not a cookie name")));
        }
        // `cookie-octet`: printable ASCII but `"`, `,`, `;`, and `\`.
        if !value.bytes().all(|byte| byte.is_ascii_graphic() && !b"\",;\\".contains(&byte)) {
            return Err(ServerError::internal(format!(
                "the value of cookie `{name}` has a character a cookie value cannot hold"
            )));
        }
        Ok(Self { name, value, http_only: true, same_site: "Lax", max_age: None })
    }

    /// Readable by the page's script (only for values a script must send
    /// back, like the request-forgery token).
    #[must_use]
    pub const fn readable_by_script(mut self) -> Self {
        self.http_only = false;
        self
    }

    /// `SameSite=Strict`.
    #[must_use]
    pub const fn strict(mut self) -> Self {
        self.same_site = "Strict";
        self
    }

    /// Expires after `age`.
    #[must_use]
    pub const fn max_age(mut self, age: Duration) -> Self {
        self.max_age = Some(age);
        self
    }

    /// A cookie that removes `name`.
    ///
    /// # Errors
    ///
    /// `name` is not a cookie name.
    pub fn removal(name: impl Into<String>) -> Result<Self, ServerError> {
        Ok(Self::new(name, "")?.max_age(Duration::ZERO))
    }
}

impl std::fmt::Display for Cookie {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}={}; Path=/; Secure", self.name, self.value)?;
        if self.http_only {
            formatter.write_str("; HttpOnly")?;
        }
        write!(formatter, "; SameSite={}", self.same_site)?;
        if let Some(age) = self.max_age {
            write!(formatter, "; Max-Age={}", age.as_secs())?;
        }
        Ok(())
    }
}

/// Adds the security headers to a response.
/// The powerful features a page could reach, and the capability that
/// opens each; a feature no capability opens is always closed.
const POLICY: &[(&str, Option<rustnative_core::Capability>)] = {
    use rustnative_core::Capability as C;
    &[
        ("accelerometer", Some(C::Sensors)),
        ("ambient-light-sensor", Some(C::Sensors)),
        ("bluetooth", Some(C::Bluetooth)),
        ("camera", Some(C::Camera)),
        ("clipboard-read", Some(C::Clipboard)),
        ("display-capture", None),
        ("geolocation", Some(C::Location)),
        ("gyroscope", Some(C::Sensors)),
        ("hid", None),
        ("magnetometer", Some(C::Sensors)),
        ("microphone", Some(C::Microphone)),
        ("midi", None),
        ("payment", None),
        ("serial", Some(C::SerialPorts)),
        ("usb", None),
        ("web-share", Some(C::SystemShare)),
    ]
};

/// The `Permissions-Policy` for pages using `capabilities`: their features
/// open to this origin (`(self)`), every other powerful feature closed.
#[must_use]
pub fn permissions_policy(capabilities: &[rustnative_core::Capability]) -> String {
    POLICY
        .iter()
        .map(|(feature, capability)| {
            let open = capability.is_some_and(|capability| capabilities.contains(&capability));
            format!("{feature}={}", if open { "(self)" } else { "()" })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Marks a response whose page has a WebAssembly subtree: its policy
/// allows compiling WebAssembly (`'wasm-unsafe-eval'`) and nothing more.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WasmPage;

pub(crate) fn secure_headers(
    headers: &mut HeaderMap,
    security: &Security,
    nonce: &str,
    wasm: bool,
) {
    let wasm = if wasm { " 'wasm-unsafe-eval'" } else { "" };
    let mut set = |name: &'static str, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.entry(name).or_insert(value);
        }
    };
    set(
        "content-security-policy",
        format!(
            "default-src 'self'; script-src 'self' 'nonce-{nonce}'{wasm}; style-src 'self' 'nonce-{nonce}'; \
             img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; \
             form-action 'self'"
        ),
    );
    set("x-content-type-options", "nosniff".into());
    set("x-frame-options", "DENY".into());
    set("referrer-policy", "strict-origin-when-cross-origin".into());
    set("permissions-policy", permissions_policy(&security.capabilities));
    if security.hsts {
        set("strict-transport-security", "max-age=31536000; includeSubDomains".into());
    }
    if security.cross_origin_isolation {
        set("cross-origin-opener-policy", "same-origin".into());
        set("cross-origin-embedder-policy", "require-corp".into());
    }
}

/// The most clients the rate limiter tracks one by one.
const MAX_BUCKETS: usize = 100_000;

/// The bucket new clients share once [`MAX_BUCKETS`] are all mid-limit
/// (no address reads like this).
const OVERFLOW: &str = "(new clients)";

/// A token bucket per client.
#[derive(Debug, Default)]
pub(crate) struct RateLimiter {
    buckets: Mutex<Buckets>,
}

#[derive(Debug, Default)]
struct Buckets {
    by_client: HashMap<String, (f64, Instant)>,
    /// When a full table was last swept for refilled buckets.
    swept: Option<Instant>,
    /// The images live frames told clients to ask for, which they have not
    /// yet: each client with an image's name.
    invited: HashSet<(String, String)>,
}

/// The most invitations there are at once.
#[cfg(feature = "serve")]
const MAX_INVITED: usize = 100_000;

impl RateLimiter {
    /// A live frame named the image `name`, which `client` was not shown
    /// before: its request for it is the server's doing, which sent such
    /// images in the frame before, and not the person's ([`Self::invited`]).
    #[cfg(feature = "serve")]
    pub(crate) fn invite(&self, client: &str, name: &str) {
        let mut guard = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.invited.len() >= MAX_INVITED {
            // Those requests count as any other's then.
            guard.invited.clear();
        }
        guard.invited.insert((client.to_owned(), name.to_owned()));
    }

    /// Whether `client` was invited to the image `name`, which it asks for:
    /// an invitation is for one request, which its limit does not count.
    pub(crate) fn invited(&self, client: &str, name: &str) -> bool {
        let mut guard = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.invited.remove(&(client.to_owned(), name.to_owned()))
    }

    /// Takes one token for `client`; `Err` holds how long until one frees.
    pub(crate) fn take(&self, client: &str, limit: (u32, Duration)) -> Result<(), Duration> {
        self.take_at(client, limit, Instant::now())
    }

    fn take_at(&self, client: &str, limit: (u32, Duration), now: Instant) -> Result<(), Duration> {
        let (capacity, window) = limit;
        let capacity = f64::from(capacity.max(1));
        let rate = capacity / window.as_secs_f64().max(f64::EPSILON);
        let mut guard = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Buckets { by_client: buckets, swept, .. } = &mut *guard;
        let mut client = client;
        if buckets.len() >= MAX_BUCKETS && !buckets.contains_key(client) {
            // A bucket that has refilled says nothing a fresh one would not:
            // drop those, and keep every client still being limited. A full
            // table is swept at most once per token's refill time, not on
            // every new client's request.
            let refill = Duration::from_secs_f64(1.0 / rate);
            if swept.is_none_or(|at| now.duration_since(at) >= refill) {
                *swept = Some(now);
                buckets.retain(|_, (tokens, last)| {
                    *tokens + now.duration_since(*last).as_secs_f64() * rate < capacity
                });
            }
            if buckets.len() >= MAX_BUCKETS {
                // Past this many clients all mid-limit, a new client shares
                // one bucket with every other new client; nobody already
                // limited is let off (`L9-F54`).
                client = OVERFLOW;
            }
        }
        let (tokens, last) = buckets.entry(client.to_owned()).or_insert((capacity, now));
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * rate).min(capacity);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - *tokens) / rate))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    #[test]
    fn a_token_a_nonce_and_a_cookie_print_only_whether_there_is_one() {
        let of = |value: &str| {
            let (token, nonce) = (CsrfToken(value.into()), CspNonce(value.into()));
            format!("{token:?} {nonce:?} {:?}", Cookie::new("sid", value).unwrap())
        };
        let (some, none) = (of("zq-marker"), of(""));
        assert!(!some.contains("zq-marker") && some.contains("name: \"sid\""), "{some}");
        assert!(some.contains("CsrfToken(\"[redacted]\") CspNonce(\"[redacted]\")"), "{some}");
        assert!(none.contains("CsrfToken(\"\") CspNonce(\"\")"), "{none}");
        assert!(none.contains("value: \"\""), "{none}");
    }

    // One bound on a peer that does not read, for both listeners. (Written out
    // in `default`, which builds without `serve`.)
    #[cfg(feature = "serve")]
    #[test]
    fn the_defaults_are_those_of_a_live_server() {
        use crate::listen::{MIN_SEND_RATE, WRITE_WINDOW};
        let Security { header_timeout, min_send_rate, .. } = Security::default();
        assert_eq!((header_timeout, min_send_rate), (WRITE_WINDOW, MIN_SEND_RATE));
    }

    fn forwarded(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static(value));
        headers
    }

    // Review M7: an entry that cannot be read was skipped, and what the
    // client wrote before it was its address.
    #[test]
    fn an_unreadable_forwarded_entry_ends_the_trusted_chain() {
        let security = Security::default();
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        for (chain, client) in [
            ("198.51.100.1, 203.0.113.7:4711", "203.0.113.7"),
            ("198.51.100.1, [2001:db8::1]:4711", "2001:db8::1"),
            ("198.51.100.1, [2001:db8::1]", "2001:db8::1"),
            ("198.51.100.1, 203.0.113.7:4711, 127.0.0.1:80", "203.0.113.7"),
            ("198.51.100.1, unknown", "127.0.0.1"),
            ("198.51.100.1, unknown, 127.0.0.1", "127.0.0.1"),
            ("198.51.100.1,", "127.0.0.1"),
            ("198.51.100.1, _hidden, 203.0.113.7", "203.0.113.7"),
        ] {
            let found = security.client_address(Some(peer), &forwarded(chain)).unwrap();
            assert_eq!(found.to_string(), client, "{chain}");
        }
        let mut several = forwarded("203.0.113.7");
        several.append("x-forwarded-for", HeaderValue::from_bytes(b"\xff").unwrap());
        assert_eq!(security.client_address(Some(peer), &several), Some(peer));
    }

    #[test]
    fn a_cookie_cannot_add_attributes() {
        // L9-F5
        for (name, value) in [
            ("a", "b; Domain=evil.example"),
            ("a", "b,c"),
            ("a", "b c"),
            ("a", "\"b"),
            ("a", "b\\c"),
            ("a", "b\r\nSet-Cookie: x=y"),
            ("a=b", "c"),
            ("a;b", "c"),
            ("", "c"),
        ] {
            let cookie = Cookie::new(name, value).map(|cookie| cookie.to_string());
            assert!(cookie.is_err(), "{name:?}={value:?} became {cookie:?}");
        }
        let cookie = Cookie::new("__Host-csrf", "aZ09-_.~+/=").unwrap().to_string();
        assert_eq!(cookie, "__Host-csrf=aZ09-_.~+/=; Path=/; Secure; HttpOnly; SameSite=Lax");
    }

    #[test]
    fn a_trusted_proxy_s_forwarded_client_keys_the_request() {
        let security = Security::default();
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let client: IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(security.client_address(Some(local), &forwarded("203.0.113.7")), Some(client));
        // A spoofed entry on the left is not believed: the nearest
        // untrusted address is the one the trusted proxy saw.
        assert_eq!(
            security.client_address(Some(local), &forwarded("198.51.100.1, 203.0.113.7")),
            Some(client)
        );
    }

    #[test]
    fn an_untrusted_peer_cannot_choose_its_bucket() {
        let security = Security::default();
        let peer: IpAddr = "203.0.113.9".parse().unwrap();
        assert_eq!(security.client_address(Some(peer), &forwarded("10.0.0.1")), Some(peer));
        assert_eq!(security.client_address(None, &forwarded("10.0.0.1")), None);
    }

    #[test]
    fn refilled_buckets_are_dropped_before_any_amnesty() {
        let limiter = RateLimiter::default();
        let limit = (1, Duration::from_secs(3600));
        assert!(limiter.take("busy", limit).is_ok());
        assert!(limiter.take("busy", limit).is_err());
        {
            let mut guard = limiter.buckets.lock().unwrap();
            let buckets = &mut guard.by_client;
            for index in 0..100_001 {
                buckets.insert(format!("idle-{index}"), (1.0, Instant::now()));
            }
        }
        assert!(limiter.take("someone", limit).is_ok());
        assert!(limiter.take("busy", limit).is_err(), "still limited: its bucket was kept");
    }

    // L7-F17
    #[cfg(feature = "serve")]
    #[test]
    fn an_invitation_is_one_clients_for_one_image_and_there_are_not_ever_more() {
        let limiter = RateLimiter::default();
        limiter.invite("one", "a");
        limiter.invite("one", "a");
        assert!(!limiter.invited("one", "b") && !limiter.invited("other", "a"));
        assert!(limiter.invited("one", "a"));
        assert!(!limiter.invited("one", "a"), "used up");
        limiter.invite("one", "a");
        limiter.invite("other", "b");
        assert!(limiter.invited("one", "a") && limiter.invited("other", "b"), "both stand");
        for index in 0..=MAX_INVITED {
            limiter.invite("one", &index.to_string());
        }
        assert!(limiter.buckets.lock().unwrap().invited.len() <= MAX_INVITED);
        assert!(limiter.invited("one", &MAX_INVITED.to_string()));
    }

    // L9-F54
    #[test]
    fn a_full_table_of_limited_clients_is_no_amnesty() {
        let limiter = RateLimiter::default();
        let limit = (1, Duration::from_secs(3600));
        assert!(limiter.take("busy", limit).is_ok());
        {
            let mut guard = limiter.buckets.lock().unwrap();
            let buckets = &mut guard.by_client;
            for index in 0..MAX_BUCKETS {
                buckets.insert(format!("limited-{index}"), (0.0, Instant::now()));
            }
        }
        assert!(limiter.take("new-1", limit).is_ok(), "new clients share one bucket");
        let swept = limiter.buckets.lock().unwrap().swept;
        assert!(swept.is_some());
        assert!(limiter.take("new-2", limit).is_err());
        assert_eq!(
            limiter.buckets.lock().unwrap().swept,
            swept,
            "a full table is not swept again for every new client"
        );
        assert!(limiter.take("busy", limit).is_err(), "nobody limited is let off");
        assert!(limiter.buckets.lock().unwrap().by_client.len() <= MAX_BUCKETS + 2);
    }

    /// A table with a bucket for every client it has room for, none with a
    /// token left at `now`.
    fn full(now: Instant) -> RateLimiter {
        let limiter = RateLimiter::default();
        let clients = (0..MAX_BUCKETS).map(|index| (format!("limited-{index}"), (0.0, now)));
        limiter.buckets.lock().unwrap().by_client.extend(clients);
        limiter
    }

    // L9-F54: with a full table, one that is limited is still told by its own
    // bucket, not by the one that new clients share.
    #[test]
    fn a_limited_client_of_a_full_table_keeps_its_bucket() {
        let now = Instant::now();
        let limiter = full(now);
        let limit = (1, Duration::from_secs(10));
        assert_eq!(limiter.take_at("limited-7", limit, now), Err(Duration::from_secs(10)));
        assert!(!limiter.buckets.lock().unwrap().by_client.contains_key(OVERFLOW));
    }

    #[test]
    fn a_limited_client_waits_for_what_its_token_still_lacks() {
        let (limiter, start) = (RateLimiter::default(), Instant::now());
        let take = |seconds| {
            limiter.take_at(
                "one",
                (1, Duration::from_secs(10)),
                start + Duration::from_secs(seconds),
            )
        };
        assert_eq!(take(0), Ok(()));
        assert_eq!(take(5), Err(Duration::from_secs(5)), "half of one is there");
        assert_eq!(take(10), Ok(()));
    }

    // L9-F54: what a full table drops is what has refilled, that and no more.
    #[test]
    fn a_full_table_drops_a_bucket_once_it_has_refilled() {
        let limit = (1, Duration::from_secs(10));
        let start = Instant::now();
        for (seconds, dropped) in [(5, false), (10, true)] {
            let limiter = full(start);
            let now = start + Duration::from_secs(seconds);
            assert!(limiter.take_at("new", limit, now).is_ok());
            let mut guard = limiter.buckets.lock().unwrap();
            let left = std::mem::take(&mut guard.by_client);
            assert_eq!(left.contains_key("limited-7"), !dropped, "after {seconds} s");
            assert_eq!(left.contains_key("new"), dropped, "a place of its own after {seconds} s");
        }
    }

    // L9-F54
    #[test]
    fn an_ipv6_client_counts_by_its_64() {
        let one: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same: IpAddr = "2001:db8:1:2:ffff:ffff:ffff:ffff".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(client_bucket(one), client_bucket(same));
        assert_ne!(client_bucket(one), client_bucket(other));
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert_eq!(client_bucket(mapped), "203.0.113.7".parse::<IpAddr>().unwrap());
        assert_ne!(client_bucket(mapped), client_bucket("::ffff:203.0.113.8".parse().unwrap()));
    }
}
