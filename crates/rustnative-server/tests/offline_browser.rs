//! Offline applications in a real browser (`PLAN.md` Web milestone I): the
//! service worker installs and controls the page; with the network gone, a
//! visited page and its island still load and work; a server call made
//! offline is delivered once the network is back, and only once; a new
//! build is announced and applied with the island's state kept; and the
//! manifest is valid.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::must_use_candidate,
    clippy::semicolon_if_nothing_returned,
    clippy::unused_async,
    clippy::assigning_clones,
    missing_docs,
    reason = "tests, with client logic written as an application would"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_server::auth::PRINCIPAL_KEY;
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::config::Secret;
use rustnative_server::functions::{server_fn, server_fn_with};
use rustnative_server::{AppService, Path, RequestContext, ServerApp, ServerError, get};
use rustnative_web::pwa::Pwa;
use rustnative_web::{Client, Head, Page};
use rustnative_web_testing::browser_or_skip;

#[rustnative_web::client]
pub mod sender {
    use rustnative_core::server_fn::{ServerFn, ServerFnError};
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    pub struct Record;
    impl ServerFn for Record {
        const PATH: &'static str = "record";
        type Input = i32;
        type Output = i32;
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Sender {
        pub count: i32,
        pub sent: String,
    }

    pub enum Msg {
        Sent(Result<i32, ServerFnError>),
    }

    impl Sender {
        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            match event {
                Event::Click { target } if target == NodeId::from_key("add") => self.count += 1,
                Event::Click { target } if target == NodeId::from_key("send") => {
                    fx.call::<Record>(self.count, Msg::Sent)
                }
                _ => {}
            }
        }

        pub fn message(&mut self, message: Msg, fx: &mut Effects<Msg>) {
            let _ = fx;
            match message {
                Msg::Sent(Ok(count)) => self.sent = format!("ok {count}"),
                Msg::Sent(Err(_)) => self.sent = "failed".to_owned(),
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "sender",
                [
                    Node::label("count", format!("{}", self.count)),
                    Node::button("add", "Add"),
                    Node::button("send", "Send"),
                    Node::label("sent", self.sent.clone()),
                ],
            )
        }
    }
}

struct Home;

impl Component for Home {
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
        Node::column("home", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<sender::Sender>, _>(
            "sender",
            sender::Sender::default(),
            Client::new,
        );
        Node::column("home", [Node::label("title", "Offline"), island])
    }
}

async fn home() -> Page {
    Page::new::<Home>(
        Head::new("Offline", "A page served to a real browser by the offline tests."),
        (),
    )
    .lang("en")
}

fn serve(delivered: Arc<AtomicUsize>) -> (String, AppService) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let service = ServerApp::new()
        .route("/", get(home).public())
        .function::<sender::Record>(
            server_fn::<sender::Record, _, _>(move |count: i32| {
                let delivered = Arc::clone(&delivered);
                async move {
                    delivered.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ServerError>(count)
                }
            })
            .public(),
        )
        .pwa(Pwa::new("Offline test").short_name("Offline"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = service.clone();
    std::thread::spawn(move || runtime.block_on(served.serve(listener, std::future::pending())));
    (format!("http://localhost:{port}"), service)
}

const WAIT: Duration = Duration::from_secs(20);

fn rt() -> String {
    format!("import('{}')", rustnative_web::runtime::runtime_url("/_rn/"))
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_offline_application_in_a_browser() {
    let Some(browser) = browser_or_skip("an_offline_application_in_a_browser") else { return };
    let delivered = Arc::new(AtomicUsize::new(0));
    let (origin, service) = serve(Arc::clone(&delivered));
    let rt = rt();

    // The worker installs and takes the page.
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    // A visit it controls: the page is kept for offline use.
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();

    // Offline: the page and its island still load and work.
    page.set_offline_everywhere(true).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.click("#i0-add").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();

    // A server call made offline waits in the queue.
    page.click("#i0-send").unwrap();
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    assert_eq!(delivered.load(Ordering::SeqCst), 0);

    // Online again: delivered, once.
    page.set_offline_everywhere(false).unwrap();
    wait_for("the queued call", || delivered.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(delivered.load(Ordering::SeqCst), 1, "delivered once");

    // A new build: announced, and applied with the island's state kept.
    service.set_version("build-2");
    page.eval(&format!("(async () => {{ await (await {rt}).checkUpdate(); }})()")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-update')", WAIT).unwrap();
    page.eval("window.beforeUpdate = true").unwrap();
    assert_eq!(page.eval(&format!("(async () => (await {rt}).applyUpdate())()")).unwrap(), true);
    page.wait_until("window.beforeUpdate === undefined && document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.wait_until("document.getElementById('i0-count')?.textContent === '1'", WAIT).unwrap();

    // The manifest.
    let manifest = page.call("Page.getAppManifest", serde_json::json!({})).unwrap();
    assert!(manifest["url"].as_str().unwrap().ends_with("/manifest.webmanifest"), "{manifest}");
    assert_eq!(manifest["errors"], serde_json::json!([]), "{manifest}");
    assert!(manifest["data"].as_str().unwrap().contains("Offline test"), "{manifest}");
    let console = page.console();
    assert!(
        console
            .iter()
            .all(|line| !line.contains("rn:mismatch") && !line.contains("Content Security Policy")),
        "{console:?}"
    );
}

// ------------------------------------------------- deferred writes ----
// `L7-F6` (indicators U30, U33): a queued call carries an idempotency key,
// the owner it was queued under, and an expiry.

/// What the server saw of the `record` calls.
#[derive(Default)]
struct Seen {
    /// Requests that reached the server, run or not.
    attempts: AtomicUsize,
    /// Calls the function ran, by who was signed in.
    ran: Mutex<Vec<String>>,
}

async fn sign_in(Path(name): Path<String>, session: Session) -> &'static str {
    session.set(PRINCIPAL_KEY, &name);
    "signed in"
}

/// An application with sessions whose `record` function waits `hold` the
/// first time it runs, after its effect, before answering.
fn serve_signed(seen: Arc<Seen>, hold: Duration) -> (String, AppService) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    let counted = Arc::clone(&seen);
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Arc::new(move |request: &mut RequestContext| {
            if request.path().ends_with("/record") {
                counted.attempts.fetch_add(1, Ordering::SeqCst);
            }
            Ok::<(), ServerError>(())
        }))
        .route("/", get(home).public())
        .route("/sign-in/:name", get(sign_in).public())
        .function::<sender::Record>(
            server_fn_with::<sender::Record, Session, _, _>(move |count: i32, session: Session| {
                let seen = Arc::clone(&seen);
                async move {
                    let who = session.get::<String>(PRINCIPAL_KEY).unwrap_or_default();
                    let first = {
                        let mut ran = seen.ran.lock().unwrap();
                        ran.push(who);
                        ran.len() == 1
                    };
                    if first {
                        tokio::time::sleep(hold).await;
                    }
                    Ok::<_, ServerError>(count)
                }
            })
            .public(),
        )
        .pwa(Pwa::new("Offline test").short_name("Offline"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = service.clone();
    std::thread::spawn(move || runtime.block_on(served.serve(listener, std::future::pending())));
    (format!("http://localhost:{port}"), service)
}

/// A proxy in front of `upstream`: the browser's network. Cutting it
/// closes every connection open now, as a network that drops while an
/// answer is on its way; later connections pass again.
struct Proxy {
    port: u16,
    open: Arc<Mutex<Vec<std::net::TcpStream>>>,
}

impl Proxy {
    fn start(upstream: u16) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let open: Arc<Mutex<Vec<std::net::TcpStream>>> = Arc::default();
        let kept = Arc::clone(&open);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(server) = std::net::TcpStream::connect(("127.0.0.1", upstream)) else {
                    continue;
                };
                kept.lock()
                    .unwrap()
                    .extend([client.try_clone().unwrap(), server.try_clone().unwrap()]);
                let (mut client_in, mut server_out) =
                    (client.try_clone().unwrap(), server.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut client_in, &mut server_out);
                    let _ = server_out.shutdown(std::net::Shutdown::Write);
                });
                let (mut server_in, mut client_out) = (server, client);
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut server_in, &mut client_out);
                    let _ = client_out.shutdown(std::net::Shutdown::Write);
                });
            }
        });
        Self { port, open }
    }

    fn cut(&self) {
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// How many calls wait in the service worker's queue.
fn queued(page: &rustnative_web_testing::Page) -> i64 {
    page.eval(
        "new Promise((resolve) => { const open = indexedDB.open('rn-sw'); open.onsuccess = () => { \
           const db = open.result; if (!db.objectStoreNames.contains('calls')) { db.close(); resolve(0); return; } \
           const count = db.transaction('calls').objectStore('calls').count(); \
           count.onsuccess = () => { db.close(); resolve(count.result); }; }; })",
    )
    .unwrap()
    .as_i64()
    .unwrap()
}

/// Signs in as `name` and has the worker control the page.
fn controlled_as(page: &rustnative_web_testing::Page, origin: &str, name: &str) {
    page.goto(&format!("{origin}/sign-in/{name}")).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
}

#[test]
fn a_call_queued_by_one_person_never_runs_for_the_next() {
    // U33: Alice queues a call offline; Bob signs in on the same browser
    // before the network is back (the reproduction of verify12
    // `sw_replay`, where it ran as Bob).
    let Some(browser) = browser_or_skip("a_call_queued_by_one_person_never_runs_for_the_next")
    else {
        return;
    };
    let seen = Arc::new(Seen::default());
    let (origin, service) = serve_signed(Arc::clone(&seen), Duration::ZERO);
    let page = browser.page().unwrap();
    controlled_as(&page, &origin, "alice");

    page.set_offline_everywhere(true).unwrap();
    page.click("#i0-send").unwrap();
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    assert_eq!(queued(&page), 1, "queued under Alice");

    // Bob signs in (his session cookie replaces Alice's), still offline.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let request = http::Request::get("/sign-in/bob").body(bytes::Bytes::new()).unwrap();
    let response = runtime.block_on(service.handle(request, None));
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-session="))
        .and_then(|value| value.split(';').next())
        .unwrap()
        .to_owned();
    page.call(
        "Network.setCookie",
        serde_json::json!({ "name": "__Host-session", "value": cookie, "url": format!("{origin}/"),
                            "path": "/", "secure": true, "httpOnly": true }),
    )
    .unwrap();

    // The network comes back: the call is refused unrun, and dropped.
    page.set_offline_everywhere(false).unwrap();
    let deadline = Instant::now() + WAIT;
    while queued(&page) > 0 {
        assert!(Instant::now() < deadline, "the queue was never settled");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), Vec::<String>::new(), "nothing ran for Bob");
}

#[test]
fn a_call_whose_answer_was_lost_runs_once() {
    // U30: the call reaches the server and runs; the network drops before
    // the answer arrives, so the worker queues it and sends it again.
    let Some(browser) = browser_or_skip("a_call_whose_answer_was_lost_runs_once") else { return };
    let seen = Arc::new(Seen::default());
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::from_secs(3));
    let port: u16 = origin.rsplit(':').next().unwrap().parse().unwrap();
    let proxy = Proxy::start(port);
    let origin = format!("http://localhost:{}", proxy.port);
    let page = browser.page().unwrap();
    controlled_as(&page, &origin, "alice");

    page.click("#i0-send").unwrap();
    wait_for("the call to run", || !seen.ran.lock().unwrap().is_empty());
    proxy.cut();
    // The answer is lost: the worker queues the call (and Background Sync
    // may deliver it at once).
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();

    // The page asks the worker to deliver what waits when it loads.
    page.goto(&format!("{origin}/")).unwrap();
    wait_for("the second attempt", || seen.attempts.load(Ordering::SeqCst) == 2);
    let deadline = Instant::now() + WAIT;
    while queued(&page) > 0 {
        assert!(Instant::now() < deadline, "the queue was never settled");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "one effect");
}
