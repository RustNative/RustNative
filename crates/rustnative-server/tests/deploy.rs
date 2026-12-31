//! Deployment (`PLAN.md` Milestone 50): immutable revisions behind the
//! traffic splitter (preview, staged promotion, rollback), tag-invalidated
//! response caching, and embedded assets.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use rustnative_server::assets::{self, Asset};
use rustnative_server::deploy::{
    DeployError, DeploymentAdapter, LocalAdapter, Revision, TrafficSplitter, container,
};
use rustnative_server::{Json, Security, ServerApp, get};

async fn revision(name: &'static str) -> Revision {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // Behind the splitter every request comes from the proxy's address, so
    // the per-client rate limit belongs at the proxy, not the revision.
    let app = ServerApp::new()
        .security(Security { rate_limit: None, ..Security::default() })
        .route("/", get(move || async move { name }).public());
    tokio::spawn(app.into_service().serve(listener, std::future::pending()));
    Revision { name: name.into(), address }
}

fn client(n: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, n], 5000))
}

const PREVIEW_TOKEN: &str = "this-run-s-preview-token";

async fn served_by(adapter: &LocalAdapter, from: SocketAddr, preview: Option<&str>) -> String {
    let mut request = Request::builder().uri("/");
    if let Some(name) = preview {
        request = request.header("x-revision", name).header("x-preview-token", PREVIEW_TOKEN);
    }
    let response = adapter.splitter().forward(request.body(Bytes::new()).unwrap(), from).await;
    assert!(response.status().is_success(), "{:?}", response.status());
    let body = String::from_utf8(response.body().to_vec()).unwrap();
    assert_eq!(response.headers()["x-served-by"], body.as_str());
    body
}

// A visitor's cookies went to any address in plain text. `::ffff:127.0.0.1` is
// this machine to the system and another one to the rule, so what goes out is
// heard here.
#[tokio::test]
async fn a_revision_on_another_machine_is_refused_unless_plain_http_is_allowed() {
    let local = revision("far").await;
    let port = local.address.port();
    let there: SocketAddr = format!("[::ffff:127.0.0.1]:{port}").parse().unwrap();
    let far = || Revision { name: "far".into(), address: there };
    let adapter = LocalAdapter::default();
    for address in [there, "10.0.0.7:9001".parse().unwrap(), "[fd00::7]:9001".parse().unwrap()] {
        let refused = adapter.deploy(Revision { name: "far".into(), address }).await.unwrap_err();
        assert_eq!(refused, DeployError::PlainText { host: address.ip() });
        let said = refused.to_string();
        assert!(said.contains(&address.ip().to_string()), "{said}");
        assert!(said.contains("allow_plain_http"), "{said}");
    }
    assert_eq!(adapter.status().unwrap().revisions, [], "it is refused before any visitor comes");
    adapter.deploy(local).await.unwrap();
    adapter
        .deploy(Revision { name: "six".into(), address: "[::1]:9".parse().unwrap() })
        .await
        .unwrap();

    let allowed = LocalAdapter::default().allow_plain_http();
    allowed.deploy(far()).await.unwrap();
    // Windows does not reach an IPv4 listener by such an address.
    if cfg!(unix) {
        assert_eq!(served_by(&allowed, client(1), None).await, "far");
    }
}

#[tokio::test]
async fn revisions_are_previewed_promoted_by_percentage_and_rolled_back() {
    let adapter = LocalAdapter::default().with_preview_token(PREVIEW_TOKEN);
    adapter.deploy(revision("r1").await).await.unwrap();
    adapter.deploy(revision("r2").await).await.unwrap();
    let again = adapter.deploy(revision("r1").await).await;
    assert_eq!(again, Err(DeployError::Exists("r1".into())), "revisions are immutable");
    assert_eq!(adapter.promote("r9", 30).await, Err(DeployError::NoRevision("r9".into())));
    assert_eq!(adapter.rollback().await, Err(DeployError::NoPrevious));

    // r2 is a preview: only a request that names it reaches it.
    for n in 0..20 {
        assert_eq!(served_by(&adapter, client(n), None).await, "r1");
    }
    assert_eq!(served_by(&adapter, client(1), Some("r2")).await, "r2");

    // 30% of clients move, and each client stays where it is sent.
    adapter.promote("r2", 30).await.unwrap();
    let mut on_r2 = 0;
    for n in 0..200 {
        let first = served_by(&adapter, client(n), None).await;
        assert_eq!(
            served_by(&adapter, client(n), None).await,
            first,
            "a client keeps its revision"
        );
        on_r2 += usize::from(first == "r2");
    }
    assert!((30..=90).contains(&on_r2), "about 30% of 200 clients: {on_r2}");

    adapter.promote("r2", 100).await.unwrap();
    assert_eq!(served_by(&adapter, client(7), None).await, "r2");
    adapter.rollback().await.unwrap();
    for n in 0..20 {
        assert_eq!(served_by(&adapter, client(n), None).await, "r1", "rolled back");
    }
    assert_eq!(adapter.status().unwrap().weights.get("r1"), Some(&100));
}

// Review of server and sync, 6: promoting the revision that already had the
// most traffic left the rest of the clients to nobody (`503`).
#[tokio::test]
async fn every_client_is_served_at_every_step_of_a_promotion() {
    let adapter = LocalAdapter::default();
    adapter.deploy(revision("r1").await).await.unwrap();
    let refused = adapter.promote("r1", 40).await.unwrap_err();
    assert_eq!(refused, DeployError::NoOther(60));
    assert!(refused.to_string().contains("the remaining 60% of clients"), "{refused}");
    assert_eq!(adapter.status().unwrap().weights.get("r1"), Some(&100), "and nothing was changed");

    adapter.deploy(revision("r2").await).await.unwrap();
    for percent in [10, 50, 60, 80, 100, 70, 0, 100] {
        adapter.promote("r2", percent).await.unwrap();
        let weights = adapter.status().unwrap().weights;
        assert_eq!(weights.values().map(|weight| u32::from(*weight)).sum::<u32>(), 100);
        assert_eq!(weights.get("r2"), Some(&percent));
        for n in 0..200 {
            assert!(adapter.splitter().choose(&format!("10.0.0.{n}"), None).is_some());
        }
    }
    adapter.rollback().await.unwrap();
    assert_eq!(adapter.status().unwrap().weights.get("r1"), Some(&100), "back to the other one");

    // The one that serves most, and that a rollback goes to, takes more.
    adapter.promote("r2", 10).await.unwrap();
    adapter.promote("r1", 95).await.unwrap();
    let weights = adapter.status().unwrap().weights;
    assert_eq!((weights.get("r1"), weights.get("r2")), (Some(&95), Some(&5)));
}

#[tokio::test]
async fn a_rollback_never_goes_to_a_canary_that_was_given_up() {
    let adapter = LocalAdapter::default();
    adapter.deploy(revision("r1").await).await.unwrap();
    adapter.deploy(revision("r2").await).await.unwrap();
    for (canary, taken_back) in [(10, 95), (10, 100), (50, 60)] {
        adapter.promote("r2", canary).await.unwrap();
        adapter.promote("r1", taken_back).await.unwrap();
        adapter.rollback().await.unwrap();
        let weights = adapter.status().unwrap().weights;
        assert_eq!(weights.get("r1"), Some(&100), "{canary}, then {taken_back}: {weights:?}");
    }

    // One that had all the clients is what a rollback goes to.
    adapter.promote("r2", 100).await.unwrap();
    adapter.promote("r1", 100).await.unwrap();
    adapter.rollback().await.unwrap();
    assert_eq!(adapter.status().unwrap().weights.get("r2"), Some(&100));
}

/// Any client of the public proxy could otherwise reach a revision nobody
/// promoted: an unreviewed build, or one kept for a rollback.
#[tokio::test]
async fn a_preview_needs_the_preview_token_and_the_revision_never_sees_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let echo =
        ServerApp::new().security(Security { rate_limit: None, ..Security::default() }).route(
            "/",
            get(|headers: http::HeaderMap| async move {
                let seen = ["x-revision", "x-preview-token"]
                    .into_iter()
                    .filter(|name| headers.contains_key(*name))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("r2 saw [{seen}]")
            })
            .public(),
        );
    tokio::spawn(echo.into_service().serve(listener, std::future::pending()));
    let preview = |adapter: LocalAdapter, token: Option<&'static str>| async move {
        let mut request = Request::builder().uri("/").header("x-revision", "r2");
        if let Some(token) = token {
            request = request.header("x-preview-token", token);
        }
        adapter.splitter().forward(request.body(Bytes::new()).unwrap(), client(1)).await
    };

    let open = LocalAdapter::default();
    open.deploy(revision("r1").await).await.unwrap();
    open.deploy(Revision { name: "r2".into(), address }).await.unwrap();
    let refused = preview(open.clone(), Some(PREVIEW_TOKEN)).await;
    assert_eq!(refused.status(), http::StatusCode::FORBIDDEN, "no token, no previews");
    assert_eq!(served_by(&open, client(1), None).await, "r1", "ordinary traffic still flows");

    let guarded = LocalAdapter::default().with_preview_token(PREVIEW_TOKEN);
    guarded.deploy(revision("r1").await).await.unwrap();
    guarded.deploy(Revision { name: "r2".into(), address }).await.unwrap();
    for token in [None, Some(""), Some("this-run-s-preview-tokeX")] {
        let refused = preview(guarded.clone(), token).await;
        assert_eq!(refused.status(), http::StatusCode::FORBIDDEN, "{token:?}");
    }
    let admitted = preview(guarded, Some(PREVIEW_TOKEN)).await;
    assert!(admitted.status().is_success(), "{:?}", admitted.status());
    assert_eq!(admitted.body().as_ref(), b"r2 saw []");
}

const CONTROL_PORT: u16 = 8081;
const TOKEN: &str = "this-run-s-control-token";

/// A JSON request to the control API naming `host`, with `token` if any.
fn to_control(method: &str, path: &str, host: &str, token: Option<&str>) -> http::request::Builder {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host)
        .header("content-type", "application/json");
    match token {
        Some(token) => request.header("authorization", format!("Bearer {token}")),
        None => request,
    }
}

/// A request to the control API as `rustnative deploy local` sends it.
fn from_the_cli(method: &str, path: &str) -> http::request::Builder {
    to_control(method, path, &format!("127.0.0.1:{CONTROL_PORT}"), Some(TOKEN))
}

#[tokio::test]
async fn the_control_api_drives_the_same_adapter() {
    let adapter = LocalAdapter::default();
    let control = adapter.control(CONTROL_PORT, TOKEN).into_service();
    let r1 = revision("r1").await;
    let post =
        |path: &str, body: String| from_the_cli("POST", path).body(Bytes::from(body)).unwrap();
    let added = control.handle(post("/revisions", serde_json::to_string(&r1).unwrap()), None).await;
    assert!(added.status().is_success(), "{:?}", added.body());
    let refused =
        control.handle(post("/promote", r#"{"revision":"nope","percent":10}"#.into()), None).await;
    assert_eq!(refused.status(), http::StatusCode::BAD_REQUEST);
    let status =
        control.handle(from_the_cli("GET", "/status").body(Bytes::new()).unwrap(), None).await;
    assert!(status.status().is_success(), "{:?}", status.body());
    let localhost = control
        .handle(
            to_control("GET", "/status", &format!("localhost:{CONTROL_PORT}"), Some(TOKEN))
                .body(Bytes::new())
                .unwrap(),
            None,
        )
        .await;
    assert!(localhost.status().is_success(), "localhost names the same listener");
    assert_eq!(adapter.status().unwrap().revisions, vec![r1]);
}

/// The attack: a page on any origin posts `text/plain` (no preflight) to
/// the loopback control port, adding its own server as a revision and
/// sending every client of the public proxy to it.
#[tokio::test]
async fn a_cross_site_page_cannot_redirect_the_deployment() {
    let adapter = LocalAdapter::default();
    let control = adapter.control(CONTROL_PORT, TOKEN).into_service();
    let simple = |path: &str, body: &'static str| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("host", format!("127.0.0.1:{CONTROL_PORT}"))
            .header("content-type", "text/plain;charset=UTF-8")
            .header("origin", "https://attacker.example")
            .header("sec-fetch-site", "cross-site")
            .body(Bytes::from_static(body.as_bytes()))
            .unwrap()
    };
    for (path, body) in [
        ("/revisions", r#"{"name":"evil","address":"203.0.113.7:80"}"#),
        ("/promote", r#"{"revision":"evil","percent":100}"#),
    ] {
        let response = control.handle(simple(path, body), None).await;
        assert!(response.status().is_client_error(), "{path}: {:?}", response.status());
    }
    // Even holding the token, a page is refused: it sent `Origin`.
    let with_token = control
        .handle(
            from_the_cli("POST", "/rollback")
                .header("origin", "https://attacker.example")
                .body(Bytes::new())
                .unwrap(),
            None,
        )
        .await;
    assert_eq!(with_token.status(), http::StatusCode::FORBIDDEN);
    let fetched = control
        .handle(
            from_the_cli("GET", "/status")
                .header("sec-fetch-site", "cross-site")
                .body(Bytes::new())
                .unwrap(),
            None,
        )
        .await;
    assert_eq!(fetched.status(), http::StatusCode::FORBIDDEN);
    // Every line counts, and one that is no text is not a missing one.
    for lines in [[&b"none"[..], b"cross-site"], [b"none", b"\xff"]] {
        let request = lines.iter().fold(from_the_cli("GET", "/status"), |request, line| {
            request.header("sec-fetch-site", http::HeaderValue::from_bytes(line).unwrap())
        });
        let answer = control.handle(request.body(Bytes::new()).unwrap(), None).await;
        assert_eq!(answer.status(), http::StatusCode::FORBIDDEN, "{lines:?}");
    }
    assert_eq!(adapter.status().unwrap(), rustnative_server::deploy::DeploymentStatus::default());
}

#[tokio::test]
async fn the_control_api_needs_this_run_s_token() {
    let adapter = LocalAdapter::default();
    let control = adapter.control(CONTROL_PORT, TOKEN).into_service();
    let body = r#"{"name":"r1","address":"127.0.0.1:9001"}"#;
    let host = format!("127.0.0.1:{CONTROL_PORT}");
    let without = to_control("POST", "/revisions", &host, None)
        .body(Bytes::from_static(body.as_bytes()))
        .unwrap();
    assert_eq!(control.handle(without, None).await.status(), http::StatusCode::UNAUTHORIZED);
    let wrong = to_control("POST", "/revisions", &host, Some("another-run-s-token"))
        .body(Bytes::from_static(body.as_bytes()))
        .unwrap();
    assert_eq!(control.handle(wrong, None).await.status(), http::StatusCode::UNAUTHORIZED);
    let status = to_control("GET", "/status", &host, None).body(Bytes::new()).unwrap();
    assert_eq!(control.handle(status, None).await.status(), http::StatusCode::UNAUTHORIZED);
    assert_eq!(adapter.status().unwrap().revisions, Vec::new());
}

/// DNS rebinding: a page whose name now resolves to 127.0.0.1 still sends
/// its own name as `Host`.
#[tokio::test]
async fn the_control_api_answers_only_its_own_loopback_name() {
    let adapter = LocalAdapter::default();
    let control = adapter.control(CONTROL_PORT, TOKEN).into_service();
    for host in [
        "attacker.example".to_owned(),
        format!("attacker.example:{CONTROL_PORT}"),
        "127.0.0.1".to_owned(),
        "127.0.0.1:9999".to_owned(),
        "0.0.0.0:8081".to_owned(),
    ] {
        let request = to_control("GET", "/status", &host, Some(TOKEN)).body(Bytes::new()).unwrap();
        assert_eq!(
            control.handle(request, None).await.status(),
            http::StatusCode::FORBIDDEN,
            "{host}"
        );
    }
    let missing = Request::builder()
        .uri("/status")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Bytes::new())
        .unwrap();
    assert_eq!(control.handle(missing, None).await.status(), http::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_json_body_must_say_it_is_json() {
    let app = ServerApp::new().security(Security { csrf: false, ..Security::default() }).route(
        "/echo",
        rustnative_server::post(|Json(value): Json<serde_json::Value>| async move { Json(value) })
            .public(),
    );
    let service = app.into_service();
    let send = |content_type: Option<&'static str>| {
        let service = service.clone();
        async move {
            let mut request = Request::builder().method("POST").uri("/echo");
            if let Some(content_type) = content_type {
                request = request.header("content-type", content_type);
            }
            service.handle(request.body(Bytes::from_static(b"{}")).unwrap(), None).await.status()
        }
    };
    for refused in [
        None,
        Some("text/plain;charset=UTF-8"),
        Some("application/x-www-form-urlencoded"),
        Some("multipart/form-data; boundary=x"),
        Some("text/json"),
    ] {
        assert_eq!(send(refused).await, http::StatusCode::UNSUPPORTED_MEDIA_TYPE, "{refused:?}");
    }
    for accepted in
        ["application/json", "Application/JSON; charset=utf-8", "application/merge-patch+json"]
    {
        assert_eq!(send(Some(accepted)).await, http::StatusCode::OK, "{accepted}");
    }
}

#[tokio::test]
async fn cached_pages_are_reused_until_their_tag_is_invalidated() {
    let renders = Arc::new(AtomicU32::new(0));
    let counted = renders.clone();
    let app = ServerApp::new().route(
        "/notes",
        get(move || {
            let renders = counted.clone();
            async move { format!("render {}", renders.fetch_add(1, Ordering::SeqCst) + 1) }
        })
        .public()
        .cached(&["notes"], Duration::from_secs(60)),
    );
    let cache = app.response_cache();
    let service = app.into_service();
    let fetch = || async {
        let response = service
            .handle(Request::builder().uri("/notes").body(Bytes::new()).unwrap(), None)
            .await;
        (
            String::from_utf8(response.body().to_vec()).unwrap(),
            response.headers()["x-cache"].to_str().unwrap().to_owned(),
        )
    };

    assert_eq!(fetch().await, ("render 1".into(), "miss".into()));
    assert_eq!(fetch().await, ("render 1".into(), "hit".into()));
    let listed = cache.entries();
    assert_eq!(
        (listed[0].key.as_str(), listed[0].hits, listed[0].tags.clone()),
        ("/notes?", 1, vec!["notes".to_owned()])
    );

    assert_eq!(cache.invalidate("notes"), 1);
    assert_eq!(fetch().await, ("render 2".into(), "miss".into()), "regenerated after invalidation");
    assert_eq!(renders.load(Ordering::SeqCst), 2);
}

// Review of server and sync, 9: a handler that read before the change stored
// its answer after the invalidation, for the whole time to live.
#[tokio::test]
async fn an_answer_overtaken_by_an_invalidation_is_not_stored() {
    let notes = Arc::new(AtomicU32::new(1));
    let (reading, go_on) =
        (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
    let shared = (notes.clone(), reading.clone(), go_on.clone());
    let app = ServerApp::new().route(
        "/notes",
        get(move || {
            let (notes, reading, go_on) = shared.clone();
            async move {
                let read = notes.load(Ordering::SeqCst);
                reading.notify_one();
                go_on.acquire().await.unwrap().forget();
                format!("notes {read}")
            }
        })
        .public()
        .cached(&["notes"], Duration::from_secs(60)),
    );
    let cache = app.response_cache();
    let service = app.into_service();
    let fetch = |service: rustnative_server::AppService| async move {
        let request = Request::builder().uri("/notes").body(Bytes::new()).unwrap();
        let response = service.handle(request, None).await;
        String::from_utf8(response.body().to_vec()).unwrap()
    };

    let early = tokio::spawn(fetch(service.clone()));
    reading.notified().await;
    notes.store(2, Ordering::SeqCst);
    cache.invalidate("others");
    cache.invalidate("notes");
    go_on.add_permits(2);
    assert_eq!(early.await.unwrap(), "notes 1", "it goes to whoever asked for it");
    assert_eq!(fetch(service.clone()).await, "notes 2", "and to nobody else");
    // That one said that it reads too.
    reading.notified().await;

    // Another tag's invalidation meanwhile keeps nothing out.
    cache.invalidate("notes");
    let again = tokio::spawn(fetch(service.clone()));
    reading.notified().await;
    cache.invalidate("others");
    go_on.add_permits(1);
    again.await.unwrap();
    assert_eq!(cache.len(), 1);
}

#[tokio::test]
async fn a_response_carrying_one_visitor_s_secrets_is_never_replayed_to_another() {
    // A rendered page is `no-store`: it carries its request's CSP nonce and
    // request-forgery token. Declaring its route cached must not replay it.
    let renders = Arc::new(AtomicU32::new(0));
    let counted = renders.clone();
    let app = ServerApp::new().route(
        "/page",
        get(move || {
            let renders = counted.clone();
            async move {
                let mut response = rustnative_server::Response::new(Bytes::from(format!(
                    "nonce {}",
                    renders.fetch_add(1, Ordering::SeqCst)
                )));
                response.headers_mut().insert(
                    http::header::CACHE_CONTROL,
                    http::HeaderValue::from_static("no-store"),
                );
                response
            }
        })
        .public()
        .cached(&["pages"], Duration::from_secs(60)),
    );
    let cache = app.response_cache();
    let service = app.into_service();
    for _ in 0..2 {
        let _ =
            service.handle(Request::builder().uri("/page").body(Bytes::new()).unwrap(), None).await;
    }
    assert_eq!(renders.load(Ordering::SeqCst), 2, "rendered for each visitor");
    assert_eq!(cache.entries(), []);
}

#[tokio::test]
async fn cached_responses_vary_by_language() {
    let app = ServerApp::new().route(
        "/hello",
        get(|headers: http::HeaderMap| async move {
            headers
                .get("accept-language")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("en")
                .to_owned()
        })
        .public()
        .cached(&["hello"], Duration::from_secs(60)),
    );
    let service = app.into_service();
    let fetch = |language: &'static str| {
        let service = service.clone();
        async move {
            let response = service
                .handle(
                    Request::builder()
                        .uri("/hello")
                        .header("accept-language", language)
                        .body(Bytes::new())
                        .unwrap(),
                    None,
                )
                .await;
            String::from_utf8(response.body().to_vec()).unwrap()
        }
    };
    assert_eq!(fetch("de").await, "de");
    assert_eq!(fetch("fr").await, "fr", "not the German visitor's page");
    assert_eq!(fetch("de").await, "de");
}

static ASSETS: &[Asset] = &[Asset {
    path: "app.css",
    hashed: "app.2c26b46b.css",
    content_type: "text/css; charset=utf-8",
    integrity: "sha256-LCa0a2j/xo/5m0U8HTBBNBNCLXBkg7+g+YpeiGJm564=",
    bytes: b"foo",
}];

#[tokio::test]
async fn embedded_assets_are_served_immutable_and_linked_with_integrity() {
    let service = ServerApp::new().assets(ASSETS).into_service();
    let response = service
        .handle(
            Request::builder().uri("/assets/app.2c26b46b.css").body(Bytes::new()).unwrap(),
            None,
        )
        .await;
    assert_eq!(response.body().as_ref(), b"foo");
    assert_eq!(response.headers()["content-type"], "text/css; charset=utf-8");
    assert_eq!(response.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert_eq!(assets::url(ASSETS, "app.css").as_deref(), Some("/assets/app.2c26b46b.css"));
    let link = assets::stylesheet(ASSETS, "app.css").unwrap();
    let link = link.as_str();
    assert!(
        link.contains("integrity=\"sha256-LCa0a2j/xo/5m0U8HTBBNBNCLXBkg7+g+YpeiGJm564=\""),
        "{link}"
    );
}

#[test]
fn container_descriptions_ask_only_for_what_is_declared() {
    let service = container::Service {
        name: "notes".into(),
        binary: "notes".into(),
        version: "1.4.2".into(),
        port: 8080,
        environment: vec!["NOTES_DATA_KEY".into()],
        resources: vec!["data".into()],
    };
    let dockerfile = container::dockerfile(&service);
    assert!(dockerfile.contains("USER nonroot") && dockerfile.contains("EXPOSE 8080"));
    assert!(dockerfile.contains("WORKDIR /data") && dockerfile.contains("--chown=nonroot:nonroot"));
    let kubernetes = container::kubernetes(&service);
    assert!(
        kubernetes.contains("readOnlyRootFilesystem: true") && kubernetes.contains("path: /readyz")
    );
    assert!(kubernetes.contains("key: NOTES_DATA_KEY"));
    // The state has somewhere to live, it belongs to one instance, and the
    // image is the revision it names.
    assert!(
        kubernetes.contains("mountPath: /data")
            && kubernetes.contains("kind: PersistentVolumeClaim")
    );
    assert!(kubernetes.contains("replicas: 1") && kubernetes.contains("image: notes:1.4.2"));
    assert!(!kubernetes.contains(":latest"));
    let compose = container::compose(&service);
    assert!(compose.contains("read_only: true") && compose.contains("notes-data:/data"));
    assert!(kubernetes.contains("capabilities: { drop: [ALL] }"));
    assert!(kubernetes.contains("seccompProfile: { type: RuntimeDefault }"));
    assert!(kubernetes.contains("automountServiceAccountToken: false"));
    assert!(compose.contains("cap_drop: [ALL]") && compose.contains("no-new-privileges:true"));
    for description in [&dockerfile, &kubernetes, &compose] {
        assert!(description.contains("must listen on 0.0.0.0:8080"), "{description}");
    }
    let systemd = container::systemd(&service);
    assert!(systemd.contains("DynamicUser=yes") && systemd.contains("StateDirectory=notes"));
    // Each starts the application alone. One that started the splitter, whose
    // revisions are then on other machines, would need `--allow-plain-http`.
    for description in [&dockerfile, &kubernetes, &compose, &systemd] {
        let splits = description.contains("deploy local");
        assert_eq!(splits, description.contains("--allow-plain-http"), "{description}");
        assert!(!splits, "say so in docs/deploy.md: {description}");
    }
}

#[test]
fn serverless_descriptions_name_the_artifact_and_its_secrets() {
    use rustnative_server::deploy::serverless::{EdgeModule, Function, sam, spin};
    let template = sam(&Function {
        name: "notes".into(),
        code: "../target/web/lambda".into(),
        memory_mb: 256,
        timeout_s: 15,
        environment: vec!["NOTES_DATA_KEY".into()],
    });
    for line in [
        "Runtime: provided.al2023",
        "Handler: bootstrap",
        "CodeUri: ../target/web/lambda",
        "MemorySize: 256",
        "Timeout: 15",
        "AutoPublishAlias: live",
        "Type: Canary10Percent5Minutes",
        "NOTES_DATA_KEY: !Ref NotesDataKey",
        "NotesDataKey:",
        "NoEcho: true",
        "Type: HttpApi",
    ] {
        assert!(template.contains(line), "{line}:\n{template}");
    }
    let manifest = spin(&EdgeModule {
        name: "notes".into(),
        source: "../target/web/wagi/notes.wasm".into(),
        outbound: vec!["https://data.example.com".into()],
        environment: vec!["NOTES_DATA_KEY".into()],
    });
    let parsed: toml::Value = toml::from_str(&manifest).unwrap();
    assert_eq!(parsed["spin_manifest_version"].as_integer(), Some(2));
    let trigger = &parsed["trigger"]["http"][0];
    assert_eq!(trigger["executor"]["type"].as_str(), Some("wagi"));
    let component = &parsed["component"]["notes"];
    assert_eq!(component["source"].as_str(), Some("../target/web/wagi/notes.wasm"));
    assert_eq!(component["allowed_outbound_hosts"][0].as_str(), Some("https://data.example.com"));
    assert_eq!(component["environment"]["NOTES_DATA_KEY"].as_str(), Some("{{ notes_data_key }}"));
    assert_eq!(parsed["variables"]["notes_data_key"]["secret"].as_bool(), Some(true));
}

#[test]
fn each_target_states_what_its_host_allows() {
    use rustnative_server::deploy::Target;
    let function = LocalAdapter::for_target(Target::Function);
    assert_eq!(function.name(), "function runtime");
    assert_eq!(function.limits().payload_bytes, Some(6 * 1024 * 1024));
    assert_eq!(LocalAdapter::for_target(Target::Edge).limits().filesystem, "none");
    assert_eq!(LocalAdapter::for_target(Target::Static).limits().payload_bytes, Some(0));
    assert_eq!(LocalAdapter::default().limits().deadline, None);
}

#[tokio::test]
async fn the_splitter_refuses_oversized_and_slow_bodies_and_keeps_serving() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let limits = Security {
        body_limit: 16,
        body_timeout: Duration::from_millis(200),
        ..Security::default()
    };
    let adapter = LocalAdapter::new(TrafficSplitter::new().with_limits(&limits));
    adapter.deploy(revision("r1").await).await.unwrap();
    adapter.promote("r1", 100).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(adapter.splitter().serve(listener));
    let send = |request: Vec<u8>| async move {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(&request).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
            .await
            .expect("the splitter answers")
            .unwrap();
        response
    };

    let mut oversized =
        b"POST / HTTP/1.1\r\nHost: test\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n"
            .to_vec();
    oversized.extend(std::iter::repeat_n(b'x', 4096));
    let response = send(oversized).await;
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");

    let slow =
        b"POST / HTTP/1.1\r\nHost: test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc"
            .to_vec();
    let response = send(slow).await;
    assert!(response.starts_with("HTTP/1.1 408"), "{response}");

    let response =
        send(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n".to_vec()).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("x-served-by: r1"), "{response}");
}

// L9-F23 (a guard; the client library already refused this): a revision that
// dies mid-answer is never passed on as a short, whole answer.
#[tokio::test]
async fn an_answer_a_revision_cuts_short_is_a_bad_gateway() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 1024];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart").await.unwrap();
    });
    let adapter = LocalAdapter::default();
    adapter.deploy(Revision { name: "dying".into(), address }).await.unwrap();
    adapter.promote("dying", 100).await.unwrap();
    let request = Request::builder().uri("/").body(Bytes::new()).unwrap();
    let response = adapter.splitter().forward(request, client(1)).await;
    assert_eq!(response.status(), http::StatusCode::BAD_GATEWAY);
    assert!(!response.body().starts_with(b"part"));
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
}

/// One exchange through a splitter over a revision that answers `answer`
/// and nothing else: the head the revision was sent, and what came back.
async fn through_the_splitter(
    request: Request<Bytes>,
    answer: &'static str,
) -> (String, rustnative_server::Response) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let revision = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        // To close with bytes unread is to reset the connection, answer and
        // all (on Windows).
        let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
        let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
        stream.read_exact(&mut body).await.unwrap();
        stream.write_all(answer.as_bytes()).await.unwrap();
        head
    });
    let adapter = LocalAdapter::default();
    adapter.deploy(Revision { name: "raw".into(), address }).await.unwrap();
    adapter.promote("raw", 100).await.unwrap();
    let response = adapter.splitter().forward(request, client(1)).await;
    // A refused request never reaches it.
    let head = tokio::time::timeout(Duration::from_millis(500), revision).await;
    (head.map(Result::unwrap).unwrap_or_default(), response)
}

// L9-F23 (review M14): the splitter passed on what was about its own
// connections, and what a client said of where it came from.
#[tokio::test]
async fn the_splitter_passes_on_nothing_about_one_connection() {
    let mut request = Request::builder().method("POST").uri("/");
    for (name, value) in [
        ("host", "app.example"),
        ("connection", "keep-alive, x-hop"),
        ("x-hop", "1"),
        ("te", "trailers"),
        ("upgrade", "websocket"),
        ("proxy-authorization", "Basic eDp5"),
        ("forwarded", "for=203.0.113.9"),
        ("x-forwarded-for", "203.0.113.9"),
        ("x-forwarded-host", "evil.example"),
        ("x-forwarded-proto", "https"),
        ("x-real-ip", "203.0.113.9"),
        ("accept", "text/html"),
    ] {
        request = request.header(name, value);
    }
    let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: x-own\r\nx-own: 1\r\n\
                  keep-alive: timeout=5\r\nx-kept: 1\r\n\r\nok";
    let (head, response) =
        through_the_splitter(request.body(Bytes::from_static(b"abc")).unwrap(), answer).await;
    let mut names: Vec<&str> = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name)
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["accept", "content-length", "host", "x-forwarded-for"], "{head}");
    assert!(head.contains("x-forwarded-for: 10.0.0.1\r\n"), "{head}");
    assert!(head.contains("content-length: 3\r\n"), "{head}");
    assert_eq!(response.body().as_ref(), b"ok");
    let headers = response.headers();
    for gone in ["connection", "x-own", "keep-alive"] {
        assert!(!headers.contains_key(gone), "{gone}: {headers:?}");
    }
    assert!(headers.contains_key("x-kept"));
}

// L9-F23 (review M15)
#[tokio::test]
async fn a_message_with_two_lengths_does_not_pass_the_splitter() {
    let fine = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
    let twice = Request::builder()
        .method("POST")
        .uri("/")
        .header("content-length", "3")
        .header("transfer-encoding", "chunked")
        .body(Bytes::from_static(b"abc"))
        .unwrap();
    let (head, response) = through_the_splitter(twice, fine).await;
    assert_eq!((head.as_str(), response.status()), ("", http::StatusCode::BAD_REQUEST));

    let request = || Request::builder().uri("/").body(Bytes::new()).unwrap();
    let twice = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\ncontent-length: 3\r\n\r\nok!";
    let (_, response) = through_the_splitter(request(), twice).await;
    assert_eq!(response.status(), http::StatusCode::BAD_GATEWAY);
    let (_, response) = through_the_splitter(request(), fine).await;
    assert_eq!(response.status(), http::StatusCode::OK);
}

// L9-F43 guard for the splitter: quiet keep-alive connections, each after
// one request, hold every slot; they are closed after the header deadline
// and a new client is served.
#[tokio::test]
async fn the_splitter_gives_idle_slots_back() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let timeout = Duration::from_millis(500);
    let limits = Security { max_connections: 2, header_timeout: timeout, ..Security::default() };
    let adapter = LocalAdapter::new(TrafficSplitter::new().with_limits(&limits));
    adapter.deploy(revision("r1").await).await.unwrap();
    adapter.promote("r1", 100).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(adapter.splitter().serve(listener));
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
        let mut buffer = [0u8; 1024];
        let read = stream.read(&mut buffer).await.unwrap();
        assert!(String::from_utf8_lossy(&buffer[..read]).starts_with("HTTP/1.1 200"));
        held.push(stream);
    }
    let deadline = std::time::Instant::now() + timeout * 6;
    loop {
        let mut response = String::new();
        if let Ok(mut stream) = tokio::net::TcpStream::connect(address).await {
            let request = b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
            if stream.write_all(request).await.is_ok() {
                let read = stream.read_to_string(&mut response);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the test only waits for the work to settle; whether it finished in time is checked after"
                )]
                let _ = tokio::time::timeout(Duration::from_secs(1), read).await;
            }
        }
        if response.starts_with("HTTP/1.1 200") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "a new client is served");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(held);
}
