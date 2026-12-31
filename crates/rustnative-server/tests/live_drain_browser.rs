//! Where a live part of a page goes when its server drains, in a real browser:
//! to another path of the page's own server, and nowhere else, whatever the
//! page's content policy lets a script do.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::io::ErrorKind;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use http::HeaderValue;
use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_server::auth::session::Sealer;
use rustnative_server::config::Secret;
use rustnative_server::{MethodRouter, RequestContext, Response, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::{Page as Tab, browser_or_skip};
use serde_json::{Value, json};

/// How often its button was pressed, which is its state.
struct Tally {
    count: u64,
    state: Option<Value>,
}

impl Component for Tally {
    type Props = Option<Value>;
    type Message = ();
    fn new(state: Option<Value>) -> Self {
        Self { count: state.as_ref().and_then(Value::as_u64).unwrap_or(0), state }
    }
    fn props(&self) -> &Option<Value> {
        &self.state
    }
    fn set_props(&mut self, _: Option<Value>) {}
    fn view(&self) -> Node {
        let count = Node::label("count", self.count.to_string());
        Node::column("tally", [count, Node::button("add", "Add")])
    }
    fn update(&mut self, event: Event) {
        self.count += u64::from(matches!(event, Event::Click { .. }));
    }
    fn inspect(&self) -> Option<Value> {
        Some(json!(self.count))
    }
}

struct Tallies;

impl LiveApp for Tallies {
    type Root = Tally;
    fn root(&self, state: Option<Value>) -> Tally {
        Tally::new(state)
    }
}

struct Around;

impl Component for Around {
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
        Node::column("around", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::server("/live", None);
        context.child_with_props::<Live<Tally>, _>("live", props, Live::new)
    }
    fn update(&mut self, _: Event) {}
}

fn instance() -> Arc<LiveServer<Tallies>> {
    let live = LiveServer::new(Tallies, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    live.seal_snapshots(Sealer::new(&Secret::new([7; 32])), Duration::from_secs(120));
    live
}

/// The address of a page with a live part, whose policy is `policy` or, with
/// none, the framework's; and the instances at `/live` and at `/next`.
fn serve(policy: Option<&'static str>) -> (String, [Arc<LiveServer<Tallies>>; 2]) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let page = || async {
        let head = Head::new("Tally", "A live part whose server drains.");
        Page::new::<Around>(head, ()).lang("en")
    };
    let own = move |_: &RequestContext, response: &mut Response| {
        if let Some(policy) = policy {
            let policy = HeaderValue::from_static(policy);
            response.headers_mut().insert("content-security-policy", policy);
        }
    };
    let lives = [instance(), instance()];
    let app = ServerApp::new().after(Arc::new(own)).route("/", get(page).public());
    let app = lives[0].mount::<()>(app, "/live", MethodRouter::public);
    let app = lives[1].mount::<()>(app, "/next", MethodRouter::public);
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    (format!("localhost:{port}"), lives)
}

const WAIT: Duration = Duration::from_secs(20);

/// Waits until `done` in the page, or fails with what the page has.
fn wait(tab: &Tab, done: &str) {
    if let Err(error) = tab.wait_until(done, WAIT) {
        let has = tab.eval("[asked, count(), document.body.textContent]");
        panic!("{done}: {error}: {has:?}: {:?}", tab.console());
    }
}

/// Opens the page at `host` and presses its button once. The page notes in
/// `asked` where it goes from then on.
fn begun(tab: &Tab, host: &str) {
    tab.goto(&format!("http://{host}/")).unwrap();
    tab.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    tab.eval(
        "(() => { const Socket = WebSocket; globalThis.asked = []; \
           globalThis.WebSocket = class extends Socket { \
             constructor(url) { asked.push(new URL(url).host + new URL(url).pathname); super(url); } }; \
           globalThis.count = () => document.querySelector('[id$=\"count\"]').textContent; \
           document.querySelector('[id$=\"add\"]').click(); return 0; })()",
    )
    .unwrap();
    wait(tab, "count() === '1'");
}

// The page followed a drain to whatever address it named. The framework's own
// policy keeps a browser from it, where the page had no connection any more;
// an application's may not.
#[test]
fn a_page_takes_its_session_to_no_other_server_whatever_its_policy() {
    let name = "a_page_takes_its_session_to_no_other_server_whatever_its_policy";
    let Some(browser) = browser_or_skip(name) else { return };
    // The framework's, one of an application that says nothing of
    // connections, and none.
    for policy in [None, Some("object-src 'none'; base-uri 'none'"), Some("")] {
        let (host, [live, _next]) = serve(policy);
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let tab = browser.page().unwrap();
        begun(&tab, &host);
        let has = "fetch(location.href).then((it) => it.headers.get('content-security-policy'))";
        let has = tab.eval(has).unwrap();
        assert_eq!(policy.map(Value::from).filter(|own| *own != has), None, "the page has {has}");
        let there = format!("ws://localhost:{}/new", other.local_addr().unwrap().port());
        // Its operator took it for one of theirs.
        live.instances([there.clone()]).unwrap();
        live.drain(&there, Duration::ZERO).unwrap();
        // It asks again, and later each time.
        wait(&tab, "asked.length >= 3");
        let heard = other.accept();
        let asked = tab.eval("[...new Set(asked)]").unwrap();
        assert!(
            matches!(&heard, Err(error) if error.kind() == ErrorKind::WouldBlock),
            "{policy:?}: the other server was asked: {asked}"
        );
        assert_eq!(asked, json!([format!("{host}/live")]), "{policy:?}");
        assert_eq!(tab.eval("count()").unwrap(), json!("1"), "what was shown stays");
    }
}

#[test]
fn a_page_goes_on_at_another_path_of_its_own_server() {
    let Some(browser) = browser_or_skip("a_page_goes_on_at_another_path_of_its_own_server") else {
        return;
    };
    let (host, [live, next]) = serve(None);
    let tab = browser.page().unwrap();
    begun(&tab, &host);
    // By whatever scheme: the page has its own.
    live.instances([format!("wss://{host}")]).unwrap();
    live.drain(&format!("wss://{host}/next?of=2"), Duration::ZERO).unwrap();
    // A session is of the page's address, so another path begins one anew.
    wait(&tab, "count() === '0'");
    tab.eval("document.querySelector('[id$=\"add\"]').click()").unwrap();
    wait(&tab, "count() === '1'");
    assert_eq!(tab.eval("asked").unwrap(), json!([format!("{host}/next")]));
    assert_eq!(next.sessions(), 1);
    let ends = async {
        while live.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    runtime
        .block_on(async { tokio::time::timeout(WAIT, ends).await })
        .expect("the old connection goes on");
}
