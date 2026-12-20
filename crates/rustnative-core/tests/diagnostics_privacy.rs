//! What diagnostics keep of what a person typed, pasted, and fetched
//! (`L3.10.9`): recordings, the trace, and the HTTP tape hold no text value,
//! keystroke, clipboard payload, URL query, or response body unless the
//! recording was told to keep it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::sync::Arc;

use rustnative_core::inspect::{HttpTape, RecordingHttp, RecordingPolicy};
use rustnative_core::{
    Application, ClipboardAction, Component, Event, HttpRequest, HttpResponse, HttpService,
    KeyCode, KeyModifiers, Node, NodeId, ServiceError, Services, Size, Window,
};

const MARKER: &str = "zq-marker-7731";

struct Form;

impl Component for Form {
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
        Node::column(
            "form",
            [
                Node::text_input("note", ""),
                Node::text_input("password", ""),
                Node::button("go", "Go"),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

fn form() -> Application {
    Application::new(Form, Window::new("Form", Size::new(320, 200)))
}

fn type_secrets(app: &mut Application) {
    let note = NodeId::from_key("note");
    let password = NodeId::from_key("password");
    app.dispatch(Event::TextChanged { target: note, value: MARKER.into() });
    app.dispatch(Event::TextInput { target: Some(note), text: MARKER.into() });
    for character in MARKER.chars() {
        app.dispatch(Event::KeyDown {
            target: Some(password),
            key: KeyCode::Character(character),
            modifiers: KeyModifiers::default(),
        });
    }
    app.dispatch(Event::Clipboard {
        target: Some(note),
        action: ClipboardAction::Paste { text: Some(MARKER.into()) },
    });
    app.dispatch(Event::DeepLink { url: format!("myapp://open/reset?token={MARKER}") });
}

fn typed(recording: &str) -> String {
    // Keystrokes are one character each: put them back together.
    let value: serde_json::Value = serde_json::from_str(recording).unwrap();
    value["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|input| input["event"]["key"]["Character"].as_str())
        .collect()
}

// L3-F41
#[test]
fn a_recording_keeps_no_text_keystroke_or_paste_it_was_not_told_to_keep() {
    let mut app = form();
    app.start_recording(RecordingPolicy::default());
    type_secrets(&mut app);
    let recording = serde_json::to_string(&app.stop_recording().unwrap()).unwrap();
    assert!(!recording.contains(MARKER), "{recording}");
    assert!(!typed(&recording).contains(MARKER), "the password, key by key: {recording}");
}

// L3-F41
#[test]
fn the_trace_keeps_no_text_or_paste() {
    let mut app = form();
    app.start_recording(RecordingPolicy::default());
    type_secrets(&mut app);
    let trace = serde_json::to_string(&app.trace()).unwrap();
    assert!(!trace.contains(MARKER), "{trace}");
}

struct Echo;

#[async_trait::async_trait]
impl HttpService for Echo {
    async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(200, Vec::new(), format!("{{\"session\":\"{MARKER}\"}}").into_bytes()))
    }
}

// L3-F41
#[test]
fn the_http_tape_keeps_no_query_or_body_unless_told_to() {
    let tape = HttpTape::new();
    let http = RecordingHttp::new(Arc::new(Echo), tape.clone());
    let services = Services::default().with_http(Arc::new(http));
    let response = futures_lite_block_on(
        services
            .http()
            .unwrap()
            .execute(HttpRequest::get(format!("https://api.example.com/v1/me?token={MARKER}"))),
    );
    assert!(response.unwrap().body_bytes().ends_with(b"\"}"), "the caller still gets the body");
    let recorded = serde_json::to_string(&tape.take()).unwrap();
    assert!(!recorded.contains(MARKER), "{recorded}");
    assert!(recorded.contains("https://api.example.com/v1/me"), "{recorded}");

    let kept = HttpTape::new().with_bodies();
    let http = RecordingHttp::new(Arc::new(Echo), kept.clone());
    drop(futures_lite_block_on(http.execute(HttpRequest::get("https://api.example.com/v1/me"))));
    assert!(serde_json::to_string(&kept.take()).unwrap().contains(MARKER), "told to keep bodies");
}

// L3-F41
#[test]
fn a_revealed_field_is_recorded_as_typed() {
    let mut app = form();
    app.start_recording(RecordingPolicy::default().reveal("note"));
    type_secrets(&mut app);
    let recording = serde_json::to_string(&app.stop_recording().unwrap()).unwrap();
    assert!(recording.contains(MARKER), "the revealed field's text: {recording}");
    assert!(!typed(&recording).contains(MARKER), "the password's keys stay withheld");
}

/// Runs `future`, which never waits on anything but itself, to completion.
fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}
