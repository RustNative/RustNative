//! Pages served by the application (`PLAN.md` Web milestone H): a handler
//! returns a `Page`, rendered with the request's nonce and token; a
//! streamed page's fallback reaches the socket before its data exists; the
//! runtime and client modules are served, immutable; a call from another
//! build is answered `409`.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use rustnative_core::{Component, ComponentContext, Event, ImageData, Node};
use rustnative_server::app::turns_nobody_away;
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::auth::token::TokenSigner;
use rustnative_server::auth::{Authentication, Policy, Principal};
use rustnative_server::config::Secret;
use rustnative_server::{
    AppService, IntoResponse, Path, RequestContext, ServerApp, ServerError, get,
};
use rustnative_web::wasm::{WasmProps, WasmSubtree};
use rustnative_web::{Head, Page, Strategy, pending, request, runtime};

/// Shows what its request has, by the way it is asked for.
struct Reads(&'static str);

impl Component for Reads {
    type Props = &'static str;
    type Message = ();
    fn new(what: &'static str) -> Self {
        Self(what)
    }
    fn props(&self) -> &&'static str {
        &self.0
    }
    fn set_props(&mut self, what: &'static str) {
        self.0 = what;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let request = request(context).unwrap();
        let read = match self.0 {
            "path" => Some(request.path.clone()),
            "language" => request.header("Accept-Language").map(str::to_owned),
            "header" => request.header("x-forwarded-user").map(str::to_owned),
            "headers" => request.headers.iter().map(|(_, value)| value.clone()).next_back(),
            "owner" => Some(request.owner.to_string()),
            "nobody" => panic!("a component that does not render"),
            _ => None,
        };
        Node::label("read", read.unwrap_or_default())
    }
}

/// Whether the answer to `GET path` of somebody a proxy signed in says that
/// the browser may keep it.
async fn kept(service: &AppService, path: &str) -> bool {
    let request = http::Request::get(path)
        .header("accept-language", "en")
        .header("x-forwarded-user", "ada")
        .body(Bytes::new())
        .unwrap();
    let response = service.handle(request, None).await;
    assert_eq!(response.status(), 200, "{path}");
    response.headers().get("x-rn-offline").is_some_and(|value| value == "keep")
}

// L7-F7: the handler read nothing personal, but a component of the page did,
// and the next person offline at that browser was shown the first one's page.
#[tokio::test]
async fn a_page_whose_render_read_who_asks_is_not_kept_for_offline_use() {
    let mut app = app();
    for (what, whole, streamed) in [
        ("nothing", "/nothing", "/nothing-streamed"),
        ("path", "/path", "/path-streamed"),
        ("language", "/language", "/language-streamed"),
        ("header", "/header", "/header-streamed"),
        ("headers", "/headers", "/headers-streamed"),
        ("owner", "/owner", "/owner-streamed"),
    ] {
        let page = move || Page::new::<Reads>(head(), what);
        app = app.route(whole, get(move || async move { page() }).public()).route(
            streamed,
            get(move || async move { page().strategy(Strategy::Streamed) }).public(),
        );
    }
    let service = app.into_service();
    for (what, keeps) in [
        ("nothing", true),
        ("path", true),
        ("language", true),
        ("header", false),
        ("headers", false),
        ("owner", false),
    ] {
        assert_eq!(kept(&service, &format!("/{what}")).await, keeps, "{what}");
        assert_eq!(kept(&service, &format!("/{what}-streamed")).await, keeps, "{what}, streamed");
    }
    assert!(kept(&service, "/whole").await, "it waits for data, and reads nothing personal");
    assert!(!kept(&service, "/stream").await, "its head goes before the rest is known");
}

struct AdaAlone;

impl Policy<String> for AdaAlone {
    const NAME: &'static str = "ada";
    fn allows(principal: &String, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(principal == "ada")
    }
}

/// An application whose proxy says who is signed in, beside the framework's
/// sessions.
fn signed_in() -> ServerApp {
    let signer = TokenSigner::new(Secret::new([9; 32]));
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().tokens(signer).middleware())
        .before(turns_nobody_away(Arc::new(|request: &mut RequestContext| {
            if let Some(name) = request.header("x-forwarded-user").map(str::to_owned) {
                request.insert(Principal(name));
            }
            Ok(())
        })))
}

// L7-F7: a page only some may open was kept in the browser when its handler
// read nothing personal, and the next person there was shown it offline.
#[tokio::test]
async fn a_page_behind_a_guard_is_kept_only_where_its_route_says_so() {
    let page = || async { Page::new::<Reads>(head(), "nothing") };
    let streamed = || async { Page::new::<Reads>(head(), "nothing").strategy(Strategy::Streamed) };
    let personal = || async { Page::new::<Reads>(head(), "header") };
    let upgrade = || -> rustnative_server::upgrade::GuardedUpgrade {
        Arc::new(|_, _| Err(ServerError::not_found()))
    };
    let service = signed_in()
        .route("/open", get(page).public())
        .route("/open-live", get(page).public().upgrade("table", upgrade()))
        .route("/signed-in", get(page).signed_in::<String>())
        .route("/policy", get(page).authorized::<String, AdaAlone>())
        .route("/streamed", get(streamed).authorized::<String, AdaAlone>())
        .route("/live", get(page).signed_in::<String>().upgrade("table", upgrade()))
        .route("/signed-in/kept", get(page).signed_in::<String>().kept_on_device())
        .route("/policy/kept", get(page).authorized::<String, AdaAlone>().kept_on_device())
        .route("/streamed/kept", get(streamed).authorized::<String, AdaAlone>().kept_on_device())
        .route("/personal/kept", get(personal).signed_in::<String>().kept_on_device())
        .into_service();
    for (path, keeps) in [
        ("/open", true),
        ("/open-live", true),
        ("/signed-in", false),
        ("/policy", false),
        ("/streamed", false),
        ("/live", false),
        ("/signed-in/kept", true),
        ("/policy/kept", true),
        ("/streamed/kept", true),
        ("/personal/kept", false),
    ] {
        assert_eq!(kept(&service, path).await, keeps, "{path}");
        let head = http::Request::head(path).header("x-forwarded-user", "ada");
        let head = service.handle(head.body(Bytes::new()).unwrap(), None).await;
        assert_eq!(head.headers().contains_key("x-rn-offline"), keeps, "HEAD {path}");
    }
    let below = signed_in()
        .prefix("/app")
        .route("/policy", get(page).authorized::<String, AdaAlone>())
        .route("/policy/kept", get(page).authorized::<String, AdaAlone>().kept_on_device())
        .into_service();
    assert!(!kept(&below, "/app/policy").await);
    assert!(kept(&below, "/app/policy/kept").await);
}

// L7-F7: middleware may be the guard. Nobody can tell from outside, so what
// asked who is there counts as one, unless it says that it is none.
#[tokio::test]
async fn a_page_behind_middleware_that_asks_who_is_there_is_kept_only_where_its_route_says_so() {
    let guard = |asks: fn(&RequestContext) -> bool| -> rustnative_server::app::Before {
        Arc::new(
            move |request: &mut RequestContext| {
                if asks(request) { Ok(()) } else { Err(ServerError::forbidden()) }
            },
        )
    };
    let guarded = |guard| {
        let page = || async { Page::new::<Reads>(head(), "nothing") };
        signed_in()
            .before(guard)
            .route("/page", get(page).public())
            .route("/page/kept", get(page).public().kept_on_device())
            .into_service()
    };
    let asks_who: [fn(&RequestContext) -> bool; 3] = [
        |request| request.value::<Principal<String>>().is_some_and(|who| who.0 == "ada"),
        |request| request.header("x-forwarded-user") == Some("ada"),
        |request| request.client_address().is_none(),
    ];
    for asks in asks_who {
        let service = guarded(guard(asks));
        assert!(!kept(&service, "/page").await);
        assert!(kept(&service, "/page/kept").await);
        let service = guarded(turns_nobody_away(guard(asks)));
        assert!(kept(&service, "/page").await, "it says that it is no guard");
    }
    // Which is not true: it is found out once it turns somebody away.
    let service = guarded(turns_nobody_away(guard(asks_who[1])));
    let bob = http::Request::get("/page").header("x-forwarded-user", "bob");
    let refused = service.handle(bob.body(Bytes::new()).unwrap(), None).await;
    assert_eq!(refused.status(), 403);
    assert!(refused.headers().get("x-rn-offline").is_none());
    assert!(!kept(&service, "/page").await, "it is a guard");
    assert!(kept(&service, "/page/kept").await);
    // A bearer token nobody issued is refused, and the page is no less public.
    let service = signed_in()
        .route("/page", get(|| async { Page::new::<Reads>(head(), "nothing") }).public())
        .into_service();
    let forged = http::Request::get("/page").header("authorization", "Bearer none");
    service.handle(forged.body(Bytes::new()).unwrap(), None).await;
    assert!(kept(&service, "/page").await);
    let service = guarded(guard(|request| request.path().starts_with("/page")));
    assert!(kept(&service, "/page").await, "it asked nothing about the person");
}

async fn signs_in_and_panics(session: Session) -> &'static str {
    session.sign_in(&"bob");
    panic!("on purpose")
}

// L7-F7: the service worker learns from it that the person before has gone.
#[tokio::test]
async fn a_refusal_and_a_sign_in_name_who_is_there_and_no_other_answer_does() {
    let page = || async { Page::new::<Reads>(head(), "nothing") };
    let stops_at = |path: &'static str| -> rustnative_server::app::Before {
        Arc::new(
            move |request: &mut RequestContext| {
                if request.path() == path { Err(ServerError::forbidden()) } else { Ok(()) }
            },
        )
    };
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    let service = ServerApp::new()
        .before(stops_at("/too-early"))
        .before(before)
        .after(after)
        .before(stops_at("/middleware"))
        .route("/whole", get(page).public())
        .route("/gate", get(page).signed_in::<String>())
        .route("/middleware", get(page).public())
        .route("/too-early", get(page).public())
        .route("/handler", get(|| async { Err::<&str, _>(ServerError::unauthorized()) }).public())
        .route(
            "/shared",
            get(|| async {
                let mut response = ServerError::forbidden().into_response();
                response.extensions_mut().clear();
                let shared = http::HeaderValue::from_static("max-age=60");
                response.headers_mut().insert("cache-control", shared);
                response
            })
            .public(),
        )
        .route("/anothers", get(|| async { Err::<&str, _>(ServerError::forbidden()) }).public())
        .route(
            "/sign-in",
            get(|session: Session| async move {
                session.sign_in(&"ada");
                "in"
            })
            .public(),
        )
        .route("/text", get(|| async { "text" }).public())
        .route(
            "/fails",
            get(|session: Session| async move {
                session.sign_in(&"bob");
                Err::<&str, _>(ServerError::internal("on purpose"))
            })
            .public(),
        )
        .route("/panics", get(signs_in_and_panics).public())
        .route(
            "/theme",
            get(|session: Session| async move {
                session.set("theme", &"dark");
                "kept"
            })
            .public(),
        )
        .route("/missing", get(|| async { Err::<&str, _>(ServerError::not_found()) }).public())
        .into_service();
    let asked = async |path: &str| {
        let request = http::Request::get(path).body(Bytes::new()).unwrap();
        let headers = service.handle(request, None).await.headers().clone();
        let text = |name| {
            headers.get(name).map(|value: &http::HeaderValue| value.to_str().unwrap().to_owned())
        };
        (text("cache-control"), text("x-rn-owner"))
    };
    let nobody = asked("/whole").await;
    assert!(nobody.1.is_some());
    for path in ["/gate", "/middleware", "/handler"] {
        assert_eq!(asked(path).await, nobody, "{path}");
    }
    // Nobody had read the session yet.
    assert_eq!(asked("/too-early").await, (nobody.0.clone(), None));
    assert_eq!(asked("/shared").await, (Some("max-age=60".into()), None), "as its handler says");
    assert_eq!(asked("/missing").await, (None, None));

    // Somebody who is there and may not have this one stays who they are.
    let ask = |path: &str, cookie: &str| {
        let request = http::Request::get(path).header("cookie", cookie).body(Bytes::new());
        service.handle(request.unwrap(), None)
    };
    // Each time anew: a session ends once another takes its place.
    let sign_in = async || {
        let signed = ask("/sign-in", "").await;
        let cookies = signed.headers().get_all("set-cookie").iter();
        let cookies = cookies.map(|it| it.to_str().unwrap().split(';').next().unwrap());
        let cookies = cookies.collect::<Vec<_>>().join("; ");
        (signed, cookies)
    };
    let (signed, session) = sign_in().await;
    let ada = ask("/whole", &session).await.headers()["x-rn-owner"].clone();
    assert_ne!(Some(ada.to_str().unwrap()), nobody.1.as_deref());
    let refused = ask("/anothers", &session).await;
    assert_eq!((refused.status().as_u16(), &refused.headers()["x-rn-owner"]), (403, &ada));

    // The answer to it is text, and says who came; another text says nothing,
    // also where it sets the session's cookie again, as `/sign-in` does for the
    // same person.
    assert_eq!(signed.headers()["cache-control"], "no-store");
    assert_eq!(signed.headers()["x-rn-owner"], ada);
    for (path, sets) in [("/text", false), ("/theme", true), ("/sign-in", true)] {
        let text = ask(path, &session).await;
        assert_eq!(text.headers().contains_key("set-cookie"), sets, "{path}");
        assert!(!text.headers().contains_key("cache-control"), "{path}");
        assert!(!text.headers().contains_key("x-rn-owner"), "{path}");
    }

    // It fails after somebody else signed in, whose cookie goes out all the same.
    let failed = ask("/fails", &sign_in().await.1).await;
    assert_eq!(failed.status(), 500);
    assert!(failed.headers().contains_key("set-cookie"));
    let of_failed = failed.headers()["x-rn-owner"].to_str().unwrap();
    assert!(of_failed != ada && Some(of_failed) != nobody.1.as_deref(), "it names Bob");
    // A panic takes back what its handler did.
    let panicked = ask("/panics", &sign_in().await.1).await;
    assert_eq!(panicked.status(), 500);
    assert!(!panicked.headers().contains_key("set-cookie"));
    assert!(!panicked.headers().contains_key("x-rn-owner"));
}

// It was a `200` whose body ended at once: its head went before the render.
#[tokio::test]
async fn a_streamed_page_whose_first_part_does_not_render_is_an_error() {
    let page = || async { Page::new::<Reads>(head(), "nobody").strategy(Strategy::Streamed) };
    let service = app().route("/breaks", get(page).public()).into_service();
    let request = http::Request::get("/breaks").body(Bytes::new()).unwrap();
    assert_eq!(service.handle(request, None).await.status(), 500);
}

struct Slow {
    notes: Option<Vec<String>>,
}

impl Component for Slow {
    type Props = ();
    type Message = Vec<String>;
    fn new((): ()) -> Self {
        Self { notes: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, notes: Vec<String>) {
        self.notes = Some(notes);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Vec<String>>) -> Node {
        if self.notes.is_none() && context.task_scope().task_count() == 0 {
            // Data that takes a while: a database, another service.
            context.spawn(async move {
                tokio::time::sleep(Duration::from_millis(600)).await;
                vec!["first".to_owned(), "second".to_owned()]
            });
        }
        let list = self.notes.as_ref().map(|notes| {
            Node::column(
                "list",
                notes
                    .iter()
                    .enumerate()
                    .map(|(i, note)| Node::label(format!("n{i}"), note.clone())),
            )
        });
        Node::column(
            "page",
            [
                Node::label("title", "Notes"),
                pending(context, "notes", list, || Node::label("loading", "Loading…")),
            ],
        )
    }
}

fn head() -> Head {
    Head::new("Notes", "Your notes, on every device you use them on.")
}

async fn streamed() -> Page {
    Page::new::<Slow>(head(), ()).strategy(Strategy::Streamed)
}

async fn whole() -> Page {
    Page::new::<Slow>(head(), ())
}

fn app() -> ServerApp {
    ServerApp::new()
        .route("/stream", get(streamed).public())
        .route("/whole", get(whole).public())
        .version("build-2")
        .explain_pages()
}

/// Serves `app` on a runtime of its own; the address.
fn serve(app: ServerApp) -> std::net::SocketAddr {
    serve_service(app.into_service())
}

fn serve_service(service: rustnative_server::AppService) -> std::net::SocketAddr {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || runtime.block_on(service.serve(listener, std::future::pending())));
    address
}

#[test]
fn a_streamed_pages_fallback_reaches_the_socket_before_its_data_exists() {
    let address = serve(app());
    let mut stream = TcpStream::connect(address).unwrap();
    let started = Instant::now();
    stream
        .write_all(b"GET /stream HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut received = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut fallback_at = None;
    let mut data_at = None;
    loop {
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        received.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&received);
        if fallback_at.is_none() && text.contains("Loading…") {
            fallback_at = Some(started.elapsed());
        }
        if data_at.is_none() && text.contains(">second<") {
            data_at = Some(started.elapsed());
        }
    }
    let text = String::from_utf8_lossy(&received);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("transfer-encoding: chunked"), "{text}");
    let fallback_at = fallback_at.expect("the fallback");
    let data_at = data_at.expect("the data");
    assert!(fallback_at < Duration::from_millis(500), "the shell came at once: {fallback_at:?}");
    assert!(data_at >= Duration::from_millis(550), "the data came when it existed: {data_at:?}");
    // The policy's nonce is the one the page's scripts carry.
    let nonce = text.split("'nonce-").nth(1).unwrap().split('\'').next().unwrap().to_owned();
    assert!(
        text.contains(&format!("<script nonce=\"{nonce}\">rnFill(\"notes\")</script>")),
        "{text}"
    );
}

#[tokio::test]
async fn a_whole_page_is_rendered_with_its_data_and_is_never_cached() {
    let service = app().into_service();
    let response =
        service.handle(http::Request::get("/whole").body(Bytes::new()).unwrap(), None).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "text/html; charset=utf-8");
    let html = String::from_utf8(response.body().to_vec()).unwrap();
    assert!(html.contains(">second</span>") && !html.contains("Loading"), "{html}");
    let policy = response.headers()["content-security-policy"].to_str().unwrap();
    assert!(!policy.contains("wasm-unsafe-eval"), "no WebAssembly subtree, no WebAssembly");
}

#[tokio::test]
async fn every_page_carries_the_strict_nonce_policy() {
    // U26 / task 5.1: the policy that keeps an injected script or handler
    // from running, on every rendered page.
    let service = app().into_service();
    for path in ["/whole", "/stream"] {
        let response =
            service.handle(http::Request::get(path).body(Bytes::new()).unwrap(), None).await;
        let policy = response.headers()["content-security-policy"].to_str().unwrap().to_owned();
        let html = String::from_utf8(response.body().to_vec()).unwrap();
        let script = policy.split(';').find(|part| part.trim().starts_with("script-src")).unwrap();
        let nonce =
            script.split("'nonce-").nth(1).and_then(|rest| rest.split('\'').next()).unwrap();
        // A streamed body arrives through the stream, not `body()`.
        assert!(
            !nonce.is_empty()
                && (path == "/stream" || html.contains(&format!("nonce=\"{nonce}\""))),
            "{path}: {policy}"
        );
        for weak in ["'unsafe-inline'", "'unsafe-eval'", "'unsafe-hashes'", " *", "data:"] {
            assert!(!script.contains(weak), "{path}: {policy}");
        }
        for part in ["object-src 'none'", "base-uri 'none'"] {
            assert!(policy.contains(part), "{path}: {policy}");
        }
    }
}

#[tokio::test]
async fn the_runtime_is_served_immutable() {
    let service = app().into_service();
    for (url, text) in [
        (runtime::runtime_url("/_rn/"), runtime::RUNTIME_JS),
        (runtime::runtime_live_url("/_rn/"), runtime::RUNTIME_LIVE_JS),
        (runtime::runtime_wasm_url("/_rn/"), runtime::RUNTIME_WASM_JS),
        (runtime::runtime_inspect_url("/_rn/"), runtime::RUNTIME_INSPECT_JS),
    ] {
        let request = http::Request::get(url.as_str()).body(Bytes::new()).unwrap();
        let response = service.handle(request, None).await;
        assert_eq!(response.status(), 200, "{url}");
        assert_eq!(response.headers()["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(response.headers()["cache-control"], "public, max-age=31536000, immutable");
        assert_eq!(response.body(), text);
    }
    let missing = service
        .handle(http::Request::get("/_rn/m/nothing.x.js").body(Bytes::new()).unwrap(), None)
        .await;
    assert_eq!(missing.status(), 404);
}

/// A page whose subtree runs in a WebAssembly module.
struct Drawn;

impl Component for Drawn {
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
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = WasmProps::new("app", "slow", ());
        context.child_with_props::<WasmSubtree<Slow>, _>("slow", props, WasmSubtree::new)
    }
}

// The module's address was its name alone: a page kept from one deploy ran the
// module of another.
#[tokio::test]
async fn a_page_runs_the_module_it_was_rendered_for_or_none() {
    let build = |bytes: &'static [u8]| {
        let page = || async { Page::new::<Drawn>(head(), ()) };
        ServerApp::new().route("/", get(page).public()).wasm_module("app", bytes).into_service()
    };
    let (before, after) = (build(b"before"), build(b"after"));
    let ask = async |service: &AppService, url: &str| {
        service.handle(http::Request::get(url).body(Bytes::new()).unwrap(), None).await
    };
    for (service, other, bytes) in [(&before, &after, "before"), (&after, &before, "after")] {
        let page = ask(service, "/").await;
        let page = std::str::from_utf8(page.body()).unwrap();
        let url = page.split('"').find(|part| part.starts_with("/_rn/w/app.")).unwrap();
        let module = ask(service, url).await;
        assert_eq!(module.body(), bytes, "{url}");
        assert_eq!(module.headers()["content-type"], "application/wasm");
        assert_eq!(module.headers()["cache-control"], "public, max-age=31536000, immutable");
        assert_eq!(ask(other, url).await.status(), 404, "{url}");
    }
}

#[tokio::test]
async fn a_call_from_another_build_is_told_to_reload() {
    let service = app().into_service();
    let request = http::Request::post("/_fn/anything")
        .header("x-rn-fn-version", "build-1")
        .body(Bytes::new())
        .unwrap();
    let response = service.handle(request, None).await;
    assert_eq!(response.status(), 409);
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body, serde_json::json!({ "error": "version", "version": "build-2" }));
}

#[tokio::test]
async fn explain_says_which_parts_are_static() {
    let service = app().into_service();
    let response = service
        .handle(http::Request::get("/whole?_rn_explain").body(Bytes::new()).unwrap(), None)
        .await;
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body["boundaries"][0], serde_json::json!({ "boundary": "notes", "static": false }));
}

#[tokio::test]
async fn the_permissions_policy_opens_only_declared_capabilities() {
    let closed = app().into_service();
    let response =
        closed.handle(http::Request::get("/whole").body(Bytes::new()).unwrap(), None).await;
    let policy = response.headers()["permissions-policy"].to_str().unwrap().to_owned();
    for feature in [
        "camera=()",
        "geolocation=()",
        "bluetooth=()",
        "accelerometer=()",
        "clipboard-read=()",
        "usb=()",
    ] {
        assert!(policy.contains(feature), "{feature} in {policy}");
    }
    let open = app()
        .capabilities(&[
            rustnative_core::Capability::Location,
            rustnative_core::Capability::Sensors,
        ])
        .into_service();
    let response =
        open.handle(http::Request::get("/whole").body(Bytes::new()).unwrap(), None).await;
    let policy = response.headers()["permissions-policy"].to_str().unwrap().to_owned();
    for feature in
        ["geolocation=(self)", "accelerometer=(self)", "gyroscope=(self)", "camera=()", "usb=()"]
    {
        assert!(policy.contains(feature), "{feature} in {policy}");
    }
}

#[tokio::test]
async fn an_offline_application_is_configured_from_rustnative_toml() {
    let text = "[web.pwa]\nname = \"Notes\"\nshort_name = \"N\"\ntheme_color = \"#112233\"\n";
    let pwa = rustnative_server::web::pwa_config(text).unwrap().expect("the table");
    assert_eq!(
        (pwa.name.as_str(), pwa.theme_color.as_str(), pwa.start_url.as_str()),
        ("Notes", "#112233", "/")
    );
    assert_eq!(rustnative_server::web::pwa_config("port = 1").unwrap(), None);

    let service = app().pwa(pwa).into_service();
    let get = |path: &str| {
        let (service, request) = (service.clone(), http::Request::get(path));
        async move { service.handle(request.body(Bytes::new()).unwrap(), None).await }
    };
    let manifest = get("/manifest.webmanifest").await;
    assert_eq!(manifest.headers()["content-type"], "application/manifest+json");
    let worker = get("/_rn/sw.js").await;
    assert_eq!(worker.headers()["service-worker-allowed"], "/");
    let worker = std::str::from_utf8(worker.body()).unwrap();
    assert!(worker.contains("const VERSION = \"build-2\";"));
    // All parts of the runtime are there without a connection.
    let parts = [
        runtime::runtime_url,
        runtime::runtime_live_url,
        runtime::runtime_wasm_url,
        runtime::runtime_inspect_url,
    ];
    for url in parts.map(|part| part("/_rn/")) {
        assert!(worker.contains(&format!("\"{url}\"")), "{url}");
    }
    let page = String::from_utf8(get("/whole").await.body().to_vec()).unwrap();
    assert!(page.contains("<link rel=\"manifest\" href=\"/manifest.webmanifest\">"), "{page}");
    assert!(page.contains("\"sw\":\"/_rn/sw.js\""), "every page registers the worker: {page}");
    let manifest = get("/manifest.webmanifest").await;
    let manifest: serde_json::Value = serde_json::from_slice(manifest.body()).unwrap();
    for icon in manifest["icons"].as_array().unwrap() {
        let icon = get(icon["src"].as_str().unwrap()).await;
        assert_eq!(icon.headers()["content-type"], "image/png");
        assert!(icon.headers()["cache-control"].to_str().unwrap().ends_with("immutable"));
    }
}

/// A greeting whose props the handler computed from the visitor's cookie.
struct Greeting {
    name: String,
}

impl Component for Greeting {
    type Props = String;
    type Message = ();
    fn new(name: String) -> Self {
        Self { name }
    }
    fn props(&self) -> &String {
        &self.name
    }
    fn set_props(&mut self, name: String) {
        self.name = name;
    }
    fn view(&self) -> Node {
        Node::label("greeting", format!("Hello {}", self.name))
    }
    fn update(&mut self, _: Event) {}
}

/// A photograph, of `.0`'s bytes.
struct Photo(u8);

impl Component for Photo {
    type Props = u8;
    type Message = ();
    fn new(fill: u8) -> Self {
        Self(fill)
    }
    fn props(&self) -> &u8 {
        &self.0
    }
    fn set_props(&mut self, fill: u8) {
        self.0 = fill;
    }
    fn view(&self) -> Node {
        Node::column("page", [Node::image("photo", photo(self.0))])
    }
    fn update(&mut self, _: Event) {}
}

fn photo(fill: u8) -> ImageData {
    ImageData::rgba(100, 100, vec![fill; 100 * 100 * 4], false).unwrap()
}

async fn logo() -> Page {
    Page::new::<Photo>(head(), 0).partial()
}

async fn picture(Path(id): Path<u8>) -> Page {
    Page::new::<Photo>(head(), id)
}

async fn cover(Path(id): Path<u8>) -> Page {
    Page::new::<Photo>(head(), id).partial()
}

/// The status of `GET path`, and the address of the image its page shows.
fn shown(address: std::net::SocketAddr, path: &str) -> (String, String) {
    let html = fetch(address, path, "x=1");
    let status = html.split(' ').nth(1).unwrap().to_owned();
    let image = html.split_once("<img").and_then(|(_, rest)| rest.split_once("src=\""));
    let image = image.map(|(_, rest)| rest.split('"').next().unwrap().to_owned());
    (status, image.unwrap_or_default())
}

// L7-F13
#[test]
fn a_prerendered_shells_images_are_there_as_long_as_it_is() {
    let address = gallery();
    let (_, image) = shown(address, "/logo");
    assert!(image.starts_with("/_rn/img/"), "{image}");
    for id in 1..20 {
        shown(address, &format!("/pictures/{id}"));
    }
    // The shell is not rendered again, and nobody asked for its image.
    assert_eq!(shown(address, "/logo").1, image);
    assert_eq!(shown(address, &image).0, "200");
    // Shells whose images pass the bound are dropped, not their images only.
    for id in 1..20 {
        shown(address, &format!("/covers/{id}"));
        let (_, image) = shown(address, "/logo");
        assert_eq!(shown(address, &image).0, "200", "after {id} covers");
    }
}

/// A server that keeps three and a half photographs.
fn gallery() -> std::net::SocketAddr {
    let each: usize =
        rustnative_web::image::variants(&photo(1)).iter().map(|variant| variant.webp.len()).sum();
    serve(
        ServerApp::new()
            .image_bytes(each * 3 + each / 2)
            .route("/logo", get(logo).public())
            .route("/pictures/:id", get(picture).public())
            .route("/covers/:id", get(cover).public())
            .route("/album", get(album).public())
            .route("/numbered", get(numbered).public()),
    )
}

// L7-F13: a browser asks for a page's images after it has the page, when the
// page's shell may be gone.
#[test]
fn a_shell_sent_again_keeps_its_images_from_being_the_oldest() {
    let address = gallery();
    let (_, image) = shown(address, "/logo");
    shown(address, "/covers/20");
    shown(address, "/covers/21");
    // From its shell, whose image is the store's oldest until now.
    assert_eq!(shown(address, "/logo").1, image);
    // A fourth shell takes the others' place, and another page needs room.
    shown(address, "/covers/22");
    shown(address, "/pictures/1");
    assert_eq!(shown(address, &image).0, "200", "the page was sent a moment ago");
}

/// A page that says how many times it was rendered.
struct Numbered;

impl Component for Numbered {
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
        static RENDERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let render = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Node::label("numbered", format!("render {render}."))
    }
    fn update(&mut self, _: Event) {}
}

async fn numbered() -> Page {
    Page::new::<Numbered>(head(), ()).partial()
}

/// Where the first render of [`Held`] says that it began, and what it waits
/// for then.
type Gate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
static GATE: std::sync::Mutex<Option<Gate>> = std::sync::Mutex::new(None);

struct Held;

impl Component for Held {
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
        let gate = GATE.lock().unwrap().take();
        if let Some((began, goes_on)) = gate {
            began.send(()).unwrap();
            goes_on.recv().unwrap();
        }
        Node::label("held", "Held")
    }
    fn update(&mut self, _: Event) {}
}

async fn held() -> Page {
    Page::new::<Held>(head(), ()).partial()
}

/// The whole streamed page `method path` answers, read through the service as
/// a listener does.
async fn read_page(
    mut service: rustnative_server::AppService,
    method: http::Method,
    path: &'static str,
) -> String {
    let request = http::Request::builder().method(method).uri(path);
    let request = request.body(http_body_util::Full::new(Bytes::new())).unwrap();
    let response = tower_service::Service::call(&mut service, request).await.unwrap();
    let body = http_body_util::BodyExt::collect(response.into_body()).await.unwrap();
    String::from_utf8(body.to_bytes().to_vec()).unwrap()
}

// L9-F38: it was stored after the new version had dropped the old one's, and
// answered everybody from then on.
#[tokio::test]
async fn a_shell_that_a_new_version_overtook_is_not_kept() {
    let service = ServerApp::new().version("old").route("/held", get(held).public()).into_service();
    let (began, begins) = std::sync::mpsc::channel();
    let (go_on, goes_on) = std::sync::mpsc::channel();
    *GATE.lock().unwrap() = Some((began, goes_on));
    let first = tokio::spawn(read_page(service.clone(), http::Method::GET, "/held"));
    tokio::task::spawn_blocking(move || begins.recv()).await.unwrap().unwrap();
    service.set_version("new");
    go_on.send(()).unwrap();
    assert!(first.await.unwrap().contains("data-rn-build=\"old\""), "it began in the old one");
    let second = read_page(service.clone(), http::Method::GET, "/held").await;
    assert!(second.contains("data-rn-build=\"new\""), "{second}");
}

/// More photographs than the server keeps.
struct Album;

impl Component for Album {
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
            "album",
            (0..5)
                .map(|id| Node::image(format!("photo-{id}"), photo(100 + id)))
                .collect::<Vec<_>>(),
        )
    }
    fn update(&mut self, _: Event) {}
}

async fn album() -> Page {
    Page::new::<Album>(head(), ()).partial()
}

// L7-F13
#[test]
fn a_page_with_more_images_than_the_server_keeps_drops_no_other_shell() {
    let address = gallery();
    let render = || render_of(address, "/numbered");
    let first = render();
    assert_eq!(render(), first, "its shell is kept");
    for _ in 0..3 {
        assert_eq!(shown(address, "/album").0, "200");
        assert_eq!(render(), first, "and still is");
    }
}

// L7-F9, plan item L7.12
#[test]
fn a_page_says_its_servers_version_or_its_runtime() {
    let build = |app: ServerApp| {
        let html = fetch(serve(app.route("/logo", get(logo).public())), "/logo", "x=1");
        let (_, rest) = html.split_once("data-rn-build=\"").unwrap();
        rest.split_once('"').unwrap().0.to_owned()
    };
    assert_eq!(build(ServerApp::new()), rustnative_web::runtime::hash());
    assert_eq!(build(ServerApp::new().version("v7")), "v7");
}

struct Visitor(String);

impl rustnative_server::FromRequest for Visitor {
    fn from_request(
        request: &rustnative_server::RequestContext,
    ) -> Result<Self, rustnative_server::ServerError> {
        Ok(Self(request.cookie("name").unwrap_or("stranger").to_owned()))
    }
}

async fn greeting(Visitor(name): Visitor) -> Page {
    Page::new::<Greeting>(head(), name).partial()
}

async fn hello(Visitor(name): Visitor) -> Page {
    Page::new::<Greeting>(head(), name)
}

async fn note() -> Page {
    Page::new::<Greeting>(head(), "reader".to_owned()).partial()
}

/// The whole streamed body of `GET path` with `cookie`.
fn fetch(address: std::net::SocketAddr, path: &str, cookie: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut received = Vec::new();
    stream.read_to_end(&mut received).unwrap();
    String::from_utf8_lossy(&received).into_owned()
}

async fn written() -> Page {
    Page::new::<Greeting>(head(), "writer".to_owned()).partial()
}

// L9-F38: the two pages of one path shared a shell: whoever came second got
// the other's.
#[tokio::test]
async fn a_shell_answers_only_the_method_it_was_rendered_for() {
    let service = ServerApp::new()
        .route("/note", get(note).post(written).csrf_exempt().public())
        .into_service();
    for _ in 0..2 {
        for (method, name) in [(http::Method::GET, "reader"), (http::Method::POST, "writer")] {
            let page = read_page(service.clone(), method.clone(), "/note").await;
            assert!(page.contains(&format!("Hello {name}")), "{method}: {page}");
        }
    }
}

// L9-F38: a partially prerendered page whose props came from the visitor
// never shares its shell, and the shells of pages that read nothing
// personal are kept per address and bounded.
#[test]
fn a_prerendered_shell_never_carries_one_visitors_props_to_another() {
    let address = serve(
        unlimited()
            .route("/greeting", get(greeting).public())
            .route("/notes/:id", get(note).public()),
    );
    let alice = fetch(address, "/greeting", "name=alice");
    assert!(alice.contains("Hello alice"), "{alice}");
    let bob = fetch(address, "/greeting", "name=bob");
    assert!(bob.contains("Hello bob") && !bob.contains("alice"), "{bob}");
    for id in 0..300 {
        assert!(fetch(address, &format!("/notes/{id}"), "x=1").contains("Hello reader"));
    }
}

// L7-F7: the service worker keeps the pages the server marks, on a device
// other people may use too.
#[test]
fn a_page_that_read_who_is_visiting_does_not_say_it_may_be_kept() {
    let address = serve(
        ServerApp::new()
            .route("/greeting", get(greeting).public())
            .route("/hello", get(hello).public())
            .route("/note", get(note).public())
            .route("/picture/:id", get(picture).public()),
    );
    let kept = |path: &str| {
        let response = fetch(address, path, "name=alice");
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
        (head.to_ascii_lowercase().contains("\r\nx-rn-offline: keep"), body.contains("alice"))
    };
    for path in ["/greeting", "/hello"] {
        assert_eq!(kept(path), (false, true), "{path}: marked, personal");
    }
    for path in ["/note", "/picture/1"] {
        assert_eq!(kept(path), (true, false), "{path}: marked, personal");
    }
}

/// Which render of [`Numbered`] `GET path` shows.
fn render_of(address: std::net::SocketAddr, path: &str) -> String {
    let html = fetch(address, path, "x=1");
    let (_, rest) = html.split_once("render ").unwrap();
    rest.split_once('.').unwrap().0.to_owned()
}

/// Without the rate limit of 120 requests a minute from one address.
fn unlimited() -> ServerApp {
    ServerApp::new().security(rustnative_server::Security {
        rate_limit: None,
        ..rustnative_server::Security::default()
    })
}

// L9-F38: an address is the visitor's to choose, so the shells are bounded.
#[test]
fn no_more_than_256_shells_are_kept() {
    let address = serve(unlimited().route("/numbered/:id", get(numbered).public()));
    let first = render_of(address, "/numbered/0");
    for id in 1..256 {
        render_of(address, &format!("/numbered/{id}"));
    }
    assert_eq!(render_of(address, "/numbered/0"), first, "the 256th leaves the first");
    let last = render_of(address, "/numbered/256");
    assert_ne!(render_of(address, "/numbered/0"), first, "one more takes the place of all");
    assert_eq!(render_of(address, "/numbered/256"), last, "and is kept itself");
}

// L9-F38: a shell names its build's assets.
#[test]
fn a_new_version_renders_its_own_shells() {
    let service = unlimited().route("/numbered", get(numbered).public()).into_service();
    let address = serve_service(service.clone());
    let first = render_of(address, "/numbered");
    assert_eq!(render_of(address, "/numbered"), first, "its shell is kept");
    service.set_version("build-2");
    assert_ne!(render_of(address, "/numbered"), first, "the old build's shell");
}

/// The tasks a page's component started that are not dropped yet.
static TASKS: AtomicUsize = AtomicUsize::new(0);

/// What a task holds; its drop may panic.
struct Task(bool);

impl Drop for Task {
    fn drop(&mut self) {
        TASKS.fetch_sub(1, Ordering::SeqCst);
        assert!(!self.0, "a task's drop failed");
    }
}

/// Starts two tasks that wait for an hour, and then panics if the first is
/// set; the second is whether the tasks' drops panic.
struct Starts((bool, bool));

impl Component for Starts {
    type Props = (bool, bool);
    type Message = ();
    fn new(fails: (bool, bool)) -> Self {
        Self(fails)
    }
    fn props(&self) -> &(bool, bool) {
        &self.0
    }
    fn set_props(&mut self, fails: (bool, bool)) {
        self.0 = fails;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for _ in 0..2 {
            TASKS.fetch_add(1, Ordering::SeqCst);
            let (task, hour) = (Task(self.0.1), context.sleep(Duration::from_secs(3600)));
            context.spawn(async move {
                let _task = task;
                hour.await;
            });
        }
        assert!(!self.0.0, "a component that does not render");
        self.view()
    }
}

/// Each of them left its tasks in the server for good, for whoever asked
/// again. They are dropped while the page's panic unwinds, where a panic of
/// their own that got out would end the server.
#[tokio::test]
async fn a_page_that_panicked_as_it_rendered_leaves_no_task_in_the_server() {
    for (fails, strategy, status) in [
        ((false, false), Strategy::Server, 200),
        ((true, false), Strategy::Server, 500),
        ((true, false), Strategy::Streamed, 500),
        ((false, true), Strategy::Server, 200),
        ((false, true), Strategy::Streamed, 200),
        ((true, true), Strategy::Server, 500),
        ((true, true), Strategy::Streamed, 500),
    ] {
        let page = move || async move {
            Page::new::<Starts>(head(), fails).strategy(strategy).budget(Duration::from_millis(1))
        };
        let service = unlimited().route("/", get(page).public()).into_service();
        for _ in 0..5 {
            let request = http::Request::get("/").body(Bytes::new()).unwrap();
            assert_eq!(service.handle(request, None).await.status(), status, "{strategy:?}");
        }
        // A streamed page is answered before its render has unwound.
        let since = Instant::now();
        while TASKS.load(Ordering::SeqCst) > 0 && since.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(TASKS.load(Ordering::SeqCst), 0, "of 10, {strategy:?}, panicking: {fails:?}");
    }
}
