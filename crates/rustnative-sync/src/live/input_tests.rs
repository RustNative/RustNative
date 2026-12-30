//! What a session takes of a client that writes its own frames: only what the
//! nodes it was sent could have sent.

use proptest::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleActionKind, CalendarDate, ComponentContext,
    ItemExtent, LayoutStyle, ManualExecutor, NodeId, Rect, Size, VirtualElement, VirtualListStyle,
    Window, WindowRequests,
};

use super::*;

const LONG: Duration = Duration::from_secs(10);

/// What a component heard, its nodes named by their keys: a `NodeId` is a
/// number of the thread it was made on, and the session has its own.
#[derive(Debug, Clone, PartialEq)]
enum Heard {
    /// What the client sends for it.
    Sent(WireEvent),
    Focused(String),
    Left(String),
    Other(String),
}

impl Heard {
    fn of(event: &Event) -> Self {
        let key = |id: &NodeId| id.local_key().unwrap();
        match event {
            Event::FocusGained { target } => Self::Focused(key(target)),
            Event::FocusLost { target } => Self::Left(key(target)),
            _ => WireEvent::from_event(event)
                .map_or_else(|| Self::Other(format!("{event:?}")), Self::Sent),
        }
    }
}

/// One node of every kind, and one of each that nobody can use. It tells the
/// test what it hears, and asks for a window with each click on `open`.
struct Board {
    heard: mpsc::Sender<Heard>,
    windows: Option<WindowRequests>,
    held: Arc<()>,
}

/// The window's own component.
struct Held(Arc<()>);

macro_rules! no_props {
    () => {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            unreachable!("made by the test")
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
    };
}

impl Component for Held {
    no_props!();
    fn view(&self) -> Node {
        Node::label("held", Arc::strong_count(&self.0).to_string())
    }
    fn update(&mut self, _: Event) {}
}

impl Component for Board {
    no_props!();
    fn view(&self) -> Node {
        let info = |role| AccessibilityInfo::new(role).name("Named");
        let bar = VirtualElement::new(
            "q1",
            info(AccessibilityRole::Button).action(AccessibleActionKind::Invoke),
            Rect { x: 0, y: 0, width: 1, height: 1 },
        );
        let day = CalendarDate::new(2026, 12, 24).unwrap();
        Node::column(
            "board",
            [
                Node::button("open", "Open"),
                Node::text_input("field", ""),
                Node::text_input("fixed", "")
                    .with_accessibility(info(AccessibilityRole::TextInput).read_only(true)),
                Node::text_input("off", "").disabled(true),
                Node::text_input("veiled", "").hidden(true),
                Node::checkbox("tick", "Tick", false),
                Node::slider("level", 5, 0, 10),
                Node::select("pick", ["a", "b"], None),
                Node::tab_bar("tabs", ["a", "b"], 0, LayoutStyle::default()),
                Node::date_picker("day", day),
                Node::virtual_list(
                    "list",
                    VirtualListStyle::new(100_000, ItemExtent::Fixed(20)),
                    [],
                ),
                Node::label("chart", "")
                    .with_accessibility(info(AccessibilityRole::Group).element(bar)),
                Node::label("editor", "")
                    .with_accessibility(info(AccessibilityRole::TextInput).focusable(true)),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("open")) {
            let window = Window::new("Held", Size::new(100, 100));
            self.windows.as_ref().unwrap().open(Held(Arc::clone(&self.held)), window, None);
        }
        self.heard.send(Heard::of(&event)).unwrap();
    }
}

struct BoardApp(Mutex<mpsc::Sender<Heard>>, Arc<()>);

impl LiveApp for BoardApp {
    type Root = Board;
    fn root(&self, _: Option<Value>) -> Board {
        let heard = self.0.lock().unwrap().clone();
        Board { heard, windows: None, held: Arc::clone(&self.1) }
    }
}

/// A session of a [`Board`], and the client's end of its connection.
struct Client {
    commands: Commands,
    heard: mpsc::Receiver<Heard>,
    held: Arc<()>,
    frames: async_mpsc::Receiver<Vec<ServerFrame>>,
    events: u64,
    answered: u64,
    runtime: tokio::runtime::Runtime,
}

impl Client {
    fn new() -> Self {
        let (commands, inbox) = Inbox::new();
        let scheduler = Scheduler::with_executor(Arc::new(ManualExecutor::new()));
        let (tells, heard) = mpsc::channel();
        let held = Arc::<()>::default();
        let app = BoardApp(Mutex::new(tells), Arc::clone(&held));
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
        let (outbound, frames) = async_mpsc::channel(BATCHES);
        commands.send(Command::Attach(1, outbound, None, None)).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        Self { commands, heard, held, frames, events: 0, answered: 0, runtime }
    }

    fn sends(&mut self, event: WireEvent) {
        self.events += 1;
        self.commands.send(Command::Event(Ok(event), self.events, None)).unwrap();
    }

    fn focuses(&self, key: &str) {
        let facts = HostFacts {
            viewport: (800, 600),
            safe_area: (0, 0, 0, 0),
            sizes: Vec::new(),
            focused: Some(key.to_owned()),
            traits: WireTraits::default(),
        };
        self.commands.send(Command::Host(facts, None)).unwrap();
    }

    /// What the component heard of all that was sent, once the client has the
    /// answer to it: also to what was refused, or it would send it for good.
    fn heard(&mut self) -> Vec<Heard> {
        while self.answered < self.events {
            let frames = &mut self.frames;
            let batch =
                self.runtime.block_on(async { tokio::time::timeout(LONG, frames.recv()).await });
            let Ok(Some(batch)) = batch else {
                panic!("{} of {} events are answered", self.answered, self.events)
            };
            self.commands.send(Command::Room).unwrap();
            for frame in batch {
                if let ServerFrame::Tree { acknowledged, .. }
                | ServerFrame::Acknowledged { acknowledged, .. } = frame
                {
                    self.answered = acknowledged;
                }
            }
        }
        self.settled();
        self.heard.try_iter().collect()
    }

    /// Waits until the session has done all it was told.
    fn settled(&self) {
        for _ in 0..2 {
            let (reply, answer) = oneshot::channel();
            self.commands.send(Command::Snapshot(reply)).unwrap();
            answer.blocking_recv().unwrap();
        }
    }
}

fn text(target: &str) -> WireEvent {
    WireEvent::TextChanged { target: target.into(), value: "typed".into() }
}

fn range(first: usize, last_exclusive: usize) -> WireEvent {
    WireEvent::VisibleRangeChanged { target: "list".into(), first, last_exclusive }
}

fn act(element: &str, action: &str) -> WireEvent {
    WireEvent::AccessibilityAction {
        target: "chart".into(),
        element: element.into(),
        action: action.into(),
    }
}

fn composed(target: &str) -> WireEvent {
    WireEvent::Composition {
        target: target.into(),
        composition: WireComposition::Committed { text: "k".into() },
    }
}

#[test]
fn a_session_takes_only_what_its_nodes_could_have_sent() {
    let day = CalendarDate::new(2026, 12, 25).unwrap();
    for refused in [
        text("fixed"),
        text("off"),
        text("veiled"),
        text("editor"),
        text("tick"),
        WireEvent::Toggled { target: "field".into(), on: true },
        WireEvent::ValueChanged { target: "level".into(), value: 11 },
        WireEvent::ValueChanged { target: "level".into(), value: i64::MIN },
        WireEvent::SelectionChanged { target: "pick".into(), index: Some(2) },
        WireEvent::TabSelected { target: "tabs".into(), index: usize::MAX },
        WireEvent::DateChanged { target: "level".into(), date: day },
        range(0, 100_000),
        range(99_999, 100_001),
        range(9, 8),
        act("q1", "toggle"),
        act("q1", "scroll_into_view"),
        composed("fixed"),
        composed("field"),
    ] {
        let mut client = Client::new();
        client.sends(refused.clone());
        assert_eq!(client.heard(), [], "{refused:?}");
    }
}

#[test]
fn a_session_takes_what_its_nodes_send() {
    let day = CalendarDate::new(2026, 12, 25).unwrap();
    for sent in [
        text("field"),
        WireEvent::Toggled { target: "tick".into(), on: true },
        WireEvent::ValueChanged { target: "level".into(), value: 10 },
        WireEvent::SelectionChanged { target: "pick".into(), index: Some(1) },
        WireEvent::TabSelected { target: "tabs".into(), index: 1 },
        WireEvent::DateChanged { target: "day".into(), date: day },
        range(99_950, 100_000),
        act("q1", "invoke"),
    ] {
        let mut client = Client::new();
        client.sends(sent.clone());
        assert_eq!(client.heard(), [Heard::Sent(sent)]);
    }
    let mut client = Client::new();
    client.sends(composed("editor"));
    let typed = Heard::Sent(composed("editor"));
    assert_eq!(client.heard(), [Heard::Focused("editor".into()), typed]);
}

#[test]
fn no_focus_goes_to_a_node_that_cannot_have_it() {
    let mut client = Client::new();
    client.focuses("field");
    assert_eq!(client.heard(), [Heard::Focused("field".into())]);
    // It has left the one it was in, wherever it went.
    client.focuses("off");
    assert_eq!(client.heard(), [Heard::Left("field".into())]);
    for key in ["off", "veiled", "gone"] {
        client.focuses(key);
        assert_eq!(client.heard(), [], "{key}");
    }
    // Read-only text is read, and copied, with the focus in it.
    client.focuses("fixed");
    assert_eq!(client.heard(), [Heard::Focused("fixed".into())]);
}

#[test]
fn a_session_keeps_no_window_nobody_opens() {
    let mut client = Client::new();
    client.settled();
    let before = Arc::strong_count(&client.held);
    for _ in 0..100 {
        client.sends(WireEvent::Click { target: "open".into() });
    }
    assert_eq!(client.heard().len(), 100);
    assert_eq!(Arc::strong_count(&client.held), before, "requests are still kept");
}

const KEYS: [&str; 14] = [
    "open", "field", "fixed", "off", "veiled", "tick", "level", "pick", "tabs", "day", "list",
    "chart", "editor", "gone",
];

fn events() -> impl Strategy<Value = WireEvent> {
    let index = prop_oneof![0..4_usize, 99_990..100_010_usize, Just(usize::MAX)];
    let numbers = (index.clone(), index, prop_oneof![-2..13_i64, any::<i64>()]);
    let names = (
        prop::sample::select(&["q1", "q2", "tick"][..]),
        prop::sample::select(&["invoke", "toggle", "focus", "set_value", "none"][..]),
    );
    (0..10, prop::sample::select(&KEYS[..]), numbers, names, any::<bool>()).prop_map(
        |(kind, target, (first, second, value), (element, action), on)| {
            let target = target.to_owned();
            match kind {
                0 => WireEvent::Click { target },
                1 => WireEvent::TextChanged { target, value: "typed".into() },
                2 => WireEvent::Toggled { target, on },
                3 => WireEvent::ValueChanged { target, value },
                4 => WireEvent::SelectionChanged { target, index: on.then_some(first) },
                5 => WireEvent::TabSelected { target, index: first },
                6 => WireEvent::DateChanged { target, date: CalendarDate::default() },
                7 => WireEvent::VisibleRangeChanged { target, first, last_exclusive: second },
                8 => WireEvent::AccessibilityAction {
                    target,
                    element: element.into(),
                    action: action.into(),
                },
                _ => composed(&target),
            }
        },
    )
}

/// Where no raw text goes: a control that says itself what became of its text,
/// and what is read-only, disabled, hidden or gone. All others may hear of it:
/// a terminal sends a letter typed with the focus on a button.
const NO_RAW_TEXT: [&str; 6] = ["field", "fixed", "off", "veiled", "day", "gone"];

/// Whether a [`Board`] hears of `event`, written out for each of its nodes.
fn is_due(event: &WireEvent) -> bool {
    match event {
        WireEvent::Click { target } => !["off", "veiled", "gone"].contains(&target.as_str()),
        WireEvent::TextChanged { target, .. } => target == "field",
        WireEvent::Toggled { target, .. } => target == "tick",
        WireEvent::ValueChanged { target, value } => target == "level" && (0..=10).contains(value),
        WireEvent::SelectionChanged { target, index } => {
            target == "pick" && matches!(index, None | Some(0 | 1))
        }
        WireEvent::TabSelected { target, index } => target == "tabs" && *index < 2,
        WireEvent::DateChanged { target, .. } => target == "day",
        // The numbers made here are all at one end of the list or the other.
        WireEvent::VisibleRangeChanged { target, first, last_exclusive } => {
            target == "list"
                && first <= last_exclusive
                && *last_exclusive <= 100_000
                && last_exclusive - first < 100
        }
        WireEvent::AccessibilityAction { target, element, action } => {
            (target.as_str(), element.as_str(), action.as_str()) == ("chart", "q1", "invoke")
        }
        WireEvent::Composition { target, .. } => !NO_RAW_TEXT.contains(&target.as_str()),
        WireEvent::KeyDown { .. } => false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn whatever_a_client_writes_a_component_hears_what_its_nodes_send(
        sent in prop::collection::vec(events(), 1..40),
    ) {
        let mut client = Client::new();
        for event in &sent {
            client.sends(event.clone());
        }
        // Text brings the focus with it, and only text does here: each node
        // that has it is told so before, and the one that had it.
        let mut due = Vec::new();
        let mut focused: Option<String> = None;
        for event in sent.into_iter().filter(is_due) {
            if let WireEvent::Composition { target, .. } = &event {
                if focused.as_ref() != Some(target) {
                    due.extend(focused.replace(target.clone()).map(Heard::Left));
                    due.push(Heard::Focused(target.clone()));
                }
            }
            due.push(Heard::Sent(event));
        }
        prop_assert_eq!(client.heard(), due);
    }
}
