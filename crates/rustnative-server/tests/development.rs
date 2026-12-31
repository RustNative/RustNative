//! Development mode follows `rustnative dev`'s `RUSTNATIVE_DEV=1`, and only
//! that value: a server started with the variable set to anything else is no
//! development server (`L9-F20`), and one built with optimization never is. Its pages then say which build of
//! the run they are of. One test in its own process, because it sets the
//! environment.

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

async fn answer(path: &str) -> (u16, String) {
    // An offline-capable application writes its configuration, `dev`
    // among it, into every page.
    let service = ServerApp::new()
        .pwa(rustnative_web::pwa::Pwa::new("Hello"))
        .route("/", get(page).public())
        .into_service();
    let response = service.handle(http::Request::get(path).body(Bytes::new()).unwrap(), None).await;
    (response.status().as_u16(), String::from_utf8(response.body().to_vec()).unwrap())
}

#[tokio::test]
async fn only_rustnative_dev_1_turns_on_development_mode() {
    for (value, dev) in [("0", false), ("", false), ("1", cfg!(debug_assertions))] {
        // SAFETY: this process's only test; nothing else reads the
        // environment while it changes.
        unsafe {
            std::env::set_var("RUSTNATIVE_DEV", value);
            std::env::set_var("RUSTNATIVE_DEV_BUILD", "dev-7");
        }
        let (_, html) = answer("/").await;
        assert!(html.contains(&format!("\"dev\":{dev}")), "RUSTNATIVE_DEV={value:?}: {html}");
        // A24: by this it finds that another has taken its server's place.
        assert_eq!(html.contains("data-rn-build=\"dev-7\""), dev, "{html}");
        // And no other page can load what listens for that.
        let (status, script) = answer("/_rn/rebuild.js").await;
        assert_eq!(
            (status, script.contains("/_rn/dev")),
            if dev { (200, true) } else { (404, false) }
        );
    }
}
