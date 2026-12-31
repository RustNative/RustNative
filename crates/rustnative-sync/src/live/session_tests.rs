//! When a session's thread does something (`L3-F30`): it sleeps until the
//! client, a task or a timer has something for it, and renders what that
//! changed.
//!
//! Tasks run on the test's own clock, and on its thread. A time limit is only
//! ever reached by a session that nobody woke.

use std::sync::atomic::AtomicU32;

use proptest::prelude::*;
use rustnative_core::{Callback, ComponentContext, ManualExecutor, NodeId, Priority};

use super::*;

const SECOND: Duration = Duration::from_secs(1);
const LONG: Duration = Duration::from_secs(10);
const NEVER: Duration = Duration::from_secs(3600);

enum Heard {
    Tick,
    Found(String),
    Later,
}

/// Counts its clicks, the seconds, and what was left for later, and looks for
/// what was typed once nothing more was for 300 ms.
struct Beat {
    clicks: u32,
    ticks: u32,
    query: String,
    found: Vec<String>,
    later: u32,
    callback: Option<Callback<Heard>>,
    seen: Seen,
}

/// What the test sees of it besides its tree.
#[derive(Clone)]
struct Seen {
    renders: Arc<AtomicU32>,
    ticked: mpsc::Sender<()>,
}

impl Component for Beat {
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
        let Self { clicks, ticks, found, later, .. } = self;
        let shown = format!("{clicks} {ticks} [{}] {later}", found.join(","));
        Node::column(
            "beat",
            [
                Node::label("shown", shown),
                Node::button("press", "Press"),
                Node::button("later", "Later"),
                Node::text_input("query", &self.query),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Heard>) -> Node {
        self.seen.renders.fetch_add(1, Ordering::SeqCst);
        self.callback = Some(context.callback());
        context.effect("tick", self.ticks, |effect| {
            let second = effect.sleep(SECOND);
            effect.spawn(async move {
                second.await;
                Heard::Tick
            });
            Box::new(|| {})
        });
        context.effect("find", self.query.clone(), {
            let query = self.query.clone();
            move |effect| {
                if !query.is_empty() {
                    let quiet = effect.sleep(Duration::from_millis(300));
                    effect.spawn(async move {
                        quiet.await;
                        Heard::Found(query)
                    });
                }
                Box::new(|| {})
            }
        });
        self.view()
    }
    fn message(&mut self, heard: Heard) {
        match heard {
            Heard::Tick => {
                self.ticks += 1;
                self.seen.ticked.send(()).unwrap();
            }
            Heard::Found(query) => self.found.push(query),
            Heard::Later => self.later += 1,
        }
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("press") => self.clicks += 1,
            Event::Click { .. } => {
                for _ in 0..3 {
                    self.callback.as_ref().unwrap().send_with(Priority::Deferrable, Heard::Later);
                }
            }
            Event::TextChanged { value, .. } => self.query = value,
            _ => {}
        }
    }
}

struct BeatApp(Mutex<Seen>);

impl LiveApp for BeatApp {
    type Root = Beat;
    fn root(&self, _: Option<Value>) -> Beat {
        Beat {
            clicks: 0,
            ticks: 0,
            query: String::new(),
            found: Vec::new(),
            later: 0,
            callback: None,
            seen: self.0.lock().unwrap().clone(),
        }
    }
}

fn shown(tree: &WireNode) -> Option<&str> {
    match &tree.content {
        WireKind::Label { text } => Some(text),
        WireKind::Column { children, .. } => children.iter().find_map(shown),
        _ => None,
    }
}

/// A session, and the end of its connection.
struct Talk {
    commands: Commands,
    executor: ManualExecutor,
    renders: Arc<AtomicU32>,
    ticked: mpsc::Receiver<()>,
    frames: Option<async_mpsc::Receiver<Vec<ServerFrame>>>,
    connections: u64,
    events: u64,
    runtime: tokio::runtime::Runtime,
}

impl Talk {
    /// With a session that no connection has come to.
    fn new() -> Self {
        let (commands, inbox) = Inbox::new();
        let executor = ManualExecutor::new();
        let scheduler = Scheduler::with_executor(Arc::new(executor.clone()));
        let renders = Arc::<AtomicU32>::default();
        let (ticks, ticked) = mpsc::channel();
        let app = BeatApp(Mutex::new(Seen { renders: Arc::clone(&renders), ticked: ticks }));
        std::thread::spawn(move || {
            run_session(
                &app,
                Services::default(),
                None,
                &mut None,
                &scheduler,
                inbox,
                Begun::default(),
            );
        });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let mut talk = Self {
            commands,
            executor,
            renders,
            ticked,
            frames: None,
            connections: 0,
            events: 0,
            runtime,
        };
        talk.settle();
        talk
    }

    fn tell(&self, command: Command) {
        self.commands.send(command).unwrap();
    }

    fn event(&mut self, event: WireEvent) {
        self.events += 1;
        self.tell(Command::Event(Ok(event), self.events, None));
    }

    fn click(&mut self, target: &str) {
        self.event(WireEvent::Click { target: target.into() });
    }

    fn come(&mut self) {
        let (outbound, frames) = async_mpsc::channel(BATCHES);
        self.connections += 1;
        self.frames = Some(frames);
        self.tell(Command::Attach(self.connections, outbound, None, None));
    }

    /// Lets the session do what it was told, and its tasks begin their waits.
    fn settle(&mut self) {
        let (reply, answer) = oneshot::channel();
        self.tell(Command::Snapshot(reply));
        answer.blocking_recv().unwrap();
        self.executor.run_until_stalled();
    }

    /// A second goes by, from when the session waits for its end.
    fn second(&mut self) {
        while self.executor.armed_timer_count() == 0 {
            std::thread::yield_now();
            self.executor.run_until_stalled();
        }
        self.executor.advance(SECOND);
        self.ticked.recv_timeout(LONG).expect("nobody woke the session");
    }

    /// Takes what comes until `wanted` is shown.
    fn expect(&mut self, wanted: &str) {
        let mut last = String::new();
        while last != wanted {
            let frames = self.frames.as_mut().unwrap();
            let batch =
                self.runtime.block_on(async { tokio::time::timeout(LONG, frames.recv()).await });
            let Ok(Some(batch)) = batch else { panic!("{last:?} is shown, and not {wanted:?}") };
            self.tell(Command::Room);
            for frame in &batch {
                if let ServerFrame::Tree { tree, .. } = frame {
                    last = shown(tree).unwrap().to_owned();
                }
            }
        }
    }
}

#[test]
fn a_session_renders_when_something_changed_and_not_else() {
    let mut talk = Talk::new();
    talk.come();
    talk.expect("0 0 [] 0");
    let renders = |talk: &mut Talk| {
        talk.settle();
        talk.settle();
        talk.renders.load(Ordering::SeqCst)
    };
    assert_eq!(renders(&mut talk), 1);
    // Its loop goes round, each time for something that changes nothing.
    for _ in 0..50 {
        talk.settle();
    }
    talk.event(WireEvent::Click { target: "nothing".into() });
    assert_eq!(renders(&mut talk), 1);
    talk.click("press");
    assert_eq!(renders(&mut talk), 2);
    talk.second();
    assert_eq!(renders(&mut talk), 3);
}

#[test]
fn a_timer_and_a_debounce_wake_a_session_nobody_talks_to() {
    let mut talk = Talk::new();
    talk.come();
    talk.expect("0 0 [] 0");
    talk.executor.advance(SECOND);
    talk.expect("0 1 [] 0");

    let typed =
        |value: &str| WireEvent::TextChanged { target: "query".into(), value: value.into() };
    talk.event(typed("a"));
    talk.settle();
    talk.executor.advance(Duration::from_millis(200));
    talk.event(typed("ab"));
    talk.settle();
    talk.executor.advance(Duration::from_millis(299));
    talk.click("press");
    talk.expect("1 1 [] 0");
    talk.executor.advance(Duration::from_millis(1));
    talk.expect("1 1 [ab] 0");
}

// It is between its last pump and its wait for the next command.
#[test]
fn what_is_done_while_a_session_is_at_something_wakes_it_after() {
    let talk = Talk::new();
    let (shows, encoded) = mpsc::channel();
    let (go, gate) = mpsc::channel::<()>();
    let ends = Mutex::new((shows, gate));
    let encoding: BrowserEncoding = Arc::new(move |view, _, _, _| {
        let (shows, gate) = &*ends.lock().unwrap();
        shows.send(shown(&WireNode::from_node(view)).unwrap().to_owned()).unwrap();
        // An error: the test lets it go on, now and from here on.
        assert!(gate.recv().is_err());
        Value::Null
    });
    let (outbound, _frames) = async_mpsc::channel(BATCHES);
    let browser = Browser { encoding, options: Value::Null, images: None };
    talk.tell(Command::Attach(1, outbound, Some(Box::new(browser)), None));
    assert_eq!(encoded.recv_timeout(LONG).as_deref(), Ok("0 0 [] 0"));
    talk.executor.advance(SECOND);
    drop(go);
    talk.ticked.recv_timeout(LONG).expect("nobody woke the session");
}

// Its own fault, found on the way: nothing ever delivered them here.
#[test]
fn what_a_component_leaves_for_later_comes() {
    let mut talk = Talk::new();
    talk.come();
    talk.click("later");
    talk.expect("0 0 [] 3");
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Click,
    Later,
    Second,
    Come,
    Leave,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn in_any_order_nothing_is_missed(
        steps in proptest::collection::vec(
            prop_oneof![
                Just(Step::Click),
                Just(Step::Later),
                Just(Step::Second),
                Just(Step::Come),
                Just(Step::Leave),
            ],
            0..24,
        ),
    ) {
        let mut talk = Talk::new();
        let (mut clicks, mut later, mut ticks) = (0, 0, 0);
        for step in steps {
            match step {
                Step::Click => {
                    talk.click("press");
                    clicks += 1;
                }
                Step::Later => {
                    talk.click("later");
                    later += 3;
                }
                Step::Second => {
                    talk.second();
                    ticks += 1;
                }
                // In place of the one there is, if there is one, and that has
                // taken nothing.
                Step::Come => talk.come(),
                Step::Leave => {
                    talk.frames = None;
                    talk.tell(Command::Detach(Some(talk.connections)));
                }
            }
        }
        if talk.frames.is_none() {
            talk.come();
        }
        talk.expect(&format!("{clicks} {ticks} [] {later}"));
    }
}

/// A page that no application waits for.
fn page() -> Arc<Page> {
    Arc::new(Page { name: "/test".to_owned(), work: Box::new(|| Box::new(())) })
}

// The answer from the handshake was taken, however long the session's thread
// was busy meanwhile.
#[test]
fn nothing_is_shown_to_somebody_on_an_answer_that_is_old_by_then() {
    let mut talk = Talk::new();
    let (outbound, mut frames) = async_mpsc::channel(BATCHES);
    let visit = Visit {
        who: "ada".to_owned(),
        page: page(),
        check: Box::new(|| Err(Over::Withdrawn)),
        at: Instant::now().checked_sub(2 * EVENT_CHECK).unwrap(),
        every: LONGEST_CHECK,
    };
    talk.tell(Command::Attach(1, outbound, None, Some(visit)));
    talk.settle();
    assert!(frames.blocking_recv().is_none(), "somebody saw it who may not");
}

// A field that is left saves, say, as a click does.
#[test]
fn a_move_of_the_focus_is_not_handled_on_an_old_answer() {
    let mut talk = Talk::new();
    let (outbound, mut frames) = async_mpsc::channel(BATCHES);
    let asked = std::cell::Cell::new(false);
    let visit = Visit {
        who: "ada".to_owned(),
        page: page(),
        check: Box::new(move || {
            // The one yes there is takes so long that it is old when it comes.
            if asked.replace(true) {
                return Err(Over::Withdrawn);
            }
            std::thread::sleep(EVENT_CHECK);
            Ok("ada".to_owned())
        }),
        at: Instant::now().checked_sub(2 * EVENT_CHECK).unwrap(),
        every: LONGEST_CHECK,
    };
    talk.tell(Command::Attach(1, outbound, None, Some(visit)));
    talk.settle();
    assert!(frames.try_recv().is_ok(), "they were let in");
    let facts = serde_json::json!({
        "viewport": [800, 600], "safe_area": [0, 0, 0, 0], "sizes": [], "focused": "query",
    });
    talk.tell(Command::Host(serde_json::from_value(facts).unwrap(), None));
    talk.settle();
    while frames.try_recv().is_ok() {}
    let over = matches!(frames.try_recv(), Err(async_mpsc::error::TryRecvError::Disconnected));
    assert!(over, "it was handled for somebody who may not be here any more");
}

/// Its button begins something that never ends.
struct Endless(bool);

impl Component for Endless {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("begin", "Begin")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if std::mem::take(&mut self.0) {
            context.spawn(std::future::pending::<()>());
        }
        self.view()
    }
    fn update(&mut self, _: Event) {
        self.0 = true;
    }
}

struct EndlessApp;

impl LiveApp for EndlessApp {
    type Root = Endless;
    fn root(&self, _: Option<Value>) -> Endless {
        Endless(false)
    }
}

// Who may not be here any more gets nothing done on their way out.
#[test]
fn a_session_whose_right_was_withdrawn_ends_in_the_middle_of_what_was_begun() {
    // One that could not be asked about just then is not known to be withdrawn.
    for over in [None, Some(Over::Unasked), Some(Over::Withdrawn)] {
        let (commands, inbox) = Inbox::new();
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || {
            run_session(
                &EndlessApp,
                Services::default(),
                None,
                &mut None,
                &Scheduler::new(),
                inbox,
                Begun::default(),
            );
            ended.send(())
        });
        let answer = Arc::new(Mutex::new(Ok("ada".to_owned())));
        let asked = Arc::clone(&answer);
        let visit = Visit {
            who: "ada".to_owned(),
            page: page(),
            check: Box::new(move || asked.lock().unwrap().clone()),
            at: Instant::now(),
            every: LONGEST_CHECK,
        };
        let (outbound, _frames) = async_mpsc::channel(BATCHES);
        let tell = |command| commands.send(command).unwrap();
        // All before it is done with it: a snapshot is answered in its turn.
        let settle = || {
            let (reply, answer) = oneshot::channel();
            tell(Command::Snapshot(reply));
            answer.blocking_recv().is_ok()
        };
        tell(Command::Attach(1, outbound, None, Some(visit)));
        let click = WireEvent::Click { target: "begin".into() };
        tell(Command::Event(Ok(click), 1, None));
        assert!(settle());
        if let Some(over) = over {
            *answer.lock().unwrap() = Err(over);
        }
        tell(Command::Check);
        tell(Command::Detach(Some(1)));
        tell(Command::Finish(Leaving::of(&commands, None)));
        if over == Some(Over::Withdrawn) {
            end.recv_timeout(LONG).expect("it goes on for somebody who may not be here");
        } else {
            assert!(settle(), "what they began was dropped ({over:?})");
            tell(Command::Stop);
            end.recv_timeout(LONG).unwrap();
        }
    }
}

/// Says hello to `server` with `session` and `secret`, on a connection that no
/// application let in: what it is welcomed with.
async fn welcomed(server: &Arc<LiveServer<EndlessApp>>, session: &str, secret: &str) -> Value {
    let (near, far) = tokio::io::duplex(1 << 16);
    let accepting = Arc::clone(server);
    let serving = tokio::spawn(async move { accepting.accept(far).await });
    let role = tokio_tungstenite::tungstenite::protocol::Role::Client;
    let mut client = WebSocketStream::from_raw_socket(near, role, None).await;
    let hello = serde_json::json!({
        "frame": "hello", "protocol": LIVE_PROTOCOL, "session": session, "secret": secret,
    });
    client.send(Message::Text(hello.to_string())).await.unwrap();
    let told = tokio::time::timeout(LONG, client.next()).await.unwrap().unwrap().unwrap();
    drop(client);
    tokio::time::timeout(LONG, serving).await.unwrap().unwrap();
    let told: Value = serde_json::from_str(told.to_text().unwrap()).unwrap();
    assert_eq!(told["frame"], "welcome");
    told
}

// Whose session it is, only the server says.
#[tokio::test]
async fn a_secret_is_only_what_the_server_sent() {
    let server = LiveServer::new(EndlessApp, NEVER);
    let (outbound, _frames) = async_mpsc::channel(BATCHES);
    let visit = Visit {
        who: "ada".to_owned(),
        page: page(),
        check: Box::new(|| Err(Over::Withdrawn)),
        at: Instant::now(),
        every: LONGEST_CHECK,
    };
    let arrival = Arrival {
        attachment: 1,
        line: Arc::default(),
        outbound,
        browser: None,
        visit: Some(visit),
        place: Box::default(),
    };
    let hers = server.start_session(None, None, arrival, Services::default()).await.unwrap().id;
    let held = server.sessions.lock().unwrap()[&hers].secret.expose().to_owned();
    assert!(held.ends_with("ada"), "it says whose it is");
    let other = welcomed(&server, &hers, &held).await;
    assert_ne!(other["session"], hers.as_str(), "it is somebody else's");
    // Each that the server makes is one it takes.
    let own = |told: &Value, name: &str| told[name].as_str().unwrap().to_owned();
    let (session, secret) = (own(&other, "session"), own(&other, "secret"));
    let again = welcomed(&server, &session, &secret).await;
    assert_eq!(own(&again, "session"), session, "its own client is sent away");
    assert!(token().unwrap().chars().all(|digit| digit.is_ascii_hexdigit()));
}
