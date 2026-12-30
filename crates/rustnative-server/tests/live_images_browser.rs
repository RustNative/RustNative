//! The images of a live subtree in a real browser (`L7-F17`): the page and
//! the session name them alike, the browser fetches each once whoever draws
//! it, and a canvas whose image does not come is drawn without it until it
//! does. What travels is `live_images.rs`'s in `rustnative-sync`.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{
    Color, Component, ComponentContext, DrawList, Event, ImageData, LayoutStyle, Node, NodeId,
    Paint, RectF,
};
use rustnative_server::{MethodRouter, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_with_or_skip;
use serde_json::{Value, json};

fn picture(shade: u8) -> ImageData {
    ImageData::rgba(100, 80, [shade, 90, 160, 255].repeat(100 * 80), false).unwrap()
}

/// A canvas with one image and a line of text, and an image.
struct Board {
    shade: u8,
}

impl Component for Board {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { shade: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let area = RectF::new(0.0, 0.0, 100.0, 80.0);
        let drawing = DrawList::new()
            .fill_rect(area, Paint::color(Color::rgb(200, 0, 0)))
            .image(picture(self.shade), area);
        Node::column(
            "board",
            [
                Node::label("shade", self.shade.to_string()),
                Node::canvas(
                    "drawing",
                    drawing,
                    LayoutStyle::default()
                        .width(rustnative_core::SizeMode::Fixed(100))
                        .height(rustnative_core::SizeMode::Fixed(80)),
                ),
                Node::image("photo", picture(self.shade)),
                Node::button("next", "Next"),
                Node::button("back", "Back"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("next") => self.shade += 1,
            Event::Click { target } if target == NodeId::from_key("back") => self.shade -= 1,
            _ => {}
        }
    }
}

struct Boards;

impl LiveApp for Boards {
    type Root = Board;
    fn root(&self, _: Option<Value>) -> Board {
        Board::new(())
    }
}

/// The page the board is on, below an image of the page's own.
struct Wall;

impl Component for Wall {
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
        Node::column("wall", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let live = context.child_with_props::<Live<Board>, _>(
            "live",
            LiveProps::server("/live", ()),
            Live::new,
        );
        Node::column("wall", [Node::image("own", picture(255)), live])
    }
}

fn serve() -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let live = LiveServer::new(Boards, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let page = || async {
        Page::new::<Wall>(Head::new("Wall", "A live subtree's images, for its tests."), ())
            .lang("en")
    };
    let app = ServerApp::new().prefix("/app").route("/", get(page).public());
    let app = live.mount::<()>(app, "/live", MethodRouter::public);
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    format!("http://localhost:{port}/app/")
}

const WAIT: Duration = Duration::from_secs(20);

// L7-F17: every 3 s for as long as the page was open, each a request of the
// client's.
#[test]
fn an_image_that_stays_away_is_asked_for_less_and_less_and_then_no_more() {
    let name = "an_image_that_stays_away_is_asked_for_less_and_less_and_then_no_more";
    let Some(browser) = browser_with_or_skip(
        name,
        &["Page.addScriptToEvaluateOnNewDocument", "Network.setBlockedURLs"],
    ) else {
        return;
    };
    let origin = serve();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let page = browser.page().unwrap();
    // A second is 1 ms, and the waits and what did not come are counted.
    page.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": "globalThis.waits = []; globalThis.errors = 0; \
                 document.addEventListener('error', () => errors++, true); const real = setTimeout; \
                 globalThis.setTimeout = (run, wait, ...rest) => { \
                   if (wait >= 3000) waits.push(wait / 1000); return real(run, wait / 1000, ...rest); };" }),
    )
    .unwrap();
    page.goto(&origin).unwrap();
    let island = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {island}?.frames > 0)()"), WAIT).unwrap();
    page.call("Network.setBlockedURLs", json!({ "urls": ["*/_rn/img/*"] })).unwrap();
    page.eval(
        "(globalThis.taken = 0, new MutationObserver((list) => { taken += list.length; }) \
         .observe(document.getElementById('i0-photo'), { attributeFilter: ['src'] }))",
    )
    .unwrap();
    page.click("#i0-next").unwrap();
    // The drawing's and the node's: asked for ten times each, and after the
    // last no wait begins.
    page.wait_until("errors >= 20", WAIT).unwrap();
    let waits = page.eval("waits.toSorted((a, b) => a - b).join()").unwrap();
    assert_eq!(waits, "3,3,6,6,12,12,24,24,48,48,96,96,192,192,384,384,768,768");
    // The frame named it once; each time after, the address was taken away and
    // put back: WebKit does not ask for one that is only set again.
    assert_eq!(page.eval("taken").unwrap(), 1 + 2 * 9);
}

// L7-F17
#[test]
fn a_live_subtrees_images_in_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "a_live_subtrees_images_in_a_browser",
        &["Page.addScriptToEvaluateOnNewDocument", "Network.setBlockedURLs"],
    ) else {
        return;
    };
    let origin = serve();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let framed = format!("(async () => (await import('{runtime}')).islands[0]?.frames > 0)()");
    let page = browser.page().unwrap();
    // The page's own markup, marked as soon as it is there.
    page.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": "document.addEventListener('DOMContentLoaded', () => { \
                 for (const it of document.querySelectorAll('#i0-drawing image, #i0-photo')) it.mine = true; })" }),
    )
    .unwrap();
    page.goto(&origin).unwrap();
    page.wait_until(&framed, WAIT).unwrap();

    // The first frame is what the page shows: nothing of it was made anew.
    let shown = "[...document.querySelectorAll('#i0-drawing image, #i0-photo')].map((it) => \
                 [it.mine === true, it.getAttribute('href') ?? it.getAttribute('src')])";
    let first = page.eval(shown).unwrap();
    assert_eq!(first[0], first[1], "{first}");
    assert_eq!(first[0][0], true, "{first}");
    assert!(first[0][1].as_str().unwrap().starts_with("/app/_rn/img/"), "{first}");
    let drawn = "Promise.all([...document.querySelectorAll('#i0-drawing image, #i0-photo')] \
                 .map((it) => it.decode())).then(() => true, () => false)";
    assert_eq!(page.eval(drawn).unwrap(), true);

    // Another session draws it: the browser has it.
    let other = browser.page().unwrap();
    other.goto(&origin).unwrap();
    other.wait_until(&framed, WAIT).unwrap();
    assert_eq!(other.eval(drawn).unwrap(), true);
    let address = first[0][1].as_str().unwrap();
    let sent = other
        .eval(&format!(
            "performance.getEntriesByType('resource').filter((it) => it.name.endsWith('{address}')) \
             .map((it) => it.transferSize)"
        ))
        .unwrap();
    assert!(sent.as_array().unwrap().iter().all(|bytes| *bytes == 0), "{sent}");

    // An image that does not come leaves the rest drawn, and is drawn when
    // it does.
    page.call("Network.setBlockedURLs", json!({ "urls": ["*/_rn/img/*"] })).unwrap();
    page.click("#i0-next").unwrap();
    page.wait_until("document.getElementById('i0-shade').textContent === '1'", WAIT).unwrap();
    assert_eq!(page.eval(drawn).unwrap(), false);
    assert_eq!(page.eval("document.querySelectorAll('#i0-drawing rect').length").unwrap(), 1);
    page.call("Network.setBlockedURLs", json!({ "urls": [] })).unwrap();
    page.wait_until(drawn, WAIT).unwrap();

    let console = page.console();
    assert!(
        console
            .iter()
            .all(|line| !line.contains("rn:mismatch") && !line.contains("Content Security Policy")),
        "{console:?}"
    );
}
