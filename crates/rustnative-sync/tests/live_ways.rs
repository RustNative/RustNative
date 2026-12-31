//! Where a `LiveClient` goes, and what it takes there: nothing in plain text
//! beyond this machine, and who the person is only to the addresses that the
//! application named. Every server is a listener of the test's own.
//!
//! [`ANOTHER`] stands for another machine: the rule goes by what is written,
//! and that is no form of this one it knows, but the system takes it for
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
use rustnative_core::{Component, ComponentTree, Event, Node, NodeId};
use rustnative_sync::live::{
    DrainError, LiveApp, LiveClient, LiveConnect, LiveError, LiveServer, RemoteView,
};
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

// Windows takes no short form of an address.
const ANOTHER: &str = if cfg!(windows) { "localhost." } else { "127.1" };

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

/// Says `frames`, and waits until the client has taken them: it answers the
/// ping behind them.
async fn say_and_wait(visit: &mut Visit<TcpStream>, frames: &[Value]) {
    say(visit, frames).await;
    visit.socket.send(Message::Ping(b"taken".to_vec())).await.unwrap();
    soon("the client to take it", async {
        while !matches!(visit.socket.next().await.unwrap().unwrap(), Message::Pong(_)) {}
    })
    .await;
}

/// The next event of the client: which node, and its number.
async fn event(visit: &mut Visit<TcpStream>) -> (String, u64) {
    soon("an event", async {
        loop {
            let Message::Text(text) = visit.socket.next().await.unwrap().unwrap() else { continue };
            let frame: Value = serde_json::from_str(&text).unwrap();
            if frame["frame"] == "event" {
                let target = frame["event"]["target"].as_str().unwrap().to_owned();
                break (target, frame["sequence"].as_u64().unwrap());
            }
        }
    })
    .await
}

fn click(key: &str) -> Event {
    Event::Click { target: NodeId::from_key(key) }
}

fn sees(client: &LiveClient, text: &str) -> bool {
    format!("{:?}", client.view()).contains(text)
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
    let there = format!("ws://{ANOTHER}:{port}/live?day=1");
    for refused in [LiveClient::connect(&there), LiveClient::connect_as(&there, ada)] {
        let error = refused.err().expect("it is refused");
        assert!(matches!(&error, LiveError::PlainText { host } if host == ANOTHER), "{error}");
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
    let there = format!("ws://{ANOTHER}:{port}");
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

// A server that stops waits until its clients have closed.
#[tokio::test]
async fn who_is_told_to_wait_before_it_goes_on_keeps_no_connection_meanwhile() {
    let (server, port) = listener().await;
    let client = LiveClient::connect(&format!("ws://127.0.0.1:{port}")).unwrap();
    let mut visit = visit(&server).await;
    let mut drain = drain("");
    drain["after_ms"] = json!(3_600_000);
    say(&mut visit, &[welcome("s", "k"), tree(), drain]).await;
    soon("the end of the connection", async {
        while visit.socket.next().await.is_some_and(|frame| frame.is_ok()) {}
    })
    .await;
    assert!(heard_nothing(server), "it did not wait");
    assert!(shown(&client) && client.failed().is_none());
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

/// What was deleted and what was kept, which is its state.
struct Notes {
    done: (u64, u64),
    state: Option<Value>,
}

impl Component for Notes {
    type Props = Option<Value>;
    type Message = ();
    fn new(state: Option<Value>) -> Self {
        let done = state.clone().and_then(|state| serde_json::from_value(state).ok());
        Self { done: done.unwrap_or_default(), state }
    }
    fn props(&self) -> &Option<Value> {
        &self.state
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        let (deleted, kept) = self.done;
        let said = Node::label("said", format!("{deleted} deleted, {kept} kept"));
        Node::column(
            "notes",
            [said, Node::button("delete", "Delete"), Node::button("keep", "Keep")],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("delete") => self.done.0 += 1,
            Event::Click { target } if target == NodeId::from_key("keep") => self.done.1 += 1,
            _ => {}
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.done))
    }
}

struct NotesApp;

impl LiveApp for NotesApp {
    type Root = Notes;
    fn root(&self, state: Option<Value>) -> Notes {
        Notes::new(state)
    }
}

/// An instance of one deployment, and its address.
async fn notes() -> (Arc<LiveServer<NotesApp>>, String) {
    let (listener, port) = listener().await;
    let server = LiveServer::new(NotesApp, Duration::from_secs(30));
    let sealer = rustnative_server::auth::session::Sealer::new(
        &rustnative_server::config::Secret::new([7; 32]),
    );
    server.seal_snapshots(sealer, Duration::from_secs(120));
    tokio::spawn(Arc::clone(&server).serve(listener));
    (server, format!("ws://127.0.0.1:{port}"))
}

// A server that nobody named showed a button of its own under the key of a real
// one, said no word of a session, and sent the client back: the click on it was
// done in the person's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_shown_before_a_welcome_gets_no_click_and_loses_none() {
    let ((old, first), (_new, second)) = (notes().await, notes().await);
    let (between, port) = listener().await;
    let client = LiveConnect::to(&first).instances([second.clone()]).connect().unwrap();
    until("the notes", &client, || sees(&client, "0 deleted, 0 kept")).await;
    // Its picture, in a window of the application's.
    let mut window = ComponentTree::new(RemoteView::new(client.clone()));
    window.pump_tasks();
    let session = client.session();
    // Its operator took it for one of theirs.
    let wrong = format!("ws://127.0.0.1:{port}");
    old.instances([wrong.clone()]).unwrap();
    old.drain(&wrong, Duration::ZERO).unwrap();

    let mut visit = visit(&between).await;
    assert_eq!(visit.hello["session"], Value::Null);
    // Done on the real picture, which is still there: that is not lost.
    client.send(&click("keep"));
    let button = Node::button("delete", "Continue");
    let node = rustnative_core::wire::WireNode::from_node(&button);
    let said =
        json!({ "acknowledged": 9, "snapshot": "its own", "sealed": "its own", "refused": [1] });
    let frame = |kind: &str, more: Value| {
        let mut frame = said.clone();
        frame["frame"] = json!(kind);
        frame.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        frame
    };
    let frames = [
        frame("tree", json!({ "tree": node })),
        frame("acknowledged", json!({})),
        frame("of a later build", json!({})),
        json!({ "frame": "watch", "keys": ["delete"] }),
        json!({ "frame": "focus", "target": "delete", "from": null }),
    ];
    say_and_wait(&mut visit, &frames).await;
    for _ in 0..20 {
        window.pump_tasks();
        assert_eq!(window.take_input_requests(), [], "it moved the keyboard on the real picture");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The person does what they are asked to, if they see it.
    let seen = sees(&client, "Continue");
    if seen {
        client.send(&click("delete"));
    }
    say(&mut visit, &[frame("drain", json!({ "to": second, "after_ms": 0 }))]).await;

    until("the click on the real picture", &client, || sees(&client, "1 kept")).await;
    assert!(sees(&client, "0 deleted"), "a click on another's picture was done in the session");
    assert!(!seen, "a server showed something without a session");
    assert_eq!(client.session(), session, "the session moved with its state");
    assert_eq!((client.undelivered(), client.watched()), (0, Vec::new()));
    assert_ne!(client.snapshot(), Some(json!("its own")));
}

// The mistake is seen by who makes it, and not by those who are sent away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_drains_only_to_an_address_that_it_was_given() {
    let ((old, first), (new, second)) = (notes().await, notes().await);
    let client = LiveConnect::to(&first).instances([second.clone()]).connect().unwrap();
    until("the notes", &client, || sees(&client, "0 deleted, 0 kept")).await;
    client.send(&click("keep"));
    until("the click", &client, || sees(&client, "1 kept")).await;

    let error = old.drain(&second, Duration::ZERO).unwrap_err();
    assert!(matches!(&error, DrainError::Unnamed { origin } if *origin == second), "{error}");
    assert!(error.to_string().contains("LiveServer::instances"), "{error}");
    old.instances([second.clone()]).unwrap();
    for nonsense in [
        "https://127.0.0.1:1",
        "/live",
        "ws://ada:s3cret@127.0.0.1:1",
        " ",
        "ws://127.0.0.1:99999",
        "ws://127.0.0.1:0",
        "ws://127.0.0.1:abc",
    ] {
        assert_eq!(old.instances([nonsense]), Err(DrainError::Address), "{nonsense}");
        let error = old.drain(nonsense, Duration::ZERO).unwrap_err();
        assert_eq!(error, DrainError::Address, "{nonsense}");
        assert!(!error.to_string().contains("s3cret"), "{error}");
    }
    // Another port is another server.
    let other = old.drain("ws://127.0.0.1:1", Duration::ZERO);
    assert_eq!(other, Err(DrainError::Unnamed { origin: "ws://127.0.0.1:1".to_owned() }));
    // Nobody was sent away by any of these.
    client.send(&click("keep"));
    until("another click", &client, || sees(&client, "2 kept")).await;
    assert_eq!((old.sessions(), new.sessions()), (1, 0));

    // The list was not changed by one that is none, and the path is free.
    old.drain(&format!("{second}/at/any/path"), Duration::ZERO).unwrap();
    client.send(&click("keep"));
    until("a click on the other", &client, || sees(&client, "3 kept")).await;
    assert_eq!(new.sessions(), 1);
    soon("the end of the old connection", async {
        while old.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    // Where they are is always a way.
    assert_eq!(new.drain("", Duration::ZERO), Ok(()));
}

/// An instance at `port` that seals for `lifetime`, if it has the key; and what
/// serves it.
async fn notes_at(
    port: u16,
    lifetime: Option<Duration>,
) -> (Arc<LiveServer<NotesApp>>, tokio::task::JoinHandle<()>, u16) {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = LiveServer::new(NotesApp, Duration::from_secs(30));
    if let Some(lifetime) = lifetime {
        let key = rustnative_server::config::Secret::new([7; 32]);
        server.seal_snapshots(rustnative_server::auth::session::Sealer::new(&key), lifetime);
    }
    let task = tokio::spawn({
        let server = Arc::clone(&server);
        async move { server.serve(listener).await }
    });
    (server, task, port)
}

// Found by reading: a drain sent the client the last seal, made when something
// last happened. Who had only read for longer than a seal is good came to the
// other instance with one that had expired, and their state was gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drain_keeps_the_state_of_who_did_nothing_for_longer_than_a_seal_is_good() {
    use rustnative_server::db::Db;
    // Time is what this is about, so this long it takes: all four at once.
    const GOOD: Duration = Duration::from_secs(5);
    let idle_and_drained = |recorded: bool, clicks: bool| async move {
        let what = format!("recorded: {recorded}, a click at the drain: {clicks}");
        let name = format!("live-idle-{clicks}");
        let db = recorded.then(|| Db::memory(&name, 2).unwrap());
        let instance = || async {
            let (listener, port) = listener().await;
            let server = LiveServer::new(NotesApp, Duration::from_secs(30));
            let key = rustnative_server::config::Secret::new([7; 32]);
            let sealer = rustnative_server::auth::session::Sealer::new(&key);
            match &db {
                Some(db) => server.seal_snapshots_once(sealer, GOOD, db.clone()).unwrap(),
                None => server.seal_snapshots(sealer, GOOD),
            }
            tokio::spawn(Arc::clone(&server).serve(listener));
            (server, format!("ws://127.0.0.1:{port}"))
        };
        let ((old, first), (new, second)) = (instance().await, instance().await);
        let client = LiveConnect::to(&first).instances([second.clone()]).connect().unwrap();
        until("the notes", &client, || sees(&client, "0 deleted, 0 kept")).await;
        client.send(&click("keep"));
        until("the click", &client, || sees(&client, "0 deleted, 1 kept")).await;
        let session = client.session();
        tokio::time::sleep(GOOD).await;

        old.instances([second.clone()]).unwrap();
        old.drain(&second, Duration::ZERO).unwrap();
        if !clicks {
            until("the other instance", &client, || new.sessions() == 1).await;
        }
        client.send(&click("delete"));
        let there = || sees(&client, "1 deleted, 1 kept");
        until(&what, &client, || there() || sees(&client, "0 kept")).await;
        assert!(there(), "{what}: the state is gone");
        assert_eq!(client.session(), session, "{what}");
        assert_eq!((client.refused(), new.sessions()), (0, 1), "{what}");
    };
    tokio::join!(
        idle_and_drained(false, false),
        idle_and_drained(false, true),
        idle_and_drained(true, false),
        idle_and_drained(true, true),
    );
}

// What docs/sync.md says of a restart: what was done offline is sent to the
// session it was done in, where that goes on from its seal, and to no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_done_offline_goes_on_after_a_restart_only_with_the_session() {
    let minutes = Duration::from_secs(120);
    // The last: the seal is no longer good when it is needed.
    for (lifetime, goes_on) in [(Some(minutes), true), (None, false), (Some(Duration::ZERO), false)]
    {
        let (before, task, port) = notes_at(0, lifetime).await;
        let client = LiveClient::connect(&format!("ws://127.0.0.1:{port}")).unwrap();
        until("the notes", &client, || sees(&client, "0 deleted, 0 kept")).await;
        client.send(&click("keep"));
        until("the click", &client, || sees(&client, "0 deleted, 1 kept")).await;
        let session = client.session();
        task.abort();
        drop(task.await);
        before.drop_connections();
        client.send(&click("keep"));
        client.send(&click("delete"));

        let (_after, ..) = notes_at(port, lifetime).await;
        let there = if goes_on { "1 deleted, 2 kept" } else { "0 deleted, 0 kept" };
        until("the notes after it", &client, || sees(&client, there)).await;
        assert_eq!(client.session() == session, goes_on, "{lifetime:?}");
        // And nothing of it comes later.
        client.send(&click("keep"));
        let then = if goes_on { "1 deleted, 3 kept" } else { "0 deleted, 1 kept" };
        until("one more click", &client, || sees(&client, then)).await;
        assert_eq!(client.refused(), 0, "{lifetime:?}: nobody is told");
    }
}

// The session before was gone, and what it showed is on the screen until the
// next one says something.
#[tokio::test]
async fn what_is_done_on_the_screen_of_a_session_that_is_over_is_not_done_to_the_next() {
    let (server, port) = listener().await;
    let client = LiveClient::connect(&format!("ws://127.0.0.1:{port}")).unwrap();
    let mut before = visit(&server).await;
    let mut answered = tree();
    // More than was ever done, which is no word on the next session's events.
    answered["acknowledged"] = json!(1000);
    say_and_wait(&mut before, &[welcome("s", "k"), answered]).await;
    drop(before);

    let mut next = visit(&server).await;
    say_and_wait(&mut next, &[welcome("s2", "k2")]).await;
    assert!(shown(&client), "the screen is gone");
    client.send(&click("here"));
    assert_eq!(client.refused(), 1, "it goes nowhere, and says so");

    let node = rustnative_core::wire::WireNode::from_node(&Node::button("there", "The next"));
    let acknowledged = json!({ "frame": "acknowledged", "acknowledged": 0, "snapshot": null,
                               "sealed": null, "refused": [] });
    let mut shows = acknowledged.clone();
    (shows["frame"], shows["tree"]) = (json!("tree"), json!(node));
    say_and_wait(&mut next, &[shows]).await;
    client.send(&click("there"));
    let (target, sequence) = event(&mut next).await;
    assert!(target.ends_with("there"), "a click on the screen before went to {target}");
    // Not answered yet, so the next connection of the session has it again.
    say_and_wait(&mut next, &[acknowledged]).await;
    drop(next);
    let mut again = visit(&server).await;
    say(&mut again, &[welcome("s2", "k2")]).await;
    assert_eq!(event(&mut again).await, (target, sequence), "it was lost");
    assert_eq!(client.refused(), 1);
}

// Found in review: the range a list shows was refused with the clicks, and as it
// is said once, the next session never heard where the person had scrolled to.
#[tokio::test]
async fn what_a_list_shows_is_told_to_the_next_session_before_its_first_screen() {
    let shows = |list: &str| Event::VisibleRangeChanged {
        target: NodeId::from_key(list),
        range: rustnative_core::VirtualRange { first: 40, last_exclusive: 62 },
    };
    let (server, port) = listener().await;
    let client = LiveClient::connect(&format!("ws://127.0.0.1:{port}")).unwrap();
    let mut before = visit(&server).await;
    say_and_wait(&mut before, &[welcome("s", "k"), tree()]).await;
    drop(before);

    let mut next = visit(&server).await;
    // Nobody has said yet whose it is: it was for the session before.
    client.send(&shows("early"));
    say(&mut next, &[welcome("s2", "k2")]).await;
    next.socket.send(Message::Ping(b"taken".to_vec())).await.unwrap();
    soon("the client to take it", async {
        loop {
            match next.socket.next().await.unwrap().unwrap() {
                Message::Pong(_) => break,
                Message::Text(text) => assert!(!text.contains("early"), "{text}"),
                _ => {}
            }
        }
    })
    .await;
    assert!(shown(&client), "the screen is gone");
    client.send(&click("here"));
    client.send(&shows("rows"));
    let (target, _) = event(&mut next).await;
    assert!(target.ends_with("rows"), "{target} went to the next session");
    assert_eq!(client.refused(), 1, "the click, and nothing else");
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
