//! What a Live connection may hold of its server (`L9-F4`): one whose client
//! does not read, says nothing, or is replaced gives its place back.
//!
//! The clock is the test's own: it stands while anything runs, and goes on to
//! the next deadline when all wait. (A session is a thread, for which it does
//! not wait: a test that needs what one does stops the clock after that. One
//! stopped before runs from ping to ping meanwhile, and their answers are more
//! frames in a second of the server's than a client may send.)
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::ops::Range;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, Event, Node};
use rustnative_server::{MethodRouter, ServerApp};
use rustnative_sync::live::{LiveApp, LiveClient, LiveServer, MAX_CLIENT_FRAME};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// More than what is between the two ends holds, so that a client that does
/// not read stops the server's write: in memory, and with the system's own
/// buffers.
const LONG: usize = 1 << 20;
const LONGER: usize = 1 << 24;

/// A button that shows how often it was clicked, and a long text.
struct Screen {
    clicks: u32,
    text: String,
    /// A click waits here for the test, if it is to.
    gate: Option<Arc<Mutex<mpsc::Receiver<()>>>>,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: 0, text: String::new(), gate: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let button = Node::button("press", self.clicks.to_string());
        Node::column("screen", [button, Node::label("long", &self.text)])
    }
    fn update(&mut self, _: Event) {
        self.clicks += 1;
        if let Some(gate) = &self.gate {
            // An error: the test let go of it, and nothing waits any more.
            assert!(gate.lock().unwrap().recv().is_err());
        }
    }
}

struct ScreenApp(usize, Option<Arc<Mutex<mpsc::Receiver<()>>>>);

impl LiveApp for ScreenApp {
    type Root = Screen;
    fn root(&self, _: Option<Value>) -> Screen {
        Screen { clicks: 0, text: "x".repeat(self.0), gate: self.1.clone() }
    }
}

type Socket = WebSocketStream<DuplexStream>;

fn server(app: ScreenApp) -> Arc<LiveServer<ScreenApp>> {
    LiveServer::new(app, Duration::from_secs(3600))
}

/// A connection to `server` that has said hello for the session `of` welcomed,
/// or for a new one; and the server's end of it.
async fn connect<A: LiveApp>(server: &Arc<LiveServer<A>>, of: &Value) -> (Socket, JoinHandle<()>) {
    let (near, far) = tokio::io::duplex(1 << 14);
    let server = Arc::clone(server);
    let serving = tokio::spawn(async move { server.accept(far).await });
    let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    client.send(hello(of)).await.unwrap();
    (client, serving)
}

fn hello(of: &Value) -> Message {
    let hello = json!({ "frame": "hello", "session": of["session"], "secret": of["secret"] });
    Message::Text(hello.to_string())
}

/// The next frame of `kind`; a client that reads answers a ping by itself.
async fn next<S>(client: &mut WebSocketStream<S>, kind: &str) -> Value
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        if let Message::Text(text) = client.next().await.expect("it is open").unwrap() {
            let frame: Value = serde_json::from_str(&text).unwrap();
            if frame["frame"] == kind {
                return frame;
            }
        }
    }
}

fn click(sequence: u64, padding: usize) -> Message {
    let event = json!({ "event": "click", "target": "press" });
    let pad = "x".repeat(padding);
    let frame = json!({ "frame": "event", "sequence": sequence, "event": event, "pad": pad });
    Message::Text(frame.to_string())
}

#[tokio::test]
async fn a_client_that_does_not_read_gives_its_place_back() {
    let server = server(ScreenApp(LONG, None));
    let (mut client, serving) = connect(&server, &Value::Null).await;
    next(&mut client, "welcome").await;
    // The first of the tree is here, so its write waits. Only now: a clock
    // that did not wait for the session would run into the unanswered ping.
    client.get_mut().read_u8().await.unwrap();
    tokio::time::pause();
    let ended = tokio::time::timeout(Duration::from_secs(600), serving).await;
    ended.expect("it holds its place for good").unwrap();
    assert_eq!(server.sessions(), 1, "the session waits for it to come back");
    drop(client);
}

/// What the clock of these tests shows: the machine's until it stands still.
fn now() -> Instant {
    Instant::now()
}

/// Holds its place for `seconds`, give or take one, after its client's last
/// word, which came at some time in `heard`: on a busy machine seconds go by
/// until the test's clock stands still.
async fn ends_after(serving: &mut JoinHandle<()>, heard: Range<Instant>, seconds: u64) {
    let early = heard.start + Duration::from_secs(seconds - 1);
    let early = tokio::time::timeout_at(early, &mut *serving).await;
    assert!(early.is_err(), "it ended before {seconds} s");
    let late = heard.end + Duration::from_secs(seconds + 1);
    let ended = tokio::time::timeout_at(late, serving).await;
    ended.unwrap_or_else(|_| panic!("it holds its place after {seconds} s")).unwrap();
}

// In a minute; and as much later as reading what it has not answered takes, at
// 4 KiB a second and counted up to 1 MiB: 256 s, however much it was.
#[tokio::test]
async fn a_client_that_says_nothing_gives_its_place_back() {
    for (text, seconds) in [(0, 60), (LONG, 316), (2 * LONG, 316)] {
        let server = server(ScreenApp(text, None));
        let hello = now();
        let (mut client, mut serving) = connect(&server, &Value::Null).await;
        // It has read everything, so no write waits, and then its network is
        // gone.
        next(&mut client, "shortcuts").await;
        tokio::time::pause();
        ends_after(&mut serving, hello..now(), seconds).await;
        tokio::time::resume();
        assert_eq!(server.sessions(), 1, "the session waits for it to come back");
        drop(client);
    }
}

// What is sent after the ping gives it no more time: a screen that changes by
// itself would keep the place of a client that is gone for good.
#[tokio::test]
async fn what_is_sent_after_a_ping_gives_no_time_to_answer_it() {
    // 64 KiB take 16 s at the slowest.
    let text = 1 << 16;
    let (open, gate) = mpsc::channel();
    let server = server(ScreenApp(text, Some(Arc::new(Mutex::new(gate)))));
    let (mut client, mut serving) = connect(&server, &Value::Null).await;
    next(&mut client, "shortcuts").await;
    // Its last word, which its session deals with once the ping is out.
    let last = now();
    client.send(click(1, 0)).await.unwrap();
    tokio::time::pause();
    let heard = last..now();
    tokio::time::sleep(Duration::from_secs(30)).await;
    tokio::time::resume();
    drop(open);
    // It takes the ping and the next screen, and answers neither.
    client.get_mut().read_exact(&mut vec![0; text]).await.unwrap();
    assert!(!serving.is_finished());
    tokio::time::pause();
    ends_after(&mut serving, heard, 76).await;
    drop(client);
}

#[tokio::test]
async fn a_client_that_only_reads_keeps_its_place() {
    let server = server(ScreenApp(LONG, None));
    let (mut client, serving) = connect(&server, &Value::Null).await;
    next(&mut client, "shortcuts").await;
    tokio::time::pause();
    let mut asked = 0;
    while asked < 100 {
        match client.next().await {
            Some(Ok(Message::Ping(_))) => asked += 1,
            other => panic!("after {asked} pings: {other:?}"),
        }
    }
    tokio::time::resume();
    client.send(click(1, 0)).await.unwrap();
    assert_eq!(next(&mut client, "tree").await["acknowledged"], 1);
    assert!(!serving.is_finished());
}

// The system takes what is written long before a slow line has brought it, and
// the ping waits behind that: a client twice as fast as one must be was cut off,
// and again each time it came back, as it was sent the whole tree anew.
#[tokio::test]
async fn a_client_on_a_slow_line_keeps_its_place() {
    let server = server(ScreenApp(LONG, None));
    // All the server writes is taken at once, and comes at 8 KiB a second.
    let (system, far) = tokio::io::duplex(LONGER);
    let (near, line) = tokio::io::duplex(1 << 14);
    let serving = tokio::spawn(async move { server.accept(far).await });
    let (mut arriving, mut leaving) = tokio::io::split(system);
    let (mut up, mut down) = tokio::io::split(line);
    let upward = tokio::spawn(async move { tokio::io::copy(&mut up, &mut leaving).await });
    let (began, first_bytes) = tokio::sync::oneshot::channel();
    let downward = tokio::spawn(async move {
        let (mut began, mut bytes) = (Some(began), [0; 8192]);
        loop {
            let taken = arriving.read(&mut bytes).await.unwrap();
            if taken == 0 || down.write_all(&bytes[..taken]).await.is_err() {
                break;
            }
            if taken == bytes.len() {
                if let Some(began) = began.take() {
                    began.send(()).unwrap();
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    });
    let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    client.send(hello(&Value::Null)).await.unwrap();
    next(&mut client, "welcome").await;
    // The tree has been written, and only its first bytes are here.
    let reading = tokio::spawn(async move {
        next(&mut client, "shortcuts").await;
        client
    });
    first_bytes.await.unwrap();
    tokio::time::pause();
    let client = reading.await.unwrap();
    assert!(!serving.is_finished(), "it read all along, and was cut off");
    drop(client);
    upward.abort();
    downward.abort();
}

// Each took a place for as long as its write was let wait: with one session a
// client could take them all.
#[tokio::test]
async fn a_connection_that_is_replaced_in_its_write_ends_at_once() {
    let server = server(ScreenApp(LONG, None));
    server.set_max_connections(2);
    // Those whose clients never read the rest, and do not go either.
    let mut gone = Vec::new();
    let (mut before, mut held) = connect(&server, &Value::Null).await;
    let welcome = next(&mut before, "welcome").await;
    for round in 0..20 {
        // The first of its tree is here, so its write waits.
        before.get_mut().read_u8().await.unwrap();
        tokio::time::pause();
        let (mut client, serving) = connect(&server, &welcome).await;
        let again = next(&mut client, "welcome").await;
        assert_eq!(again["session"], welcome["session"], "round {round}");
        let replaced = std::mem::replace(&mut held, serving);
        let ended = tokio::time::timeout(Duration::from_secs(5), replaced).await;
        ended.unwrap_or_else(|_| panic!("round {round}: it is still in its write")).unwrap();
        gone.push(std::mem::replace(&mut before, client));
        tokio::time::resume();
    }
    assert_eq!(server.sessions(), 1);
}

// What a client sends faster than its session deals with it waited for that
// without end, too.
#[tokio::test]
async fn a_client_faster_than_its_session_is_held_up() {
    let (open, gate) = mpsc::channel();
    let server = server(ScreenApp(LONG, Some(Arc::new(Mutex::new(gate)))));
    let (client, serving) = connect(&server, &Value::Null).await;
    let (mut sink, mut stream) = client.split();
    let events = 100;
    let sending = tokio::spawn(async move {
        for sequence in 1..=events {
            sink.send(click(sequence, MAX_CLIENT_FRAME / 2)).await.unwrap();
        }
        sink
    });
    // It reads, so nothing else holds it up.
    let (answered, mut last) = tokio::sync::watch::channel(0);
    let reading = tokio::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            let Message::Text(text) = message else { continue };
            let frame: Value = serde_json::from_str(&text).unwrap();
            if let Some(acknowledged) = frame["acknowledged"].as_u64() {
                answered.send_replace(acknowledged);
            }
        }
    });
    // Whatever the session is at: no ping is due in these ten seconds.
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!sending.is_finished(), "all of it waits in the server");
    tokio::time::resume();
    // The session goes on, and takes everything after all.
    drop(open);
    let _sink = sending.await.unwrap();
    last.wait_for(|last| *last == events).await.unwrap();
    assert!(!serving.is_finished());
    reading.abort();
}

/// Whether the server cut a client off that read up to the first frame of
/// `kind` and then did nothing for ten minutes, on a server's own listener or
/// on that of an application.
async fn is_cut_off_after(kind: &str, mounted: bool) -> bool {
    let server = server(ScreenApp(LONGER, None));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/live", listener.local_addr().unwrap());
    let serving = if mounted {
        let service =
            server.mount::<()>(ServerApp::new(), "/live", MethodRouter::public).into_service();
        tokio::spawn(async move {
            service.serve(listener, std::future::pending()).await.unwrap();
        })
    } else {
        tokio::spawn(server.serve(listener))
    };
    // It takes a message of any size: one it refused would look like an end.
    let any =
        WebSocketConfig { max_message_size: None, max_frame_size: None, ..Default::default() };
    let (mut client, _) =
        tokio_tungstenite::connect_async_with_config(url, Some(any), false).await.unwrap();
    client.send(hello(&Value::Null)).await.unwrap();
    next(&mut client, kind).await;
    if kind == "welcome" {
        // The first of the tree is here, so its write waits.
        let MaybeTlsStream::Plain(socket) = client.get_ref() else { unreachable!() };
        socket.peek(&mut [0]).await.unwrap();
    }
    // Only now: a clock that runs on by itself waits for neither the system
    // nor the session, and would run into the unanswered ping.
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(600)).await;
    // And not while it reads what is left, which the system brings in its own
    // time: a clock that stands would run through the ten seconds at once.
    tokio::time::resume();
    let cut_off = loop {
        match tokio::time::timeout(Duration::from_secs(10), client.next()).await {
            // All of what it did not read was kept for it.
            Ok(Some(Ok(Message::Text(_)))) | Err(_) => break false,
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) => break true,
        }
    };
    serving.abort();
    cut_off
}

#[tokio::test]
async fn both_listeners_cut_a_client_off_that_does_not_read() {
    assert!(is_cut_off_after("welcome", false).await, "on its own listener");
    assert!(is_cut_off_after("welcome", true).await, "on an application's");
}

#[tokio::test]
async fn both_listeners_cut_a_client_off_that_says_nothing() {
    assert!(is_cut_off_after("shortcuts", false).await, "on its own listener");
    assert!(is_cut_off_after("shortcuts", true).await, "on an application's");
}

/// Whether the server closes `connection` without a word: it is one too many.
async fn is_refused(mut connection: TcpStream) -> bool {
    let mut byte = [0];
    let read = tokio::time::timeout(Duration::from_secs(5), connection.read(&mut byte));
    matches!(read.await, Ok(Ok(0) | Err(_)))
}

// The share of one address counted sessions, so sockets that never said hello
// were outside it, and those in their handshake were not counted at all: one
// client could take every place.
#[tokio::test]
async fn one_address_has_a_share_of_the_connections_from_when_they_arrive() {
    let server = server(ScreenApp(0, None));
    server.set_max_connections_per_client(2);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let serving = tokio::spawn(Arc::clone(&server).serve(listener));
    // One that says nothing at all, and one that says no hello.
    let first = TcpStream::connect(at).await.unwrap();
    let second = tokio_tungstenite::connect_async(format!("ws://{at}")).await.unwrap();
    assert!(is_refused(TcpStream::connect(at).await.unwrap()).await, "a third gets in");

    // The rest are served all the same.
    let elsewhere = "192.0.2.7".parse().unwrap();
    let (near, far) = tokio::io::duplex(1 << 14);
    let other = tokio::spawn({
        let server = Arc::clone(&server);
        async move { server.accept_from(far, elsewhere).await }
    });
    let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    client.send(hello(&Value::Null)).await.unwrap();
    next(&mut client, "welcome").await;

    // And one that goes gives its place back.
    drop(first);
    let again = async {
        while tokio_tungstenite::connect_async(format!("ws://{at}")).await.is_err() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), again).await.expect("its place is still taken");
    drop(second);
    serving.abort();
    other.abort();
}

/// Says when its session has ended.
struct Ends(mpsc::Sender<()>);

impl Drop for Ends {
    fn drop(&mut self) {
        // The test may be over.
        self.0.send(()).unwrap_or_default();
    }
}

impl Component for Ends {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made by the test")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("here", "Here")
    }
    fn update(&mut self, _: Event) {}
}

struct EndsApp(Mutex<mpsc::Sender<()>>);

impl LiveApp for EndsApp {
    type Root = Ends;
    fn root(&self, _: Option<Value>) -> Ends {
        Ends(self.0.lock().unwrap().clone())
    }
}

// A session whose client had gone was let go by the next hello, or by asking
// how many there are: without either it kept its tree and its thread for good.
// And one whose connection the application itself gave up was never let go.
#[tokio::test]
async fn a_session_nobody_comes_back_to_ends_with_its_grace_period() {
    let grace = Duration::from_secs(10);
    let (tells, ended) = mpsc::channel();
    let server = LiveServer::new(EndsApp(Mutex::new(tells)), grace);
    let (client, serving) = connect(&server, &Value::Null).await;
    let mut client = Some(client);
    let mut serving = serving;
    let welcome = next(client.as_mut().unwrap(), "welcome").await;
    next(client.as_mut().unwrap(), "tree").await;
    tokio::time::pause();
    // By the client, and by whoever serves it.
    for given_up in [false, true] {
        if given_up {
            serving.abort();
        } else {
            drop(client.take());
        }
        assert_eq!(serving.await.is_err(), given_up);
        // It is still there for one that comes back, and then stays.
        tokio::time::sleep(grace / 2).await;
        let (mut back, by) = connect(&server, &welcome).await;
        assert_eq!(next(&mut back, "welcome").await["session"], welcome["session"]);
        tokio::time::sleep(grace + grace / 2).await;
        // Asked of the server too: its thread may not be at its end yet.
        assert_eq!(server.sessions(), 1, "it is in use; given up before: {given_up}");
        assert_eq!(ended.try_recv(), Err(mpsc::TryRecvError::Empty), "it is in use");
        (client, serving) = (Some(back), by);
    }
    serving.abort();
    assert!(serving.await.unwrap_err().is_cancelled());
    drop(client);
    tokio::time::sleep(grace * 2).await;
    // Its thread is at its end, for which the test's clock does not wait.
    ended.recv_timeout(Duration::from_secs(10)).expect("the session is still held");
}

// Its review: the task that ends them went with its runtime, still noted as
// there, and no session of a later runtime ended by itself.
#[test]
fn a_session_of_a_later_runtime_ends_with_its_grace_period_too() {
    let grace = Duration::from_secs(10);
    let (tells, ended) = mpsc::channel();
    let server = LiveServer::new(EndsApp(Mutex::new(tells)), grace);
    let runtime = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let detach = async || {
        let (mut client, serving) = connect(&server, &Value::Null).await;
        next(&mut client, "tree").await;
        tokio::time::pause();
        drop(client);
        serving.await.unwrap();
    };
    runtime().block_on(async {
        detach().await;
        // The task sleeps when its runtime ends.
        tokio::time::sleep(grace / 2).await;
    });
    assert_eq!(ended.try_recv(), Err(mpsc::TryRecvError::Empty), "it had time left");
    runtime().block_on(async {
        detach().await;
        tokio::time::sleep(grace * 2).await;
    });
    for _ in 0..2 {
        ended.recv_timeout(Duration::from_secs(10)).expect("a session is still held");
    }
}

/// Accepts the next client of `listener`, says that it has it, and shows it a
/// tree; what is left of the connection.
async fn welcomed(listener: &TcpListener) -> WebSocketStream<TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
    socket.next().await.unwrap().unwrap();
    let welcome = json!({ "frame": "welcome", "protocol": 1, "session": "a", "secret": "b" });
    let view = rustnative_core::wire::WireNode::from_node(&Node::label("shown", "There"));
    let tree = json!({ "frame": "tree", "tree": view, "acknowledged": 0, "snapshot": null });
    for frame in [welcome, tree] {
        socket.send(Message::Text(frame.to_string())).await.unwrap();
    }
    socket
}

async fn until(client: &LiveClient, done: impl Fn(&LiveClient) -> bool) {
    loop {
        let (_, changed) = client.now();
        if done(client) {
            return;
        }
        changed.await;
    }
}

/// Has the test's clock go on by a tenth of a second at most when all wait, so
/// that what the system has on its way is there long before a limit is.
fn in_small_steps() -> JoinHandle<()> {
    tokio::time::pause();
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
}

/// Whether `work` is done after more than `least` seconds and within `most`.
async fn is_done_between(least: u64, most: u64, work: impl Future<Output = ()>) -> bool {
    tokio::pin!(work);
    tokio::time::timeout(Duration::from_secs(least), &mut work).await.is_err()
        && tokio::time::timeout(Duration::from_secs(most - least), &mut work).await.is_ok()
}

// Whole-branch review, finding 14: it was connected for good.
#[tokio::test]
async fn a_client_notices_that_its_server_is_gone_without_a_word() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    // It neither reads nor answers from here on.
    let _silent = welcomed(&listener).await;
    until(&client, |client| client.view().is_some()).await;
    let _steps = in_small_steps();
    let gone = until(&client, |client| !client.is_connected());
    assert!(is_done_between(55, 75, gone).await);
    // What was shown stays, and it comes back.
    assert!(client.view().is_some());
    tokio::time::resume();
    let _back = welcomed(&listener).await;
    until(&client, LiveClient::is_connected).await;
}

// Finding 14: a server that is there and answers, though it has nothing to say.
#[tokio::test]
async fn a_client_keeps_a_quiet_server_that_answers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    let mut quiet = welcomed(&listener).await;
    until(&client, |client| client.view().is_some()).await;
    let answering = tokio::spawn(async move { while quiet.next().await.is_some() {} });
    let _steps = in_small_steps();
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(client.is_connected() && !answering.is_finished());
}

// Finding 14: twenty times a second, for as long as the server was full.
#[tokio::test]
async fn a_client_asks_a_full_server_less_and_less() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    let mut asked = 0;
    let full = async {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            // It takes the connection and closes it, as a full server does.
            drop(tokio_tungstenite::accept_async(stream).await);
            asked += 1;
        }
    };
    // At 0, 0.1, 0.3, 0.7 and 1.5 s; a slow machine is later.
    drop(tokio::time::timeout(Duration::from_secs(3), full).await);
    assert!((2..=5).contains(&asked), "asked {asked} times in three seconds");
}

// It took a `404` for the last word: an instance without the route yet, as in a
// rolling deploy.
#[tokio::test]
async fn a_client_asks_again_where_its_address_is_not_there_yet() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut asked = [0; 1024];
    assert!(stream.read(&mut asked).await.unwrap() > 0);
    stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await.unwrap();
    let again = tokio::time::timeout(Duration::from_secs(20), listener.accept());
    again.await.expect("it did not ask again").unwrap();
    assert_eq!(client.denied(), None);
}

// An instance that drains sends whoever comes on, at once: through a load
// balancer, back to itself.
#[tokio::test]
async fn a_client_that_is_sent_in_a_circle_goes_round_less_and_less() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let _client = LiveClient::connect(&url).unwrap();
    let mut asked = 0;
    let circle = async {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let on = json!({
                "frame": "drain", "to": url, "after_ms": 0, "sealed": null, "acknowledged": 0,
            });
            socket.send(Message::Text(on.to_string())).await.unwrap();
            asked += 1;
        }
    };
    drop(tokio::time::timeout(Duration::from_secs(3), circle).await);
    assert!((2..=5).contains(&asked), "sent on {asked} times in three seconds");
}

// Finding 14: nothing limited it.
#[tokio::test]
async fn a_client_gives_up_a_server_that_does_not_answer_its_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    let _silent = listener.accept().await.unwrap();
    let _steps = in_small_steps();
    let again = async { drop(listener.accept().await.unwrap()) };
    assert!(is_done_between(8, 12, again).await);
    assert!(!client.is_connected());
}
