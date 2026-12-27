//! `WinHttp`: the framework's [`HttpService`] on Windows, over `WinHTTP`,
//! with certificate pinning as declared policy (`PLAN.md` Milestone 47,
//! `C34`).
//!
//! Each request runs on the blocking pool with `WinHTTP`'s synchronous API.
//! For a host with pins ([`CertificatePins`]), the request is sent in two
//! steps: the headers first — which completes the TLS handshake — then,
//! only once the key of the server's certificate matches a pin, the body. A
//! mismatch ends the request with an error before a byte of the body leaves
//! the machine; the headers, and so the whole of a request without a body,
//! have left it by then. Redirects are not followed for a pinned host, so a
//! redirect cannot lead the request somewhere the pins do not cover. A client
//! with pins connects to no host it cannot look up ([`HostPins::NotPlain`]).
//!
//! The request's limits (`L3-F36`) are enforced here: its time limit is
//! one deadline, and every blocking call's `WinHTTP` timeout is set from the
//! time left just before it, so none ends after the deadline; its response
//! limit ends the read with an error; and redirects are followed here, not
//! by `WinHTTP`, as [`HttpRequest::redirected`] says: at most `MAX_REDIRECTS`, never from `https` to `http`, and
//! without credential headers to another origin. Headers reach `WinHttpAddRequestHeaders` already
//! checked by [`HttpRequest::header`], so none carries a line break
//! (`L6-F5`).

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Instant;

use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, ServiceError,
    subject_public_key_info,
};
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
    let error = std::io::Error::last_os_error();
    ServiceError::new(format!("{what} failed: {error}")).with_source(error)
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

/// The SHA-256 digest of `bytes`, unless Windows fails to make one. That is
/// no digest: all zeros could be one that somebody pinned.
fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    let mut digest = [0_u8; 32];
    let length = u32::try_from(bytes.len()).ok()?;
    // SAFETY: the pseudo-handle is a documented constant (Windows 10+); the
    // input and output pointers and lengths describe live buffers.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            32,
        )
    };
    (status >= 0).then_some(digest)
}

/// What a pin names of the certificate whose DER this is (CRY-5).
fn key_digest(certificate: &[u8]) -> Option<[u8; 32]> {
    sha256(subject_public_key_info(certificate).ok()?)
}

/// The framework's HTTP service on Windows, over `WinHTTP`. For a host
/// with [`CertificatePins`], the headers are sent first and the body only
/// once the server's certificate is for a pinned key; plain HTTP and
/// redirects are refused for that host.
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
        // The fragment is the client's own, never sent (RFC 9110 §4.2.5).
        path: text(&path, parts.dwUrlPathLength)
            + text(&extra, parts.dwExtraInfoLength).split('#').next().unwrap_or_default(),
    })
}

/// The digest of the key the server of `request` presented.
fn server_key(request: &Handle) -> Result<[u8; 32], ServiceError> {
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
        let digest = key_digest(encoded);
        CertFreeCertificateContext(context);
        digest
    };
    digest.ok_or_else(|| ServiceError::new("the server's certificate could not be checked"))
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

/// Sets one `u32` option on `handle`. An option refused fails the request:
/// a time limit or a redirect policy that was not applied must not pass for
/// one that was (`L6-F60`).
fn set_option(handle: &Handle, option: u32, value: u32) -> Result<(), ServiceError> {
    // SAFETY: each option used here takes one `u32`, whose size is passed.
    if unsafe { WinHttpSetOption(handle.0, option, (&raw const value).cast(), 4) } == 0 {
        return Err(last_error("WinHttpSetOption"));
    }
    Ok(())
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
        set_option(request, WINHTTP_OPTION_RECEIVE_TIMEOUT, remaining(deadline)?)?;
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
fn exchange(
    session: &Handle,
    pins: &CertificatePins,
    target: &Target,
    request: &HttpRequest,
    deadline: Instant,
) -> Result<Answer, ServiceError> {
    let (headers, body) = (request.headers(), request.body_bytes());
    let digests = match pins.lookup(&target.host) {
        HostPins::Pinned(_) if !target.secure => {
            let message = format!("{} is pinned; plain HTTP is refused", target.host);
            return Err(ServiceError::new(message));
        }
        HostPins::Pinned(digests) => Some(digests),
        HostPins::NotPinned => None,
        HostPins::NotPlain => {
            let message = format!("{:?} is not a plain host, and may be a pinned one", target.host);
            return Err(ServiceError::new(message));
        }
    };
    let host = wide(&target.host);
    // SAFETY: a live session and a nul-terminated host name.
    let connection = Handle::new(
        unsafe { WinHttpConnect(session.0, host.as_ptr(), target.port, 0) },
        "WinHttpConnect",
    )?;
    let verb = wide(request.method().as_str());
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
    set_option(&handle, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_REDIRECTS)?;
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
    if let Some(digests) = digests {
        if !digests.contains(&server_key(&handle)?) {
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
    set_option(&handle, WINHTTP_OPTION_RECEIVE_TIMEOUT, remaining(deadline)?)?;
    // SAFETY: a live request whose body has been written.
    if unsafe { WinHttpReceiveResponse(handle.0, std::ptr::null_mut()) } == 0 {
        return Err(last_error("WinHttpReceiveResponse"));
    }
    let status = query_status(&handle)?;
    let headers = query_headers(&handle);
    Ok(Answer { handle, status, headers, _connection: connection })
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
    let follow = request.redirect_policy() == Redirects::Follow;
    let mut request = request.clone();
    for _ in 0..=HttpRequest::MAX_REDIRECTS {
        let target = crack(request.url())?;
        let answer = exchange(&session, pins, &target, &request, deadline)?;
        let head = HttpResponse::new(answer.status, answer.headers, Vec::new());
        let next = if follow { next_hop(&request, pins, &target.host, &head) } else { None };
        let Some(next) = next else {
            let body = read_body(&answer.handle, request.response_limit(), deadline)?;
            return Ok(HttpResponse::new(head.status(), head.headers().to_vec(), body));
        };
        request = next?;
    }
    Err(ServiceError::new(format!("more than {} redirects", HttpRequest::MAX_REDIRECTS)))
}

/// The request that follows the redirect `host` answered with, if it is one
/// to follow.
fn next_hop(
    request: &HttpRequest,
    pins: &CertificatePins,
    host: &str,
    head: &HttpResponse,
) -> Option<Result<HttpRequest, ServiceError>> {
    // A pinned host's redirects are not followed, wherever in the chain it
    // is: a redirect cannot lead the request somewhere the pins do not
    // cover.
    if pins.lookup(host) != HostPins::NotPinned {
        return None;
    }
    // The core decides what a redirect may lead to (`L3-F35`).
    request.redirected(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Review A13: only the first host was asked about. Decided here, since
    // a pinned host is one with a certificate, which loopback has not.
    #[test]
    fn a_pinned_hosts_redirect_is_not_followed_wherever_it_is_in_the_chain() {
        let pins = CertificatePins::new().pin("pinned.example", [0; 32], [1; 32]).unwrap();
        let head = HttpResponse::new(
            302,
            vec![("Location".to_owned(), "https://elsewhere.example/".to_owned())],
            Vec::new(),
        );
        let request = HttpRequest::get("https://first.example/");
        assert!(next_hop(&request, &pins, "first.example", &head).is_some());
        assert!(next_hop(&request, &pins, "Pinned.example.", &head).is_none());
    }

    // U44's review A1: a host written another way than its pin was looked up
    // as one without pins, and connected to.
    #[test]
    fn a_client_with_pins_connects_to_no_host_it_cannot_look_up() {
        let pins = CertificatePins::new().pin("localhost", [0; 32], [1; 32]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for (host, reason) in [
            ("LOCALHOST.", "plain HTTP"),
            ("127%2E0%2E0%2E1", "not a plain host"),
            ("127\u{3002}0\u{3002}0\u{3002}1", "not a plain host"),
            ("\u{ff4c}ocalhost", "not a plain host"),
            ("127.1", "not a plain host"),
        ] {
            let request = HttpRequest::get(format!("http://{host}:{port}/"));
            let error = send("test", &pins, &request).unwrap_err().to_string();
            assert!(error.contains(reason), "{host}: {error}");
        }
        let nobody = listener.accept().map(|_| ()).unwrap_err();
        assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock, "something was sent");

        // The same on a redirect from a host without pins.
        let (port, server) = serve(2, |port, _| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://127%2E0%2E0%2E1:{port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let outcome =
            send("test", &pins, &HttpRequest::get(format!("http://127.0.0.1:{port}/first")));
        let seen = finish(port, 2, server);
        assert!(outcome.is_err_and(|error| error.to_string().contains("not a plain host")));
        assert_eq!(seen.len(), 1, "{seen:?}");
    }

    // `HttpRequest::redirected` answers a request that follows no redirect
    // itself, which was read as the caller's own policy.
    #[test]
    fn every_redirect_up_to_the_limit_is_followed() {
        const MOVED: &[u8] = b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (port, server) = serve(3, |_, n| if n < 2 { MOVED.to_vec() } else { EMPTY.to_vec() });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let outcome = send("test", &CertificatePins::new(), &request);
        let seen = finish(port, 3, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        assert_eq!(seen.len(), 3, "{seen:?}");
    }

    #[test]
    fn sha256_matches_the_standard_vector() {
        let digest = sha256(b"abc").unwrap();
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    // L6-F33: a pin named the certificate, which every renewal changes.
    #[test]
    fn a_pin_names_the_key_of_a_certificate() {
        rustnative_conformance::certificates::key_pins(key_digest);
    }

    #[test]
    fn urls_crack_into_host_port_and_path() {
        let target = crack("https://example.com:8443/a/b?c=d#here")
            .unwrap_or_else(|error| panic!("{error}"));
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
    fn an_option_winhttp_refuses_fails_the_request() {
        // L6-F60: a session handle takes no per-request feature flags.
        let agent = wide("test");
        // SAFETY: as in `send`.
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
        )
        .unwrap();
        let refused =
            set_option(&session, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_REDIRECTS);
        assert!(refused.is_err(), "WinHTTP refused the option, and nobody heard");
    }

    /// The conformance suite's host: the real client, and a server of the
    /// test's own on loopback.
    struct Loopback {
        port: u16,
    }

    impl rustnative_conformance::services::ServiceHost for Loopback {
        fn services(&self) -> rustnative_core::Services {
            rustnative_core::Services::default().with_http(Arc::new(WinHttp::new()))
        }

        fn block_on<F: Future>(&self, future: F) -> F::Output {
            tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
        }

        fn http_origin(&self) -> Option<String> {
            Some(format!("http://127.0.0.1:{}", self.port))
        }
    }

    #[test]
    fn the_client_keeps_the_conformance_suites_http_promises() {
        // L6-F60: the suite every host runs, against the real client.
        const ECHO: &[u8] = b"HTTP/1.1 200 OK\r\nX-Conformance: yes\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
        const MOVED: &[u8] = b"HTTP/1.1 302 Found\r\nLocation: /conformance/echo\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        // The suite's requests in order: echo; moved, followed to echo;
        // moved, not followed; echo, not following.
        let expected = [ECHO, MOVED, ECHO, MOVED, ECHO];
        let (port, server) = serve(expected.len(), move |_, n| expected[n].to_vec());
        let outcome = rustnative_conformance::services::http(&Loopback { port });
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
        let seen = finish(port, expected.len(), server);
        let paths: Vec<_> = seen.iter().filter_map(|head| head.split(' ').nth(1)).collect();
        let (echo, moved) = ("/conformance/echo", "/conformance/moved");
        assert_eq!(paths, [echo, moved, echo, moved, echo], "what the server was asked");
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
        let pins = CertificatePins::new().pin("example.com", [0; 32], [1; 32]).unwrap();
        let outcome = send("test", &pins, &HttpRequest::get("http://example.com/"));
        assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
    }
}
