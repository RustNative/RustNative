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

/// A form that keeps what is typed in its state, as most do: the field's
/// text, what was submitted, a map keyed by it, and a parsed PIN.
#[derive(Default)]
struct Login {
    password: String,
    note: String,
    submitted: Vec<String>,
    by_name: std::collections::BTreeMap<String, u32>,
    pin: u64,
}

impl Component for Login {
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
        Node::column(
            "form",
            [
                Node::text_input("password", self.password.clone()),
                Node::text_input("note", self.note.clone()),
                Node::text_input("pin", self.pin.to_string()),
                Node::button("go", "Go"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::TextChanged { target, value } if target.is_key("password") => {
                self.password = value;
            }
            Event::TextChanged { target, value } if target.is_key("note") => self.note = value,
            Event::TextChanged { target, value } if target.is_key("pin") => {
                self.pin = value.parse().unwrap_or_default();
            }
            Event::Click { .. } => {
                self.submitted.push(format!("sent: {}", self.password));
                self.by_name.insert(self.password.clone(), 1);
                self.password.clear();
            }
            _ => {}
        }
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "password": self.password,
            "note": self.note,
            "submitted": self.submitted,
            "by_name": self.by_name,
            "pin": self.pin,
        }))
    }
}

// L3-F41, U37 fix round 1 (M3): what a form mirrors into its state is
// withheld from the final state as from the input, and a replay is
// compared on what was kept.
#[test]
fn a_recording_keeps_no_typed_text_in_its_final_state() {
    let mut app = Application::new(Login::default(), Window::new("Login", Size::new(320, 200)));
    app.start_recording(RecordingPolicy::default().reveal("note"));
    let password = app.components().find_node(None, "password").unwrap();
    let note = app.components().find_node(None, "note").unwrap();
    let pin = app.components().find_node(None, "pin").unwrap();
    let go = app.components().find_node(None, "go").unwrap();
    app.dispatch(Event::TextChanged { target: password, value: MARKER.into() });
    app.dispatch(Event::Click { target: go });
    app.dispatch(Event::TextChanged { target: password, value: format!("{MARKER}-2") });
    app.dispatch(Event::TextChanged { target: pin, value: "731904".into() });
    app.dispatch(Event::TextChanged { target: note, value: "shown".into() });
    let recording = app.stop_recording().unwrap();
    let text = serde_json::to_string(&recording).unwrap();
    assert!(!text.contains(MARKER) && !text.contains("731904"), "{text}");
    assert!(text.contains("shown"), "a revealed field's text stays: {text}");
    assert_eq!(
        recording.kept_state(app.components().relative_states()),
        recording.final_state,
        "the live state matches on what was kept"
    );
}

// U37 fix round 2 (R3): a PIN typed with a leading zero and kept as a
// number no longer reads as the text typed; every number is withheld
// unless revealed.
#[test]
fn a_number_parsed_from_typed_text_is_withheld() {
    let mut app = Application::new(Login::default(), Window::new("Login", Size::new(320, 200)));
    app.start_recording(RecordingPolicy::default());
    let pin = app.components().find_node(None, "pin").unwrap();
    app.dispatch(Event::TextChanged { target: pin, value: "0731".into() });
    let recording = app.stop_recording().unwrap();
    let text = serde_json::to_string(&recording.final_state).unwrap();
    assert!(!text.contains("731"), "{text}");
    assert_eq!(
        recording.kept_state(app.components().relative_states()),
        recording.final_state,
        "the live state matches on what was kept"
    );
}

/// Answers every request with `status` and `headers`.
struct Answer(u16, Vec<(String, String)>);

#[async_trait::async_trait]
impl HttpService for Answer {
    async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(self.0, self.1.clone(), Vec::new()))
    }
}

/// A scope's guarded HTTP service as a plain one.
struct Through(rustnative_core::grant::Granted<dyn HttpService>);

#[async_trait::async_trait]
impl HttpService for Through {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.0.get().execute(request).await
    }
}

// L3-F41, U37 fix round 1 (L1): credentials before the host, and a URL
// an error names (a refused redirect's OAuth callback), stay off the tape.
#[test]
fn the_http_tape_keeps_no_userinfo_or_query_from_an_error() {
    let tape = HttpTape::new();
    let http = RecordingHttp::new(Arc::new(Answer(200, Vec::new())), tape.clone());
    drop(futures_lite_block_on(
        http.execute(HttpRequest::get(format!("https://user:{MARKER}@api.example.com/v1"))),
    ));
    let recorded = serde_json::to_string(&tape.take()).unwrap();
    assert!(!recorded.contains(MARKER), "{recorded}");
    assert!(recorded.contains("https://api.example.com/v1"), "{recorded}");

    let callback = format!("myapp:callback?code={MARKER}");
    let inner = Arc::new(Answer(302, vec![("Location".into(), callback)]));
    let scoped = Services::default().with_http(inner).scoped(
        rustnative_core::grant::GrantSet::none()
            .with(rustnative_core::grant::Grant::Origins(vec!["https://auth.example".into()])),
    );
    let guarded = scoped.http().unwrap();
    let tape = HttpTape::new();
    let http = RecordingHttp::new(Arc::new(Through(guarded)), tape.clone());
    let outcome =
        futures_lite_block_on(http.execute(HttpRequest::get("https://auth.example/authorize")));
    assert!(outcome.is_err(), "the redirect out of the grant is refused");
    let recorded = serde_json::to_string(&tape.take()).unwrap();
    assert!(!recorded.contains(MARKER), "{recorded}");
    assert!(recorded.contains("myapp:callback?[redacted]"), "the error's kind stays: {recorded}");
}

// U37 fix round 2 (R2): a URL in any response header (a redirect's
// Location, Content-Location, Link, Refresh) keeps no query on the tape.
#[test]
fn the_http_tape_keeps_no_query_in_a_header() {
    let headers = vec![
        ("Location".into(), format!("myapp://cb?code={MARKER}")),
        ("Content-Location".into(), format!("/r?token={MARKER}")),
        ("Link".into(), format!("<https://api.example/p?after={MARKER}>; rel=\"next\"")),
        ("Refresh".into(), format!("0; url=https://api.example/?s={MARKER}")),
        ("Content-Type".into(), "text/plain".into()),
    ];
    let tape = HttpTape::new();
    let http = RecordingHttp::new(Arc::new(Answer(302, headers)), tape.clone());
    drop(futures_lite_block_on(
        http.execute(
            HttpRequest::get("https://auth.example/authorize")
                .redirects(rustnative_core::Redirects::Stop),
        ),
    ));
    let recorded = serde_json::to_string(&tape.take()).unwrap();
    assert!(!recorded.contains(MARKER), "{recorded}");
    assert!(recorded.contains("myapp://cb?[redacted]"), "{recorded}");
    assert!(recorded.contains("text/plain"), "a header with no URL stays: {recorded}");
}
