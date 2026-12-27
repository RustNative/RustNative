//! The server application model (`PLAN.md` Milestone 49): typed handling,
//! the security defaults (`docs/server/security-checklist.md`, one test per
//! line), request scopes, error pages, and mounting.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode};
use rustnative_core::{Component, ComponentContext, Event, KeyCode, Node, Shortcut, keys};
use rustnative_server::{
    AppService, CsrfToken, Form, Html, Json, Path, Query, RequestScope, Security, ServerApp,
    ServerError, State, get, post,
};
use rustnative_web::{Head, Page};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct Counter(Arc<AtomicU32>);

#[derive(Deserialize)]
struct Search {
    q: String,
    page: u32,
}

#[derive(Serialize, Deserialize)]
struct Note {
    title: String,
}

async fn user(Path(id): Path<u32>) -> String {
    format!("user {id}")
}

async fn search(Query(search): Query<Search>) -> String {
    format!("{} page {}", search.q, search.page)
}

async fn create(Json(note): Json<Note>) -> (StatusCode, Json<Note>) {
    (StatusCode::CREATED, Json(note))
}

async fn submit(Form(note): Form<Note>) -> Html {
    Html::trusted("<p>").text(&note.title).and_trusted("</p>")
}

async fn form(token: CsrfToken) -> String {
    token.0
}

async fn count(State(counter): State<Counter>) -> String {
    counter.0.fetch_add(1, Ordering::SeqCst).to_string()
}

async fn fails() -> Result<String, ServerError> {
    Err(ServerError::internal("the database password is hunter2"))
}

async fn background(scope: RequestScope, State(counter): State<Counter>) -> &'static str {
    scope.spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        counter.0.fetch_add(1, Ordering::SeqCst);
    });
    "answered"
}

fn app(counter: &Counter) -> AppService {
    ServerApp::new()
        .state(counter.clone())
        .route("/users/:id", get(user).public())
        .route("/search", get(search).public())
        .route("/notes", post(create).public())
        .route("/submit", get(form).post(submit).public())
        .route("/count", get(count).public())
        .route("/fails", get(fails).public())
        .route("/background", get(background).public())
        .route("/hook", post(create).csrf_exempt().public())
        .into_service()
}

fn request(method: &str, uri: &str) -> http::request::Builder {
    Request::builder().method(method).uri(uri)
}

async fn send(service: &AppService, request: Request<Bytes>) -> http::Response<Bytes> {
    service.handle(request, None).await
}

fn text(response: &http::Response<Bytes>) -> String {
    String::from_utf8(response.body().to_vec()).unwrap()
}

fn counter() -> Counter {
    Counter(Arc::new(AtomicU32::new(0)))
}

#[tokio::test]
async fn handlers_receive_typed_values() {
    let service = app(&counter());
    let response = send(&service, request("GET", "/users/42").body(Bytes::new()).unwrap()).await;
    assert_eq!(text(&response), "user 42");
    let response =
        send(&service, request("GET", "/search?q=rust+native&page=2").body(Bytes::new()).unwrap())
            .await;
    assert_eq!(text(&response), "rust native page 2");
    let response = send(&service, request("GET", "/users/ada").body(Bytes::new()).unwrap()).await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a bad parameter never reaches the handler"
    );
    let response = send(&service, request("GET", "/count").body(Bytes::new()).unwrap()).await;
    assert_eq!(text(&response), "0");
}

#[tokio::test]
async fn unknown_paths_and_methods_are_refused() {
    let service = app(&counter());
    let response = send(&service, request("GET", "/nowhere").body(Bytes::new()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(&service, request("DELETE", "/users/1").body(Bytes::new()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()["allow"], "GET");
    let response = send(&service, request("HEAD", "/users/1").body(Bytes::new()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.body().is_empty(), "HEAD has no body");
}

#[tokio::test]
async fn unsafe_requests_need_the_forgery_token() {
    let service = app(&counter());
    let body = r#"{"title":"hi"}"#;
    let json =
        |method: &str, uri: &str| request(method, uri).header("content-type", "application/json");
    let response = send(&service, json("POST", "/notes").body(Bytes::from(body)).unwrap()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "no token, no write");

    // A page hands out the token and its cookie.
    let page = send(&service, request("GET", "/submit").body(Bytes::new()).unwrap()).await;
    let token = text(&page);
    let cookie = page.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.starts_with(&format!("__Host-csrf={token}")), "{cookie}");
    assert!(cookie.contains("Secure") && cookie.contains("SameSite=Strict"));

    let with_header = json("POST", "/notes")
        .header("cookie", format!("__Host-csrf={token}"))
        .header("x-csrf-token", &token)
        .body(Bytes::from(body))
        .unwrap();
    assert_eq!(send(&service, with_header).await.status(), StatusCode::CREATED);

    let form = format!("title=%3Cb%3Ehi%3C%2Fb%3E&_csrf={token}");
    let with_field = request("POST", "/submit")
        .header("cookie", format!("__Host-csrf={token}"))
        .body(Bytes::from(form))
        .unwrap();
    let response = send(&service, with_field).await;
    assert_eq!(text(&response), "<p>&lt;b&gt;hi&lt;/b&gt;</p>", "output is escaped");

    let wrong = json("POST", "/notes")
        .header("cookie", format!("__Host-csrf={token}"))
        .header("x-csrf-token", "forged")
        .body(Bytes::from(body))
        .unwrap();
    assert_eq!(send(&service, wrong).await.status(), StatusCode::FORBIDDEN);

    let bearer = json("POST", "/notes")
        .header("authorization", "Bearer abc")
        .body(Bytes::from(body))
        .unwrap();
    assert_eq!(send(&service, bearer).await.status(), StatusCode::CREATED, "no ambient credential");
    let hook = json("POST", "/hook").body(Bytes::from(body)).unwrap();
    assert_eq!(send(&service, hook).await.status(), StatusCode::CREATED, "declared exempt");
    // A page on another origin can post `text/plain` with no preflight; an
    // exempt JSON route still refuses it.
    let simple = request("POST", "/hook")
        .header("content-type", "text/plain;charset=UTF-8")
        .body(Bytes::from(body))
        .unwrap();
    assert_eq!(send(&service, simple).await.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

/// How a write to `/notes` with these headers is answered.
async fn noted(headers: &[(&str, &[u8])]) -> StatusCode {
    let request = request("POST", "/notes").header("content-type", "application/json");
    let request = headers.iter().fold(request, |request, (name, value)| {
        request.header(*name, http::HeaderValue::from_bytes(value).unwrap())
    });
    let request = request.body(Bytes::from_static(br#"{"title":"hi"}"#)).unwrap();
    send(&app(&counter()), request).await.status()
}

// P2 of the 2026-10-12 review: a bearer header alone skipped the check. A
// page elsewhere can add one to a request that carries the cookies.
#[tokio::test]
async fn a_bearer_header_beside_any_cookie_is_checked_for_forgery() {
    let bearer: (&str, &[u8]) = ("authorization", b"Bearer abc");
    for cookie in
        ["__Host-session=s", "__Host-csrf=t", "__Host-csrf=t; __Host-session=s", "a=b", ""]
    {
        for name in ["cookie", "Cookie", "COOKIE"] {
            let status = noted(&[bearer, (name, cookie.as_bytes())]).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {cookie:?}");
        }
    }
    // Each cookie has a line of its own in HTTP/2, and a line can hold bytes
    // that are no text: the session is read from the others.
    let odd: (&str, &[u8]) = ("cookie", b"a=\xc3\xa9");
    let session: (&str, &[u8]) = ("cookie", b"__Host-session=s");
    for cookies in [vec![odd], vec![odd, session], vec![session, odd]] {
        let headers: Vec<_> = std::iter::once(bearer).chain(cookies).collect();
        assert_eq!(noted(&headers).await, StatusCode::FORBIDDEN, "{headers:?}");
    }
    let both: (&str, &[u8]) = ("cookie", b"__Host-csrf=t; __Host-session=s");
    let answers: [(&[u8], StatusCode); 2] =
        [(b"other", StatusCode::FORBIDDEN), (b"t", StatusCode::CREATED)];
    for (token, answer) in answers {
        assert_eq!(noted(&[bearer, both, ("x-csrf-token", token)]).await, answer, "{token:?}");
    }

    // Only a bearer token is no ambient credential: a browser adds the
    // others by itself. One spelled otherwise signs nobody in either.
    assert_eq!(noted(&[("AUTHORIZATION", b"Bearer abc")]).await, StatusCode::CREATED);
    for other in
        ["Basic YWRhOnA=", "Digest a", "Negotiate a", "bearer abc", "Bearer", "Bearerabc", ""]
    {
        let status = noted(&[("authorization", other.as_bytes())]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{other:?}");
    }
}

// A cookie that is no text, which any script of the page may set, dropped its
// whole line: over HTTP/1.1 every cookie, so the person was signed out and
// could write nothing.
#[tokio::test]
async fn a_cookie_is_read_beside_any_other_and_only_under_its_own_name() {
    let token: (&str, &[u8]) = ("x-csrf-token", b"t");
    let read: [&[&[u8]]; 7] = [
        &[b"__Host-csrf=t"],
        &[b"a=b;\t__Host-csrf=t ;c"],
        &[b"a=\xc3\xa9; __Host-csrf=t"],
        &[b"__Host-csrf=t; a=\xff"],
        &[b"a=\xff", b"__Host-csrf=t"],
        &[b"a=b", b"c=d; __Host-csrf=t"],
        &[b"", b"__Host-csrf=t"],
    ];
    // A browser holds only the exact name to its `__Host-` prefix, so a site
    // beside this one can set each of these.
    let another: [&[&[u8]]; 5] = [
        &[b"\xc2\xa0__Host-csrf=t"],
        &[b"\xe2\x80\x80__Host-csrf=t"],
        &[b"\xc2\x85__Host-csrf=t"],
        &[b"__Host-csrf\xc2\xa0=t"],
        &[b"\xff__Host-csrf=t"],
    ];
    for (lines, answer) in read
        .iter()
        .map(|lines| (lines, StatusCode::CREATED))
        .chain(another.iter().map(|lines| (lines, StatusCode::FORBIDDEN)))
    {
        let headers: Vec<_> =
            std::iter::once(token).chain(lines.iter().map(|line| ("cookie", *line))).collect();
        assert_eq!(noted(&headers).await, answer, "{lines:?}");
    }
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let service = app(&counter());
    let first = send(&service, request("GET", "/users/1").body(Bytes::new()).unwrap()).await;
    let second = send(&service, request("GET", "/users/1").body(Bytes::new()).unwrap()).await;
    let csp = first.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains("'nonce-"), "{csp}");
    assert_ne!(csp, second.headers()["content-security-policy"], "a fresh nonce per response");
    assert_eq!(first.headers()["x-content-type-options"], "nosniff");
    assert_eq!(first.headers()["x-frame-options"], "DENY");
    assert!(first.headers().contains_key("strict-transport-security"));
    assert!(first.headers().contains_key("referrer-policy"));
    assert!(first.headers().contains_key("permissions-policy"));
    assert!(!first.headers().contains_key("cross-origin-opener-policy"), "opt-in");
}

#[tokio::test]
async fn clients_are_rate_limited_and_bodies_bounded() {
    let service = ServerApp::new()
        .security(Security {
            rate_limit: Some((3, Duration::from_secs(60))),
            body_limit: 16,
            ..Security::default()
        })
        .route("/users/:id", get(user).public())
        .route("/hook", post(create).csrf_exempt().public())
        .into_service();
    let client = Some("10.0.0.1:5000".parse().unwrap());
    for _ in 0..3 {
        let response =
            service.handle(request("GET", "/users/1").body(Bytes::new()).unwrap(), client).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let limited =
        service.handle(request("GET", "/users/1").body(Bytes::new()).unwrap(), client).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.headers().contains_key("retry-after"));
    let other = Some("10.0.0.2:5000".parse().unwrap());
    let large = request("POST", "/hook").body(Bytes::from(vec![b'x'; 17])).unwrap();
    assert_eq!(service.handle(large, other).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn work_does_not_outlive_its_request() {
    let counter = counter();
    let service = app(&counter);
    let response = send(&service, request("GET", "/background").body(Bytes::new()).unwrap()).await;
    assert_eq!(text(&response), "answered");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(counter.0.load(Ordering::SeqCst), 0, "the scope was cancelled with the response");
}

#[tokio::test]
async fn error_pages_follow_accept_and_hide_internals() {
    let service = app(&counter());
    let html = send(&service, request("GET", "/fails").body(Bytes::new()).unwrap()).await;
    assert_eq!(html.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(text(&html).starts_with("<!doctype html>"));
    assert!(!text(&html).contains("hunter2"), "the detail is logged, not shown");
    let json = send(
        &service,
        request("GET", "/fails").header("accept", "application/json").body(Bytes::new()).unwrap(),
    )
    .await;
    assert_eq!(text(&json), r#"{"error":"Something went wrong"}"#);
}

#[tokio::test]
async fn health_metrics_and_the_report() {
    let ready = Arc::new(AtomicU32::new(0));
    let flag = Arc::clone(&ready);
    let app = ServerApp::new()
        .route("/users/:id", get(user).public())
        .serve_operations_publicly()
        .readiness("database", move || flag.load(Ordering::SeqCst) == 1);
    assert!(app.report().iter().any(|line| line.starts_with("rate limit: 120 per 60s")));
    let service = app.into_service();
    let get = |uri: &'static str| request("GET", uri).body(Bytes::new()).unwrap();
    assert_eq!(send(&service, get("/healthz")).await.status(), StatusCode::OK);
    let not_ready = send(&service, get("/readyz")).await;
    assert_eq!(not_ready.status(), StatusCode::SERVICE_UNAVAILABLE);
    // L9-F41: which check fails is for the log, not for anyone who asks.
    assert!(!text(&not_ready).contains("database"), "{}", text(&not_ready));
    ready.store(1, Ordering::SeqCst);
    assert_eq!(send(&service, get("/readyz")).await.status(), StatusCode::OK);
    let _ = send(&service, get("/users/1")).await;
    assert!(text(&send(&service, get("/metrics")).await).contains("http_requests_total"));
}

/// Mounted inside an existing hyper service, sharing its listener: the
/// host answers its own paths and hands `/app/*` to the application.
#[tokio::test]
async fn it_mounts_inside_an_existing_service() {
    use http_body_util::{BodyExt, Full};
    use tower_service::Service;

    let mounted =
        ServerApp::new().prefix("/app").route("/users/:id", get(user).public()).into_service();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mounted = mounted.clone();
            tokio::spawn(async move {
                let host =
                    hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
                        let mut mounted = mounted.clone();
                        async move {
                            if request.uri().path().starts_with("/app/") {
                                mounted.call(request).await
                            } else {
                                Ok(http::Response::new(rustnative_server::Body::from("host")))
                            }
                        }
                    });
                let io = hyper_util::rt::TokioIo::new(stream);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a connection the test client drops early ends only itself"
                )]
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, host).await;
            });
        }
    });

    let fetch = |path: &'static str| async move {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        let request =
            Request::get(path).header("host", "localhost").body(Full::new(Bytes::new())).unwrap();
        let response = sender.send_request(request).await.unwrap();
        String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec())
            .unwrap()
    };
    assert_eq!(fetch("/app/users/7").await, "user 7");
    assert_eq!(fetch("/elsewhere").await, "host");
}

// L7-F11: a form of 10^5 fields, under the body limit, is refused for their
// number, before they are grouped. That nothing past the limit is looked at is
// counted in rustnative-web (`a_form_with_too_many_fields_is_refused_in_linear_time`).
#[tokio::test]
async fn a_form_with_too_many_fields_is_refused_at_once() {
    let service = app(&counter());
    let token = "t".repeat(32);
    let form = (0..100_000).map(|index| format!("f{index}=x")).collect::<Vec<_>>().join("&");
    assert!(form.len() < 1024 * 1024, "under the default body limit");
    let response = send(
        &service,
        request("POST", "/submit")
            .header("cookie", format!("__Host-csrf={token}"))
            .header("x-csrf-token", &token)
            .body(Bytes::from(form))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(text(&response).contains("more than 1000 fields"), "{}", text(&response));
}

// L9-F54: addresses rotated within one IPv6 /64 share one bucket.
#[tokio::test]
async fn an_ipv6_client_is_limited_by_its_64() {
    let service = ServerApp::new()
        .security(Security {
            rate_limit: Some((3, Duration::from_secs(3600))),
            ..Security::default()
        })
        .route("/users/:id", get(user).public())
        .into_service();
    let mut statuses = Vec::new();
    for host in 1..=5 {
        let client = Some(format!("[2001:db8:1:2::{host}]:5000").parse().unwrap());
        let response =
            service.handle(request("GET", "/users/1").body(Bytes::new()).unwrap(), client).await;
        statuses.push(response.status().as_u16());
    }
    assert_eq!(statuses, [200, 200, 200, 429, 429]);
    let neighbour = Some("[2001:db8:1:3::1]:5000".parse().unwrap());
    let response =
        service.handle(request("GET", "/users/1").body(Bytes::new()).unwrap(), neighbour).await;
    assert_eq!(response.status(), StatusCode::OK, "another /64 is another client");
}

/// The visitor's name, from a cookie, the way an application's own
/// extractor reads it.
struct Visitor(String);

impl rustnative_server::FromRequest for Visitor {
    fn from_request(request: &rustnative_server::RequestContext) -> Result<Self, ServerError> {
        Ok(Self(request.cookie("name").unwrap_or("stranger").to_owned()))
    }
}

async fn hello(Visitor(name): Visitor) -> String {
    format!("hello {name}")
}

async fn hello_headers(headers: http::HeaderMap) -> String {
    let cookie = headers.get("cookie").and_then(|value| value.to_str().ok()).unwrap_or_default();
    format!("hello {cookie}")
}

async fn hello_body(name: Bytes) -> String {
    String::from_utf8_lossy(&name).into_owned()
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

async fn hello_form(Form(named): Form<Named>) -> String {
    named.name
}

/// Greets who says it in JSON, and anyone else as a stranger.
async fn hello_json(named: Option<Json<Named>>) -> String {
    named.map_or_else(|| "stranger".to_owned(), |Json(named)| named.name)
}

async fn notes() -> &'static str {
    "the notes"
}

// L9-F9: a cached public route whose handler read the visitor's cookie
// answers each visitor with their own page; one that read nothing personal
// is still served from the cache.
#[tokio::test]
async fn a_cached_route_never_replays_a_personalised_answer() {
    let ttl = Duration::from_secs(60);
    let service = ServerApp::new()
        .route("/hello", get(hello).public().cached(&["hello"], ttl))
        .route("/headers", get(hello_headers).public().cached(&["hello"], ttl))
        .route("/body", get(hello_body).public().cached(&["hello"], ttl))
        .route("/form", get(hello_form).public().cached(&["hello"], ttl))
        .route("/json", get(hello_json).public().cached(&["hello"], ttl))
        .route("/type", get(hello_json).public().cached(&["hello"], ttl))
        .route("/notes", get(notes).public().cached(&["notes"], ttl))
        .into_service();
    for path in ["/hello", "/headers"] {
        for name in ["alice", "bob"] {
            let response = send(
                &service,
                request("GET", path)
                    .header("cookie", format!("name={name}"))
                    .body(Bytes::new())
                    .unwrap(),
            )
            .await;
            assert!(text(&response).contains(name), "{path} for {name}: {}", text(&response));
        }
    }
    // The key does not hold a body either, nor what type it has.
    for name in ["alice", "bob"] {
        for (path, kind, body) in [
            ("/body", "text/plain", name.to_owned()),
            ("/form", "application/x-www-form-urlencoded", format!("name={name}")),
            ("/json", "application/json", format!("{{\"name\":\"{name}\"}}")),
        ] {
            let request = request("GET", path).header("content-type", kind);
            let response = send(&service, request.body(Bytes::from(body)).unwrap()).await;
            assert_eq!(text(&response), name, "{path}");
        }
    }
    for (kind, name) in [("text/plain", "stranger"), ("application/json", "carol")] {
        let request = request("GET", "/type").header("content-type", kind);
        let body = Bytes::from_static(b"{\"name\":\"carol\"}");
        let response = send(&service, request.body(body).unwrap()).await;
        assert_eq!(text(&response), name, "{kind}");
    }

    send(&service, request("GET", "/notes").body(Bytes::new()).unwrap()).await;
    let again = send(&service, request("GET", "/notes").body(Bytes::new()).unwrap()).await;
    assert_eq!(again.headers()["x-cache"], "hit");
}

/// A page with a shortcut in its text.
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
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let search = Shortcut::ctrl(KeyCode::Character('k'));
        Node::label("keys", search.label_for(context.env(&keys::KEY_NAMES)))
    }
}

fn keys_page() -> Page {
    Page::new::<Keys>(Head::new("Keys", "A page with a shortcut."), ())
}

// A page named the keys of the server's machine. A reader's own page names
// the reader's, also on a route marked cached, whose pages are rendered for
// each request; a shell that is kept for others is one for all of them.
#[tokio::test]
async fn a_page_names_its_readers_keys_unless_its_shell_is_kept_for_others() {
    use http_body_util::BodyExt;
    use tower_service::Service;

    let ttl = Duration::from_secs(60);
    let mut service = ServerApp::new()
        .route("/", get(async || keys_page()).public())
        .route("/mine", get(async |_: Visitor| keys_page()).public().cached(&["keys"], ttl))
        .route("/cached", get(async || keys_page()).public().cached(&["keys"], ttl))
        .route("/partial", get(async || keys_page().partial()).public())
        .route("/my-partial", get(async |_: Visitor| keys_page().partial()).public())
        .into_service();
    for (platform, keys) in [("\"macOS\"", ">⌃K<"), ("\"Windows\"", ">Ctrl+K<")] {
        for (path, keys) in [
            ("/", keys),
            ("/mine", keys),
            ("/cached", keys),
            ("/my-partial", keys),
            ("/partial", ">Ctrl+K<"),
        ] {
            let asked = get_request(path, &[("sec-ch-ua-platform", platform)]);
            let asked = asked.map(http_body_util::Full::new);
            let body = service.call(asked).await.unwrap().into_body().collect().await.unwrap();
            let answer = String::from_utf8(body.to_bytes().to_vec()).unwrap();
            assert!(answer.contains(keys), "{path} on {platform}: {answer}");
        }
    }
}

fn get_request(uri: &str, headers: &[(&str, &str)]) -> Request<Bytes> {
    let request = headers
        .iter()
        .fold(request("GET", uri), |request, (name, value)| request.header(*name, *value));
    request.body(Bytes::new()).unwrap()
}

// L9-F41
#[tokio::test]
async fn an_operations_token_closes_the_counters_and_the_schema() {
    use rustnative_server::config::Secret;

    let app = || ServerApp::new().openapi("App", "1.0.0").route("/count", get(user).public());
    // Neither set: not served, in any build. Asked for by name: to anyone.
    for (service, expected) in [
        (app().into_service(), StatusCode::NOT_FOUND),
        (app().serve_operations_publicly().into_service(), StatusCode::OK),
    ] {
        for path in ["/metrics", "/openapi.json"] {
            let answer = send(&service, get_request(path, &[])).await;
            assert_eq!(answer.status(), expected, "{path}");
        }
    }

    let token = "a-token-made-for-this-test";
    let closed = app().operations_token(Secret::new(token.to_owned())).into_service();
    let bearer = format!("Bearer {token}");
    for path in ["/metrics", "/openapi.json"] {
        for wrong in [None, Some("Bearer "), Some("Bearer another"), Some(token)] {
            let headers = wrong.map(|value| ("authorization", value));
            let refused = send(&closed, get_request(path, headers.as_slice())).await;
            assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{path} {wrong:?}");
            // Review L10: a 401 says how to authenticate (RFC 9110, 15.5.2).
            let how = refused.headers().get("www-authenticate");
            assert!(how.is_some_and(|how| how.as_bytes().starts_with(b"Bearer ")), "{how:?}");
        }
        let answered =
            send(&closed, get_request(path, &[("authorization", bearer.as_str())])).await;
        assert_eq!(answered.status(), StatusCode::OK, "{path}");
    }
    let health = send(&closed, get_request("/healthz", &[])).await;
    assert_eq!(health.status(), StatusCode::OK, "the platform's probe has no token");

    let unset = app().operations_token(Secret::new(String::new())).into_service();
    let refused = send(&unset, get_request("/metrics", &[("authorization", "Bearer ")])).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "an empty token admits no one");
}

/// A body that breaks off, as when its client goes away.
struct Broken;

impl http_body::Body for Broken {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        std::task::Poll::Ready(Some(Err(std::io::ErrorKind::ConnectionReset.into())))
    }
}

// L9-F41: a client that left was answered, and counted, as `413`; and what
// is refused before a route is found carried no security headers.
#[tokio::test]
async fn a_broken_body_is_a_bad_request_and_every_refusal_has_the_headers() {
    use tower_service::Service;

    let mut service = app(&counter());
    let broken = service.call(request("POST", "/hook").body(Broken).unwrap()).await.unwrap();
    let large = http_body_util::Full::new(Bytes::from(vec![b'x'; 1024 * 1024 + 1]));
    let large = service.call(request("POST", "/hook").body(large).unwrap()).await.unwrap();
    assert_eq!(broken.status(), StatusCode::BAD_REQUEST);
    assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let not_ready = ServerApp::new().readiness("database", || false).into_service();
    let not_ready = send(&not_ready, get_request("/readyz", &[])).await;
    let metrics = send(&service, get_request("/metrics", &[])).await;
    let missing = send(&service, get_request("/no-such-page", &[])).await;
    for headers in [
        broken.headers(),
        large.headers(),
        not_ready.headers(),
        metrics.headers(),
        missing.headers(),
    ] {
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["x-frame-options"], "DENY");
        assert!(headers.contains_key("content-security-policy"));
    }
}

// L9-F22: `//evil.example` left the site, and a target that is no header
// value was a redirect with no `Location`.
#[test]
fn a_redirect_stays_on_this_site_unless_it_says_external() {
    use rustnative_server::{IntoResponse, Redirect};

    let to = |redirect: Redirect| {
        let response = redirect.into_response();
        let location = response.headers().get("location").map(|at| at.to_str().unwrap().to_owned());
        (response.status(), location)
    };
    let here = |path: &str| (StatusCode::SEE_OTHER, Some(path.to_owned()));
    assert_eq!(to(Redirect::see_other("/notes?page=2#a")), here("/notes?page=2#a"));
    assert_eq!(to(Redirect::see_other("/caf\u{e9}")), here("/caf%C3%A9"));
    // Browsers read `\` as `/`, and skip tabs and line ends.
    assert_eq!(to(Redirect::see_other("/\\evil.example")), here("/%5Cevil.example"));
    assert_eq!(to(Redirect::see_other("/\t/evil.example")), here("/%09/evil.example"));
    assert_eq!(to(Redirect::see_other("/a\r\nx: y")), here("/a%0D%0Ax:%20y"));
    for elsewhere in ["//evil.example", "https://evil.example/", "notes", "", "javascript:alert(1)"]
    {
        for redirect in [Redirect::see_other(elsewhere), Redirect::temporary(elsewhere)] {
            assert_eq!(to(redirect), (StatusCode::INTERNAL_SERVER_ERROR, None), "{elsewhere:?}");
        }
    }
    assert_eq!(to(Redirect::external("https://id.example/a?b")), here("https://id.example/a?b"));
    assert_eq!(to(Redirect::external("javascript:alert(1)")).1, None);
}

// L9-F25: it was spawned, and nothing would ever cancel it.
#[tokio::test]
async fn work_spawned_after_the_request_ended_never_starts() {
    let scope = RequestScope::default();
    let ran = Arc::new(AtomicU32::new(0));
    let work = |ran: &Arc<AtomicU32>| {
        let ran = Arc::clone(ran);
        async move {
            ran.fetch_add(1, Ordering::SeqCst);
        }
    };
    scope.spawn(work(&ran));
    tokio::task::yield_now().await;
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    scope.cancel();
    assert!(scope.is_cancelled());
    scope.spawn(work(&ran));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

// L9-F25: `send` blocked, which panics in async code.
#[tokio::test]
async fn a_handler_streams_chunks_from_async_code() {
    use http_body_util::BodyExt;
    use tower_service::Service;

    async fn count_up() -> rustnative_server::Response {
        let (response, chunks) = rustnative_server::streamed(http::Response::new(Bytes::new()));
        tokio::spawn(async move {
            for number in 0..100 {
                assert!(chunks.send(format!("{number} ")).await);
            }
        });
        response
    }
    let mut service = ServerApp::new().route("/stream", get(count_up).public()).into_service();
    let request = request("GET", "/stream").body(http_body_util::Empty::<Bytes>::new()).unwrap();
    let body = service.call(request).await.unwrap().into_body().collect().await.unwrap();
    let text = String::from_utf8(body.to_bytes().to_vec()).unwrap();
    assert_eq!(text.split_whitespace().count(), 100, "{text}");
}

// L9-F25: an unknown method reached the application as `OPTIONS`.
#[tokio::test]
async fn the_in_process_client_keeps_the_method() {
    use rustnative_core::{HttpRequest, HttpService, Method};
    use rustnative_server::local::InProcess;

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let http = InProcess(
        ServerApp::new()
            .after(Arc::new(move |request: &rustnative_server::RequestContext, _: &mut _| {
                record.lock().unwrap().push(request.method().to_string());
            }))
            .into_service(),
    );
    for verb in ["PURGE", "OPTIONS", "HEAD"] {
        let method = Method::parse(verb).unwrap();
        http.execute(HttpRequest::new(method, "https://example.com/users/1")).await.unwrap();
    }
    assert_eq!(*seen.lock().unwrap(), ["PURGE", "OPTIONS", "HEAD"]);
}
