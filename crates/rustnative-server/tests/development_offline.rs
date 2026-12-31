//! A development run says why a page is not kept for offline use (`L7-F7`).
//! One test in its own process, because it sets the environment and the log is
//! the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use rustnative_core::{Component, Event, Node};
use rustnative_server::app::{Before, turns_nobody_away};
use rustnative_server::{RequestContext, ServerApp, get};
use rustnative_web::{Head, Page};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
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

async fn page() -> Page {
    Page::new::<Hello>(Head::new("Hello", "A page."), ())
}

/// Keeps the theme of the page's reader, which is no guard.
fn theme() -> Before {
    Arc::new(|request: &mut RequestContext| {
        let dark = request.cookie("theme") == Some("dark");
        request.insert(dark);
        Ok(())
    })
}

/// What is said while each page is asked for twice.
async fn said(app: ServerApp) -> Vec<String> {
    let service = app
        .route("/", get(page).public())
        .route("/about", get(page).public())
        .route("/named", get(page).public().kept_on_device())
        .route("/text", get(|| async { "no page" }).public())
        .into_service();
    for path in ["/", "/about", "/named", "/text"].repeat(2) {
        let request = http::Request::get(path).body(Bytes::new()).unwrap();
        assert_eq!(service.handle(request, None).await.status(), 200);
    }
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    lines.drain(..).filter(|line| line.contains("offline use")).collect()
}

#[tokio::test]
async fn a_development_run_says_which_middleware_takes_a_page_out_of_offline_use() {
    rustnative_core::log::set_error_log(write);
    let app = || ServerApp::new().pwa(rustnative_web::pwa::Pwa::new("Hello"));
    // SAFETY: this process's only test; nothing else reads the environment
    // while it changes.
    unsafe { std::env::set_var("RUSTNATIVE_DEV", "0") };
    assert_eq!(said(app().before(theme())).await, Vec::<String>::new(), "no development run");
    // SAFETY: as above.
    unsafe { std::env::set_var("RUSTNATIVE_DEV", "1") };
    let (line, app_with) = (line!(), app().before(theme()));
    let lines = said(app_with).await;
    if !cfg!(debug_assertions) {
        assert_eq!(lines, [""; 0], "an optimized build tells nobody");
        return;
    }
    assert_eq!(lines.len(), 2, "once for each page: {lines:?}");
    assert!(lines[0].contains("/ is not") && lines[1].contains("/about is not"), "{lines:?}");
    for said in &lines {
        assert!(said.contains(&format!("development_offline.rs:{line}:")), "{said}");
        assert!(said.contains("turns_nobody_away") && said.contains("kept_on_device"), "{said}");
    }
    assert_eq!(said(app().before(turns_nobody_away(theme()))).await, Vec::<String>::new());
    assert_eq!(said(ServerApp::new().before(theme())).await, Vec::<String>::new(), "not offline");
}
