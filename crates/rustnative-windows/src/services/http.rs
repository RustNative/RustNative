//! `WinHttp`: the framework's [`HttpService`] on Windows, over `WinHTTP`,
//! with certificate pinning as declared policy (`PLAN.md` Milestone 47,
//! `C34`).
//!
//! Each request runs on the blocking pool with `WinHTTP`'s synchronous API.
//! For a host with pins ([`CertificatePins`]), the request is sent in two
//! steps: the headers first — which completes the TLS handshake — then,
//! only once the server's certificate matches a pin, the body. A mismatch
//! ends the request with an error before a byte of the body leaves the
//! machine. Redirects are not followed for a pinned host, so a redirect
//! cannot lead the request somewhere the pins do not cover.
//!
//! The request's limits (`L3-F36`) are enforced here: its time limit is
//! one deadline, and every blocking call's `WinHTTP` timeout is set from the
//! time left just before it, so none ends after the deadline; its response
//! limit ends the read with an error; and redirects are followed here, not
//! by `WinHTTP`: at most `MAX_REDIRECTS`, never from `https` to `http`, and
//! without credential headers to another origin. Headers reach `WinHttpAddRequestHeaders` already
//! checked by [`HttpRequest::header`], so none carries a line break
//! (`L6-F5`).

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Instant;

use rustnative_core::services::Redirects;
use rustnative_core::{CertificatePins, HttpRequest, HttpResponse, HttpService, ServiceError};
use windows_sys::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTPS,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_RECEIVE_TIMEOUT,
    WINHTTP_OPTION_SERVER_CERT_CONTEXT, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWriteData,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCryptHash, CERT_CONTEXT, CertFreeCertificateContext,
};

use super::run_blocking;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error(what: &str) -> ServiceError {
    ServiceError::new(format!("{what} failed: {}", std::io::Error::last_os_error()))
}

/// A `WinHTTP` handle, closed when dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void, what: &str) -> Result<Self, ServiceError> {
        if raw.is_null() { Err(last_error(what)) } else { Ok(Self(raw)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle WinHTTP returned, closed exactly once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// The SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut digest = [0_u8; 32];
    let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    // SAFETY: the pseudo-handle is a documented constant (Windows 10+); the
    // input and output pointers and lengths describe live buffers.
    unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            32,
        );
    }
    digest
}

/// The framework's HTTP service on Windows, over `WinHTTP`. For a host
/// with [`CertificatePins`], the headers are sent first and the body only
/// once the server's certificate matches a pin; plain HTTP and redirects are
/// refused for that host.
#[derive(Debug, Clone, Default)]
pub struct WinHttp {
    pins: Arc<CertificatePins>,
    agent: String,
}

impl WinHttp {
    /// A service with no pins.
    #[must_use]
    pub fn new() -> Self {
        Self { pins: Arc::new(CertificatePins::new()), agent: "RustNative".to_owned() }
    }

    /// Enforces `pins`.
    #[must_use]
    pub fn with_pins(mut self, pins: CertificatePins) -> Self {
        self.pins = Arc::new(pins);
        self
    }
}

#[async_trait::async_trait]
impl HttpService for WinHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let pins = Arc::clone(&self.pins);
        let agent = self.agent.clone();
        run_blocking(move || send(&agent, &pins, &request)).await
    }
}

struct Target {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn crack(url: &str) -> Result<Target, ServiceError> {
    let url_wide = wide(url);
    let mut host = vec![0_u16; 256];
    let mut path = vec![0_u16; 2048];
    let mut extra = vec![0_u16; 2048];
    let mut parts = URL_COMPONENTS {
        dwStructSize: u32::try_from(size_of::<URL_COMPONENTS>()).unwrap_or(0),
        lpszHostName: host.as_mut_ptr(),
        dwHostNameLength: 256,
        lpszUrlPath: path.as_mut_ptr(),
        dwUrlPathLength: 2048,
        lpszExtraInfo: extra.as_mut_ptr(),
        dwExtraInfoLength: 2048,
        ..URL_COMPONENTS::default()
    };
    // SAFETY: a nul-terminated URL (length 0 means "terminated"); each
    // component buffer is live and its length is given in characters.
    if unsafe { WinHttpCrackUrl(url_wide.as_ptr(), 0, 0, &raw mut parts) } == 0 {
        return Err(last_error("WinHttpCrackUrl"));
    }
    let text = |buffer: &[u16], length: u32| {
        String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0).min(buffer.len())])
    };
    Ok(Target {
        secure: parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS,
        host: text(&host, parts.dwHostNameLength),
        port: parts.nPort,
        path: text(&path, parts.dwUrlPathLength) + &text(&extra, parts.dwExtraInfoLength),
    })
}

/// The digest of the certificate the server of `request` presented.
fn server_certificate(request: &Handle) -> Result<[u8; 32], ServiceError> {
    let mut context: *const CERT_CONTEXT = std::ptr::null();
    let mut size = u32::try_from(size_of::<*const CERT_CONTEXT>()).unwrap_or(0);
    // SAFETY: the option writes one `PCCERT_CONTEXT` into the buffer given,
    // whose size is passed.
    let ok = unsafe {
        WinHttpQueryOption(
            request.0,
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            (&raw mut context).cast(),
            &raw mut size,
        )
    };
    if ok == 0 || context.is_null() {
        return Err(last_error("reading the server certificate"));
    }
    // SAFETY: WinHTTP returned a valid certificate context, which we own
    // and free below; its encoded bytes live as long as it does.
    let digest = unsafe {
        let certificate = &*context;
        let encoded = std::slice::from_raw_parts(
            certificate.pbCertEncoded,
            usize::try_from(certificate.cbCertEncoded).unwrap_or(0),
        );
        let digest = sha256(encoded);
        CertFreeCertificateContext(context);
        digest
    };
    Ok(digest)
}

fn query_status(request: &Handle) -> Result<u16, ServiceError> {
    let mut status = 0_u32;
    let mut size = 4_u32;
    // SAFETY: the number flag makes WinHTTP write one `u32` into `status`.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&raw mut status).cast(),
            &raw mut size,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error("reading the status"));
    }
    u16::try_from(status).map_err(|_| ServiceError::new("an out-of-range status code"))
}

fn query_headers(request: &Handle) -> Vec<(String, String)> {
    let mut size = 0_u32;
    // SAFETY: a null buffer asks for the size needed, in bytes.
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null_mut(),
        );
    }
    let mut buffer = vec![0_u16; usize::try_from(size).unwrap_or(0) / 2 + 1];
    // SAFETY: the buffer holds the `size` bytes WinHTTP asked for.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let text = String::from_utf16_lossy(&buffer[..usize::try_from(size).unwrap_or(0) / 2]);
    text.split("\r\n")
        .skip(1) // the status line
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Sets one `u32` option on `handle`.
fn set_option(handle: &Handle, option: u32, value: u32) {
    // SAFETY: each option used here takes one `u32`, whose size is passed.
    unsafe { WinHttpSetOption(handle.0, option, (&raw const value).cast(), 4) };
}

/// The milliseconds left before `deadline`, at least 1 (0 would mean "no
/// timeout" to `WinHTTP`), or an error once it has passed.
fn remaining(deadline: Instant) -> Result<u32, ServiceError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(ServiceError::new("the request timed out"));
    }
    Ok(u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1))
}

fn read_body(request: &Handle, limit: usize, deadline: Instant) -> Result<Vec<u8>, ServiceError> {
    let mut body = Vec::new();
    loop {
        set_option(request, WINHTTP_OPTION_RECEIVE_TIMEOUT, remaining(deadline)?);
        let mut available = 0_u32;
        // SAFETY: WinHTTP writes the count into `available`.
        if unsafe { WinHttpQueryDataAvailable(request.0, &raw mut available) } == 0 {
            return Err(last_error("WinHttpQueryDataAvailable"));
        }
        if available == 0 {
            return Ok(body);
        }
        if body.len().saturating_add(usize::try_from(available).unwrap_or(usize::MAX)) > limit {
            return Err(ServiceError::new(format!(
                "the response is larger than the request's limit of {limit} bytes"
            )));
        }
        let start = body.len();
        body.resize(start + usize::try_from(available).unwrap_or(0), 0);
        let mut read = 0_u32;
        // SAFETY: the buffer has `available` bytes free from `start`.
        if unsafe {
            WinHttpReadData(request.0, body[start..].as_mut_ptr().cast(), available, &raw mut read)
        } == 0
        {
            return Err(last_error("WinHttpReadData"));
        }
        body.truncate(start + usize::try_from(read).unwrap_or(0));
        if read == 0 {
            return Ok(body);
        }
    }
}

/// One exchange's answer, before its body is read.
struct Answer {
    handle: Handle,
    status: u16,
    headers: Vec<(String, String)>,
    // Kept alive for `handle`.
    _connection: Handle,
}

/// Sets each phase's timeout to the time left before `deadline`, so no
/// blocking call outlives it (`L3-F36`): `WinHttpSendRequest` resolves,
/// connects, and sends one after another, so those three share what is
/// left; each later call gets all of it, set again just before it.
fn set_timeouts(handle: &Handle, deadline: Instant) -> Result<(), ServiceError> {
    let left = i32::try_from(remaining(deadline)?).unwrap_or(i32::MAX);
    let third = (left / 3).max(1);
    // SAFETY: a live request handle; the timeouts are in milliseconds.
    if unsafe { WinHttpSetTimeouts(handle.0, third, third, third, left) } == 0 {
        return Err(last_error("WinHttpSetTimeouts"));
    }
    Ok(())
}

/// Sends one request (`WinHTTP` follows no redirect itself) and receives
/// its status and headers.
#[allow(clippy::too_many_arguments, reason = "one exchange's parts, all needed")]
fn exchange(
    session: &Handle,
    pins: &CertificatePins,
    target: &Target,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    deadline: Instant,
) -> Result<Answer, ServiceError> {
    let pinned = pins.is_pinned(&target.host);
    if pinned && !target.secure {
        return Err(ServiceError::new(format!("{} is pinned; plain HTTP is refused", target.host)));
    }
    let host = wide(&target.host);
    // SAFETY: a live session and a nul-terminated host name.
    let connection = Handle::new(
        unsafe { WinHttpConnect(session.0, host.as_ptr(), target.port, 0) },
        "WinHttpConnect",
    )?;
    let verb = wide(method);
    let path = wide(&target.path);
    let flags = if target.secure { WINHTTP_FLAG_SECURE } else { 0 };
    // SAFETY: a live connection; nul-terminated verb and path; null version,
    // referrer, and accept types mean the defaults.
    let handle = Handle::new(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                flags,
            )
        },
        "WinHttpOpenRequest",
    )?;
    // Redirects are followed by `send`, which applies the policy (limit,
    // no downgrade, no credentials to another origin) that `WinHTTP`'s own
    // following does not (it resends added headers to any host).
    set_option(&handle, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_REDIRECTS);
    set_timeouts(&handle, deadline)?;
    if !headers.is_empty() {
        let headers = headers.iter().fold(String::new(), |mut all, (name, value)| {
            use std::fmt::Write as _;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(all, "{name}: {value}\r\n");
            all
        });
        let headers = wide(&headers);
        // SAFETY: nul-terminated headers; `u32::MAX` means "terminated".
        if unsafe {
            WinHttpAddRequestHeaders(handle.0, headers.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD)
        } == 0
        {
            return Err(last_error("WinHttpAddRequestHeaders"));
        }
    }
    let length =
        u32::try_from(body.len()).map_err(|_| ServiceError::new("the body is too large"))?;
    // Headers only: the body follows once the certificate is checked.
    // SAFETY: a live request; no additional headers or optional data; the
    // total length announces the body written below.
    if unsafe { WinHttpSendRequest(handle.0, std::ptr::null(), 0, std::ptr::null(), 0, length, 0) }
        == 0
    {
        return Err(last_error("WinHttpSendRequest"));
    }
    if pinned {
        let digest = server_certificate(&handle)?;
        if !pins.allows(&target.host, &digest) {
            return Err(ServiceError::new(format!(
                "{} presented a certificate that matches none of its pins",
                target.host
            )));
        }
    }
    if !body.is_empty() {
        // Only the write is left of the send phase: it gets all the time
        // left (review N5).
        let left = i32::try_from(remaining(deadline)?).unwrap_or(i32::MAX);
        // SAFETY: a live request handle; the timeouts are in milliseconds.
        if unsafe { WinHttpSetTimeouts(handle.0, left, left, left, left) } == 0 {
            return Err(last_error("WinHttpSetTimeouts"));
        }
        let mut written = 0_u32;
        // SAFETY: the body buffer and its length.
        if unsafe { WinHttpWriteData(handle.0, body.as_ptr().cast(), length, &raw mut written) }
            == 0
        {
            return Err(last_error("WinHttpWriteData"));
        }
    }
    set_option(&handle, WINHTTP_OPTION_RECEIVE_TIMEOUT, remaining(deadline)?);
    // SAFETY: a live request whose body has been written.
    if unsafe { WinHttpReceiveResponse(handle.0, std::ptr::null_mut()) } == 0 {
        return Err(last_error("WinHttpReceiveResponse"));
    }
    let status = query_status(&handle)?;
    let headers = query_headers(&handle);
    Ok(Answer { handle, status, headers, _connection: connection })
}

/// `path` with its `.` and `..` segments resolved (RFC 3986 §5.2.4); the
/// query or fragment after it is kept as it is.
fn without_dots(path: &str) -> String {
    let (path, rest) = path.find(['?', '#']).map_or((path, ""), |at| path.split_at(at));
    let mut segments: Vec<&str> = Vec::new();
    let parts: Vec<&str> = path.split('/').collect();
    for (index, segment) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        match *segment {
            "." => {
                if last {
                    segments.push("");
                }
            }
            ".." => {
                if segments.len() > 1 {
                    segments.pop();
                }
                if last {
                    segments.push("");
                }
            }
            other => segments.push(other),
        }
    }
    let joined = segments.join("/");
    let joined = if joined.starts_with('/') { joined } else { format!("/{joined}") };
    joined + rest
}

/// The URL a `Location` header names, relative to the URL whose parts are
/// `from` (RFC 3986 §5.2: absolute, network-path, absolute-path, query,
/// fragment, and relative-path references; review N2).
fn resolve(from: &Target, location: &str) -> String {
    let scheme = if from.secure { "https" } else { "http" };
    // `WinHttpCrackUrl` keeps an IPv6 host's brackets.
    let host = if from.host.contains(':') && !from.host.starts_with('[') {
        format!("[{}]", from.host)
    } else {
        from.host.clone()
    };
    let origin = format!("{scheme}://{host}:{}", from.port);
    let base = if from.path.is_empty() { "/" } else { from.path.as_str() };
    let path = base.split(['?', '#']).next().unwrap_or("/");
    let lower = location.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{origin}{}", without_dots(location))
    } else if location.starts_with('?') {
        format!("{origin}{path}{location}")
    } else if location.starts_with('#') || location.is_empty() {
        let without_fragment = base.split('#').next().unwrap_or(base);
        format!("{origin}{without_fragment}{location}")
    } else {
        let directory = path.rsplit_once('/').map_or("/", |(directory, _)| directory);
        format!("{origin}{}", without_dots(&format!("{directory}/{location}")))
    }
}

fn send(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
) -> Result<HttpResponse, ServiceError> {
    let deadline = Instant::now() + request.time_limit();
    let agent = wide(agent);
    // SAFETY: nul-terminated agent; null proxy strings with the automatic
    // proxy access type, as documented.
    let session = Handle::new(
        unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;
    let mut target = crack(request.url())?;
    // A pinned host's redirects are not followed: a redirect cannot lead
    // the request somewhere the pins do not cover.
    let follow = request.redirect_policy() == Redirects::Follow && !pins.is_pinned(&target.host);
    let mut method = request.method().as_str().to_owned();
    let mut headers = request.headers().to_vec();
    let mut body = request.body_bytes();
    let mut followed = 0;
    loop {
        let answer = exchange(&session, pins, &target, &method, &headers, body, deadline)?;
        let location = answer
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.clone());
        let redirect = matches!(answer.status, 301 | 302 | 303 | 307 | 308);
        let (true, true, Some(location)) = (follow, redirect, location) else {
            let body = read_body(&answer.handle, request.response_limit(), deadline)?;
            return Ok(HttpResponse::new(answer.status, answer.headers, body));
        };
        followed += 1;
        if followed > HttpRequest::MAX_REDIRECTS {
            return Err(ServiceError::new(format!(
                "more than {} redirects",
                HttpRequest::MAX_REDIRECTS
            )));
        }
        let next = crack(&resolve(&target, &location))?;
        if target.secure && !next.secure {
            return Err(ServiceError::new("a redirect from https to http is not followed"));
        }
        if (next.secure, &next.host, next.port) != (target.secure, &target.host, target.port) {
            headers.retain(|(name, _)| !rustnative_core::services::is_credential_header(name));
        }
        if answer.status == 303 || (matches!(answer.status, 301 | 302) && method == "POST") {
            if method != "HEAD" {
                "GET".clone_into(&mut method);
            }
            body = &[];
            // The body's own headers go with it (review N6).
            headers.retain(|(name, _)| !name.to_ascii_lowercase().starts_with("content-"));
        }
        target = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_standard_vector() {
        let digest = sha256(b"abc");
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    #[test]
    fn urls_crack_into_host_port_and_path() {
        let target =
            crack("https://example.com:8443/a/b?c=d").unwrap_or_else(|error| panic!("{error}"));
        assert!(target.secure);
        assert_eq!(
            (target.host.as_str(), target.port, target.path.as_str()),
            ("example.com", 8443, "/a/b?c=d")
        );
    }

    #[test]
    fn a_request_round_trips_through_a_local_server() {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("{error}"));
        let port = listener.local_addr().map_or(0, |address| address.port());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap_or_else(|error| panic!("{error}"));
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !String::from_utf8_lossy(&request).contains("hello") {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
            )]
            let _ = stream.write_all(
                b"HTTP/1.1 201 Created
X-Test: yes
Content-Length: 2

ok",
            );
            String::from_utf8_lossy(&request).into_owned()
        });
        let request = HttpRequest::new(
            rustnative_core::Method::Post,
            format!("http://127.0.0.1:{port}/echo"),
        )
        .header("X-Client", "rustnative")
        .unwrap()
        .body(b"hello".to_vec());
        let response = send("test", &CertificatePins::new(), &request)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(response.status(), 201);
        assert_eq!(response.body_bytes(), b"ok");
        assert!(response.headers().iter().any(|(name, value)| name == "X-Test" && value == "yes"));
        let seen = server.join().unwrap_or_default();
        assert!(seen.starts_with("POST /echo") && seen.contains("X-Client: rustnative"), "{seen}");
    }

    /// A server that answers `count` connections, the `n`th with
    /// `answer(port, n)`, and returns every request head it read. A test
    /// that stops early connects the rest itself (`finish`).
    fn serve(
        count: usize,
        answer: impl Fn(u16, usize) -> Vec<u8> + Send + 'static,
    ) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| panic!("{error}"));
        let port = listener.local_addr().map_or(0, |address| address.port());
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for n in 0..count {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                if !request.is_empty() {
                    seen.push(String::from_utf8_lossy(&request).into_owned());
                }
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
                )]
                let _ = stream.write_all(&answer(port, n));
            }
            seen
        });
        (port, server)
    }

    /// Unblocks `serve`'s remaining accepts and returns what it saw.
    fn finish(
        port: u16,
        count: usize,
        server: std::thread::JoinHandle<Vec<String>>,
    ) -> Vec<String> {
        for _ in 0..count {
            drop(std::net::TcpStream::connect(("127.0.0.1", port)));
        }
        server.join().unwrap_or_default()
    }

    const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    #[test]
    fn a_header_value_cannot_add_a_header() {
        // L6-F5
        let (port, server) = serve(1, |_, _| EMPTY.to_vec());
        let refused = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .header("X-Name", "a\r\nX-Injected: yes");
        assert!(refused.is_err());
        let seen = finish(port, 1, server).join("");
        assert!(!seen.contains("X-Injected"), "{seen}");
    }

    #[test]
    fn a_response_past_the_limit_fails() {
        // L3-F36
        let (port, server) = serve(1, |_, _| {
            let mut answer =
                b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
            answer.extend(std::iter::repeat_n(b'x', 4096));
            answer
        });
        let request =
            HttpRequest::get(format!("http://127.0.0.1:{port}/")).max_response_bytes(1000);
        let outcome = send("test", &CertificatePins::new(), &request);
        let _ = finish(port, 1, server);
        assert!(outcome.is_err_and(|error| error.to_string().contains("limit")));
    }

    #[test]
    fn a_silent_server_times_out() {
        // L3-F36
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .timeout(std::time::Duration::from_millis(500));
        let started = Instant::now();
        let outcome = send("test", &CertificatePins::new(), &request);
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        drop(listener);
    }

    #[test]
    fn redirects_stop_at_the_limit() {
        // L3-F36: at most `MAX_REDIRECTS` (5) are followed.
        let (port, server) = serve(8, |port, _| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let outcome = send(
            "test",
            &CertificatePins::new(),
            &HttpRequest::get(format!("http://127.0.0.1:{port}/")),
        );
        let seen = finish(port, 8, server);
        assert!(seen.len() <= 6 && outcome.is_err(), "{} requests: {outcome:?}", seen.len());
    }

    #[test]
    fn a_relative_location_resolves_against_the_request_url() {
        // Review N2: RFC 3986 §5.4 cases on `WinHttpCrackUrl`'s parts.
        let at = |url: &str, location: &str| resolve(&crack(url).unwrap(), location);
        assert_eq!(at("http://h:1", "next"), "http://h:1/next");
        assert_eq!(at("http://h:1/a/b/c?q=1", "d"), "http://h:1/a/b/d");
        assert_eq!(at("http://h:1/a/b/c?q=1", "./d/"), "http://h:1/a/b/d/");
        assert_eq!(at("http://h:1/a/b/c?q=1", "../d"), "http://h:1/a/d");
        assert_eq!(at("http://h:1/a/b/c?q=1", "../../../../d"), "http://h:1/d");
        assert_eq!(at("http://h:1/a/b/c?q=1", "?y"), "http://h:1/a/b/c?y");
        assert_eq!(at("http://h:1/a/b/c?q=1", "#f"), "http://h:1/a/b/c?q=1#f");
        assert_eq!(at("http://h:1/a/b/c", "/x/../y?z"), "http://h:1/y?z");
        assert_eq!(at("https://h/a", "//o.example/p"), "https://o.example/p");
        assert_eq!(at("https://h/a", "HTTP://o.example/p"), "HTTP://o.example/p");
        assert_eq!(at("http://[::1]:8/a/b", "c"), "http://[::1]:8/a/c");
    }

    #[test]
    fn a_post_turned_get_by_a_redirect_carries_no_body_headers() {
        // Review N6
        let (port, server) = serve(2, |port, n| {
            if n == 0 {
                format!("HTTP/1.1 303 See Other\r\nLocation: http://127.0.0.1:{port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
            } else {
                EMPTY.to_vec()
            }
        });
        let request = HttpRequest::new(
            rustnative_core::Method::Post,
            format!("http://127.0.0.1:{port}/form"),
        )
        .header("Content-Type", "application/json")
        .unwrap()
        .body(b"{}".to_vec());
        let outcome = send("test", &CertificatePins::new(), &request);
        let seen = finish(port, 2, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        assert!(seen.len() == 2 && seen[1].starts_with("GET /done"), "{seen:?}");
        assert!(!seen[1].to_ascii_lowercase().contains("content-type"), "{seen:?}");
    }

    #[test]
    fn credentials_do_not_follow_a_redirect_to_another_host() {
        // L3-F36 (review I1): a 302 to another origin drops Authorization
        // and Cookie; a redirect within the origin keeps them.
        let (other, foreign) = serve(1, |_, _| EMPTY.to_vec());
        let (port, home) = serve(2, move |port, n| {
            let to = if n == 0 {
                format!("http://127.0.0.1:{port}/same")
            } else {
                format!("http://localhost:{other}/foreign")
            };
            format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .header("Authorization", "Bearer secret")
            .and_then(|request| request.header("Cookie", "session=secret"))
            .and_then(|request| request.header("X-Kept", "yes"))
            .unwrap();
        let outcome = send("test", &CertificatePins::new(), &request);
        let at_home = finish(port, 2, home);
        let abroad = finish(other, 1, foreign).join("");
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        assert!(
            at_home.len() == 2 && at_home[1].contains("Authorization: Bearer secret"),
            "{at_home:?}"
        );
        assert!(abroad.starts_with("GET /foreign") && abroad.contains("X-Kept: yes"), "{abroad}");
        assert!(!abroad.contains("secret"), "{abroad}");
    }

    #[test]
    fn a_trickling_body_still_ends_at_the_deadline() {
        // L3-F36 (review I2): every read gets only the time left.
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut buffer = [0_u8; 1024];
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test server only drains the request before answering"
            )]
            let _ = stream.read(&mut buffer);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test server only drains the request before answering"
            )]
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");
            for _ in 0..100 {
                if stream.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .timeout(std::time::Duration::from_millis(800));
        let started = Instant::now();
        let outcome = send("test", &CertificatePins::new(), &request);
        let took = started.elapsed();
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(took < std::time::Duration::from_millis(1500), "{took:?}");
        drop(server);
    }

    #[test]
    fn a_pinned_host_is_refused_over_plain_http() {
        let pins = CertificatePins::new().pin("example.com", [0; 32]);
        let outcome = send("test", &pins, &HttpRequest::get("http://example.com/"));
        assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
    }
}
