//! `SoupHttp`: the framework's [`HttpService`] on Linux, over libsoup 3 —
//! GNOME's HTTP stack, with the system's trust store and TLS through
//! glib-networking and the desktop's proxy settings through GIO — with
//! certificate pinning as declared policy (`PLAN.md` Milestone 47, `C34`).
//!
//! Every request runs on one HTTP thread that owns the libsoup session and
//! its main context, so connections are reused across requests. For a host
//! with pins ([`CertificatePins`]) the request goes out on a connection of
//! its own: when its TLS handshake completes, the server's certificate is
//! checked against the pins, and a mismatch cancels the request before a
//! byte of it is written. Redirects are not followed for a pinned host, so a
//! redirect cannot lead the request somewhere the pins do not cover.
//!
//! The request's limits (`L3-F36`) are enforced here: its time limit is a
//! timer on the HTTP thread that cancels the request; the body is read in
//! chunks and a body past the response limit fails the request; and
//! [`Redirects::Follow`] lets libsoup follow at most `MAX_REDIRECTS`,
//! never from `https` to `http` (a further redirect cancels the request),
//! and without credential headers to another origin.
//! Headers arrive checked by [`HttpRequest::header`] (`L6-F5`).

use std::sync::{Arc, OnceLock};

use gio::prelude::*;
use glib::translate::IntoGlib as _;
use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, ServiceError,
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

    /// The service, refusing a pinned host whose certificate matches none
    /// of its pins.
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
        worker.invoke(crate::gtk::callbacks::callback!("http invoke", None, || (), move || {
            glib::MainContext::ref_thread_default().spawn_local(async move {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(send(&agent, &pins, &request).await);
            });
        }));
        answer.await.map_err(|_| ServiceError::new("the HTTP thread stopped"))?
    }
}

/// `uri`'s origin: scheme, host, and port (the scheme's default when none
/// is given).
fn origin(uri: &glib::Uri) -> (String, String, i32) {
    let scheme = uri.scheme().to_ascii_lowercase();
    let port = match (uri.port(), scheme.as_str()) {
        (-1, "https") => 443,
        (-1, _) => 80,
        (port, _) => port,
    };
    (scheme, uri.host().map(|host| host.to_ascii_lowercase()).unwrap_or_default(), port)
}

async fn send(
    agent: &str,
    pins: &CertificatePins,
    request: &HttpRequest,
) -> Result<HttpResponse, ServiceError> {
    let uri = glib::Uri::parse(request.url(), glib::UriFlags::ENCODED)
        .map_err(|error| ServiceError::new(format!("`{}` is not a URL: {error}", request.url())))?;
    let host = uri.host().map(|host| host.to_string()).unwrap_or_default();
    let digests = match pins.lookup(&host) {
        HostPins::Pinned(digests) => Some(digests),
        HostPins::NotPinned => None,
        HostPins::NotPlain => {
            return Err(ServiceError::new(format!(
                "{host:?} is not a plain host, and may be a pinned one"
            )));
        }
    };
    if digests.is_some() && uri.scheme() != "https" {
        return Err(ServiceError::new(format!(
            "{host} is pinned, and cannot be reached over plain HTTP"
        )));
    }
    let message = soup::Message::from_uri(request.method().as_str(), &uri);
    let headers = message
        .request_headers()
        .ok_or_else(|| ServiceError::new("libsoup made a message without headers"))?;
    headers.replace("User-Agent", agent);
    for (name, value) in request.headers() {
        headers.append(name, value);
    }
    if !request.body_bytes().is_empty()
        || matches!(request.method().as_str(), "POST" | "PUT" | "PATCH")
    {
        message.set_request_body_from_bytes(None, Some(&glib::Bytes::from(request.body_bytes())));
    }
    let cancellable = gio::Cancellable::new();
    let refused = Arc::new(std::sync::Mutex::new(None::<String>));
    let refuse = {
        let (cancel, verdict) = (cancellable.clone(), Arc::clone(&refused));
        move |reason: String| {
            let mut verdict = verdict.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            verdict.get_or_insert(reason);
            cancel.cancel();
        }
    };
    if request.redirect_policy() == Redirects::Stop {
        message.add_flags(soup::MessageFlags::NO_REDIRECT);
    } else {
        // `restarted` runs before each redirect is sent. (It also runs for
        // an authentication retry, which needs an auth manager this
        // session does not have, so every restart here is a redirect.)
        let refuse = refuse.clone();
        // The scheme of the hop before, so a downgrade is refused at any
        // hop, not only from the first (review N3).
        let secure = std::cell::Cell::new(uri.scheme() == "https");
        let home = origin(&uri);
        let followed = std::cell::Cell::new(0_u32);
        message.connect_restarted(crate::gtk::callbacks::callback!(
            "http restarted",
            None,
            || (),
            move |message| {
                followed.set(followed.get() + 1);
                let next = message.uri();
                let downgrade =
                    secure.get() && next.as_ref().is_some_and(|uri| uri.scheme() == "http");
                secure.set(next.as_ref().is_some_and(|uri| uri.scheme() == "https"));
                if downgrade {
                    refuse("a redirect from https to http is not followed".to_owned());
                } else if followed.get() > HttpRequest::MAX_REDIRECTS {
                    refuse(format!("more than {} redirects", HttpRequest::MAX_REDIRECTS));
                } else if next.as_ref().map(origin) != Some(home.clone()) {
                    // Another origin: no credentials go with it (libsoup before
                    // the CVE-2025-46421 fix would send them).
                    if let Some(headers) = message.request_headers() {
                        for name in rustnative_core::services::CREDENTIAL_HEADERS {
                            headers.remove(name);
                        }
                    }
                }
            }
        ));
    }
    let timer = {
        let (refuse, limit) = (refuse.clone(), request.time_limit());
        glib::MainContext::ref_thread_default().spawn_local(async move {
            glib::timeout_future(limit).await;
            refuse("the request timed out".to_owned());
        })
    };
    let outcome =
        exchange(&message, &cancellable, digests, &host, &refused, request.response_limit()).await;
    timer.abort();
    if let Some(reason) = refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        return Err(ServiceError::new(reason));
    }
    let body = outcome
        .map_err(|error| ServiceError::new(format!("the request to {host} failed: {error}")))?;
    let mut response_headers = Vec::new();
    if let Some(received) = message.response_headers() {
        received.foreach(|name, value| response_headers.push((name.to_owned(), value.to_owned())));
    }
    let status = u16::try_from(message.status().into_glib()).unwrap_or(0);
    Ok(HttpResponse::new(status, response_headers, body))
}

/// Sends `message` and reads its body, at most `limit` bytes (a longer one
/// is refused through `refused`).
async fn exchange(
    message: &soup::Message,
    cancellable: &gio::Cancellable,
    digests: Option<Vec<[u8; 32]>>,
    host: &str,
    refused: &Arc<std::sync::Mutex<Option<String>>>,
    limit: usize,
) -> Result<Vec<u8>, glib::Error> {
    if let Some(digests) = digests {
        message.add_flags(soup::MessageFlags::NEW_CONNECTION | soup::MessageFlags::NO_REDIRECT);
        let (host, cancel, verdict) = (host.to_owned(), cancellable.clone(), Arc::clone(refused));
        // Runs on the HTTP thread as the handshake completes, before the
        // request is written.
        // Connected by name: the binding's typed handler assumes a stream
        // with every event, and libsoup passes none while resolving.
        message.connect_local(
            "network-event",
            false,
            crate::gtk::callbacks::callback!("http network event", None, || None, move |values| {
                let event =
                    values.get(1).and_then(|value| value.get::<gio::SocketClientEvent>().ok());
                if event != Some(gio::SocketClientEvent::TlsHandshaked) {
                    return None;
                }
                let connection = values
                    .get(2)
                    .and_then(|value| value.get::<Option<gio::IOStream>>().ok())
                    .flatten();
                let digest = connection
                    .and_then(|connection| connection.downcast::<gio::TlsConnection>().ok())
                    .as_ref()
                    .and_then(gio::prelude::TlsConnectionExt::peer_certificate)
                    .and_then(|certificate| {
                        certificate.property::<Option<glib::ByteArray>>("certificate")
                    })
                    .and_then(|der| sha256(&der));
                if !digest.is_some_and(|digest| digests.contains(&digest)) {
                    *verdict.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(format!("{host}'s certificate matches none of its pins"));
                    cancel.cancel();
                }
                None
            }),
        );
    }
    let dropped = || glib::Error::new(gio::IOErrorEnum::Cancelled, "libsoup dropped the request");
    let (done, result) = tokio::sync::oneshot::channel();
    #[expect(
        clippy::needless_borrow,
        reason = "the `ffi_entries` scan reads a bare variable beside a callback as a possible callable; a borrow is plain data"
    )]
    SESSION.with(soup::Session::clone).send_async(
        &message,
        glib::Priority::DEFAULT,
        Some(cancellable),
        crate::gtk::callbacks::callback!("http send", None, || (), move |outcome| {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = done.send(outcome);
        }),
    );
    let stream = result.await.map_err(|_| dropped())??;
    let mut body = Vec::new();
    loop {
        let (done, result) = tokio::sync::oneshot::channel();
        stream.read_bytes_async(
            64 * 1024,
            glib::Priority::DEFAULT,
            Some(cancellable),
            crate::gtk::callbacks::callback!("http read", None, || (), move |outcome| {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = done.send(outcome);
            }),
        );
        let chunk = result.await.map_err(|_| dropped())??;
        if chunk.is_empty() {
            return Ok(body);
        }
        if body.len() + chunk.len() > limit {
            *refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(format!("the response is larger than the request's limit of {limit} bytes"));
            cancellable.cancel();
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
                let _ = stream.write_all(&answer(port));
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

    #[test]
    fn a_pinned_host_is_refused_over_plain_http_and_on_a_mismatch() {
        let pins = CertificatePins::new().pin("example.com", [0; 32]).unwrap();
        let http = SoupHttp::new().with_pins(pins);
        let outcome = run(http.execute(HttpRequest::get("http://example.com/")));
        assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
        // Over TLS the real certificate matches no pin: refused, if this
        // machine can reach the host at all.
        match run(http.execute(HttpRequest::get("https://example.com/"))) {
            Err(error) if error.to_string().contains("none of its pins") => {}
            Err(error) => eprintln!("skipped the TLS half (offline?): {error}"),
            Ok(response) => panic!("a mismatched pin was accepted: {}", response.status()),
        }
    }
}
