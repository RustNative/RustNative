//! Server-interactive mode (`PLAN.md` Milestone 55's "done when"): a
//! screen held on the server survives a reconnect and a deploy without
//! losing state; typing is echoed at once; a subtree switches from the
//! server to the client carrying its state.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::time::{Duration, Instant};

use rustnative_core::{Component, ComponentTree, Event, Node, NodeId};
use rustnative_sync::live::{
    ClientModules, LiveApp, LiveClient, LiveServer, RenderMode, Subtree, SubtreeProps,
};
use serde_json::{Value, json};

/// A counter with a name field, whose state is its snapshot.
struct Counter {
    count: i64,
    name: String,
    snapshot: Option<Value>,
}

impl Component for Counter {
    type Props = Option<Value>;
    type Message = ();
    fn new(snapshot: Option<Value>) -> Self {
        let snapshot = snapshot.unwrap_or_default();
        let snapshot: Value = snapshot;
        Self {
            count: snapshot["count"].as_i64().unwrap_or(0),
            name: snapshot["name"].as_str().unwrap_or_default().to_owned(),
            snapshot: Some(snapshot),
        }
    }
    fn props(&self) -> &Option<Value> {
        &self.snapshot
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        Node::column(
            "counter",
            [
                Node::label("count", format!("Count {}", self.count)),
                Node::button("increment", "Add one"),
                Node::text_input("name", self.name.clone()),
            ],
        )
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        // Ctrl+K adds one too: a shortcut the session sends the browser.
        context.command(rustnative_core::command::Command::new(ADD, "Add one").shortcut(
            rustnative_core::command::Shortcut::ctrl(rustnative_core::KeyCode::Character('k')),
        ));
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("increment") => self.count += 1,
            Event::Command { id } if id == ADD => self.count += 1,
            Event::TextChanged { target, value } if target == NodeId::from_key("name") => {
                self.name = value;
            }
            _ => {}
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "count": self.count, "name": self.name }))
    }
}

const ADD: rustnative_core::command::CommandId = rustnative_core::command::CommandId::new("add");

struct CounterApp;

impl LiveApp for CounterApp {
    type Root = Counter;
    fn root(&self, snapshot: Option<Value>) -> Counter {
        Counter::new(snapshot)
    }
    fn handoff(&self, state: &Value) -> Option<Value> {
        Some(state.clone())
    }
}

/// The counter, its state for the server alone.
struct PrivateApp;

impl LiveApp for PrivateApp {
    type Root = Counter;
    fn root(&self, snapshot: Option<Value>) -> Counter {
        Counter::new(snapshot)
    }
}

// L7-F8
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_state_stays_on_the_server_unless_the_application_hands_it_over() {
    let server = LiveServer::new(PrivateApp, Duration::from_secs(30));
    server.seal_snapshots(sealer(), Duration::from_secs(120));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    next_frame(&mut socket, "tree").await.unwrap();
    send(&mut socket, 1, json!({ "event": "click", "target": "increment" })).await;
    let tree = next_frame(&mut socket, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 1"));
    assert_eq!(tree["snapshot"], Value::Null, "{tree}");
    assert!(tree["sealed"].is_string(), "what it carries for a resume is sealed");

    // A client that has the component does not start it over from nothing.
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "count").is_some()).await;
    client.send(&click());
    until("a click", || label(&client, "count").as_deref() == Some("Count 1")).await;
    let modules = ClientModules::new();
    modules.register::<Counter>("counter", |snapshot| snapshot);
    let mut tree = ComponentTree::new(Screen::new(SubtreeProps {
        name: "counter".into(),
        mode: RenderMode::Auto,
        client: client.clone(),
        modules,
    }));
    tree.render().unwrap();
    assert_eq!(text_of(&tree, "count").as_deref(), Some("Count 1"));
}

fn label(client: &LiveClient, key: &str) -> Option<String> {
    let view = client.view()?;
    let wire = rustnative_core::wire::WireNode::from_node(&view);
    find(&wire, key)
}

fn find(node: &rustnative_core::wire::WireNode, key: &str) -> Option<String> {
    use rustnative_core::wire::WireKind;
    // A component's node carries its owner in its wire key (`owner~key`).
    if node.key == key || node.key.ends_with(&format!("~{key}")) {
        return match &node.content {
            WireKind::Label { text } => Some(text.clone()),
            WireKind::TextInput(field) => Some(field.value.clone()),
            _ => None,
        };
    }
    match &node.content {
        WireKind::Column { children, .. } | WireKind::Row { children, .. } => {
            children.iter().find_map(|child| find(child, key))
        }
        _ => None,
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The key every instance of the test deployment seals state with.
fn sealer() -> rustnative_server::auth::session::Sealer {
    rustnative_server::auth::session::Sealer::new(&rustnative_server::config::Secret::new([7; 32]))
}

async fn server() -> (std::sync::Arc<LiveServer<CounterApp>>, String) {
    let server = LiveServer::new(CounterApp, Duration::from_secs(30));
    server.seal_snapshots(sealer(), Duration::from_secs(120));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    (server, url)
}

fn click() -> Event {
    Event::Click { target: NodeId::from_key("increment") }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_screen_survives_a_reconnect_and_a_deploy() {
    let (old, old_url) = server().await;
    let client = LiveClient::connect(&old_url);
    until("the first tree", || label(&client, "count").as_deref() == Some("Count 0")).await;
    client.send(&click());
    client.send(&click());
    until("two clicks", || label(&client, "count").as_deref() == Some("Count 2")).await;
    let session = client.session().unwrap();

    // The network drops; the client reconnects to the same session.
    old.drop_connections();
    until("the reconnect", || client.is_connected() && label(&client, "count").is_some()).await;
    client.send(&click());
    until("a third click", || label(&client, "count").as_deref() == Some("Count 3")).await;
    assert_eq!(client.session().unwrap(), session, "the same session: nothing was lost");
    assert_eq!(old.sessions(), 1);

    // A deploy: the old instance drains to the new one.
    let (new, new_url) = server().await;
    old.drain(&new_url, Duration::from_millis(20));
    until("the move", || new.sessions() == 1 && client.is_connected()).await;
    assert_eq!(client.session().unwrap(), session, "the same session, moved");
    until("the state on the new instance", || {
        label(&client, "count").as_deref() == Some("Count 3")
    })
    .await;
    client.send(&click());
    until("a click on the new instance", || label(&client, "count").as_deref() == Some("Count 4"))
        .await;
    assert_eq!(new.sessions(), 1);
    assert_eq!(old.sessions(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_is_echoed_before_the_server_answers() {
    let (_server, url) = server().await;
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "name").is_some()).await;
    client.send(&Event::TextChanged { target: NodeId::from_key("name"), value: "Ada".into() });
    assert_eq!(label(&client, "name").as_deref(), Some("Ada"), "at once, locally");
    until("the server's copy", || client.snapshot().is_some_and(|state| state["name"] == "Ada"))
        .await;
}

// L7-F16: a server of a later build may show a control this client does not
// know; what was done is answered all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_the_client_cannot_read_still_answers_its_events() {
    use futures_util::{SinkExt, StreamExt};
    use rustnative_core::wire::WireNode;
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap()));
    let (stream, _) = listener.accept().await.unwrap();
    let mut server = tokio_tungstenite::accept_async(stream).await.unwrap();
    let tree = WireNode::from_node(&Node::text_input("name", ""));
    for frame in [
        json!({ "frame": "welcome", "session": "one", "secret": "s" }),
        json!({ "frame": "tree", "tree": tree, "acknowledged": 0, "snapshot": null }),
    ] {
        server.send(Message::Text(frame.to_string())).await.unwrap();
    }
    until("the first tree", || label(&client, "name").is_some()).await;
    client.send(&Event::TextChanged { target: NodeId::from_key("name"), value: "Ada".into() });
    assert_eq!(label(&client, "name").as_deref(), Some("Ada"));
    let sequence = loop {
        let Message::Text(text) = server.next().await.unwrap().unwrap() else { continue };
        let frame: Value = serde_json::from_str(&text).unwrap();
        if frame["frame"] == "event" {
            break frame["sequence"].clone();
        }
    };
    let later = json!({
        "frame": "tree", "tree": { "key": "name", "kind": "hologram" },
        "acknowledged": sequence, "snapshot": { "name": "" },
    });
    server.send(Message::Text(later.to_string())).await.unwrap();
    until("the answer", || label(&client, "name").as_deref() == Some("")).await;
    assert_eq!(client.snapshot(), Some(json!({ "name": "" })));
}

/// Hosts a subtree in a component tree, as a client screen would.
struct Screen {
    props: SubtreeProps,
}

impl Component for Screen {
    type Props = SubtreeProps;
    type Message = ();
    fn new(props: SubtreeProps) -> Self {
        Self { props }
    }
    fn props(&self) -> &SubtreeProps {
        &self.props
    }
    fn set_props(&mut self, props: SubtreeProps) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let subtree =
            context.child_with_props::<Subtree, _>("counter", self.props.clone(), Subtree::new);
        Node::column("screen", [subtree])
    }
}

fn text_of(tree: &ComponentTree, key: &str) -> Option<String> {
    find(&rustnative_core::wire::WireNode::from_node(&tree.view()), key)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_mode_moves_to_the_client_with_its_state() {
    let (_server, url) = server().await;
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "count").is_some()).await;
    let modules = ClientModules::new();
    let mut tree = ComponentTree::new(Screen::new(SubtreeProps {
        name: "counter".into(),
        mode: RenderMode::Auto,
        client: client.clone(),
        modules: modules.clone(),
    }));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a render error is kept in the tree's `last_render_error`, which the test does not inspect"
    )]
    let _ = tree.render();
    assert_eq!(text_of(&tree, "count").as_deref(), Some("Count 0"), "server-interactive at first");

    client.send(&click());
    client.send(&click());
    until("the server's two clicks", || client.snapshot().is_some_and(|state| state["count"] == 2))
        .await;

    // The client module arrives; the next render switches, carrying the state.
    modules.register::<Counter>("counter", |snapshot| snapshot);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a render error is kept in the tree's `last_render_error`, which the test does not inspect"
    )]
    let _ = tree.render();
    let view = rustnative_core::wire::WireNode::from_node(&tree.view());
    assert_eq!(
        find(&view, "count").as_deref(),
        Some("Count 2"),
        "the client component took over the state"
    );
}

#[test]
fn a_scrolled_virtual_list_reaches_the_server_as_its_range() {
    use rustnative_sync::live::WireEvent;
    let wire: WireEvent = serde_json::from_value(json!({
        "event": "visible_range_changed", "target": "rows", "first": 40, "last_exclusive": 62,
    }))
    .unwrap();
    let sent = rustnative_core::wire::WireKeys::of(&Node::column("rows", []));
    let event = wire.clone().into_event(&sent).unwrap();
    assert_eq!(
        event,
        Event::VisibleRangeChanged {
            target: NodeId::from_key("rows"),
            range: rustnative_core::VirtualRange { first: 40, last_exclusive: 62 },
        }
    );
    assert_eq!(WireEvent::from_event(&event), Some(wire), "and travels back the same");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_stop_at_the_ceiling_and_a_reconnect_still_gets_in() {
    let (server, url) = server().await;
    server.set_max_sessions(1);
    let first = LiveClient::connect(&url);
    until("the first session", || label(&first, "count").as_deref() == Some("Count 0")).await;
    let second = LiveClient::connect(&url);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(second.session(), None, "a second session would pass the ceiling");
    assert_eq!(server.sessions(), 1);

    server.drop_connections();
    until("the first reconnects", || first.is_connected() && label(&first, "count").is_some())
        .await;
    assert_eq!(server.sessions(), 1, "its own session, not a new one");
}

#[test]
fn a_virtual_elements_action_reaches_the_server() {
    use rustnative_core::AccessibleAction;
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, Rect, VirtualElement};
    use rustnative_sync::live::WireEvent;
    let wire: WireEvent = serde_json::from_value(json!({
        "event": "accessibility_action", "target": "chart", "element": "q2", "action": "invoke",
    }))
    .unwrap();
    let element = |key: &str| {
        AccessibilityInfo::new(AccessibilityRole::Group).element(VirtualElement::new(
            key,
            AccessibilityInfo::new(AccessibilityRole::Button),
            Rect::new(0, 0, 10, 10),
        ))
    };
    let tree = Node::column(
        "page",
        [
            Node::label("chart", "").with_accessibility(element("q2")),
            Node::label("other", "").with_accessibility(element("q3")),
        ],
    );
    let sent = rustnative_core::wire::WireKeys::of(&tree);
    let q2 = NodeId::from_key("q2");
    let event = wire.clone().into_event(&sent).unwrap();
    assert_eq!(
        event,
        Event::AccessibilityAction {
            target: NodeId::from_key("chart"),
            element: Some(q2),
            action: AccessibleAction::Invoke,
        }
    );
    assert_eq!(WireEvent::from_event(&event), Some(wire), "and travels back the same");
    let unknown: WireEvent = serde_json::from_value(json!({
        "event": "accessibility_action", "target": "chart", "element": "q2", "action": "dance",
    }))
    .unwrap();
    assert_eq!(unknown.into_event(&sent), None, "an action this side does not know is dropped");
    let unseen: WireEvent = serde_json::from_value(json!({
        "event": "accessibility_action", "target": "chart", "element": "never-a-key", "action": "invoke",
    }))
    .unwrap();
    assert_eq!(unseen.into_event(&sent), None, "an element no node has names nothing");
    // L3 U37 review L5: an element is resolved on its target only.
    let elsewhere: WireEvent = serde_json::from_value(json!({
        "event": "accessibility_action", "target": "chart", "element": "q3", "action": "invoke",
    }))
    .unwrap();
    assert_eq!(elsewhere.into_event(&sent), None, "another node's element names nothing here");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shortcut_reaches_its_command_on_the_server() {
    let (_server, url) = server().await;
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "count").as_deref() == Some("Count 0")).await;
    let ctrl = rustnative_core::KeyModifiers { ctrl: true, ..Default::default() };
    client.send(&Event::KeyDown {
        target: Some(NodeId::from_key("name")),
        key: rustnative_core::KeyCode::Character('k'),
        modifiers: ctrl,
    });
    until("the command", || label(&client, "count").as_deref() == Some("Count 1")).await;
}

/// Whether the server ends `socket` within `within`.
async fn ended_within<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    within: Duration,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, socket.next()).await {
            Ok(None | Some(Err(_) | Ok(Message::Close(_)))) => return true,
            Ok(Some(Ok(_))) => {}
            Err(_) => return false,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_message_closes_the_connection_and_the_server_keeps_serving() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let (_server, url) = server().await;
    let (mut socket, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    // Before any hello: two megabytes, over the one-megabyte message limit
    // (binary, which a connection otherwise skips while it waits).
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the server is expected to close the oversized connection, so the send may fail"
    )]
    let _ = socket.send(Message::Binary(vec![0; 2 * 1024 * 1024])).await;
    assert!(
        ended_within(&mut socket, Duration::from_secs(5)).await,
        "the oversized message closes"
    );

    let client = LiveClient::connect(&url);
    until("a session after the refusal", || label(&client, "count").as_deref() == Some("Count 0"))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standalone_listener_refuses_a_page_of_another_origin() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let (_server, url) = server().await;
    let mut foreign = url.as_str().into_client_request().unwrap();
    foreign.headers_mut().insert("origin", "https://elsewhere.example".parse().unwrap());
    match tokio_tungstenite::connect_async(foreign).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 403);
        }
        other => panic!("a foreign origin is refused, not {:?}", other.map(|_| ())),
    }

    let mut own = url.as_str().into_client_request().unwrap();
    let origin = url.replacen("ws://", "http://", 1);
    own.headers_mut().insert("origin", origin.parse().unwrap());
    assert!(tokio_tungstenite::connect_async(own).await.is_ok(), "its own origin is let in");
    let client = LiveClient::connect(&url);
    until("a session after the refusal", || label(&client, "count").as_deref() == Some("Count 0"))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_past_the_ceiling_are_closed_and_freed_slots_serve_again() {
    let (server, url) = server().await;
    server.set_max_connections(1);
    // One connection that never says hello holds the only slot.
    let (held, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (mut second, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    assert!(ended_within(&mut second, Duration::from_secs(2)).await, "past the ceiling, closed");

    drop(held);
    let client = LiveClient::connect(&url);
    until("a session once the slot is free", || {
        label(&client, "count").as_deref() == Some("Count 0")
    })
    .await;
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A raw connection that has said `hello`.
async fn raw_hello(url: &str, hello: Value) -> Socket {
    use futures_util::SinkExt;
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    socket.send(tokio_tungstenite::tungstenite::Message::Text(hello.to_string())).await.unwrap();
    socket
}

/// The next server frame whose `frame` is `kind`, within ten seconds.
async fn next_frame(socket: &mut Socket, kind: &str) -> Option<Value> {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                if frame["frame"] == kind {
                    return Some(frame);
                }
            }
            Ok(Some(Ok(_))) => {}
            _ => return None,
        }
    }
}

/// Sends event number `sequence`.
async fn send(socket: &mut Socket, sequence: u64, event: Value) {
    use futures_util::SinkExt;
    let frame = json!({ "frame": "event", "sequence": sequence, "event": event });
    socket.send(tokio_tungstenite::tungstenite::Message::Text(frame.to_string())).await.unwrap();
}

// L7-F16: the clients keep, and show, what was not acknowledged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_that_changes_nothing_on_screen_is_acknowledged() {
    let (_server, url) = server().await;
    let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let tree = next_frame(&mut socket, "tree").await.unwrap();
    assert!(tree["sealed"].is_string());
    // The counter does nothing with a click on its label.
    send(&mut socket, 7, json!({ "event": "click", "target": "count" })).await;
    let answer = next_frame(&mut socket, "acknowledged").await.expect("the event is answered");
    assert_eq!(answer["acknowledged"], 7);
    assert_eq!(answer["snapshot"], json!({ "count": 0, "name": "" }));
    assert!(answer.get("sealed").is_none(), "the client has this state");
    // Nor with a number out of range, or an event only a later build has.
    let unreadable = [
        json!({ "event": "value_changed", "target": "count", "value": 1e22 }),
        json!({ "event": "folded", "target": "count", "by": [1e22] }),
        json!("folded"),
    ];
    for (sequence, event) in (8..).zip(unreadable) {
        send(&mut socket, sequence, event).await;
        let answer = next_frame(&mut socket, "acknowledged").await;
        let answer = answer.expect("an event that cannot be read is answered");
        assert_eq!(answer["acknowledged"], sequence);
    }
    // Or of a frame it has not heard of.
    let frame = json!({ "frame": "gesture", "sequence": 11, "path": [] }).to_string();
    futures_util::SinkExt::send(&mut socket, tokio_tungstenite::tungstenite::Message::Text(frame))
        .await
        .unwrap();
    let answer = next_frame(&mut socket, "acknowledged").await.expect("the frame is answered");
    assert_eq!(answer["acknowledged"], 11);
    // A new connection may be another client's: it is sent all.
    drop(socket);
    let hello =
        json!({ "frame": "hello", "session": welcome["session"], "secret": welcome["secret"] });
    let mut socket = raw_hello(&url, hello).await;
    let again = next_frame(&mut socket, "tree").await.unwrap();
    assert_eq!(again["sealed"], tree["sealed"]);
}

/// A tree frame's text at `key`.
fn frame_text(frame: &Value, key: &str) -> Option<String> {
    let tree: rustnative_core::wire::WireNode =
        serde_json::from_value(frame["tree"].clone()).unwrap();
    find(&tree, key)
}

// L9-F1: an id another client guessed or observed resumes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_client_with_anothers_session_id_gets_a_fresh_session() {
    let (_server, url) = server().await;
    let victim = LiveClient::connect(&url);
    until("the victim's tree", || label(&victim, "name").is_some()).await;
    victim.send(&Event::TextChanged {
        target: NodeId::from_key("name"),
        value: "victim-secret-4111".into(),
    });
    until("the victim's text", || {
        victim.snapshot().is_some_and(|state| state["name"] == "victim-secret-4111")
    })
    .await;
    let id = victim.session().unwrap();

    let mut attacker = raw_hello(&url, json!({ "frame": "hello", "session": id })).await;
    let welcome = next_frame(&mut attacker, "welcome").await.unwrap();
    assert_ne!(welcome["session"], json!(id), "not the victim's session");
    let tree = next_frame(&mut attacker, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "name").as_deref(), Some(""), "a fresh tree");
}

// L9-F2: state a client makes up never becomes the server's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_snapshot_in_hello_is_refused() {
    let (_server, url) = server().await;
    let forged = json!({ "count": 1_000_000, "name": "forged" });
    let mut socket = raw_hello(
        &url,
        json!({ "frame": "hello", "session": null, "snapshot": forged, "sealed": "AAAA" }),
    )
    .await;
    let tree = next_frame(&mut socket, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 0"));
}

/// Buttons a person cannot act on, and one they can; the label lists the
/// clicks `update` saw.
struct Guarded {
    clicks: Vec<String>,
}

impl Component for Guarded {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { clicks: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "guarded",
            [
                Node::button("delete", "Delete").disabled(true),
                Node::button("approve", "Approve").hidden(true),
                Node::column("closed", [Node::button("inside", "Inside")]).hidden(true),
                Node::button("ok", "Ok"),
                Node::label("clicks", self.clicks.join(",")),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { target } = event {
            for key in ["delete", "approve", "inside", "ok", "never-rendered"] {
                if target == NodeId::from_key(key) {
                    self.clicks.push(key.to_owned());
                }
            }
        }
    }
}

struct GuardedApp;

impl LiveApp for GuardedApp {
    type Root = Guarded;
    fn root(&self, _: Option<Value>) -> Guarded {
        Guarded::new(())
    }
}

// L9-F3: a click at a disabled, hidden, or never-rendered node never
// reaches `update`, though the wire can name any key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_at_a_disabled_or_hidden_node_never_reaches_update() {
    let server = LiveServer::new(GuardedApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(server.serve(listener));
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "clicks").is_some()).await;
    for key in ["delete", "approve", "inside", "never-rendered", "ok"] {
        client.send(&Event::Click { target: NodeId::from_key(key) });
    }
    until("the enabled click", || label(&client, "clicks").is_some_and(|c| c.contains("ok"))).await;
    assert_eq!(label(&client, "clicks").as_deref(), Some("ok"));
}

// L9-F48: a resume while the old socket is still open leaves the new
// socket attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_while_the_old_socket_is_open_keeps_the_new_one() {
    use futures_util::SinkExt;
    let (_server, url) = server().await;
    let mut first = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut first, "welcome").await.unwrap();
    let hello = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
    });
    let mut second = raw_hello(&url, hello).await;
    let resumed = next_frame(&mut second, "welcome").await.unwrap();
    assert_eq!(resumed["session"], welcome["session"], "resumed by its owner");
    assert!(next_frame(&mut second, "tree").await.is_some());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let click = json!({
        "frame": "event", "sequence": 1, "event": { "event": "click", "target": "increment" },
    });
    second.send(tokio_tungstenite::tungstenite::Message::Text(click.to_string())).await.unwrap();
    let tree = next_frame(&mut second, "tree").await.expect("the new socket still receives");
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 1"));
}

// L9-F4: a client sending frames without pause is cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_flooding_frames_is_closed() {
    use futures_util::SinkExt;
    let (_server, url) = server().await;
    let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    assert!(next_frame(&mut socket, "welcome").await.is_some());
    let host =
        json!({ "frame": "host", "viewport": [1, 1], "safe_area": [0, 0, 0, 0], "sizes": [] });
    for _ in 0..2000 {
        let frame = tokio_tungstenite::tungstenite::Message::Text(host.to_string());
        if socket.send(frame).await.is_err() {
            break;
        }
    }
    assert!(ended_within(&mut socket, Duration::from_secs(5)).await, "the flood is closed");
}

// L9-F2: sealed state opens only for the session and secret it was sealed
// to, and only under the deployment's key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sealed_state_resumes_only_its_own_session() {
    use futures_util::SinkExt;
    let (_old, old_url) = server().await;
    let mut socket = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let click = json!({
        "frame": "event", "sequence": 1, "event": { "event": "click", "target": "increment" },
    });
    socket.send(tokio_tungstenite::tungstenite::Message::Text(click.to_string())).await.unwrap();
    let mut sealed = None;
    while sealed.is_none() {
        let tree = next_frame(&mut socket, "tree").await.unwrap();
        if frame_text(&tree, "count").as_deref() == Some("Count 1") {
            sealed = Some(tree["sealed"].clone());
        }
    }
    let sealed = sealed.unwrap();
    assert!(sealed.is_string(), "the state travels sealed");

    // Another instance of the deployment: only the owner resumes the state.
    let (_new, new_url) = server().await;
    let resume = |secret: &Value| {
        json!({
            "frame": "hello", "session": welcome["session"], "secret": secret, "sealed": sealed,
        })
    };
    let mut owner = raw_hello(&new_url, resume(&welcome["secret"])).await;
    let tree = next_frame(&mut owner, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 1"), "the owner's state");
    let mut stranger = raw_hello(&new_url, resume(&json!("0".repeat(32)))).await;
    let tree = next_frame(&mut stranger, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 0"), "not for another secret");

    // An instance with another key, or none, opens nothing.
    let unkeyed = LiveServer::new(CounterApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unkeyed_url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(unkeyed.serve(listener));
    let mut elsewhere = raw_hello(&unkeyed_url, resume(&welcome["secret"])).await;
    let tree = next_frame(&mut elsewhere, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 0"), "no key, no state");
    assert!(tree.get("sealed").is_none(), "and none leaves it");
}

// L9-F4: one client address cannot take every session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_client_cannot_hold_more_than_its_share_of_sessions() {
    let (server, url) = server().await;
    server.set_max_sessions_per_client(2);
    let mut first = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut first, "welcome").await.unwrap();
    let mut second = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    assert!(next_frame(&mut second, "welcome").await.is_some());
    let mut third = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    assert!(next_frame(&mut third, "welcome").await.is_none(), "past its share, closed");
    assert_eq!(server.sessions(), 2);

    drop(first);
    let hello = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
    });
    let mut again = raw_hello(&url, hello).await;
    assert!(next_frame(&mut again, "welcome").await.is_some(), "its own reconnect gets in");
}

// L9-F4: typing done while the connection was down reaches the server
// without tripping the frame rate it enforces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_offline_typing_arrives_within_the_frame_rate() {
    let address = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let url = format!("ws://{address}");
    let client = LiveClient::connect(&url);
    let mut text = String::new();
    for _ in 0..1000 {
        text.push('a');
        client.send(&Event::TextChanged { target: NodeId::from_key("name"), value: text.clone() });
    }
    let server = LiveServer::new(CounterApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    until("the typing", || client.snapshot().is_some_and(|state| state["name"] == text.as_str()))
        .await;
    client.send(&click());
    until("a click after it", || label(&client, "count").as_deref() == Some("Count 1")).await;
}

/// A server holding a disconnected session for `grace`, sealing with the
/// test deployment's key.
async fn server_with_grace(grace: Duration) -> (std::sync::Arc<LiveServer<CounterApp>>, String) {
    let server = LiveServer::new(CounterApp, grace);
    server.seal_snapshots(sealer(), Duration::from_secs(120));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    (server, url)
}

/// Clicks `increment` on `socket` until its tree shows `count`, and
/// returns that tree's sealed state.
async fn click_to(socket: &mut Socket, count: i64, sequence: &mut u64) -> Value {
    *sequence += 1;
    send(socket, *sequence, json!({ "event": "click", "target": "increment" })).await;
    loop {
        let tree = next_frame(socket, "tree").await.unwrap();
        if frame_text(&tree, "count") == Some(format!("Count {count}")) {
            return tree["sealed"].clone();
        }
    }
}

fn resume_hello(welcome: &Value, sealed: &Value) -> Value {
    json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
        "sealed": sealed,
    })
}

// U01 review I1: hellos arriving together cannot overshoot a client's share.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_hellos_cannot_overshoot_a_clients_share() {
    // Several rounds: the race, when there is one, shows in most of them.
    for _ in 0..5 {
        let (server, url) = server().await;
        server.set_max_sessions_per_client(2);
        let hellos = (0..24).map(|_| {
            let url = url.clone();
            tokio::spawn(async move {
                let hello = json!({ "frame": "hello", "session": null });
                let mut socket = raw_hello(&url, hello).await;
                let welcomed = next_frame(&mut socket, "welcome").await.is_some();
                (socket, welcomed)
            })
        });
        let mut held = Vec::new();
        for hello in hellos.collect::<Vec<_>>() {
            held.push(hello.await.unwrap());
        }
        let welcomed = held.iter().filter(|(_, welcomed)| *welcomed).count();
        assert!(welcomed <= 2, "{welcomed} sessions for one client");
        assert!(server.sessions() <= 2);
    }
}

// U01 review I2: an older seal never rolls a session back or forks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_seal_cannot_roll_a_session_back() {
    let (_old, old_url) = server_with_grace(Duration::from_secs(30)).await;
    let mut socket = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let mut sequence = 0;
    let one = click_to(&mut socket, 1, &mut sequence).await;
    let two = click_to(&mut socket, 2, &mut sequence).await;

    // The deploy's new instance: the latest seal resumes the same session.
    let (new, new_url) = server_with_grace(Duration::from_millis(1)).await;
    let mut moved = raw_hello(&new_url, resume_hello(&welcome, &two)).await;
    let resumed = next_frame(&mut moved, "welcome").await.unwrap();
    assert_eq!(resumed["session"], welcome["session"], "the session itself moved");
    let tree = next_frame(&mut moved, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 2"));

    // While it is held, the older seal only reaches it, as it is now.
    let mut again = raw_hello(&new_url, resume_hello(&welcome, &one)).await;
    let tree = next_frame(&mut again, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 2"), "no rollback");
    drop((moved, again));

    // Once the session is gone, the older seal opens nothing.
    until("the session's end", || new.sessions() == 0).await;
    let mut late = raw_hello(&new_url, resume_hello(&welcome, &one)).await;
    let tree = next_frame(&mut late, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 0"), "an older seal is refused");
    let mut latest = raw_hello(&new_url, resume_hello(&welcome, &two)).await;
    let tree = next_frame(&mut latest, "tree").await.unwrap();
    assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 2"), "the latest still opens");
}

// U01 review m4: a client presenting its own id and secret with another
// session's seal, or a tampered one, starts fresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_or_tampered_seal_with_ones_own_id_is_refused() {
    let (_old, old_url) = server().await;
    let mut victim = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    assert!(next_frame(&mut victim, "welcome").await.is_some());
    let mut sequence = 0;
    let foreign = click_to(&mut victim, 1, &mut sequence).await;
    let mut attacker = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut attacker, "welcome").await.unwrap();
    let mut sequence = 0;
    let own = click_to(&mut attacker, 1, &mut sequence).await;
    let mut tampered = own.as_str().unwrap().to_owned().into_bytes();
    let middle = tampered.len() / 2;
    tampered[middle] = if tampered[middle] == b'A' { b'B' } else { b'A' };
    let tampered = json!(String::from_utf8(tampered).unwrap());

    let (_new, new_url) = server().await;
    for sealed in [&foreign, &tampered] {
        let mut socket = raw_hello(&new_url, resume_hello(&welcome, sealed)).await;
        let tree = next_frame(&mut socket, "tree").await.unwrap();
        assert_eq!(frame_text(&tree, "count").as_deref(), Some("Count 0"));
    }
}

// E3: a key longer than any the server renders is dropped, not dispatched.
#[test]
fn an_oversized_wire_key_is_dropped() {
    use rustnative_sync::live::WireEvent;
    let event = WireEvent::Click { target: "k".repeat(64 * 1024) };
    assert_eq!(event.into_event(&rustnative_core::wire::WireKeys::default()), None);
}

// L3-F33: an event names a node the session sent, or nothing.
#[test]
fn an_event_for_a_key_the_session_never_sent_is_dropped() {
    use rustnative_sync::live::WireEvent;
    let sent =
        rustnative_core::wire::WireKeys::of(&Node::column("form", [Node::button("save", "Save")]));
    let before = NodeId::interned_keys();
    for target in ["approve", "7~approve", "#12", "~save"] {
        let event = WireEvent::Click { target: target.to_owned() };
        assert_eq!(event.into_event(&sent), None, "{target}");
        let key = WireEvent::KeyDown {
            target: Some(target.to_owned()),
            key: rustnative_core::KeyCode::Enter,
            modifiers: rustnative_core::KeyModifiers::default(),
        };
        assert_eq!(key.into_event(&sent), None, "{target}");
    }
    assert_eq!(NodeId::interned_keys(), before, "nothing was interned");
    let save = WireEvent::Click { target: "save".to_owned() };
    assert_eq!(save.into_event(&sent), Some(Event::Click { target: NodeId::from_key("save") }));
}

// L3-F33: a peer that floods a session with events for targets it was
// never sent grows nothing — resolving a key off the wire never interns
// (or pins) it, so the thread's interner keeps its size.
#[test]
fn fifty_thousand_events_to_unknown_targets_leave_the_interner_as_it_was() {
    use rustnative_sync::live::WireEvent;
    let sent =
        rustnative_core::wire::WireKeys::of(&Node::column("form", [Node::button("save", "Save")]));
    let before = NodeId::interned_keys();
    for index in 0..50_000 {
        let unknown = format!("{index}~flood-{index}");
        let event = match index % 4 {
            0 => WireEvent::Click { target: unknown },
            1 => WireEvent::KeyDown {
                target: Some(unknown),
                key: rustnative_core::KeyCode::Enter,
                modifiers: rustnative_core::KeyModifiers::default(),
            },
            // A known node, an element no node was ever given.
            2 => WireEvent::AccessibilityAction {
                target: "save".to_owned(),
                element: unknown,
                action: "invoke".to_owned(),
            },
            _ => WireEvent::AccessibilityAction {
                target: unknown.clone(),
                element: unknown,
                action: "invoke".to_owned(),
            },
        };
        assert_eq!(event.into_event(&sent), None, "event {index}");
    }
    assert_eq!(NodeId::interned_keys(), before, "the flood interned keys");
}

/// A server component nested in the root, with a button of its own.
struct Panel {
    count: i64,
}

impl Component for Panel {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "panel",
            [Node::label("count", format!("Count {}", self.count)), Node::button("inc", "Add")],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { target } = event {
            if target.local_key().as_deref() == Some("inc") {
                self.count += 1;
            }
        }
    }
}

struct Shell;

impl Component for Shell {
    type Props = Option<Value>;
    type Message = ();
    fn new(_: Option<Value>) -> Self {
        Self
    }
    fn props(&self) -> &Option<Value> {
        &None
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        Node::column("shell", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let panel = context.child::<Panel>("panel");
        Node::column("shell", [panel])
    }
}

struct ShellApp;

impl LiveApp for ShellApp {
    type Root = Shell;
    fn root(&self, snapshot: Option<Value>) -> Shell {
        Shell::new(snapshot)
    }
}

fn button_of(view: &Node) -> NodeId {
    let mut button = None;
    view.visit(&mut |node, _, _| {
        if matches!(node, Node::Button(_)) {
            button = Some(node.id());
        }
    });
    button.expect("the view shows the button")
}

// U37 fix round 1 (H1): a client names a nested component's node by the
// key it arrived under, and the server finds the node it sent.
#[test]
fn a_click_on_a_nested_components_node_round_trips() {
    use rustnative_core::wire::{WireKeys, WireNode};
    use rustnative_sync::live::WireEvent;
    let mut tree = ComponentTree::new(Shell);
    #[expect(clippy::let_underscore_must_use, reason = "the test inspects the view instead")]
    let _ = tree.render();
    let view = tree.view();
    let keys = WireKeys::of(&view);
    let client = WireNode::from_node(&view).into_node();
    let wire = WireEvent::from_event(&Event::Click { target: button_of(&client) }).unwrap();
    assert_eq!(
        wire.into_event(&keys),
        Some(Event::Click { target: button_of(&view) }),
        "the server finds the node it sent"
    );
}

// U37 fix round 1 (H1): a node sent without a key (`#n`) is named back
// the same way.
#[test]
fn a_click_on_a_node_without_a_key_names_it_as_sent() {
    use rustnative_core::wire::WireNode;
    use rustnative_sync::live::WireEvent;
    let mut wire = WireNode::from_node(&Node::button("x", "X"));
    wire.key = "#7".into();
    let client = wire.into_node();
    assert_eq!(
        WireEvent::from_event(&Event::Click { target: client.id() }),
        Some(WireEvent::Click { target: "#7".into() })
    );
}

// U37 fix round 1 (H1), end to end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_client_clicks_a_nested_components_button() {
    let server = LiveServer::new(ShellApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    let client = LiveClient::connect(&url);
    until("the first tree", || label(&client, "count").as_deref() == Some("Count 0")).await;
    client.send(&Event::Click { target: button_of(&client.view().unwrap()) });
    until("the click on the nested button", || {
        label(&client, "count").as_deref() == Some("Count 1")
    })
    .await;
}
