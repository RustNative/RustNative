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
    Application, ClipboardAction, Component, Composition, DrawList, Event, HttpRequest,
    HttpResponse, HttpService, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, ServiceError,
    Services, Size, Window,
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
    let canvas = NodeId::from_key("form");
    app.dispatch(Event::TextInput { target: Some(canvas), text: MARKER.into() });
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
    /// Keyed by what was typed, transformed (U37 fix round 3, N2).
    seen: std::collections::BTreeMap<u32, bool>,
    tags: std::collections::BTreeMap<String, bool>,
    account: u64,
    count: u32,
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
                Node::text_input("tag", ""),
                Node::text_input("account", self.account.to_string()),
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
                self.seen.insert(value.parse().unwrap_or_default(), true);
            }
            Event::TextChanged { target, value } if target.is_key("tag") => {
                self.tags.insert(value.trim().to_lowercase(), true);
            }
            Event::TextChanged { target, value } if target.is_key("account") => {
                self.account = value.parse().unwrap_or_default();
            }
            Event::Click { .. } => {
                self.count += 1;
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
            "seen": self.seen,
            "tags": self.tags,
            "account": self.account,
            "count": self.count,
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

// U37 fix round 3 (N2): what was typed, transformed into a map key (a
// parsed PIN, a trimmed and lowercased tag), is withheld like a value;
// and a reveal names whole words, so revealing `count` keeps the count and
// withholds the account number.
#[test]
fn state_keyed_by_typed_text_is_withheld_and_a_reveal_names_whole_words() {
    let mut app = Application::new(Login::default(), Window::new("Login", Size::new(320, 200)));
    app.start_recording(RecordingPolicy::default().reveal("count"));
    let find = |app: &Application, key: &str| app.components().find_node(None, key).unwrap();
    let (pin, tag, account, go) =
        (find(&app, "pin"), find(&app, "tag"), find(&app, "account"), find(&app, "go"));
    app.dispatch(Event::TextChanged { target: pin, value: "0731".into() });
    app.dispatch(Event::TextChanged { target: tag, value: " Zqtag ".into() });
    app.dispatch(Event::TextChanged { target: account, value: "0055501234".into() });
    app.dispatch(Event::Click { target: go });
    let recording = app.stop_recording().unwrap();
    let text = serde_json::to_string(&recording.final_state).unwrap();
    for secret in ["731", "zqtag", "55501234", "account", "tags"] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
    assert!(text.contains(r#""count":1"#), "the revealed count stays: {text}");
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
    assert!(recorded.contains(r#""error":"[redacted]""#), "that it failed stays: {recorded}");
}

/// What the guarded HTTP service, following redirects, tapes when a server
/// redirects to `location`.
fn taped_redirect(location: &str, tape: &HttpTape) -> (Result<HttpResponse, ServiceError>, String) {
    let inner = Arc::new(Answer(302, vec![("Location".into(), location.to_owned())]));
    let scoped = Services::default().with_http(inner).scoped(
        rustnative_core::grant::GrantSet::none()
            .with(rustnative_core::grant::Grant::Origins(vec!["https://auth.example".into()])),
    );
    let http = RecordingHttp::new(Arc::new(Through(scoped.http().unwrap())), tape.clone());
    let outcome =
        futures_lite_block_on(http.execute(HttpRequest::get("https://auth.example/authorize")));
    (outcome, serde_json::to_string(&tape.take()).unwrap())
}

// U37 fix round 4 (re-review 3 N1b): an error's text is free text, so the
// tape keeps that a request failed, not why, unless told to keep the text;
// a redirect to an app's own scheme (RFC 8252) names its token in a
// fragment no URL pattern finds. A replay still fails the request.
#[test]
fn the_http_tape_keeps_no_error_text_unless_told() {
    for location in [
        format!("com.example.app:/oauth2redirect#access_token={MARKER}"),
        format!("myapp:cb#access_token={MARKER}"),
        format!("myapp:cb#{MARKER}"),
    ] {
        let (outcome, recorded) = taped_redirect(&location, &HttpTape::new());
        assert!(outcome.is_err(), "{location}: the redirect is not followed");
        assert!(!recorded.contains(MARKER), "{recorded}");
        assert!(recorded.contains(r#""error":"[redacted]""#), "{recorded}");
        let exchanges: Vec<rustnative_core::inspect::RecordedHttp> =
            serde_json::from_str(&recorded).unwrap();
        assert!(exchanges[0].response().is_err(), "a replay fails the request too");
    }
    let (_, recorded) = taped_redirect("myapp:cb", &HttpTape::new().with_error_text());
    assert!(recorded.contains("is not followed"), "kept when told: {recorded}");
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
    assert!(recorded.contains(r#"["Location","[redacted]"]"#), "{recorded}");
    assert!(recorded.contains("text/plain"), "a header with no URL stays: {recorded}");
}

/// Every URL form a header value can take, with `secret` in each
/// component in turn.
fn urls_with(secret: &str) -> Vec<String> {
    let s = secret;
    vec![
        // Each component of an absolute URL.
        format!("{s}://host/p"),
        format!("https://{s}@host/p"),
        format!("https://user:{s}@host/p"),
        format!("https://{s}.example/p"),
        format!("https://host/{s}"),
        format!("https://host/p?{s}=1"),
        format!("https://host/p?code={s}"),
        format!("https://host/p#{s}"),
        // Relative and scheme-relative references.
        format!("?code={s}"),
        format!("/cb#access_token={s}"),
        format!("/cb/{s}"),
        format!("//user:{s}@host/cb"),
        format!("//{s}/cb"),
        // A private-use scheme (RFC 8252), one slash.
        format!("com.example.app:/oauth2redirect#access_token={s}"),
        format!("com.example.app:/cb?code={s}"),
        // Percent-encoded and backslashed delimiters.
        format!("/cb%3Fcode%3D{s}"),
        format!("https:\\\\host\\cb?c={s}"),
        // Several URLs in one Link, and Refresh's form.
        format!(
            "<https://a.example/1>; rel=\"prev\", <https://b.example/2?after={s}>; rel=\"next\""
        ),
        format!("0; url=/next#{s}"),
    ]
}

// U37 fix round 3 (N1): a secret anywhere in a URL, in any header, in any
// form, never reaches the tape; plain values of headers that name no URL
// still do, for a replay.
#[test]
fn no_url_component_of_any_header_reaches_the_tape() {
    let names =
        ["Location", "Content-Location", "Link", "Refresh", "X-Callback", "Content-Type", "ETag"];
    let mut headers = Vec::new();
    for url in urls_with(MARKER) {
        for name in names {
            headers.push((name.to_owned(), url.clone()));
        }
    }
    headers.push(("Content-Type".into(), "application/json; charset=utf-8".into()));
    headers.push(("ETag".into(), "\"v-17\"".into()));
    headers.push(("Content-Length".into(), "42".into()));
    let tape = HttpTape::new();
    let http = RecordingHttp::new(Arc::new(Answer(200, headers)), tape.clone());
    drop(futures_lite_block_on(http.execute(HttpRequest::get("https://api.example/x"))));
    let recorded = serde_json::to_string(&tape.take()).unwrap();
    assert!(!recorded.contains(MARKER), "{recorded}");
    for kept in ["application/json; charset=utf-8", "\\\"v-17\\\"", r#"["Content-Length","42"]"#] {
        assert!(recorded.contains(kept), "{kept} stays: {recorded}");
    }
}

/// A list that keys each row component by the title typed for it.
#[derive(Default)]
struct Titled {
    title: String,
    rows: Vec<String>,
}

struct Row;

impl Component for Row {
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
        Node::label("row", "row")
    }
    fn update(&mut self, _: Event) {}
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "done": false }))
    }
}

impl Component for Titled {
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
        Node::column("list", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::TextChanged { target, value } if target.is_key("title") => self.title = value,
            Event::Click { .. } => self.rows.push(std::mem::take(&mut self.title)),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let mut children =
            vec![Node::text_input("title", self.title.clone()), Node::button("add", "+")];
        children.extend(self.rows.iter().map(|title| context.child::<Row>(title.clone())));
        Node::column("list", children)
    }
}

// U37 fix round 4 (re-review 3 N5): a component keyed by typed text names
// it in its key path; a segment the policy does not reveal is withheld
// from the final state's keys, and a replay is compared on what was kept.
#[test]
fn a_component_keyed_by_typed_text_is_withheld_from_the_final_state() {
    let mut app = Application::new(Titled::default(), Window::new("List", Size::new(320, 200)));
    app.start_recording(RecordingPolicy::default());
    let title = app.components().find_node(None, "title").unwrap();
    let add = app.components().find_node(None, "add").unwrap();
    app.dispatch(Event::TextChanged { target: title, value: MARKER.into() });
    app.dispatch(Event::Click { target: add });
    let recording = app.stop_recording().unwrap();
    let live = app.components().relative_states();
    assert!(
        live.keys().any(|path| path.contains(MARKER)),
        "the row is keyed by the title: {live:?}"
    );
    let text = serde_json::to_string(&recording.final_state).unwrap();
    assert!(!text.contains(MARKER), "{text}");
    assert_eq!(recording.kept_state(live), recording.final_state, "compared on what was kept");
}

/// A screen whose child panics, quoting what was typed, when clicked.
#[derive(Default)]
struct Quoting;

struct Fragile;

impl Component for Fragile {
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
        Node::button("boom", "Boom")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            panic!("could not parse {MARKER}");
        }
    }
}

impl Component for Quoting {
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
        Node::column("screen", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let fragile = context.boundary::<Fragile>(
            "fragile",
            (),
            rustnative_core::SupervisionPolicy::Isolate,
            |_| Node::label("failed", "failed"),
        );
        Node::column("screen", [fragile])
    }
}

// U37 fix round 4: a panic's message is free text, so the trace keeps
// that a boundary contained a failure, not its message.
#[test]
fn the_trace_keeps_no_panic_message() {
    use rustnative_core::inspect::{NoBackend, Request};
    let mut app = Application::new(Quoting, Window::new("Q", Size::new(320, 200)));
    drop(app.inspect(&Request::Hello, &NoBackend));
    let boom = app.components().find_node(None, "boom").unwrap();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    app.dispatch(Event::Click { target: boom });
    std::panic::set_hook(hook);
    let reply =
        serde_json::to_value(app.inspect(&Request::Trace { since: 0 }, &NoBackend)).unwrap();
    let text = reply.to_string();
    assert!(text.contains("failure"), "the failure is traced: {text}");
    assert!(!text.contains(MARKER), "{text}");
}

/// A sign-in form whose password field is masked, and named as an app might,
/// with an editor for a code, which draws its own text.
struct SignIn {
    password: String,
}

impl Component for SignIn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { password: MARKER.to_owned() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "form",
            [
                Node::text_input("secret", self.password.clone()).masked(true),
                Node::column("code", []).masked(true),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

// L6-F28
#[test]
fn a_recording_told_to_reveal_a_masked_field_still_withholds_it() {
    for (key, kept) in [("secret", "TextChanged"), ("code", "TextInput")] {
        let secret = NodeId::from_key(key);
        let mut app = Application::new(SignIn::new(()), Window::new("Form", Size::new(320, 200)));
        app.start_recording(RecordingPolicy::default().reveal(key));
        if key == "secret" {
            app.dispatch(Event::TextChanged { target: secret, value: MARKER.into() });
        }
        app.dispatch(Event::TextInput { target: Some(secret), text: MARKER.into() });
        for character in MARKER.chars() {
            app.dispatch(Event::KeyDown {
                target: Some(secret),
                key: KeyCode::Character(character),
                modifiers: KeyModifiers::default(),
            });
        }
        let recording = serde_json::to_string(&app.stop_recording().unwrap()).unwrap();
        assert!(!recording.contains(MARKER), "{recording}");
        assert!(!typed(&recording).contains(MARKER), "key by key: {recording}");
        assert!(recording.contains(kept), "that it happened is kept: {recording}");
    }
}

/// The dead acute accent, as GTK reports it: a key without a name here.
const DEAD_ACUTE: KeyCode = KeyCode::Unknown(0xfe51);

/// What a recording by `policy` keeps of `keys` pressed at `target`.
fn keys_recorded(policy: RecordingPolicy, target: &str, keys: &[KeyCode]) -> Vec<String> {
    chords_recorded(policy, target, keys, KeyModifiers::default())
}

/// [`keys_recorded`] with `modifiers` held.
fn chords_recorded(
    policy: RecordingPolicy,
    target: &str,
    keys: &[KeyCode],
    modifiers: KeyModifiers,
) -> Vec<String> {
    let target = Some(NodeId::from_key(target));
    let pressed = keys.iter().flat_map(|&key| {
        [Event::KeyDown { target, key, modifiers }, Event::KeyUp { target, key, modifiers }]
    });
    recorded(policy, pressed)
}

/// What a recording by `policy` keeps of `events`.
fn recorded(policy: RecordingPolicy, events: impl IntoIterator<Item = Event>) -> Vec<String> {
    struct Page;
    impl Component for Page {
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
            let secret = Node::text_input("secret", "").masked(true);
            let fields = [
                secret,
                Node::text_input("note", ""),
                Node::button("go", "Go"),
                Node::select("size", ["S", "M"], Some(1)),
                Node::multiline_text("story", ""),
                Node::spinner("age", 1, 0, 9),
            ];
            Node::column("page", fields)
        }
        fn update(&mut self, _event: Event) {}
    }
    let mut app = Application::new(Page, Window::new("Page", Size::new(320, 200)));
    app.start_recording(policy);
    for event in events {
        app.dispatch(event);
    }
    let recorded = app.stop_recording().unwrap().inputs;
    recorded.iter().map(|input| serde_json::to_string(&input.event).unwrap()).collect()
}

// L3-F41: where the spaces and the accents of a password are was recorded.
#[test]
fn a_field_shows_no_space_or_dead_key_it_was_not_told_to_reveal() {
    let keys = [KeyCode::Character('Z'), KeyCode::Space, DEAD_ACUTE, KeyCode::Unknown(16)];
    let (ctrl, alt_gr) = (
        KeyModifiers { ctrl: true, ..KeyModifiers::default() },
        KeyModifiers { ctrl: true, alt: true, ..KeyModifiers::default() },
    );
    for target in ["secret", "note", "story"] {
        let policy = || RecordingPolicy::default().reveal("secret");
        // The text that changes beside them says that something was typed.
        for held in [KeyModifiers::default(), alt_gr] {
            let recorded = chords_recorded(policy(), target, &keys, held);
            assert!(recorded.is_empty(), "{target}: {recorded:?}");
        }
        // A shortcut changes no text: a replay must stop there.
        let recorded = chords_recorded(policy(), target, &keys[..1], ctrl);
        assert_eq!(recorded.len(), 2, "{target}: {recorded:?}");
        for event in &recorded {
            assert!(event.contains("withheld") && !event.contains('Z'), "{target}: {event}");
        }
    }
    // A container may take raw text itself, and a number tells of no text.
    for target in ["page", "age"] {
        let recorded = keys_recorded(RecordingPolicy::default(), target, &keys);
        assert_eq!(recorded.len(), 4, "a letter and a space, down and up: {recorded:?}");
        for event in &recorded {
            for shows in ["Z", "Space", "Unknown", "65105", "16"] {
                assert!(!event.contains(shows), "{target}: {event}");
            }
        }
        for (pair, name) in recorded.chunks(2).zip(["a letter", "a space"]) {
            assert!(pair.iter().all(|event| event.contains("withheld")), "{name}: {pair:?}");
        }
    }
    // What types nothing is kept, and so is what a revealed field was typed.
    let edits = [KeyCode::Enter, KeyCode::Backspace, KeyCode::ArrowLeft, KeyCode::Function(5)];
    let recorded = keys_recorded(RecordingPolicy::default(), "secret", &edits);
    assert!(recorded.iter().all(|event| event.contains(r#""event":"key_"#)), "{recorded:?}");
    let recorded = keys_recorded(RecordingPolicy::default().reveal("note"), "note", &keys);
    assert!(recorded.iter().all(|event| event.contains(r#""event":"key_"#)), "{recorded:?}");
    // The space bar presses a button: a replay needs it.
    for pressed in ["go", "size"] {
        let recorded = keys_recorded(RecordingPolicy::default(), pressed, &[KeyCode::Space]);
        assert!(recorded.iter().all(|event| event.contains("Space")), "{recorded:?}");
    }
}

// L3-F41: an accent takes a key more than a letter, by a name of its own on Windows.
#[test]
fn a_recording_does_not_say_which_letter_of_a_field_has_an_accent() {
    for field in ["secret", "note"] {
        let (target, modifiers) = (NodeId::from_key(field), KeyModifiers::default());
        let press = |key| {
            let target = Some(target);
            [Event::KeyDown { target, key, modifiers }, Event::KeyUp { target, key, modifiers }]
        };
        let typed = |text: &str| Event::TextChanged { target, value: text.to_owned() };
        let plain = [
            &press(KeyCode::Character('a'))[..],
            &[typed("a")],
            &press(KeyCode::Character('E')),
            &[typed("aE")],
        ]
        .concat();
        // Shift, and the accent.
        let accented = [
            &press(KeyCode::Character('a'))[..],
            &[typed("a")],
            &press(KeyCode::Unknown(16)),
            &press(DEAD_ACUTE),
            // As Windows names it.
            &press(KeyCode::Character('´')),
            &press(KeyCode::Character('E')),
            &[typed("aÉ")],
        ]
        .concat();
        let plain = recorded(RecordingPolicy::default(), plain);
        assert_eq!(recorded(RecordingPolicy::default(), accented), plain, "{field}");
        assert_eq!(plain.len(), 2, "how many letters stays visible: {plain:?}");
    }
}

// L3-F41: a native field's composing is its own; what draws its own text hears it.
#[test]
fn a_recording_does_not_say_which_letter_was_composed() {
    let target = Some(NodeId::from_key("page"));
    let focused = Event::FocusGained { target: NodeId::from_key("page") };
    let compose = |composition| Event::Composition { target, composition };
    let accent = Composition::Updated { text: "´".to_owned(), cursor: 1 };
    let composed = [
        focused.clone(),
        compose(Composition::Started),
        compose(accent),
        compose(Composition::Committed { text: "é".to_owned() }),
    ];
    let typed = [focused, Event::TextInput { target, text: "e".to_owned() }];
    let typed = recorded(RecordingPolicy::default(), typed);
    assert_eq!(recorded(RecordingPolicy::default(), composed.clone()), typed);
    assert_eq!(typed.len(), 2, "the focus and that something was typed: {typed:?}");
    // Revealed, it is noted: a replay passes over it to the text.
    let shown = recorded(RecordingPolicy::default().reveal("page"), composed);
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(shown[4].contains('é'), "{shown:?}");
}

// L6-F28
#[test]
fn a_masked_field_tells_nobody_its_text() {
    let info =
        rustnative_core::AccessibilityInfo::new(rustnative_core::AccessibilityRole::TextInput)
            .text_value(MARKER);
    let field = Node::text_input("secret", MARKER).masked(true);
    assert!(!format!("{field:?}").contains(MARKER), "{field:?}");
    let field = field.with_accessibility(info);
    assert!(!format!("{field:?}").contains(MARKER), "as its accessible value: {field:?}");
    let wire = rustnative_core::wire::WireNode::from_node(&field);
    assert!(!format!("{wire:?}").contains(MARKER), "{wire:?}");
    let snapshot = rustnative_core::TreeSnapshot::from_node(&field).unwrap();
    let node = snapshot.get(NodeId::from_key("secret")).unwrap();
    assert_eq!(node.text.as_deref(), Some(MARKER), "the native field holds it");
    assert_eq!(node.shown_text().unwrap().chars().count(), MARKER.chars().count());
    assert!(!node.shown_text().unwrap().contains('z'));
    assert!(!format!("{node:?}").contains(MARKER), "{node:?}");
    assert_eq!(node.accessibility.value(), None, "nor the value the application described");
    let tree = rustnative_core::AccessibilityTree::from_snapshot(&snapshot);
    assert_eq!(tree.name_of(node.id), None, "a password is not its field's name");
    // Nor does a node that draws its own text, in whichever order it is said.
    let info = || {
        rustnative_core::AccessibilityInfo::new(rustnative_core::AccessibilityRole::TextInput)
            .text_value(MARKER)
    };
    for editor in [
        Node::column("code", []).masked(true).with_accessibility(info()),
        Node::column("code", []).with_accessibility(info()).masked(true),
        Node::row("code", []).with_accessibility(info()).masked(true),
        Node::native_surface("code", LayoutStyle::new()).with_accessibility(info()).masked(true),
        Node::canvas("code", DrawList::new(), LayoutStyle::new())
            .with_accessibility(info())
            .masked(true),
    ] {
        assert!(editor.is_masked());
        assert_eq!(editor.accessibility().value(), None, "{editor:?}");
        assert!(!editor.masked(false).is_masked());
    }
    assert!(!Node::label("code", "x").masked(true).is_masked());
}

// L6-F28
#[test]
fn a_masked_field_stays_masked_over_a_wire() {
    use rustnative_core::wire::WireNode;
    let field = Node::text_input("secret", "zq").masked(true);
    let sent = serde_json::to_string(&WireNode::from_node(&field)).unwrap();
    assert!(sent.contains(r#""kind":"text_input","value":"zq","masked":true"#), "{sent}");
    let read: WireNode = serde_json::from_str(&sent).unwrap();
    assert!(read.into_node().is_masked(), "{sent}");
    let editor = Node::column("code", [Node::row("line", [])]).masked(true);
    let sent = serde_json::to_string(&WireNode::from_node(&editor)).unwrap();
    assert_eq!(sent.matches("secret").count(), 1, "{sent}");
    let read: WireNode = serde_json::from_str(&sent).unwrap();
    assert_eq!(read.into_node(), editor);
    let plain = serde_json::to_string(&WireNode::from_node(&Node::text_input("a", ""))).unwrap();
    assert!(
        !plain.contains("masked") && !plain.contains("secret"),
        "an older peer reads a plain field as before: {plain}"
    );
}
