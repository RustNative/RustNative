//! That a pinned host's request leaves only for a pinned key: what a real TLS
//! server on this machine received of it is counted, byte for byte. Microsoft
//! does not promise the order this rests on, so it is counted at each run.

use std::cell::Cell;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey};
use p256::{PublicKey, SecretKey};
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig, ServerConnection, Stream};
use windows_sys::Win32::Networking::WinHttp::{
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_OPTION_SECURITY_FLAGS,
};

use super::*;

thread_local! {
    /// Whether the requests of this test's thread take the server's
    /// certificate, which nobody signed and which names no address. For them
    /// alone: nothing touches the machine's certificate store.
    static TAKES_IT: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn take_the_tests_certificate(request: &Handle) -> Result<(), ServiceError> {
    let flags = SECURITY_FLAG_IGNORE_UNKNOWN_CA | SECURITY_FLAG_IGNORE_CERT_CN_INVALID;
    if TAKES_IT.get() { set_option(request, WINHTTP_OPTION_SECURITY_FLAGS, flags) } else { Ok(()) }
}

/// The server's key, for these tests only.
fn key() -> SigningKey {
    SigningKey::from_slice(&[1; 32]).unwrap()
}

/// The server's certificate, made for [`key`].
fn certificate() -> CertificateDer<'static> {
    let info = PublicKey::from(key().verifying_key()).to_public_key_der().unwrap();
    let sign = |signed: &[u8]| {
        let signature: Signature = key().sign(signed);
        signature.to_der().as_bytes().to_vec()
    };
    rustnative_conformance::certificates::certificate("localhost", 1, info.as_bytes(), sign).into()
}

#[expect(
    deprecated,
    reason = "the note is that it has no post-quantum key exchange; these tests stay on this machine"
)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// A TLS server that answers every request with `ok`.
struct Server {
    port: u16,
    /// What it received of requests, all told.
    bytes: Arc<AtomicUsize>,
    /// The bytes of a connection, once that has ended, and how it ended.
    ended: Receiver<(usize, ErrorKind)>,
}

impl Server {
    /// `asks`: for a client certificate, and goes on without one.
    fn start(asks: bool) -> Self {
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap();
        let config = if asks {
            let mut roots = RootCertStore::empty();
            roots.add(certificate()).unwrap();
            let asking = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider());
            config.with_client_cert_verifier(asking.allow_unauthenticated().build().unwrap())
        } else {
            config.with_no_client_auth()
        };
        let key = SecretKey::from(key()).to_pkcs8_der().unwrap();
        let key = PrivatePkcs8KeyDer::from(key.as_bytes().to_vec());
        let mut config = config.with_single_cert(vec![certificate()], key.into()).unwrap();
        // Tickets that the client closes on unread would reset the connection,
        // and what it had sent before would be lost to the count.
        config.send_tls13_tickets = 0;
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bytes = Arc::new(AtomicUsize::new(0));
        let (end, ended) = channel();
        let all = Arc::clone(&bytes);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (config, all, end) = (Arc::clone(&config), Arc::clone(&all), end.clone());
                std::thread::spawn(move || {
                    // Nobody may be listening any more.
                    end.send(talk(stream.unwrap(), config, &all)).ok();
                });
            }
        });
        Self { port, bytes, ended }
    }

    fn url(&self, host: &str) -> String {
        format!("https://{host}:{}/private?token=1", self.port)
    }

    /// What the connection that `ask` makes, or ends, had brought. After a
    /// reset, 0 says nothing, as what was sent may be lost: it is asked again.
    /// Each reset is printed with its `round`, for what it lost might have been
    /// a leak where that is of a refused request.
    fn received(&self, round: &str, ask: impl Fn()) -> usize {
        for _ in 0..10 {
            ask();
            let (got, end) =
                self.ended.recv_timeout(Duration::from_secs(10)).expect("a connection ends");
            let lost = matches!(end, ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted);
            if lost {
                let thread = std::thread::current();
                let test = thread.name().unwrap_or_default();
                eprintln!("{test}, {round}: a connection ended in {end:?} after {got} bytes");
            }
            if got > 0 || !lost {
                return got;
            }
        }
        panic!("ten connections in a row were reset");
    }
}

/// Answers the requests of one connection; how many bytes of them it got, and
/// how it ended.
fn talk(mut stream: TcpStream, config: Arc<ServerConfig>, all: &AtomicUsize) -> (usize, ErrorKind) {
    let mut tls = ServerConnection::new(config).unwrap();
    let mut tls = Stream::new(&mut tls, &mut stream);
    let (mut got, mut held, mut buffer) = (0, Vec::new(), [0_u8; 16 << 10]);
    loop {
        let read = match tls.read(&mut buffer) {
            Ok(0) => return (got, ErrorKind::UnexpectedEof),
            Ok(read) => read,
            Err(error) => return (got, error.kind()),
        };
        got += read;
        all.fetch_add(read, Ordering::SeqCst);
        held.extend_from_slice(&buffer[..read]);
        if super::tests::whole(&held) {
            held.clear();
            let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            if let Err(error) = tls.write_all(answer) {
                return (got, error.kind());
            }
        }
    }
}

/// A session with a proxy of its own, or with none.
fn session(proxy: Option<u16>) -> Handle {
    let agent = wide("test");
    let proxy = proxy.map(|port| wide(&format!("127.0.0.1:{port}")));
    let (kind, by) = match &proxy {
        Some(proxy) => (WINHTTP_ACCESS_TYPE_NAMED_PROXY, proxy.as_ptr()),
        None => (WINHTTP_ACCESS_TYPE_NO_PROXY, std::ptr::null()),
    };
    // SAFETY: nul-terminated agent and proxy, live for the call.
    let session =
        unsafe { WinHttpOpen(agent.as_ptr(), kind, by, std::ptr::null(), WINHTTP_FLAG_ASYNC) };
    Handle::new(session, "WinHttpOpen").unwrap()
}

/// Pins `host` to the server's key, or to two others.
fn pins(host: &str, right: bool) -> CertificatePins {
    let key = if right { key_digest(&certificate()).unwrap() } else { [1; 32] };
    CertificatePins::new().pin(host, key, [2; 32]).unwrap()
}

/// A request with what nobody but the pinned server may see.
fn request(method: Method, url: String, body: usize) -> HttpRequest {
    let request = HttpRequest::new(method, url).body(vec![b'x'; body]);
    request.header("Authorization", "Bearer s3cret").unwrap()
}

/// The status and the body, or the error's words.
fn ask(
    session: &Handle,
    pins: &CertificatePins,
    request: &HttpRequest,
) -> Result<(u16, Vec<u8>), String> {
    TAKES_IT.set(true);
    let target = crack(request.url()).unwrap();
    let deadline = Instant::now() + request.time_limit();
    let answer = exchange(session, pins, &target, request, deadline);
    let answer = answer.and_then(|mut answer| {
        Ok((answer.status, read_body(&mut answer.exchange, 100, None, false)?))
    });
    answer.map_err(|error| error.to_string())
}

const OK: (u16, &[u8]) = (200, b"ok");

fn assert_refused(outcome: &Result<(u16, Vec<u8>), String>, what: &str) {
    let refused = outcome.as_ref().is_err_and(|why| why.contains("matches none of its pins"));
    assert!(refused, "{what}: {outcome:?}");
}

#[test]
fn a_key_that_is_not_pinned_gets_no_byte_of_a_request() {
    const HOST: &str = "127.0.0.1";
    let server = Server::start(false);
    let (right, wrong) = (pins(HOST, true), pins(HOST, false));
    for (method, body) in [(Method::Get, 0), (Method::Post, 6), (Method::Post, 1 << 20)] {
        let what = format!("{method:?} with {body} bytes");
        let request = request(method, server.url(HOST), body);
        for _ in 0..20 {
            let refused = || assert_refused(&ask(&session(None), &wrong, &request), &what);
            assert_eq!(server.received(&format!("refused {what}"), refused), 0, "{what}");
        }
        let answered = || {
            let answer = ask(&session(None), &right, &request).unwrap();
            assert_eq!((answer.0, answer.1.as_slice()), OK, "{what}");
        };
        assert!(server.received(&format!("answered {what}"), answered) > body, "{what}");

        // That the count is one: ended at once, but after its head was sent, a
        // request has brought the server something.
        let target = crack(request.url()).unwrap();
        for _ in 0..20 {
            let late = || {
                let deadline = Instant::now() + request.time_limit();
                let session = session(None);
                let none = CertificatePins::new();
                let mut late = prepare(&session, &none, &target, &request, deadline).unwrap();
                late.send_head(u32::try_from(body).unwrap()).unwrap();
                // The session too: it keeps a connection it can use again.
                drop((late, session));
            };
            let got = server.received(&format!("late {what}"), late);
            assert!(got > 0, "{what}: the server's count sees nothing");
        }
    }

    // The machine does not trust the certificate, and a pin does not make up
    // for that.
    TAKES_IT.set(false);
    let request = request(Method::Get, server.url(HOST), 0);
    let target = crack(request.url()).unwrap();
    let untrusted = || {
        let deadline = Instant::now() + request.time_limit();
        assert!(exchange(&session(None), &right, &target, &request, deadline).is_err());
    };
    assert_eq!(server.received("untrusted", untrusted), 0, "a certificate nobody signed");
}

// Should some Windows, or some way to a server, send without saying so first.
#[test]
fn a_pinned_host_whose_key_was_not_looked_at_gets_no_body_and_gives_no_answer() {
    const HOST: &str = "127.0.0.1";
    const BODY: usize = 1 << 20;
    let server = Server::start(false);
    TAKES_IT.set(true);
    for (method, body) in [(Method::Get, 0), (Method::Post, BODY)] {
        let request = request(method, server.url(HOST), body);
        let target = crack(request.url()).unwrap();
        let unheard = || {
            let deadline = Instant::now() + request.time_limit();
            let (session, wrong) = (session(None), pins(HOST, false));
            let unheard = prepare(&session, &wrong, &target, &request, deadline).unwrap();
            let but = WANTED & !WINHTTP_CALLBACK_STATUS_SENDING_REQUEST;
            // SAFETY: a live request that nothing was asked of yet; `on_status`
            // has the context `Exchange::open` set.
            unsafe {
                WinHttpSetStatusCallback(unheard.request.handle.raw(), Some(on_status), but, 0);
            }
            let answer = answer(unheard, &request).map(|answer| answer.status);
            let why = answer.unwrap_err().to_string();
            assert!(why.contains("its key was not checked"), "{why}");
        };
        let got = server.received("unheard", unheard);
        assert!((1..BODY).contains(&got), "the head alone was sent: {got}");
    }
}

// The key was looked at after the first of a connection's requests only.
#[test]
fn a_kept_connection_is_checked_at_every_request() {
    const HOST: &str = "127.0.0.1";
    let server = Server::start(false);
    let (right, wrong) = (pins(HOST, true), pins(HOST, false));
    let request = request(Method::Post, server.url(HOST), 6);
    let target = crack(request.url()).unwrap();
    // What the third request of a connection brought: `last`, which ends it.
    let third = |round: &str, last: &dyn Fn(&Handle)| {
        let (session, before) = (session(None), server.bytes.load(Ordering::SeqCst));
        for _ in 0..2 {
            assert_eq!(ask(&session, &right, &request).unwrap().0, 200);
        }
        assert!(server.ended.try_recv().is_err(), "the connection is kept");
        let two = server.bytes.load(Ordering::SeqCst) - before;
        let got = server.received(round, || last(&session));
        got.checked_sub(two).expect("it is asked over the same connection")
    };
    // `WinHTTP` ends it with a reset, and what that loses is not counted. So it
    // is done many times, and with a request that does leave as well.
    let refused = |session: &Handle| {
        assert_refused(&ask(session, &wrong, &request), "over a kept connection");
    };
    for _ in 0..20 {
        assert_eq!(third("refused", &refused), 0, "the first two alone");
    }
    let late = |session: &Handle| {
        let deadline = Instant::now() + request.time_limit();
        let none = CertificatePins::new();
        let mut late = prepare(session, &none, &target, &request, deadline).unwrap();
        late.send_head(6).unwrap();
    };
    let seen = (0..20).filter(|_| third("late", &late) > 0).count();
    eprintln!("over a kept connection {seen} of 20 requests that left were seen");
    assert!(seen > 0, "the server's count sees nothing");
}

#[test]
fn a_redirect_to_a_pinned_host_is_checked_before_it_is_followed() {
    let server = Server::start(false);
    TAKES_IT.set(true);
    let redirected = || {
        let listener = TcpListener::bind("127.0.0.2:0").unwrap();
        let first = format!("http://{}/", listener.local_addr().unwrap());
        let to = server.url("127.0.0.1");
        let redirecting = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (mut held, mut buffer) = (Vec::new(), [0_u8; 1024]);
            while !super::tests::whole(&held) {
                let read = stream.read(&mut buffer).unwrap();
                held.extend_from_slice(&buffer[..read]);
            }
            let there = "HTTP/1.1 307 There\r\nContent-Length: 0\r\nLocation: ";
            stream.write_all(format!("{there}{to}\r\n\r\n").as_bytes()).unwrap();
        });
        let outcome = send("test", &pins("127.0.0.1", false), &request(Method::Post, first, 6));
        redirecting.join().unwrap();
        let why = outcome.unwrap_err().to_string();
        assert!(why.contains("matches none of its pins"), "{why}");
    };
    assert_eq!(server.received("refused", redirected), 0);
}

/// A proxy that opens a tunnel to `far`, or answers with `instead`.
fn proxy(far: u16, instead: Option<&'static str>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for near in listener.incoming() {
            let mut near = near.unwrap();
            let (mut head, mut one) = (Vec::new(), [0_u8]);
            while !head.ends_with(b"\r\n\r\n") {
                near.read_exact(&mut one).unwrap();
                head.push(one[0]);
            }
            assert!(head.starts_with(b"CONNECT "), "{}", String::from_utf8_lossy(&head));
            if let Some(instead) = instead {
                near.write_all(instead.as_bytes()).unwrap();
                continue;
            }
            near.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            let far = TcpStream::connect(("127.0.0.1", far)).unwrap();
            for (mut from, mut to) in
                [(near.try_clone().unwrap(), far.try_clone().unwrap()), (far, near)]
            {
                std::thread::spawn(move || {
                    // Whichever side ends first ends the other.
                    std::io::copy(&mut from, &mut to).ok();
                    to.shutdown(Shutdown::Both).ok();
                });
            }
        }
    });
    port
}

#[test]
fn a_proxys_tunnel_is_checked_and_its_refusal_is_no_answer_of_the_pinned_host() {
    // With the dot: `WinHTTP` asks no proxy for `localhost`.
    const HOST: &str = "localhost.";
    let server = Server::start(false);
    let request = request(Method::Post, server.url(HOST), 6);
    let open = session(Some(proxy(server.port, None)));
    let refused = || assert_refused(&ask(&open, &pins(HOST, false), &request), "through a tunnel");
    // The proxy makes a plain end of a reset, so this 0 alone says less than
    // the one without a proxy.
    assert_eq!(server.received("refused", refused), 0, "through a tunnel");
    let answer = ask(&open, &pins(HOST, true), &request).unwrap();
    assert_eq!((answer.0, answer.1.as_slice()), OK);

    for instead in [
        "HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 407 Who\r\nProxy-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\n\r\n",
    ] {
        let shut = session(Some(proxy(server.port, Some(instead))));
        let why = ask(&shut, &pins(HOST, true), &request).unwrap_err();
        assert!(why.contains("no certificate of it was seen; a proxy"), "{instead:?}: {why}");
    }
}

// `WinHTTP` failed the request with error 12044, whatever the server did
// without a certificate.
#[test]
fn a_server_that_asks_for_a_client_certificate_is_told_there_is_none() {
    const HOST: &str = "127.0.0.1";
    let server = Server::start(true);
    let request = request(Method::Post, server.url(HOST), 6);
    for pins in [pins(HOST, true), CertificatePins::new()] {
        let answered = || {
            let answer = ask(&session(None), &pins, &request).unwrap();
            assert_eq!((answer.0, answer.1.as_slice()), OK);
        };
        assert!(server.received("answered", answered) > 6);
    }
    let refused =
        || assert_refused(&ask(&session(None), &pins(HOST, false), &request), "asked for one");
    assert_eq!(server.received("refused", refused), 0);
}
