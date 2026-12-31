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

use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustnative_core::{Component, ComponentContext, Event, Node, classes};
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::auth::{Authentication, PRINCIPAL_KEY, Policy};
use rustnative_server::config::Secret;
use rustnative_server::functions::{server_fn, server_fn_with};
use rustnative_server::{
    AppService, Path, Redirect, RequestContext, Security, ServerApp, ServerError, get, post,
};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::pwa::Pwa;
use rustnative_web::{Client, Head, Page};
use rustnative_web_testing::{
    browser_or_skip, browser_with_or_skip, ran_as_a_development_run_in_safari,
};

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

/// A page whose island keeps its state (`persist`).
struct Kept;

impl Component for Kept {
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
        Node::column("kept", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<sender::Sender, true>, _>(
            "sender",
            sender::Sender::default(),
            Client::new,
        );
        Node::column("kept", [island])
    }
}

/// A page with a style of its own.
struct Tinted;

impl Component for Tinted {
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
        Node::column("tinted", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<sender::Sender>, _>(
            "sender",
            sender::Sender::default(),
            Client::new,
        );
        let tint = Node::label("tint", "Tinted").with_class(classes!("bg-blue-500"));
        Node::column("tinted", [tint, island])
    }
}

async fn kept() -> Page {
    Page::new::<Kept>(Head::new("Kept", "A page whose island keeps its state."), ()).lang("en")
}

async fn tinted() -> Page {
    Page::new::<Tinted>(Head::new("Tinted", "A page with a style of its own."), ()).lang("en")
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
        .route("/about", get(tinted).public())
        .route("/other", get(home).public())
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
        .pwa(Pwa::new("Offline test").short_name("Offline").precache("/about"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = service.clone();
    std::thread::spawn(move || runtime.block_on(served.serve(listener, std::future::pending())));
    (format!("http://localhost:{port}"), service)
}

/// The body of `path` at `origin`, asked for without a browser.
fn body_of(origin: &str, path: &str) -> String {
    let port = origin.strip_prefix("http://localhost:").unwrap();
    let mut stream = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
    body.to_owned()
}

const WAIT: Duration = Duration::from_secs(20);

/// The browser tests of this file run one at a time: several browsers
/// emulating the network for their service workers at once interfere.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn rt() -> String {
    format!("import('{}')", rustnative_web::runtime::runtime_url("/_rn/"))
}

/// Lets real time pass: the browser and its service worker run on the
/// wall clock, and a test can only wait for them, never advance them. The
/// one place this file reads the clock (`tools/ratchets`).
fn pause(time: Duration) {
    std::thread::sleep(time);
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    wait_within(what, WAIT, condition);
}

fn wait_within(what: &str, within: Duration, condition: impl Fn() -> bool) {
    assert!(comes_within(within, condition), "timed out waiting for {what}");
}

/// Whether `condition` holds within about `within`, asked every 50 ms.
fn comes_within(within: Duration, condition: impl Fn() -> bool) -> bool {
    const POLL: Duration = Duration::from_millis(50);
    for _ in 0..within.as_millis() / POLL.as_millis() {
        if condition() {
            return true;
        }
        pause(POLL);
    }
    condition()
}

#[test]
fn an_offline_application_in_a_browser() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "an_offline_application_in_a_browser",
        &["Page.getAppManifest", "Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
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
    pause(Duration::from_millis(1500));
    assert_eq!(delivered.load(Ordering::SeqCst), 1, "delivered once");

    // A new build: announced, and applied with the island's state kept.
    service.set_version("build-2");
    page.eval(&format!("(async () => {{ await (await {rt}).checkUpdate(); }})()")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-update')", WAIT).unwrap();
    page.eval("window.beforeUpdate = true").unwrap();
    assert_eq!(page.eval(&format!("(async () => (await {rt}).applyUpdate())()")).unwrap(), true);
    // The reload's new document has no root element for a moment.
    page.wait_until("window.beforeUpdate === undefined && document.documentElement?.hasAttribute('data-rn-ready') === true", WAIT).unwrap();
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

// A browser may refuse a site all storage: a full disk, a private window's
// limits, a Safari that has lost its folder. The worker cannot keep the
// runtime then, so it does not install, and it promises nothing it cannot
// hold; the application goes on online as one without a worker.
#[test]
fn an_application_whose_storage_is_refused_works_online_without_a_worker() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "an_application_whose_storage_is_refused_works_online_without_a_worker",
        &["Storage.overrideQuotaForOrigin"],
    ) else {
        return;
    };
    let delivered = Arc::new(AtomicUsize::new(0));
    let (origin, _service) = serve(Arc::clone(&delivered));
    let page = browser.page().unwrap();
    page.call(
        "Storage.overrideQuotaForOrigin",
        serde_json::json!({ "origin": origin, "quotaSize": 1 }),
    )
    .unwrap();
    for visit in 1..=2 {
        page.goto(&format!("{origin}/")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        // The page's own registration, or the same once more: how it ends.
        let ended = page
            .eval(
                "(async () => { \
                   const found = await navigator.serviceWorker.register('/_rn/sw.js', { scope: '/' }); \
                   const worker = found.installing ?? found.waiting ?? found.active; \
                   while (worker && !['activated', 'redundant'].includes(worker.state)) \
                     await new Promise((resolve) => worker.addEventListener('statechange', resolve, { once: true })); \
                   return `${worker?.state} ${navigator.serviceWorker.controller}`; })()",
            )
            .unwrap();
        assert_eq!(ended, "redundant null", "visit {visit}");
        page.click("#i0-add").unwrap();
        page.click("#i0-send").unwrap();
        page.wait_until("document.getElementById('i0-sent').textContent === 'ok 1'", WAIT).unwrap();
        assert_eq!(delivered.load(Ordering::SeqCst), visit, "delivered at once");
    }
    let console = page.console();
    let told: Vec<_> = console
        .iter()
        // Edge asks for an icon that no page here names.
        .filter(|line| line.starts_with("error") && !line.ends_with("/favicon.ico)"))
        .collect();
    assert!(told.is_empty(), "nobody is told of an error: {told:?}");
}

// L7-F24
#[test]
fn the_start_page_and_the_precached_ones_open_offline_without_a_visit() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "the_start_page_and_the_precached_ones_open_offline_without_a_visit",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let (origin, _service) = serve(Arc::default());
    let page = browser.page().unwrap();
    // The worker installs from another page.
    page.goto(&format!("{origin}/other")).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    // The first page through the worker says who is there: they stay.
    page.goto(&format!("{origin}/other?again")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.set_offline_everywhere(true).unwrap();
    let text = |path: &str| {
        page.goto(&format!("{origin}{path}")).unwrap();
        page.eval("document.body.textContent").unwrap().as_str().unwrap().to_owned()
    };
    assert!(text("/").contains("Send"), "the start page");
    assert!(text("/about").contains("Tinted"), "the precached page");
    assert!(text("/other").contains("You are offline"), "a page the worker never saw");
}

// L7-F24, L7-F7: the pages kept at install are the first person's too; the
// next one to sign in has them anew, and meets none the first one visited.
#[test]
fn the_next_person_meets_no_page_that_was_kept_for_the_first() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "the_next_person_meets_no_page_that_was_kept_for_the_first",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let (origin, _service) = serve_signed(Arc::default(), Duration::ZERO);
    let page = browser.page().unwrap();
    let offline = |paths: [&str; 3]| {
        page.set_offline_everywhere(true).unwrap();
        let shown = paths.map(|path| {
            page.goto(&format!("{origin}{path}")).unwrap();
            let text = page.eval("document.body.textContent").unwrap();
            !text.as_str().unwrap().contains("You are offline")
        });
        page.set_offline_everywhere(false).unwrap();
        shown
    };
    controlled_as(&page, &origin, "alice");
    page.goto(&format!("{origin}/visited")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    assert_eq!(offline(["/", "/tinted", "/visited"]), [true; 3], "Alice's");

    let marked = "caches.match('/tinted').then((kept) => kept?.headers.get('x-rn-owner') ?? '')";
    let of_alice = page.eval(marked).unwrap();
    controlled_as(&page, &origin, "bob");
    page.wait_until(&format!("{marked}.then((of) => of && of !== {of_alice})"), WAIT).unwrap();
    assert_eq!(offline(["/", "/tinted", "/visited"]), [true, true, false], "Bob's");
}

/// Signs in and answers with a page, as a form does that does not redirect.
async fn enter(Path(name): Path<String>, session: Session) -> Page {
    session.set(PRINCIPAL_KEY, &name);
    kept().await
}

/// Follows a link to `path`, which the runtime does without loading the page
/// whole.
fn follow(page: &rustnative_web_testing::Page, path: &str) {
    page.eval(&format!(
        "(document.body.insertAdjacentHTML('beforeend', '<a id=\"to\" href=\"{path}\">to</a>'), \
          document.getElementById('to').click(), true)"
    ))
    .unwrap();
}

struct AliceAlone;

impl Policy<String> for AliceAlone {
    const NAME: &'static str = "alice";
    fn allows(principal: &String, _: &RequestContext) -> Result<bool, ServerError> {
        Ok(principal == "alice")
    }
}

/// An application with pages for Alice alone, whose handlers read nothing
/// personal: the start page, one the worker installs, one that is only visited,
/// and one with the word that keeps it.
fn serve_guarded_pages() -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    let alices = || get(tinted).authorized::<String, AliceAlone>();
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().middleware())
        .route("/sign-in/:name", get(sign_in).public())
        .route("/sign-out", get(sign_out).public())
        .route("/lobby", get(home).public())
        .route("/kept", get(kept).public())
        .route("/start", alices())
        .route("/installed", alices())
        .route("/visited", alices())
        .route("/named", alices().kept_on_device())
        .pwa(Pwa::new("Guarded").start_url("/start").precache("/installed").precache("/named"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || runtime.block_on(service.serve(listener, std::future::pending())));
    format!("http://localhost:{port}")
}

// L7-F7: a page behind a guard whose handler read nothing personal was kept,
// and each time the worker was late to hear who is there, somebody who may
// not open it was shown it offline. What is not there cannot be shown.
#[test]
fn a_page_behind_a_guard_is_offline_only_where_its_route_says_so() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_behind_a_guard_is_offline_only_where_its_route_says_so",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let origin = serve_guarded_pages();

    let page = browser.page().unwrap();
    let open = |path: &str| {
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    };
    let kept = |path: &str| format!("caches.match('{path}').then(Boolean)");
    let offline = || {
        page.set_offline_everywhere(true).unwrap();
        let shown = ["/lobby", "/named", "/start", "/installed", "/visited"].map(|path| {
            page.goto(&format!("{origin}{path}")).unwrap();
            let text = page.eval("document.body.textContent").unwrap();
            !text.as_str().unwrap().contains("You are offline")
        });
        page.set_offline_everywhere(false).unwrap();
        shown
    };
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    open("/lobby");
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    for path in ["/lobby", "/start", "/installed", "/visited", "/named"] {
        open(path);
    }
    page.wait_until(&kept("/named"), WAIT).unwrap();
    assert_eq!(offline(), [true, true, false, false, false], "Alice's");

    page.goto(&format!("{origin}/sign-in/bob")).unwrap();
    open("/lobby");
    page.wait_until(&format!("{}.then((is) => !is)", kept("/named")), WAIT).unwrap();
    page.wait_until(&kept("/lobby"), WAIT).unwrap();
    assert_eq!(offline(), [true, false, false, false, false], "Bob's");
}

// L7-F7, found by a review: a session ended, its person was refused online,
// and the refusal did not say that nobody is there any more. So without a
// network the page they had just been refused was shown, and what they had put
// into an island of another.
#[test]
fn a_page_is_not_shown_offline_after_a_refusal_or_a_sign_out() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_is_not_shown_offline_after_a_refusal_or_a_sign_out",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let page = browser.page().unwrap();
    for refused in [true, false] {
        let origin = serve_guarded_pages();
        let open = |path: &str| {
            page.goto(&format!("{origin}{path}")).unwrap();
            page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT)
                .unwrap();
        };
        page.goto(&format!("{origin}/sign-in/alice")).unwrap();
        open("/lobby");
        page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
        open("/named");
        open("/kept");
        page.click("#i0-add").unwrap();
        page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
        for path in ["/named", "/kept"] {
            page.wait_until(&format!("caches.match('{path}').then(Boolean)"), WAIT).unwrap();
        }

        let (last, says) = if refused {
            // As when it ends by its age: nothing says so before the refusal.
            page.call("Network.clearBrowserCookies", serde_json::json!({})).unwrap();
            ("/named", "Unauthorized")
        } else {
            ("/sign-out", "signed out")
        };
        page.goto(&format!("{origin}{last}")).unwrap();
        let text = page.eval("document.body.textContent").unwrap();
        assert!(text.as_str().unwrap().contains(says), "{text}");

        page.set_offline_everywhere(true).unwrap();
        for path in ["/named", "/kept"] {
            page.goto(&format!("{origin}{path}")).unwrap();
            let text = page.eval("document.body.textContent").unwrap();
            assert!(text.as_str().unwrap().contains("You are offline"), "{last}, {path}: {text}");
        }
        page.set_offline_everywhere(false).unwrap();
    }
}

/// How many requests have come for a page that a gate holds back.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// An application with a page for Alice alone, which its route keeps on the
/// device, and one that `gate` holds back, and the worker's install with it.
/// It listens at `port` (0: any), and until the sender is dropped.
fn serve_guarded(
    gate: Arc<tokio::sync::Semaphore>,
    port: u16,
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    let held = move || {
        let gate = Arc::clone(&gate);
        async move {
            HELD.fetch_add(1, Ordering::SeqCst);
            drop(gate.acquire().await);
            home().await
        }
    };
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .before(Authentication::<String>::sessions().middleware())
        .route("/", get(home).public())
        .route("/sign-in/:name", get(sign_in).public())
        .route("/sign-out", get(sign_out).public())
        .route("/enter/:name", post(enter).csrf_exempt().public())
        .route("/kept", get(kept).public())
        .route("/figures", get(tinted).authorized::<String, AliceAlone>().kept_on_device())
        .route("/held", get(held).public())
        .pwa(Pwa::new("Guarded").precache("/figures").precache("/kept").precache("/held"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", port))).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (up, down) = tokio::sync::oneshot::channel::<()>();
    let until = async move { drop(down.await) };
    std::thread::spawn(move || runtime.block_on(service.serve(listener, until)));
    (format!("http://localhost:{port}"), up)
}

// L7-F7, found by its review: Bob signs in while the worker installs, with
// Alice's pages fetched already. He was shown them without a network, also the
// one he may not open.
#[test]
fn who_signs_in_while_the_worker_installs_is_shown_no_page_of_the_one_before() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "who_signs_in_while_the_worker_installs_is_shown_no_page_of_the_one_before",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let page = browser.page().unwrap();
    let controlled = "navigator.serviceWorker.controller !== null";
    let ready = || {
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    };
    for loads_a_page in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (origin, _up) = serve_guarded(Arc::clone(&gate), 0);
        page.goto(&format!("{origin}/sign-in/alice")).unwrap();
        page.goto(&format!("{origin}/kept")).unwrap();
        ready();
        page.click("#i0-add").unwrap();
        page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
        // The page behind the guard is kept: its route says so.
        page.wait_until("caches.match('/figures').then(Boolean)", WAIT).unwrap();
        page.wait_until("caches.match('/kept').then(Boolean)", WAIT).unwrap();

        page.goto(&format!("{origin}/sign-in/bob")).unwrap();
        if loads_a_page {
            page.goto(&format!("{origin}/")).unwrap();
            ready();
        }
        assert_eq!(page.eval("fetch('/figures').then((it) => it.status)").unwrap(), 403);
        assert_eq!(page.eval(controlled).unwrap(), false, "it still installs");
        gate.add_permits(1);
        page.wait_until(controlled, WAIT).unwrap();

        page.set_offline_everywhere(true).unwrap();
        for path in ["/figures", "/kept"] {
            page.goto(&format!("{origin}{path}")).unwrap();
            let text = page.eval("document.body.textContent").unwrap();
            let text = text.as_str().unwrap();
            assert!(text.contains("You are offline"), "{path}, {loads_a_page}: {text}");
        }
        page.set_offline_everywhere(false).unwrap();
    }
}

// L7-F7, found by 2ef2e50d: Alice's page is on its way in one tab when Bob signs
// in in the other. It came after his, and was taken for the news.
#[test]
fn a_page_asked_for_before_somebody_came_in_another_tab_takes_nothing_from_them() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_asked_for_before_somebody_came_in_another_tab_takes_nothing_from_them",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let gate = Arc::new(tokio::sync::Semaphore::new(1));
    let (origin, _up) = serve_guarded(Arc::clone(&gate), 0);
    let (hers, his) = (browser.page().unwrap(), browser.page().unwrap());
    let whose = |path: &str| {
        format!("caches.match('{path}').then((it) => it?.headers.get('x-rn-owner') ?? '')")
    };
    controlled_as(&hers, &origin, "alice");
    hers.wait_until("caches.match('/held').then(Boolean)", WAIT).unwrap();
    let alice = hers.eval(&whose("/held")).unwrap();

    let closed = Arc::clone(&gate).try_acquire_owned().unwrap();
    let before = HELD.load(Ordering::SeqCst);
    hers.eval("(setTimeout(() => location.assign('/held')), true)").unwrap();
    wait_for("her page to be asked for", || HELD.load(Ordering::SeqCst) > before);
    his.goto(&format!("{origin}/sign-in/bob")).unwrap();
    his.goto(&format!("{origin}/kept")).unwrap();
    his.wait_until(&format!("{}.then((it) => it && it !== {alice})", whose("/kept")), WAIT)
        .unwrap();
    let bob = his.eval(&whose("/kept")).unwrap();
    drop(closed);
    let there =
        "location.pathname === '/held' && document.documentElement.hasAttribute('data-rn-ready')";
    hers.wait_until(there, WAIT).unwrap();
    his.wait_until("caches.match('/held').then(Boolean)", WAIT).unwrap();

    his.set_offline_everywhere(true).unwrap();
    for path in ["/kept", "/held"] {
        his.goto(&format!("{origin}{path}")).unwrap();
        let named =
            "JSON.parse(document.getElementById('rn-data')?.textContent ?? '{}').config?.owner";
        assert_eq!(his.eval(named).unwrap(), bob, "{path}");
    }
    his.set_offline_everywhere(false).unwrap();
}

// L7-F7: a sign-in or a sign-out at an address of the application's own, which
// the worker does not hear of, and then a link that the runtime follows; and a
// form whose answer is a page.
#[test]
fn a_page_that_a_link_or_a_form_brought_tells_the_worker_who_is_there() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_that_a_link_or_a_form_brought_tells_the_worker_who_is_there",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let page = browser.page().unwrap();
    let (origin, _up) = serve_guarded(Arc::new(tokio::sync::Semaphore::new(1)), 0);
    let whose = "caches.match('/kept').then((kept) => kept?.headers.get('x-rn-owner') ?? '')";
    for change in ["/sign-in/bob", "/sign-out", "/enter/bob"] {
        controlled_as(&page, &origin, "alice");
        page.wait_until("caches.match('/figures').then(Boolean)", WAIT).unwrap();
        let alice = page.eval(whose).unwrap();
        if change == "/enter/bob" {
            let form = format!("<form id=\"enter\" method=\"post\" action=\"{change}\"></form>");
            page.eval(&format!(
                "(document.body.insertAdjacentHTML('beforeend', '{form}'), \
                  document.getElementById('enter').submit(), true)"
            ))
            .unwrap();
            page.wait_until("document.title === 'Kept'", WAIT).unwrap();
            let ready = "document.documentElement.hasAttribute('data-rn-ready')";
            page.wait_until(ready, WAIT).unwrap();
        } else {
            page.eval(&format!("(window.same = true, fetch('{change}').then((it) => it.text()))"))
                .unwrap();
            follow(&page, "/kept");
            page.wait_until("document.title === 'Kept'", WAIT).unwrap();
            assert_eq!(page.eval("window.same").unwrap(), true, "it was not loaded whole");
        }
        page.wait_until(&format!("{whose}.then((it) => it && it !== {alice})"), WAIT).unwrap();

        page.set_offline_everywhere(true).unwrap();
        follow(&page, "/figures");
        page.wait_until("document.body.textContent.includes('You are offline')", WAIT)
            .unwrap_or_else(|error| panic!("{change}: {error}"));
        page.set_offline_everywhere(false).unwrap();
    }
}

// L7-F7, L7-F9: a kept page may be of somebody who has left, and the worker late
// to notice. Its word took what the person who is there had typed. The system
// says that there is a network: it is the server that is down.
#[test]
fn a_kept_page_takes_nothing_that_somebody_else_has_typed() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_or_skip("a_kept_page_takes_nothing_that_somebody_else_has_typed")
    else {
        return;
    };
    let page = browser.page().unwrap();
    let gate = Arc::new(tokio::sync::Semaphore::new(1));
    let (origin, up) = serve_guarded(Arc::clone(&gate), 0);
    let port = origin.rsplit(':').next().unwrap().parse().unwrap();
    controlled_as(&page, &origin, "alice");
    // Bob signs in, and types, before the worker has heard of him.
    page.eval("fetch('/sign-in/bob').then((it) => it.text())").unwrap();
    page.eval("(localStorage.setItem('rn:persist:bob:draft', 'typed'), true)").unwrap();
    drop(up);
    wait_for("the server to be gone", || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
    });
    let ready = || {
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    };
    let draft = "localStorage.getItem('rn:persist:bob:draft')";
    page.goto(&format!("{origin}/kept")).unwrap();
    ready();
    assert_eq!(page.eval("navigator.onLine").unwrap(), true);
    assert_eq!(page.eval("Boolean(document.getElementById('rn-kept'))").unwrap(), true, "kept");
    assert_eq!(page.eval(draft).unwrap(), "typed");

    // Not for good: a page that the server sends says who is there, and the
    // name above is not what it calls Bob. One that a link brings, first.
    let (_, _up) = serve_guarded(gate, port);
    follow(&page, "/");
    page.wait_until("document.title === 'Offline'", WAIT).unwrap();
    assert_eq!(page.eval(draft).unwrap(), serde_json::Value::Null, "by a link");
    page.eval("(localStorage.setItem('rn:persist:bob:draft', 'typed'), true)").unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    ready();
    assert_eq!(page.eval("Boolean(document.getElementById('rn-kept'))").unwrap(), false, "sent");
    assert_eq!(page.eval(draft).unwrap(), serde_json::Value::Null);
}

/// An application without a service worker, with a page that `gate` holds back,
/// and a sign-in that takes a permit from it and leads to `/kept`.
fn serve_held(gate: Arc<tokio::sync::Semaphore>) -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (before, after) =
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600)).middleware();
    let door = Arc::clone(&gate);
    let enter = move |Path(name): Path<String>, session: Session| {
        let gate = Arc::clone(&door);
        async move {
            HELD.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.unwrap().forget();
            session.set(PRINCIPAL_KEY, &name);
            Redirect::see_other("/kept")
        }
    };
    let held = move || {
        let gate = Arc::clone(&gate);
        async move {
            HELD.fetch_add(1, Ordering::SeqCst);
            drop(gate.acquire().await);
            home().await
        }
    };
    let service = ServerApp::new()
        .before(before)
        .after(after)
        .route("/sign-in/:name", get(sign_in).public())
        .route("/sign-out", get(sign_out).public())
        .route("/enter/:name", get(enter).public())
        .route("/kept", get(kept).public())
        .route("/held", get(held).public())
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || runtime.block_on(service.serve(listener, std::future::pending())));
    format!("http://localhost:{port}")
}

/// Opens `/kept` and says where whoever is signed in keeps a draft there.
fn drafts_of(page: &rustnative_web_testing::Page, origin: &str) -> String {
    page.goto(&format!("{origin}/kept")).unwrap();
    drafts_at_kept(page)
}

/// The same once `page` is there.
fn drafts_at_kept(page: &rustnative_web_testing::Page) -> String {
    let ready = "document.documentElement.hasAttribute('data-rn-ready')";
    page.wait_until(&format!("location.pathname === '/kept' && {ready}"), WAIT).unwrap();
    let owner = "JSON.parse(document.getElementById('rn-data').textContent).config.owner";
    format!("localStorage['rn:persist:{}:draft']", page.eval(owner).unwrap().as_str().unwrap())
}

// L7-F9: Alice's page is on its way in one tab when Bob signs in in the other,
// and types. It names Alice, who was there when it was asked for, and took what
// Bob had typed, with a service worker or, as here, without. It can be asked for
// after his sign-in was, while the server still checks his password.
#[test]
fn a_page_asked_for_before_somebody_came_takes_nothing_they_have_typed() {
    let _alone = one_at_a_time();
    if ran_as_a_development_run_in_safari(
        "a_page_asked_for_before_somebody_came_takes_nothing_they_have_typed",
    ) {
        return;
    }
    let Some(browser) =
        browser_or_skip("a_page_asked_for_before_somebody_came_takes_nothing_they_have_typed")
    else {
        return;
    };
    // Loaded whole, by a link, by a link whose page is fetched ahead, and loaded
    // while Bob's sign-in is under way.
    for way in ["loaded", "followed", "ahead", "meanwhile"] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let origin = serve_held(Arc::clone(&gate));
        let (hers, his) = (browser.page().unwrap(), browser.page().unwrap());
        let sign_in = |page: &rustnative_web_testing::Page, name: &str| {
            page.goto(&format!("{origin}/sign-in/{name}")).unwrap();
            let draft = drafts_of(page, &origin);
            page.eval(&format!("({draft} = 'typed', true)")).unwrap();
            draft
        };
        let alices = sign_in(&hers, "alice");
        let mut before = HELD.load(Ordering::SeqCst);
        if way == "meanwhile" {
            his.eval(&format!("(setTimeout(() => location.assign('{origin}/enter/bob')), true)"))
                .unwrap();
            wait_for("his sign-in to be asked for", || HELD.load(Ordering::SeqCst) > before);
            before += 1;
        }
        let link = "document.getElementById('to')";
        match way {
            "loaded" | "meanwhile" => {
                hers.eval("(setTimeout(() => location.assign('/held')), true)").unwrap();
            }
            "followed" => follow(&hers, "/held"),
            _ => {
                hers.eval(&format!(
                    "(document.body.insertAdjacentHTML('beforeend', '<a id=\"to\" href=\"/held\">to</a>'), \
                      {link}.dispatchEvent(new PointerEvent('pointerover', {{ bubbles: true }})), true)"
                ))
                .unwrap();
            }
        }
        wait_for("her page to be asked for", || HELD.load(Ordering::SeqCst) > before);
        let bobs = if way == "meanwhile" {
            // The first to wait is the first to go on.
            gate.add_permits(1);
            let draft = drafts_at_kept(&his);
            his.eval(&format!("({draft} = 'typed', true)")).unwrap();
            draft
        } else {
            sign_in(&his, "bob")
        };
        assert_ne!(alices, bobs);
        assert_eq!(his.eval(&format!("{alices} ?? ''")).unwrap(), "", "{way}: Alice had left");
        if way == "ahead" {
            hers.eval(&format!("({link}.click(), true)")).unwrap();
        }
        gate.add_permits(1);
        let there = "location.pathname === '/held' && document.title === 'Offline' && \
             document.documentElement.hasAttribute('data-rn-ready')";
        hers.wait_until(there, WAIT).unwrap();
        assert_eq!(his.eval(&format!("{bobs} ?? ''")).unwrap(), "typed", "{way}: it took it");
        assert_eq!(drafts_of(&his, &origin), bobs);
        assert_eq!(his.eval(&format!("{bobs} ?? ''")).unwrap(), "typed", "{way}: Bob is back");

        // Not for good: it goes when she really comes, and hers by a link.
        hers.goto(&format!("{origin}/sign-in/alice")).unwrap();
        drafts_of(&hers, &origin);
        assert_eq!(hers.eval(&format!("{bobs} ?? ''")).unwrap(), "", "{way}: Bob had left");
        hers.eval(&format!("({alices} = 'typed', true)")).unwrap();
        his.eval("(window.same = true, fetch('/sign-out').then((it) => it.text()))").unwrap();
        follow(&his, "/held");
        his.wait_until("location.pathname === '/held'", WAIT).unwrap();
        his.wait_until(&format!("{alices} === undefined"), WAIT).unwrap();
        assert_eq!(his.eval("window.same").unwrap(), true, "{way}: it was not loaded whole");
        // Nor is it noted any more who was there.
        let note = his.eval("localStorage['rn:here']").unwrap();
        let (at, who) = note.as_str().unwrap().split_once(' ').unwrap();
        assert!(at.parse::<f64>().is_ok() && who.chars().all(|c| c.is_ascii_hexdigit()), "{note}");
        assert!(!alices.contains(who) && !bobs.contains(who), "{note}");
    }
}

// L7-F9: whose the browser's state is cannot be told by such a note, so nothing
// goes, but for one page only.
#[test]
fn without_a_note_that_says_who_was_there_state_stays_for_one_page() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "without_a_note_that_says_who_was_there_state_stays_for_one_page",
        &["Page.addScriptToEvaluateOnNewDocument"],
    ) else {
        return;
    };
    let origin = serve_held(Arc::new(tokio::sync::Semaphore::new(1)));
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    let owner = drafts_of(&page, &origin);
    let owner = owner.split(':').nth(2).unwrap();
    let theirs = "localStorage['rn:persist:bob:draft']";
    let left = format!("{theirs} ?? ''");
    // None, no note, a time that is none, and one of a clock that was ahead.
    for note in ["", "{}", &format!("soon {owner}"), "9000000000000 bob"] {
        page.eval(&format!(
            "({theirs} = 'typed', '{note}' ? localStorage['rn:here'] = '{note}' : delete localStorage['rn:here'], true)"
        ))
        .unwrap();
        drafts_of(&page, &origin);
        assert_eq!(page.eval(&left).unwrap(), "typed", "{note:?}");
        drafts_of(&page, &origin);
        assert_eq!(page.eval(&left).unwrap(), "", "{note:?}: the next page");
    }
    // Storage that takes no note.
    page.eval(&format!("({theirs} = 'typed', localStorage['rn:here'] = '1 bob', true)")).unwrap();
    let full = "Storage.prototype.setItem = () => { throw new Error('full'); }";
    page.call("Page.addScriptToEvaluateOnNewDocument", serde_json::json!({ "source": full }))
        .unwrap();
    drafts_of(&page, &origin);
    assert_eq!(page.eval(&left).unwrap(), "typed", "storage refused");
}

// L7-F7, found by its review: a page kept as the worker installed, signed out,
// was there for whoever signed in then, said that nobody is signed in, and the
// runtime forgot what that person's island had kept.
#[test]
fn a_page_kept_before_somebody_signed_in_takes_nothing_of_theirs() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_kept_before_somebody_signed_in_takes_nothing_of_theirs",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let (origin, _service) = serve_signed(Arc::default(), Duration::ZERO);
    let page = browser.page().unwrap();
    let ready = || {
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    };
    page.goto(&format!("{origin}/")).unwrap();
    ready();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    ready();
    page.click("#i0-add").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    // Alice's by now.
    page.wait_until("caches.match('/tinted')", WAIT).unwrap();

    page.set_offline_everywhere(true).unwrap();
    page.goto(&format!("{origin}/tinted")).unwrap();
    // The page that says there is no network has no runtime.
    let over = "!document.getElementById('rn-data') || document.documentElement.hasAttribute('data-rn-ready')";
    page.wait_until(over, WAIT).unwrap();
    assert_eq!(page.eval("Boolean(document.getElementById('rn-data'))").unwrap(), true);
    page.set_offline_everywhere(false).unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    ready();
    assert_eq!(page.eval("document.getElementById('i0-count').textContent").unwrap(), "1");
}

/// A page whose subtree is held on a server until the browser has its module.
struct Auto;

impl Component for Auto {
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
        Node::column("auto", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::auto("/live", sender::Sender::default());
        context.child_with_props::<Live<Client<sender::Sender>>, _>("sender", props, Live::new)
    }
}

// The split of the runtime: the worker has the live part from the start, as
// it has the runtime, though no page has asked for it.
#[test]
fn a_live_subtree_opens_offline_without_a_visit_to_one() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_live_subtree_opens_offline_without_a_visit_to_one",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let auto = || async { Page::new::<Auto>(Head::new("Auto", "A live subtree."), ()).lang("en") };
    let app = ServerApp::new()
        .route("/", get(home).public())
        .route("/auto", get(auto).public())
        .pwa(Pwa::new("Offline test").precache("/auto"));
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    // The worker keeps the client module as it is loaded through it.
    let module = <sender::Sender as rustnative_web::ClientLogic>::MODULE.url("/_rn/");
    let kept = format!(
        "(async () => {{ await (await fetch('{module}')).text(); return Boolean(await caches.match('{module}')); }})()"
    );
    page.wait_until(&kept, WAIT).unwrap();
    page.set_offline_everywhere(true).unwrap();
    page.goto(&format!("{origin}/auto")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    // With no server to be had the module takes over what was done.
    page.click("#i0-add").unwrap();
    let counted = page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT);
    assert!(counted.is_ok(), "{:?}", page.console());
}

// L7-F23: a browser that finds other bytes at the worker's address takes
// them for a new build.
#[test]
fn the_worker_is_the_same_text_in_every_process_until_the_build_changes() {
    let worker = |origin: &str| body_of(origin, rustnative_web::pwa::SERVICE_WORKER);
    let (one, service) = serve(Arc::default());
    let (another, _) = serve(Arc::default());
    let first = worker(&one);
    assert!(first.contains("rn-assets-"), "{first}");
    assert_eq!(worker(&another), first, "another process of the build");
    assert!(body_of(&one, "/").contains("/_rn/m/"), "a page brings a client module");
    assert_eq!(worker(&one), first, "after a page brought its module");
    service.set_version("build-2");
    assert_ne!(worker(&one), first, "another build");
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
    /// Runs begun, failed or not.
    runs: AtomicUsize,
    /// Whether the first run, after its hold, fails (`503`) without effect.
    fail_first: std::sync::atomic::AtomicBool,
    /// Whether the first run panics, after its effect.
    crash_first: std::sync::atomic::AtomicBool,
}

async fn sign_in(Path(name): Path<String>, session: Session) -> &'static str {
    session.set(PRINCIPAL_KEY, &name);
    "signed in"
}

/// Is not there before a page has given up its load.
async fn late() -> &'static str {
    tokio::time::sleep(Duration::from_secs(5)).await;
    "late"
}

async fn sign_out(session: Session) -> &'static str {
    session.clear();
    "signed out"
}

/// An application with sessions whose `record` function waits `hold` the
/// first time it runs, after its effect, before answering (or, with
/// `Seen::fail_first`, fails after it without one).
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
        .route("/kept", get(kept).public())
        .route("/tinted", get(tinted).public())
        .route("/sign-out", get(sign_out).public())
        .route("/late", get(late).public())
        .route("/moved", get(|| async { Redirect::see_other("/") }).public())
        .route("/visited", get(home).public())
        .function::<sender::Record>(
            server_fn_with::<sender::Record, Session, _, _>(move |count: i32, session: Session| {
                let seen = Arc::clone(&seen);
                async move {
                    let who = session.get::<String>(PRINCIPAL_KEY).unwrap_or_default();
                    let first = seen.runs.fetch_add(1, Ordering::SeqCst) == 0;
                    if first && seen.fail_first.load(Ordering::SeqCst) {
                        tokio::time::sleep(hold).await;
                        return Err(ServerError::new(
                            http::StatusCode::SERVICE_UNAVAILABLE,
                            "down",
                        ));
                    }
                    seen.ran.lock().unwrap().push(who);
                    assert!(!(first && seen.crash_first.load(Ordering::SeqCst)), "a bug");
                    if first {
                        tokio::time::sleep(hold).await;
                    }
                    Ok::<_, ServerError>(count)
                }
            })
            .public(),
        )
        .pwa(Pwa::new("Offline test").short_name("Offline").precache("/tinted"))
        // A build version, so a call of another build is refused (`409`).
        .version("build-1")
        // A test loads more pages in a minute than a person: Safari came to the
        // limit, and was shown "Too many requests" for the page.
        .security(Security { rate_limit: None, ..Security::default() })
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
    /// Answers passed back that refuse a call of another build.
    refused: Arc<AtomicUsize>,
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "the proxy exists to cut connections, so its copies and shutdowns are expected to fail"
)]
impl Proxy {
    fn start(upstream: u16) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let open: Arc<Mutex<Vec<std::net::TcpStream>>> = Arc::default();
        let refused: Arc<AtomicUsize> = Arc::default();
        let (kept, counted) = (Arc::clone(&open), Arc::clone(&refused));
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
                let counted = Arc::clone(&counted);
                std::thread::spawn(move || {
                    let mut buffer = [0; 16 * 1024];
                    while let Ok(read @ 1..) = server_in.read(&mut buffer) {
                        let chunk = &buffer[..read];
                        if chunk.windows(REFUSED.len()).any(|window| window == REFUSED) {
                            counted.fetch_add(1, Ordering::SeqCst);
                        }
                        if client_out.write_all(chunk).is_err() {
                            break;
                        }
                    }
                    let _ = client_out.shutdown(std::net::Shutdown::Write);
                });
            }
        });
        Self { port, open, refused }
    }

    fn cut(&self) {
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// The body of the server's refusal of a call of another build.
const REFUSED: &[u8] = br#""error":"version""#;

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

/// Presses Send and waits until the server `has` the call. If it does not
/// come, says where it stopped: at the click, on its way through the worker,
/// or at the server (a refusal, as without the forgery token's cookie).
fn send_until(page: &rustnative_web_testing::Page, seen: &Seen, has: impl Fn() -> bool) {
    page.eval(
        "(window.clicks = 0, document.getElementById('i0-send') \
           .addEventListener('click', () => { window.clicks++; }, true), true)",
    )
    .unwrap();
    page.click("#i0-send").unwrap();
    if comes_within(WAIT, has) {
        return;
    }
    let attempts = seen.attempts.load(Ordering::SeqCst);
    let clicks = page.eval("window.clicks").unwrap();
    let stopped = match (clicks.as_i64(), attempts) {
        (Some(0), _) => "the click did not arrive in the page",
        (_, 0) => "the call did not arrive at the server",
        _ => "the server did not run the call",
    };
    let there = page
        .eval(
            "JSON.stringify({ sent: document.getElementById('i0-sent').textContent, \
               worker: navigator.serviceWorker.controller?.state, seen: document.visibilityState, \
               status: performance.getEntriesByType('resource') \
                 .filter((entry) => entry.name.includes('/_fn/')).map((entry) => entry.responseStatus) })",
        )
        .unwrap();
    panic!("{stopped}: {clicks} clicks, {attempts} attempts, {there}");
}

#[test]
fn a_call_queued_by_one_person_never_runs_for_the_next() {
    let _alone = one_at_a_time();
    // U33: Alice queues a call offline; Bob signs in on the same browser
    // before the network is back (the reproduction of verify12
    // `sw_replay`, where it ran as Bob).
    let Some(browser) = browser_with_or_skip(
        "a_call_queued_by_one_person_never_runs_for_the_next",
        &["Network.setCookie", "Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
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
    wait_for("the queue to settle", || queued(&page) == 0);
    pause(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), Vec::<String>::new(), "nothing ran for Bob");
    // It reached the server once, and the server refused it (`403`): the
    // refusal is the server's, not only the worker's.
    assert_eq!(seen.attempts.load(Ordering::SeqCst), 1, "one attempt, refused");
}

#[test]
fn a_call_whose_answer_was_lost_runs_once() {
    let _alone = one_at_a_time();
    if ran_as_a_development_run_in_safari("a_call_whose_answer_was_lost_runs_once") {
        return;
    }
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

    send_until(&page, &seen, || !seen.ran.lock().unwrap().is_empty());
    proxy.cut();
    // The answer is lost: the worker queues the call (and Background Sync
    // may deliver it at once).
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();

    // The page asks the worker to deliver what waits when it loads.
    page.goto(&format!("{origin}/")).unwrap();
    wait_for("the second attempt", || seen.attempts.load(Ordering::SeqCst) == 2);
    wait_for("the queue to settle", || queued(&page) == 0);
    pause(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "one effect");
}

#[test]
fn a_call_made_for_an_earlier_build_does_not_hold_up_the_calls_after_it() {
    let _alone = one_at_a_time();
    // Re-review R2: the first queued call carries an earlier build's
    // version, which the server never runs; it is dropped and reported
    // once, and the call queued after it is delivered.
    let Some(browser) = browser_with_or_skip(
        "a_call_made_for_an_earlier_build_does_not_hold_up_the_calls_after_it",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let seen = Arc::new(Seen::default());
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::ZERO);
    let page = browser.page().unwrap();
    controlled_as(&page, &origin, "alice");

    page.set_offline_everywhere(true).unwrap();
    page.click("#i0-send").unwrap();
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    page.click("#i0-add").unwrap();
    page.click("#i0-send").unwrap();
    wait_for("two queued calls", || queued(&page) == 2);
    // The first was made by a page of an earlier build.
    from_an_earlier_build(&page, 0);
    page.eval(
        "(window.staleCalls = [], document.addEventListener('rn:stale-calls', (event) => window.staleCalls.push(event.detail.body)), true)",
    )
    .unwrap();

    page.set_offline_everywhere(false).unwrap();
    page.eval("(navigator.serviceWorker.controller.postMessage('rn:replay'), true)").unwrap();
    wait_for("the queue, past the earlier build's call", || queued(&page) == 0);
    page.wait_until("window.staleCalls.length > 0", WAIT).unwrap();
    pause(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "the later call ran, the stale one did not");
    assert_eq!(page.eval("JSON.stringify(window.staleCalls)").unwrap(), "[\"0\"]", "told once");
}

/// Marks the queued call at `index` as made by a page of an earlier build.
fn from_an_earlier_build(page: &rustnative_web_testing::Page, index: usize) {
    page.eval(&format!(
        "new Promise((resolve) => {{ const open = indexedDB.open('rn-sw'); open.onsuccess = () => {{ \
           const db = open.result; const calls = db.transaction('calls', 'readwrite').objectStore('calls'); \
           const all = calls.getAll(); all.onsuccess = () => {{ const call = all.result[{index}]; \
             call.headers = call.headers.filter(([name]) => name !== 'x-rn-fn-version').concat([['x-rn-fn-version', 'an-earlier-build']]); \
             calls.put(call).onsuccess = () => {{ db.close(); resolve(true); }}; }}; }}; }})"
    ))
    .unwrap();
}

#[test]
fn a_call_refused_with_no_page_open_is_told_to_the_next_page() {
    let _alone = one_at_a_time();
    // Re-review 2, N2: the worker delivers the queue while no page is open;
    // a call of an earlier build is refused then. It is kept, marked
    // stale, until the next page starts and hears of it.
    let Some(browser) = browser_with_or_skip(
        "a_call_refused_with_no_page_open_is_told_to_the_next_page",
        &[
            "Page.addScriptToEvaluateOnNewDocument",
            "Target.getTargets",
            "Network.emulateNetworkConditions",
        ],
    ) else {
        return;
    };
    let seen = Arc::new(Seen::default());
    // The first call's run holds 3 s: the page leaves meanwhile.
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::from_secs(3));
    // Through a proxy, which sees the refusal: it comes before any
    // middleware, where `Seen` would count it.
    let port: u16 = origin.rsplit(':').next().unwrap().parse().unwrap();
    let proxy = Proxy::start(port);
    let origin = format!("http://localhost:{}", proxy.port);
    let page = browser.page().unwrap();
    // Every page this tab loads records what it hears, from its start.
    page.call(
        "Page.addScriptToEvaluateOnNewDocument",
        serde_json::json!({ "source": "window.staleCalls = []; \
            document.addEventListener('rn:stale-calls', (event) => window.staleCalls.push(event.detail.body));" }),
    )
    .unwrap();
    controlled_as(&page, &origin, "alice");

    page.set_offline_everywhere(true).unwrap();
    page.click("#i0-send").unwrap();
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    page.click("#i0-add").unwrap();
    page.click("#i0-send").unwrap();
    wait_for("two queued calls", || queued(&page) == 2);
    from_an_earlier_build(&page, 1);

    page.set_offline_everywhere(false).unwrap();
    page.eval("(navigator.serviceWorker.controller.postMessage('rn:replay'), true)").unwrap();
    wait_for("the first call to run", || seen.runs.load(Ordering::SeqCst) == 1);
    // No page open while the worker reaches the earlier build's call.
    page.goto("about:blank").unwrap();
    // The first run's hold ends, then the earlier build's call is refused
    // while no page is open.
    wait_for("the earlier build's call to be refused", || {
        proxy.refused.load(Ordering::SeqCst) == 1
    });

    // The next page hears of it, once.
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("window.staleCalls.length > 0", WAIT).unwrap();
    wait_for("the stale call to be removed", || queued(&page) == 0);
    pause(Duration::from_millis(500));
    assert_eq!(page.eval("JSON.stringify(window.staleCalls)").unwrap(), "[\"1\"]", "told once");
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "only the current build's call ran");
}

#[test]
fn a_call_still_running_when_sent_again_runs_once_its_first_run_fails() {
    let _alone = one_at_a_time();
    if ran_as_a_development_run_in_safari(
        "a_call_still_running_when_sent_again_runs_once_its_first_run_fails",
    ) {
        return;
    }
    // Re-review R3: the answer of the first attempt is lost while it still
    // runs; the replay is told "not yet" (`409`, `Retry-After`) and keeps
    // the call; the first run then fails (`503`), releasing the key, and
    // the worker's retry runs the call.
    let Some(browser) =
        browser_or_skip("a_call_still_running_when_sent_again_runs_once_its_first_run_fails")
    else {
        return;
    };
    let seen = Arc::new(Seen::default());
    seen.fail_first.store(true, Ordering::SeqCst);
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::from_secs(6));
    let port: u16 = origin.rsplit(':').next().unwrap().parse().unwrap();
    let proxy = Proxy::start(port);
    let origin = format!("http://localhost:{}", proxy.port);
    let page = browser.page().unwrap();
    controlled_as(&page, &origin, "alice");

    send_until(&page, &seen, || seen.runs.load(Ordering::SeqCst) == 1);
    proxy.cut();
    // The answer is lost; the browser may send the call again by itself,
    // or the worker queues it and the page asks for it when it loads:
    // either way an attempt finds the first run going.
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    wait_for("the replay", || seen.attempts.load(Ordering::SeqCst) >= 2);
    assert_eq!(queued(&page), 1, "kept on the running 409");

    wait_within("the call to run", Duration::from_secs(40), || {
        !seen.ran.lock().unwrap().is_empty()
    });
    wait_for("the queue to settle", || queued(&page) == 0);
    pause(Duration::from_millis(1000));
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "one effect");
}

// U47 re-review 2, S1: the worker took the `409` of a call that was cut short
// for "it ran", and dropped the call without a word. Re-review 3, T1: with no
// page open it kept the call and sent it again, to a server that might have
// forgotten it.
#[test]
fn a_call_that_may_not_have_taken_effect_is_told_to_the_page() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_call_that_may_not_have_taken_effect_is_told_to_the_page",
        &[
            "Page.addScriptToEvaluateOnNewDocument",
            "Target.getTargets",
            "Network.emulateNetworkConditions",
        ],
    ) else {
        return;
    };
    let seen = Arc::new(Seen::default());
    seen.crash_first.store(true, Ordering::SeqCst);
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::ZERO);
    let page = browser.page().unwrap();
    // Every page this tab loads records what it hears, from its start.
    page.call(
        "Page.addScriptToEvaluateOnNewDocument",
        serde_json::json!({ "source": "window.unknownCalls = []; \
            document.addEventListener('rn:unknown-calls', (event) => window.unknownCalls.push(event.detail.body));" }),
    )
    .unwrap();
    controlled_as(&page, &origin, "alice");

    page.set_offline_everywhere(true).unwrap();
    page.click("#i0-send").unwrap();
    page.wait_until("document.getElementById('i0-sent').textContent === 'failed'", WAIT).unwrap();
    wait_for("the queued call", || queued(&page) == 1);

    // The first attempt gets the `500` of the crash; the next, with no page
    // open, is told that nobody knows.
    page.set_offline_everywhere(false).unwrap();
    page.eval("(navigator.serviceWorker.controller.postMessage('rn:replay'), true)").unwrap();
    wait_for("the first attempt", || seen.attempts.load(Ordering::SeqCst) == 1);
    page.goto("about:blank").unwrap();
    wait_within("the second attempt", Duration::from_secs(40), || {
        seen.attempts.load(Ordering::SeqCst) == 2
    });
    pause(Duration::from_millis(1000));

    // The next page asks for a replay as it starts: it hears of the call, and
    // the call is not sent a third time.
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("window.unknownCalls.length > 0", WAIT).unwrap();
    wait_for("the call to be removed", || queued(&page) == 0);
    pause(Duration::from_millis(1000));
    assert_eq!(page.eval("JSON.stringify(window.unknownCalls)").unwrap(), "[\"0\"]", "told once");
    assert_eq!(seen.attempts.load(Ordering::SeqCst), 2, "and not sent again");
    assert_eq!(*seen.ran.lock().unwrap(), ["alice"], "it ran once");
}

// ---------------------------------------------- L7-F9 web runtime ----

#[test]
fn an_application_below_a_prefix_has_a_worker_for_its_own_addresses() {
    let _alone = one_at_a_time();
    // L7-F9: the worker's scope, its server calls, and the manifest are the
    // application's, not the whole origin's.
    let Some(browser) = browser_with_or_skip(
        "an_application_below_a_prefix_has_a_worker_for_its_own_addresses",
        &["Page.getAppManifest"],
    ) else {
        return;
    };
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let service = ServerApp::new()
        .prefix("/app")
        .route("/", get(home).public())
        .pwa(Pwa::new("Prefixed").short_name("Prefixed"))
        .into_service();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || runtime.block_on(service.serve(listener, std::future::pending())));
    let origin = format!("http://localhost:{port}");
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/app/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    let scope = page
        .eval("navigator.serviceWorker.getRegistration().then((found) => found.scope)")
        .unwrap();
    assert_eq!(scope, serde_json::json!(format!("{origin}/app/")));
    let script = page.eval("navigator.serviceWorker.controller.scriptURL").unwrap();
    assert_eq!(script, serde_json::json!(format!("{origin}/app/_rn/sw.js")));
    let outside = page
        .eval(&format!(
            "navigator.serviceWorker.getRegistration('{origin}/other/').then((found) => found === undefined)"
        ))
        .unwrap();
    assert_eq!(outside, serde_json::json!(true), "no worker for the rest of the origin");
    let manifest = page.call("Page.getAppManifest", serde_json::json!({})).unwrap();
    assert!(manifest["url"].as_str().unwrap().ends_with("/app/manifest.webmanifest"), "{manifest}");
    assert!(manifest["data"].as_str().unwrap().contains("\"scope\":\"/app/\""), "{manifest}");
    // A server call made through the worker reaches the prefixed address.
    page.goto(&format!("{origin}/app/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
}

#[test]
fn kept_island_state_belongs_to_the_person_who_kept_it() {
    let _alone = one_at_a_time();
    if ran_as_a_development_run_in_safari("kept_island_state_belongs_to_the_person_who_kept_it") {
        return;
    }
    // L7-F9: on a shared browser the next person starts afresh, and the
    // previous person's kept state is removed.
    let Some(browser) = browser_or_skip("kept_island_state_belongs_to_the_person_who_kept_it")
    else {
        return;
    };
    let seen = Arc::new(Seen::default());
    let (origin, _service) = serve_signed(seen, Duration::ZERO);
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    // State kept before it was kept per person: removed on load.
    page.eval("localStorage.setItem('rn:persist:legacy', '{}')").unwrap();
    page.click("#i0-add").unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
    assert_eq!(
        page.eval("localStorage.getItem('rn:persist:legacy')").unwrap(),
        serde_json::Value::Null
    );

    // Bob signs in on the same browser.
    page.goto(&format!("{origin}/sign-in/bob")).unwrap();
    page.goto(&format!("{origin}/kept")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    assert_eq!(page.eval("document.getElementById('i0-count').textContent").unwrap(), "0");
    let left = page
        .eval("Object.keys(localStorage).filter((key) => key.startsWith('rn:persist:')).length")
        .unwrap();
    assert_eq!(left, serde_json::json!(0), "Alice's kept state is gone");
}

// Web review, 1: the owner is the server's word for who is signed in, so this
// goes by real sessions.
#[test]
fn a_page_gone_back_to_after_another_signed_in_begins_anew() {
    let _alone = one_at_a_time();
    if ran_as_a_development_run_in_safari("a_page_gone_back_to_after_another_signed_in_begins_anew")
    {
        return;
    }
    let Some(browser) = browser_or_skip("a_page_gone_back_to_after_another_signed_in_begins_anew")
    else {
        return;
    };
    let (origin, _service) = serve_signed(Arc::new(Seen::default()), Duration::ZERO);
    let rt = rt();
    let page = browser.page().unwrap();
    let count = "document.getElementById('i0-count').textContent";
    let ready = "document.documentElement?.hasAttribute('data-rn-ready') === true";
    let back = |path: &str| {
        page.back().unwrap();
        page.wait_until(&format!("location.pathname === '{path}' && {ready} && {SHOWN}"), WAIT)
            .unwrap();
        // It has its own entry's place by then, and what that gave it.
        page.wait_until("document.getElementById('i0-count') !== null", WAIT).unwrap();
    };
    let go = |path: &str| {
        page.eval(&format!(
            "(async () => {{ await (await {rt}).go('{origin}{path}'); return true; }})()"
        ))
        .unwrap();
    };
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until(ready, WAIT).unwrap();
    page.click("#i0-add").unwrap();
    page.wait_until(&format!("{count} === '1'"), WAIT).unwrap();
    go("/tinted");
    back("/");
    page.wait_until(&format!("{count} === '1'"), WAIT).unwrap();

    // Signed in by a page, with the way back over it.
    page.goto(&format!("{origin}/sign-in/bob")).unwrap();
    back("/");
    assert_eq!(page.eval(count).unwrap(), "0", "Alice's is not Bob's");

    // Signed in from the page itself, and back at once.
    page.click("#i0-add").unwrap();
    page.wait_until(&format!("{count} === '1'"), WAIT).unwrap();
    go("/tinted");
    page.eval("fetch('/sign-in/carol').then((answer) => answer.text())").unwrap();
    // This step loads no document: the page being left has the address at once,
    // is ready, and has a counter at 0, all that `back` waits for.
    page.eval(
        "document.addEventListener('rn:navigated', () => { globalThis.came = true; }, \
           { once: true })",
    )
    .unwrap();
    back("/");
    page.wait_until("globalThis.came === true", WAIT).unwrap();
    assert_eq!(page.eval(count).unwrap(), "0", "Bob's is not Carol's");
}

/// Whether the page is one that a person sees.
const SHOWN: &str = "!document.documentElement.hasAttribute('data-rn-away')";

/// What a page is told when it is left and may be kept whole, and when it is
/// shown again.
const LEFT: &str =
    "(dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true })), true)";
const CAME: &str =
    "(dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })), true)";
/// The question who is there is answered once the test calls `answer`.
const UNANSWERED: &str = "(url, init, real) => new Promise((go) => { globalThis.answer = go; })\
                    .then(() => real(url, { ...init, signal: undefined }))";

/// Alice's page with a counter at 1 and the focus on its button. Its question
/// who is there is answered as `how` says.
fn begin_alices(page: &rustnative_web_testing::Page, origin: &str, how: &str) {
    page.goto(&format!("{origin}/sign-in/alice")).unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement?.hasAttribute('data-rn-ready') === true", WAIT)
        .unwrap();
    page.eval(&format!(
        "(async () => {{ globalThis.rn = await {}; globalThis.old = true; \
           globalThis.asked = []; const real = fetch; \
           globalThis.fetch = (url, init) => {{ \
             if (init?.method !== 'HEAD') return real(url, init); \
             asked.push([new URL(url).pathname, init.cache, init.redirect]); \
             return ({how})(url, init, real); }}; \
           document.getElementById('i0-add').click(); \
           document.getElementById('i0-add').focus(); return true; }})()",
        rt()
    ))
    .unwrap();
    page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
}

/// The page is loaded anew, and seen.
fn comes_anew(page: &rustnative_web_testing::Page, why: &str) {
    let ready = "document.documentElement?.hasAttribute('data-rn-ready') === true";
    let waited = page.wait_until(&format!("!globalThis.old && {ready} && {SHOWN}"), WAIT);
    assert!(waited.is_ok(), "{why}: {waited:?} {:?}", page.console());
}

// Group 5 in Safari: a browser keeps a page whole and shows it again with no
// script run, to whoever has signed in since. Each browser does so by rules of
// its own, so the page is told here what it is told then.
#[test]
fn a_page_shown_again_from_memory_is_covered_until_it_is_its_persons() {
    let _alone = one_at_a_time();
    let name = "a_page_shown_again_from_memory_is_covered_until_it_is_its_persons";
    if ran_as_a_development_run_in_safari(name) {
        return;
    }
    let Some(browser) = browser_or_skip(name) else { return };
    let seen = Arc::new(Seen::default());
    let (origin, _service) = serve_signed(Arc::clone(&seen), Duration::ZERO);
    let sent = || seen.attempts.load(Ordering::SeqCst);
    let page = browser.page().unwrap();
    let count = "document.getElementById('i0-count').textContent";
    let begin = |how: &str| begin_alices(&page, &origin, how);
    let answered = "(url, init, real) => real(url, init)";
    // What a person could see, reach or hear read out, and what has the focus.
    let reached = "[...document.querySelectorAll('html,html *')].filter((at) => \
                   getComputedStyle(at).visibility !== 'hidden').length + \
                   Number(getComputedStyle(document.documentElement).opacity)";
    let anew = |why: &str| comes_anew(&page, why);

    // The same person: covered from when it was left, with nothing sent and
    // nothing heard, and then as it was. What the page had sent before is
    // answered all the same, and is not sent again.
    begin(UNANSWERED);
    let first = sent();
    page.eval(
        "(globalThis.mine = fetch, \
          rn.callServer('record', 6).then(() => { globalThis.earlier = true; }), true)",
    )
    .unwrap();
    page.eval(LEFT).unwrap();
    assert_eq!(page.eval(reached).unwrap(), 0, "it is kept covered");
    page.eval(CAME).unwrap();
    page.wait_until("globalThis.earlier === true", WAIT).unwrap();
    let before = sent();
    assert_eq!(before, first + 1);
    page.eval(
        "(globalThis.heard = [], globalThis.sockets = 0, \
          globalThis.WebSocket = class { constructor() { sockets++; } close() {} }, \
          ['keydown', 'click', 'beforeunload'].forEach((type) => \
            addEventListener(type, () => heard.push(type), true)), \
          document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true })), \
          document.getElementById('i0-add').click(), dispatchEvent(new Event('beforeunload')), \
          rn.callServer('record', 7).then(() => { globalThis.called = true; }), \
          rn.perform(rn.islands[0], 'socketOpen', ['one', '/socket', () => null]), true)",
    )
    .unwrap();
    // Any of it would have come before the answer to this.
    page.eval("new Promise((done) => requestAnimationFrame(() => setTimeout(done)))").unwrap();
    assert_eq!(page.eval(reached).unwrap(), 0, "it stays covered until the answer");
    let told = page.eval("[heard, sockets, asked]").unwrap();
    assert_eq!(told, serde_json::json!([[], 0, [["/", "no-store", "error"]]]));
    assert_eq!(sent(), before, "nothing is sent before the answer");
    page.eval("(answer(), true)").unwrap();
    page.wait_until(&format!("{SHOWN} && globalThis.called === true && sockets === 1"), WAIT)
        .unwrap();
    assert_eq!(sent(), before + 1, "what waited is sent, once");
    assert_eq!(page.eval("fetch === mine").unwrap(), true, "the page has its own `fetch` again");
    let now = format!("[old, {count}, document.activeElement.id, asked.length]");
    assert_eq!(page.eval(&now).unwrap(), serde_json::json!([true, "1", "i0-add", 1]));
    page.click("#i0-add").unwrap();
    page.wait_until(&format!("{count} === '2'"), WAIT).unwrap();

    // It is seen before it is told that it is shown: that is enough to ask. An
    // answer from before it was left once more says nothing of who is there: it
    // does not uncover the page for the moment until it is loaded anew.
    begin("() => new Promise((go) => { globalThis.answer = go; })");
    page.eval(LEFT).unwrap();
    let seen_again = "(document.dispatchEvent(new Event('visibilitychange')), asked.length)";
    assert_eq!(page.eval(seen_again).unwrap(), 1);
    page.eval(CAME).unwrap();
    page.eval(LEFT).unwrap();
    let uncovered = page
        .eval(&format!(
            "(async () => {{ dispatchEvent(new PageTransitionEvent('pageshow', {{ persisted: true }})); \
               answer(new Response('', {{ headers: {{ 'x-rn-owner': rn.config.owner }} }})); \
               for (let turn = 0; turn < 50; turn++) await null; \
               return {SHOWN}; }})()"
        ))
        .unwrap();
    assert_eq!(uncovered, false);
    anew("left again");
    assert_eq!(page.eval(count).unwrap(), "0");

    // Somebody else, or nobody, by a page that says nothing to the browser.
    for who in ["/sign-in/bob", "/sign-out"] {
        begin(UNANSWERED);
        page.eval(&format!("fetch('{who}').then((answer) => answer.text())")).unwrap();
        page.eval(LEFT).unwrap();
        page.eval(CAME).unwrap();
        let before = sent();
        page.eval("(rn.callServer('record', 7), answer(), true)").unwrap();
        anew(who);
        assert_eq!(page.eval(count).unwrap(), "0", "{who}: Alice's is not theirs");
        assert_eq!(sent(), before, "{who}: nothing of hers is sent as theirs");
    }

    // Another tab has said who came: nobody is asked.
    begin("() => Promise.reject(new Error('asked'))");
    page.eval(
        "(localStorage['rn:here'] = '1 bob', \
          addEventListener('pagehide', () => { sessionStorage.asked = asked.length; }))",
    )
    .unwrap();
    page.eval(LEFT).unwrap();
    page.eval(CAME).unwrap();
    anew("another tab");
    assert_eq!(page.eval("sessionStorage.asked").unwrap(), "0");

    // No word of who is there is not a good one.
    let late = "(url, { signal }) => new Promise((_, no) => \
                signal.addEventListener('abort', () => no(signal.reason)))";
    for (why, how) in [
        ("no answer in time", late),
        ("no network", "() => Promise.reject(new TypeError('no network'))"),
        ("a redirect", "(url, init, real) => real('/moved', init)"),
        ("an answer that names nobody", "async () => new Response('')"),
        ("no HEAD", "async () => new Response('', { status: 405 })"),
        (
            "a refusal",
            "async () => new Response('', { status: 403, headers: { 'x-rn-owner': rn.config.owner } })",
        ),
    ] {
        begin(how);
        page.eval(LEFT).unwrap();
        page.eval(CAME).unwrap();
        anew(why);
    }
    begin(answered);
    page.eval("(Storage.prototype.getItem = () => { throw new Error('refused'); }, true)").unwrap();
    page.eval(LEFT).unwrap();
    page.eval(CAME).unwrap();
    anew("storage refused");

    // One that is told it is left and is not, is not left covered. It does not
    // hear that the focus went, as it does not hear that it is back.
    begin(answered);
    page.eval(
        "(globalThis.heard = [], ['focusout', 'focusin'].forEach((type) => \
           addEventListener(type, () => heard.push(type), true)), true)",
    )
    .unwrap();
    page.eval(LEFT).unwrap();
    page.wait_until(&format!("asked.length === 1 && {SHOWN}"), WAIT).unwrap();
    assert_eq!(page.eval(&now).unwrap(), serde_json::json!([true, "1", "i0-add", 1]));
    assert_eq!(page.eval("heard").unwrap(), serde_json::json!([]));

    // Nor does it ask while nobody sees it: the answer would be old by then.
    begin(answered);
    page.eval(
        "(Object.defineProperty(document, 'hidden', { value: true, configurable: true }), true)",
    )
    .unwrap();
    page.eval(LEFT).unwrap();
    page.eval("new Promise((done) => setTimeout(done, 1200))").unwrap();
    assert_eq!(
        page.eval(&format!("[{SHOWN}, asked.length]")).unwrap(),
        serde_json::json!([false, 0])
    );
    page.eval("(delete document.hidden, true)").unwrap();
    assert_eq!(page.eval(seen_again).unwrap(), 1);
    page.wait_until(SHOWN, WAIT).unwrap();

    // Left again while it was loaded anew, which the browser gave up for that:
    // it is not covered for good. The address is one that takes its time: a load
    // that is over before it is given up was none that the page was left in.
    begin("() => Promise.reject(new TypeError('no network'))");
    page.eval(LEFT).unwrap();
    page.eval(
        "(history.replaceState(history.state, '', '/late'), \
          dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })), \
          new Promise((done) => setTimeout(() => { \
            stop(); history.replaceState(history.state, '', '/'); done(true); })))",
    )
    .unwrap();
    assert_eq!(page.eval(&format!("[old, {SHOWN}]")).unwrap(), serde_json::json!([true, false]));
    page.eval(LEFT).unwrap();
    page.eval(CAME).unwrap();
    anew("left while it was loaded anew");

    // A page that names no owner is nobody's.
    begin(answered);
    page.eval("(rn.config.owner = null, true)").unwrap();
    page.eval(LEFT).unwrap();
    assert_eq!(page.eval(SHOWN).unwrap(), true);
    page.eval(CAME).unwrap();
    assert_eq!(
        page.eval(&format!("[{SHOWN}, asked.length]")).unwrap(),
        serde_json::json!([true, 0])
    );
}

// The page of a person who comes back to it: what they did is not lost by the
// cover, and nothing is done in the page before it is known to be theirs.
#[test]
fn what_is_done_in_a_covered_page_is_neither_lost_nor_done_as_another() {
    let _alone = one_at_a_time();
    let name = "what_is_done_in_a_covered_page_is_neither_lost_nor_done_as_another";
    if ran_as_a_development_run_in_safari(name) {
        return;
    }
    let Some(browser) = browser_or_skip(name) else { return };
    let (origin, _service) = serve_signed(Arc::new(Seen::default()), Duration::ZERO);
    let page = browser.page().unwrap();

    // What was typed is said to have changed, though the cover took the focus.
    // No key or press sends a form or follows a link meanwhile. A `fetch` that
    // the application puts there in that time stays.
    begin_alices(&page, &origin, UNANSWERED);
    page.eval(
        "(document.body.insertAdjacentHTML('beforeend', \
            '<form action=\"/moved\"><input id=\"typed\" name=\"text\"></form><a id=\"link\" href=\"/moved\" download>x</a>'), \
          globalThis.changed = 0, document.getElementById('typed').addEventListener('change', () => changed++), \
          document.getElementById('typed').focus(), true)",
    )
    .unwrap();
    page.type_text("Ada").unwrap();
    page.eval(LEFT).unwrap();
    page.eval(CAME).unwrap();
    page.eval(
        "(globalThis.took = [], ['click', 'submit'].forEach((type) => \
            Event.prototype.preventDefault = new Proxy(Event.prototype.preventDefault, \
              { apply(real, at, args) { if (at.type === type) took.push(type); return Reflect.apply(real, at, args); } })), \
          document.getElementById('typed').form.requestSubmit(), document.getElementById('link').click(), \
          globalThis.theirs = ((under) => (...request) => under(...request))(fetch), \
          globalThis.fetch = theirs, true)",
    )
    .unwrap();
    assert_eq!(page.eval("took").unwrap(), serde_json::json!(["submit", "click"]));
    // The field loses its focus as the page is drawn covered.
    page.eval("new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
        .unwrap();
    page.eval("(answer(), true)").unwrap();
    page.wait_until(SHOWN, WAIT).unwrap();
    page.eval("(document.getElementById('i0-add').focus(), true)").unwrap();
    page.wait_until("changed > 0", WAIT).unwrap();
    let now = "[old, changed, document.getElementById('typed').value, fetch === theirs]";
    assert_eq!(page.eval(now).unwrap(), serde_json::json!([true, 1, "Ada", true]));
    page.eval("rn.callServer('record', 8)").unwrap();
}

// Without a network nobody can say whose a page is that is shown again. In its
// place comes what any page is without one: the copy the worker kept for this
// person, begun anew, or with no worker the browser's own page.
#[test]
fn a_page_shown_again_without_a_network_is_loaded_anew_too() {
    let _alone = one_at_a_time();
    let Some(browser) = browser_with_or_skip(
        "a_page_shown_again_without_a_network_is_loaded_anew_too",
        &["Target.getTargets", "Network.emulateNetworkConditions"],
    ) else {
        return;
    };
    let (origin, _service) = serve_signed(Arc::new(Seen::default()), Duration::ZERO);
    let page = browser.page().unwrap();
    for worker in [true, false] {
        page.goto(&format!("{origin}/sign-in/alice")).unwrap();
        page.goto(&format!("{origin}/")).unwrap();
        page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        page.click("#i0-add").unwrap();
        page.wait_until("document.getElementById('i0-count').textContent === '1'", WAIT).unwrap();
        page.eval("(globalThis.old = true)").unwrap();
        page.set_offline_everywhere(true).unwrap();
        if !worker {
            page.eval("navigator.serviceWorker.getRegistration().then((it) => it.unregister())")
                .unwrap();
        }
        page.eval(
            "(['pagehide', 'pageshow'].forEach((type) => \
               dispatchEvent(new PageTransitionEvent(type, { persisted: true }))), true)",
        )
        .unwrap();
        page.wait_until("!globalThis.old && document.readyState === 'complete'", WAIT).unwrap();
        // Chromium's headless shell leaves its error page empty.
        let shown = page
            .eval(
                "[document.getElementById('i0-count')?.textContent, \
                  getComputedStyle(document.body).visibility, \
                  document.body.innerText.trim() !== '' || \
                  location.href === 'chrome-error://chromewebdata/']",
            )
            .unwrap();
        let count = worker.then_some("0");
        assert_eq!(shown, serde_json::json!([count, "visible", true]));
        page.set_offline_everywhere(false).unwrap();
    }
}

#[test]
fn client_navigation_keeps_only_the_shown_pages_styles() {
    let _alone = one_at_a_time();
    // L7-F9: a page left by client navigation takes its stylesheets with
    // it; styles other code inserted stay.
    let Some(browser) = browser_or_skip("client_navigation_keeps_only_the_shown_pages_styles")
    else {
        return;
    };
    let seen = Arc::new(Seen::default());
    let (origin, _service) = serve_signed(seen, Duration::ZERO);
    let rules = "[...document.querySelectorAll('style'), ...document.adoptedStyleSheets.map((sheet) => ({ sheet }))]\
                 .flatMap((style) => [...style.sheet.cssRules].map((rule) => rule.cssText)).sort().join('\\n')";
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    let fresh = page.eval(rules).unwrap();

    page.goto(&format!("{origin}/tinted")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.eval("(() => { const mine = document.createElement('style'); mine.id = 'mine'; mine.textContent = '.mine { color: red; }'; document.head.appendChild(mine); return true; })()").unwrap();
    let rt = rt();
    for _ in 0..3 {
        for path in ["/", "/tinted"] {
            page.eval(&format!(
                "(async () => {{ await (await {rt}).go('{origin}{path}'); return true; }})()"
            ))
            .unwrap();
            page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT)
                .unwrap();
        }
    }
    page.eval(&format!("(async () => {{ await (await {rt}).go('{origin}/'); return true; }})()"))
        .unwrap();
    page.wait_until(
        "document.getElementById('i0-count') !== null && !document.querySelector('[id$=\"tint\"]')",
        WAIT,
    )
    .unwrap();
    assert!(
        page.eval("document.getElementById('mine') !== null").unwrap().as_bool().unwrap(),
        "another's style stays"
    );
    page.eval("(document.getElementById('mine').remove(), true)").unwrap();
    assert_eq!(page.eval(rules).unwrap(), fresh, "the same rules as a fresh load of the page");
}
