//! How a `LiveServer` ends a connection: what it said last arrives, whatever
//! the client sends meanwhile, and no client holds it for long.
//!
//! A connection that is closed with something of the client's unread, or that
//! something arrives at once it is closed, is reset. Windows throws away then
//! what the client has received and not read yet; Linux and macOS keep it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, Event, Node, NodeId};
use rustnative_server::security::Security;
use rustnative_server::{MethodRouter, ServerApp};
use rustnative_sync::live::{LIVE_PROTOCOL, LiveApp, LiveClient, LiveConnect, LiveServer};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;

async fn soon<T>(what: &str, work: impl Future<Output = T>) -> T {
    const SOON: Duration = Duration::from_secs(20);
    let Ok(done) = tokio::time::timeout(SOON, work).await else {
        panic!("waited {SOON:?} for {what}");
    };
    done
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
        Node::column("root", [Node::button("add", format!("{} so far", self.0))])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 += 1;
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.0))
    }
}

struct App;

impl LiveApp for App {
    type Root = Counter;
    fn root(&self, state: Option<Value>) -> Counter {
        let count = state.and_then(|state| u32::try_from(state.as_u64()?).ok());
        Counter(count.unwrap_or(0))
    }
}

fn server() -> Arc<LiveServer<App>> {
    waiting(Duration::from_secs(30))
}

/// One whose sessions wait for `grace` for a client that is gone.
fn waiting(grace: Duration) -> Arc<LiveServer<App>> {
    let server = LiveServer::new(App, grace);
    let key = rustnative_server::config::Secret::new([7; 32]);
    let sealer = rustnative_server::auth::session::Sealer::new(&key);
    server.seal_snapshots(sealer, Duration::from_secs(120));
    server
}

/// What a test sees of the server's end of a connection.
#[derive(Clone, Copy, Default, Debug)]
struct Seen {
    /// Something of the client's has arrived that the server cannot read.
    lies: bool,
    /// The server has said that it closes.
    closes: bool,
    /// The server has let the socket go.
    gone: bool,
}

/// The server's end of a connection. What arrives while `held` stays in the
/// system, unread, as it does while the server is at something else.
struct End {
    io: Option<TcpStream>,
    seen: watch::Sender<Seen>,
    held: Held,
}

/// Whether nothing is read, and who waits for that to be over.
type Held = Arc<Mutex<(bool, Option<Waker>)>>;

impl AsyncRead for End {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let mut held = this.held.lock().unwrap();
        if held.0 {
            held.1 = Some(cx.waker().clone());
            let mut byte = [0];
            let Some(io) = &mut this.io else { return Poll::Pending };
            if ready!(io.poll_peek(cx, &mut ReadBuf::new(&mut byte)))? > 0 {
                this.seen.send_modify(|seen| seen.lies = true);
            }
            return Poll::Pending;
        }
        // Under the lock: once a test holds, nothing more is read.
        Pin::new(this.io.as_mut().expect("it is there until this is dropped")).poll_read(cx, buf)
    }
}

impl AsyncWrite for End {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = ready!(this.io().poll_write(cx, bytes))?;
        // Each frame is written by itself; this is a close frame's first byte.
        if bytes.first() == Some(&0x88) {
            this.seen.send_modify(|seen| seen.closes = true);
        }
        Poll::Ready(Ok(written))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().io().poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().io().poll_shutdown(cx)
    }
}

impl Drop for End {
    fn drop(&mut self) {
        // It is let go before that is said.
        self.io = None;
        self.seen.send_modify(|seen| seen.gone = true);
    }
}

impl End {
    fn io(&mut self) -> Pin<&mut TcpStream> {
        Pin::new(self.io.as_mut().expect("it is there until this is dropped"))
    }
}

/// One connection of the server's, for a test.
struct Watched {
    seen: watch::Receiver<Seen>,
    held: Held,
}

impl Watched {
    /// Nothing that arrives is read from now on.
    fn hold(&self) {
        self.held.lock().unwrap().0 = true;
    }

    fn release(&self) {
        let waker = {
            let mut held = self.held.lock().unwrap();
            held.0 = false;
            held.1.take()
        };
        waker.into_iter().for_each(Waker::wake);
    }

    async fn until(&mut self, what: &str, is: impl FnMut(&Seen) -> bool) -> Seen {
        *soon(what, self.seen.wait_for(is)).await.unwrap()
    }
}

/// Serves `server` at an address, and says of each connection.
async fn served(server: Arc<LiveServer<App>>) -> (String, mpsc::UnboundedReceiver<Watched>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (say, connections) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            if tokio_tungstenite::accept_async(&mut stream).await.is_err() {
                continue;
            }
            let (seen, seen_by_the_test) = watch::channel(Seen::default());
            let held = Held::default();
            let end = End { io: Some(stream), seen, held: Arc::clone(&held) };
            // The test may be over.
            drop(say.send(Watched { seen: seen_by_the_test, held }));
            let server = Arc::clone(&server);
            tokio::spawn(async move { server.accept(end).await });
        }
    });
    (url, connections)
}

type Socket = WebSocketStream<TcpStream>;

/// A client of the test's own, which has said `hello`.
async fn socket(url: &str, hello: Value) -> Socket {
    let stream = TcpStream::connect(url.trim_start_matches("ws://")).await.unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async(url, stream).await.unwrap();
    socket.send(Message::Text(hello.to_string())).await.unwrap();
    socket
}

fn hello() -> Value {
    json!({ "frame": "hello", "protocol": LIVE_PROTOCOL, "session": null })
}

fn click(sequence: u64) -> Message {
    let event = json!({ "event": "click", "target": "add" });
    let frame = json!({ "frame": "event", "sequence": sequence, "event": event });
    Message::Text(frame.to_string())
}

/// What `socket` hears until a frame of the kind `last`, or until its end: the
/// kinds of the frames, and how it ended.
async fn heard<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    last: &str,
) -> Vec<String> {
    let mut heard = Vec::new();
    while heard.last().is_none_or(|kind| kind != last) {
        heard.push(match soon("the server", socket.next()).await {
            Some(Ok(Message::Text(text))) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                let sealed = if frame["sealed"].is_string() { " and a seal" } else { "" };
                format!("{}{sealed}", frame["frame"].as_str().unwrap())
            }
            Some(Ok(Message::Close(_))) => "close".to_owned(),
            Some(Ok(_)) => continue,
            Some(Err(error)) => format!("an error: {error}"),
            None => {
                heard.push("the end".to_owned());
                break;
            }
        });
    }
    heard
}

/// Sends until that fails: whatever the system does with the word of a peer
/// that has gone, it has done then.
async fn until_it_is_told(socket: &mut Socket) {
    soon("a write that fails", async {
        while socket.send(Message::Ping(Vec::new())).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

// Found on Windows: who clicked as the server drained could lose what they had
// done before. The server closed at once, with the click unread or before it
// came, and that reset the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_said_last_arrives_whatever_the_client_sends_meanwhile() {
    let mut all = Vec::new();
    for before in [true, false] {
        let server = server();
        let (url, mut connections) = served(Arc::clone(&server)).await;
        let mut socket = socket(&url, hello()).await;
        let mut end = soon("the connection", connections.recv()).await.unwrap();
        assert_eq!(heard(&mut socket, "tree and a seal").await.last().unwrap(), "tree and a seal");
        if before {
            end.hold();
            socket.send(click(1)).await.unwrap();
            end.until("the click", |seen| seen.lies).await;
        }
        server.drain("", Duration::ZERO).unwrap();
        let seen = end.until("the end", |seen| seen.closes || seen.gone).await;
        end.release();
        if !before {
            // Of a connection that is no more, this may say so already.
            drop(socket.send(click(1)).await);
        }
        if seen.gone {
            until_it_is_told(&mut socket).await;
        }
        all.push((before, heard(&mut socket, "the end").await));
        drop(socket);
        end.until("the server lets go", |seen| seen.gone).await;
    }
    for (before, heard) in &all {
        let last: Vec<_> = heard.iter().skip_while(|kind| !kind.starts_with("drain")).collect();
        assert_eq!(
            last,
            ["drain and a seal", "close", "the end"],
            "a click {} the server closed: of both {all:?}",
            if *before { "lay unread as" } else { "came once" }
        );
    }
}

// The same with the client of an application. It runs only where the test lets
// it, so what the system has thrown away by then, it does not see.
#[test]
fn a_client_that_clicks_at_a_drain_is_sent_on_and_the_click_is_done_once() {
    let theirs = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let its_own = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (old, new) = (server(), server());
    let (first, mut connections) = theirs.block_on(served(Arc::clone(&old)));
    let (second, _others) = theirs.block_on(served(Arc::clone(&new)));
    old.instances([second.clone()]).unwrap();
    let (client, mut end) = its_own.block_on(async {
        let client = LiveConnect::to(&first).instances([second.clone()]).connect().unwrap();
        until(&client, "0 so far").await;
        client.send(&press());
        until(&client, "1 so far").await;
        (client, soon("the connection", connections.recv()).await.unwrap())
    });
    end.hold();
    client.send(&press());
    its_own.block_on(end.until("the click", |seen| seen.lies));

    // The client stands still.
    old.drain(&second, Duration::ZERO).unwrap();
    theirs.block_on(async {
        end.until("the end", |seen| seen.closes || seen.gone).await;
        // What was sent before this has arrived.
        let mut after = socket(&second, hello()).await;
        heard(&mut after, "tree and a seal").await;
    });
    end.release();

    its_own.block_on(async {
        until(&client, "2 so far").await;
        client.send(&press());
        until(&client, "3 so far").await;
    });
    assert_eq!(client.refused(), 0);
    let again = connections.try_recv().is_ok();
    assert!(!again, "it came back to the server that drained: it never heard where to go");
}

fn press() -> Event {
    Event::Click { target: NodeId::from_key("add") }
}

async fn until(client: &LiveClient, text: &str) {
    soon(text, async {
        loop {
            let (_, changed) = client.now();
            if format!("{:?}", client.view()).contains(text) {
                break;
            }
            changed.await;
        }
    })
    .await;
}

// A hello is answered so too: by a server of another build, and by one that
// has drained.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_is_only_sent_on_hears_so_whatever_they_send_meanwhile() {
    for (drained, kind) in [(false, "outdated"), (true, "drain")] {
        let server = server();
        let (url, mut connections) = served(Arc::clone(&server)).await;
        let mut hello = hello();
        if drained {
            server.drain("", Duration::ZERO).unwrap();
        } else {
            hello["protocol"] = json!(LIVE_PROTOCOL + 1);
        }
        let mut socket = socket(&url, hello).await;
        let mut end = soon("the connection", connections.recv()).await.unwrap();
        let seen = end.until("the end", |seen| seen.closes || seen.gone).await;
        // Of a connection that is no more, this may say so already.
        drop(socket.send(click(1)).await);
        if seen.gone {
            until_it_is_told(&mut socket).await;
        }
        assert_eq!(heard(&mut socket, "the end").await, [kind, "close", "the end"]);
        end.until("the server lets go", |seen| seen.gone).await;
    }
}

type Pipe = WebSocketStream<DuplexStream>;

/// What the clock of these tests shows: the machine's until it stands still.
fn now() -> Instant {
    Instant::now()
}

/// A connection in memory that shows the session, and the server's end of it,
/// which gives the time it was let go.
async fn piped(server: &Arc<LiveServer<App>>) -> (Pipe, JoinHandle<Instant>) {
    let (mine, theirs) = tokio::io::duplex(64 * 1024);
    let server = Arc::clone(server);
    let end = tokio::spawn(async move {
        server.accept(theirs).await;
        now()
    });
    let mut pipe = WebSocketStream::from_raw_socket(mine, Role::Client, None).await;
    pipe.send(Message::Text(hello().to_string())).await.unwrap();
    heard(&mut pipe, "tree and a seal").await;
    (pipe, end)
}

// The clock stands until everybody has heard the server, and then goes as fast
// as there is nothing to do.
#[tokio::test]
async fn no_client_holds_a_drained_server_and_many_no_longer_than_one() {
    const LONGEST: Duration = Duration::from_secs(10);
    let server = server();
    let (mut leaves, mut stay, mut sends) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..20 {
        for some in [&mut leaves, &mut stay, &mut sends] {
            some.push(piped(&server).await);
        }
    }
    server.drain("", Duration::from_secs(60)).unwrap();
    for (pipe, _) in leaves.iter_mut().chain(&mut stay).chain(&mut sends) {
        assert_eq!(heard(pipe, "close").await.last().unwrap(), "close");
    }
    assert!(stay.iter().all(|(_, end)| !end.is_finished()), "it did not wait for the client");
    assert_eq!(server.sessions(), 60, "who stops at 0 stops before they have heard");
    tokio::time::pause();
    let start = now();
    for (pipe, end) in leaves {
        drop(pipe);
        let took = end.await.unwrap().saturating_duration_since(start);
        assert!(took < Duration::from_secs(1), "one that has left was waited for: {took:?}");
    }
    let mut sending = Vec::new();
    let mut ends = Vec::new();
    for (mut pipe, end) in sends {
        // The bytes of a click: this client takes no notice of the close frame.
        let click = click(1).into_data();
        let length = 0x80 | u8::try_from(click.len()).unwrap();
        let bytes = [&[0x81, length, 0, 0, 0, 0], &*click].concat();
        sending.push(tokio::spawn(async move {
            while pipe.get_mut().write_all(&bytes).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
        ends.push(end);
    }
    let mut pipes = Vec::new();
    for (pipe, end) in stay {
        pipes.push(pipe);
        ends.push(end);
    }
    for end in ends {
        let took = end.await.unwrap().saturating_duration_since(start);
        assert!(took <= LONGEST + Duration::from_secs(1), "it held the server for {took:?}");
    }
    for sending in sending {
        sending.await.unwrap();
    }
    assert_eq!(server.sessions(), 0);
}

// Its client may be back before the connection has ended.
#[tokio::test]
async fn a_session_is_let_go_before_its_client_is_waited_for() {
    let server = waiting(Duration::from_millis(20));
    let (mut pipe, end) = piped(&server).await;
    // No client counts that far, so the session closes the connection.
    pipe.send(click(u64::MAX)).await.unwrap();
    assert_eq!(heard(&mut pipe, "close").await.last().unwrap(), "close");
    soon("the end of the session", async {
        while server.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(!end.is_finished(), "it went with the connection only");
}

/// An application with `server` at `/`, which waits for `grace` at most when
/// it stops: its address, what stops it, and its end.
async fn applied(
    server: &Arc<LiveServer<App>>,
    grace: Duration,
) -> (String, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let security = Security { shutdown_grace: grace, ..Security::default() };
    let app = server.mount::<()>(ServerApp::new().security(security), "/", MethodRouter::public);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (stop, told) = oneshot::channel();
    let stopped = tokio::spawn(app.into_service().serve(listener, async {
        drop(told.await);
    }));
    (url, stop, stopped)
}

const NEVER: Duration = Duration::from_secs(3600);

// As a deploy does it. The process is gone as soon as the application has
// stopped, and its connections with it.
#[test]
fn an_application_that_stops_right_after_a_drain_is_heard_to_the_end() {
    let theirs = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let its_own = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let server = server();
    let (url, stop, stopped) = theirs.block_on(applied(&server, NEVER));
    let mut socket = its_own.block_on(async {
        let mut socket = socket(&url, hello()).await;
        heard(&mut socket, "tree and a seal").await;
        socket
    });
    server.drain("", Duration::ZERO).unwrap();
    stop.send(()).unwrap();
    let (say, gone) = std::sync::mpsc::channel();
    let process = std::thread::spawn(move || {
        theirs.block_on(stopped).unwrap().unwrap();
        drop(theirs);
        say.send(()).unwrap();
    });
    // The client stands still, and clicks before it has heard anything.
    let early = gone.recv_timeout(Duration::from_millis(300)).is_ok();
    its_own.block_on(async {
        // Of a connection that is no more, this may say so already.
        drop(socket.send(click(1)).await);
        if early {
            until_it_is_told(&mut socket).await;
        }
        let heard = heard(&mut socket, "the end").await;
        let last: Vec<_> = heard.iter().skip_while(|kind| !kind.starts_with("drain")).collect();
        assert_eq!(last, ["drain and a seal", "close", "the end"], "{heard:?}");
    });
    assert!(!early, "it stopped before its client had heard");
    gone.recv_timeout(Duration::from_secs(20)).expect("it waits for nobody any more");
    process.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drained_application_that_nobody_is_connected_to_stops_at_once() {
    let server = server();
    let (url, stop, stopped) = applied(&server, NEVER).await;
    // Its session waits for somebody who has gone.
    let mut gone = socket(&url, hello()).await;
    heard(&mut gone, "tree and a seal").await;
    drop(gone);
    server.drain("", NEVER).unwrap();
    stop.send(()).unwrap();
    soon("the end", stopped).await.unwrap().unwrap();
    assert_eq!(server.sessions(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clients_that_never_close_hold_an_application_no_longer_than_it_waits_for_anybody() {
    let server = server();
    let (url, stop, stopped) = applied(&server, Duration::from_millis(200)).await;
    let mut all = Vec::new();
    for _ in 0..20 {
        let mut socket = socket(&url, hello()).await;
        heard(&mut socket, "tree and a seal").await;
        all.push(socket);
    }
    server.drain("", Duration::ZERO).unwrap();
    stop.send(()).unwrap();
    // One after another they would take longer, and so would the first alone.
    let ended = tokio::time::timeout(Duration::from_secs(5), stopped).await;
    ended.expect("it waits for them").unwrap().unwrap();
    drop(all);
}

// It stands for a network that fails: that takes leave of nobody either.
#[tokio::test]
async fn connections_that_are_dropped_end_at_once() {
    let server = server();
    let (mut pipe, end) = piped(&server).await;
    tokio::time::pause();
    let start = now();
    server.drop_connections();
    let took = end.await.unwrap().saturating_duration_since(start);
    assert!(took < Duration::from_secs(1), "it took {took:?}");
    let heard = heard(&mut pipe, "the end").await;
    assert!(!heard.contains(&"close".to_owned()), "{heard:?}");
}
