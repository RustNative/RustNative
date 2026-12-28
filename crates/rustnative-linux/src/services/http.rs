//! `SoupHttp`: the framework's [`HttpService`] on Linux, over libsoup 3 —
//! GNOME's HTTP stack, with the system's trust store and TLS through
//! glib-networking and the desktop's proxy settings through GIO — with
//! certificate pinning as declared policy (`PLAN.md` Milestone 47, `C34`).
//!
//! Every request runs on one HTTP thread that owns the libsoup session and
//! its main context, so connections are reused across requests. For a host
//! with pins ([`CertificatePins`]) the request goes out on a connection of
//! its own: when its TLS handshake completes, the key of the server's
//! certificate is checked against the pins, and a mismatch cancels the
//! request before a byte of it is written. An answer that came over a
//! connection without a pinned key, as a proxy's own does, is refused too.
//! Redirects are not followed for a pinned host, so a redirect cannot lead
//! the request somewhere the pins do not cover. Every hop's host is looked up
//! in the pins, as libsoup is given it, and a client with pins connects to no
//! host it cannot look up ([`HostPins::NotPlain`]).
//!
//! The request's limits (`L3-F36`) are enforced here: its time limit is a
//! timer on the HTTP thread that cancels the request; the body is read in
//! chunks, a body past the response limit fails the request, and so does one
//! that breaks off ([`expected_length`]); and
//! redirects are followed here, not by libsoup, as
//! [`HttpRequest::redirected`] says on every backend (`L3-F35`): at most
//! `MAX_REDIRECTS`, never from `https` to `http`, and without credential
//! headers to another origin. The time limit is one for the whole chain.
//! A caller that drops the request's future cancels it.
//! Headers arrive checked by [`HttpRequest::header`] (`L6-F5`).

use std::sync::{Arc, OnceLock};

use gio::prelude::*;
use glib::translate::IntoGlib as _;
use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, Method, ServiceError,
    subject_public_key_info,
};
use soup::prelude::*;

/// The SHA-256 digest of `bytes`, by GLib.
fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    let mut checksum = glib::Checksum::new(glib::ChecksumType::Sha256)?;
    checksum.update(bytes);
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(checksum.digest().get(..32)?);
    Some(digest)
}

/// The framework's HTTP service over libsoup.
#[derive(Debug, Clone)]
pub struct SoupHttp {
    pins: Arc<CertificatePins>,
    agent: String,
}

impl SoupHttp {
    /// A service with no pins.
    #[must_use]
    pub fn new() -> Self {
        Self { pins: Arc::new(CertificatePins::new()), agent: "RustNative".to_owned() }
    }

    /// The service, refusing a pinned host whose certificate is for none of
    /// its keys.
    #[must_use]
    pub fn with_pins(mut self, pins: CertificatePins) -> Self {
        self.pins = Arc::new(pins);
        self
    }
}

impl Default for SoupHttp {
    fn default() -> Self {
        Self::new()
    }
}

/// The HTTP thread's main context, started on first use (`None` if the
/// thread could not be started).
fn worker() -> Option<&'static glib::MainContext> {
    static WORKER: OnceLock<Option<glib::MainContext>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (ready, started) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("rustnative-http".into())
                .spawn(move || {
                    let context = glib::MainContext::new();
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "only fails if another thread owns the new context, which no other thread has seen"
                    )]
                    let _ = context.with_thread_default(|| {
                        let main = glib::MainLoop::new(Some(&context), false);
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the receiver may have hung up, and then no one is waiting for the answer"
                        )]
                        let _ = ready.send(context.clone());
                        main.run();
                    });
                })
                .ok()?;
            started.recv().ok()
        })
        .as_ref()
}

thread_local! {
    /// The HTTP thread's session.
    static SESSION: soup::Session = soup::Session::new();
}

#[async_trait::async_trait]
impl HttpService for SoupHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let pins = Arc::clone(&self.pins);
        let agent = self.agent.clone();
        let (reply, answer) = tokio::sync::oneshot::channel();
        let worker =
            worker().ok_or_else(|| ServiceError::new("the HTTP thread could not start"))?;
        worker.invoke(crate::gtk::callbacks::callback!(
            @unbound "http invoke",
            None,
            || (),
            move || {
                glib::MainContext::ref_thread_default().spawn_local(async move {
                    super::answer(reply, send(&agent, &pins, &request)).await;
                });
            }
        ));
        answer.await.map_err(|_| ServiceError::new("the HTTP thread stopped"))?
    }
}

/// How a request ends early: the first reason given is its error, and
/// whatever libsoup is doing for it is cancelled.
#[derive(Clone, Default)]
struct Refusal {
    cancellable: gio::Cancellable,
    reason: Arc<std::sync::Mutex<Option<String>>>,
}

impl Refusal {
    fn refuse(&self, reason: String) {
        self.reason.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert(reason);
        self.cancellable.cancel();
    }

    /// Refuses for a check of `host`'s certificate that failed to run; what
    /// the handler of the signal it runs in answers.
    fn unchecked(&self, host: &str) -> Option<glib::Value> {
        self.refuse(format!("{host}'s certificate could not be checked"));
        None
    }

    fn reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// A request under way; dropped, with its future or at its end, it stops the
/// clock and whatever is still running for it.
struct Running {
    refusal: Refusal,
    timer: glib::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.timer.abort();
        self.refusal.cancellable.cancel();
    }
}

/// `url`, and its host.
fn parse(url: &str) -> Result<(glib::Uri, String), ServiceError> {
    let uri = glib::Uri::parse(url, glib::UriFlags::ENCODED).map_err(|error| {
        ServiceError::new(format!("the request's address is not a URL: {error}"))
    })?;
    let host = uri.host().map(|host| host.to_string()).unwrap_or_default();
    Ok((uri, host))
}

async fn send(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
) -> Result<HttpResponse, ServiceError> {
    let refusal = Refusal::default();
    // GLib counts milliseconds in 32 bits, and the binding cuts off the rest:
    // a limit past them would be a short one, or none at all (`L3-F36`).
    let longest = std::time::Duration::from_millis(u32::MAX.into());
    let (clock, limit) = (refusal.clone(), request.time_limit().min(longest));
    let timer = glib::MainContext::ref_thread_default().spawn_local(async move {
        glib::timeout_future(limit).await;
        clock.refuse("the request timed out".to_owned());
    });
    let _running = Running { refusal: refusal.clone(), timer };
    let outcome = follow(agent, pins, request, &refusal).await;
    match refusal.reason() {
        Some(reason) => Err(ServiceError::new(reason)),
        None => outcome,
    }
}

/// Sends `request`, and the requests its answers redirect it to.
async fn follow(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
    refusal: &Refusal,
) -> Result<HttpResponse, ServiceError> {
    // The caller's policy, read once: core marks the request a redirect
    // leads to `Redirects::Stop`.
    let follow = request.redirect_policy() == Redirects::Follow;
    let mut request = request.clone();
    for _ in 0..=HttpRequest::MAX_REDIRECTS {
        let (head, message, stream) = exchange(agent, pins, &request, refusal).await?;
        let next = if follow { next_hop(pins, &request, &head)? } else { None };
        if let Some(next) = next {
            request = next;
        } else {
            let expected = expected_length(request.method(), &head)?;
            let body = read_body(&stream, request.response_limit(), refusal).await?;
            let came = came(&message, &head, &body);
            if let Some(length) = expected.filter(|length| came < *length) {
                return Err(ServiceError::new(format!(
                    "the response stopped: {came} of its {length} bytes came"
                )));
            }
            return Ok(HttpResponse::new(head.status(), head.headers().to_vec(), body));
        }
    }
    Err(ServiceError::new(format!("more than {} redirects", HttpRequest::MAX_REDIRECTS)))
}

/// How many bytes the server sends as the body of `head`, the answer to a
/// request of `method`, if it says so. libsoup reports a body that breaks off,
/// also one in chunks, but not one with a `Content-Length` once the server
/// said `Connection: close`: the end of the connection is the end of the body
/// to it then.
///
/// # Errors
///
/// The answer names a length that is no number, or two that differ, of which
/// libsoup takes the last. Nothing would tell a part from the whole, and
/// RFC 9112 (section 6.3) has that handled as an error.
fn expected_length(method: &Method, head: &HttpResponse) -> Result<Option<u64>, ServiceError> {
    // These have no body, whatever length they name (RFC 9112, section 6.3).
    if *method == Method::Head || matches!(head.status(), 100..=199 | 204 | 304) {
        return Ok(None);
    }
    let mut lengths = values(head, "content-length").map(|length| length.parse::<u64>().ok());
    let length = lengths.next();
    if length == Some(None) || lengths.any(|other| Some(other) != length) {
        return Err(ServiceError::new(
            "the response's `Content-Length` is not one number, so nothing tells whether all of \
             it came; its server must send only one",
        ));
    }
    // Chunks say themselves where they end, and the length then says nothing.
    let chunked = values(head, "transfer-encoding").next().is_some();
    Ok(length.flatten().filter(|_| !chunked))
}

/// How many bytes of the body the server sent: libsoup may have decompressed
/// what it handed over as `body`.
fn came(message: &soup::Message, head: &HttpResponse, body: &[u8]) -> u64 {
    let read = u64::try_from(body.len()).unwrap_or(u64::MAX);
    // (Its count holds the answer's head too after a `100 Continue`.)
    let encoded = values(head, "content-encoding").next().is_some();
    let received = message.metrics().filter(|_| encoded);
    received.map_or(read, |mut metrics| metrics.response_body_bytes_received())
}

/// The values of `head`'s headers called `wanted`, in lower case.
fn values<'a>(head: &'a HttpResponse, wanted: &'static str) -> impl Iterator<Item = &'a str> {
    let headers = head.headers().iter();
    headers
        .filter(move |(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

/// The request that follows `head`, the answer to `request`, if it is a
/// redirect to follow. A pinned host's is not, wherever in the chain it is: a
/// redirect cannot lead the request somewhere the pins do not cover.
fn next_hop(
    pins: &CertificatePins,
    request: &HttpRequest,
    head: &HttpResponse,
) -> Result<Option<HttpRequest>, ServiceError> {
    if pins.lookup(&parse(request.url())?.1) != HostPins::NotPinned {
        return Ok(None);
    }
    // The core decides what a redirect may lead to (`L3-F35`).
    request.redirected(head).transpose()
}

/// Has the TLS handshake of `message` refuse the request unless the server's
/// certificate, by its key's digest, is one of `digests`. Runs on the HTTP
/// thread as the handshake completes, before the request is written. A check
/// that failed to run is a refusal too: nothing is sent unchecked.
fn check_pins(
    message: &soup::Message,
    host: String,
    digests: Vec<[u8; 32]>,
    refusal: Refusal,
    digest_of: impl Fn(gio::IOStream) -> Option<[u8; 32]> + 'static,
) {
    // Connected by name: the binding's typed handler assumes a stream with
    // every event, and libsoup passes none while resolving.
    message.connect_local(
        "network-event",
        false,
        crate::gtk::callbacks::callback!(
            "http network event",
            None,
            || refusal.unchecked(&host),
            move |values| {
                let event =
                    values.get(1).and_then(|value| value.get::<gio::SocketClientEvent>().ok());
                if event != Some(gio::SocketClientEvent::TlsHandshaked) {
                    return None;
                }
                let digest = values
                    .get(2)
                    .and_then(|value| value.get::<Option<gio::IOStream>>().ok())
                    .flatten()
                    .and_then(&digest_of);
                if !digest.is_some_and(|digest| digests.contains(&digest)) {
                    refusal.refuse(format!("{host}'s certificate matches none of its pins"));
                }
                None
            }
        ),
    );
}

/// The digest of the key the other end of `connection` presented.
fn presented(connection: gio::IOStream) -> Option<[u8; 32]> {
    key_of(&connection.downcast::<gio::TlsConnection>().ok()?.peer_certificate()?)
}

fn key_of(certificate: &gio::TlsCertificate) -> Option<[u8; 32]> {
    key_digest(&certificate.property::<Option<glib::ByteArray>>("certificate")?)
}

/// What a pin names of the certificate whose DER this is (CRY-5).
fn key_digest(certificate: &[u8]) -> Option<[u8; 32]> {
    sha256(subject_public_key_info(certificate).ok()?)
}

/// Sends `request` once and returns its answer's head, libsoup's message, and
/// the stream the body is read from.
async fn exchange(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
    refusal: &Refusal,
) -> Result<(HttpResponse, soup::Message, gio::InputStream), ServiceError> {
    let (uri, host) = parse(request.url())?;
    let digests = match pins.lookup(&host) {
        HostPins::Pinned(_) if uri.scheme() != "https" => {
            return Err(ServiceError::new(format!(
                "{host} is pinned, and cannot be reached over plain HTTP"
            )));
        }
        HostPins::Pinned(digests) => Some(digests),
        HostPins::NotPinned => None,
        HostPins::NotPlain => {
            return Err(ServiceError::new(format!(
                "{host:?} is not a plain host, and may be a pinned one"
            )));
        }
    };
    let message = soup::Message::from_uri(request.method().as_str(), &uri);
    message.add_flags(soup::MessageFlags::COLLECT_METRICS);
    let headers = message
        .request_headers()
        .ok_or_else(|| ServiceError::new("libsoup made a message without headers"))?;
    headers.replace("User-Agent", agent);
    for (name, value) in request.headers() {
        // The request's own takes the place of the client's: a server that
        // reads one agent reads the first.
        if name.eq_ignore_ascii_case("User-Agent") {
            headers.replace(name, value);
        } else {
            headers.append(name, value);
        }
    }
    if !request.body_bytes().is_empty()
        || matches!(request.method().as_str(), "POST" | "PUT" | "PATCH")
    {
        message.set_request_body_from_bytes(None, Some(&glib::Bytes::from(request.body_bytes())));
    }
    message.add_flags(soup::MessageFlags::NO_REDIRECT);
    if let Some(digests) = &digests {
        message.add_flags(soup::MessageFlags::NEW_CONNECTION);
        check_pins(&message, host.clone(), digests.clone(), refusal.clone(), presented);
    }
    let (done, result) = tokio::sync::oneshot::channel();
    SESSION.with(soup::Session::clone).send_async(
        &message,
        glib::Priority::DEFAULT,
        Some(&refusal.cancellable),
        crate::gtk::callbacks::callback!("http send", None, || (), move |outcome| {
            // Refused only when the request was dropped meanwhile.
            drop(done.send(outcome));
        }),
    );
    let stream = result.await.map_err(|_| dropped())?.map_err(|error| {
        ServiceError::new(format!("the request to {host} failed: {error}")).with_source(error)
    })?;
    // Nothing is refused above where no handshake was seen: a proxy that
    // does not let the request through answers it itself (F-42). So the
    // connection the answer came over is asked for its key.
    if let Some(digests) = digests {
        let key = message.tls_peer_certificate().as_ref().and_then(key_of);
        if !key.is_some_and(|key| digests.contains(&key)) {
            return Err(ServiceError::new(format!(
                "an answer for {host} came over a connection that showed none of its pinned keys"
            )));
        }
    }
    let mut headers = Vec::new();
    if let Some(received) = message.response_headers() {
        received.foreach(|name, value| headers.push((name.to_owned(), value.to_owned())));
    }
    let status = u16::try_from(message.status().into_glib()).unwrap_or(0);
    Ok((HttpResponse::new(status, headers, Vec::new()), message, stream))
}

fn dropped() -> ServiceError {
    ServiceError::new("libsoup dropped the request")
}

/// Reads a body of at most `limit` bytes; a longer one refuses the request.
async fn read_body(
    stream: &gio::InputStream,
    limit: usize,
    refusal: &Refusal,
) -> Result<Vec<u8>, ServiceError> {
    let mut body = Vec::new();
    loop {
        let (done, result) = tokio::sync::oneshot::channel();
        stream.read_bytes_async(
            64 * 1024,
            glib::Priority::DEFAULT,
            Some(&refusal.cancellable),
            crate::gtk::callbacks::callback!("http read", None, || (), move |outcome| {
                // As above.
                drop(done.send(outcome));
            }),
        );
        let chunk = result.await.map_err(|_| dropped())?.map_err(|error| {
            ServiceError::new(format!("the response stopped: {error}")).with_source(error)
        })?;
        if chunk.is_empty() {
            return Ok(body);
        }
        if body.len() + chunk.len() > limit {
            refusal.refuse(format!(
                "the response is larger than the request's limit of {limit} bytes"
            ));
            return Ok(body);
        }
        body.extend_from_slice(&chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(future)
    }

    #[test]
    fn a_request_whose_url_is_none_does_not_quote_it() {
        let refused = parse("https://a:port/?token=zq-1").expect_err("no such port");
        assert!(!format!("{refused} {refused:?}").contains("zq-1"), "{refused}");
    }

    #[test]
    fn sha256_matches_the_standard_vector() {
        let digest = sha256(b"abc").expect("GLib computes SHA-256");
        assert_eq!(digest[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(digest[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    #[test]
    fn a_request_round_trips_through_a_local_server() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().map_or(0, |address| address.port());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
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
            let _ = stream.write_all(b"HTTP/1.1 201 Created\r\nX-Test: yes\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            String::from_utf8_lossy(&request).into_owned()
        });
        let request = HttpRequest::new(
            rustnative_core::Method::Post,
            format!("http://127.0.0.1:{port}/echo"),
        )
        .header("X-Client", "rustnative")
        .unwrap()
        .body(b"hello".to_vec());
        let response = run(SoupHttp::new().execute(request)).expect("a response");
        assert_eq!(response.status(), 201);
        assert_eq!(response.body_bytes(), b"ok");
        assert!(response.headers().iter().any(|(name, value)| name == "X-Test" && value == "yes"));
        let seen = server.join().unwrap_or_default();
        assert!(seen.starts_with("POST /echo") && seen.contains("X-Client: rustnative"), "{seen}");
    }

    /// A server answering `count` connections with `answer(port)`, which
    /// returns how many requests it read once `count` have connected.
    fn serve(
        count: usize,
        answer: impl Fn(u16) -> Vec<u8> + Send + 'static,
    ) -> (u16, std::thread::JoinHandle<usize>) {
        serve_heard(count, move |port, _| answer(port))
    }

    /// [`serve`], whose `answer` also gets the request's head.
    fn serve_heard(
        count: usize,
        answer: impl Fn(u16, &str) -> Vec<u8> + Send + 'static,
    ) -> (u16, std::thread::JoinHandle<usize>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().map_or(0, |address| address.port());
        let server = std::thread::spawn(move || {
            let mut seen = 0;
            for _ in 0..count {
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
                    seen += 1;
                }
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
                )]
                let _ = stream.write_all(&answer(port, &String::from_utf8_lossy(&request)));
            }
            seen
        });
        (port, server)
    }

    fn finish(port: u16, count: usize, server: std::thread::JoinHandle<usize>) -> usize {
        for _ in 0..count {
            drop(std::net::TcpStream::connect(("127.0.0.1", port)));
        }
        server.join().unwrap_or_default()
    }

    /// The conformance suite's host: the real client, and a server of the
    /// test's own on loopback.
    struct Loopback {
        port: u16,
    }

    impl rustnative_conformance::services::ServiceHost for Loopback {
        fn services(&self) -> rustnative_core::Services {
            rustnative_core::Services::default().with_http(Arc::new(SoupHttp::new()))
        }

        fn block_on<F: Future>(&self, future: F) -> F::Output {
            run(future)
        }

        fn http_origin(&self) -> Option<String> {
            Some(format!("http://127.0.0.1:{}", self.port))
        }
    }

    // L3-F35: the suite every host runs, against the real client.
    #[test]
    fn the_client_keeps_the_conformance_suites_http_promises() {
        use rustnative_conformance::services::{HTTP_REQUESTS as EXPECTED, http_answer};
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (port, server) = serve(EXPECTED.len(), move |_| {
            let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            http_answer(EXPECTED[n]).to_vec()
        });
        let outcome = rustnative_conformance::services::http(&Loopback { port });
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
        assert_eq!(finish(port, 0, server), EXPECTED.len(), "requests sent");
    }

    /// `hello`, compressed.
    const GZIP: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff\xcb\x48\xcd\xc9\xc9\x07\x00\x86\xa6\x10\x36\x05\x00\x00\x00";

    /// What a request of `method` makes of an answer of these header lines and
    /// this body, whose server closes the connection after it, and `says` so.
    fn answered(
        method: Method,
        says: bool,
        (status, headers, body): (&str, &str, &[u8]),
    ) -> Result<Vec<u8>, String> {
        let close = if says { "Connection: close\r\n" } else { "" };
        let mut answer = format!("HTTP/1.1 {status}\r\n{close}{headers}\r\n").into_bytes();
        answer.extend_from_slice(body);
        let (port, server) = serve(1, move |_| answer.clone());
        let request = HttpRequest::new(method, format!("http://127.0.0.1:{port}/"));
        let outcome = run(SoupHttp::new().execute(request));
        finish(port, 0, server);
        outcome.map(|response| response.body_bytes().to_vec()).map_err(|error| error.to_string())
    }

    // Found by the conformance suite: five bytes of a hundred were a whole
    // answer, with status 200, where the server closes the connection.
    #[test]
    fn an_answer_that_breaks_off_is_an_error() {
        let zipped = "Content-Encoding: gzip\r\nContent-Length: 25\r\n";
        for says in [true, false] {
            for (headers, body) in [
                ("Content-Length: 100\r\n", &b"hello"[..]),
                ("Content-Length: 100\r\n", b""),
                ("Transfer-Encoding: chunked\r\n", b"5\r\nhello\r\n"),
                ("Transfer-Encoding: chunked\r\n", b"a\r\nhello"),
                ("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n", b"5\r\nhello\r\n"),
                (zipped, &GZIP[..21]),
            ] {
                let made = answered(Method::Get, says, ("200 OK", headers, body));
                assert!(made.is_err(), "{headers:?} {body:?}, says so: {says}: {made:?}");
            }
        }
        let short = answered(Method::Get, true, ("200 OK", "Content-Length: 100\r\n", b"hello"));
        assert_eq!(short, Err("the response stopped: 5 of its 100 bytes came".to_owned()));
    }

    // libsoup reads five bytes of the second, and none under `-5`.
    #[test]
    fn an_answer_whose_lengths_disagree_is_an_error() {
        let answered = |lengths: &[&str]| {
            let named = |length: &&str| format!("Content-Length: {length}\r\n");
            let headers: String = lengths.iter().map(named).collect();
            answered(Method::Get, true, ("200 OK", &headers, b"hello"))
        };
        for lengths in [&["5", "100"][..], &["100", "5"], &["-5"], &["5", "abc"], &["5, 100"]] {
            assert!(answered(lengths).is_err(), "{lengths:?}");
        }
        assert_eq!(answered(&["5", "5"]), Ok(b"hello".to_vec()));
    }

    #[test]
    fn an_answer_is_whole_where_its_length_says_nothing_of_a_body() {
        for says in [true, false] {
            for (headers, body) in [
                ("Content-Length: 5\r\n", &b"hello"[..]),
                ("", b"hello"),
                ("Transfer-Encoding: chunked\r\n", b"5\r\nhello\r\n0\r\n\r\n"),
                // The chunks are what counts.
                (
                    "Transfer-Encoding: chunked\r\nContent-Length: 100\r\n",
                    b"5\r\nhello\r\n0\r\n\r\n",
                ),
                // The length is of what was sent, not of what is handed over.
                ("Content-Encoding: gzip\r\nContent-Length: 25\r\n", GZIP),
            ] {
                let made = answered(Method::Get, says, ("200 OK", headers, body));
                assert_eq!(made, Ok(b"hello".to_vec()), "{headers:?}, says so: {says}");
            }
            for (method, status) in [
                (Method::Head, "200 OK"),
                (Method::Get, "204 No Content"),
                (Method::Get, "304 Not Modified"),
            ] {
                let made = answered(method, says, (status, "Content-Length: 100\r\n", b""));
                assert_eq!(made, Ok(Vec::new()), "{status}, says so: {says}");
            }
        }
    }

    #[test]
    fn a_requests_own_user_agent_goes_out_alone() {
        let heads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = Arc::clone(&heads);
        let (port, server) = serve_heard(2, move |_, head| {
            heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(head.to_owned());
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        });
        let request =
            || HttpRequest::new(rustnative_core::Method::Get, format!("http://127.0.0.1:{port}/"));
        let own = request().header("user-agent", "Notes/2").expect("a header");
        for request in [request(), own] {
            let outcome = run(SoupHttp::new().execute(request));
            assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        }
        finish(port, 0, server);
        let heads = heads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let agents = |head: &str| -> Vec<String> {
            head.lines()
                .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
                .map(|line| line.split_once(':').map_or("", |(_, value)| value).trim().to_owned())
                .collect()
        };
        assert_eq!(agents(&heads[0]), ["RustNative"], "the client's");
        assert_eq!(agents(&heads[1]), ["Notes/2"], "the request's own, once");
    }

    // L3-F35: as core says, and as the Windows backend does.
    #[test]
    fn a_post_turned_get_by_a_redirect_carries_no_body_headers() {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let heads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = Arc::clone(&heads);
        let (port, server) = serve_heard(2, move |port, head| {
            heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(head.to_owned());
            if next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                format!("HTTP/1.1 303 See Other\r\nLocation: http://127.0.0.1:{port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        });
        let request = HttpRequest::new(
            rustnative_core::Method::Post,
            format!("http://127.0.0.1:{port}/form"),
        )
        .header("Content-Type", "application/json")
        .expect("a header")
        .body(b"{}".to_vec());
        let outcome = run(SoupHttp::new().execute(request));
        finish(port, 0, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        let heads = heads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(heads.len() == 2 && heads[1].starts_with("GET /done"), "{heads:?}");
        assert!(!heads[1].to_ascii_lowercase().contains("content-type"), "{heads:?}");
    }

    #[test]
    fn a_request_nobody_waits_for_is_cancelled() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().map_or(0, |address| address.port());
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let service = SoupHttp::new();
        let mut waiting = service.execute(request);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        let (mut stream, _) = listener.accept().expect("a connection");
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).expect("a timeout");
        let mut buffer = [0_u8; 1024];
        assert!(stream.read(&mut buffer).expect("a request") > 0);
        drop(waiting);
        // The rest of the request, if any, and then the end.
        while stream.read(&mut buffer).expect("the client hung up in time") > 0 {}
    }

    #[test]
    fn redirects_stop_at_the_limit() {
        // L3-F36
        let (port, server) = serve(8, |port| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let outcome =
            run(SoupHttp::new().execute(HttpRequest::get(format!("http://127.0.0.1:{port}/"))));
        let seen = finish(port, 8, server);
        assert!(seen <= 6 && outcome.is_err(), "{seen} requests: {outcome:?}");
    }

    #[test]
    fn credentials_do_not_follow_a_redirect_to_another_host() {
        // L3-F36 (review I1)
        use std::io::{Read, Write};
        let foreign = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let other = foreign.local_addr().map_or(0, |address| address.port());
        let abroad = std::thread::spawn(move || {
            let Ok((mut stream, _)) = foreign.accept() else { return String::new() };
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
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
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            String::from_utf8_lossy(&request).into_owned()
        });
        let (port, home) = serve(1, move |_| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{other}/foreign\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .header("Authorization", "Bearer secret")
            .and_then(|request| request.header("Cookie", "session=secret"))
            .and_then(|request| request.header("X-Kept", "yes"))
            .expect("headers");
        let outcome = run(SoupHttp::new().execute(request));
        let _ = finish(port, 1, home);
        let seen = abroad.join().unwrap_or_default();
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200), "{seen}");
        assert!(
            seen.contains("/foreign") && seen.to_ascii_lowercase().contains("x-kept: yes"),
            "{seen}"
        );
        assert!(!seen.contains("secret"), "{seen}");
    }

    #[test]
    fn a_response_past_the_limit_fails() {
        // L3-F36
        let (port, server) = serve(1, |_| {
            let mut answer =
                b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
            answer.extend(std::iter::repeat_n(b'x', 4096));
            answer
        });
        let request =
            HttpRequest::get(format!("http://127.0.0.1:{port}/")).max_response_bytes(1000);
        let outcome = run(SoupHttp::new().execute(request));
        let _ = finish(port, 1, server);
        assert!(outcome.is_err_and(|error| error.to_string().contains("limit")));
    }

    // L3-F36: 2^32 milliseconds, some 50 days, were none for GLib.
    #[test]
    fn a_time_limit_longer_than_glib_counts_is_not_a_short_one() {
        for limit in [std::time::Duration::from_millis(1 << 32), std::time::Duration::MAX] {
            let (port, server) = serve(1, |_| {
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            });
            let request = HttpRequest::get(format!("http://127.0.0.1:{port}/")).timeout(limit);
            let outcome = run(SoupHttp::new().execute(request));
            let _ = finish(port, 1, server);
            assert_eq!(outcome.map(|response| response.status()).ok(), Some(200), "{limit:?}");
        }
    }

    #[test]
    fn a_silent_server_times_out() {
        // L3-F36
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().map_or(0, |address| address.port());
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
            .timeout(std::time::Duration::from_millis(500));
        let started = std::time::Instant::now();
        let outcome = run(SoupHttp::new().execute(request));
        assert!(outcome.is_err_and(|error| error.to_string().contains("timed out")));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        drop(listener);
    }

    /// Whether this machine reaches `host` at all, in ten seconds an address.
    fn reach(host: &str) -> std::io::Result<()> {
        use std::net::{TcpStream, ToSocketAddrs as _};
        let mut outcome = Err(std::io::Error::other("it has no address"));
        for address in host.to_socket_addrs()? {
            outcome = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(10));
            if outcome.is_ok() {
                break;
            }
        }
        outcome.map(drop)
    }

    #[test]
    fn a_pinned_host_is_refused_over_plain_http_and_on_a_mismatch() {
        let pins = CertificatePins::new().pin("example.com", [0; 32], [1; 32]).expect("a host");
        let http = SoupHttp::new().with_pins(pins);
        let outcome = run(http.execute(HttpRequest::get("http://example.com/")));
        assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
        // Over TLS the real certificate matches no pin: refused, if this
        // machine can reach the host at all.
        if let Err(error) = reach("example.com:443") {
            crate::skip::say(&format!("example.com is out of reach, so not over TLS: {error}"));
            return;
        }
        match run(http.execute(HttpRequest::get("https://example.com/"))) {
            Err(error) => assert!(error.to_string().contains("none of its pins"), "{error}"),
            Ok(response) => panic!("a mismatched pin was accepted: {}", response.status()),
        }
    }

    // L6-F33: a pin named the certificate, which every renewal changes.
    #[test]
    fn a_pin_names_the_key_of_a_certificate() {
        rustnative_conformance::certificates::key_pins(key_digest);
    }

    /// A key of this test's own, made from `number`.
    fn key(number: u8) -> p256::ecdsa::SigningKey {
        p256::ecdsa::SigningKey::from_slice(&[number; 32]).expect("a key")
    }

    /// What pins `key`.
    fn pin(key: &p256::ecdsa::SigningKey) -> [u8; 32] {
        use p256::pkcs8::EncodePublicKey as _;
        let info =
            p256::PublicKey::from(key.verifying_key()).to_public_key_der().expect("a public key");
        sha256(info.as_bytes()).expect("GLib computes SHA-256")
    }

    /// A certificate for `localhost` and `key`, in PEM, with the key after it.
    fn pem(serial: u8, key: &p256::ecdsa::SigningKey) -> String {
        use p256::ecdsa::signature::Signer as _;
        use p256::pkcs8::{EncodePrivateKey as _, EncodePublicKey as _, LineEnding};
        let info =
            p256::PublicKey::from(key.verifying_key()).to_public_key_der().expect("a public key");
        let certificate = rustnative_conformance::certificates::certificate(
            "localhost",
            serial,
            info.as_bytes(),
            |signed| {
                let signature: p256::ecdsa::Signature = key.sign(signed);
                signature.to_der().as_bytes().to_vec()
            },
        );
        let private =
            p256::SecretKey::from(key).to_pkcs8_pem(LineEnding::LF).expect("a private key");
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n{}",
            glib::base64_encode(&certificate),
            private.as_str()
        )
    }

    /// Runs `test` on a main context of this thread's own, which the client's
    /// session, one per thread, and the test's servers share.
    fn on_a_context<T>(test: impl Future<Output = T>) -> T {
        let context = glib::MainContext::new();
        context.with_thread_default(|| context.block_on(test)).expect("a context of its own")
    }

    /// Has this thread's client trust the certificates `pems`, and those
    /// alone. The file is `name`'s, to remove at the end.
    fn trust(name: &str, pems: &str) -> std::path::PathBuf {
        let file =
            std::env::temp_dir().join(format!("rustnative-{name}-{}.pem", std::process::id()));
        std::fs::write(&file, pems).expect("a file");
        let database = gio::TlsFileDatabase::new(&file).expect("the certificates are read");
        SESSION.with(|session| session.set_tls_database(Some(&database)));
        file
    }

    /// A server on this thread's context that shows the certificate `pem`,
    /// with its port and the number of requests it has heard.
    fn secure(pem: &str) -> (soup::Server, i32, std::rc::Rc<std::cell::Cell<u32>>) {
        let certificate = gio::TlsCertificate::from_pem(pem).expect("a certificate");
        let server = soup::Server::builder().tls_certificate(&certificate).build();
        let heard = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = std::rc::Rc::clone(&heard);
        server.add_handler(None, move |_, message, _, _| {
            count.set(count.get() + 1);
            message.set_status(204, None);
        });
        server.listen_local(0, soup::ServerListenOptions::HTTPS).expect("a port");
        let port = server.uris().first().map_or(0, glib::Uri::port);
        (server, port, heard)
    }

    /// A request with a body to the server at `port`.
    fn private(port: i32) -> HttpRequest {
        HttpRequest::new(rustnative_core::Method::Post, format!("https://localhost:{port}/"))
            .body(b"private".to_vec())
    }

    // L6-F33: over TLS, against servers whose certificates the client trusts,
    // so that the pins alone decide.
    #[test]
    fn a_renewed_certificate_and_the_backup_keys_are_answered_and_another_keys_hears_nothing() {
        let (current, backup, other) = (key(1), key(2), key(3));
        // (serial number, key, whether its server is to be answered by)
        let shown =
            [(1, &current, true), (2, &current, true), (1, &backup, true), (1, &other, false)];
        let pems: Vec<String> = shown.iter().map(|(serial, key, _)| pem(*serial, key)).collect();
        let trusted = trust("pins", &pems.concat());
        let pins = CertificatePins::new()
            .pin("localhost", pin(&current), pin(&backup))
            .expect("two keys of a host");
        on_a_context(async {
            for ((serial, _, answered), pem) in shown.into_iter().zip(&pems) {
                let (server, port, heard) = secure(pem);
                let request = private(port);
                // Unpinned, each is a server like any other.
                let unpinned = send("test", &CertificatePins::new(), &request).await;
                assert_eq!(unpinned.expect("it is trusted").status(), 204);
                let outcome = send("test", &pins, &request).await;
                if answered {
                    assert_eq!(outcome.expect("a pinned key").status(), 204, "serial {serial}");
                } else {
                    let error = outcome.expect_err("another key").to_string();
                    assert!(error.contains("none of its pins"), "{error}");
                }
                assert_eq!(heard.get(), if answered { 2 } else { 1 }, "requests heard");
                ServerExt::disconnect(&server);
            }
        });
        drop(std::fs::remove_file(&trusted));
    }

    // Review of key-pins: a pin comes on top of the system's own check, and
    // does not stand in for it.
    #[test]
    fn a_pinned_key_does_not_make_a_certificate_trusted() {
        let key = key(4);
        let pem = pem(1, &key);
        let pins =
            CertificatePins::new().pin("localhost", pin(&key), [0; 32]).expect("a host's keys");
        let trusted = on_a_context(async {
            let (server, port, heard) = secure(&pem);
            let outcome = send("test", &pins, &private(port)).await;
            assert!(outcome.is_err(), "nobody vouches for it");
            assert_eq!(heard.get(), 0, "requests heard");
            // It was that alone: the same request, once the client trusts it.
            let trusted = trust("untrusted", &pem);
            let outcome = send("test", &pins, &private(port)).await;
            assert_eq!(outcome.expect("trusted and pinned").status(), 204);
            assert_eq!(heard.get(), 1, "requests heard");
            ServerExt::disconnect(&server);
            trusted
        });
        drop(std::fs::remove_file(&trusted));
    }

    // F-42: a check that only a handshake runs was not run where there was
    // none, and a proxy's own answer was the pinned host's.
    #[test]
    fn what_a_proxy_answers_itself_is_not_the_pinned_hosts_answer() {
        let (port, proxy) = serve(1, |_| {
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 5\r\nConnection: close\r\n\r\nproxy"
                .to_vec()
        });
        let resolver =
            gio::SimpleProxyResolver::new(Some(&format!("http://127.0.0.1:{port}")), [""; 0]);
        SESSION.with(|session| session.set_proxy_resolver(Some(&resolver)));
        let pins = CertificatePins::new().pin("pinned.example", [0; 32], [1; 32]).expect("a host");
        let request = HttpRequest::get("https://pinned.example/");
        let outcome = on_a_context(send("test", &pins, &request));
        assert_eq!(finish(port, 0, proxy), 1, "the proxy was asked");
        let error = outcome.expect_err("nobody showed the pinned key").to_string();
        assert!(error.contains("none of its pinned keys"), "{error}");
    }

    // Found on Windows, where it was an error that not all of it came. libsoup
    // hands on no more of it than the status, so that nothing is missed, and no
    // redirect of whoever sits at the proxy is followed as the server's own.
    #[test]
    fn a_proxys_refusal_of_a_secure_request_is_the_answer() {
        for status in [403, 407, 502, 307] {
            let (port, proxy) = serve(2, move |_| {
                format!("HTTP/1.1 {status} No\r\nLocation: https://other.example/\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwhy?")
                    .into_bytes()
            });
            let resolver =
                gio::SimpleProxyResolver::new(Some(&format!("http://127.0.0.1:{port}")), [""; 0]);
            SESSION.with(|session| session.set_proxy_resolver(Some(&resolver)));
            let request = HttpRequest::get("https://private.example/");
            let outcome = on_a_context(send("test", &CertificatePins::new(), &request));
            assert_eq!(finish(port, 2, proxy), 1, "{status}: the proxy was asked once");
            let told = outcome.map(|answer| (answer.status(), answer.headers().len()));
            assert_eq!(told, Ok((status, 0)), "the status alone");
        }
    }

    // U44's review A1: a host written another way than its pin was looked up
    // as one without pins, and connected to. On the first hop and on a later.
    #[test]
    fn a_client_with_pins_sends_nothing_to_a_host_it_cannot_look_up() {
        let pins = CertificatePins::new().pin("localhost", [0; 32], [1; 32]).expect("a host");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.set_nonblocking(true).expect("a port that can be asked");
        let quiet = listener.local_addr().map_or(0, |address| address.port());
        // GLib gives some of these in ASCII: what counts is the host libsoup
        // gets, so either refusal is right, and only a connection is wrong.
        // A newer GLib refuses the encoded address itself.
        let hosts =
            ["LOCALHOST.", "127%2E0%2E0%2E1", "\u{ff4c}ocalhost", "localhost\u{3002}", "127.1"];
        for host in hosts {
            let pins = pins.clone().pin("127.0.0.1", [0; 32], [1; 32]).expect("a host");
            let request = HttpRequest::get(format!("http://{host}:{quiet}/"));
            let error = run(SoupHttp::new().with_pins(pins).execute(request));
            let error = error.expect_err(host).to_string();
            assert!(
                ["plain HTTP", "not a plain host", "not a URL"]
                    .iter()
                    .any(|why| error.contains(why)),
                "{host}: {error}"
            );
        }
        for host in ["LOCALHOST.", "127.1"] {
            let (port, server) = serve(1, move |_| {
                format!("HTTP/1.1 302 Found\r\nLocation: http://{host}:{quiet}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
            });
            let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
            let outcome = run(SoupHttp::new().with_pins(pins.clone()).execute(request));
            assert_eq!(finish(port, 0, server), 1, "the first hop has no pins");
            assert!(outcome.is_err(), "{host}: {outcome:?}");
        }
        let nobody = listener.accept().map(|_| ()).expect_err("something was sent");
        assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock);
    }

    // Decided here, since a pinned host is one with a certificate, which
    // loopback has not.
    #[test]
    fn a_pinned_hosts_redirect_is_not_followed_wherever_it_is_in_the_chain() {
        let pins = CertificatePins::new().pin("pinned.example", [0; 32], [1; 32]).expect("a host");
        let head = HttpResponse::new(
            302,
            vec![("Location".to_owned(), "https://elsewhere.example/".to_owned())],
            Vec::new(),
        );
        let next = |url: &str| next_hop(&pins, &HttpRequest::get(url), &head).expect("a URL");
        assert!(next("https://first.example/").is_some());
        assert!(next("https://Pinned.example./").is_none());
    }

    // Core marks what a redirect leads to `Redirects::Stop`: a client that
    // reads the policy from it again follows one redirect only.
    #[test]
    fn every_redirect_of_a_chain_is_followed() {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (port, server) = serve(4, move |port| {
            match next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
                hop @ 0..3 => format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
                _ => b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            }
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let outcome = run(SoupHttp::new().execute(request));
        let seen = finish(port, 4, server);
        assert_eq!((outcome.map(|response| response.status()).ok(), seen), (Some(200), 4));
    }

    // U43 review A14
    #[test]
    fn a_pin_check_that_panics_refuses_the_request() {
        let message = soup::Message::new("GET", "https://pinned.example/").expect("a message");
        let refusal = Refusal::default();
        check_pins(&message, "pinned.example".to_owned(), vec![[0; 32]], refusal.clone(), |_| {
            panic!("the certificate could not be read")
        });
        let stream = gio::SimpleIOStream::new(
            &gio::MemoryInputStream::new(),
            &gio::MemoryOutputStream::new_resizable(),
        );
        message.emit_by_name::<()>(
            "network-event",
            &[&gio::SocketClientEvent::TlsHandshaked, &stream],
        );
        assert!(refusal.reason().is_some_and(|reason| reason.contains("could not be checked")));
        assert!(refusal.cancellable.is_cancelled());
    }

    // U43 review A8: made on the GTK thread, the hand-over to the HTTP thread
    // was bound to the GTK thread's backend, and did nothing.
    #[test]
    fn a_request_awaited_on_the_gtk_thread_is_answered() {
        crate::gtk::testing::on_gtk(|| {
            let mut application = rustnative_core::Application::new(
                Nothing,
                rustnative_core::Window::new("HTTP", rustnative_core::Size::new(100, 100)),
            );
            // SAFETY: `application` outlives `_harness`, declared after it.
            let _harness = unsafe { crate::gtk::testing::Harness::attach(&mut application) };
            let (port, server) = serve(1, |_| {
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            });
            let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
            let outcome = glib::MainContext::default().block_on(SoupHttp::new().execute(request));
            let _ = finish(port, 1, server);
            assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
        });
    }

    struct Nothing;

    impl rustnative_core::Component for Nothing {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> rustnative_core::Node {
            rustnative_core::Node::label("nothing", "")
        }
        fn update(&mut self, _: rustnative_core::Event) {}
    }
}
