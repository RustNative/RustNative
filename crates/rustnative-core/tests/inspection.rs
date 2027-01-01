//! The inspection protocol (`PLAN.md` Milestone 44), answered by the core:
//! the tree, components and their state, editing, layout and style
//! explanations, tracing with render-or-skip reasons, history, recording
//! and replay, the overlay, and the transport.

#![cfg(feature = "markup")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::sync::OnceLock;
use std::time::Duration;

use rustnative_core::inspect::{
    ComponentInfo, Endpoint, HistoryEntry, LayoutExplanation, MAX_CONNECTIONS, MAX_FIRST_LINE,
    NoBackend, NodeInfo, Origin, OverlayMode, PROTOCOL_VERSION, Recording, Reply, Request,
    StyleExplanation, TraceEntry, TraceKind, send_request,
};
use rustnative_core::style::decl::{
    Condition, ConditionalDeclaration, Declaration, Fixed, Length, StyleProperty,
};
use rustnative_core::{
    Application, Color, Component, ComponentContext, ComponentTree, DeclarationSet, DrawList,
    EditError, Event, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, Paint, RectF, Size,
    SizeMode, StyleValue, Theme, TreeSnapshot, VisualStyle, Window, WindowId, classes,
};
use serde_json::{Value, json};

mod support_inspect;

/// A counter that shows its state to the inspector and makes it editable.
struct Counter {
    count: u32,
}

impl Component for Counter {
    type Props = ();
    type Message = u32;
    fn new((): ()) -> Self {
        Self { count: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "counter",
            [Node::label("count", format!("{}", self.count)), Node::button("increment", "More")],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.count += 1;
        }
    }
    fn message(&mut self, count: u32) {
        self.count = count;
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "count": self.count }))
    }
    fn edit(&self, field: &str, value: &Value) -> Option<u32> {
        (field == "count").then(|| value.as_u64().and_then(|v| u32::try_from(v).ok())).flatten()
    }
}

/// A form with a styled heading, a password field, and a counter child.
struct Screen {
    name: String,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { name: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("screen", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { target, value } = event
            && target == NodeId::from_key("name")
        {
            self.name = value;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let counter = context.child::<Counter>("counter");
        Node::column(
            "screen",
            [
                Node::label("heading", "Settings")
                    .with_class(classes!("text-lg hover:text-red-500"))
                    .with_style(VisualStyle::new().background(Color::rgb(1, 2, 3))),
                Node::text_input("name", self.name.clone()),
                Node::text_input("password", ""),
                Node::button_with_layout(
                    "save",
                    "Save",
                    LayoutStyle::new().width(SizeMode::Fixed(120)),
                ),
                counter,
            ],
        )
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!({ "name": self.name }))
    }
}

/// Renders a fixed node.
struct Show(Node);

impl Component for Show {
    type Props = Node;
    type Message = ();
    fn new(node: Node) -> Self {
        Self(node)
    }
    fn props(&self) -> &Node {
        &self.0
    }
    fn set_props(&mut self, node: Node) {
        self.0 = node;
    }
    fn view(&self) -> Node {
        self.0.clone()
    }
    fn update(&mut self, _: Event) {}
}

fn screen() -> Application {
    Application::new(Screen::new(()), Window::new("Screen", Size::new(400, 300)))
}

fn ok(reply: Reply) -> Value {
    match reply {
        Reply::Ok(value) => value,
        Reply::Error(error) => panic!("the inspector refused: {error}"),
    }
}

fn ask<T: serde::de::DeserializeOwned>(app: &mut Application, request: &Request) -> T {
    serde_json::from_value(ok(app.inspect(request, &NoBackend))).unwrap()
}

fn counter_path(app: &Application) -> String {
    app.components()
        .inspect_components()
        .into_iter()
        .find(|component| component.type_name.ends_with("Counter"))
        .unwrap()
        .path
}

fn click(app: &mut Application, component: Option<&str>, key: &str) {
    let target = app.components().find_node(component, key).unwrap();
    app.dispatch(Event::Click { target });
}

#[test]
fn the_tree_names_every_node_its_component_and_its_classes() {
    let mut app = screen();
    let tree: NodeInfo = ask(&mut app, &Request::Tree { window: None });
    assert_eq!(tree.key.as_deref(), Some("screen"));
    let heading = &tree.children[0];
    assert_eq!(heading.text.as_deref(), Some("Settings"));
    assert_eq!(heading.classes, ["text-lg hover:text-red-500"]);
    let counter = tree.children.last().unwrap();
    assert_eq!(counter.key.as_deref(), Some("counter"));
    assert!(counter.component.ends_with("Counter") || counter.component.contains("counter"));
    assert_eq!(counter.children[0].text.as_deref(), Some("0"));
}

#[test]
fn state_is_read_and_edited_through_a_message() {
    let mut app = screen();
    let components: Vec<ComponentInfo> = ask(&mut app, &Request::Components { window: None });
    assert_eq!(components.len(), 2);
    let path = counter_path(&app);
    let state: Value = ask(&mut app, &Request::State { path: path.clone(), window: None });
    assert_eq!(state, json!({ "count": 0 }));

    let edited: ComponentInfo = ask(
        &mut app,
        &Request::SetState {
            path: path.clone(),
            field: "count".into(),
            value: json!(41),
            window: None,
        },
    );
    assert_eq!(edited.state, Some(json!({ "count": 41 })));
    let tree: NodeInfo = ask(&mut app, &Request::Tree { window: None });
    assert_eq!(tree.children.last().unwrap().children[0].text.as_deref(), Some("41"));

    // A field the component does not make editable is refused, not guessed.
    let refused = app.inspect(
        &Request::SetState { path, field: "colour".into(), value: json!(1), window: None },
        &NoBackend,
    );
    assert!(matches!(refused, Reply::Error(message) if message.contains("colour")));

    // ERR-1: a caller tells the two reasons apart.
    let mut tree = ComponentTree::new(Counter { count: 0 });
    let root = tree.root_path().to_owned();
    let nowhere = tree.edit_component("/nowhere", "count", &json!(1));
    assert_eq!(nowhere, Err(EditError::NoComponent { path: "/nowhere".into() }));
    let refused = tree.edit_component(&root, "colour", &json!(1)).unwrap_err();
    assert!(matches!(&refused, EditError::NotEditable { field, .. } if field == "colour"));
    assert_eq!(refused.to_string(), format!("`{root}` does not make `colour` editable to 1"));
}

#[test]
fn layout_is_explained_by_size_mode_and_parent() {
    let mut app = screen();
    let save: LayoutExplanation =
        ask(&mut app, &Request::ExplainLayout { node: "save".into(), window: None });
    assert_eq!(save.rect[2], 120);
    assert!(!save.realized, "no backend: the shared engine computed it");
    assert!(save.reasons[0].contains("`screen`"), "{:?}", save.reasons);
    assert!(save.reasons.iter().any(|reason| reason.contains("Fixed(120): exactly 120")));
    let name: LayoutExplanation =
        ask(&mut app, &Request::ExplainLayout { node: "name".into(), window: None });
    assert!(
        name.reasons.iter().any(|reason| reason.starts_with("width Fill")),
        "{:?}",
        name.reasons
    );

    // By component and key: the counter's own label.
    let path = counter_path(&app);
    let count: LayoutExplanation =
        ask(&mut app, &Request::ExplainLayout { node: format!("{path}::count"), window: None });
    assert!(count.reasons.iter().any(|reason| reason.starts_with("height Auto")));
    assert!(matches!(
        app.inspect(&Request::ExplainLayout { node: "nothing".into(), window: None }, &NoBackend),
        Reply::Error(_)
    ));
}

#[test]
fn style_is_explained_by_precedence_level() {
    let mut app = screen();
    let heading: StyleExplanation =
        ask(&mut app, &Request::ExplainStyle { node: "heading".into(), window: None });
    let source = |property: &str| {
        heading.sources.iter().filter(|source| source.property == property).collect::<Vec<_>>()
    };
    // The font size from a class, with the class named.
    let size = source("font-size");
    assert_eq!(size[0].origin, Origin::Class { class: "text-lg".into() });
    assert!(size[0].applies);
    // A state variant: written under `hover:`, not applying in the normal
    // state's resolution but listed.
    let color = source("color");
    assert!(color.iter().any(|source| {
        source.origin == Origin::Class { class: "hover:text-red-500".into() }
            && source.condition.as_deref() == Some("hover:")
            && source.resolved.is_some()
    }));
    // A typed override, and the kind's default.
    assert_eq!(source("background-color")[0].origin, Origin::TypedOverride);
    assert!(
        color
            .iter()
            .any(|source| source.origin == Origin::ComponentDefault { kind: "Label".into() })
    );
}

// U51k: the explanation resolved a token without its property, and so showed
// a padding of -4px on a node that has none.
#[test]
fn an_explained_style_shows_the_value_the_node_has() {
    // A set takes what lives for good, and here it is still known at the end.
    static DECLARED: OnceLock<Vec<[ConditionalDeclaration; 1]>> = OnceLock::new();
    let theme = Theme::default()
        .with_token("back", StyleValue::Computed(Length::Px(Fixed::from_int(-4))))
        .with_token("edge", StyleValue::Length(Length::Px(Fixed::from_int(4))));
    let scaled = |by| StyleValue::Scaled("edge".into(), Fixed::from_int(by));
    let literal = StyleValue::Length(Length::Px(Fixed::from_int(-4)));
    let cases = [
        (StyleProperty::PaddingTop, StyleValue::Token("back".into()), "0px", true),
        (StyleProperty::PaddingTop, scaled(-1), "0px", true),
        (StyleProperty::PaddingTop, scaled(2), "8px", true),
        (StyleProperty::MarginTop, scaled(-1), "-4px", true),
        // Ignored, as a browser ignores it, and said to be.
        (StyleProperty::PaddingTop, literal, "", false),
    ];
    let declared = DECLARED.get_or_init(|| {
        let declaration = |(property, value, ..): &(StyleProperty, StyleValue, _, _)| {
            let declaration = Declaration { property: *property, value: value.clone() };
            [ConditionalDeclaration { condition: Condition::default(), declaration }]
        };
        cases.iter().map(declaration).collect()
    });
    for ((property, value, resolved, applies), declared) in cases.into_iter().zip(declared) {
        println!("{property}: {value}");
        let declarations = DeclarationSet::from_static(declared);
        let heading = Node::label("heading", "Settings").with_declarations(declarations);
        let mut app = Application::new(Show(heading), Window::new("Show", Size::new(400, 300)));
        app.set_theme(theme.clone());
        let heading: StyleExplanation =
            ask(&mut app, &Request::ExplainStyle { node: "heading".into(), window: None });
        let source =
            heading.sources.iter().find(|source| source.property == property.css_name()).unwrap();
        assert_eq!(source.resolved.as_deref().unwrap_or_default(), resolved);
        assert_eq!(source.applies, applies);
    }
}

#[test]
fn the_trace_gives_every_component_a_render_or_skip_reason() {
    let mut app = screen();
    let _: Value = ask(&mut app, &Request::Hello);
    let path = counter_path(&app);
    click(&mut app, Some(&path), "increment");
    let trace: Vec<TraceEntry> = ask(&mut app, &Request::Trace { since: 0 });
    let TraceKind::Event { handled, pass: Some(pass), .. } = &trace.last().unwrap().kind else {
        panic!("{trace:?}")
    };
    assert!(handled);
    assert_eq!(pass.rendered.len(), 1);
    assert_eq!(pass.rendered[0].component, path);
    assert_eq!(pass.rendered[0].cause, "event");
    assert_eq!(pass.skipped.len(), 1, "the screen did not render: {pass:?}");

    let history: Vec<HistoryEntry> =
        ask(&mut app, &Request::History { component: Some(path.clone()) });
    assert_eq!(history.last().unwrap().states[&path], json!({ "count": 1 }));
}

#[test]
fn a_recording_redacts_replays_and_becomes_a_test() {
    let mut app = screen();
    let _: Value = ask(
        &mut app,
        // A number is withheld unless revealed, as a string is (U37 fix
        // round 2, R3), and so is a component key path's segment (round
        // 4, N5): the count and its component are named so the final state
        // can be compared below.
        &Request::StartRecording {
            redact: vec!["password".into()],
            reveal: vec!["name".into(), "count".into(), "counter".into()],
        },
    );
    let name = app.components().find_node(None, "name").unwrap();
    let password = app.components().find_node(None, "password").unwrap();
    app.dispatch(Event::TextChanged { target: name, value: "Ada".into() });
    app.dispatch(Event::TextChanged { target: password, value: "hunter2".into() });
    let path = counter_path(&app);
    click(&mut app, Some(&path), "increment");
    click(&mut app, Some(&path), "increment");
    let recording: Recording = ask(&mut app, &Request::StopRecording);
    let text = serde_json::to_string(&recording).unwrap();
    assert!(!text.contains("hunter2"), "a redacted value is never recorded");
    assert!(text.contains("[redacted]"));
    let relative = path.strip_prefix(app.components().root_path()).unwrap();
    assert_eq!(relative, "/counter", "recordings name components from the root");
    assert_eq!(recording.final_state[relative], json!({ "count": 2 }));

    // Replay into a fresh application — another run of the same program —
    // skipping the redacted input, reaches the same state.
    let mut replayed = screen();
    let mut without_secret = recording.clone();
    without_secret
        .inputs
        .retain(|input| !serde_json::to_string(input).unwrap().contains("[redacted]"));
    let count = without_secret
        .replay(&mut replayed, rustnative_core::WindowId::PRIMARY, |_, _| {})
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(replayed.components().relative_states(), recording.final_state);
    // The redacted input itself refuses to replay rather than typing
    // `[redacted]` into the field.
    assert!(
        recording.replay(&mut screen(), rustnative_core::WindowId::PRIMARY, |_, _| {}).is_err()
    );

    let generated = recording.to_test("replays_the_session", "my_app::Screen::new(())");
    assert!(generated.contains("#[test]\nfn replays_the_session()"));
    assert!(generated.contains("app.replay(&recording)"));
}

/// Hears each press of a key, and whether it is held down.
struct Keys(Vec<bool>);

impl Component for Keys {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Vec::new())
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("keys", [Node::label("heard", format!("{:?}", self.0))])
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { repeated, .. } = event {
            self.0.push(repeated);
        }
    }
}

// Second pass over the hosts, 7: a component is told that a key is held down,
// and so is the one a recording is replayed to.
#[test]
fn a_recorded_key_that_was_held_down_is_replayed_as_held() {
    let keys = || Application::new(Keys(Vec::new()), Window::new("Keys", Size::new(200, 100)));
    let heard = |app: &Application| {
        let shown = TreeSnapshot::from_node(&app.view_for(WindowId::PRIMARY).unwrap()).unwrap();
        shown.get(NodeId::from_key("heard")).unwrap().text.clone().unwrap()
    };
    let mut app = keys();
    let start = Request::StartRecording { redact: Vec::new(), reveal: Vec::new() };
    let _: Value = ask(&mut app, &start);
    let (target, key, modifiers) = (None, KeyCode::ArrowDown, KeyModifiers::default());
    app.dispatch(Event::key_down(target, key, modifiers));
    app.dispatch(Event::KeyDown { target, key, modifiers, repeated: true });
    let recording: Recording = ask(&mut app, &Request::StopRecording);
    assert_eq!(heard(&app), "[false, true]");
    let text = serde_json::to_string(&recording).unwrap();
    assert_eq!(text.matches("repeated").count(), 1, "said only of the one that is: {text}");
    let replayed = |text: &str| {
        let mut app = keys();
        let recording: Recording = serde_json::from_str(text).unwrap();
        recording.replay(&mut app, WindowId::PRIMARY, |_, _| {}).unwrap();
        heard(&app)
    };
    assert_eq!(replayed(&text), "[false, true]");
    // As one that was made before a key said so.
    assert_eq!(replayed(&text.replace(",\"repeated\":true", "")), "[false, false]");
}

#[test]
fn the_overlay_is_a_draw_list_over_the_laid_out_nodes() {
    let mut app = screen();
    assert!(
        app.overlay_draw_list(
            rustnative_core::WindowId::PRIMARY,
            &std::collections::HashMap::default()
        )
        .is_none()
    );
    let _: Value = ask(&mut app, &Request::Overlay { mode: Some(OverlayMode::Layout) });
    let rects = std::collections::HashMap::from([(
        NodeId::from_key("save"),
        rustnative_core::Rect::new(10, 20, 120, 30),
    )]);
    let list = app.overlay_draw_list(rustnative_core::WindowId::PRIMARY, &rects).unwrap();
    assert_eq!(list.commands().len(), 2, "an outline and a label");
}

/// L3-F45: a target was looked for in the event's `Debug` text. It is the node
/// of that wire key, in whichever component it is.
#[test]
fn the_overlay_outlines_the_targets_of_the_last_events_the_newest_brightest() {
    let mut app = screen();
    let _: Value = ask(&mut app, &Request::Overlay { mode: Some(OverlayMode::Events) });
    let path = counter_path(&app);
    let node = |path: Option<&str>, key| app.components().find_node(path, key).unwrap();
    let (name, password) = (node(None, "name"), node(None, "password"));
    let (save, increment) = (node(None, "save"), node(Some(&path), "increment"));
    let rects = [name, save, increment]
        .into_iter()
        .zip([0, 40, 80])
        .map(|(node, y)| (node, rustnative_core::Rect::new(10, y, 120, 30)))
        .collect();
    app.dispatch(Event::Click { target: save });
    // Not laid out, so not drawn.
    app.dispatch(Event::TextChanged { target: password, value: "name".into() });
    app.dispatch(Event::Click { target: increment });
    let outline = |list: DrawList, y, alpha| {
        let paint = Paint::color(Color::rgba(232, 17, 35, alpha)).stroke_width(2.0);
        list.stroke_rect(RectF::new(10.0, y, 120.0, 30.0), paint)
    };
    let expected = outline(outline(DrawList::new(), 80.0, 255), 40.0, 245);
    let drawn = app.overlay_draw_list(rustnative_core::WindowId::PRIMARY, &rects).unwrap();
    assert_eq!(drawn.commands(), expected.commands());
}

#[test]
#[cfg_attr(not(feature = "os-random"), ignore = "such a build starts no inspector")]
#[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
fn the_transport_answers_with_the_token_and_refuses_without_it() {
    let mut app = screen();
    let endpoint = app.enable_inspection(None).unwrap();
    assert!(endpoint.addr.ip().is_loopback());
    let client = {
        let endpoint = endpoint.clone();
        std::thread::spawn(move || send_request(&endpoint, &Request::Hello).unwrap())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !client.is_finished() {
        app.poll_inspection(&NoBackend);
        assert!(std::time::Instant::now() < deadline, "no request arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    let hello = ok(client.join().unwrap());
    assert_eq!(hello["version"], json!(1));
    assert_eq!(hello["backend"], json!("core"));

    let mut wrong = endpoint;
    wrong.token = "0".repeat(32);
    let refused = send_request(&wrong, &Request::Hello).unwrap();
    assert_eq!(refused, Reply::Error("wrong token".into()));
}

/// Catches: a build that cannot make a token nobody guesses, and starts an
/// inspector with another one.
#[test]
#[cfg(not(feature = "os-random"))]
fn a_build_without_a_random_source_starts_no_inspector() {
    let refused = screen().enable_inspection(None).unwrap_err().to_string();
    assert!(refused.contains("no random source"), "{refused}");
}

#[test]
fn a_style_file_s_tokens_reach_the_running_application_and_quit_is_a_request() {
    let mut app = screen();
    let token = |app: &Application| {
        app.theme()
            .tokens()
            .resolve(&rustnative_core::StyleValue::Token("color-accent".to_owned().into()))
    };
    assert_eq!(token(&app), None);
    let css = "@theme {\n  --color-accent: #102030;\n}\n";
    let count: usize = ask(&mut app, &Request::SetStyleFile { css: css.into() });
    assert!(count > 0);
    assert_eq!(
        token(&app),
        Some(rustnative_core::StyleValue::Color(Color::rgb(0x10, 0x20, 0x30))),
        "the new token is resolvable without a rebuild"
    );
    let unfinished = "@theme {";
    assert!(matches!(
        app.inspect(&Request::SetStyleFile { css: unfinished.into() }, &NoBackend),
        Reply::Error(_)
    ));
    // ERR-1: each error says where it is in the file.
    let errors = app.apply_style_file(unfinished).unwrap_err();
    assert_ne!(errors.errors(), []);
    assert!(errors.errors().iter().all(|error| unfinished.get(error.range.clone()).is_some()));

    assert!(!app.take_quit_request());
    let _: bool = ask(&mut app, &Request::Quit);
    assert!(app.take_quit_request(), "the backend closes the application");
    assert!(!app.take_quit_request(), "once");
}

/// A `Hello` over the transport, answered by `app` on this thread.
fn hello_over_tcp(app: &mut Application, endpoint: &Endpoint) -> Reply {
    let client = {
        let endpoint = endpoint.clone();
        std::thread::spawn(move || send_request(&endpoint, &Request::Hello).unwrap())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !client.is_finished() {
        app.poll_inspection(&NoBackend);
        assert!(std::time::Instant::now() < deadline, "no request arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    client.join().unwrap()
}

/// The first line the server writes on `stream`; empty if it closes without
/// one. The minute only keeps a server that never answers from hanging the
/// test.
fn first_line(stream: std::net::TcpStream) -> String {
    use std::io::BufRead;
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let started = std::time::Instant::now();
    let mut line = String::new();
    if let Err(error) = std::io::BufReader::new(stream).read_line(&mut line) {
        let (kind, waited) = (error.kind(), started.elapsed());
        panic!("no answer after {waited:?}: {kind:?}, {error}; read so far: {line:?}");
    }
    line
}

#[test]
#[cfg_attr(not(feature = "os-random"), ignore = "such a build starts no inspector")]
#[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
fn a_line_over_the_limit_is_refused_before_the_token_and_the_server_keeps_serving() {
    use std::io::Write;
    let mut app = screen();
    let endpoint = app.enable_inspection(None).unwrap();

    // A request with the right token, but padded one byte over the limit and
    // with no line ending: the length is judged before the token is read.
    let request = json!({
        "token": endpoint.token,
        "version": PROTOCOL_VERSION,
        "request": Request::Hello,
    })
    .to_string();
    let line = format!("{request:<width$}", width = MAX_FIRST_LINE + 1);
    let mut hostile = std::net::TcpStream::connect(endpoint.addr).unwrap();
    hostile.write_all(line.as_bytes()).unwrap();
    let reply = first_line(hostile);
    assert!(reply.contains("line too long"), "an over-long line is refused: {reply:?}");

    assert!(matches!(hello_over_tcp(&mut app, &endpoint), Reply::Ok(_)));
}

#[test]
#[cfg_attr(not(feature = "os-random"), ignore = "such a build starts no inspector")]
#[cfg_attr(miri, ignore = "it opens a TCP socket and waits on it in another thread")]
fn clients_that_hold_every_connection_open_keep_nobody_out() {
    let mut app = screen();
    let endpoint = app.enable_inspection(None).unwrap();
    let held: Vec<_> = (0..MAX_CONNECTIONS)
        .map(|_| std::net::TcpStream::connect(endpoint.addr).unwrap())
        .collect();
    // None of them sent the token, so the oldest gives its place up.
    assert!(matches!(hello_over_tcp(&mut app, &endpoint), Reply::Ok(_)));
    drop(held);
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 256, ..Default::default() })]

    // Plan task 3.12 step 1: every request and reply survives the protocol's
    // JSON line form, one line each.
    #[test]
    fn every_protocol_message_round_trips(
        request in support_inspect::request(),
        reply in support_inspect::reply(),
    ) {
        let line = serde_json::to_string(&request).unwrap();
        proptest::prop_assert!(!line.contains('\n'), "one line: {line}");
        proptest::prop_assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), request);
        let line = serde_json::to_string(&reply).unwrap();
        proptest::prop_assert!(!line.contains('\n'), "one line: {line}");
        proptest::prop_assert_eq!(serde_json::from_str::<Reply>(&line).unwrap(), reply);
    }
}
