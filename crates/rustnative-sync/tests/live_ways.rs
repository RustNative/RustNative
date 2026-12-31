//! Where a `LiveClient` goes, and what it takes there: nothing in plain text
//! beyond this machine, and who the person is only to the addresses that the
//! application named. Every server is a listener of the test's own.
//!
//! `127.1` stands for another machine: the rule goes by what is written, and
//! that is no form of this one it knows, but the system takes it for
//! `127.0.0.1`. So the test's listener hears whatever goes out.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, Event, Node, NodeId};
use rustnative_sync::live::{LiveApp, LiveClient, LiveConnect, LiveError, LiveServer};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const SOON: Duration = Duration::from_secs(20);

async fn soon<T>(what: &str, work: impl Future<Output = T>) -> T {
    let Ok(done) = tokio::time::timeout(SOON, work).await else {
        panic!("waited {SOON:?} for {what}");
    };
    done
}

/// Waits until `done` of what `client` has.
async fn until(what: &str, client: &LiveClient, done: impl Fn() -> bool) {
    soon(what, async {
        loop {
            let (_, changed) = client.now();
            if done() {
                break;
            }
            changed.await;
        }
    })
    .await;
}

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Whether nobody has connected to `listener`.
fn heard_nothing(listener: TcpListener) -> bool {
    // Tokio's is non-blocking already, and so is what it is made into.
    let listener = listener.into_std().unwrap();
    matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
}

/// What comes before the first empty line.
async fn head(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(head).unwrap()
}

/// What a client said as it came.
struct Visit<S> {
    authorization: Option<String>,
    hello: Value,
    socket: WebSocketStream<S>,
}

#[expect(clippy::result_large_err, reason = "the shape of the library's callback")]
async fn upgraded<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
) -> (Option<String>, WebSocketStream<S>) {
    let mut authorization = None;
    let look = |request: &Request, answer: Response| {
        let said = request.headers().get("authorization");
        authorization = said.map(|said| said.to_str().unwrap().to_owned());
        Ok(answer)
    };
    let socket = tokio_tungstenite::accept_hdr_async(stream, look).await.unwrap();
    (authorization, socket)
}

/// The next client of `listener`.
async fn visit(listener: &TcpListener) -> Visit<TcpStream> {
    soon("a client", async {
        let (authorization, mut socket) = upgraded(listener.accept().await.unwrap().0).await;
        let Some(Ok(Message::Text(hello))) = socket.next().await else { panic!("no hello") };
        Visit { authorization, hello: serde_json::from_str(&hello).unwrap(), socket }
    })
    .await
}

async fn say<S: AsyncRead + AsyncWrite + Unpin>(visit: &mut Visit<S>, frames: &[Value]) {
    for frame in frames {
        visit.socket.send(Message::Text(frame.to_string())).await.unwrap();
    }
}

fn welcome(session: &str, secret: &str) -> Value {
    let protocol = rustnative_sync::live::LIVE_PROTOCOL;
    json!({ "frame": "welcome", "protocol": protocol, "session": session, "secret": secret })
}

fn tree() -> Value {
    let node = rustnative_core::wire::WireNode::from_node(&Node::label("here", "What was shown"));
    json!({ "frame": "tree", "tree": node, "acknowledged": 0, "snapshot": null,
            "sealed": "its-state", "refused": [] })
}

fn drain(to: &str) -> Value {
    json!({ "frame": "drain", "to": to, "after_ms": 0, "sealed": "its-state",
            "acknowledged": 0, "refused": [] })
}

fn ada() -> Vec<(String, String)> {
    vec![("authorization".to_owned(), "Bearer ada".to_owned())]
}

fn shown(client: &LiveClient) -> bool {
    format!("{:?}", client.view()).contains("What was shown")
}

#[tokio::test]
async fn plain_text_stays_on_this_machine_unless_asked() {
    let (server, port) = listener().await;
    let there = format!("ws://127.1:{port}/live?day=1");
    for refused in [LiveClient::connect(&there), LiveClient::connect_as(&there, ada)] {
        let error = refused.err().expect("it is refused");
        assert!(matches!(&error, LiveError::PlainText { host } if host == "127.1"), "{error}");
        assert!(error.to_string().contains("allow_plain_http"), "{error}");
        assert!(!error.to_string().contains("day"), "{error}");
    }
    // An encrypted way that is there does not change what `ws` is.
    let way = |_, _| async { Ok(tokio::io::duplex(1).0) };
    assert!(LiveConnect::to(&there).over(way).connect().is_err());
    // Naming an address does not either.
    assert!(LiveConnect::to(&there).instances([there.clone()]).connect().is_err());
    tokio::task::yield_now().await;
    assert!(heard_nothing(server), "something went out");

    // It would have been heard.
    let (server, port) = listener().await;
    let there = format!("ws://127.1:{port}");
    let client = LiveConnect::to(&there).signed_in(ada).allow_plain_http().connect().unwrap();
    assert_eq!(visit(&server).await.authorization.as_deref(), Some("Bearer ada"));
    drop(client);
}

#[tokio::test]
async fn an_address_that_can_never_work_is_an_error_at_once() {
    let error = LiveClient::connect("wss://127.0.0.1:1").err().expect("nothing encrypts");
    assert!(matches!(&error, LiveError::NoEncryption { host } if host == "127.0.0.1"), "{error}");
    assert!(error.to_string().contains("LiveConnect::over"), "it says what to do: {error}");
    for nonsense in [
        "",
        "127.0.0.1:1",
        "http://127.0.0.1:1",
        "https://127.0.0.1:1",
        "ws://",
        "ws://ada:s3cret@127.0.0.1:1",
        "ws://127.0.0.1:99999",
        "ws://127.0.0.1:1/a b",
    ] {
        let error = LiveClient::connect(nonsense).err().expect(nonsense);
        assert!(matches!(error, LiveError::Address), "{nonsense}: {error}");
        assert!(!error.to_string().contains("s3cret"), "{error}");
    }
    for nonsense in ["two.example.com", "https://two.example.com", "*"] {
        let named = LiveConnect::to("ws://127.0.0.1:1").instances([nonsense]).connect();
        assert!(matches!(named, Err(LiveError::Address)), "{nonsense}");
    }
}

// One table: what a server says where to go, and what the client makes of it.
#[tokio::test]
async fn a_server_cannot_send_its_clients_on_in_plain_text() {
    type Is = fn(&LiveError) -> bool;
    let cases: [(bool, bool, &str, Is); 6] = [
        // By an encrypted way, the word does not help, and nor does this
        // machine.
        (true, true, "ws://127.1", |e| matches!(e, LiveError::Downgraded { .. })),
        (true, true, "ws://127.0.0.1", |e| matches!(e, LiveError::Downgraded { .. })),
        (true, true, "http://127.0.0.1", |e| matches!(e, LiveError::Address)),
        (false, false, "ws://127.1", |e| matches!(e, LiveError::PlainText { .. })),
        (false, false, "https://127.0.0.1", |e| matches!(e, LiveError::Address)),
        (false, false, "wss://127.0.0.1", |e| matches!(e, LiveError::NoEncryption { .. })),
    ];
    for (encrypted, word, to, is) in cases {
        let ((first, here), (second, there)) = (listener().await, listener().await);
        let to = format!("{to}:{there}");
        // The way is the application's, so a test's may be plain.
        let how = if encrypted {
            LiveConnect::to(&format!("wss://127.0.0.1:{here}"))
                .over(|host, port| async move { TcpStream::connect((host, port)).await })
        } else {
            LiveConnect::to(&format!("ws://127.0.0.1:{here}"))
        };
        let how = if word { how.allow_plain_http() } else { how };
        // Its own name is no way round it.
        let how = if to.starts_with("ws") { how.instances([to.clone()]) } else { how };
        let client = how.signed_in(ada).connect().unwrap();
        let mut visit = visit(&first).await;
        say(&mut visit, &[welcome("s", "k"), tree(), drain(&to)]).await;
        until("the end", &client, || client.failed().is_some()).await;
        let error = client.failed().unwrap();
        assert!(is(&error), "{to}: {error}");
        assert!(heard_nothing(second), "{to} was asked");
        // It is over, for the one before too, and what was shown stays.
        assert!(heard_nothing(first), "it goes on trying");
        assert!(shown(&client) && !client.is_connected() && client.denied().is_none());
        client.send(&Event::Click { target: NodeId::from_key("here") });
        assert_eq!(client.refused(), 1, "what is done now goes nowhere, and says so");
    }
}

#[tokio::test]
async fn only_the_addresses_an_application_named_hear_who_somebody_is() {
    // One that is not named may call its session as the first one's is called.
    for (named, its) in [(true, "s"), (false, "s2"), (false, "s")] {
        let ((first, here), (second, there)) = (listener().await, listener().await);
        let (here, there) = (format!("ws://127.0.0.1:{here}"), format!("ws://127.0.0.1:{there}"));
        let how = LiveConnect::to(&here).signed_in(ada);
        let how = if named { how.instances([format!("{there}/any/path")]) } else { how };
        let client = how.connect().unwrap();
        let mut old = visit(&first).await;
        assert_eq!(old.authorization.as_deref(), Some("Bearer ada"));
        say(&mut old, &[welcome("s", "k"), tree(), drain(&there)]).await;

        let mut new = visit(&second).await;
        let what = [&new.hello["session"], &new.hello["secret"], &new.hello["sealed"]];
        if named {
            assert_eq!(new.authorization.as_deref(), Some("Bearer ada"));
            assert_eq!(what, ["s", "k", "its-state"]);
            continue;
        }
        assert_eq!(new.authorization, None);
        assert_eq!(what, [&Value::Null; 3], "it got what opens the session");

        // What it gave itself it gets back, or a session would be new at each
        // break of the line. The first one's sealed state is not among that,
        // though it gives none itself.
        say(&mut new, &[welcome(its, "k2")]).await;
        let welcomed = || client.is_connected() && client.session().as_deref() == Some(its);
        until("the new session", &client, welcomed).await;
        drop(new);
        let mut again = visit(&second).await;
        assert_eq!((&again.hello["secret"], &again.authorization), (&json!("k2"), &None));
        assert_eq!(again.hello["sealed"], Value::Null, "it got another server's state");

        // And the first hears who it is again, but not of a session that may be
        // somebody else's on that server.
        say(&mut again, &[welcome(its, "k2"), drain(&here)]).await;
        let back = visit(&first).await;
        assert_eq!(back.authorization.as_deref(), Some("Bearer ada"));
        let what = [&back.hello["session"], &back.hello["secret"], &back.hello["sealed"]];
        assert_eq!(what, [&Value::Null; 3], "it was led into another's session");
    }
}

// Every signed-in person would lose the screen at a deploy, as if they had
// been signed out.
#[tokio::test]
async fn an_unnamed_address_that_lets_nobody_in_ends_with_an_error_and_not_the_screen() {
    for by_frame in [false, true] {
        let ((first, here), (second, there)) = (listener().await, listener().await);
        let there = format!("ws://127.0.0.1:{there}");
        let client = LiveClient::connect_as(&format!("ws://127.0.0.1:{here}"), ada).unwrap();
        let mut old = visit(&first).await;
        say(&mut old, &[welcome("s", "k"), tree(), drain(&there)]).await;
        if by_frame {
            let mut new = visit(&second).await;
            say(&mut new, &[json!({ "frame": "denied", "status": 401 })]).await;
            until("the end", &client, || client.failed().is_some()).await;
        } else {
            let (mut stream, _) = soon("the client", second.accept()).await.unwrap();
            let head = head(&mut stream).await;
            assert!(!head.contains("ada"), "{head}");
            let answer = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n";
            stream.write_all(answer).await.unwrap();
            until("the end", &client, || client.failed().is_some()).await;
        }
        let error = client.failed().unwrap();
        assert!(matches!(&error, LiveError::Unnamed { origin } if *origin == there), "{error}");
        assert!(error.to_string().contains("LiveConnect::instances"), "{error}");
        assert!(client.denied().is_none() && shown(&client), "the screen is gone");
    }
}

struct Counter(u32);

impl Component for Counter {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("add", format!("Count {}", self.0))
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Click { .. }));
    }
}

struct CounterApp;

impl LiveApp for CounterApp {
    type Root = Counter;
    fn root(&self, _: Option<Value>) -> Counter {
        Counter(0)
    }
}

/// The cryptography of both sides.
#[expect(
    deprecated,
    reason = "the note is that it has no post-quantum key exchange; these tests stay on this machine"
)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Both sides' TLS, with the test's certificate (`fixtures/tls/README.md`).
fn tls() -> (TlsAcceptor, TlsConnector) {
    let certificate = include_bytes!("fixtures/tls/test-only-certificate.pem");
    let certificate = CertificateDer::from_pem_slice(certificate).unwrap();
    let key = include_bytes!("fixtures/tls/test-only-key.pem");
    let key = PrivateKeyDer::from_pem_slice(key).unwrap();
    let server = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let client = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (TlsAcceptor::from(Arc::new(server)), TlsConnector::from(Arc::new(client)))
}

#[tokio::test]
async fn somebody_signed_in_is_served_over_tls_and_again_after_a_break() {
    let (tcp, port) = listener().await;
    let (acceptor, connector) = tls();
    let live = LiveServer::new(CounterApp, Duration::from_secs(30));
    let (behind, inside) = listener().await;
    tokio::spawn(Arc::clone(&live).serve(behind));
    let (told, mut hears) = tokio::sync::mpsc::unbounded_channel();
    // The deployment: TLS in front of the server.
    tokio::spawn(async move {
        loop {
            let mut stream = acceptor.accept(tcp.accept().await.unwrap().0).await.unwrap();
            let head = head(&mut stream).await;
            let said = head.lines().find_map(|line| line.strip_prefix("authorization: "));
            told.send(said.map(str::to_owned)).unwrap();
            let mut server = TcpStream::connect(("127.0.0.1", inside)).await.unwrap();
            server.write_all(head.as_bytes()).await.unwrap();
            // However it ends, the connection is over.
            tokio::spawn(async move {
                drop(tokio::io::copy_bidirectional(&mut stream, &mut server).await);
            });
        }
    });
    let opened = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&opened);
    // `mqtt.test` is the name in the certificate; there is no such host, so
    // the application's way says where it is.
    let client = LiveConnect::to(&format!("wss://mqtt.test:{port}/live"))
        .over(move |host, port| {
            let connector = connector.clone();
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    // As in a hotel, until somebody has signed in there.
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "another certificate"));
                }
                let stream = TcpStream::connect(("127.0.0.1", port)).await?;
                connector.connect(ServerName::try_from(host).unwrap(), stream).await
            }
        })
        .signed_in(ada)
        .connect()
        .unwrap();
    let shows = |what: &'static str| {
        let client = &client;
        until(what, client, move || format!("{:?}", client.view()).contains(what))
    };
    shows("Count 0").await;
    client.send(&Event::Click { target: NodeId::from_key("add") });
    shows("Count 1").await;
    assert_eq!(hears.recv().await.unwrap().as_deref(), Some("Bearer ada"));
    let session = client.session();

    live.drop_connections();
    assert_eq!(soon("the next", hears.recv()).await.unwrap().as_deref(), Some("Bearer ada"));
    until("the connection", &client, || client.is_connected()).await;
    client.send(&Event::Click { target: NodeId::from_key("add") });
    shows("Count 2").await;
    assert_eq!(client.session(), session, "the same session");
    assert_eq!(opened.load(Ordering::SeqCst), 3, "a stream for each connection");
    assert!(client.failed().is_none());
}

#[tokio::test]
async fn a_way_that_leads_nowhere_ends_the_client_and_is_not_asked_again() {
    for kind in [io::ErrorKind::InvalidInput, io::ErrorKind::Unsupported] {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let client = LiveConnect::to("wss://[::1]:9/live")
            .over(move |host, port| {
                assert_eq!((&*host, port), ("::1", 9), "as a socket takes it");
                count.fetch_add(1, Ordering::SeqCst);
                async move { Err::<TcpStream, _>(io::Error::new(kind, "no such name")) }
            })
            .connect()
            .unwrap();
        until("the end", &client, || client.failed().is_some()).await;
        let error = client.failed().unwrap();
        assert!(matches!(error, LiveError::Stream { .. }), "{error}");
        assert!(error.to_string().contains("no such name"), "{error}");
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }
}

// The rule is about what can never work: a server that is only away is asked
// again, as before.
#[tokio::test]
async fn a_server_that_is_away_is_asked_again() {
    // The port is taken, and nobody listens there yet.
    let server = tokio::net::TcpSocket::new_v4().unwrap();
    server.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = server.local_addr().unwrap().port();
    let client = LiveClient::connect(&format!("ws://localhost:{port}")).unwrap();
    // Once it has been tried in vain, or not yet: it comes either way.
    tokio::task::yield_now().await;
    let server = server.listen(8).unwrap();
    assert_eq!(visit(&server).await.hello["frame"], "hello");
    assert!(client.failed().is_none());
}
