//! A live part in a real browser whose person may not see it any more (`L9`,
//! whole-branch review, finding 3): it leaves the page, and the rest of the
//! page stays. Who is served what is `live_access.rs`'s in `rustnative-sync`.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Component, ComponentContext, Event, Node,
};
use rustnative_server::auth::Authentication;
use rustnative_server::auth::session::{Session, Sessions};
use rustnative_server::config::Secret;
use rustnative_server::{ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveRoute, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_with_or_skip;
use serde_json::{Value, json};

struct Salaries;

impl Component for Salaries {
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
        Node::column("salaries", [Node::label("ada", "Ada earns 100")]).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Group).name("Salaries from 90 to 100"),
        )
    }
    fn update(&mut self, _: Event) {}
}

struct SalariesApp;

impl LiveApp for SalariesApp {
    type Root = Salaries;
    fn root(&self, _: Option<Value>) -> Salaries {
        Salaries
    }
}

/// The live part between what is anybody's.
struct Office;

impl Component for Office {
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
        Node::column("office", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let named = AccessibilityInfo::new(AccessibilityRole::TextInput).name("Note");
        let live = LiveProps::here("table", ());
        Node::column(
            "office",
            [
                Node::text_input("note", "").with_accessibility(named),
                context.child_with_props::<Live<Salaries>, _>("live", live, Live::new),
                Node::label("foot", "The office"),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

/// A page without a live part.
struct Yard;

impl Component for Yard {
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
        Node::label("yard", "The yard")
    }
    fn update(&mut self, _: Event) {}
}

fn serve() -> (String, Arc<LiveServer<SalariesApp>>) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let live = LiveServer::new(SalariesApp, Duration::from_secs(3600));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let sessions = Sessions::new(&Secret::new([7; 32]), Duration::from_secs(3600));
    let (before, after) = sessions.middleware();
    let page = || async {
        Page::new::<Office>(Head::new("Office", "A live part not everybody gets."), ()).lang("en")
    };
    let elsewhere = || async {
        Page::new::<Yard>(Head::new("Yard", "A page without a live part."), ()).lang("en")
    };
    // Below a prefix, and with a query: the address of the part has both.
    let app = ServerApp::new()
        .prefix("/app")
        .before(before)
        .before(Authentication::<String>::sessions().middleware())
        .after(after)
        .route("/salaries", get(page).signed_in::<String>().live::<String>("table", &live))
        .route("/lobby", get(page).public().live::<String>("table", &live))
        .route("/elsewhere", get(elsewhere).public())
        .route(
            "/in",
            get(|session: Session| async move {
                session.sign_in(&"ada");
                "in"
            })
            .public(),
        )
        .route(
            "/out",
            get(|session: Session| async move {
                session.clear();
                "out"
            })
            .public(),
        );
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    (format!("http://localhost:{port}/app"), live)
}

const WAIT: Duration = Duration::from_secs(20);

#[test]
fn a_live_part_leaves_the_page_of_who_signs_out_and_the_rest_stays() {
    let name = "a_live_part_leaves_the_page_of_who_signs_out_and_the_rest_stays";
    let needs = ["Page.addScriptToEvaluateOnNewDocument"];
    let Some(browser) = browser_with_or_skip(name, &needs) else { return };
    let (app, _live) = serve();
    let page = browser.page().unwrap();
    // Every connection is counted, and what the application is told.
    page.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": "globalThis.opened = 0; globalThis.told = []; \
                 globalThis.WebSocket = class extends WebSocket { constructor(url) { super(url); opened++; } }; \
                 document.addEventListener('rn:live-denied', (event) => told.push(event.detail));" }),
    )
    .unwrap();
    page.goto(&format!("{app}/in")).unwrap();
    page.goto(&format!("{app}/salaries?year=26")).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let framed = format!("(async () => (await import('{runtime}')).islands[0]?.frames > 0)()");
    page.wait_until(&framed, WAIT).unwrap();
    assert_eq!(page.eval("document.body.innerHTML.includes('Ada earns 100')").unwrap(), true);
    page.focus("#note").unwrap();
    page.type_text("half a sent").unwrap();
    page.eval("globalThis.same = true").unwrap();

    // In another tab, say.
    page.eval("fetch('/app/out').then(() => true)").unwrap();
    page.wait_until("told.length > 0", WAIT).unwrap();
    assert_eq!(page.eval("told").unwrap(), json!([{ "island": 0, "status": 401 }]));
    // Nothing of it, nor on the element that held it.
    let left = page.eval("document.body.innerHTML").unwrap();
    let left = left.as_str().unwrap();
    assert!(!left.contains("Ada earns") && !left.contains("from 90 to 100"), "{left}");
    let marked = page.eval("document.querySelector('[data-rn-denied]').outerHTML").unwrap();
    assert_eq!(marked, "<div data-rn-denied=\"401\"></div>");
    // The rest is as it was, and was not loaded again.
    let rest = "[globalThis.same, document.getElementById('note').value, \
                document.activeElement.id, document.getElementById('foot').textContent]";
    assert_eq!(page.eval(rest).unwrap(), json!([true, "half a sent", "note", "The office"]));
    // And it is not asked again, which it was after a tenth of a second.
    let opened = page.eval("opened").unwrap();
    page.eval("new Promise((done) => setTimeout(done, 1500))").unwrap();
    assert_eq!(page.eval("opened").unwrap(), opened);
}

// Finding 5: it waited for the grace period, and a client may have only so many.
#[test]
fn a_session_ends_when_its_page_is_left() {
    let name = "a_session_ends_when_its_page_is_left";
    let Some(browser) = browser_with_or_skip(name, &[]) else { return };
    let (app, live) = serve();
    let page = browser.page().unwrap();
    // Nobody signs in: Safari has no session over `http://localhost`.
    page.goto(&format!("{app}/lobby")).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let framed = format!("(async () => (await import('{runtime}')).islands[0]?.frames > 0)()");
    page.wait_until(&framed, WAIT).unwrap();
    assert_eq!(live.sessions(), 1);
    page.eval("globalThis.same = true").unwrap();
    page.eval(&format!("import('{runtime}').then((it) => {{ it.navigate('/app/elsewhere'); }})"))
        .unwrap();
    page.wait_until("document.getElementById('yard') !== null", WAIT).unwrap();
    assert_eq!(page.eval("globalThis.same").unwrap(), true, "the page was loaded anew");
    page.wait_until("new Promise((done) => setTimeout(() => done(true), 500))", WAIT).unwrap();
    assert_eq!(live.sessions(), 0);
}
