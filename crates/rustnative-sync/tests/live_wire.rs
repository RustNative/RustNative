//! The Live wire (`docs/formats.md`): its frozen shapes, the wire tree's too,
//! the version both sides name, and what becomes of an event that no component
//! is given.
//!
//! `fixtures/formats/live-wire-v1.json` has every frame, event and kind of
//! node, each optional field both there and absent, and the names of the values
//! they are made of. It is written once: a new frame, event or optional field,
//! and a name that only a client sends, adds an entry. Any other change is a
//! new `LIVE_PROTOCOL` and a new file beside this one: also a new kind of node,
//! and a new name that a server sends (a role, a control, a cursor), for an
//! older client reads nothing of a tree that has one. The page's side is held
//! to the same file (rustnative-web `tests/runtime.rs`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustnative_core::wire::{
    WireGesturePolicy, WireInput, WireKind, WireNode, WirePlace, WireTraits, WireWant,
};
use rustnative_core::{
    AccessibilityRole, Alignment, Axis, CalendarDate, Component, Constraints, Control, Cursor,
    DrawList, EdgeInsets, Event, GridPlacement, GridStyle, Idioms, ImageData, ItemExtent, KeyCode,
    KeyModifiers, LayoutDirection, LayoutStyle, Node, NodeId, Overflow, RowStyle, SizeMode, Track,
    VirtualListStyle,
};
use rustnative_sync::live::{
    ClientFrame, HostFacts, LIVE_PROTOCOL, LiveApp, LiveClient, LiveServer, OLDEST_LIVE_PROTOCOL,
    ServerFrame, WireComposition, WireEvent,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const FROZEN: &str = include_str!("fixtures/formats/live-wire-v1.json");

/// A function that names what a value is, or, of none, all the names there
/// are. A variant that is new does not compile until it is named here, and a
/// name that no sample has fails the test.
macro_rules! kinds {
    ($function:ident, $type:ty, $($pattern:pat => $name:literal),+ $(,)?) => {
        fn $function(value: Option<&$type>) -> Vec<&'static str> {
            match value {
                None => vec![$($name),+],
                $(Some($pattern) => vec![$name],)+
            }
        }
    };
}

kinds!(client_kind, ClientFrame,
    ClientFrame::Host(_) => "host",
    ClientFrame::Hello { .. } => "hello",
    ClientFrame::Event { .. } => "event",
);
kinds!(event_kind, WireEvent,
    WireEvent::Click { .. } => "click",
    WireEvent::TextChanged { .. } => "text_changed",
    WireEvent::Toggled { .. } => "toggled",
    WireEvent::ValueChanged { .. } => "value_changed",
    WireEvent::SelectionChanged { .. } => "selection_changed",
    WireEvent::TabSelected { .. } => "tab_selected",
    WireEvent::DateChanged { .. } => "date_changed",
    WireEvent::VisibleRangeChanged { .. } => "visible_range_changed",
    WireEvent::KeyDown { .. } => "key_down",
    WireEvent::AccessibilityAction { .. } => "accessibility_action",
    WireEvent::Composition { .. } => "composition",
);
kinds!(composition_kind, WireComposition,
    WireComposition::Started => "Started",
    WireComposition::Updated { .. } => "Updated",
    WireComposition::Committed { .. } => "Committed",
    WireComposition::Cancelled => "Cancelled",
);
kinds!(server_kind, ServerFrame,
    ServerFrame::Welcome { .. } => "welcome",
    ServerFrame::Outdated { .. } => "outdated",
    ServerFrame::Denied { .. } => "denied",
    ServerFrame::Tree { .. } => "tree",
    ServerFrame::Dom { .. } => "dom",
    ServerFrame::Acknowledged { .. } => "acknowledged",
    ServerFrame::Watch { .. } => "watch",
    ServerFrame::Caret { .. } => "caret",
    ServerFrame::Focus { .. } => "focus",
    ServerFrame::Shortcuts { .. } => "shortcuts",
    ServerFrame::Drain { .. } => "drain",
);
kinds!(node_kind, WireKind,
    WireKind::Label { .. } => "label",
    WireKind::Button { .. } => "button",
    WireKind::TextInput(_) => "text_input",
    WireKind::TabBar { .. } => "tab_bar",
    WireKind::Control { .. } => "control",
    WireKind::Canvas => "canvas",
    WireKind::Surface => "surface",
    WireKind::Foreign { .. } => "foreign",
    WireKind::Column { .. } => "column",
    WireKind::Row { .. } => "row",
);

/// The names `T`'s decoder knows, as its error for a name that is none has
/// them: some of these enums are `#[non_exhaustive]`, so no `match` here would
/// have to name a new one.
fn names_of<T: DeserializeOwned>() -> BTreeSet<String> {
    let error = serde_json::from_value::<T>(json!("?")).err().unwrap().to_string();
    let names: BTreeSet<_> = error.split('`').skip(3).step_by(2).map(ToOwned::to_owned).collect();
    assert!(names.len() > 1, "{error}");
    names
}

/// The values a node or an event is made of, by name.
fn names() -> Value {
    json!({
        "AccessibilityRole": names_of::<AccessibilityRole>(),
        "Alignment": names_of::<Alignment>(),
        "Axis": names_of::<Axis>(),
        "Control": names_of::<Control>(),
        "Cursor": names_of::<Cursor>(),
        "ItemExtent": names_of::<ItemExtent>(),
        "KeyCode": names_of::<KeyCode>(),
        "LayoutDirection": names_of::<LayoutDirection>(),
        "Overflow": names_of::<Overflow>(),
        "SizeMode": names_of::<SizeMode>(),
        "Track": names_of::<Track>(),
        "WireGesturePolicy": names_of::<WireGesturePolicy>(),
        "WireWant": names_of::<WireWant>(),
    })
}

fn control_name(control: &Control) -> String {
    match serde_json::to_value(control).unwrap() {
        Value::String(name) => name,
        control => control.as_object().unwrap().keys().next().unwrap().clone(),
    }
}

fn date() -> CalendarDate {
    CalendarDate::new(2026, 12, 28).unwrap()
}

fn events() -> Vec<WireEvent> {
    let target = || "name".to_owned();
    let composed = |composition| WireEvent::Composition { target: "editor".into(), composition };
    let shortcut = |target| WireEvent::KeyDown {
        target,
        key: KeyCode::Character('s'),
        modifiers: KeyModifiers { ctrl: true, ..KeyModifiers::default() },
        repeated: false,
    };
    vec![
        WireEvent::Click { target: "2~save".into() },
        WireEvent::TextChanged { target: target(), value: "Ada \u{1f600}".into() },
        WireEvent::Toggled { target: target(), on: true },
        WireEvent::ValueChanged { target: target(), value: -3 },
        WireEvent::SelectionChanged { target: target(), index: Some(1) },
        WireEvent::SelectionChanged { target: target(), index: None },
        WireEvent::TabSelected { target: target(), index: 2 },
        WireEvent::DateChanged { target: target(), date: date() },
        WireEvent::VisibleRangeChanged { target: target(), first: 40, last_exclusive: 60 },
        shortcut(Some(target())),
        shortcut(None),
        WireEvent::AccessibilityAction {
            target: "chart".into(),
            element: "bar-1".into(),
            action: "invoke".into(),
        },
        composed(WireComposition::Started),
        composed(WireComposition::Updated { text: "\u{306b}".into(), cursor: 1 }),
        composed(WireComposition::Committed { text: "\u{65e5}\u{672c}".into() }),
        composed(WireComposition::Cancelled),
    ]
}

fn client() -> Vec<ClientFrame> {
    let facts = |focused| HostFacts {
        viewport: (1280, 720),
        safe_area: (20, 5, 30, 7),
        sizes: vec![("chart".into(), 300, 200)],
        focused,
        traits: WireTraits::default(),
    };
    let text = |text: &str| Some(text.to_owned());
    let mut frames = vec![
        ClientFrame::Hello {
            protocol: 1,
            session: text("a1"),
            secret: text("b2"),
            sealed: text("c3"),
            dom: Some(json!({ "scope": "i0-", "flow": { "t": "root" } })),
            env: None,
        },
        ClientFrame::Hello {
            protocol: 1,
            session: None,
            secret: None,
            sealed: None,
            dom: None,
            env: None,
        },
        ClientFrame::Host(facts(Some("name".into()))),
        ClientFrame::Host(facts(None)),
    ];
    frames.extend(
        (1..).zip(events()).map(|(sequence, event)| ClientFrame::Event { event, sequence }),
    );
    // Optional fields that came later, each in a sample of its own: those above
    // are what an older client sends.
    let dark = WireTraits { dark: Some(true), ..WireTraits::default() };
    frames.push(ClientFrame::Hello {
        protocol: 1,
        session: None,
        secret: None,
        sealed: None,
        dom: Some(json!({ "scope": "i0-", "flow": { "t": "root" } })),
        env: Some(WirePlace {
            locale: text("ar"),
            dir: text("rtl"),
            provided: dark.clone(),
            platform: text("macOS"),
        }),
    });
    let traits = WireTraits {
        reduced: Some(false),
        contrast: Some(true),
        coarse: Some(false),
        width: Some(1280),
        ..dark
    };
    frames.push(ClientFrame::Host(HostFacts { traits, ..facts(None) }));
    let idioms = WireTraits { idioms: Some(Idioms::gnome()), ..WireTraits::default() };
    frames.push(ClientFrame::Hello {
        protocol: 1,
        session: None,
        secret: None,
        sealed: None,
        dom: None,
        // Every page says its browser's platform.
        env: Some(WirePlace { provided: idioms, platform: text("macOS"), ..WirePlace::default() }),
    });
    // Since 2026-12-31: the key is held down.
    let event = WireEvent::KeyDown {
        target: text("row-0"),
        key: KeyCode::ArrowDown,
        modifiers: KeyModifiers::default(),
        repeated: true,
    };
    frames.push(ClientFrame::Event { event, sequence: 17 });
    frames
}

fn nodes() -> Vec<Node> {
    let layout = LayoutStyle::new;
    let pixel = ImageData::rgba(1, 1, vec![1, 2, 3, 255], false).unwrap();
    vec![
        Node::label("title", "Notes"),
        Node::button("save", "Save").disabled(true),
        Node::text_input("name", "Ada"),
        Node::text_input("pin", "1234").masked(true),
        Node::tab_bar("tabs", ["One", "Two"], 1, layout()),
        Node::canvas("drawing", DrawList::new(), layout()),
        Node::native_surface("view", layout()),
        Node::foreign("date", "month-calendar", layout()),
        Node::column("list", [Node::label("item", "Milk").with_item_index(4)]),
        Node::virtual_list(
            "rows",
            VirtualListStyle::new(1000, ItemExtent::Fixed(24)),
            [Node::label("row-0", "0")],
        ),
        Node::grid("form", GridStyle::new([Track::Fixed(120), Track::Fraction(1)]), layout(), []),
        Node::row("bar", [Node::label("left", "L"), Node::label("right", "R").hidden(true)]),
        Node::checkbox("agree", "I agree", true),
        Node::radio("small", "Small", false),
        Node::toggle("wifi", "Wi-Fi", true),
        Node::slider("volume", 10, 0, 100),
        Node::progress("loaded", Some(40)),
        Node::progress("waiting", None),
        Node::select("size", ["S", "M"], Some(0)),
        Node::list_box("colour", ["Red", "Blue"], None),
        Node::date_picker("due", date()),
        Node::spinner("count", 1, 0, 99),
        Node::separator("line"),
        Node::link("more", "More"),
        Node::multiline_text("text", "one\ntwo"),
        Node::image("photo", pixel),
    ]
}

/// The nodes as they travel, and one that has all a node may have: a field
/// that is new does not compile until it is here.
fn wire_nodes() -> Vec<WireNode> {
    let mut nodes: Vec<_> = nodes().iter().map(WireNode::from_node).collect();
    let edges = EdgeInsets { top: 1, end: 2, bottom: 3, start: 4 };
    nodes.push(WireNode {
        key: "7~full".into(),
        content: WireKind::Row {
            style: RowStyle {
                padding: edges,
                gap: 8,
                align_items: Alignment::Center,
                overflow: Overflow::Scroll,
            },
            children: Vec::new(),
        },
        layout: LayoutStyle {
            width: SizeMode::Fixed(120),
            height: SizeMode::Fill,
            margin: edges.into(),
            align_self: Some(Alignment::End),
            constraints: Constraints::new()
                .with_min_width(10)
                .with_max_width(200)
                .with_min_height(20)
                .with_max_height(300),
            direction: Some(LayoutDirection::Rtl),
            grid: Some(GridPlacement { row: 1, column: 2, row_span: 3, column_span: 4 }),
        },
        role: AccessibilityRole::Heading { level: 2 },
        name: Some("Name".into()),
        description: Some("What it is".into()),
        focusable: true,
        disabled: true,
        hidden: true,
        opacity: 0.5,
        item_index: Some(9),
        virtualization: Some(VirtualListStyle {
            item_count: 50,
            extent: ItemExtent::Estimated(30),
            overscan: 3,
            axis: Axis::Horizontal,
        }),
        command: Some("save".into()),
        cursor: Some(Cursor::NotAllowed),
        shared_id: Some("hero".into()),
        input: WireInput {
            wants: vec![
                WireWant::Pointer,
                WireWant::Wheel,
                WireWant::Gestures,
                WireWant::DropTarget,
                WireWant::Gamepad,
            ],
            policy: WireGesturePolicy::Simultaneous,
        },
        secret: false,
        read_only: false,
    });
    // Since 2026-12-28.
    nodes.push(WireNode::from_node(&Node::column("code", []).masked(true)));
    // Since 2026-12-31. Without it (every other node here) a control is one to
    // change, as an older server's are.
    let field = Node::text_input("iban", "DE02");
    let info = field.accessibility().clone().read_only(true);
    nodes.push(WireNode::from_node(&field.with_accessibility(info)));
    nodes
}

fn server_frames() -> Vec<ServerFrame> {
    let tree = || Box::new(WireNode::from_node(&Node::label("title", "Notes")));
    let element = || json!({ "t": "div", "a": [["id", "i0-title"]], "c": ["Notes"] });
    let sealed = || Some("c3".to_owned());
    let state = || Some(json!({ "count": 1 }));
    vec![
        ServerFrame::Welcome { protocol: 1, session: "a1".into(), secret: "b2".into() },
        ServerFrame::Outdated { protocol: 1 },
        ServerFrame::Denied { status: 401 },
        ServerFrame::Tree {
            tree: tree(),
            acknowledged: 7,
            snapshot: state(),
            sealed: sealed(),
            refused: vec![6, 7],
        },
        ServerFrame::Tree {
            tree: tree(),
            acknowledged: 0,
            snapshot: None,
            sealed: None,
            refused: Vec::new(),
        },
        ServerFrame::Dom {
            element: element(),
            rules: json!([["a", ".a{color:red}"]]),
            acknowledged: 7,
            snapshot: state(),
            sealed: sealed(),
            refused: vec![6, 7],
        },
        ServerFrame::Dom {
            element: element(),
            rules: json!([]),
            acknowledged: 0,
            snapshot: None,
            sealed: None,
            refused: Vec::new(),
        },
        ServerFrame::Acknowledged {
            acknowledged: 8,
            snapshot: state(),
            sealed: sealed(),
            refused: vec![8],
        },
        ServerFrame::Acknowledged {
            acknowledged: 9,
            snapshot: None,
            sealed: None,
            refused: Vec::new(),
        },
        ServerFrame::Watch { keys: vec!["chart".into()] },
        ServerFrame::Caret { target: "editor".into(), area: (4, 20, 1, 16) },
        ServerFrame::Shortcuts {
            keys: vec![(
                KeyCode::Character('s'),
                KeyModifiers { ctrl: true, ..KeyModifiers::default() },
            )],
            given: Vec::new(),
        },
        ServerFrame::Drain {
            to: "wss://b.example/live".into(),
            after_ms: 250,
            sealed: sealed(),
            acknowledged: 9,
            refused: vec![9],
        },
        ServerFrame::Drain {
            to: String::new(),
            after_ms: 0,
            sealed: None,
            acknowledged: 0,
            refused: Vec::new(),
        },
        ServerFrame::Shortcuts {
            keys: vec![(KeyCode::Enter, KeyModifiers::default())],
            given: vec![(KeyCode::Enter, KeyModifiers::default())],
        },
        // Since 2026-12-31.
        ServerFrame::Focus { target: "row-1".into(), from: Some("row-0".into()) },
        ServerFrame::Focus { target: "row-0".into(), from: None },
    ]
}

/// Each sample is what the file has in its place, read and written; and the
/// samples have all of `all`.
fn holds<T>(part: &str, samples: &[T], all: &[&str], kinds: impl Fn(&T) -> Vec<&'static str>)
where
    T: serde::Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let frozen: Value = serde_json::from_str(FROZEN).unwrap();
    let frozen = frozen[part].as_array().unwrap();
    for (at, sample) in samples.iter().enumerate() {
        let written = serde_json::to_value(sample).unwrap();
        assert_eq!(Some(&written), frozen.get(at), "{part} {at} is written as the file has it");
        assert_eq!(serde_json::from_value::<T>(written).unwrap(), *sample, "{part} {at} is read");
    }
    assert_eq!(samples.len(), frozen.len(), "{part}");
    let there: BTreeSet<_> = samples.iter().flat_map(kinds).collect();
    let missing: Vec<_> = all.iter().filter(|name| !there.contains(*name)).collect();
    assert!(missing.is_empty(), "{part} has no sample of {missing:?}");
}

// OWED 1.9: the Live wire and the wire tree had no version and no frozen
// shape, so nothing told a change that another build could not read.
#[test]
fn live_wire_v1_still_reads_and_writes_the_same() {
    assert_eq!(LIVE_PROTOCOL, 1, "another version has a file of its own");
    holds(
        "client",
        &client(),
        &[client_kind(None), event_kind(None), composition_kind(None)].concat(),
        |frame| {
            let mut kinds = client_kind(Some(frame));
            if let ClientFrame::Event { event, .. } = frame {
                kinds.extend(event_kind(Some(event)));
                if let WireEvent::Composition { composition, .. } = event {
                    kinds.extend(composition_kind(Some(composition)));
                }
            }
            kinds
        },
    );
    holds("server", &server_frames(), &server_kind(None), |frame| server_kind(Some(frame)));
    let nodes = wire_nodes();
    holds("nodes", &nodes, &node_kind(None), |node| node_kind(Some(&node.content)));
    let sampled: BTreeSet<_> = nodes
        .iter()
        .filter_map(|node| match &node.content {
            WireKind::Control { control } => Some(control_name(control)),
            _ => None,
        })
        .collect();
    assert_eq!(sampled, names_of::<Control>(), "each control has a sample");
    let frozen: Value = serde_json::from_str(FROZEN).unwrap();
    assert_eq!(names(), frozen["names"]);
}

// A new optional field does not raise the version: a client of before it reads
// the node without it, as this one does with a field that is to come.
#[test]
fn a_field_that_a_client_does_not_know_is_passed_over() {
    let frozen: Value = serde_json::from_str(FROZEN).unwrap();
    for node in frozen["nodes"].as_array().unwrap() {
        let known: WireNode = serde_json::from_value(node.clone()).unwrap();
        let mut newer = node.clone();
        newer["to_come"] = json!({ "of": ["another", 1] });
        assert_eq!(serde_json::from_value::<WireNode>(newer).unwrap(), known, "{node}");
    }
}

// A peer of before the versions names none, and its frames are version 1's.
#[test]
fn a_peer_that_names_no_version_speaks_version_0() {
    assert_eq!(OLDEST_LIVE_PROTOCOL, 0);
    let hello = json!({ "frame": "hello", "session": null });
    let ClientFrame::Hello { protocol, .. } = serde_json::from_value(hello).unwrap() else {
        unreachable!()
    };
    assert_eq!(protocol, 0);
    let welcome = json!({ "frame": "welcome", "session": "a1", "secret": "b2" });
    let ServerFrame::Welcome { protocol, .. } = serde_json::from_value(welcome).unwrap() else {
        unreachable!()
    };
    assert_eq!(protocol, 0);
}

/// Two buttons, one of which takes the other away, a field and a count of what
/// was heard.
struct Screen {
    gone: bool,
    heard: u32,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { gone: false, heard: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut nodes = vec![
            Node::label("heard", self.heard.to_string()),
            Node::button("remove", "Remove"),
            Node::label("still", "Still"),
        ];
        if !self.gone {
            nodes.push(Node::button("pay", "Pay"));
            nodes.push(Node::text_input("name", ""));
        }
        Node::column("screen", nodes)
    }
    fn update(&mut self, event: Event) {
        self.heard += 1;
        if matches!(event, Event::Click { target } if target == NodeId::from_key("remove")) {
            self.gone = true;
        }
    }
}

struct App;

impl LiveApp for App {
    type Root = Screen;
    fn root(&self, _: Option<Value>) -> Screen {
        Screen::new(())
    }
}

async fn served() -> (Arc<LiveServer<App>>, String) {
    let server = LiveServer::new(App, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(Arc::clone(&server).serve(listener));
    (server, url)
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn says(url: &str, hello: Value) -> Socket {
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    socket.send(Message::Text(hello.to_string())).await.unwrap();
    socket
}

/// The next frame of the server, or `None` once it has closed.
async fn next(socket: &mut Socket) -> Option<Value> {
    loop {
        let said = tokio::time::timeout(Duration::from_secs(10), socket.next()).await;
        match said.expect("the server says something") {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
            Some(Ok(_)) => {}
        }
    }
}

/// The next frame that answers event `sequence`.
async fn answer(socket: &mut Socket, sequence: u64) -> Value {
    loop {
        let frame = next(socket).await.expect("an answer");
        if frame["acknowledged"].as_u64().is_some_and(|done| done >= sequence) {
            return frame;
        }
    }
}

async fn send(socket: &mut Socket, sequence: u64, event: Value) {
    let frame = json!({ "frame": "event", "sequence": sequence, "event": event });
    socket.send(Message::Text(frame.to_string())).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_speaks_with_an_older_page_and_says_which_version_it_does_not_speak() {
    let (server, url) = served().await;
    // A page of before the versions, this build's, and one that names it with
    // a field nobody knows.
    for hello in [
        json!({ "frame": "hello", "session": null }),
        json!({ "frame": "hello", "protocol": 1, "session": null }),
        json!({ "frame": "hello", "protocol": 1, "session": null, "later": [1] }),
    ] {
        let mut socket = says(&url, hello).await;
        let welcome = next(&mut socket).await.unwrap();
        assert_eq!((&welcome["frame"], &welcome["protocol"]), (&json!("welcome"), &json!(1)));
        assert_eq!(next(&mut socket).await.unwrap()["frame"], "tree");
    }
    // A later version's, whose other fields may have any shape.
    let sessions = server.sessions();
    for hello in [
        json!({ "frame": "hello", "protocol": 2, "session": null }),
        json!({ "frame": "hello", "protocol": 9, "session": { "id": 1 } }),
    ] {
        let mut socket = says(&url, hello).await;
        let said = next(&mut socket).await;
        assert_eq!(said, Some(json!({ "frame": "outdated", "protocol": 1 })));
        assert_eq!(next(&mut socket).await, None, "and the connection is over");
    }
    assert_eq!(server.sessions(), sessions, "no session began for them");
}

// Point (b) of the agreement on "refused": today nobody heard of a click that
// came after its button had gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_person_did_and_no_component_was_given_is_told_by_its_number() {
    let (_server, url) = served().await;
    let hello = json!({ "frame": "hello", "protocol": 1, "session": null });
    let mut socket = says(&url, hello).await;
    let welcome = next(&mut socket).await.unwrap();
    let click = |target: &str| json!({ "event": "click", "target": target });
    let composed = |composition| json!({ "event": "composition", "target": "name", "composition": composition });
    let committed = |text: &str| composed(json!({ "Committed": { "text": text } }));
    let mut sequence = 0;
    for (event, refused) in [
        // Given to a component, whether or not it does something with it.
        (click("pay"), false),
        (click("still"), false),
        (click("remove"), false),
        // The node has gone.
        (click("pay"), true),
        (json!({ "event": "text_changed", "target": "name", "value": "Ada" }), true),
        (committed("a"), true),
        // What a page or an input method does by itself as a node goes.
        (
            json!({ "event": "visible_range_changed", "target": "pay", "first": 0, "last_exclusive": 9 }),
            false,
        ),
        (composed(json!("Started")), false),
        (composed(json!("Cancelled")), false),
        (committed(""), false),
        // It cannot be read.
        (json!({ "event": "folded", "target": "still" }), true),
        (json!({ "event": "value_changed", "target": "still", "value": 1e22 }), true),
        (json!({ "event": "visible_range_changed", "target": "still", "first": -1 }), false),
        // Its node could not have sent it, as when the page had another there.
        (json!({ "event": "text_changed", "target": "still", "value": "Ada" }), true),
        (
            json!({ "event": "visible_range_changed", "target": "still", "first": 0, "last_exclusive": 9 }),
            false,
        ),
    ] {
        sequence += 1;
        send(&mut socket, sequence, event.clone()).await;
        let answer = answer(&mut socket, sequence).await;
        let wanted = if refused { json!([sequence]) } else { Value::Null };
        assert_eq!(answer["refused"], wanted, "{event}");
    }
    // The answer may have been lost with the connection: the next one has it.
    drop(socket);
    let hello = json!({
        "frame": "hello", "protocol": 1,
        "session": welcome["session"], "secret": welcome["secret"],
    });
    let mut socket = says(&url, hello).await;
    let again = answer(&mut socket, sequence).await;
    assert_eq!(again["refused"], json!([4, 5, 6, 11, 12, 14]));
}

async fn until(what: &str, check: impl Fn() -> bool) {
    let checked = async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let done = tokio::time::timeout(Duration::from_secs(20), checked).await;
    assert!(done.is_ok(), "timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_client_counts_what_no_component_was_given() {
    let (_server, url) = served().await;
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || client.view().is_some()).await;
    let click = |key: &str| Event::Click { target: NodeId::from_key(key) };
    client.send(&click("remove"));
    client.send(&click("pay"));
    until("the answer", || client.now().0.settled && client.undelivered() > 0).await;
    assert_eq!((client.undelivered(), client.refused()), (1, 0));
}

// The next instance knows nothing of what this one refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_client_counts_what_a_drain_tells_of() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let welcome = json!({ "frame": "welcome", "protocol": 1, "session": "a", "secret": "b" });
        socket.send(Message::Text(welcome.to_string())).await.unwrap();
        while !socket.next().await.unwrap().unwrap().to_text().unwrap().contains("\"click\"") {}
        let drain = json!({
            "frame": "drain", "to": "", "after_ms": 0, "sealed": null,
            "acknowledged": 1, "refused": [1],
        });
        socket.send(Message::Text(drain.to_string())).await.unwrap();
        // Until the client has gone.
        while socket.next().await.is_some_and(|frame| frame.is_ok()) {}
    });
    let client = LiveClient::connect(&url).unwrap();
    client.send(&Event::Click { target: NodeId::from_key("pay") });
    until("the drain", || client.undelivered() > 0).await;
    assert_eq!((client.undelivered(), client.refused()), (1, 0));
}

// A caret is its node's: one that comes back under the same key is new to the
// host, which has to be told again, and only of what the session says of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_client_keeps_a_caret_for_as_long_as_its_node_is_shown() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (say, mut said) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        // Each welcome is on a connection of its own.
        let mut socket = None;
        while let Some(frame) = said.recv().await {
            if frame["frame"] == "welcome" {
                drop(socket.take());
                let (stream, _) = listener.accept().await.unwrap();
                let mut next = tokio_tungstenite::accept_async(stream).await.unwrap();
                next.next().await.unwrap().unwrap();
                socket = Some(next);
            }
            let socket = socket.as_mut().unwrap();
            socket.send(Message::Text(frame.to_string())).await.unwrap();
        }
    });
    let client = LiveClient::connect(&url).unwrap();
    let welcome = |session: &str| json!({ "frame": "welcome", "protocol": 1, "session": session, "secret": "b" });
    let caret =
        |key: &str, left: i32| json!({ "frame": "caret", "target": key, "area": [left, 3, 2, 20] });
    let shown = std::cell::Cell::new(0);
    // A tree with these nodes, which says which one it is.
    let tree = |keys: &[&str]| {
        shown.set(shown.get() + 1);
        let nodes = keys.iter().map(|key| Node::column(*key, []));
        let nodes = nodes.chain([Node::label("shown", shown.get().to_string())]);
        // The editors are not the root's own children.
        let page = Node::column("page", [Node::row("line", nodes)]);
        let frame = ServerFrame::Tree {
            tree: Box::new(WireNode::from_node(&page)),
            acknowledged: 0,
            snapshot: None,
            sealed: None,
            refused: Vec::new(),
        };
        serde_json::to_value(frame).unwrap()
    };
    let last = || {
        let view = client.view().map(|view| format!("{view:?}")).unwrap_or_default();
        view.contains(&format!("text: \"{}\"", shown.get()))
    };
    let has = |wanted: &[(&str, i32)]| {
        let carets = client.now().0.carets;
        let lefts: Vec<_> = carets.iter().map(|(key, area)| (key.as_str(), area.x)).collect();
        lefts == wanted
    };

    say.send(welcome("one")).unwrap();
    say.send(tree(&["left", "right"])).unwrap();
    say.send(caret("left", 1)).unwrap();
    say.send(caret("right", 2)).unwrap();
    // Of a node the client was not shown.
    say.send(caret("nowhere", 3)).unwrap();
    say.send(caret("left", 4)).unwrap();
    until("both carets", || has(&[("left", 4), ("right", 2)])).await;

    say.send(tree(&["right"])).unwrap();
    until("the tree without one", last).await;
    assert!(has(&[("right", 2)]), "the other stays");
    say.send(tree(&["left", "right"])).unwrap();
    until("the tree with both", last).await;
    assert!(has(&[("right", 2)]), "{:?}", client.now().0.carets);

    // The same session on another connection, and then another session.
    say.send(welcome("one")).unwrap();
    say.send(tree(&["left", "right"])).unwrap();
    until("the session's tree", last).await;
    assert!(has(&[("right", 2)]), "{:?}", client.now().0.carets);
    say.send(welcome("two")).unwrap();
    say.send(tree(&["left", "right"])).unwrap();
    until("the other session's tree", last).await;
    assert!(has(&[]), "{:?}", client.now().0.carets);
}

/// A server that says to its first connection that it speaks only `protocol`,
/// and then goes on as a real one would.
async fn outdated_first(protocol: u32) -> String {
    let (server, _) = served().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket.next().await.unwrap().unwrap();
        let said = json!({ "frame": "outdated", "protocol": protocol }).to_string();
        socket.send(Message::Text(said)).await.unwrap();
        drop(socket);
        server.serve(listener).await;
    });
    url
}

// The client keeps what was done and goes on asking: in a rolling deploy the
// next server may be of its own build.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outdated_native_client_says_so_and_loses_nothing() {
    let url = outdated_first(LIVE_PROTOCOL + 1).await;
    let client = LiveClient::connect(&url).unwrap();
    client.send(&Event::Click { target: NodeId::from_key("still") });
    until("that it is told", || client.is_outdated()).await;
    assert!(!client.is_connected());
    until("a server of its build", || client.is_connected() && !client.is_outdated()).await;
    until("the click", || client.now().0.settled).await;
    let shown = client.now().0.view.unwrap();
    let heard = WireNode::from_node(&shown);
    let WireKind::Column { children, .. } = heard.content else { unreachable!() };
    assert!(matches!(&children[0].content, WireKind::Label { text } if text == "1"));
}
