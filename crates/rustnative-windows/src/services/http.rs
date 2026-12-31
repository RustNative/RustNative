//! `WinHttp`: the framework's [`HttpService`] on Windows, over `WinHTTP`,
//! with certificate pinning as declared policy (`PLAN.md` Milestone 47,
//! `C34`).
//!
//! Each request runs on the blocking pool, which waits for the steps of a
//! `WinHTTP` request opened for asynchronous calls ([`Exchange`]).
//! For a host with pins ([`CertificatePins`]), the key of the server's
//! certificate is looked at each time `WinHTTP` is about to send something of
//! the request ([`Context::check`]): over a new connection, over one that was
//! kept, and where it sends the request again. If it matches no pin, or no
//! certificate can be seen, the request ends there, and no byte of it has
//! left the machine. **That order is measured, not promised**: Microsoft does
//! not say that nothing goes out before `WINHTTP_CALLBACK_STATUS_SENDING_REQUEST`
//! returns. `a_key_that_is_not_pinned_gets_no_byte_of_a_request` counts it at
//! the server, so a Windows that does it otherwise fails the tests. What holds
//! in any case: where no key was looked at by the time the head is sent, the
//! body is not sent and no answer is taken ([`answer`]).
//!
//! Redirects are not followed for a pinned host, so a redirect cannot lead
//! the request somewhere the pins do not cover. A client with pins connects to
//! no host it cannot look up ([`HostPins::NotPlain`]). A server that asks for
//! a client certificate is told that there is none.
//!
//! The request's limits (`L3-F36`) are enforced here: its time limit is
//! one deadline, past which no step is waited for; a response that breaks
//! off is an error ([`expected_length`]); its response
//! limit ends the read with an error; and redirects are followed here, not
//! by `WinHTTP`, as [`HttpRequest::redirected`] says: at most `MAX_REDIRECTS`, never from `https` to `http`, and
//! without credential headers to another origin. A 401 or a proxy's 407 is the
//! application's to answer, as on the other hosts: Windows signs in nowhere by
//! itself. Headers reach `WinHttpAddRequestHeaders` already
//! checked by [`HttpRequest::header`], so none carries a line break
//! (`L6-F5`).

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, Method, ServiceError,
    subject_public_key_info,
};
use windows_sys::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_OPERATION_CANCELLED, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ASYNC_RESULT, WINHTTP_CALLBACK_FLAG_DATA_AVAILABLE,
    WINHTTP_CALLBACK_FLAG_HEADERS_AVAILABLE, WINHTTP_CALLBACK_FLAG_READ_COMPLETE,
    WINHTTP_CALLBACK_FLAG_REQUEST_ERROR, WINHTTP_CALLBACK_FLAG_SENDREQUEST_COMPLETE,
    WINHTTP_CALLBACK_FLAG_WRITE_COMPLETE, WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
    WINHTTP_CALLBACK_STATUS_HANDLE_CREATED, WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE,
    WINHTTP_CALLBACK_STATUS_READ_COMPLETE, WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
    WINHTTP_CALLBACK_STATUS_SENDING_REQUEST, WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE,
    WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE, WINHTTP_DISABLE_AUTHENTICATION,
    WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_ASYNC, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_CLIENT_CERT_CONTEXT,
    WINHTTP_OPTION_CONNECT_TIMEOUT, WINHTTP_OPTION_CONTEXT_VALUE, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, WINHTTP_OPTION_RECEIVE_TIMEOUT,
    WINHTTP_OPTION_RESOLVE_TIMEOUT, WINHTTP_OPTION_SEND_TIMEOUT,
    WINHTTP_OPTION_SERVER_CERT_CONTEXT, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetStatusCallback, WinHttpWriteData,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCryptHash, CERT_CONTEXT, CertFreeCertificateContext,
};

use super::run_blocking;
use crate::native::win32::ignored_by_contract;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error(what: &str) -> ServiceError {
    let error = std::io::Error::last_os_error();
    ServiceError::new(format!("{what} failed: {error}")).with_source(error)
}

/// A `WinHTTP` handle, closed when dropped, or null once it was.
struct Handle(AtomicPtr<c_void>);

impl Handle {
    fn new(raw: *mut c_void, what: &str) -> Result<Self, ServiceError> {
        if raw.is_null() { Err(last_error(what)) } else { Ok(Self(AtomicPtr::new(raw))) }
    }

    /// The handle; null once it was closed, which `WinHTTP` refuses.
    fn raw(&self) -> *mut c_void {
        self.0.load(Ordering::Acquire)
    }

    fn close(&self) {
        let raw = self.0.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !raw.is_null() {
            // SAFETY: a handle WinHTTP returned, closed exactly once: whoever
            // comes first takes it out.
            unsafe { WinHttpCloseHandle(raw) };
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.close();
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
/// with [`CertificatePins`], nothing of a request is sent before the
/// server's certificate was seen to be for a pinned key; plain HTTP and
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
    // No buffer but a length that is not 0 asks where in `url_wide` a part
    // is, however long: a signed link's query is.
    let mut parts = URL_COMPONENTS {
        dwStructSize: u32::try_from(size_of::<URL_COMPONENTS>()).unwrap_or(0),
        dwHostNameLength: 1,
        dwUrlPathLength: 1,
        dwExtraInfoLength: 1,
        ..URL_COMPONENTS::default()
    };
    // SAFETY: a nul-terminated URL (length 0 means "terminated"), and a
    // size-stamped description without buffers to write to.
    if unsafe { WinHttpCrackUrl(url_wide.as_ptr(), 0, 0, &raw mut parts) } == 0 {
        return Err(last_error("WinHttpCrackUrl"));
    }
    let text = |part: *mut u16, length: u32| {
        // A part that is not there has no place, and no length.
        let start = (part as usize).checked_sub(url_wide.as_ptr() as usize)? / size_of::<u16>();
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        url_wide.get(start..end).map(String::from_utf16_lossy)
    };
    let text = |part, length| text(part, length).unwrap_or_default();
    Ok(Target {
        secure: parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS,
        host: text(parts.lpszHostName, parts.dwHostNameLength),
        port: parts.nPort,
        // The fragment is the client's own, never sent (RFC 9110 §4.2.5).
        path: text(parts.lpszUrlPath, parts.dwUrlPathLength)
            + text(parts.lpszExtraInfo, parts.dwExtraInfoLength)
                .split('#')
                .next()
                .unwrap_or_default(),
    })
}

/// The digest of the key the server of `request` presented; `None` where no
/// server presented one, over plain HTTP or as a proxy answered in its place.
fn server_key(request: &Handle) -> Option<Result<[u8; 32], ServiceError>> {
    let mut context: *const CERT_CONTEXT = std::ptr::null();
    let mut size = u32::try_from(size_of::<*const CERT_CONTEXT>()).unwrap_or(0);
    // SAFETY: the option writes one `PCCERT_CONTEXT` into the buffer given,
    // whose size is passed.
    let ok = unsafe {
        WinHttpQueryOption(
            request.raw(),
            WINHTTP_OPTION_SERVER_CERT_CONTEXT,
            (&raw mut context).cast(),
            &raw mut size,
        )
    };
    if ok == 0 || context.is_null() {
        return None;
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
    Some(digest.ok_or_else(|| ServiceError::new("its certificate could not be checked")))
}

fn query_status(request: &Handle) -> Result<u16, ServiceError> {
    let mut status = 0_u32;
    let mut size = 4_u32;
    // SAFETY: the number flag makes WinHTTP write one `u32` into `status`.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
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

/// Writes the response's header lines into `into`, if they fit; whether they
/// did, and how many units they take.
fn raw_headers(request: &Handle, into: &mut [u16]) -> (bool, usize) {
    let mut size = u32::try_from(size_of_val(into)).unwrap_or(u32::MAX);
    // SAFETY: `into` is `size` bytes long, and WinHTTP writes no more; it
    // answers in `size` how many it wrote, or needs.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            into.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
        )
    };
    (ok != 0, usize::try_from(size).unwrap_or(0) / 2)
}

fn query_headers(request: &Handle) -> Vec<(String, String)> {
    let (_, needed) = raw_headers(request, &mut []);
    let mut buffer = vec![0_u16; needed + 1];
    let (true, length) = raw_headers(request, &mut buffer) else { return Vec::new() };
    let text = String::from_utf16_lossy(&buffer[..length.min(needed)]);
    text.split("\r\n")
        .skip(1) // the status line
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Sets one option on `handle`. An option refused fails the request: a time
/// limit or a redirect policy that was not applied must not pass for one that
/// was (`L6-F60`). A `value` without a size, `()`, is none: a null one.
fn set_option<T: Copy>(handle: &Handle, option: u32, value: T) -> Result<(), ServiceError> {
    let size = u32::try_from(size_of::<T>()).unwrap_or(0);
    let at = if size == 0 { std::ptr::null() } else { (&raw const value).cast() };
    // SAFETY: `value` is live for the call, and its size is passed, which
    // WinHTTP holds against the option's own.
    if unsafe { WinHttpSetOption(handle.raw(), option, at, size) } == 0 {
        return Err(last_error("WinHttpSetOption"));
    }
    Ok(())
}

/// Says beforehand that there is no client certificate. `WinHTTP` would fail
/// the request of a server that only asks for one.
fn no_client_certificate(request: &Handle) -> Result<(), ServiceError> {
    // No value is that answer (`WINHTTP_NO_CLIENT_CERT_CONTEXT`).
    set_option(request, WINHTTP_OPTION_CLIENT_CERT_CONTEXT, ())
}

/// What `WinHTTP` tells of a call that runs on.
enum Step {
    /// It is done; a read, with so many bytes.
    Done(usize),
    /// It failed, with this error.
    Failed(u32),
}

/// A request, for its [`Exchange`] and for `on_status`: either may end it.
struct Request {
    handle: Handle,
    /// Why nothing was sent to the server.
    refused: OnceLock<ServiceError>,
    /// Whether its host has no pins, or a pinned key was found.
    cleared: AtomicBool,
}

/// A pinned host, and the digests of its keys.
struct Pinned {
    host: String,
    keys: Vec<[u8; 32]>,
}

/// What `on_status` is called with.
struct Context {
    steps: Sender<Step>,
    request: Arc<Request>,
    /// None: the system's trust store decides alone.
    pinned: Option<Pinned>,
}

/// What is said of a pinned host where its certificate cannot be had.
const UNSEEN: &str = "no certificate of it was seen; a proxy on the way may have refused to \
                      connect to it";

/// Closes a request when it is dropped.
struct Closing<'a>(&'a Request);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.handle.close();
    }
}

impl Context {
    /// Called as `WinHTTP` is about to send something of the request. It has
    /// the server's certificate by then and waits for this to return; closed
    /// in here, the request sends nothing.
    fn check(&self) {
        let Some(Pinned { host, keys }) = &self.pinned else { return };
        // Unless a pinned key is found: a panic on the way refuses as well.
        let closing = Closing(&self.request);
        let why = match server_key(&self.request.handle) {
            Some(Ok(key)) if keys.contains(&key) => {
                self.request.cleared.store(true, Ordering::Release);
                std::mem::forget(closing);
                return;
            }
            Some(Ok(_)) => format!("{host} presented a certificate that matches none of its pins"),
            Some(Err(error)) => format!("{host} is pinned, and nothing was sent to it: {error}"),
            None => format!(
                "{host} is pinned, and nothing was sent to it: {UNSEEN} ({})",
                std::io::Error::last_os_error()
            ),
        };
        // The first reason stands. It is there before the exchange hears
        // that the request ended.
        self.request.refused.get_or_init(|| ServiceError::new(why));
        drop(closing);
        ignored_by_contract(self.steps.send(Step::Failed(ERROR_WINHTTP_OPERATION_CANCELLED)));
    }
}

/// Told by `WinHTTP`, on a thread of its own or within a call, how a request
/// comes on. `context` is the [`Context`] [`Exchange::open`] lent the request.
unsafe extern "system" fn on_status(
    _handle: *mut c_void,
    context: usize,
    status: u32,
    information: *mut c_void,
    length: u32,
) {
    crate::native::message_loop::guarded(
        "http status",
        std::ptr::null_mut(),
        || (),
        || {
            // SAFETY: the one count `Exchange::open` left with the request.
            // It is given back at the last of its messages only.
            let context =
                unsafe { Arc::from_raw(std::ptr::with_exposed_provenance::<Context>(context)) };
            if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
                return;
            }
            // A count of our own: `check` may close the request, and its last
            // message may then come before `check` is done.
            let context = Arc::clone(&ManuallyDrop::new(context));
            let step = match status {
                WINHTTP_CALLBACK_STATUS_SENDING_REQUEST => return context.check(),
                WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
                | WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE
                | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Step::Done(0),
                WINHTTP_CALLBACK_STATUS_READ_COMPLETE => {
                    Step::Done(usize::try_from(length).unwrap_or(0))
                }
                WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
                    // SAFETY: with this status `information` is the result
                    // of the call that failed, alive while this runs.
                    Step::Failed(unsafe { (*information.cast::<WINHTTP_ASYNC_RESULT>()).dwError })
                }
                _ => return,
            };
            // The exchange listens until its handle is closed; past that
            // nobody asks.
            ignored_by_contract(context.steps.send(step));
        },
    );
}

/// What `on_status` is to be told. The header's
/// `WINHTTP_CALLBACK_FLAG_HANDLES`, and of its `_ALL_COMPLETIONS` those of a
/// request: `windows-sys` has neither.
const WANTED: u32 = WINHTTP_CALLBACK_FLAG_SENDREQUEST_COMPLETE
    | WINHTTP_CALLBACK_FLAG_HEADERS_AVAILABLE
    | WINHTTP_CALLBACK_FLAG_DATA_AVAILABLE
    | WINHTTP_CALLBACK_FLAG_READ_COMPLETE
    | WINHTTP_CALLBACK_FLAG_WRITE_COMPLETE
    | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR
    | WINHTTP_CALLBACK_STATUS_SENDING_REQUEST
    | WINHTTP_CALLBACK_STATUS_HANDLE_CREATED
    | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;

/// One request, and its time limit. A blocking call of `WinHTTP` does not end
/// at a time: its timeouts begin again with each byte that comes, and closing
/// its handle does not wake it. So the request is made of asynchronous calls,
/// and each is waited for until the deadline at most ([`Self::finish`]); a
/// server that sends its head a byte at a time, or takes the body as slowly,
/// holds nobody longer (`L6-F5`, `L3-F36`).
struct Exchange {
    request: Arc<Request>,
    /// What `on_status` is called with.
    context: usize,
    /// Disconnected once `WinHTTP` is done with the request for good.
    told: Receiver<Step>,
    deadline: Instant,
    // Kept alive for `handle`.
    _connection: Handle,
}

impl Exchange {
    /// Takes `handle`, a request nothing was asked of yet, to a host that is
    /// `pinned` or not.
    fn open(
        handle: Handle,
        connection: Handle,
        deadline: Instant,
        pinned: Option<Pinned>,
    ) -> Result<Self, ServiceError> {
        let (steps, told) = channel();
        let cleared = AtomicBool::new(pinned.is_none());
        let request = Arc::new(Request { handle, refused: OnceLock::new(), cleared });
        let handle = &request.handle;
        let lent = Arc::new(Context { steps, request: Arc::clone(&request), pinned });
        let context = Arc::as_ptr(&lent).expose_provenance();
        set_option(handle, WINHTTP_OPTION_CONTEXT_VALUE, context)?;
        // SAFETY: a live request without a callback; `on_status` takes the
        // context just set.
        let before = unsafe { WinHttpSetStatusCallback(handle.raw(), Some(on_status), WANTED, 0) };
        // The answer is the callback before, none here, or the invalid one.
        if before.is_some() {
            return Err(last_error("WinHttpSetStatusCallback"));
        }
        // From here on it is the request's, and `on_status` drops it.
        std::mem::forget(lent);
        Ok(Self { request, context, told, deadline, _connection: connection })
    }

    /// Sends the request's head, which announces a body of `length` bytes.
    fn send_head(&mut self, length: u32) -> Result<(), ServiceError> {
        // SAFETY: a live request; no additional headers or optional data.
        let started = unsafe {
            WinHttpSendRequest(
                self.request.handle.raw(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                length,
                self.context,
            )
        };
        self.finish(started, "WinHttpSendRequest").map(drop)
    }

    /// Waits for the call of `what`, which answered `started`: what it did,
    /// or an error, also when the deadline comes first. Either way `WinHTTP`
    /// uses no buffer of that call when this returns. A request that was
    /// refused says why.
    fn finish(&mut self, started: i32, what: &str) -> Result<usize, ServiceError> {
        // Taken first: a request refused within the call failed it.
        let outcome = if started == 0 { Err(last_error(what)) } else { self.wait_for(what) };
        match self.request.refused.get() {
            Some(why) => Err(why.clone()),
            None => outcome,
        }
    }

    fn wait_for(&self, what: &str) -> Result<usize, ServiceError> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        let step = if left.is_zero() { None } else { self.told.recv_timeout(left).ok() };
        match step {
            Some(Step::Done(count)) => Ok(count),
            Some(Step::Failed(error)) => {
                let error = i32::from_ne_bytes(error.to_ne_bytes());
                let error = std::io::Error::from_raw_os_error(error);
                Err(ServiceError::new(format!("{what} failed: {error}")).with_source(error))
            }
            None => {
                self.close();
                Err(ServiceError::new("the request timed out"))
            }
        }
    }

    /// Ends the request, whatever is under way, and waits until `WinHTTP`
    /// let go of it, which it does at once: measured on Windows 11 (26100),
    /// within 2 ms while it looked up a name that took it 1.3 s, connected,
    /// waited for a TLS answer or waited for the head.
    fn close(&self) {
        self.request.handle.close();
        while self.told.recv().is_ok() {}
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.close();
    }
}

/// How many bytes the body of `head`, the answer to a request of `method`,
/// has, if it says so. `WinHTTP` reports chunks that break off, but a
/// connection that closes before `Content-Length` bytes came is the end of
/// the body to it. It is not asked to decompress, so what it hands over is
/// what was sent.
///
/// # Errors
///
/// The answer names a length and a transfer coding, and `WinHTTP` then reports
/// no chunk that is missing either; or it names two lengths, of which
/// `WinHTTP` takes the first. Nothing would tell a part from the whole, and
/// RFC 9112 (section 6.3) has both handled as errors.
fn expected_length(method: &Method, head: &HttpResponse) -> Result<Option<u64>, ServiceError> {
    // These have no body, whatever length they name (RFC 9112, section 6.3).
    if *method == Method::Head || matches!(head.status(), 100..=199 | 204 | 304) {
        return Ok(None);
    }
    let values = |wanted: &'static str| {
        let headers = head.headers().iter();
        headers.filter(move |(name, _)| name.eq_ignore_ascii_case(wanted)).map(|(_, value)| value)
    };
    // Not left to `WinHTTP`, which refuses one header that is no number, but
    // not two that differ.
    let mut lengths = values("content-length").map(|length| length.parse::<u64>().ok());
    let length = lengths.next();
    if length == Some(None) || lengths.any(|other| Some(other) != length) {
        return Err(ServiceError::new(
            "the response's `Content-Length` is not one number, so nothing tells whether all of \
             it came; its server must send only one",
        ));
    }
    let length = length.flatten();
    if length.is_some() && values("transfer-encoding").next().is_some() {
        return Err(ServiceError::new(
            "the response has both a `Content-Length` and a `Transfer-Encoding` header, so nothing \
             tells whether all of it came; its server must send only one",
        ));
    }
    Ok(length)
}

/// Reads the body, of at most `limit` bytes and all of the `expected` ones; of
/// a proxy's answer that `WinHTTP` keeps the text of (`kept`), none may come.
fn read_body(
    exchange: &mut Exchange,
    limit: usize,
    expected: Option<u64>,
    kept: bool,
) -> Result<Vec<u8>, ServiceError> {
    const PART: u32 = 16 << 10;
    let mut body = Vec::new();
    let mut part = vec![0_u8; PART as usize];
    loop {
        // SAFETY: `part` is that long, and outlives the call, which is over
        // when `finish` returns.
        let started = unsafe {
            WinHttpReadData(
                exchange.request.handle.raw(),
                part.as_mut_ptr().cast(),
                PART,
                std::ptr::null_mut(),
            )
        };
        let read = part.get(..exchange.finish(started, "WinHttpReadData")?).unwrap_or_default();
        if read.is_empty() {
            let came = u64::try_from(body.len()).unwrap_or(u64::MAX);
            return match expected {
                Some(length) if came < length && !(kept && came == 0) => Err(ServiceError::new(
                    format!("the response stopped: {came} of its {length} bytes came"),
                )),
                _ => Ok(body),
            };
        }
        if body.len() + read.len() > limit {
            return Err(ServiceError::new(format!(
                "the response is larger than the request's limit of {limit} bytes"
            )));
        }
        body.extend_from_slice(read);
    }
}

/// One exchange's answer, before its body is read.
struct Answer {
    exchange: Exchange,
    status: u16,
    headers: Vec<(String, String)>,
}

/// Has no limit of `WinHTTP`'s own, some of which are shorter, end `request`
/// before `deadline`, which [`Exchange::finish`] keeps.
fn set_timeouts(request: &Handle, deadline: Instant) -> Result<(), ServiceError> {
    let left = deadline.saturating_duration_since(Instant::now()).as_millis();
    let left = i32::try_from(left).unwrap_or(i32::MAX).max(1);
    for option in [
        WINHTTP_OPTION_RESOLVE_TIMEOUT,
        WINHTTP_OPTION_CONNECT_TIMEOUT,
        WINHTTP_OPTION_SEND_TIMEOUT,
        WINHTTP_OPTION_RECEIVE_TIMEOUT,
        WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
    ] {
        set_option(request, option, left)?;
    }
    Ok(())
}

/// Makes one request ready to be sent. Whether its host is pinned is decided
/// here and nowhere else.
fn prepare(
    session: &Handle,
    pins: &CertificatePins,
    target: &Target,
    request: &HttpRequest,
    deadline: Instant,
) -> Result<Exchange, ServiceError> {
    let headers = request.headers();
    let pinned = match pins.lookup(&target.host) {
        HostPins::Pinned(_) if !target.secure => {
            let message = format!("{} is pinned; plain HTTP is refused", target.host);
            return Err(ServiceError::new(message));
        }
        HostPins::Pinned(keys) => Some(Pinned { host: target.host.clone(), keys }),
        HostPins::NotPinned => None,
        HostPins::NotPlain => {
            let message = format!("{:?} is not a plain host, and may be a pinned one", target.host);
            return Err(ServiceError::new(message));
        }
    };
    let host = wide(&target.host);
    // SAFETY: a live session and a nul-terminated host name.
    let connection = Handle::new(
        unsafe { WinHttpConnect(session.raw(), host.as_ptr(), target.port, 0) },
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
                connection.raw(),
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
    // following does not (it resends added headers to any host). And `WinHTTP`
    // answers no server and no proxy that asks for a sign-in: on loopback, and
    // by its documentation on the local intranet, it did so with the Windows
    // account, unasked, and where it could not send the body again the
    // application got an error in place of the 401. Nor does it keep cookies,
    // which are the application's: those of a redirecting answer went on to the
    // next server, at another port of the host too.
    let off = WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES;
    set_option(&handle, WINHTTP_OPTION_DISABLE_FEATURE, off)?;
    if target.secure {
        no_client_certificate(&handle)?;
        #[cfg(test)]
        key_tests::take_the_tests_certificate(&handle)?;
    }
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
            WinHttpAddRequestHeaders(
                handle.raw(),
                headers.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD,
            )
        } == 0
        {
            return Err(last_error("WinHttpAddRequestHeaders"));
        }
    }
    Exchange::open(handle, connection, deadline, pinned)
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
    answer(prepare(session, pins, target, request, deadline)?, request)
}

/// Sends `request`, which `exchange` was prepared for, and receives its
/// answer's status and headers.
fn answer(mut exchange: Exchange, request: &HttpRequest) -> Result<Answer, ServiceError> {
    let body = request.body_bytes();
    let length =
        u32::try_from(body.len()).map_err(|_| ServiceError::new("the body is too large"))?;
    exchange.send_head(length)?;
    // Should `WinHTTP` not have said that it was about to send. Where a proxy
    // refused to connect, it says so at the next call only (measured).
    if !exchange.request.cleared.load(Ordering::Acquire) {
        let seen = server_key(&exchange.request.handle).is_some();
        let why = if seen { "its key was not checked" } else { UNSEEN };
        return Err(ServiceError::new(format!("the host is pinned: {why}")));
    }
    if !body.is_empty() {
        // SAFETY: the body and its length; it outlives the call, which is
        // over when `finish` returns.
        let started = unsafe {
            WinHttpWriteData(
                exchange.request.handle.raw(),
                body.as_ptr().cast(),
                length,
                std::ptr::null_mut(),
            )
        };
        exchange.finish(started, "WinHttpWriteData")?;
    }
    // SAFETY: a live request whose body has been written.
    let started =
        unsafe { WinHttpReceiveResponse(exchange.request.handle.raw(), std::ptr::null_mut()) };
    exchange.finish(started, "WinHttpReceiveResponse")?;
    let status = query_status(&exchange.request.handle)?;
    let headers = query_headers(&exchange.request.handle);
    Ok(Answer { exchange, status, headers })
}

fn send(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
) -> Result<HttpResponse, ServiceError> {
    let deadline = request.deadline_from(Instant::now());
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
                WINHTTP_FLAG_ASYNC,
            )
        },
        "WinHttpOpen",
    )?;
    send_through(&session, pins, request, deadline)
}

/// [`send`], through a session that is open.
fn send_through(
    session: &Handle,
    pins: &CertificatePins,
    request: &HttpRequest,
    deadline: Instant,
) -> Result<HttpResponse, ServiceError> {
    let follow = request.redirect_policy() == Redirects::Follow;
    let mut request = request.clone();
    for _ in 0..=HttpRequest::MAX_REDIRECTS {
        let target = crack(request.url())?;
        let mut answer = exchange(session, pins, &target, &request, deadline)?;
        let head = HttpResponse::new(answer.status, answer.headers, Vec::new());
        // A proxy that lets no secure request through answers it itself:
        // `WinHTTP` hands over its status and headers, with the length of a
        // text it keeps. No server has shown a certificate then, as each does
        // that answers, also one that breaks off. (It makes an error of a
        // redirect from there, which is not the server's to follow.)
        let refused = target.secure && server_key(&answer.exchange.request.handle).is_none();
        let follow = follow && !refused;
        let next = if follow { next_hop(&request, pins, &target.host, &head) } else { None };
        let Some(next) = next else {
            let length = expected_length(request.method(), &head)?;
            let body = read_body(&mut answer.exchange, request.response_limit(), length, refused)?;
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
mod key_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY,
    };

    // A path or a query of 2,048 characters or more was refused.
    #[test]
    fn an_address_of_any_length_is_asked_for() {
        let (path, query) = ("p".repeat(6_000), "q".repeat(6_000));
        let (port, server) = serve(1, |_, _| EMPTY.to_vec());
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/{path}?{query}#top"));
        let outcome = send("test", &CertificatePins::new(), &request);
        let seen = finish(port, 1, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        let line = format!("GET /{path}?{query} HTTP/1.1\r\n");
        assert!(seen[0].starts_with(&line), "{:.60}", seen[0]);

        let cracked = |url: &str| {
            let target = crack(url).unwrap();
            (target.secure, target.host, target.port, target.path)
        };
        let of = |secure, host: &str, port, path: &str| (secure, host.into(), port, path.into());
        assert_eq!(cracked("https://a.example"), of(true, "a.example", 443, ""));
        assert_eq!(cracked("http://a.example:81?x=1"), of(false, "a.example", 81, "?x=1"));
        assert_eq!(cracked("http://me:key@a.example/b#c"), of(false, "a.example", 80, "/b"));
    }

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

    /// Whether `request` has its head and the body that announces.
    pub(super) fn whole(request: &[u8]) -> bool {
        let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            return false;
        };
        let length = String::from_utf8_lossy(&request[..head]).lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
        });
        request.len() - head - 4 >= length.unwrap_or(0_usize)
    }

    /// A server that answers `count` connections, the `n`th with
    /// `answer(port, n)`, and returns every request it read, its body too: a
    /// connection closed with bytes unread is reset, and the answer with it.
    /// A test that stops early connects the rest itself (`finish`).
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
                while !whole(&request) {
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

    /// The status, whether the header with the scheme is there, and the text.
    type Asked = (u16, bool, String);

    /// What the application gets, or the error's words, when `url` with `body`
    /// is answered with `status` and `scheme`, by the server or by a proxy;
    /// and the start of each request that one saw. `{port}` in `url` is its.
    fn asked_to_sign_in(
        status: u16,
        scheme: &'static str,
        url: &str,
        body: &str,
    ) -> (Result<Asked, String>, Vec<String>) {
        let header = if status == 407 { "Proxy-Authenticate" } else { "WWW-Authenticate" };
        let (port, server) = serve(3, move |_, _| {
            format!("HTTP/1.1 {status} Who\r\n{header}: {scheme}\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwhy?").into_bytes()
        });
        // The proxy is this session's alone, and the server itself.
        let (agent, proxy) = (wide("test"), wide(&format!("127.0.0.1:{port}")));
        let (kind, by) = if status == 407 {
            (WINHTTP_ACCESS_TYPE_NAMED_PROXY, proxy.as_ptr())
        } else {
            (WINHTTP_ACCESS_TYPE_NO_PROXY, std::ptr::null())
        };
        // SAFETY: nul-terminated agent and proxy, live for the call.
        let session = Handle::new(
            unsafe { WinHttpOpen(agent.as_ptr(), kind, by, std::ptr::null(), WINHTTP_FLAG_ASYNC) },
            "WinHttpOpen",
        )
        .unwrap();
        let url = url.replace("{port}", &port.to_string());
        let request =
            HttpRequest::new(rustnative_core::Method::Post, url).body(body.as_bytes().to_vec());
        let deadline = request.deadline_from(Instant::now());
        let outcome =
            send_through(&session, &CertificatePins::new(), &request, deadline).map(|answer| {
                let mut headers = answer.headers().iter();
                let named = headers.any(|(name, by)| name == header && by == scheme);
                (answer.status(), named, String::from_utf8_lossy(answer.body_bytes()).into_owned())
            });
        let seen = finish(port, 3, server);
        // Not printed whole: a sign-in would be in it.
        let signed = |request: &String| request.to_ascii_lowercase().contains("authorization");
        assert!(!seen.iter().any(signed), "{status} {scheme}, {body:?}: signed in unasked");
        let starts = seen
            .iter()
            .filter_map(|it| it.lines().next())
            .map(|line| line.replace(&port.to_string(), "PORT"));
        (outcome.map_err(|error| error.to_string()), starts.collect())
    }

    // Found by the trial for `win-pins-early`: `WinHTTP` answered Negotiate and
    // NTLM with the Windows account, unasked, and a request with a body failed
    // with `ERROR_WINHTTP_RESEND_REQUEST` in place of the 401.
    #[test]
    fn a_sign_in_that_is_asked_for_is_the_applications_to_answer() {
        for scheme in ["Negotiate", "NTLM", "Basic realm=\"x\""] {
            // The proxy is asked for 127.1, a form of 127.0.0.1 that `WinHTTP`
            // does not know for one: for that it asks no proxy.
            for (status, url, line) in [
                (401, "http://127.0.0.1:{port}/private", "POST /private HTTP/1.1"),
                (407, "http://127.1:{port}/private", "POST http://127.1:PORT/private HTTP/1.1"),
            ] {
                for body in ["", "a body"] {
                    let (outcome, seen) = asked_to_sign_in(status, scheme, url, body);
                    assert_eq!(
                        outcome,
                        Ok((status, true, "why?".to_owned())),
                        "{status} {scheme}, body {body:?}"
                    );
                    assert_eq!(seen, [line], "{status} {scheme}, body {body:?}");
                }
            }
        }
    }

    // The 407 is the answer to `WinHTTP`'s own CONNECT here. It keeps the text
    // that came with it to itself.
    #[test]
    fn a_proxys_sign_in_for_a_secure_request_is_the_applications_to_answer() {
        for scheme in ["Negotiate", "NTLM", "Basic realm=\"x\""] {
            for body in ["", "a body"] {
                let url = "https://private.example/private";
                let (outcome, seen) = asked_to_sign_in(407, scheme, url, body);
                assert_eq!(outcome, Ok((407, true, String::new())), "{scheme}, body {body:?}");
                assert_eq!(seen, ["CONNECT private.example:443 HTTP/1.1"], "{scheme}, {body:?}");
            }
        }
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
        use rustnative_conformance::services::{HTTP_REQUESTS as EXPECTED, http_answer};
        let (port, server) = serve(EXPECTED.len(), move |_, n| http_answer(EXPECTED[n]).to_vec());
        let outcome = rustnative_conformance::services::http(&Loopback { port });
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
        let seen = finish(port, EXPECTED.len(), server);
        let paths: Vec<_> = seen.iter().filter_map(|head| head.split(' ').nth(1)).collect();
        assert_eq!(paths, EXPECTED, "what the server was asked");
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

    // The hosts, second pass, 5: `WinHTTP` kept the cookie of a redirecting
    // answer and sent it on, to a server at another port too.
    #[test]
    fn a_cookie_a_redirect_sets_goes_nowhere() {
        for own in [None, Some("mine=1")] {
            let (other, foreign) = serve(1, |_, _| EMPTY.to_vec());
            let (port, home) = serve(2, move |_, n| {
                let to = if n == 0 {
                    "/same".to_owned()
                } else {
                    format!("http://127.0.0.1:{other}/foreign")
                };
                format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nSet-Cookie: session=secret; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
            });
            let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
            let request = match own {
                Some(cookie) => request.header("Cookie", cookie).unwrap(),
                None => request,
            };
            let outcome = send("test", &CertificatePins::new(), &request);
            let at_home = finish(port, 2, home);
            let abroad = finish(other, 1, foreign);
            assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
            let cookies = |seen: &[String]| {
                let lines = seen.iter().flat_map(|head| head.lines());
                let cookies = lines.filter_map(|line| line.split_once(": "));
                let cookies = cookies.filter(|(name, _)| name.eq_ignore_ascii_case("cookie"));
                cookies.map(|(_, value)| value.to_owned()).collect::<Vec<_>>()
            };
            assert_eq!((at_home.len(), abroad.len()), (2, 1), "each was asked");
            assert_eq!(cookies(&at_home), [own, own].into_iter().flatten().collect::<Vec<_>>());
            assert_eq!(cookies(&abroad), [""; 0], "another origin");
        }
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

    // L6-F5, L3-F36: the body's reads are each given the time that is left,
    // but a response's head is one call, and a receive timeout counts from
    // the last byte: a server that sends one in time each time keeps it.
    #[test]
    fn a_trickling_head_still_ends_at_the_deadline() {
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
            let head = format!(
                "HTTP/1.1 200 OK\r\nX-Slow: {}\r\nContent-Length: 0\r\n\r\n",
                "x".repeat(50)
            );
            for byte in head.as_bytes() {
                if stream.write_all(std::slice::from_ref(byte)).is_err() {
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
        assert!(took < std::time::Duration::from_secs(4), "{took:?}");
        drop(server);
    }

    // L3-F36: the same for a server that is slow to take the body, which is
    // one call too.
    #[test]
    fn a_server_that_takes_the_body_slowly_does_not_hold_the_request() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut buffer = [0_u8; 16 << 10];
            while stream.read(&mut buffer).is_ok_and(|read| read > 0) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        let request =
            HttpRequest::new(rustnative_core::Method::Post, format!("http://127.0.0.1:{port}/"))
                .body(vec![b'x'; 8 << 20])
                .timeout(std::time::Duration::from_millis(800));
        let started = Instant::now();
        let outcome = send("test", &CertificatePins::new(), &request);
        let took = started.elapsed();
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(took < std::time::Duration::from_millis(1500), "{took:?}");
        drop(server);
    }

    // ERR-1: what `WinHTTP` reports later lost its cause, unlike what a call
    // of it answers at once.
    #[test]
    fn a_request_that_the_system_fails_keeps_the_systems_error() {
        use std::error::Error as _;
        let (port, server) = serve(1, |_, _| Vec::new());
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let outcome = send("test", &CertificatePins::new(), &request);
        let _ = finish(port, 1, server);
        let error = outcome.unwrap_err();
        let cause = error.source().and_then(|cause| cause.downcast_ref::<std::io::Error>());
        assert!(cause.and_then(std::io::Error::raw_os_error).is_some(), "{error:?}");
    }

    // L3-F36: `Duration::MAX`, the plain way to ask for no limit, failed
    // every request.
    #[test]
    fn a_request_may_ask_for_no_time_limit() {
        let (port, server) = serve(1, |_, _| EMPTY.to_vec());
        let request =
            HttpRequest::get(format!("http://127.0.0.1:{port}/")).timeout(std::time::Duration::MAX);
        let outcome = send("test", &CertificatePins::new(), &request);
        let _ = finish(port, 1, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
    }

    /// What a request of `method` makes of `answer`, sent and then closed.
    fn answered(method: Method, answer: impl Into<String>) -> Result<Vec<u8>, String> {
        let answer = answer.into();
        let (port, server) = serve(1, move |_, _| answer.clone().into_bytes());
        let request = HttpRequest::new(method, format!("http://127.0.0.1:{port}/"));
        let outcome = send("test", &CertificatePins::new(), &request);
        let _ = finish(port, 1, server);
        outcome.map(|response| response.body_bytes().to_vec()).map_err(|error| error.to_string())
    }

    // Found with L6-F5: `WinHTTP` ends a body where its connection closes, and
    // five bytes of a hundred were a whole answer, with status 200.
    #[test]
    fn an_answer_that_breaks_off_is_an_error() {
        let short = answered(Method::Get, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello");
        assert_eq!(short, Err("the response stopped: 5 of its 100 bytes came".to_owned()));
        for chunks in [
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\na\r\nhello",
            // `WinHTTP` reports neither of these when a length is named too.
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 100\r\n\r\n5\r\nhello\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\na\r\nhello",
        ] {
            let error = answered(Method::Get, chunks).unwrap_err();
            // The owner of a server that names both has to know which two.
            let both = chunks.contains("Content-Length");
            for header in ["`Content-Length`", "`Transfer-Encoding`"] {
                assert_eq!(error.contains(header), both, "{chunks:?}: {error}");
            }
        }
    }

    /// What a secure request with a body gets through a proxy that answers it
    /// with `status` (and headers) and a text, and the first line of each of
    /// the requests, up to `count`, that the proxy heard.
    fn through_a_proxy(
        status: &'static str,
        count: usize,
    ) -> (Result<HttpResponse, ServiceError>, Vec<String>) {
        let (port, proxy) = serve(count, move |_, _| {
            format!("HTTP/1.1 {status}\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwhy?")
                .into_bytes()
        });
        // The proxy is this session's alone.
        let (agent, by) = (wide("test"), wide(&format!("127.0.0.1:{port}")));
        // SAFETY: nul-terminated agent and proxy, live for the call.
        let session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                by.as_ptr(),
                std::ptr::null(),
                WINHTTP_FLAG_ASYNC,
            )
        };
        let session = Handle::new(session, "WinHttpOpen").unwrap();
        let request =
            HttpRequest::new(Method::Post, "https://private.example/").body(b"x".to_vec());
        let deadline = request.deadline_from(Instant::now());
        let outcome = send_through(&session, &CertificatePins::new(), &request, deadline);
        let seen = finish(port, count, proxy);
        let first = |it: &String| it.lines().next().map(str::to_owned);
        (outcome, seen.iter().filter_map(first).collect())
    }

    // Found with the trial of the sign-ins: the application got "the response
    // stopped: 0 of its 4 bytes came" in place of the proxy's answer.
    #[test]
    fn a_proxys_refusal_of_a_secure_request_is_the_answer() {
        for (status, line) in [
            (403, "403 No\r\nX-Proxy: yes"),
            (407, "407 No\r\nX-Proxy: yes"),
            (502, "502 No\r\nX-Proxy: yes"),
        ] {
            let (outcome, seen) = through_a_proxy(line, 1);
            assert_eq!(seen, ["CONNECT private.example:443 HTTP/1.1"], "{status}");
            let answer = outcome.unwrap_or_else(|error| panic!("{status}: {error}"));
            assert_eq!((answer.status(), answer.body_bytes()), (status, &b""[..]));
            let headers = answer.headers();
            assert!(headers.iter().any(|(name, value)| name == "X-Proxy" && value == "yes"));
        }
    }

    // `WinHTTP` makes an error of it. Followed, it would send the request to
    // wherever whoever sits at the proxy names, as the server's own redirect.
    #[test]
    fn a_proxys_redirect_of_a_secure_request_is_not_followed() {
        let (outcome, seen) = through_a_proxy("307 Moved\r\nLocation: https://other.example/", 2);
        assert!(outcome.is_err(), "{outcome:?}");
        assert_eq!(seen, ["CONNECT private.example:443 HTTP/1.1"]);
    }

    // `WinHTTP` reads five bytes of each of the first two.
    #[test]
    fn an_answer_whose_lengths_disagree_is_an_error() {
        for (first, second) in [("5", "100"), ("100", "5")] {
            let error = answered_with_lengths(&[first, second]).unwrap_err();
            assert!(error.contains("`Content-Length` is not one number"), "{error}");
        }
        for odd in ["5, 100", "5, 5", "abc", "-5", "", "99999999999999999999999"] {
            assert!(answered_with_lengths(&[odd]).is_err(), "{odd:?}");
            assert!(answered_with_lengths(&["5", odd]).is_err(), "5 and {odd:?}");
        }
        assert_eq!(answered_with_lengths(&["5", "5"]), Ok(b"hello".to_vec()));
    }

    /// What a request makes of `hello` under a `Content-Length` header for
    /// each of `lengths`.
    fn answered_with_lengths(lengths: &[&str]) -> Result<Vec<u8>, String> {
        let lengths: String =
            lengths.iter().flat_map(|length| ["Content-Length: ", *length, "\r\n"]).collect();
        answered(Method::Get, format!("HTTP/1.1 200 OK\r\n{lengths}\r\nhello"))
    }

    #[test]
    fn an_answer_is_whole_where_its_length_says_nothing_of_a_body() {
        let hello = Ok(b"hello".to_vec());
        for whole in [
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        ] {
            assert_eq!(answered(Method::Get, whole), hello, "{whole:?}");
        }
        for (method, empty) in [
            (Method::Head, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n"),
            (Method::Get, "HTTP/1.1 204 No Content\r\nContent-Length: 100\r\n\r\n"),
            (Method::Get, "HTTP/1.1 304 Not Modified\r\nContent-Length: 100\r\n\r\n"),
        ] {
            assert_eq!(answered(method, empty), Ok(Vec::new()), "{empty:?}");
        }
    }

    #[test]
    fn a_pinned_host_is_refused_over_plain_http() {
        let pins = CertificatePins::new().pin("example.com", [0; 32], [1; 32]).unwrap();
        let outcome = send("test", &pins, &HttpRequest::get("http://example.com/"));
        assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
    }
}
