//! The names of the framework's two cookies. Safari keeps `Secure` cookies
//! over `http://localhost`, but not those named `__Host-…`: under
//! `rustnative dev` no server call passed the forgery check, and nobody
//! stayed signed in. There, and nowhere else, they begin with `dev-` instead.
//!
//! Each test runs in both kinds of run: as it is, and again in a process
//! started as `rustnative dev` starts an application. A release build is
//! never a development run, so there the second is as the first
//! (`cargo test --release --test development_cookies`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unused_async,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use rustnative_core::server_fn::ServerFn;
use rustnative_core::{Component, Event, Node};
use rustnative_server::auth::session::{COOKIE, Session, Sessions};
use rustnative_server::auth::{Authentication, Principal};
use rustnative_server::config::Secret;
use rustnative_server::functions::server_fn;
use rustnative_server::{
    AppService, Cookie, CsrfToken, RequestContext, ServerApp, ServerError, get, post,
};
use rustnative_web::{Head, Page};

const DEV: &str = "RUSTNATIVE_DEV";

/// The names `(forgery token, session)` in this run, and in the other kind.
fn names() -> [(&'static str, &'static str); 2] {
    let (production, development) =
        (("__Host-csrf", "__Host-session"), ("dev-csrf", "dev-session"));
    let developing = cfg!(debug_assertions) && std::env::var(DEV).is_ok_and(|value| value == "1");
    if developing { [development, production] } else { [production, development] }
}

/// Runs the test `name` again, in a development run.
fn and_in_a_development_run(name: &str) {
    if std::env::var_os(DEV).is_some() {
        return;
    }
    let mut again = Command::new(std::env::current_exe().unwrap());
    let output = again.args([name, "--exact", "--nocapture"]).env(DEV, "1").output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "in a development run: {said}");
    assert!(said.contains("1 passed"), "no such test: {said}");
}

struct Hello;

impl Component for Hello {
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
        Node::label("hello", "Hello")
    }
    fn update(&mut self, _: Event) {}
}

struct Double;

impl ServerFn for Double {
    const PATH: &'static str = "double";
    type Input = i32;
    type Output = i32;
}

/// An application with a page, a server function and sessions.
fn service() -> AppService {
    let (before, after) =
        Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600)).middleware();
    ServerApp::new()
        .pwa(rustnative_web::pwa::Pwa::new("Hello"))
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().middleware())
        .route("/", get(async || Page::new::<Hello>(Head::new("Hello", "A page."), ())).public())
        .route("/token", get(async |token: CsrfToken| token.0).public())
        .function::<Double>(server_fn::<Double, _, _>(async |n: i32| Ok(n * 2)).public())
        .route(
            "/sign-in",
            post(async |session: Session| {
                session.sign_in(&"Ada");
                "done"
            })
            .public(),
        )
        .route(
            "/sign-out",
            post(async |session: Session| {
                session.clear();
                "done"
            })
            .public(),
        )
        .route("/me", get(async |Principal(name): Principal<String>| name).signed_in::<String>())
        .into_service()
}

async fn ask(
    service: &AppService,
    (method, path): (&str, &str),
    cookies: &str,
    token: Option<&str>,
    body: &'static str,
) -> Response<Bytes> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("cookie", cookies);
    if let Some(token) = token {
        request = request.header("x-csrf-token", token);
    }
    service.handle(request.body(Bytes::from(body)).unwrap(), None).await
}

/// The cookies `response` sets: name, value, and the rest of the line.
fn set(response: &Response<Bytes>) -> Vec<(String, String, String)> {
    let lines = response.headers().get_all("set-cookie").iter();
    lines
        .map(|line| {
            let (cookie, attributes) = line.to_str().unwrap().split_once("; ").unwrap();
            let (name, value) = cookie.split_once('=').unwrap();
            (name.to_owned(), value.to_owned(), attributes.to_owned())
        })
        .collect()
}

#[tokio::test]
async fn a_token_and_a_session_go_there_and_back_in_every_run() {
    let [(csrf, session), _] = names();
    let service = service();
    let first = ask(&service, ("GET", "/token"), "", None, "").await;
    let token = String::from_utf8(first.body().to_vec()).unwrap();
    let strict = "Path=/; Secure; SameSite=Strict".to_owned();
    assert_eq!(set(&first), [(csrf.to_owned(), token.clone(), strict)]);
    let cookies = format!("{csrf}={token}");

    // It is sent back with the token, or nothing is done.
    let sign_in = ("POST", "/sign-in");
    let refused = ask(&service, sign_in, &cookies, None, "").await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let signed_in = ask(&service, sign_in, &cookies, Some(&token), "").await;
    assert_eq!(signed_in.status(), StatusCode::OK, "the double submit");
    let [(name, sealed, attributes)] = &set(&signed_in)[..] else { panic!("one cookie") };
    assert_eq!(name, session);
    assert_eq!(attributes, "Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=3600");

    let cookies = format!("{cookies}; {session}={sealed}");
    let me = ask(&service, ("GET", "/me"), &cookies, None, "").await;
    assert_eq!(me.body(), "Ada", "the session came back");
    let signed_out = ask(&service, ("POST", "/sign-out"), &cookies, Some(&token), "").await;
    let removal = "Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0".to_owned();
    assert_eq!(set(&signed_out), [(session.to_owned(), String::new(), removal)]);

    and_in_a_development_run("a_token_and_a_session_go_there_and_back_in_every_run");
}

// In production a sibling subdomain can set the `dev-` names for the whole
// site; in development the browser may hold the others from an earlier run.
#[tokio::test]
async fn a_cookie_with_the_name_of_the_other_kind_of_run_changes_nothing() {
    let [(csrf, session), (other_csrf, other_session)] = names();
    let service = service();
    // Sealed by this server, so that only its name is wrong.
    let own = format!("{csrf}=t");
    let signed_in = ask(&service, ("POST", "/sign-in"), &own, Some("t"), "").await;
    let sealed = set(&signed_in).remove(0).1;

    let call = ("POST", "/_fn/double");
    let planted = format!("{other_csrf}=planted; {other_session}={sealed}");
    let refused = ask(&service, call, &planted, Some("planted"), "4").await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN, "a planted token passes");
    let me = ask(&service, ("GET", "/me"), &planted, None, "").await;
    assert_eq!(me.status(), StatusCode::UNAUTHORIZED, "a planted session signs in");
    let page = ask(&service, ("GET", "/token"), &planted, None, "").await;
    assert_eq!(set(&page).remove(0).0, csrf, "it has no token of its own yet");
    assert_ne!(page.body(), "planted");

    for cookies in [format!("{planted}; {own}"), format!("{own}; {planted}")] {
        let done = ask(&service, call, &cookies, Some("t"), "4").await;
        assert_eq!((done.status(), &done.body()[..]), (StatusCode::OK, &b"8"[..]), "{cookies}");
        let page = ask(&service, ("GET", "/token"), &cookies, None, "").await;
        assert_eq!((&page.body()[..], set(&page).len()), (&b"t"[..], 0), "{cookies}");
    }
    let both = format!("{other_session}=planted; {session}={sealed}");
    let me = ask(&service, ("GET", "/me"), &both, None, "").await;
    assert_eq!(me.body(), "Ada");

    and_in_a_development_run("a_cookie_with_the_name_of_the_other_kind_of_run_changes_nothing");
}

// `COOKIE` is public: an application that reads, sets or removes the session's
// cookie by it means the one of this run.
#[tokio::test]
async fn the_public_name_of_the_session_cookie_means_this_runs() {
    let [(_, session), _] = names();
    let read = |request: &RequestContext| request.cookie(COOKIE).map(str::to_owned);
    let service = ServerApp::new()
        .before(std::sync::Arc::new(move |request: &mut RequestContext| {
            let seen = read(request).ok_or_else(|| ServerError::bad_request("no session"))?;
            request.insert(seen);
            Ok(())
        }))
        .route("/", get(async || "in").public())
        .into_service();
    let there = ask(&service, ("GET", "/"), &format!("{session}=s"), None, "").await;
    assert_eq!(there.status(), StatusCode::OK, "read by `COOKIE`");
    let set = Cookie::new(COOKIE, "s").unwrap().to_string();
    assert_eq!(set, format!("{session}=s; Path=/; Secure; HttpOnly; SameSite=Lax"));
    let removal = Cookie::removal(COOKIE).unwrap().to_string();
    assert!(removal.starts_with(&format!("{session}=; ")), "{removal}");
    // Another cookie's name is the application's, prefix and all.
    assert!(Cookie::new("__Host-cart", "1").unwrap().to_string().starts_with("__Host-cart=1;"));

    and_in_a_development_run("the_public_name_of_the_session_cookie_means_this_runs");
}

// Without sessions a queued write's owner is made of the request's cookies.
// The forgery token is none of them: it is made anew with each browser session.
#[tokio::test]
async fn the_forgery_cookie_is_no_part_of_who_owns_a_queued_write() {
    let [(csrf, _), _] = names();
    let service = ServerApp::new()
        .owner_key(&Secret::new([3; 32]))
        .route("/", post(async || "in").csrf_exempt().public())
        .into_service();
    let mut owners = Vec::new();
    for cookies in ["user=ada".to_owned(), format!("user=ada; {csrf}=t"), "user=bob".to_owned()] {
        let answer = ask(&service, ("POST", "/"), &cookies, None, "").await;
        owners.push(answer.headers()[rustnative_server::deferred::OWNER].clone());
    }
    assert_eq!(owners[0], owners[1], "the token is part of it");
    assert_ne!(owners[0], owners[2]);

    and_in_a_development_run("the_forgery_cookie_is_no_part_of_who_owns_a_queued_write");
}

const BROWSER: &str = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
const { config, cookies } = JSON.parse(readFileSync(process.argv[2], "utf8"));
Object.assign(rn.config, config);
const sent = [];
globalThis.fetch = async (_, init) => {
  sent.push(init.headers["x-csrf-token"] ?? null);
  return new Response("8");
};
for (const cookie of cookies) {
  globalThis.document = { cookie };
  await rn.callServer("double", 4);
}
process.stdout.write(JSON.stringify(sent));
"#;

/// The token the shipped runtime sends with a server call from a page with
/// `config`, for each `document.cookie` of `cookies`.
fn tokens_sent(node: &Path, config: &serde_json::Value, cookies: &[&str]) -> serde_json::Value {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("development-cookies-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    std::fs::write(folder.join("browser.mjs"), BROWSER).unwrap();
    let input = serde_json::json!({ "config": config, "cookies": cookies }).to_string();
    std::fs::write(folder.join("input.json"), input).unwrap();
    let script = [folder.join("browser.mjs"), folder.join("input.json")];
    let output = Command::new(node).args(script).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    std::fs::remove_dir_all(&folder).unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn the_page_sends_back_the_token_of_the_cookie_the_server_set() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    };
    let [(csrf, _), (other, _)] = names();
    let service = service();
    let page = ask(&service, ("GET", "/"), "", None, "").await;
    let [(name, token, _)] = &set(&page)[..] else { panic!("one cookie") };
    let html = std::str::from_utf8(page.body()).unwrap();
    let data = html.split("id=\"rn-data\">").nth(1).unwrap().split("</script>").next().unwrap();
    let data: serde_json::Value = serde_json::from_str(data).unwrap();

    let cookie = format!("{name}={token}");
    let first = format!("{other}=planted; {cookie}");
    let last = format!("{cookie}; {other}=planted");
    let alone = format!("{other}=planted; not-{csrf}=planted");
    // A browser lets a neighbouring site set this one, whose name begins with
    // a space that is not a plain one.
    let spaced = format!("a=b; \u{a0}{csrf}=planted");
    let beside = format!("{spaced}; {cookie}");
    let sent =
        tokens_sent(&node, &data["config"], &[&cookie, &first, &last, &alone, &spaced, &beside]);
    assert_eq!(sent, serde_json::json!([token, token, token, null, null, token]));

    let sent = sent[1].as_str().unwrap();
    let done = ask(&service, ("POST", "/_fn/double"), &first, Some(sent), "4").await;
    assert_eq!((done.status(), &done.body()[..]), (StatusCode::OK, &b"8"[..]));

    and_in_a_development_run("the_page_sends_back_the_token_of_the_cookie_the_server_set");
}
