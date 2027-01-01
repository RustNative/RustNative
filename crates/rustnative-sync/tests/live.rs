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

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Component, ComponentTree, Event, Node, NodeId,
};
use rustnative_sync::live::{
    ClientModules, LiveApp, LiveClient, LiveConnect, LiveServer, RenderMode, Subtree, SubtreeProps,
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
    let client = LiveClient::connect(&url).unwrap();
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

/// What `future` gives, or a failure that says what it waited for.
async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    let given = tokio::time::timeout(Duration::from_secs(10), future).await;
    given.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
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
    let (new, new_url) = server().await;
    let client = LiveConnect::to(&old_url).instances([&*new_url]).connect().unwrap();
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
    old.instances([new_url.clone()]).unwrap();
    old.drain(&new_url, Duration::from_millis(20)).unwrap();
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
    until("the end of the old connection", || old.sessions() == 0).await;
}

// Whole-branch review, finding 5: the connection went on for ever, and its
// session with it, so one client had all the sessions it may have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_screen_can_be_opened_again_and_again() {
    let (server, url) = server().await;
    for _ in 0..=rustnative_sync::live::DEFAULT_MAX_SESSIONS_PER_CLIENT {
        let client = LiveClient::connect(&url).unwrap();
        until("a tree", || client.view().is_some()).await;
        // One clone is enough to keep it.
        let same = client.clone();
        drop(client);
        assert!(same.is_connected());
    }
    until("the last session's end", || server.sessions() == 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_is_echoed_before_the_server_answers() {
    let (_server, url) = server().await;
    let client = LiveClient::connect(&url).unwrap();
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
    let client = LiveClient::connect(&format!("ws://{}", listener.local_addr().unwrap())).unwrap();
    let (stream, _) = within("the client to connect", listener.accept()).await.unwrap();
    let shaken = tokio_tungstenite::accept_async(stream);
    let mut server = within("the client's handshake", shaken).await.unwrap();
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
    let event = async {
        loop {
            let Message::Text(text) = server.next().await.unwrap().unwrap() else { continue };
            let frame: Value = serde_json::from_str(&text).unwrap();
            if frame["frame"] == "event" {
                break frame["sequence"].clone();
            }
        }
    };
    let sequence = within("the client to send what was typed", event).await;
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
    fn update(&mut self, event: Event) {
        // What is typed in no node names the mode.
        if let Event::TextInput { target: None, text } = event {
            let here = text == "client";
            self.props.mode =
                if here { RenderMode::ClientInteractive } else { RenderMode::ServerInteractive };
        }
    }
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
    let client = LiveClient::connect(&url).unwrap();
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
    let first = LiveClient::connect(&url).unwrap();
    until("the first session", || label(&first, "count").as_deref() == Some("Count 0")).await;
    let second = LiveClient::connect(&url).unwrap();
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
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "count").as_deref() == Some("Count 0")).await;
    let ctrl = rustnative_core::KeyModifiers { ctrl: true, ..Default::default() };
    client.send(&Event::key_down(
        Some(NodeId::from_key("name")),
        rustnative_core::KeyCode::Character('k'),
        ctrl,
    ));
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

    let client = LiveClient::connect(&url).unwrap();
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
    let client = LiveClient::connect(&url).unwrap();
    until("a session after the refusal", || label(&client, "count").as_deref() == Some("Count 0"))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_past_the_ceiling_are_closed_and_freed_slots_serve_again() {
    let (server, url) = server().await;
    server.set_max_connections(1);
    // One connection that never says hello holds the only slot.
    let (held, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    // Refused as it is accepted: its handshake would take a place as well.
    let second = tokio_tungstenite::connect_async(url.as_str()).await;
    assert!(second.is_err(), "past the ceiling, closed");

    drop(held);
    let client = LiveClient::connect(&url).unwrap();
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
    frame_where(socket, |frame| frame["frame"] == kind).await
}

/// The next server frame that is `wanted`, within ten seconds.
async fn frame_where(socket: &mut Socket, wanted: impl Fn(&Value) -> bool) -> Option<Value> {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                if wanted(&frame) {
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
    // An answer has a seal of its own: it names the event.
    assert!(answer["sealed"].is_string() && answer["sealed"] != tree["sealed"]);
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
    assert!(answer["sealed"].is_string());
    // A new connection may be another client's: it is sent all.
    drop(socket);
    let hello =
        json!({ "frame": "hello", "session": welcome["session"], "secret": welcome["secret"] });
    let mut socket = raw_hello(&url, hello).await;
    let again = next_frame(&mut socket, "tree").await.unwrap();
    assert_eq!(again["sealed"], answer["sealed"]);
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
    let victim = LiveClient::connect(&url).unwrap();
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
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "clicks").is_some()).await;
    for key in ["delete", "approve", "inside", "never-rendered", "ok"] {
        client.send(&Event::Click { target: NodeId::from_key(key) });
    }
    until("the enabled click", || label(&client, "clicks").is_some_and(|c| c.contains("ok"))).await;
    assert_eq!(label(&client, "clicks").as_deref(), Some("ok"));
}

const DELETE: rustnative_core::CommandId = rustnative_core::CommandId::new("live.delete");

/// Delete on Ctrl+D, an enabled command, with the controls `buttons` makes;
/// the label counts how often it ran.
struct Deleting {
    buttons: fn() -> Vec<Node>,
    ran: u32,
}

impl Component for Deleting {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { buttons: Vec::new, ran: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = (self.buttons)();
        children.push(Node::text_input("name", ""));
        children.push(Node::label("ran", self.ran.to_string()));
        Node::column("deleting", children)
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let key = rustnative_core::KeyCode::Character('d');
        let shortcut = rustnative_core::Shortcut::ctrl(key);
        context.command(rustnative_core::Command::new(DELETE, "Delete").shortcut(shortcut));
        self.view()
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Command { id } if id == DELETE) {
            self.ran += 1;
        }
    }
}

/// What an application shows of a command, at each render.
type Buttons = fn() -> Vec<Node>;

struct DeletingApp(Buttons);

impl LiveApp for DeletingApp {
    type Root = Deleting;
    fn root(&self, _: Option<Value>) -> Deleting {
        Deleting { buttons: self.0, ran: 0 }
    }
}

// L9-F3: a client that writes its own frames ran the command of a button it
// was not to press, by its shortcut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shortcut_frame_never_runs_what_no_button_offers() {
    fn button() -> Node {
        Node::button("delete", "Delete").with_command(DELETE)
    }
    let cases: [(&str, Buttons, bool); 6] = [
        ("usable", || vec![button()], true),
        ("disabled", || vec![button().disabled(true)], false),
        ("hidden", || vec![button().hidden(true)], false),
        ("in a disabled row", || vec![Node::row("row", [button()]).disabled(true)], false),
        ("in a hidden row", || vec![Node::row("row", [button()]).hidden(true)], false),
        ("without a button", Vec::new, true),
    ];
    for (shown, buttons, runs) in cases {
        let (_server, url) = server_for(DeletingApp(buttons), Duration::from_secs(30)).await;
        let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
        // What the browser is to keep for the session: no key that does nothing.
        let shortcuts = next_frame(&mut socket, "shortcuts").await.unwrap();
        assert_eq!(shortcuts["keys"].as_array().unwrap().len(), usize::from(runs), "{shown}");
        let mut ran = 0;
        let targets = [Value::Null, json!("name"), json!("delete")];
        for (sequence, target) in (1..).zip(targets) {
            // A key it was never sent names nothing.
            let known = target != "delete" || shown != "without a button";
            let key = json!({
                "event": "key_down", "target": target, "key": { "Character": "d" },
                "modifiers": { "shift": false, "ctrl": true, "alt": false, "meta": false },
            });
            send(&mut socket, sequence, key).await;
            let answered = |frame: &Value| frame["acknowledged"].as_u64() == Some(sequence);
            let frame = frame_where(&mut socket, answered).await.expect("each is answered");
            ran += u32::from(runs && known);
            let expected = (runs && known).then(|| ran.to_string());
            // No tree: nothing changed.
            let shows = (frame["frame"] == "tree").then(|| frame_text(&frame, "ran")).flatten();
            assert_eq!(shows, expected, "{shown}, the focus at {target}");
        }
    }
}

/// Hears keys in its field, and has a command for Ctrl+Enter and for Ctrl+Z.
#[derive(Default)]
struct Pressing(Vec<&'static str>);

const SEND: rustnative_core::CommandId = rustnative_core::CommandId::new("send");
const UNDO: rustnative_core::CommandId = rustnative_core::CommandId::new("undo");

impl Component for Pressing {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let heard = Node::label("heard", self.0.join(" "));
        Node::column("pressing", [Node::text_input("name", ""), heard])
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        use rustnative_core::{Command, KeyCode, Shortcut};
        for (id, key) in [(SEND, KeyCode::Enter), (UNDO, KeyCode::Character('z'))] {
            context.command(Command::new(id, "It").shortcut(Shortcut::ctrl(key)));
        }
        self.view()
    }
    fn update(&mut self, event: Event) {
        self.0.push(match event {
            Event::Command { id } if id == SEND => "send",
            Event::Command { .. } => "undo",
            Event::KeyDown { repeated: true, .. } => "held",
            Event::KeyDown { .. } => "down",
            _ => return,
        });
    }
}

struct PressingApp;

impl LiveApp for PressingApp {
    type Root = Pressing;
    fn root(&self, _: Option<Value>) -> Pressing {
        Pressing::default()
    }
}

/// What a session of [`Pressing`] makes of a key that is held down.
const HELD: &str = "send undo undo undo down held held";

// Second pass over the hosts, 7: the wire did not say that a key is held down,
// so a session ran the command of a held Ctrl+Enter again and again. A client
// of an earlier build leaves it out: each is a press.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_that_is_held_down_at_a_client_is_held_down_in_the_session() {
    let earlier = "send send send undo undo undo down down down";
    for (says_so, wanted) in [(true, HELD), (false, earlier)] {
        let (_server, url) = server_for(PressingApp, Duration::from_secs(30)).await;
        let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
        assert!(next_frame(&mut socket, "tree").await.is_some());
        let mut sequence = 0;
        let mut heard = None;
        for (key, ctrl) in [("Enter", true), ("z", true), ("ArrowDown", false)] {
            let code = if key == "z" { json!({ "Character": "z" }) } else { json!(key) };
            for repeated in [false, true, true] {
                sequence += 1;
                let mut event = json!({
                    "event": "key_down", "target": "name", "key": code,
                    "modifiers": { "shift": false, "ctrl": ctrl, "alt": false, "meta": false },
                });
                if says_so {
                    event["repeated"] = json!(repeated);
                }
                send(&mut socket, sequence, event).await;
                let answered = |frame: &Value| frame["acknowledged"].as_u64() == Some(sequence);
                let frame = frame_where(&mut socket, answered).await.expect("each is answered");
                if frame["frame"] == "tree" {
                    heard = frame_text(&frame, "heard");
                }
            }
        }
        assert_eq!(heard.as_deref(), Some(wanted), "says so: {says_so}");
    }
}

// The same, for a native client: its host says it, and the session is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_client_says_of_a_key_that_it_is_held_down() {
    use rustnative_core::{KeyCode, KeyModifiers};
    let (_server, url) = server_for(PressingApp, Duration::from_secs(30)).await;
    let client = LiveClient::connect(&url).unwrap();
    until("the field", || label(&client, "heard").is_some()).await;
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    let keys = [
        (KeyCode::Enter, ctrl),
        (KeyCode::Character('z'), ctrl),
        (KeyCode::ArrowDown, KeyModifiers::default()),
    ];
    for (key, modifiers) in keys {
        for repeated in [false, true, true] {
            let target = Some(NodeId::from_key("name"));
            client.send(&Event::KeyDown { target, key, modifiers, repeated });
        }
    }
    // Its last key is heard after all that came before it.
    until("the last key", || {
        label(&client, "heard").is_some_and(|heard| heard.split(' ').count() >= 7)
    })
    .await;
    assert_eq!(label(&client, "heard").as_deref(), Some(HELD));
}

/// A dialog that gives Delete the key Enter, if it is `enabled`.
struct Confirming(bool);

impl Component for Confirming {
    type Props = bool;
    type Message = ();
    fn new(enabled: bool) -> Self {
        Self(enabled)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, enabled: bool) {
        self.0 = enabled;
    }
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Delete?");
        Node::column("confirming", [Node::label("text", "Delete?")]).with_accessibility(info)
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let shortcut = rustnative_core::Shortcut::ctrl(rustnative_core::KeyCode::Character('d'));
        let delete = rustnative_core::Command::new(DELETE, "Delete").shortcut(shortcut);
        context.command(delete.enabled(self.0));
        context.bind_shortcut(DELETE, rustnative_core::Shortcut::ENTER);
        self.view()
    }
    fn update(&mut self, _: Event) {}
}

struct ConfirmingApp(bool);

impl LiveApp for ConfirmingApp {
    type Root = Confirming;
    fn root(&self, _: Option<Value>) -> Confirming {
        Confirming::new(self.0)
    }
}

// The browser cannot ask whether a key repeats, or belongs to the button with
// the focus, before it takes the key: it is told which keys ask for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_is_told_which_keys_a_dialog_gives() {
    for (enabled, keys) in
        [(true, json!(["Enter", { "Character": "d" }])), (false, json!(["Enter"]))]
    {
        let (_server, url) = server_for(ConfirmingApp(enabled), Duration::from_secs(30)).await;
        let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
        let frame = next_frame(&mut socket, "shortcuts").await.unwrap();
        let named = |field: &str| {
            let mut keys: Vec<_> =
                frame[field].as_array().unwrap().iter().map(|key| key[0].clone()).collect();
            keys.sort_by_key(|key| !key.is_string());
            Value::from(keys)
        };
        assert_eq!(named("keys"), keys, "enabled: {enabled}");
        assert_eq!(named("given"), json!(["Enter"]), "enabled: {enabled}");
    }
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
    let client = LiveClient::connect(&url).unwrap();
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
    server_for(CounterApp, grace).await
}

/// [`server_with_grace`], of `app`.
async fn server_for<A: LiveApp>(
    app: A,
    grace: Duration,
) -> (std::sync::Arc<LiveServer<A>>, String) {
    let server = LiveServer::new(app, grace);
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

/// [`server_with_grace`], which records the seals it opens in `db`.
async fn server_on(
    db: &rustnative_server::db::Db,
    grace: Duration,
) -> (std::sync::Arc<LiveServer<CounterApp>>, String) {
    let (server, url) = server_with_grace(grace).await;
    server.seal_snapshots_once(sealer(), Duration::from_secs(120), db.clone()).unwrap();
    (server, url)
}

/// What `count` shows first, and the seal sent with it, to a client that
/// comes to `url` with `sealed`.
async fn resumed_at(url: &str, welcome: &Value, sealed: &Value) -> (Socket, String, Value) {
    let mut socket = raw_hello(url, resume_hello(welcome, sealed)).await;
    let tree = next_frame(&mut socket, "tree").await.unwrap();
    (socket, frame_text(&tree, "count").unwrap(), tree["sealed"].clone())
}

/// A database in a file of its own, whose writers wait for each other in
/// SQLite as an application's do.
fn on_file(name: &str) -> rustnative_server::db::Db {
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&folder));
    std::fs::create_dir_all(&folder).unwrap();
    rustnative_server::db::Db::open(folder.join("app.db").to_str().unwrap(), 4).unwrap()
}

/// The one number `sql` answers.
fn number(db: &rustnative_server::db::Db, sql: &str) -> i64 {
    db.get().unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
}

const RECORDS: &str = "SELECT count(*) FROM _live_seals";

// L9-F58: an instance that never saw the session opened its seals again.
// U51 L1, L3: then the resume used the seal up, before the client had
// another, so what failed right after it lost the state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seal_opens_until_the_first_event_and_nowhere_after_it() {
    let db = on_file("live-seals-once");
    let grace = Duration::from_secs(30);
    let (_first, first) = server_on(&db, grace).await;
    let mut socket = raw_hello(&first, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let mut sequence = 0;
    let one = click_to(&mut socket, 1, &mut sequence).await;
    let two = click_to(&mut socket, 2, &mut sequence).await;

    // A connection that comes to nothing, on an instance that then drains.
    let (gone, url) = server_on(&db, grace).await;
    let (socket_gone, count, same) = resumed_at(&url, &welcome, &two).await;
    assert_eq!((count.as_str(), &same), ("Count 2", &two), "it has no other to give");
    drop(socket_gone);
    gone.instances(["ws://elsewhere"]).unwrap();
    gone.drain("ws://elsewhere", Duration::ZERO).unwrap();

    let (_second, second) = server_on(&db, grace).await;
    let (mut slower, count, _) = resumed_at(&second, &welcome, &two).await;
    assert_eq!(count, "Count 2", "the resume before it used the seal up");
    let (_third, third) = server_on(&db, grace).await;
    let (mut faster, count, _) = resumed_at(&third, &welcome, &two).await;
    assert_eq!(count, "Count 2", "the resume before it used the seal up");
    assert_eq!(number(&db, RECORDS), 0, "a resume leaves no record");

    // The first event is where one of them has the session.
    let mut from = 0;
    let next = click_to(&mut faster, 3, &mut from).await;
    assert!(next.is_string() && next != two, "the client is given another for the one used up");
    send(&mut slower, 1, json!({ "event": "click", "target": "increment" })).await;
    assert!(ended_within(&mut slower, Duration::from_secs(10)).await, "both went on from it");
    let (_socket, count, _) = resumed_at(&second, &welcome, &two).await;
    assert_eq!(count, "Count 0", "it starts fresh");

    // None older than the one used up opens, nor that one.
    let (_fourth, fourth) = server_on(&db, grace).await;
    for used in [&two, &one] {
        let (_socket, count, _) = resumed_at(&fourth, &welcome, used).await;
        assert_eq!(count, "Count 0", "used up, or older than one that is");
    }
    let (_held, count, _) = resumed_at(&fourth, &welcome, &next).await;
    assert_eq!(count, "Count 3", "the latest opens");

    // The first holds the session too, and takes events: what it seals has as
    // many in it as that one, and opens. But each is acted on once, and only
    // one of the two.
    let three = click_to(&mut socket, 3, &mut sequence).await;
    let (_fifth, fifth) = server_on(&db, grace).await;
    let (mut there, count, _) = resumed_at(&fifth, &welcome, &three).await;
    assert_eq!(count, "Count 3");
    let four = click_to(&mut there, 4, &mut sequence).await;
    let (_sixth, sixth) = server_on(&db, grace).await;
    for used in [&three, &next] {
        let (_socket, count, _) = resumed_at(&sixth, &welcome, used).await;
        assert_eq!(count, "Count 0", "both were acted on");
    }
    let (_held, count, _) = resumed_at(&sixth, &welcome, &four).await;
    assert_eq!(count, "Count 4");

    // A database that cannot say opens none.
    let (_seventh, seventh) = server_on(&db, grace).await;
    db.blocking_writer().unwrap().execute_batch("ALTER TABLE _live_seals RENAME TO away").unwrap();
    let (_socket, count, _) = resumed_at(&seventh, &welcome, &four).await;
    assert_eq!(count, "Count 0");
}

// U51 L1: while the seal cannot be used up nothing is applied, and nothing
// is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_waits_with_the_client_while_the_database_cannot_be_written() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let db = on_file("live-seals-unsure");
    let (_old, old) = server_on(&db, Duration::from_secs(30)).await;
    let mut socket = raw_hello(&old, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;

    let (_new, new) = server_on(&db, Duration::from_secs(30)).await;
    let (mut held, _, _) = resumed_at(&new, &welcome, &one).await;
    db.blocking_writer().unwrap().execute_batch("ALTER TABLE _live_seals RENAME TO away").unwrap();
    // The second is not taken either: it would answer for the first. They go
    // together, before the server can close.
    for sequence in [1, 2] {
        let event = json!({ "event": "click", "target": "increment" });
        let frame = json!({ "frame": "event", "sequence": sequence, "event": event });
        held.feed(Message::Text(frame.to_string())).await.unwrap();
    }
    held.flush().await.unwrap();
    assert!(ended_within(&mut held, Duration::from_secs(10)).await, "applied, or left waiting");
    db.blocking_writer().unwrap().execute_batch("ALTER TABLE away RENAME TO _live_seals").unwrap();
    let (mut again, count, _) = resumed_at(&new, &welcome, &one).await;
    assert_eq!(count, "Count 1", "the session is still held, as it was");
    let mut from = 0;
    click_to(&mut again, 2, &mut from).await;
    click_to(&mut again, 3, &mut from).await;
}

// L9-F58: a session that ended says which seal was its last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_ended_leaves_no_older_seal_to_open() {
    let db = on_file("live-seals-ended");
    let (old, url) = server_on(&db, Duration::from_secs(30)).await;
    // U51 L2: one that did nothing leaves nothing.
    let mut idle = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    assert!(next_frame(&mut idle, "tree").await.unwrap()["sealed"].is_string());
    let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let mut sequence = 0;
    let one = click_to(&mut socket, 1, &mut sequence).await;
    let two = click_to(&mut socket, 2, &mut sequence).await;
    let expired = "INSERT INTO _live_seals VALUES ('expired', 1, 1)";
    db.blocking_writer().unwrap().execute_batch(expired).unwrap();
    old.instances(["ws://elsewhere"]).unwrap();
    old.drain("ws://elsewhere", Duration::ZERO).unwrap();
    let session = welcome["session"].as_str().unwrap();
    let last = format!("SELECT count(*) FROM _live_seals WHERE session = '{session}'");
    until("the last seal on record", || number(&db, &last) > 0).await;
    let left = "SELECT count(*) FROM _live_seals WHERE session = 'expired'";
    assert_eq!(number(&db, left), 0, "it deletes what has expired");
    let (_new, url) = server_on(&db, Duration::from_secs(30)).await;
    let (_socket, count, _) = resumed_at(&url, &welcome, &one).await;
    assert_eq!(count, "Count 0", "no way back");
    let (_socket, count, _) = resumed_at(&url, &welcome, &two).await;
    assert_eq!(count, "Count 2");
    assert_eq!(number(&db, RECORDS), 1, "a client that did nothing left a record");
}

/// A counter and a slider beside a clock, which goes on when the test says so
/// and not by an event.
struct Clocked {
    count: i64,
    level: i64,
    now: u64,
    clock: tokio::sync::watch::Receiver<u64>,
    snapshot: Option<Value>,
}

impl Component for Clocked {
    type Props = Option<Value>;
    type Message = u64;
    fn new(_: Option<Value>) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &Option<Value> {
        &self.snapshot
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        Node::column(
            "clocked",
            [
                Node::label("count", format!("Count {}", self.count)),
                Node::label("clock", format!("Clock {}", self.now)),
                Node::label("shown", format!("Level {}", self.level)),
                Node::slider("level", self.level, 0, 9),
                Node::button("increment", "Add one"),
            ],
        )
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, u64>) -> Node {
        let (mut clock, shown) = (self.clock.clone(), self.now);
        context.spawn(async move {
            let later = clock.wait_for(|now| *now > shown).await.map(|now| *now);
            match later {
                Ok(now) => now,
                Err(_) => std::future::pending().await,
            }
        });
        self.view()
    }
    fn message(&mut self, now: u64) {
        self.now = now;
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("increment") => self.count += 1,
            Event::ValueChanged { value, .. } => self.level = value,
            _ => {}
        }
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "count": self.count, "level": self.level, "now": self.now }))
    }
}

struct ClockedApp(tokio::sync::watch::Receiver<u64>);

impl LiveApp for ClockedApp {
    type Root = Clocked;
    fn root(&self, snapshot: Option<Value>) -> Clocked {
        let state = snapshot.clone().unwrap_or_default();
        Clocked {
            count: state["count"].as_i64().unwrap_or(0),
            level: state["level"].as_i64().unwrap_or(0),
            now: state["now"].as_u64().unwrap_or(0),
            clock: self.0.clone(),
            snapshot,
        }
    }
}

/// [`Clocked`], whose state is the count alone: what the clock says is shown,
/// and kept nowhere.
struct Shown(Clocked);

impl Component for Shown {
    type Props = Option<Value>;
    type Message = u64;
    fn new(_: Option<Value>) -> Self {
        unreachable!("only ever a root")
    }
    fn props(&self) -> &Option<Value> {
        self.0.props()
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        self.0.view()
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, u64>) -> Node {
        self.0.render(context)
    }
    fn message(&mut self, now: u64) {
        self.0.message(now);
    }
    fn update(&mut self, event: Event) {
        self.0.update(event);
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "count": self.0.count }))
    }
}

struct ShownApp(ClockedApp);

impl LiveApp for ShownApp {
    type Root = Shown;
    fn root(&self, snapshot: Option<Value>) -> Shown {
        Shown(self.0.root(snapshot))
    }
}

// The client has the seal already: a clock on the screen would send the whole
// state, sealed, with every tick.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seal_the_client_has_is_not_sent_again() {
    let (tick, clock) = tokio::sync::watch::channel(0);
    let app = ShownApp(ClockedApp(clock));
    let (_server, url) = server_for(app, Duration::from_secs(30)).await;
    let mut socket = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let mut had = next_frame(&mut socket, "tree").await.unwrap()["sealed"].clone();
    assert!(had.is_string());
    for turn in 1..=2 {
        // The screen changes, and not the state.
        tick.send(turn).unwrap();
        let tree = next_frame(&mut socket, "tree").await.unwrap();
        assert_eq!(frame_text(&tree, "clock"), Some(format!("Clock {turn}")));
        assert_eq!(tree.get("sealed"), None, "the client has it");
        // Now the state does.
        send(&mut socket, turn, json!({ "event": "click", "target": "increment" })).await;
        let tree = next_frame(&mut socket, "tree").await.unwrap();
        assert_eq!(frame_text(&tree, "count"), Some(format!("Count {turn}")));
        assert!(tree["sealed"].is_string() && tree["sealed"] != had, "another state");
        had = tree["sealed"].clone();
    }
}

// U51 R1: a session's end recorded the last seal it made. What a clock had
// sealed, into a connection that was dead, voided the seal the client had,
// with every event in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seal_with_every_event_in_it_opens_though_later_ones_were_made() {
    let db = on_file("live-seals-clock");
    let (tick, clock) = tokio::sync::watch::channel(0);
    let on = async |grace| {
        let (server, url) = server_for(ClockedApp(clock.clone()), grace).await;
        server.seal_snapshots_once(sealer(), Duration::from_secs(120), db.clone()).unwrap();
        (server, url)
    };
    let (old, old_url) = on(Duration::ZERO).await;
    let mut socket = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;
    // Read here only to know that they were sealed: the client has `one`.
    for now in 1..=2 {
        tick.send(now).unwrap();
        let tree = next_frame(&mut socket, "tree").await.unwrap();
        assert_eq!(frame_text(&tree, "clock"), Some(format!("Clock {now}")));
        assert!(tree["sealed"].is_string() && tree["sealed"] != one);
    }
    drop(socket);
    until("the session's end", || old.sessions() == 0).await;
    until("the last seal on record", || number(&db, RECORDS) == 1).await;
    let (_new, url) = on(Duration::from_secs(30)).await;
    let (_socket, count, _) = resumed_at(&url, &welcome, &one).await;
    assert_eq!(count, "Count 1", "the record names a seal the client never had");
    let (_socket, count, _) = resumed_at(&old_url, &welcome, &one).await;
    assert_eq!(count, "Count 1", "the instance goes by a seal the client never had");
}

// U51 re-review 1: after an event that changed nothing, the next seal a clock
// made was taken for the one that followed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_after_an_event_that_changed_nothing_voids_no_seal() {
    let db = on_file("live-seals-nothing");
    let (tick, clock) = tokio::sync::watch::channel(0);
    let on = async |grace| {
        let (server, url) = server_for(ClockedApp(clock.clone()), grace).await;
        server.seal_snapshots_once(sealer(), Duration::from_secs(120), db.clone()).unwrap();
        (server, url)
    };
    let (old, old_url) = on(Duration::ZERO).await;
    let mut socket = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;
    send(&mut socket, 2, json!({ "event": "click", "target": "count" })).await;
    let answer = next_frame(&mut socket, "acknowledged").await.unwrap();
    assert_eq!(answer["acknowledged"], 2);
    let two = &answer["sealed"];
    assert!(two.is_string() && *two != one, "it names the event");
    // Read here only to know that it was sealed: the client has `two`.
    tick.send(1).unwrap();
    assert!(next_frame(&mut socket, "tree").await.unwrap()["sealed"].is_string());
    drop(socket);
    until("the session's end", || old.sessions() == 0).await;
    until("the last seal on record", || number(&db, RECORDS) == 1).await;
    let (_new, url) = on(Duration::from_secs(30)).await;
    let (_socket, count, _) = resumed_at(&url, &welcome, two).await;
    assert_eq!(count, "Count 1", "the record names a seal from after every event");
    let (_socket, count, _) = resumed_at(&old_url, &welcome, two).await;
    assert_eq!(count, "Count 1", "the instance goes by a seal from after every event");
}

// U51 R2: an instance that still held the session took its client back as it
// was, without what the client had done on another one meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_was_elsewhere_meanwhile_goes_on_from_what_it_did_there() {
    for db in [None, Some(on_file("live-seals-back"))] {
        let on = async || {
            let (server, url) = server_with_grace(Duration::from_secs(30)).await;
            if let Some(db) = &db {
                let lifetime = Duration::from_secs(120);
                server.seal_snapshots_once(sealer(), lifetime, db.clone()).unwrap();
            }
            (server, url)
        };
        let ((first, first_url), (_second, second_url)) = (on().await, on().await);
        let mut socket = raw_hello(&first_url, json!({ "frame": "hello", "session": null })).await;
        let welcome = next_frame(&mut socket, "welcome").await.unwrap();
        let one = click_to(&mut socket, 1, &mut 0).await;
        drop(socket);
        let (mut there, count, _) = resumed_at(&second_url, &welcome, &one).await;
        assert_eq!(count, "Count 1");
        let two = click_to(&mut there, 2, &mut 0).await;
        drop(there);

        // It takes the place of the one held here, also where there is no
        // other.
        first.set_max_sessions(1);
        first.set_max_sessions_per_client(1);
        let (mut back, count, _) = resumed_at(&first_url, &welcome, &two).await;
        assert_eq!(count, "Count 2", "the click on the other instance is lost");
        assert_eq!(first.sessions(), 1, "the one it held went");
        // And its own seals are not older than that one's.
        let three = click_to(&mut back, 3, &mut 0).await;
        let (_third, third_url) = on().await;
        let (_socket, count, _) = resumed_at(&third_url, &welcome, &three).await;
        assert_eq!(count, "Count 3");
    }
}

// U51 R2: the session held here went before anything knew that the newer seal
// opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_goes_only_when_another_takes_its_place() {
    let db = on_file("live-seals-held");
    let grace = Duration::from_secs(30);
    let (first, first_url) = server_on(&db, grace).await;
    let mut socket = raw_hello(&first_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let mut sequence = 0;
    let one = click_to(&mut socket, 1, &mut sequence).await;
    let two = click_to(&mut socket, 2, &mut sequence).await;
    drop(socket);
    let (_second, second_url) = server_on(&db, grace).await;
    let (mut there, _, _) = resumed_at(&second_url, &welcome, &two).await;
    let three = click_to(&mut there, 3, &mut 0).await;

    // Nobody can say whether it opens: the client is to try again.
    db.blocking_writer().unwrap().execute_batch("ALTER TABLE _live_seals RENAME TO away").unwrap();
    let mut refused = raw_hello(&first_url, resume_hello(&welcome, &three)).await;
    assert!(ended_within(&mut refused, Duration::from_secs(10)).await, "it started afresh");
    assert_eq!(first.sessions(), 1);
    let (_socket, count, _) = resumed_at(&first_url, &welcome, &one).await;
    assert_eq!(count, "Count 2", "the tree held here is lost, or an older seal opens");
    db.blocking_writer().unwrap().execute_batch("ALTER TABLE away RENAME TO _live_seals").unwrap();

    // Used up on another instance: as where no session is held.
    let (_third, third_url) = server_on(&db, grace).await;
    let (mut there, _, _) = resumed_at(&third_url, &welcome, &three).await;
    let four = click_to(&mut there, 4, &mut 0).await;
    let (_fresh, count, _) = resumed_at(&first_url, &welcome, &three).await;
    assert_eq!((count.as_str(), first.sessions()), ("Count 0", 2));

    let (_back, count, _) = resumed_at(&first_url, &welcome, &four).await;
    assert_eq!((count.as_str(), first.sessions()), ("Count 4", 2));
}

// U51 R2, without a database: a clock's seals had the numbers of the ones
// that followed a click on another instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_after_a_resume_is_newer_than_any_seal_a_clock_made_elsewhere() {
    let (tick, clock) = tokio::sync::watch::channel(0);
    let on = async |grace| {
        let (server, url) = server_for(ClockedApp(clock.clone()), grace).await;
        server.seal_snapshots(sealer(), Duration::from_secs(120));
        (server, url)
    };
    let sealed_by_the_clock = async |socket: &mut Socket, ticks: std::ops::Range<u64>| {
        for now in ticks {
            tick.send(now).unwrap();
            while frame_text(&next_frame(socket, "tree").await.unwrap(), "clock")
                != Some(format!("Clock {now}"))
            {}
        }
    };
    let grace = Duration::from_secs(30);
    let ((_a, a), (_b, b), (_c, c)) = (on(grace).await, on(grace).await, on(grace).await);
    let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;
    // What the clock sealed never reached the client, here or on `b`.
    sealed_by_the_clock(&mut socket, 1..5).await;
    let (mut idle, _, _) = resumed_at(&b, &welcome, &one).await;
    sealed_by_the_clock(&mut idle, 5..9).await;
    drop((socket, idle));

    let (mut there, _, _) = resumed_at(&c, &welcome, &one).await;
    let two = click_to(&mut there, 2, &mut 1).await;
    let (_back, count, _) = resumed_at(&a, &welcome, &two).await;
    assert_eq!(count, "Count 2", "the click is lost where the session began");
    let (_back, count, _) = resumed_at(&b, &welcome, &two).await;
    assert_eq!(count, "Count 2", "the click is lost where the session was resumed before");

    // What was sealed before that opens no more, once the session has ended.
    let (last, url) = on(Duration::ZERO).await;
    let (mut socket, _, _) = resumed_at(&url, &welcome, &two).await;
    let three = click_to(&mut socket, 3, &mut 2).await;
    drop(socket);
    until("the session's end", || last.sessions() == 0).await;
    for older in [&one, &two] {
        let (_socket, count, _) = resumed_at(&url, &welcome, older).await;
        assert_eq!(count, "Count 0", "a seal from before the last event opens");
    }
    let (_socket, count, _) = resumed_at(&url, &welcome, &three).await;
    assert_eq!(count, "Count 3");
}

// U51 fourth review 1: with a database the versions counted seals still, and an
// instance that had taken one event, whose answer was lost, kept the client
// from three that another had answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_one_instance_answered_is_there_on_another_that_holds_the_session() {
    for db in [None, Some(on_file("live-seals-between"))] {
        let on = async || {
            let (server, url) = server_with_grace(Duration::from_secs(30)).await;
            if let Some(db) = &db {
                let lifetime = Duration::from_secs(120);
                server.seal_snapshots_once(sealer(), lifetime, db.clone()).unwrap();
            }
            (server, url)
        };
        let ((_a, a), (_b, b)) = (on().await, on().await);
        let mut sequence = 0;
        let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
        let welcome = next_frame(&mut socket, "welcome").await.unwrap();
        let one = click_to(&mut socket, 1, &mut sequence).await;
        drop(socket);
        let (mut dead, _, _) = resumed_at(&b, &welcome, &one).await;
        click_to(&mut dead, 2, &mut 1).await;
        drop(dead);
        let (mut back, count, _) = resumed_at(&a, &welcome, &one).await;
        assert_eq!(count, "Count 1");
        for count in 2..=3 {
            click_to(&mut back, count, &mut sequence).await;
        }
        let four = click_to(&mut back, 4, &mut sequence).await;
        drop(back);
        let (_there, count, _) = resumed_at(&b, &welcome, &four).await;
        assert_eq!(count, "Count 4", "two answered clicks are lost");
    }
}

// U51 fourth review 1: an event that nobody can read is answered, and so named
// by a seal; an instance that had not used its own up would give the old state
// a new number, for as long as the client asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_event_gives_a_used_state_no_new_seal() {
    let db = on_file("live-seals-unread");
    let grace = Duration::from_secs(30);
    let ((_a, a), (_b, b), (_c, c)) =
        (server_on(&db, grace).await, server_on(&db, grace).await, server_on(&db, grace).await);
    let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;
    let (mut idle, _, _) = resumed_at(&b, &welcome, &one).await;
    let (mut there, _, _) = resumed_at(&c, &welcome, &one).await;
    click_to(&mut there, 2, &mut 1).await;
    send(&mut idle, 9, json!("folded")).await;
    let answer = next_frame(&mut idle, "acknowledged").await;
    assert_eq!(answer, None, "the session is another instance's");
}

// U51 fourth review 3: the number of an event times 2^32 has to fit what SQLite
// stores.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_numbered_past_the_last_is_not_taken_and_the_last_one_is() {
    let last = (1_u64 << 31) - 1;
    for db in [None, Some(on_file("live-seals-last"))] {
        let on = async || {
            let (server, url) = server_with_grace(Duration::from_secs(30)).await;
            if let Some(db) = &db {
                let lifetime = Duration::from_secs(120);
                server.seal_snapshots_once(sealer(), lifetime, db.clone()).unwrap();
            }
            (server, url)
        };
        let ((_a, a), (_b, b), (_c, c)) = (on().await, on().await, on().await);
        let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
        let welcome = next_frame(&mut socket, "welcome").await.unwrap();
        let one = click_to(&mut socket, 1, &mut 0).await;
        for past in [last + 1, u64::MAX] {
            let (mut socket, _, _) = resumed_at(&a, &welcome, &one).await;
            send(&mut socket, past, json!({ "event": "click", "target": "increment" })).await;
            let ends = Duration::from_secs(10);
            assert!(ended_within(&mut socket, ends).await, "event {past} is answered");
        }
        let (mut there, count, _) = resumed_at(&b, &welcome, &one).await;
        assert_eq!(count, "Count 1", "the event was applied");
        let two = click_to(&mut there, 2, &mut (last - 1)).await;
        let (_socket, count, _) = resumed_at(&c, &welcome, &two).await;
        assert_eq!(count, "Count 2", "the last number is one");
        if let Some(db) = &db {
            assert_eq!(
                number(db, "SELECT floor FROM _live_seals"),
                i64::try_from(last << 32).unwrap()
            );
            let (_fresh, d) = on().await;
            let (_socket, count, _) = resumed_at(&d, &welcome, &one).await;
            assert_eq!(count, "Count 0", "it is used up");
        }
    }
}

// U51 re-review 3, without a database: an instance that had taken an event
// too, and whose clock went on, held a newer number than the one with more
// events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seal_with_more_events_is_newer_however_far_a_clock_went_elsewhere() {
    let (tick, clock) = tokio::sync::watch::channel(0);
    let (_still, no_clock) = tokio::sync::watch::channel(0);
    let on = async |clock: &tokio::sync::watch::Receiver<u64>| {
        server_for(ClockedApp(clock.clone()), Duration::from_secs(30)).await
    };
    let ((_a, a), (_b, b), (_c, c)) = (on(&no_clock).await, on(&clock).await, on(&no_clock).await);
    let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;
    drop(socket);
    // The second click is applied on `b`, and its answer is lost.
    let (mut dead, _, _) = resumed_at(&b, &welcome, &one).await;
    click_to(&mut dead, 2, &mut 1).await;
    for now in 1..=3 {
        tick.send(now).unwrap();
        next_frame(&mut dead, "tree").await.unwrap();
    }
    drop(dead);
    // So the client sends it again on `c`, and goes on there.
    let (mut there, _, _) = resumed_at(&c, &welcome, &one).await;
    let mut sequence = 1;
    click_to(&mut there, 2, &mut sequence).await;
    let three = click_to(&mut there, 3, &mut sequence).await;
    drop(there);
    let (_back, count, _) = resumed_at(&b, &welcome, &three).await;
    assert_eq!(count, "Count 3", "the third click is lost");
}

// U51 third review 1, without a database: an event that changed nothing was
// acknowledged without a seal, and a clock's next one counted it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_after_an_event_that_changed_nothing_does_not_outrun_a_click_elsewhere() {
    let (tick, clock) = tokio::sync::watch::channel(0);
    let (_still, no_clock) = tokio::sync::watch::channel(0);
    let grace = Duration::from_secs(30);
    let (_a, a) = server_for(ClockedApp(clock), grace).await;
    let (_c, c) = server_for(ClockedApp(no_clock), grace).await;
    let mut socket = raw_hello(&a, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let mut latest = click_to(&mut socket, 1, &mut 0).await;
    send(&mut socket, 2, json!({ "event": "click", "target": "count" })).await;
    let answer = next_frame(&mut socket, "acknowledged").await.unwrap();
    assert_eq!(answer["acknowledged"], 2);
    if answer["sealed"].is_string() {
        latest = answer["sealed"].clone();
    }
    // This one is sealed into a dead connection.
    tick.send(1).unwrap();
    next_frame(&mut socket, "tree").await.unwrap();
    drop(socket);
    let (mut there, _, _) = resumed_at(&c, &welcome, &latest).await;
    let two = click_to(&mut there, 2, &mut 2).await;
    drop(there);
    let (_back, count, _) = resumed_at(&a, &welcome, &two).await;
    assert_eq!(count, "Count 2", "the acknowledged click is lost");
}

/// A client as the two real ones are: it numbers its events once, sends again
/// what was not answered, and lets a value go that a newer one replaces.
#[derive(Default)]
struct Person {
    welcome: Value,
    sealed: Value,
    acknowledged: u64,
    sequence: u64,
    unanswered: Vec<(u64, Value)>,
    /// What it shows: the count and the level.
    shown: [String; 2],
}

impl Person {
    /// Does `event`: its number.
    fn does(&mut self, event: Value) -> u64 {
        let is_value = |event: &Value| event["event"] == "value_changed";
        if is_value(&event) && self.unanswered.last().is_some_and(|(_, last)| is_value(last)) {
            self.unanswered.pop();
        }
        self.sequence += 1;
        self.unanswered.push((self.sequence, event));
        self.sequence
    }

    /// Reads until a frame at which `until`, and takes what comes, unless it is
    /// lost on the way.
    async fn reads(&mut self, socket: &mut Socket, lost: bool, until: impl Fn(&Value) -> bool) {
        loop {
            let frame = frame_where(socket, |_| true).await.expect("the server answers");
            if !lost {
                self.takes(&frame);
            }
            if until(&frame) {
                return;
            }
        }
    }

    fn takes(&mut self, frame: &Value) {
        if frame["sealed"].is_string() {
            self.sealed = frame["sealed"].clone();
        }
        let done = frame["acknowledged"].as_u64().unwrap_or(0).max(self.acknowledged);
        self.acknowledged = done;
        self.unanswered.retain(|(sequence, _)| *sequence > done);
        if frame["frame"] == "tree" {
            self.shown = ["count", "shown"].map(|key| frame_text(frame, key).unwrap());
        }
    }

    /// Sends event `sequence`, and reads its answer.
    async fn sends(&mut self, socket: &mut Socket, lost: bool, sequence: u64, event: Value) {
        send(socket, sequence, event).await;
        let answers = |frame: &Value| frame["acknowledged"].as_u64().is_some_and(|n| n >= sequence);
        self.reads(socket, lost, answers).await;
    }
}

// U51 R2 and what the reviews after it found, without a database: whatever a
// client does, whatever is lost on the way, and wherever it comes back to of
// two instances that both hold its session, what it did is there. (The seed is
// one at which each earlier rule for a version's number fails early.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_acknowledged_is_lost_between_two_instances_whatever_happens() {
    let mut instances = Vec::new();
    for _ in 0..2 {
        let (tick, clock) = tokio::sync::watch::channel(0);
        let (server, url) = server_for(ClockedApp(clock), Duration::from_secs(30)).await;
        instances.push((tick, server, url));
    }
    let mut random = 11_856_u64;
    let mut below = |bound: usize| {
        random =
            random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(random >> 33).unwrap() % bound
    };
    let mut at = 0;
    let mut socket =
        raw_hello(&instances[at].2, json!({ "frame": "hello", "session": null })).await;
    let mut person =
        Person { welcome: next_frame(&mut socket, "welcome").await.unwrap(), ..Person::default() };
    person.reads(&mut socket, false, |frame| frame["frame"] == "tree").await;
    let (mut clicks, mut level) = (0, 0);
    // The answers of this connection are lost; nothing reaches the server.
    let (mut lost, mut away) = (false, false);
    for step in 1..=300_u64 {
        match below(12) {
            what @ 0..=5 => {
                let event = match what {
                    0 | 1 => {
                        clicks += 1;
                        json!({ "event": "click", "target": "increment" })
                    }
                    2 | 3 => json!({ "event": "click", "target": "count" }),
                    _ => {
                        level = step % 3;
                        json!({ "event": "value_changed", "target": "level", "value": level })
                    }
                };
                let sequence = person.does(event.clone());
                if !away {
                    person.sends(&mut socket, lost, sequence, event).await;
                }
            }
            6 | 7 if away => {}
            6 | 7 => {
                instances[at].0.send(step).unwrap();
                let clock = Some(format!("Clock {step}"));
                let ticked =
                    |frame: &Value| frame["frame"] == "tree" && frame_text(frame, "clock") == clock;
                person.reads(&mut socket, lost, ticked).await;
            }
            8 => lost = true,
            9 => (lost, away) = (true, true),
            _ => {
                at = below(2);
                (lost, away) = (false, false);
                let hello = resume_hello(&person.welcome, &person.sealed);
                socket = raw_hello(&instances[at].2, hello).await;
                let welcome = next_frame(&mut socket, "welcome").await.unwrap();
                let session = &person.welcome["session"];
                assert_eq!(&welcome["session"], session, "step {step}: it starts afresh");
                person.reads(&mut socket, false, |frame| frame["frame"] == "tree").await;
                for (sequence, event) in person.unanswered.clone() {
                    person.sends(&mut socket, false, sequence, event).await;
                }
            }
        }
        if !lost {
            let done = [format!("Count {clicks}"), format!("Level {level}")];
            assert_eq!(person.shown, done, "step {step}: something it did is lost");
        }
    }
}

// U51 L4: the record of a used seal went before the seal had expired, where
// the instance that opened it seals for a shorter time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_used_seal_is_remembered_for_as_long_as_it_lives() {
    let db = on_file("live-seals-expiry");
    let (old, old_url) = server_with_grace(Duration::from_secs(30)).await;
    old.seal_snapshots_once(sealer(), Duration::from_secs(3600), db.clone()).unwrap();
    let mut socket = raw_hello(&old_url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut socket, "welcome").await.unwrap();
    let one = click_to(&mut socket, 1, &mut 0).await;

    // This one seals for two minutes.
    let (_new, url) = server_on(&db, Duration::from_secs(30)).await;
    let (mut moved, _, _) = resumed_at(&url, &welcome, &one).await;
    click_to(&mut moved, 2, &mut 0).await;
    let lives = "SELECT expires - CAST(strftime('%s', 'now') AS INTEGER) FROM _live_seals";
    let lives = number(&db, lives);
    assert!(lives > 3000, "the hour's seal is forgotten after {lives} s");
}

// U51 L5: a client gone before it was welcomed left a session that nobody
// had, and that no grace period ended.
#[tokio::test]
async fn a_client_gone_before_its_welcome_leaves_a_session_that_ends() {
    use futures_util::SinkExt;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::Role;
    let server = LiveServer::new(CounterApp, Duration::ZERO);
    let (near, far) = tokio::io::duplex(4096);
    let mut client = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let hello = json!({ "frame": "hello", "session": null });
    client.send(Message::Text(hello.to_string())).await.unwrap();
    drop(client);
    server.accept(far).await;
    until("the session's end", || server.sessions() == 0).await;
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
            repeated: false,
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
                repeated: false,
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
        if let Event::Click { target } = event
            && target.local_key().as_deref() == Some("inc")
        {
            self.count += 1;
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
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "count").as_deref() == Some("Count 0")).await;
    client.send(&Event::Click { target: button_of(&client.view().unwrap()) });
    until("the click on the nested button", || {
        label(&client, "count").as_deref() == Some("Count 1")
    })
    .await;
}

/// A field, and an editor that draws its own text: what it hears, how wide
/// it is, and its window's class are on the screen.
struct Editor {
    heard: Vec<String>,
    /// A word that ends in く takes the editor away.
    removed: bool,
    input: Option<rustnative_core::InputRequests>,
}

impl Component for Editor {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { heard: Vec::new(), removed: false, input: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        use rustnative_core::{AccessibilityInfo, AccessibilityRole};
        self.input = Some(context.input());
        let window = context.env(&rustnative_core::environment::keys::SIZE_CLASS).width;
        let editor = context.container_classes("editor").map(|classes| classes.width);
        let editor_shown = (!self.removed).then(|| {
            Node::column("editor", [])
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TextInput))
        });
        let above = [
            Node::label("heard", self.heard.join(", ")),
            Node::label("sizes", format!("{window:?} {editor:?}")),
            Node::text_input("name", ""),
        ];
        Node::column("root", above.into_iter().chain(editor_shown))
    }
    fn update(&mut self, event: Event) {
        use rustnative_core::Composition;
        self.heard.push(match event {
            Event::FocusGained { target } => format!("in {}", target.local_key().unwrap()),
            Event::FocusLost { target } => format!("out {}", target.local_key().unwrap()),
            Event::TextChanged { value, .. } => value,
            Event::TextInput { text, .. } => {
                self.input.as_ref().unwrap().set_caret_area(
                    "editor",
                    rustnative_core::Rect::new(
                        12 * i32::try_from(self.heard.len()).unwrap(),
                        3,
                        2,
                        20,
                    ),
                );
                format!("text {text}")
            }
            Event::Composition { composition: Composition::Started, .. } => "start".into(),
            Event::Composition { composition: Composition::Updated { text, cursor }, .. } => {
                self.removed = text.ends_with('く');
                format!("{text}|{cursor}")
            }
            Event::Composition { composition: Composition::Committed { .. }, .. } => "end".into(),
            Event::Composition { composition: Composition::Cancelled, .. } => "cancelled".into(),
            _ => return,
        });
    }
}

struct EditorApp;

impl LiveApp for EditorApp {
    type Root = Editor;
    fn root(&self, _: Option<Value>) -> Editor {
        Editor::new(())
    }
}

async fn editor_server() -> (std::sync::Arc<LiveServer<EditorApp>>, String) {
    let server = LiveServer::new(EditorApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    (server, url)
}

// U41b: a native client told its session nothing of the focus, its window or
// its nodes' sizes, and no text typed outside a native field.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_hears_the_focus_the_sizes_and_the_text_of_a_native_client() {
    use rustnative_core::Composition;
    let (server, url) = editor_server().await;
    let client = LiveClient::connect(&url).unwrap();
    until("the nodes to measure", || client.watched() == ["editor"]).await;
    let sizes = || label(&client, "sizes").unwrap_or_default();
    until("a screen with no sizes", || sizes() == "Medium None").await;

    let (name, editor) = (NodeId::from_key("name"), NodeId::from_key("editor"));
    let step = |composition| Event::Composition { target: Some(editor), composition };
    for event in [
        Event::FocusGained { target: name },
        Event::TextChanged { target: name, value: "Ada".into() },
        Event::FocusLost { target: name },
        Event::FocusGained { target: editor },
        step(Composition::Started),
        step(Composition::Updated { text: "に".into(), cursor: 1 }),
        // What the client's own core makes of a commit.
        step(Composition::Committed { text: "日本".into() }),
        Event::TextInput { target: Some(editor), text: "日本".into() },
        Event::TextInput { target: Some(editor), text: "a".into() },
    ] {
        client.send(&event);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let heard = "in name, Ada, out name, in editor, start, に|1, end, text 日本, text a";
    until("what was done", || label(&client, "heard").as_deref() == Some(heard)).await;

    client.report_host((1280, 800), (0, 0, 0, 0), vec![("editor".into(), 700, 300)]);
    until("the sizes", || sizes() == "Expanded Some(Medium)").await;
    assert_eq!(label(&client, "heard").as_deref(), Some(heard), "the focus did not move");

    // The same session on a new connection knows where the focus is.
    server.drop_connections();
    until("the reconnect", || client.is_connected()).await;
    client.send(&Event::FocusLost { target: editor });
    let heard = format!("{heard}, out editor");
    until("the focus leaving", || label(&client, "heard").as_deref() == Some(&*heard)).await;
}

// A session whose component took the editor away while a word was open never
// told it that the word was over, nor that the focus had gone: what the page
// says of a node that is not there any more is given to nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_hears_once_what_its_removed_editor_lost() {
    let (_server, url) = editor_server().await;
    for says in [false, true] {
        let mut page = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
        let composed = |composition: Value| json!({ "event": "composition", "target": "editor", "composition": composition });
        let updated = json!({ "Updated": { "text": "かく", "cursor": 2 } });
        send(&mut page, 1, composed(updated)).await;
        let heard = "in editor, start, かく|2, cancelled, out editor";
        let shown = frame_where(&mut page, |frame| frame["acknowledged"] == 1).await.unwrap();
        assert_eq!(frame_text(&shown, "heard").as_deref(), Some(heard));
        if says {
            // As a page does once it has the view without the editor.
            send(&mut page, 2, composed(json!("Cancelled"))).await;
            let facts = json!({ "frame": "host", "viewport": [800, 600], "safe_area": [0, 0, 0, 0], "sizes": [] });
            let facts = tokio_tungstenite::tungstenite::Message::Text(facts.to_string());
            futures_util::SinkExt::send(&mut page, facts).await.unwrap();
        }
        let name = json!({ "event": "text_changed", "target": "name", "value": "Ada" });
        send(&mut page, 3, name).await;
        let shown = frame_where(&mut page, |frame| frame["acknowledged"] == 3).await.unwrap();
        let heard = format!("{heard}, Ada");
        assert_eq!(frame_text(&shown, "heard").as_deref(), Some(&*heard), "it says so: {says}");
    }
}

// L6-F66, U41b: a session's caret requests were dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_is_told_the_caret_a_session_names_on_every_connection() {
    let (_server, url) = editor_server().await;
    let mut page = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let welcome = next_frame(&mut page, "welcome").await.unwrap();
    // The text may be there before the facts that say where the focus is.
    for sequence in 1..=2 {
        let composition = json!({ "Committed": { "text": "a" } });
        let event =
            json!({ "event": "composition", "target": "editor", "composition": composition });
        send(&mut page, sequence, event).await;
        let caret = next_frame(&mut page, "caret").await.unwrap();
        // One event before the first: the focus.
        let left = 12 * sequence;
        assert_eq!(
            caret,
            json!({ "frame": "caret", "target": "editor", "area": [left, 3, 2, 20] })
        );
    }
    drop(page);
    let hello = json!({
        "frame": "hello", "session": welcome["session"], "secret": welcome["secret"],
    });
    let mut page = raw_hello(&url, hello).await;
    assert_eq!(next_frame(&mut page, "welcome").await.unwrap()["session"], welcome["session"]);
    assert_eq!(next_frame(&mut page, "caret").await.unwrap()["area"], json!([24, 3, 2, 20]));
}

/// Three rows, one of which is the stop of Tab; an arrow key asks for the
/// keyboard at the next, and `x` deletes the first and does so too.
struct Rows {
    at: usize,
    first: usize,
    input: Option<rustnative_core::InputRequests>,
}

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { at: 0, first: 0, input: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        use rustnative_core::{AccessibilityInfo, AccessibilityRole};
        let row = |index: usize| {
            let info = AccessibilityInfo::new(AccessibilityRole::ListItem);
            Node::button(format!("row-{index}"), index.to_string())
                .with_accessibility(info.focusable(index == self.at))
        };
        let rows = Node::column("rows", (self.first..3).map(row).collect::<Vec<_>>())
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List));
        Node::column("root", [Node::text_input("name", ""), rows])
    }
    fn update(&mut self, event: Event) {
        use rustnative_core::KeyCode::{ArrowDown, Character};
        if let Event::KeyDown { key: key @ (ArrowDown | Character('x')), .. } = event {
            self.first = usize::from(key == Character('x'));
            self.at = (self.at + 1) % 3;
            self.input.as_ref().unwrap().focus(format!("row-{}", self.at));
        }
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        self.view()
    }
}

struct RowsApp;

impl LiveApp for RowsApp {
    type Root = Rows;
    fn root(&self, _: Option<Value>) -> Rows {
        Rows::new(())
    }
}

async fn rows_server() -> String {
    let server = LiveServer::new(RowsApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(server.serve(listener));
    url
}

// Second pass, C1: a session's request for the keyboard was dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_is_told_where_a_session_wants_the_keyboard() {
    let url = rows_server().await;
    let mut page = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    let arrow = json!({
        "event": "key_down", "target": "row-0", "key": "ArrowDown",
        "modifiers": { "shift": false, "ctrl": false, "alt": false, "meta": false },
    });
    // With no node in focus as the page says, and with one.
    send(&mut page, 1, arrow.clone()).await;
    let focus = next_frame(&mut page, "focus").await.unwrap();
    assert_eq!(focus, json!({ "frame": "focus", "target": "row-1", "from": null }));
    let facts = json!({
        "frame": "host", "viewport": [800, 600], "safe_area": [0, 0, 0, 0], "sizes": [],
        "focused": "row-1",
    });
    let facts = tokio_tungstenite::tungstenite::Message::Text(facts.to_string());
    futures_util::SinkExt::send(&mut page, facts).await.unwrap();
    send(&mut page, 2, arrow).await;
    // After the frame that shows it can be the stop of Tab.
    let first =
        frame_where(&mut page, |frame| frame["acknowledged"] == 2 || frame["frame"] == "focus");
    assert_eq!(first.await.unwrap()["frame"], "tree");
    let focus = next_frame(&mut page, "focus").await.unwrap();
    assert_eq!(focus, json!({ "frame": "focus", "target": "row-2", "from": "row-1" }));
}

/// The node with the wire key `key` in what `tree` shows.
fn arrived(tree: &ComponentTree, key: &str) -> Option<NodeId> {
    let mut found = None;
    tree.view().visit(&mut |node, _, _| {
        if rustnative_core::wire::arrived_key(node.id()).as_deref() == Some(key) {
            found = Some(node.id());
        }
    });
    found
}

// The same, for a native client: its host carries it out, once, in each of the
// two views, unless the person moved the focus meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_host_is_asked_for_the_keyboard_where_a_session_wants_it() {
    use rustnative_core::InputRequest;
    use rustnative_sync::live::RemoteView;
    let url = rows_server().await;
    for part in [false, true] {
        let client = LiveClient::connect(&url).unwrap();
        let mut tree = if part {
            ComponentTree::new(Screen::new(SubtreeProps {
                name: "rows".into(),
                mode: RenderMode::ServerInteractive,
                client: client.clone(),
                modules: ClientModules::new(),
            }))
        } else {
            ComponentTree::new(RemoteView::new(client.clone()))
        };
        within("the rows", async {
            while arrived(&tree, "row-0").is_none() {
                tree.pump_tasks();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let [name, first, second, third] =
            ["name", "row-0", "row-1", "row-2"].map(|key| arrived(&tree, key).unwrap());
        let arrow = |target| {
            Event::key_down(
                Some(target),
                rustnative_core::KeyCode::ArrowDown,
                rustnative_core::KeyModifiers::default(),
            )
        };
        tree.dispatch(Event::FocusGained { target: first });
        tree.dispatch(arrow(first));
        let mut asked = Vec::new();
        within("the request", async {
            while asked.is_empty() {
                tree.pump_tasks();
                asked = tree.take_input_requests();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert_eq!(asked, [InputRequest::Focus { node: second, from: Some(first) }], "{part}");
        tree.dispatch(Event::FocusLost { target: first });
        tree.dispatch(Event::FocusGained { target: second });

        // The person is in the field before the answer to the arrow is there.
        tree.dispatch(arrow(second));
        tree.dispatch(Event::FocusLost { target: second });
        tree.dispatch(Event::FocusGained { target: name });
        let shows = |tree: &ComponentTree| {
            let mut stop = false;
            tree.view().visit(&mut |node, _, _| {
                stop |= node.id() == third && node.accessibility().is_focusable();
            });
            stop
        };
        within("the third row as the stop", async {
            while !shows(&tree) {
                tree.pump_tasks();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        for _ in 0..20 {
            tree.pump_tasks();
            assert_eq!(tree.take_input_requests(), [], "{part}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

// The session deletes the row that has the keyboard, which the client's host
// still believes to be there as it is asked for the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_host_goes_on_from_a_row_that_a_session_deleted() {
    use rustnative_core::InputRequest;
    let url = rows_server().await;
    let client = LiveClient::connect(&url).unwrap();
    let mut tree = ComponentTree::new(rustnative_sync::live::RemoteView::new(client.clone()));
    within("the rows", async {
        while arrived(&tree, "row-0").is_none() {
            tree.pump_tasks();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let [first, second] = ["row-0", "row-1"].map(|key| arrived(&tree, key).unwrap());
    tree.dispatch(Event::FocusGained { target: first });
    tree.dispatch(Event::key_down(
        Some(first),
        rustnative_core::KeyCode::Character('x'),
        rustnative_core::KeyModifiers::default(),
    ));
    let mut asked = Vec::new();
    within("the request", async {
        while asked.is_empty() {
            tree.pump_tasks();
            asked = tree.take_input_requests();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(asked, [InputRequest::Focus { node: second, from: None }]);
}

/// The editor as another component's.
struct Desk(());

impl Component for Desk {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(())
    }
    fn props(&self) -> &() {
        &self.0
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("desk", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let editor = context.child::<Editor>("part");
        Node::column("desk", [editor])
    }
}

struct DeskApp;

impl LiveApp for DeskApp {
    type Root = Desk;
    fn root(&self, _: Option<Value>) -> Desk {
        Desk(())
    }
}

/// The carets a host is told, once there is one.
async fn carets(tree: &mut ComponentTree) -> Vec<(NodeId, rustnative_core::Rect)> {
    use rustnative_core::InputRequest;
    within("a caret", async {
        loop {
            tree.pump_tasks();
            let asked = tree.take_input_requests().into_iter();
            let told: Vec<_> = asked
                .filter_map(|request| match request {
                    InputRequest::SetCaretArea { node, area } => Some((node, area)),
                    _ => None,
                })
                .collect();
            if !told.is_empty() {
                return told;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}

fn editor_of(tree: &ComponentTree) -> Option<NodeId> {
    let mut editor = None;
    tree.view().visit(&mut |node, _, _| {
        let key = rustnative_core::wire::arrived_key(node.id()).unwrap_or_default();
        if key == "editor" || key.ends_with("~editor") {
            editor = Some(node.id());
        }
    });
    editor
}

/// Types in the editor of the session that `client` shows in `tree`.
async fn types_beside_its_caret(client: &LiveClient, mut tree: ComponentTree, what: &str) {
    use rustnative_core::Rect;
    until("the first tree", || label(client, "heard").is_some()).await;
    assert!(tree.render().is_ok());
    let editor = editor_of(&tree).expect("the view shows the editor");
    let letter = || Event::TextInput { target: Some(editor), text: "a".into() };
    tree.dispatch(Event::FocusGained { target: editor });
    for heard in 1..=2 {
        tree.dispatch(letter());
        let told = carets(&mut tree).await;
        assert_eq!(told, [(editor, Rect::new(12 * heard, 3, 2, 20))], "{what}");
    }

    // What is shown again and again is told once.
    tree.dispatch(Event::FocusLost { target: editor });
    within("the focus leaving", async {
        while !text_of(&tree, "heard").is_some_and(|heard| heard.ends_with("out editor")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            tree.pump_tasks();
        }
    })
    .await;
    assert_eq!(tree.take_input_requests(), [], "{what}");
}

// A native client passed over where its session's editor draws the text: the
// host's input method showed its candidates in the editor's corner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_host_is_told_the_caret_a_session_names() {
    use rustnative_sync::live::RemoteView;
    let (server, alone) = editor_server().await;
    let nested = LiveServer::new(DeskApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let part = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(nested.serve(listener));
    for (url, whose) in [(&alone, "the root's"), (&part, "a component's")] {
        let client = LiveClient::connect(url).unwrap();
        let tree = ComponentTree::new(RemoteView::new(client.clone()));
        types_beside_its_caret(&client, tree, &format!("{whose} editor, in a window")).await;

        let client = LiveClient::connect(url).unwrap();
        let tree = ComponentTree::new(Screen::new(SubtreeProps {
            name: "editor".into(),
            mode: RenderMode::ServerInteractive,
            client: client.clone(),
            modules: ClientModules::new(),
        }));
        types_beside_its_caret(&client, tree, &format!("{whose} editor, in a part")).await;

        // Another view of it is told at once, on another connection too.
        if url == &alone {
            server.drop_connections();
            until("the reconnect", || client.is_connected()).await;
        }
        let mut again = ComponentTree::new(RemoteView::new(client.clone()));
        assert!(again.render().is_ok());
        assert_eq!(carets(&mut again).await.len(), 1, "{whose} editor");
    }
}

// A host forgets the caret of a node that is gone, and the part did not know
// that its session's nodes had been.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_shown_from_its_session_again_tells_its_caret_again() {
    let (_server, url) = editor_server().await;
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "heard").is_some()).await;
    let modules = ClientModules::new();
    modules.register::<Counter>("editor", |snapshot| snapshot);
    let mut tree = ComponentTree::new(Screen::new(SubtreeProps {
        name: "editor".into(),
        mode: RenderMode::ServerInteractive,
        client: client.clone(),
        modules,
    }));
    let editor = editor_of(&tree).expect("the session's view");
    tree.dispatch(Event::TextInput { target: Some(editor), text: "a".into() });
    let told = carets(&mut tree).await;
    assert_eq!(told.len(), 1);

    let mode = |name: &str| Event::TextInput { target: None, text: name.into() };
    tree.dispatch(mode("client"));
    assert_eq!((editor_of(&tree), tree.take_input_requests().len()), (None, 0));
    tree.dispatch(mode("server"));
    assert_eq!(editor_of(&tree), Some(editor), "the same node to a host");
    assert_eq!(carets(&mut tree).await, told);
}

/// Each kind of control with a value, one to change and one to read.
fn controls_to_read() -> Vec<Node> {
    const NAMES: [&str; 2] = ["Red", "Green"];
    let mut controls = Vec::new();
    for read_only in [false, true] {
        let key = |kind: &str| format!("{kind}-{}", if read_only { "held" } else { "open" });
        let day = rustnative_core::CalendarDate::new(2026, 12, 31).unwrap();
        let both = [
            Node::text_input(key("text"), "ab"),
            Node::text_input(key("masked"), "ab").masked(true),
            Node::multiline_text(key("multiline"), "a\nb"),
            Node::spinner(key("number"), 5, 0, 10),
            Node::checkbox(key("checkbox"), "Agree", true),
            Node::radio(key("radio"), "This one", true),
            Node::toggle(key("toggle"), "On", true),
            Node::slider(key("slider"), 5, 0, 10),
            Node::select(key("select"), NAMES, Some(0)),
            Node::list_box(key("list"), NAMES, Some(0)),
            Node::date_picker(key("date"), day),
        ];
        controls.extend(both.map(|node| {
            let info = node.accessibility().clone().read_only(read_only);
            node.with_accessibility(info)
        }));
    }
    controls
}

struct Record(());

impl Component for Record {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(())
    }
    fn props(&self) -> &() {
        &self.0
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("record", controls_to_read())
    }
    fn update(&mut self, _: Event) {}
}

struct RecordApp;

impl LiveApp for RecordApp {
    type Root = Record;
    fn root(&self, _: Option<Value>) -> Record {
        Record(())
    }
}

// Second pass 5: a session's read-only field was one to write in on a native
// client. What a host makes of such a node, and tells a screen reader, is the
// shared suites' (`assistive_technology_is_told_what_is_read_only`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_client_shows_a_sessions_read_only_controls_as_such() {
    let (_server, url) = server_for(RecordApp, Duration::from_secs(30)).await;
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || client.view().is_some()).await;
    let whole = ComponentTree::new(rustnative_sync::live::RemoteView::new(client.clone()));
    let part = ComponentTree::new(Screen::new(SubtreeProps {
        name: "record".into(),
        mode: RenderMode::ServerInteractive,
        client: client.clone(),
        modules: ClientModules::new(),
    }));
    for (tree, what) in [(whole, "a window"), (part, "a part")] {
        let mut told = Vec::new();
        tree.view().visit(&mut |node, _, _| {
            let key = rustnative_core::wire::arrived_key(node.id()).unwrap_or_default();
            if key.ends_with("-held") || key.ends_with("-open") {
                told.push((key.ends_with("-held"), node.accessibility().is_read_only()));
            }
        });
        assert_eq!(told.len(), 22, "{what} shows every control");
        assert!(told.iter().all(|(held, told)| held == told), "{what}: {told:?}");
    }
}

/// A message with a number, in German.
struct Mailbox;
impl Component for Mailbox {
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
        Node::column("mailbox", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        context.provide_env(&rustnative_core::keys::LOCALE, rustnative_core::Locale::new("de"));
        let mail = context.child_with_props::<Mail, _>("mail", (), Mail::new);
        Node::column("mailbox", [mail])
    }
}

struct Mail;
impl Component for Mail {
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
        Node::label("mail", rustnative_core::i18n::Message::new("mail").arg("n", 1234))
    }
    fn update(&mut self, _: Event) {}
}

struct MailboxApp;
impl LiveApp for MailboxApp {
    type Root = Mailbox;
    fn root(&self, _: Option<Value>) -> Mailbox {
        Mailbox
    }
}

// L2-F15, the web's half: a session had no catalogues, so a message became
// its key once the session's tree took the place of the page's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_shows_messages_and_numbers_as_its_page_does() {
    let files = [("en", "mail = { $n } messages\n"), ("de", "mail = { $n } Nachrichten\n")];
    let catalogues = rustnative_core::i18n::Catalogues::parse("en", &files).unwrap();
    let server = LiveServer::new(MailboxApp, Duration::from_secs(30));
    server.set_services(
        rustnative_core::Services::default().with_catalogues(std::sync::Arc::new(catalogues)),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "mail").is_some()).await;
    assert_eq!(label(&client, "mail").as_deref(), Some("\u{2068}1.234\u{2069} Nachrichten"));
}

struct Keys;
impl Component for Keys {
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
        Node::column("keys", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let modifiers = rustnative_core::KeyModifiers { meta: true, ..Default::default() };
        let search =
            rustnative_core::Shortcut::new(rustnative_core::KeyCode::Character('k'), modifiers);
        Node::label("keys", search.label_for(context.env(&rustnative_core::keys::KEY_NAMES)))
    }
}

struct KeysApp;
impl LiveApp for KeysApp {
    type Root = Keys;
    fn root(&self, _: Option<Value>) -> Keys {
        Keys
    }
}

// U36: a session named the keys of the server's machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_never_names_the_keys_of_its_server() {
    let server = LiveServer::new(KeysApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(std::sync::Arc::clone(&server).serve(listener));
    let client = LiveClient::connect(&url).unwrap();
    until("the first tree", || label(&client, "keys").is_some()).await;
    assert_eq!(label(&client, "keys").as_deref(), Some("Meta+K"));
}

/// Says where it is, and counts its clicks.
struct Placed(i64);

impl Component for Placed {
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
        Node::label("placed", "")
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        use rustnative_core::keys;
        let place = format!(
            "{} {:?} {:?} {:?} {}",
            context.env(&keys::LOCALE).tag(),
            context.env(&keys::LAYOUT_DIRECTION),
            context.env(&keys::COLOR_SCHEME),
            context.env(&keys::POINTER),
            context.env(&keys::WINDOW_WIDTH),
        );
        let can = context.capabilities();
        let can = [rustnative_core::Capability::Ime, rustnative_core::Capability::Storage]
            .map(|it| can.supports(it));
        Node::column(
            "root",
            [
                Node::label("place", place),
                Node::label("can", format!("{can:?}")),
                Node::label("count", format!("Count {}", self.0)),
                Node::button("increment", "Add one"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        self.0 += i64::from(matches!(event, Event::Click { .. }));
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.0))
    }
}

struct PlacedApp;

impl LiveApp for PlacedApp {
    type Root = Placed;
    fn root(&self, snapshot: Option<Value>) -> Placed {
        Placed(snapshot.and_then(|count| count.as_i64()).unwrap_or(0))
    }
}

// OWED (web-hosts): a session rendered in the default language on every page,
// also one that began again from its sealed state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_begins_where_its_page_says_it_is() {
    let (_old, old) = server_for(PlacedApp, Duration::from_secs(30)).await;
    let (_new, new) = server_for(PlacedApp, Duration::from_secs(30)).await;
    let place = |frame: &Value| frame_text(frame, "place").unwrap();
    let ar = json!({ "locale": "ar", "dir": "rtl", "provided": { "dark": true }, "platform": "x" });
    let mut hello = json!({ "frame": "hello", "protocol": 1, "session": null, "env": ar });
    let mut page = raw_hello(&old, hello.clone()).await;
    let welcome = next_frame(&mut page, "welcome").await.unwrap();
    let first = next_frame(&mut page, "tree").await.unwrap();
    assert_eq!(place(&first), "ar Rtl Dark Fine 1024", "its first frame");
    let sealed = click_to(&mut page, 1, &mut 0).await;
    drop(page);

    // Back at the session that is held, it is the one it was.
    for part in ["session", "secret"] {
        hello[part] = welcome[part].clone();
    }
    hello["env"] = json!({ "locale": "de", "dir": "ltr" });
    let mut page = raw_hello(&old, hello.clone()).await;
    let held = next_frame(&mut page, "tree").await.unwrap();
    assert_eq!(place(&held), "ar Rtl Dark Fine 1024");
    // Elsewhere its tree is made anew, from the seal.
    hello["sealed"] = sealed;
    let mut page = raw_hello(&new, hello).await;
    let again = next_frame(&mut page, "tree").await.unwrap();
    assert_eq!(frame_text(&again, "count").as_deref(), Some("Count 1"));
    assert_eq!(place(&again), "de Ltr Light Fine 1024");

    // An older page says nothing of it.
    let mut older = raw_hello(&old, json!({ "frame": "hello", "session": null })).await;
    let first = next_frame(&mut older, "tree").await.unwrap();
    assert_eq!(place(&first), "en-US Ltr Light Fine 1024");
    assert_eq!(frame_text(&first, "can").as_deref(), Some("[false, false]"), "it is no browser");
}

// Review of the place: a client's text went into the session as it was, as
// long as a frame may be, and each event was dear from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_takes_no_language_that_is_none() {
    let (_server, url) = server_for(PlacedApp, Duration::from_secs(30)).await;
    for locale in ["a".repeat(1 << 16).as_str(), "ar\nx", ""] {
        let env = json!({ "locale": locale, "dir": "rtl", "platform": locale });
        let hello = json!({ "frame": "hello", "protocol": 1, "session": null, "env": env });
        let mut page = raw_hello(&url, hello).await;
        let first = next_frame(&mut page, "tree").await.unwrap();
        let place = frame_text(&first, "place").unwrap();
        assert!(place == "en-US Rtl Light Fine 1024", "{place:.60}");
    }
}

// Plan Task 3.6, the host traits of a session: it read the defaults in every
// browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_hears_what_the_persons_browser_is_like() {
    use futures_util::SinkExt;
    let (server, url) = server_for(PlacedApp, Duration::from_secs(30)).await;
    server.set_browser_encoding(std::sync::Arc::new(rustnative_web::live::encode));
    let hello = json!({
        "frame": "hello", "session": null, "dom": { "scope": "i0-", "flow": { "t": "root" } },
        "env": { "locale": "de", "dir": "ltr", "provided": { "coarse": false } },
    });
    let mut page = raw_hello(&url, hello).await;
    let shows = |text: &'static str| {
        move |frame: &Value| frame["frame"] == "dom" && frame["element"].to_string().contains(text)
    };
    let first = next_frame(&mut page, "dom").await.unwrap();
    assert!(shows("de Ltr Light Fine 1024")(&first), "as the server's markup: {first}");
    assert!(shows("[true, false]")(&first), "what a session can do: {first}");
    for (dark, shown) in [(true, "de Ltr Dark Fine 390"), (false, "de Ltr Light Fine 390")] {
        let facts = json!({
            "frame": "host", "viewport": [390, 844], "safe_area": [0, 0, 0, 0], "sizes": [],
            "traits": { "dark": dark, "coarse": true, "width": 390 },
        });
        page.send(tokio_tungstenite::tungstenite::Message::Text(facts.to_string())).await.unwrap();
        // The pointer the page provides stays.
        assert!(frame_where(&mut page, shows(shown)).await.is_some(), "{shown}");
    }
}

/// A page that shows a dialog, whose OK has Enter; it closes at Escape, which
/// it hears as a key.
struct Asks {
    open: bool,
    confirmed: u32,
}

impl Component for Asks {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { open: true, confirmed: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        use rustnative_core::{AccessibilityInfo, AccessibilityRole};
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Sure?");
        let dialog = Node::column("sheet", [Node::button("ok", "OK").with_command(CONFIRM)]);
        let dialog = self.open.then(|| dialog.with_accessibility(info));
        let page =
            [Node::button("below", "Below"), Node::label("confirmed", self.confirmed.to_string())];
        Node::column("page", page.into_iter().chain(dialog))
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { .. } => self.confirmed += 1,
            Event::KeyDown { key: rustnative_core::KeyCode::Escape, .. } => self.open = false,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        use rustnative_core::{Command, Shortcut};
        context.command(Command::new(CONFIRM, "OK").shortcut(Shortcut::ENTER));
        self.view()
    }
}

const CONFIRM: rustnative_core::CommandId = rustnative_core::CommandId::new("test.confirm");

struct AsksApp;

impl LiveApp for AsksApp {
    type Root = Asks;
    fn root(&self, _: Option<Value>) -> Asks {
        Asks::new(())
    }
}

// Second pass, C2: a native client kept both keys of a dialog that a session
// shows, for its own tree saw the dialog and had nothing to do with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_dialog_has_its_keys_on_a_native_client_too() {
    use rustnative_core::{KeyCode, KeyModifiers};
    let server = LiveServer::new(AsksApp, Duration::from_secs(30));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(server.serve(listener));
    for at in [None, Some("below"), Some("ok")] {
        let client = LiveClient::connect(&url).unwrap();
        let mut tree = ComponentTree::new(rustnative_sync::live::RemoteView::new(client));
        let shows = |tree: &ComponentTree, wanted: &str| {
            let mut found = false;
            tree.view().visit(&mut |node, _, _| {
                found |= matches!(node, Node::Label(label) if label.text() == wanted);
            });
            found
        };
        within("the dialog", async {
            while arrived(&tree, "ok").is_none() {
                tree.pump_tasks();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let target = at.and_then(|key| arrived(&tree, key));
        // As every host: first the shortcut, then the key if nobody took it.
        let press = |tree: &mut ComponentTree, key| {
            let modifiers = KeyModifiers::default();
            if !tree.handle_shortcut(key, modifiers, target) {
                tree.dispatch(Event::key_down(target, key, modifiers));
            }
        };
        // At the button itself Enter is the host's click.
        if at != Some("ok") {
            press(&mut tree, KeyCode::Enter);
            within("Enter", async {
                while !shows(&tree, "1") {
                    tree.pump_tasks();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
        }
        press(&mut tree, KeyCode::Escape);
        within("Escape", async {
            while arrived(&tree, "ok").is_some() {
                tree.pump_tasks();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }
}

/// A form that counts its presses, and a card and a panel, which show what they
/// are given as the window's width says.
struct Handed((Hand, Vec<Node>), u32);

#[derive(Clone, Copy, PartialEq)]
enum Hand {
    Form,
    /// With a frame of its own in a wide window.
    Card,
    /// Closed in a wide window; then with nothing of its own, then with a bar
    /// over what it has disabled, and at last with that bar alone.
    Panel,
}

impl Component for Handed {
    type Props = (Hand, Vec<Node>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props, 0)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        let paid = Node::label("paid", format!("paid {}", self.1));
        Node::column("form", [Node::button("pay", "Pay"), paid])
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let (hand, given) = &self.0;
        if *hand == Hand::Form {
            return self.view();
        }
        let width = context.env(&rustnative_core::keys::WINDOW_WIDTH);
        let framed = |key, text| {
            Node::column(key, std::iter::once(Node::label("bar", text)).chain(given.clone()))
        };
        match (hand, width) {
            (Hand::Card, 800..) => framed("card", "a card"),
            (Hand::Panel, 600..) => Node::column("panel", []),
            (Hand::Panel, 200..400) => framed("panel", "busy").disabled(true),
            (Hand::Panel, ..200) => framed("panel", "ready"),
            _ => given[0].clone(),
        }
    }
    fn update(&mut self, _: Event) {
        self.1 += 1;
    }
}

/// Gives a card its form, and the card to a panel.
struct HandsOn;

impl Component for HandsOn {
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
        Node::column("page", [])
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props("form", (Hand::Form, Vec::new()), Handed::new);
        let card = context.child_with_props("card", (Hand::Card, vec![form]), Handed::new);
        Node::column(
            "page",
            [context.child_with_props("panel", (Hand::Panel, vec![card]), Handed::new)],
        )
    }
    fn update(&mut self, _: Event) {}
}

struct HandedApp;

impl LiveApp for HandedApp {
    type Root = HandsOn;
    fn root(&self, _: Option<Value>) -> HandsOn {
        HandsOn
    }
}

/// The wire key of the button `key` in `frame`, if it has one.
fn button_key(frame: &Value, key: &str) -> Option<String> {
    let text = frame["tree"].to_string();
    text.split('"').find(|piece| piece.ends_with(&format!("~{key}"))).map(str::to_owned)
}

// The core's `a_panel_that_disables_a_card_whose_root_changed_while_it_was_closed_lets_no_press_through`,
// over a session's wire: the client saw the button enabled and its press arrived.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_button_that_a_panel_disabled_takes_no_press_of_a_session() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let (_server, url) = server_for(HandedApp, Duration::from_secs(30)).await;
    let mut page = raw_hello(&url, json!({ "frame": "hello", "session": null })).await;
    next_frame(&mut page, "tree").await.unwrap();
    let host = |width: u32| {
        let facts = json!({
            "frame": "host", "viewport": [width, 844], "safe_area": [0, 0, 0, 0], "sizes": [],
            "traits": { "width": width },
        });
        Message::Text(facts.to_string())
    };
    // The card has no frame any more, and the panel is still closed.
    page.send(host(700)).await.unwrap();
    page.send(host(500)).await.unwrap();
    let has_form = |frame: &Value| frame["frame"] == "tree" && button_key(frame, "pay").is_some();
    let open = within("the form", frame_where(&mut page, has_form)).await.unwrap();
    let pay = button_key(&open, "pay").unwrap();
    let click = |sequence: u64| {
        let event = json!({ "event": "click", "target": pay });
        let event = json!({ "frame": "event", "sequence": sequence, "event": event });
        Message::Text(event.to_string())
    };
    let bar = |text: &'static str| {
        move |frame: &Value| {
            frame["frame"] == "tree" && frame_text(frame, "bar").as_deref() == Some(text)
        }
    };
    page.send(host(300)).await.unwrap();
    page.send(click(1)).await.unwrap();
    within("the panel's bar", frame_where(&mut page, bar("busy"))).await.unwrap();
    page.send(host(100)).await.unwrap();
    let ready = within("the panel", frame_where(&mut page, bar("ready"))).await.unwrap();
    assert_eq!(frame_text(&ready, "paid").as_deref(), Some("paid 0"), "the press was refused");
    page.send(click(2)).await.unwrap();
    let paid = |frame: &Value| {
        frame["frame"] == "tree" && frame_text(frame, "paid").as_deref() == Some("paid 1")
    };
    within("a press that counts", frame_where(&mut page, paid)).await.unwrap();
}
