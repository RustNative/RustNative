//! A development run says what a handler set on its page and is not sent. One
//! test in its own process, because it sets the environment and the log is the
//! process's.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::sync::{Mutex, PoisonError};

use bytes::Bytes;
use http::HeaderValue;
use rustnative_core::{Component, Event, Node};
use rustnative_server::{IntoResponse, ServerApp, ServerError, get};
use rustnative_web::{Head, Page};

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

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// What the log says of the headers and the status of the page at `path`.
async fn said(path: &'static str, headers: &'static [(&'static str, &'static str)]) -> Vec<String> {
    let page = move || async move {
        let page = Page::new::<Hello>(Head::new("Hello", "A page."), ());
        let page = if path == "/no-status" { page.status(1000) } else { page };
        let mut response = page.into_response();
        for (name, value) in headers {
            response.headers_mut().append(*name, HeaderValue::from_static(value));
        }
        response
    };
    let service = ServerApp::new().route(path, get(page).public()).into_service();
    let request = http::Request::get(path).body(Bytes::new()).unwrap();
    assert_eq!(service.handle(request, None).await.status(), 200);
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    lines.iter().filter(|line| line.contains(path)).cloned().collect()
}

#[tokio::test]
async fn a_development_run_says_what_of_a_handlers_headers_is_not_sent() {
    rustnative_core::log::set_error_log(write);
    let lost = &[
        ("cache-control", "public"),
        ("cdn-cache-control", "public"),
        ("surrogate-control", "max-age=60"),
        ("edge-control", "max-age=60"),
        ("x-accel-expires", "60"),
        ("expires", "Thu, 31 Dec 2099 23:59:59 GMT"),
        ("content-length", "3"),
        ("x-rn-offline", "keep"),
    ];
    assert_eq!(said("/no-development-run", lost).await, Vec::<String>::new());
    // SAFETY: this process's only test; nothing else reads the environment
    // while it changes.
    unsafe { std::env::set_var("RUSTNATIVE_DEV", "1") };
    let lines = said("/lost", lost).await;
    if !cfg!(debug_assertions) {
        assert_eq!(lines, [""; 0], "an optimized build tells nobody");
        return;
    }
    assert_eq!(lines.len(), 1, "{lines:?}");
    for (name, _) in lost {
        assert!(lines[0].contains(&format!(" {name}")), "{lines:?}");
    }
    // What says no more than the page does is no loss.
    let same = &[
        ("cache-control", "private, max-age=0"),
        ("content-type", "text/html; charset=utf-8"),
        ("expires", "0"),
        ("x-accel-expires", "0"),
        ("set-cookie", "cart=7"),
    ];
    assert_eq!(said("/same", same).await, Vec::<String>::new());
    // An error keeps what the handler set, but for what gives it to others.
    let error = || async {
        let mut response = ServerError::not_found().into_response();
        response.headers_mut().insert("cache-control", HeaderValue::from_static("public"));
        response.headers_mut().insert("x-own", HeaderValue::from_static("its own"));
        response
    };
    let service = ServerApp::new().route("/error", get(error).public()).into_service();
    let request = http::Request::get("/error").body(Bytes::new()).unwrap();
    assert_eq!(service.handle(request, None).await.status(), 404);
    said("/no-status", &[]).await;
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    let told = lines.iter().filter(|line| line.contains("status is 1000")).count();
    assert_eq!(told, 1, "{lines:?}");
    let told: Vec<_> = lines.iter().filter(|line| line.contains("/error")).collect();
    assert_eq!(told.len(), 1, "{lines:?}");
    assert!(told[0].contains(" cache-control ") && !told[0].contains("x-own"), "{told:?}");
}
