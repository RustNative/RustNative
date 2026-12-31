//! What a person did last is done, also when they leave right after it: the
//! tasks that their click began outlive the connection, for as long as the
//! session of a lost one would wait.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, ComponentContext, Event, Node, NodeId};
use rustnative_server::{MethodRouter, RequestContext, ServerApp, ServerError};
use rustnative_sync::live::{LIVE_PROTOCOL, LiveApp, LiveClient, LiveServer};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Puts a line of the error log, which is the process's, where a test sees it.
fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

const SOON: Duration = Duration::from_secs(20);
const NEVER: Duration = Duration::from_secs(3600);

/// What the test sees of every session, and holds back.
#[derive(Clone)]
struct Desk {
    /// Nothing is saved before this is `true`.
    open: Arc<watch::Sender<bool>>,
    /// How many saves began, and how many were done.
    begun: Arc<AtomicUsize>,
    saved: Arc<AtomicUsize>,
}

/// Saves at a click, which takes a while, and has a clock.
struct Form {
    desk: Desk,
    save: bool,
    saved: usize,
    seconds: u64,
}

enum Heard {
    Second,
    Saved,
}

impl Component for Form {
    type Props = ();
    type Message = Heard;
    fn new((): ()) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let shown = format!("{} saved", self.saved);
        let buttons = ["save", "look"].map(|key| Node::button(key, key));
        let field = Node::text_input("name", "");
        Node::column("form", [Node::label("shown", shown), field, Node::row("buttons", buttons)])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Heard>) -> Node {
        context.effect("clock", self.seconds, |effect| {
            let second = effect.sleep(Duration::from_millis(5));
            effect.spawn(async move {
                second.await;
                Heard::Second
            });
            Box::new(|| {})
        });
        if std::mem::take(&mut self.save) {
            let desk = self.desk.clone();
            context.spawn(async move {
                let mut open = desk.open.subscribe();
                desk.begun.fetch_add(1, Ordering::SeqCst);
                open.wait_for(|open| *open).await.unwrap();
                desk.saved.fetch_add(1, Ordering::SeqCst);
                Heard::Saved
            });
        }
        self.view()
    }
    fn message(&mut self, heard: Heard) {
        match heard {
            Heard::Second => self.seconds += 1,
            Heard::Saved => self.saved += 1,
        }
    }
    fn update(&mut self, event: Event) {
        self.save |= event.target() == Some(NodeId::from_key("save"))
            || event == Event::FocusLost { target: NodeId::from_key("name") };
    }
}

struct FormApp(Desk);

impl LiveApp for FormApp {
    type Root = Form;
    fn root(&self, _: Option<Value>) -> Form {
        Form { desk: self.0.clone(), save: false, saved: 0, seconds: 0 }
    }
}

/// An application with a live part at `/form/:id`.
struct Site {
    address: SocketAddr,
    live: Arc<LiveServer<FormApp>>,
    desk: Desk,
    /// The status by which its middleware refuses everybody, or 0.
    refuses: Arc<AtomicU16>,
    /// Ends the application, and its end.
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    stopped: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn site(grace: Duration) -> Site {
    let desk = Desk {
        open: Arc::new(watch::channel(false).0),
        begun: Arc::default(),
        saved: Arc::default(),
    };
    let live = LiveServer::new(FormApp(desk.clone()), grace);
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let refuses = Arc::new(AtomicU16::new(0));
    let asked = Arc::clone(&refuses);
    let app = ServerApp::new().before(Arc::new(move |_: &mut RequestContext| {
        match http::StatusCode::from_u16(asked.load(Ordering::SeqCst)) {
            Ok(status) => Err(ServerError::new(status, "not now")),
            Err(_) => Ok(()),
        }
    }));
    let app = live.mount::<()>(app, "/form/:id", MethodRouter::public);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, told) = tokio::sync::oneshot::channel();
    let stopped = tokio::spawn(app.into_service().serve(listener, async {
        drop(told.await);
    }));
    Site { address, live, desk, refuses, stop: Some(stop), stopped }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How somebody is at the form.
#[derive(Debug, Clone, Copy)]
enum By {
    Page,
    Client,
}

enum Person {
    Page(Box<Socket>),
    /// With what ends when its connection has.
    Client(LiveClient, tokio::task::JoinHandle<()>),
}

impl Site {
    /// Somebody opens the form, and sees it.
    async fn come(&self, by: By) -> Person {
        let url = format!("ws://{}/form/7", self.address);
        if matches!(by, By::Client) {
            // Nobody else tells when the connection of a client that was
            // dropped has ended.
            let (between, server) = (TcpListener::bind("127.0.0.1:0").await.unwrap(), self.address);
            let url = format!("ws://{}/form/7", between.local_addr().unwrap());
            let ends = tokio::spawn(async move {
                let (mut near, _) = between.accept().await.unwrap();
                let mut far = TcpStream::connect(server).await.unwrap();
                drop(tokio::io::copy_bidirectional(&mut near, &mut far).await);
            });
            let client = LiveClient::connect(&url).unwrap();
            while client.view().is_none() {
                let (_, changed) = client.now();
                tokio::time::timeout(SOON, changed).await.expect("no tree came");
            }
            return Person::Client(client, ends);
        }
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let hello = json!({ "frame": "hello", "protocol": LIVE_PROTOCOL, "dom": {} });
        socket.send(Message::Text(hello.to_string())).await.unwrap();
        while told(&mut socket).await.expect("the connection ended")["frame"] != "dom" {}
        Person::Page(Box::new(socket))
    }

    /// Whether somebody new gets a session.
    async fn lets_in(&self) -> bool {
        let url = format!("ws://{}/form/7", self.address);
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let hello = json!({ "frame": "hello", "protocol": LIVE_PROTOCOL, "dom": {} });
        socket.send(Message::Text(hello.to_string())).await.unwrap();
        while let Some(frame) = told(&mut socket).await {
            if frame["frame"] == "dom" {
                return true;
            }
        }
        false
    }

    /// Waits until as many saves began.
    async fn began(&self, saves: usize) {
        until("the save", || self.desk.begun.load(Ordering::SeqCst) == saves).await;
    }

    /// Waits until as many sessions are counted.
    async fn holds(&self, sessions: usize) {
        until("the sessions", || self.live.sessions() == sessions).await;
    }

    fn saved(&self) -> usize {
        self.desk.saved.load(Ordering::SeqCst)
    }

    /// Whether a save still waits after a while in which a session that
    /// ends has long dropped it.
    async fn still_waits(&self) -> bool {
        let dropped = async {
            while self.desk.open.receiver_count() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_millis(300), dropped).await.is_err()
    }

    /// What was held back goes on.
    fn go_on(&self) {
        self.desk.open.send_replace(true);
    }
}

/// The next frame, or none once the connection has ended.
async fn told(socket: &mut Socket) -> Option<Value> {
    loop {
        match tokio::time::timeout(SOON, socket.next()).await.expect("nothing comes") {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => return None,
        }
    }
}

async fn until(what: &str, mut is: impl FnMut() -> bool) {
    let waits = async {
        while !is() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    assert!(tokio::time::timeout(SOON, waits).await.is_ok(), "{what} never came");
}

impl Person {
    /// Clicks `button`, and leaves in order right after it. The server has
    /// heard both when this returns.
    async fn click_and_leave(mut self, button: &str) {
        match &mut self {
            Self::Page(socket) => {
                let event = json!({ "event": "click", "target": button });
                let click = json!({ "frame": "event", "sequence": 1, "event": event });
                socket.send(Message::Text(click.to_string())).await.unwrap();
            }
            Self::Client(client, _) => {
                client.send(&Event::Click { target: NodeId::from_key(button) });
            }
        }
        self.leave().await;
    }

    /// Leaves in order. The server has heard it when this returns.
    async fn leave(self) {
        match self {
            Self::Page(mut socket) => {
                // As the page's script does when its page is left.
                let done = CloseFrame { code: CloseCode::Normal, reason: "".into() };
                socket.send(Message::Close(Some(done))).await.unwrap();
                // To the end of the connection: what comes first is the
                // answer to this, while the server is still at it.
                let ends = async { while let Some(Ok(_)) = socket.next().await {} };
                tokio::time::timeout(SOON, ends).await.expect("the server goes on");
            }
            Self::Client(client, ends) => {
                drop(client);
                tokio::time::timeout(SOON, ends).await.expect("the client goes on").unwrap();
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_click_began_is_done_although_the_person_left_right_after_it() {
    for by in [By::Page, By::Client] {
        let site = site(NEVER).await;
        site.come(by).await.click_and_leave("save").await;
        site.began(1).await;
        assert!(site.still_waits().await, "{by:?}: what the click began was dropped");
        assert_eq!(site.saved(), 0, "{by:?}: it takes a while");
        site.go_on();
        until(&format!("{by:?}: what the click began"), || site.saved() == 1).await;
        site.holds(0).await;
    }
}

// A form that saves a field as it is left: the page says where the focus is
// apart from what a person does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_leaving_a_field_began_is_done_too() {
    let site = site(NEVER).await;
    let Person::Page(mut socket) = site.come(By::Page).await else { unreachable!() };
    for focused in [Some("name"), None] {
        let facts = json!({
            "frame": "host", "viewport": [800, 600], "safe_area": [0, 0, 0, 0], "sizes": [],
            "focused": focused,
        });
        socket.send(Message::Text(facts.to_string())).await.unwrap();
    }
    Person::Page(socket).leave().await;
    site.began(1).await;
    assert!(site.still_waits().await, "it was dropped");
    site.go_on();
    site.holds(0).await;
    assert_eq!(site.saved(), 1);
}

// A store of the sessions that is down for a moment says nothing of the person.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_begun_is_dropped_at_once_for_a_refusal_and_not_for_want_of_an_answer() {
    let cases = [(503, true), (429, true), (403, false), (303, false)];
    futures_util::future::join_all(cases.map(|(status, goes_on)| async move {
        let site = site(NEVER).await;
        let Person::Page(mut socket) = site.come(By::Page).await else { unreachable!() };
        let event = json!({ "event": "click", "target": "save" });
        let click = json!({ "frame": "event", "sequence": 1, "event": event });
        socket.send(Message::Text(click.to_string())).await.unwrap();
        site.began(1).await;
        // What they do is asked about once the last answer is a second old. The
        // server asks by itself much later.
        tokio::time::sleep(Duration::from_secs(1)).await;
        site.refuses.store(status, Ordering::SeqCst);
        let look = json!({ "event": "click", "target": "look" });
        let look = json!({ "frame": "event", "sequence": 2, "event": look });
        // Fed and not sent, so it goes out in one write with the goodbye. The
        // answer to it ends the connection, and one that ends before the
        // goodbye is read was lost: its session waits for the grace period.
        socket.feed(Message::Text(look.to_string())).await.unwrap();
        Person::Page(socket).leave().await;
        if goes_on {
            assert!(site.still_waits().await, "{status}: what they began was dropped");
            site.go_on();
        }
        site.holds(0).await;
        until("the end of the save", || site.desk.open.receiver_count() == 0).await;
        assert_eq!(site.saved(), usize::from(goes_on), "{status}");
    }))
    .await;
}

// Nobody gets work done for nothing by coming and going.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_goes_on_after_its_person_left_counts_against_the_limits() {
    for of_the_client in [true, false] {
        let site = site(NEVER).await;
        if of_the_client {
            site.live.set_max_sessions_per_client(1);
        } else {
            site.live.set_max_sessions(1);
        }
        site.come(By::Page).await.click_and_leave("save").await;
        site.began(1).await;
        assert_eq!(site.live.sessions(), 1, "it is not done");
        assert!(!site.lets_in().await, "one more than may be (of the client: {of_the_client})");
        site.go_on();
        site.holds(0).await;
        assert_eq!(site.saved(), 1);
        assert!(site.lets_in().await, "its place is not given back");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_not_done_after_the_grace_period_is_dropped_and_the_log_names_the_page() {
    rustnative_core::log::set_error_log(write);
    let site = site(Duration::from_millis(100)).await;
    site.come(By::Page).await.click_and_leave("save").await;
    site.began(1).await;
    site.holds(0).await;
    until("the end of the save", || site.desk.open.receiver_count() == 0).await;
    site.go_on();
    assert_eq!(site.saved(), 0);
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner).join("\n");
    assert!(lines.contains("a live session of /form/:id was dropped"), "{lines}");
    assert!(!lines.contains("/form/7"), "whose form it was: {lines}");
}

// Nor does what a screen does by itself keep one that nobody is at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_keeps_no_session_whose_person_left() {
    for by in [By::Page, By::Client] {
        let site = site(NEVER).await;
        site.come(by).await.click_and_leave("look").await;
        site.holds(0).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drained_application_stops_once_what_was_begun_is_done() {
    let mut site = site(NEVER).await;
    let Person::Page(mut socket) = site.come(By::Page).await else { unreachable!() };
    let event = json!({ "event": "click", "target": "save" });
    let click = json!({ "frame": "event", "sequence": 1, "event": event });
    socket.send(Message::Text(click.to_string())).await.unwrap();
    site.began(1).await;
    site.live.drain("", Duration::ZERO).unwrap();
    while told(&mut socket).await.is_some() {}
    // Nor does it wait for the connection.
    drop(socket);
    assert_eq!(site.live.sessions(), 1, "it is not done");
    site.stop.take().unwrap().send(()).unwrap();
    let early = tokio::time::timeout(Duration::from_millis(200), &mut site.stopped).await;
    assert!(early.is_err(), "it did not wait");
    site.go_on();
    tokio::time::timeout(SOON, &mut site.stopped).await.unwrap().unwrap().unwrap();
    assert_eq!(site.saved(), 1, "it stopped before");
}
