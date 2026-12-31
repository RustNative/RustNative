//! What live sessions leave in the error log while their database is away (the
//! log is the process's: each test looks for lines of its own only).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, Event, Node};
use rustnative_server::auth::session::Sealer;
use rustnative_server::config::Secret;
use rustnative_server::db::Db;
use rustnative_sync::live::{LiveApp, LiveClient, LiveConnect, LiveServer};
use serde_json::{Value, json};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

struct Button;

impl Component for Button {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("press", "Press")
    }
    fn update(&mut self, _: Event) {}
    fn inspect(&self) -> Option<Value> {
        Some(json!("a button"))
    }
}

struct ButtonApp;

impl LiveApp for ButtonApp {
    type Root = Button;
    fn root(&self, _: Option<Value>) -> Button {
        Button
    }
}

/// How long [`visit`] waits: a server that never closes is a failure, and not
/// a run without an end.
const LIMIT: Duration = Duration::from_secs(20);

/// Says `hello` to `server`, and then clicks if it is to; every frame until
/// the server closes, or the first with a seal.
async fn visit(server: &Arc<LiveServer<ButtonApp>>, hello: Value, click: bool) -> Vec<Value> {
    let (near, far) = tokio::io::duplex(1 << 16);
    let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let server = Arc::clone(server);
    let serving = tokio::spawn(async move { server.accept(far).await });
    client.send(Message::Text(hello.to_string())).await.unwrap();
    if click {
        let event = json!({ "event": "click", "target": "press" });
        let frame = json!({ "frame": "event", "sequence": 1, "event": event });
        client.send(Message::Text(frame.to_string())).await.unwrap();
    }
    let mut frames = Vec::new();
    let reading = async {
        while let Some(Ok(Message::Text(text))) = client.next().await {
            frames.push(serde_json::from_str::<Value>(&text).unwrap());
            if !click && frames.last().unwrap()["sealed"].is_string() {
                break;
            }
        }
    };
    let ended = tokio::time::timeout(LIMIT, reading).await.is_ok();
    let what = if click { "the server to close" } else { "a frame with a seal, or the end" };
    assert!(ended, "waited {LIMIT:?} for {what}; it had sent {frames:?}");
    drop(client);
    let Ok(done) = tokio::time::timeout(LIMIT, serving).await else {
        panic!("waited {LIMIT:?} for the server to be done with a client that has gone");
    };
    done.unwrap();
    frames
}

// U51 R5: a client tries again 50 ms after it was closed, and each try wrote
// a line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clients_that_try_again_and_again_do_not_fill_the_log() {
    rustnative_core::log::set_error_log(write);
    let db = Db::memory("live-log", 2).unwrap();
    let instance = || {
        let server = LiveServer::new(ButtonApp, Duration::from_secs(30));
        let sealer = Sealer::new(&Secret::new([7; 32]));
        server.seal_snapshots_once(sealer, Duration::from_secs(120), db.clone()).unwrap();
        server
    };
    let frames = visit(&instance(), json!({ "frame": "hello", "session": null }), false).await;
    let (welcome, tree) = (&frames[0], frames.last().unwrap());
    let hello = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
        "sealed": tree["sealed"],
    });
    let second = instance();
    visit(&second, hello.clone(), false).await;
    db.blocking_writer().unwrap().execute_batch("DROP TABLE _live_seals").unwrap();
    for _ in 0..5 {
        let frames = visit(&second, hello.clone(), true).await;
        assert!(frames.iter().all(|frame| frame["acknowledged"].as_u64().unwrap_or(0) == 0));
    }
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let said = lines.iter().filter(|line| line.contains("takes no event before")).count();
    assert_eq!(said, 1, "{lines:?}");
}

// A server that a deploy sends the client on to, and that the application did
// not name, and a way that fails again and again.
#[tokio::test]
async fn where_a_client_goes_unknown_and_why_it_cannot_go_are_said_once() {
    rustnative_core::log::set_error_log(write);
    let said = |what: &str| {
        let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().filter(|line| line.contains(what)).cloned().collect::<Vec<_>>()
    };
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = format!("ws://{}", second.local_addr().unwrap());
    let who = || vec![("cookie".to_owned(), "s3cret-cookie".to_owned())];
    let client = LiveClient::connect_as(&format!("ws://{}", first.local_addr().unwrap()), who);
    let client = client.unwrap();
    let next = async |listener: &tokio::net::TcpListener, to: Option<&str>| {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.next().await.unwrap().unwrap();
        let protocol = rustnative_sync::live::LIVE_PROTOCOL;
        let mut frames = vec![json!({
            "frame": "welcome", "protocol": protocol, "session": "s", "secret": "s3cret-key",
        })];
        frames.extend(to.map(|to| {
            json!({
                "frame": "drain", "to": to, "after_ms": 0, "sealed": null, "acknowledged": 0,
                "refused": [],
            })
        }));
        for frame in frames {
            socket.send(Message::Text(frame.to_string())).await.unwrap();
        }
        socket
    };
    let all = async {
        next(&first, Some(&format!("{there}/a?token=s3cret-query"))).await;
        // Its line breaks, and it sends the client to itself.
        next(&second, None).await;
        next(&second, Some(&there)).await;
        next(&second, None).await
    };
    let last = tokio::time::timeout(LIMIT, all).await.expect("it came each time");
    let lines = said(&there);
    assert!(matches!(&lines[..], [line] if line.contains("LiveConnect::instances")), "{lines:?}");
    assert!(!lines[0].contains("s3cret"), "{lines:?}");
    drop((client, last));

    let (asked, mut asks) = tokio::sync::mpsc::unbounded_channel();
    let client = LiveConnect::to("wss://hotel.test")
        .over(move |_, _| {
            asked.send(()).unwrap();
            async { Err::<tokio::net::TcpStream, _>(std::io::Error::other("not its certificate")) }
        })
        .connect()
        .unwrap();
    for _ in 0..4 {
        tokio::time::timeout(LIMIT, asks.recv()).await.expect("it is asked again").unwrap();
    }
    let lines = said("wss://hotel.test:443");
    assert!(matches!(&lines[..], [line] if line.contains("not its certificate")), "{lines:?}");
    assert!(client.failed().is_none());
}

// U51 re-review 4: as above, for a client whose seal could not be looked up,
// also one that was sent away at the ceiling.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seals_that_cannot_be_looked_up_do_not_fill_the_log() {
    rustnative_core::log::set_error_log(write);
    let db = Db::memory("live-log-asked", 2).unwrap();
    let instance = || {
        let server = LiveServer::new(ButtonApp, Duration::from_secs(30));
        let sealer = Sealer::new(&Secret::new([7; 32]));
        server.seal_snapshots_once(sealer, Duration::from_secs(120), db.clone()).unwrap();
        server
    };
    let said = |what: &str| {
        let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().filter(|line| line.contains(what)).count()
    };
    let frames = visit(&instance(), json!({ "frame": "hello", "session": null }), false).await;
    let (welcome, tree) = (&frames[0], frames.last().unwrap());
    let hello = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
        "sealed": tree["sealed"],
    });
    let second = instance();
    db.blocking_writer().unwrap().execute_batch("DROP TABLE _live_seals").unwrap();
    second.set_max_sessions(0);
    for _ in 0..5 {
        assert_eq!(visit(&second, hello.clone(), false).await, [] as [Value; 0]);
    }
    assert_eq!(said("starts again without its state"), 0, "nothing started at the ceiling");
    assert_eq!(said("is to try again"), 1, "the client was sent away");
    second.set_max_sessions(5);
    for _ in 0..5 {
        assert_ne!(visit(&second, hello.clone(), false).await[0]["session"], welcome["session"]);
    }
    assert_eq!(said("starts again without its state"), 1, "a line for each try");
}
