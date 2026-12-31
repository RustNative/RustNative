//! Who is served a live component (`L9`, whole-branch review, finding 3):
//! whoever would get the page that shows it, and only for as long.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::{Component, ComponentContext, Event, Node, NodeId, Services};
use rustnative_server::auth::session::{EndedSessions, MemoryEnded, Sealer, Session, Sessions};
use rustnative_server::auth::{Authentication, Policy, Principal};
use rustnative_server::config::Secret;
use rustnative_server::{RequestContext, ServerApp, ServerError, get};
use rustnative_sync::live::{
    LIVE_PROTOCOL, LiveApp, LiveClient, LiveConnect, LiveRoute, LiveServer,
};
use rustnative_web::RequestInfo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const SOON: Duration = Duration::from_secs(20);
const NEVER: Duration = Duration::from_secs(3600);

#[derive(Clone, Serialize, Deserialize)]
struct User {
    name: String,
    boss: bool,
    /// In another order each time it is read.
    #[serde(default)]
    may: HashSet<String>,
    #[serde(default)]
    desks: Vec<String>,
}

/// Says who is there and on which page, and counts presses.
struct Salaries {
    pressed: u32,
    /// Those of every session.
    all: Arc<AtomicUsize>,
}

impl Component for Salaries {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { pressed: 0, all: Arc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("none", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let who = context.services().extension::<Principal<User>>();
        let who = who.map_or("nobody".to_owned(), |who| format!("{}:{}", who.0.name, who.0.boss));
        let page = context.services().extension::<RequestInfo>().unwrap();
        let shown = format!("{who} at {}?{} pressed {}", page.path, page.query, self.pressed);
        let own = context.services().extension::<String>();
        let shown = own.map_or(shown.clone(), |own| format!("{shown}, {own}"));
        Node::column("salaries", [Node::label("shown", shown), Node::button("press", "Press")])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
            self.all.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.pressed))
    }
}

#[derive(Default)]
struct SalariesApp {
    /// How many sessions began.
    begun: Arc<AtomicUsize>,
    pressed: Arc<AtomicUsize>,
}

impl LiveApp for SalariesApp {
    type Root = Salaries;
    fn root(&self, state: Option<Value>) -> Salaries {
        self.begun.fetch_add(1, Ordering::SeqCst);
        let pressed = state.and_then(|state| serde_json::from_value(state).ok());
        Salaries { pressed: pressed.unwrap_or_default(), all: Arc::clone(&self.pressed) }
    }
}

/// Everybody but Bob.
struct Payroll;

impl Policy<User> for Payroll {
    const NAME: &'static str = "payroll";
    fn allows(user: &User, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(user.name != "bob")
    }
}

/// The ended sessions, in a store that can be down.
#[derive(Default)]
struct Store {
    ended: MemoryEnded,
    down: AtomicBool,
}

#[async_trait::async_trait]
impl EndedSessions for Store {
    async fn end(&self, key: &str, until: u64) -> Result<(), ServerError> {
        self.ended.end(key, until).await
    }
    fn has_ended(&self, key: &str) -> Result<bool, ServerError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(ServerError::internal("the store is down"));
        }
        self.ended.has_ended(key)
    }
}

/// An application with a page not everybody gets, and its live part at the
/// page's address and at one of its own.
struct Site {
    address: SocketAddr,
    live: Arc<LiveServer<SalariesApp>>,
    begun: Arc<AtomicUsize>,
    pressed: Arc<AtomicUsize>,
    store: Arc<Store>,
    /// Every session is revoked, as by another instance.
    revoked: Arc<AtomicBool>,
    /// How often it was asked who somebody is.
    asked: Arc<AtomicUsize>,
}

async fn site(every: Duration) -> Site {
    let (store, revoked) = (Arc::new(Store::default()), Arc::new(AtomicBool::new(false)));
    let flag = Arc::clone(&revoked);
    let sessions = Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600))
        .with_ended(Arc::clone(&store) as Arc<dyn EndedSessions>)
        .with_revocation(Arc::new(move |_| Ok(flag.load(Ordering::SeqCst))));
    let (before, after) = sessions.middleware();
    let salaries = SalariesApp::default();
    let (begun, pressed) = (Arc::clone(&salaries.begun), Arc::clone(&salaries.pressed));
    let live = LiveServer::new(salaries, Duration::from_secs(60));
    live.seal_snapshots(Sealer::new(&Secret::new([9; 32])), Duration::from_secs(60));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    live.set_check_every(every);
    let page = || async { "the page" };
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let mut app = ServerApp::new()
        .before(Arc::new(move |_: &mut RequestContext| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
        .before(before)
        .before(Authentication::<User>::sessions().middleware())
        .after(after)
        .route(
            "/salaries/:team",
            get(page).authorized::<User, Payroll>().live::<User>("table", &live),
        )
        .route(
            "/out",
            get(|session: Session| async move {
                session.clear();
                "out"
            })
            .public(),
        )
        .route(
            "/renew",
            get(|session: Session| async move {
                session.renew();
                "renewed"
            })
            .public(),
        );
    for (path, name, boss) in
        [("/in/ada", "ada", false), ("/in/boss", "ada", true), ("/in/bob", "bob", false)]
    {
        let sign_in = move |session: Session| async move {
            let name = name.to_owned();
            session.sign_in(&User { name, boss, may: HashSet::new(), desks: Vec::new() });
            "in"
        };
        app = app.route(path, get(sign_in).public());
    }
    for (path, desks) in [("/in/eve", ["north", "south"]), ("/in/turned", ["south", "north"])] {
        let sign_in = move |session: Session| async move {
            let may = (0..8).map(|n| format!("right {n}")).collect();
            let desks = desks.map(str::to_owned).to_vec();
            session.sign_in(&User { name: "eve".to_owned(), boss: false, may, desks });
            "in"
        };
        app = app.route(path, get(sign_in).public());
    }
    let app = live.mount::<User>(
        app,
        "/live",
        rustnative_server::MethodRouter::authorized::<User, Payroll>,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(app.into_service().serve(listener, std::future::pending()));
    Site { address, live, begun, pressed, store, revoked, asked }
}

const PAGE: &str = "/salaries/north?year=26&_rn_live=table";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What a connection was told last, to come back with.
#[derive(Debug, Clone, Default)]
struct Known {
    session: Value,
    secret: Value,
    sealed: Value,
}

impl Site {
    /// The status of the answer to a `GET` of `path`, and the cookie it sets.
    async fn fetch(&self, path: &str, cookie: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(self.address).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nhost: {}\r\ncookie: {cookie}\r\nconnection: close\r\n\r\n",
            self.address
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
        let set = answer.lines().find_map(|line| {
            let (name, value) = line.split_once(": ")?;
            let session = value.split(';').next()?;
            (name.eq_ignore_ascii_case("set-cookie") && session.contains("session"))
                .then(|| session.to_owned())
        });
        (status, set.unwrap_or_default())
    }

    /// The cookie of who signs in at `path`.
    async fn sign_in(&self, path: &str) -> String {
        let (_, cookie) = self.fetch(path, "").await;
        assert!(!cookie.is_empty(), "{path} signs in");
        cookie
    }

    /// The connection at `path` with `cookie`, from a page if `browser`, or the
    /// status it is refused with.
    async fn connect(&self, path: &str, cookie: &str, browser: bool) -> Result<Socket, u16> {
        let mut request = format!("ws://{}{path}", self.address).into_client_request().unwrap();
        request.headers_mut().insert("cookie", cookie.parse().unwrap());
        if browser {
            let origin = format!("http://{}", self.address);
            request.headers_mut().insert("origin", origin.parse().unwrap());
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(answer)) => Err(answer.status().as_u16()),
            Err(error) => panic!("{error}"),
        }
    }

    /// Connects as [`Self::connect`], coming back with `known`: what is shown,
    /// and what to come back with.
    async fn open(&self, path: &str, cookie: &str, known: &Known) -> (Socket, String, Known) {
        let mut socket = self.connect(path, cookie, false).await.unwrap();
        hello(&mut socket, known).await;
        let mut now = Known::default();
        let shown = shown(&mut socket, &mut now).await;
        (socket, shown, now)
    }
}

async fn hello(socket: &mut Socket, known: &Known) {
    let hello = json!({
        "frame": "hello", "protocol": LIVE_PROTOCOL,
        "session": known.session, "secret": known.secret, "sealed": known.sealed,
    });
    socket.send(Message::Text(hello.to_string())).await.unwrap();
}

/// The next frame, or none once the connection has ended.
async fn next(socket: &mut Socket) -> Option<Value> {
    loop {
        match tokio::time::timeout(SOON, socket.next()).await.expect("nothing comes") {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => return None,
        }
    }
}

/// What the next tree shows.
async fn shown(socket: &mut Socket, known: &mut Known) -> String {
    loop {
        let frame = next(socket).await.expect("the connection ended");
        if frame["frame"] == "welcome" {
            (known.session, known.secret) = (frame["session"].clone(), frame["secret"].clone());
        }
        if frame["frame"] == "tree" {
            known.sealed = frame["sealed"].clone();
            let text = frame["tree"].to_string();
            let label = text.split('"').find(|part| part.contains(" at /"));
            return label.expect("the label").to_owned();
        }
    }
}

async fn press(socket: &mut Socket, sequence: u64) {
    let press = json!({
        "frame": "event", "sequence": sequence,
        "event": { "event": "click", "target": "press" },
    });
    socket.send(Message::Text(press.to_string())).await.unwrap();
}

#[tokio::test]
async fn a_live_part_is_served_to_whoever_gets_its_page_and_nobody_else() {
    let site = site(NEVER).await;
    let (ada, bob) = (site.sign_in("/in/ada").await, site.sign_in("/in/bob").await);
    let new = Known::default();
    for path in [PAGE, "/live"] {
        for (who, cookie, page) in [("nobody", "", 401), ("bob", &*bob, 403)] {
            assert_eq!(site.fetch("/salaries/north", cookie).await.0, page, "the page, for {who}");
            let live = site.connect(path, cookie, false).await;
            assert_eq!(live.err(), Some(page), "{path}, for {who}");
        }
        assert_eq!(site.fetch("/salaries/north", &ada).await.0, 200);
        let (_socket, shown, _) = site.open(path, &ada, &new).await;
        let page = if path == PAGE { "/salaries/north?year=26" } else { "/live?" };
        assert_eq!(shown, format!("ada:false at {page} pressed 0"), "{path}");
    }
    assert_eq!(site.begun.load(Ordering::SeqCst), 2, "sessions began for ada alone");
    // Who signed out gets neither.
    site.fetch("/out", &ada).await;
    assert_eq!(site.fetch("/salaries/north", &ada).await.0, 401);
    assert_eq!(site.connect(PAGE, &ada, false).await.err(), Some(401));
}

// Each could come in place of the other.
#[tokio::test]
async fn a_live_part_has_the_applications_services_and_who_is_there() {
    let site = site(NEVER).await;
    let own = Services::default().with_extension(Arc::new("the application's".to_owned()));
    site.live.set_services(own);
    let ada = site.sign_in("/in/ada").await;
    let (_socket, shown, _) = site.open(PAGE, &ada, &Known::default()).await;
    assert_eq!(shown, "ada:false at /salaries/north?year=26 pressed 0, the application's");
}

// A page's script never hears why a handshake was refused, so it is told by a
// frame, and that is all there is: what it brought is not looked at.
#[tokio::test]
async fn a_browser_that_is_refused_is_told_so_and_nothing_else() {
    let site = site(NEVER).await;
    let (ada, bob) = (site.sign_in("/in/ada").await, site.sign_in("/in/bob").await);
    let (socket, _, known) = site.open(PAGE, &ada, &Known::default()).await;
    drop(socket);
    assert!(known.sealed.is_string(), "{known:?}");
    for (cookie, status) in [("", 401), (&*bob, 403)] {
        let mut socket = site.connect(PAGE, cookie, true).await.expect("a connection");
        // The server may have closed it before.
        let hello = json!({
            "frame": "hello", "protocol": LIVE_PROTOCOL,
            "session": known.session, "secret": known.secret, "sealed": known.sealed,
        });
        drop(socket.send(Message::Text(hello.to_string())).await);
        let told = next(&mut socket).await;
        assert_eq!(told, Some(json!({ "frame": "denied", "status": status })));
        assert_eq!(next(&mut socket).await, None);
    }
    assert_eq!(site.begun.load(Ordering::SeqCst), 1, "a component was mounted for them");
    assert_eq!(site.live.sessions(), 1, "a session was held for them");
}

// No ceiling counts it then, so nobody may keep it.
#[tokio::test]
async fn a_browser_that_is_refused_past_the_ceiling_is_let_go_at_once() {
    let site = site(NEVER).await;
    site.live.set_max_connections(0);
    let mut socket = site.connect(PAGE, "", true).await.expect("a connection");
    // It is not told of the close frame, so it does not answer it.
    let mut rest = Vec::new();
    let ends = socket.get_mut().read_to_end(&mut rest);
    // One with a place has ten seconds.
    tokio::time::timeout(Duration::from_secs(5), ends).await.expect("it is kept").unwrap();
}

// With the session, its secret and its sealed state: all that its client had.
#[tokio::test]
async fn somebody_with_other_rights_starts_afresh_and_the_same_person_goes_on() {
    let site = site(NEVER).await;
    let boss = site.sign_in("/in/boss").await;
    let (mut socket, _, mut known) = site.open(PAGE, &boss, &Known::default()).await;
    press(&mut socket, 1).await;
    let pressed = shown(&mut socket, &mut known).await;
    assert_eq!(pressed, "ada:true at /salaries/north?year=26 pressed 1");
    drop(socket);

    let ada = site.sign_in("/in/ada").await;
    let (_socket, fresh, other) = site.open(PAGE, &ada, &known).await;
    assert_eq!(fresh, "ada:false at /salaries/north?year=26 pressed 0");
    assert_ne!(other.session, known.session);
    // Nor on another page, whose components were told of this one.
    let south = "/salaries/south?_rn_live=table";
    let (_socket, elsewhere, _) = site.open(south, &boss, &known).await;
    assert_eq!(elsewhere, "ada:true at /salaries/south? pressed 0");

    // Signed in anew: another session cookie, and the same person.
    let boss = site.sign_in("/in/boss").await;
    let (_socket, again, same) = site.open(PAGE, &boss, &known).await;
    assert_eq!((again, same.session), (pressed, known.session));
}

// A set has no order: read anew for each check, it was another person's.
#[tokio::test]
async fn a_person_with_a_set_of_rights_stays_the_same_person() {
    let site = site(Duration::from_millis(5)).await;
    let eve = site.sign_in("/in/eve").await;
    let (mut socket, _, mut known) = site.open(PAGE, &eve, &Known::default()).await;
    let before = site.asked.load(Ordering::SeqCst);
    let asked = async {
        while site.asked.load(Ordering::SeqCst) < before + 10 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(SOON, asked).await.expect("the connection ended");
    press(&mut socket, 1).await;
    let pressed = shown(&mut socket, &mut known).await;
    assert_eq!(pressed, "eve:false at /salaries/north?year=26 pressed 1");
    drop(socket);
    let (_socket, again, same) = site.open(PAGE, &eve, &known).await;
    assert_eq!((again, same.session), (pressed, known.session.clone()));
    // The order of a list may mean something: who has it otherwise is another.
    let turned = site.sign_in("/in/turned").await;
    let (_socket, fresh, _) = site.open(PAGE, &turned, &known).await;
    assert_eq!(fresh, "eve:false at /salaries/north?year=26 pressed 0");
}

#[tokio::test]
async fn state_that_was_sealed_opens_only_for_whom_it_was_sealed() {
    let first = site(NEVER).await;
    let boss = first.sign_in("/in/boss").await;
    let (mut socket, _, mut known) = first.open(PAGE, &boss, &Known::default()).await;
    press(&mut socket, 1).await;
    shown(&mut socket, &mut known).await;
    // Another instance, with the same keys.
    let second = site(NEVER).await;
    let ada = second.sign_in("/in/ada").await;
    let (_socket, fresh, _) = second.open(PAGE, &ada, &known).await;
    assert_eq!(fresh, "ada:false at /salaries/north?year=26 pressed 0");
    let (_socket, resumed, _) = second.open(PAGE, &boss, &known).await;
    assert_eq!(resumed, "ada:true at /salaries/north?year=26 pressed 1");
}

#[tokio::test]
async fn signing_out_ends_the_connection_at_once() {
    let site = site(NEVER).await;
    let (ada, boss) = (site.sign_in("/in/ada").await, site.sign_in("/in/boss").await);
    let (mut socket, ..) = site.open(PAGE, &ada, &Known::default()).await;
    let (mut other, ..) = site.open(PAGE, &boss, &Known::default()).await;
    site.fetch("/out", &ada).await;
    while next(&mut socket).await.is_some() {}
    // Another person's goes on.
    press(&mut other, 1).await;
    let pressed = shown(&mut other, &mut Known::default()).await;
    assert_eq!(pressed, "ada:true at /salaries/north?year=26 pressed 1");
}

// The connection came with the id from before.
#[tokio::test]
async fn signing_out_after_a_renewal_ends_the_connection_at_once() {
    let site = site(NEVER).await;
    let ada = site.sign_in("/in/ada").await;
    let (mut socket, ..) = site.open(PAGE, &ada, &Known::default()).await;
    let (_, renewed) = site.fetch("/renew", &ada).await;
    site.fetch("/out", &renewed).await;
    while next(&mut socket).await.is_some() {}
}

// It went on asking the application for as long as it was kept.
#[tokio::test]
async fn nobody_is_asked_about_a_session_without_a_connection() {
    let site = site(Duration::from_millis(5)).await;
    let ada = site.sign_in("/in/ada").await;
    let (socket, _, known) = site.open(PAGE, &ada, &Known::default()).await;
    drop(socket);
    let session = known.session.as_str().unwrap();
    let quiet = async {
        loop {
            let before = site.asked.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            // What makes its thread do something, as a timer of its own would.
            assert!(site.live.snapshot(session).await.is_some());
            if site.asked.load(Ordering::SeqCst) == before {
                break;
            }
        }
    };
    tokio::time::timeout(SOON, quiet).await.expect("it is asked on and on");
}

#[tokio::test]
async fn a_session_revoked_elsewhere_ends_the_connection_in_time() {
    let site = site(Duration::from_millis(50)).await;
    let ada = site.sign_in("/in/ada").await;
    let (mut socket, ..) = site.open(PAGE, &ada, &Known::default()).await;
    site.revoked.store(true, Ordering::SeqCst);
    while next(&mut socket).await.is_some() {}
}

// Long before it would be asked in time.
#[tokio::test]
async fn an_event_is_not_handled_on_an_answer_older_than_a_second() {
    let site = site(NEVER).await;
    let ada = site.sign_in("/in/ada").await;
    let (mut socket, ..) = site.open(PAGE, &ada, &Known::default()).await;
    press(&mut socket, 1).await;
    shown(&mut socket, &mut Known::default()).await;
    site.revoked.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    press(&mut socket, 2).await;
    while next(&mut socket).await.is_some() {}
    assert_eq!(site.pressed.load(Ordering::SeqCst), 1, "it was handled");
}

#[tokio::test]
async fn a_renewed_session_comes_back_to_where_it_was() {
    let site = site(Duration::from_millis(50)).await;
    let ada = site.sign_in("/in/ada").await;
    let (mut socket, _, mut known) = site.open(PAGE, &ada, &Known::default()).await;
    press(&mut socket, 1).await;
    let pressed = shown(&mut socket, &mut known).await;
    let (_, renewed) = site.fetch("/renew", &ada).await;
    // Nothing says that they are refused: they are not.
    while let Some(frame) = next(&mut socket).await {
        assert_ne!(frame["frame"], "denied");
    }
    let (_socket, again, _) = site.open(PAGE, &renewed, &known).await;
    assert_eq!(again, pressed);
}

#[tokio::test]
async fn a_store_that_cannot_say_who_is_there_ends_the_connection() {
    let site = site(Duration::from_millis(50)).await;
    let ada = site.sign_in("/in/ada").await;
    let (mut socket, _, known) = site.open(PAGE, &ada, &Known::default()).await;
    site.store.down.store(true, Ordering::SeqCst);
    while let Some(frame) = next(&mut socket).await {
        assert_ne!(frame["frame"], "denied", "nobody said that they may not be here");
    }
    assert_eq!(site.connect(PAGE, &ada, true).await.err(), Some(500));
    // Once it is back, they go on.
    site.store.down.store(false, Ordering::SeqCst);
    let (_socket, _, same) = site.open(PAGE, &ada, &known).await;
    assert_eq!(same.session, known.session);
}

// Finding 5
#[tokio::test]
async fn what_was_done_last_is_sent_before_a_client_ends() {
    let site = site(NEVER).await;
    let ada = site.sign_in("/in/ada").await;
    let url = format!("ws://{}{PAGE}", site.address);
    let client =
        LiveClient::connect_as(&url, move || vec![("cookie".to_owned(), ada.clone())]).unwrap();
    while client.view().is_none() {
        let (_, changed) = client.now();
        tokio::time::timeout(SOON, changed).await.expect("no tree came");
    }
    client.send(&Event::Click { target: NodeId::from_key("press") });
    let (_, changed) = client.now();
    drop(client);
    // Its waits end with it.
    tokio::time::timeout(SOON, changed).await.expect("the wait goes on");
    let done = async {
        while site.live.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(SOON, done).await.expect("the session goes on");
    // It is counted no more once it is told to end, and its thread does before
    // that what it was told first.
    let heard = async {
        while site.pressed.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(SOON, heard).await.expect("what was done last is lost");
    assert_eq!(site.pressed.load(Ordering::SeqCst), 1);
}

// It went to the other server's own address of the drain, as all parts of all
// pages did.
#[tokio::test]
async fn a_drain_leaves_a_live_part_at_its_page() {
    let (first, second) = (site(NEVER).await, site(NEVER).await);
    let ada = first.sign_in("/in/ada").await;
    let client = LiveConnect::to(&format!("ws://{}{PAGE}", first.address))
        .signed_in(move || vec![("cookie".to_owned(), ada.clone())])
        .instances([format!("ws://{}", second.address)])
        .connect()
        .unwrap();
    let shows = async |what: &str| {
        let shown = async {
            loop {
                let (seen, changed) = client.now();
                if format!("{:?}", seen.view).contains(what) {
                    break;
                }
                changed.await;
            }
        };
        tokio::time::timeout(SOON, shown).await.expect(what);
    };
    shows("pressed 0").await;
    client.send(&Event::Click { target: NodeId::from_key("press") });
    shows("pressed 1").await;
    let there = format!("ws://{}/live", second.address);
    first.live.instances([there.clone()]).unwrap();
    first.live.drain(&there, Duration::ZERO).unwrap();
    let there = async {
        while second.begun.load(Ordering::SeqCst) == 0 || !client.is_connected() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(SOON, there).await.expect("it did not come");
    client.send(&Event::Click { target: NodeId::from_key("press") });
    shows("ada:false at /salaries/north?year=26 pressed 2").await;
}

#[tokio::test]
async fn a_native_client_signs_in_and_forgets_what_it_may_not_see() {
    let site = site(NEVER).await;
    let ada = site.sign_in("/in/ada").await;
    let url = format!("ws://{}{PAGE}", site.address);
    let cookie = ada.clone();
    let client =
        LiveClient::connect_as(&url, move || vec![("cookie".to_owned(), cookie.clone())]).unwrap();
    let until = async |done: &dyn Fn() -> bool| {
        let all = async {
            loop {
                let (_, changed) = client.now();
                if done() {
                    break;
                }
                changed.await;
            }
        };
        tokio::time::timeout(SOON, all).await.expect("it never came");
    };
    until(&|| client.view().is_some()).await;
    assert_eq!(client.denied(), None);
    site.fetch("/out", &ada).await;
    until(&|| client.denied().is_some()).await;
    assert_eq!(client.denied(), Some(401));
    assert!(client.view().is_none() && client.snapshot().is_none() && client.session().is_none());
}

// The origin was compared without its scheme. A page that somebody on the
// person's network answers for `http://app.example` could open a session of
// `https://app.example` with the person's cookies.
#[tokio::test]
async fn a_page_over_http_opens_no_session_of_a_site_that_is_served_over_https() {
    let site = site(NEVER).await;
    let ada = site.sign_in("/in/ada").await;
    let connect =
        async |host: &str, origin: &str, cookie: &str, more: Option<(&'static str, &str)>| {
            let mut request = format!("ws://{}{PAGE}", site.address).into_client_request().unwrap();
            let headers = request.headers_mut();
            headers.insert("host", host.parse().unwrap());
            headers.insert("origin", origin.parse().unwrap());
            headers.insert("cookie", cookie.parse().unwrap());
            if let Some((name, value)) = more {
                headers.insert(name, value.parse().unwrap());
            }
            match tokio_tungstenite::connect_async(request).await {
                Ok(_) => 101,
                Err(Error::Http(answer)) => answer.status().as_u16(),
                Err(error) => panic!("{error}"),
            }
        };
    // A browser sends the cookie of a session over https only.
    assert_eq!(connect("app.example", "http://app.example", &ada, None).await, 403);
    assert_eq!(connect("app.example", "https://app.example", &ada, None).await, 101);
    // So does one with a name of the application's own, where the proxy in
    // front that ends TLS says what it was spoken to in.
    // Some proxies name it as the browser's address does.
    let table = [("https", 403), ("https, http", 403), ("wss", 403), ("http", 101), ("ws", 101)];
    for (said, answer) in table {
        let said = Some(("x-forwarded-proto", said));
        assert_eq!(connect("app.example", "http://app.example", "own=1", said).await, answer);
        assert_eq!(connect("app.example", "https://app.example", "own=1", said).await, 101);
    }
    // A site over plain http goes on as it was, and a browser counts the
    // machine itself as safe and sends it the cookie.
    assert_eq!(connect("app.example", "http://app.example", "own=1", None).await, 101);
    for host in ["localhost:8080", "127.0.0.1:8080", "[::1]:8080", "app.localhost:8080"] {
        assert_eq!(connect(host, &format!("http://{host}"), &ada, None).await, 101, "{host}");
    }
    // The port is a part of it, and may be written out where it is the usual.
    assert_eq!(connect("app.example:443", "https://app.example", &ada, None).await, 101);
    assert_eq!(connect("app.example", "https://app.example:8443", &ada, None).await, 403);
    assert_eq!(connect("app.example:80", "https://app.example", &ada, None).await, 403);
    assert_eq!(connect("app.example", "null", &ada, None).await, 403);
}
