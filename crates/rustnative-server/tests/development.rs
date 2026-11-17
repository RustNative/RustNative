//! Development mode follows `rustnative dev`'s `RUSTNATIVE_DEV=1`, and only
//! that value: a release server started with the variable set to anything
//! else stays a release server (`L9-F20`). One test in its own process,
//! because it sets the environment.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use bytes::Bytes;
use rustnative_core::{Component, Event, Node};
use rustnative_server::{ServerApp, get};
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

async fn page() -> Page {
    Page::new::<Hello>(Head::new("Hello", "A page."), ())
}

async fn rendered() -> String {
    // An offline-capable application writes its configuration, `dev`
    // among it, into every page.
    let service = ServerApp::new()
        .pwa(rustnative_web::pwa::Pwa::new("Hello"))
        .route("/", get(page).public())
        .into_service();
    let response = service.handle(http::Request::get("/").body(Bytes::new()).unwrap(), None).await;
    String::from_utf8(response.body().to_vec()).unwrap()
}

#[tokio::test]
async fn only_rustnative_dev_1_turns_on_development_mode() {
    for (value, dev) in [("0", false), ("", false), ("1", true)] {
        // SAFETY: this process's only test; nothing else reads the
        // environment while it changes.
        unsafe { std::env::set_var("RUSTNATIVE_DEV", value) };
        let html = rendered().await;
        assert!(html.contains(&format!("\"dev\":{dev}")), "RUSTNATIVE_DEV={value:?}: {html}");
    }
}
