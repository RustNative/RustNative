//! Pages (`PLAN.md` Web milestone H): selective attachment, island
//! markup and page data, rendering that waits for data deterministically,
//! streamed boundaries, partial prerendering, forms without JavaScript,
//! and the request's tasks ending with the response.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::must_use_candidate,
    clippy::semicolon_if_nothing_returned,
    missing_docs,
    reason = "tests, with client logic written as an application would"
)]

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Poll, Waker};
use std::time::Duration;

use rustnative_core::i18n::{Catalogues, InvariantLocale, Message};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, CalendarDate, Component, ComponentContext, Event,
    KeyCode, KeyModifiers, KeyNames, Locale, Node, Services, Shortcut, SupervisionPolicy, keys,
};
use rustnative_web::form::form;
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::page::{self, Page, PageContext, Strategy, render, render_streamed};
use rustnative_web::wasm::{WasmProps, WasmSubtree};
use rustnative_web::{Client, Head, RequestInfo, pending, request};
use serde_json::Value;

#[rustnative_web::client]
pub mod counter {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Counter {
        pub count: i32,
    }

    impl Counter {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            if let Event::Click { target } = event
                && target == NodeId::from_key("add")
            {
                self.count += 1;
            }
        }

        pub fn view(&self) -> Node {
            Node::row(
                "counter",
                [Node::label("count", format!("{}", self.count)), Node::button("add", "Add")],
            )
        }
    }
}

fn head() -> Head {
    Head::new("Test", "A page for the tests of the page renderer.")
}

fn cx(path: &str) -> PageContext {
    let mut request = RequestInfo::get(path);
    request.nonce = "n0nce".into();
    request.csrf = "t0ken".into();
    PageContext::new(Some(request))
}

fn page_data(html: &str) -> Value {
    let (_, rest) =
        html.split_once("<script type=\"application/json\" id=\"rn-data\">").expect("page data");
    let (data, _) = rest.split_once("</script>").unwrap();
    serde_json::from_str(data).unwrap()
}

/// A static root with a client component inside a column, which is
/// disabled when the props are negative.
struct WithIsland(i32);
impl Component for WithIsland {
    type Props = i32;
    type Message = ();
    fn new(props: i32) -> Self {
        Self(props)
    }
    fn props(&self) -> &i32 {
        &self.0
    }
    fn set_props(&mut self, props: i32) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<counter::Counter>, _>(
            "counter",
            counter::Counter { count: 3 },
            Client::new,
        );
        Node::column("page", [Node::label("title", "Counter"), island]).disabled(self.0 < 0)
    }
}

/// Shows one of its two props.
struct Account((String, String));
impl Component for Account {
    type Props = (String, String);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        Node::label("name", &self.0.0)
    }
    fn update(&mut self, _: Event) {}
}

/// A page with `Account` held on the server, and a counter that the browser
/// takes over.
struct WithLive;
impl Component for WithLive {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let held = context.child_with_props::<Live<Account>, _>(
            "held",
            LiveProps::server("/live/account", ("Ada".into(), "planted-secret".into())),
            Live::new,
        );
        let auto = context.child_with_props::<Live<Client<counter::Counter>>, _>(
            "auto",
            LiveProps::auto("/live/counter", counter::Counter { count: 3 }),
            Live::new,
        );
        Node::column("page", [held, auto])
    }
}

// L7-F8: the props of a component that never leaves the server were in the
// page's data, with what it shows nobody.
#[test]
fn a_page_has_the_props_of_a_live_component_only_for_a_client_module() {
    let rendered = render(Page::new::<WithLive>(head(), ()), &cx("/"));
    assert!(rendered.html.contains("Ada"), "its first paint is there");
    assert!(!rendered.html.contains("planted-secret"), "{}", rendered.html);
    let islands = &page_data(&rendered.html)["islands"];
    let held = islands.as_array().unwrap().iter().find(|island| island["url"] == "/live/account");
    assert_eq!(held.unwrap()["s"], Value::Null);
    let auto = islands.as_array().unwrap().iter().find(|island| island["url"] == "/live/counter");
    assert_eq!(auto.unwrap()["s"], serde_json::json!({ "count": 3 }));
}

/// A page with a live part at its own address.
struct WithPart;
impl Component for WithPart {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::here("part", ("Ada".into(), String::new()));
        let part = context.child_with_props::<Live<Account>, _>("part", props, Live::new);
        Node::column("page", [part])
    }
}

// The path went into the address as it was sent, and `//evil.example` is
// another host's: a link to `https://app.example//evil.example`, which the
// route `/:name` answers, sent the part's connection there.
#[test]
fn a_live_part_at_its_pages_address_stays_on_the_pages_host() {
    let url = |path: &str| {
        let rendered = render(Page::new::<WithPart>(head(), ()), &cx(path));
        page_data(&rendered.html)["islands"][0]["url"].as_str().unwrap().to_owned()
    };
    assert_eq!(url("/evil.example"), "/evil.example?_rn_live=part");
    assert_eq!(url("/a//b?c=//d"), "/a//b?c=//d&_rn_live=part", "only the beginning counts");
    assert_eq!(url("/"), "/?_rn_live=part");
    // A browser reads `\\` as `/`, and passes over a tab.
    for path in ["//", "///", "/\\", "\\\\", "/\t/", "/\\/"] {
        assert_eq!(url(&format!("{path}evil.example")), "/evil.example?_rn_live=part", "{path:?}");
        let with_query = url(&format!("{path}evil.example/x?a=1"));
        assert_eq!(with_query, "/evil.example/x?a=1&_rn_live=part", "{path:?}");
    }
}

struct Static;
impl Component for Static {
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
        Node::column("page", [Node::label("title", "Nothing interactive")])
    }
    fn update(&mut self, _: Event) {}
}

#[test]
fn a_page_with_no_island_ships_no_javascript() {
    let rendered = render(Page::new::<Static>(head(), ()), &cx("/"));
    assert!(!rendered.html.contains("<script"), "{}", rendered.html);
    assert_eq!(rendered.modules, [] as [&rustnative_web::ClientModule; 0]);
    assert!(rendered.html.contains("<style data-rn nonce=\"n0nce\">"));
}

#[test]
fn an_island_is_marked_with_its_local_ids_and_its_page_data() {
    let rendered = render(Page::new::<WithIsland>(head(), 0), &cx("/"));
    let html = &rendered.html;
    // The island's root, marked, with ids the browser's realizer gives.
    assert!(html.contains("<div id=\"i0-counter\""), "{html}");
    assert!(html.contains("data-rn-i=\"0\""), "{html}");
    assert!(html.contains("<span id=\"i0-count\""), "{html}");
    assert!(html.contains("<button type=\"button\" id=\"i0-add\""), "{html}");
    // Outside the island, ids are the page's.
    assert!(html.contains("<span id=\"title\""), "{html}");
    let data = page_data(html);
    let island = &data["islands"][0];
    assert_eq!(island["kind"], "client");
    assert_eq!(island["s"], serde_json::json!({ "count": 3 }));
    assert_eq!(island["flow"]["t"], "column");
    let module = counter::__RUSTNATIVE_CLIENT_MODULE.url("/_rn/");
    assert_eq!(island["m"], module);
    // Exactly its module, preloaded, and the runtime.
    assert_eq!(rendered.modules.len(), 1);
    assert!(html.contains(&format!("<link rel=\"modulepreload\" href=\"{module}\">")));
    assert_eq!(html.matches("<script type=\"module\"").count(), 1);
    assert!(html.contains(&rustnative_web::runtime::runtime_url("/_rn/")));
    assert!(html.contains("nonce=\"n0nce\"></script>"));
}

// U36 M7: the browser realized it enabled, and so did its first render.
#[test]
fn an_island_in_a_disabled_container_is_told_it_is_disabled() {
    let rendered = render(Page::new::<WithIsland>(head(), -1), &cx("/"));
    let island = &page_data(&rendered.html)["islands"][0];
    assert_eq!(island["flow"]["disabled"], true);
    let button = rendered.html.split("<button").nth(1).unwrap().split('>').next().unwrap();
    assert!(button.contains(" disabled"), "{button}");
    let enabled = render(Page::new::<WithIsland>(head(), 0), &cx("/"));
    assert_eq!(page_data(&enabled.html)["islands"][0]["flow"].get("disabled"), None);
}

#[test]
fn a_client_only_page_leaves_the_island_to_the_browser() {
    let page = Page::new::<WithIsland>(head(), 0).strategy(Strategy::ClientOnly);
    let rendered = render(page, &cx("/"));
    assert!(rendered.html.contains("data-rn-fresh"), "{}", rendered.html);
    assert!(!rendered.html.contains("id=\"i0-count\""));
    assert_eq!(page_data(&rendered.html)["islands"][0]["fresh"], true);
}

/// A page whose root loads its data in a task.
struct Loads {
    notes: Option<Vec<String>>,
    delay: Duration,
}
impl Component for Loads {
    type Props = u64;
    type Message = Vec<String>;
    fn new(delay: u64) -> Self {
        Self { notes: None, delay: Duration::from_millis(delay) }
    }
    fn props(&self) -> &u64 {
        &0
    }
    fn set_props(&mut self, _: u64) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, notes: Vec<String>) {
        self.notes = Some(notes);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, Vec<String>>) -> Node {
        if self.notes.is_none() && context.task_scope().task_count() == 0 {
            let delay = context.sleep(self.delay);
            context.spawn(async move {
                delay.await;
                vec!["first".to_owned(), "second".to_owned()]
            });
        }
        let list = self.notes.as_ref().map(|notes| {
            Node::column(
                "list",
                notes
                    .iter()
                    .enumerate()
                    .map(|(index, note)| Node::label(format!("n{index}"), note.clone())),
            )
        });
        Node::column(
            "page",
            [
                Node::label("title", "Notes"),
                pending(context, "notes", list, || Node::label("loading", "Loading…")),
            ],
        )
    }
}

#[test]
fn a_render_waits_for_its_data_the_same_way_every_time() {
    let first = render(Page::new::<Loads>(head(), 0), &cx("/")).html;
    assert!(first.contains(">second</span>"), "{first}");
    assert!(!first.contains("Loading"), "{first}");
    for _ in 0..50 {
        assert_eq!(render(Page::new::<Loads>(head(), 0), &cx("/")).html, first);
    }
}

#[test]
fn a_streamed_page_sends_the_fallback_first_and_fills_it_in_place() {
    let mut chunks = Vec::new();
    let page = Page::new::<Loads>(head(), 30).strategy(Strategy::Streamed);
    render_streamed(page, &cx("/"), None, &mut |chunk| {
        chunks.push(chunk);
        true
    });
    assert!(chunks.len() >= 3, "{chunks:#?}");
    let shell = &chunks[0];
    assert!(shell.contains(">Loading…</span>") && shell.contains("aria-busy=\"true\""), "{shell}");
    assert!(shell.contains("function rnFill"), "the fill script comes with the shell");
    // What is still to come may be a list, and the head is sent now.
    let note = format!("<script nonce=\"n0nce\">{}</script>", page::NOTE_SCROLLING);
    assert!(shell.contains(&note), "{shell}");
    assert!(!shell.contains(">second<"));
    let fill = &chunks[1];
    assert!(
        fill.contains("<template id=\"rn-f-notes\">") && fill.contains(">second</span>"),
        "{fill}"
    );
    assert!(fill.contains("<script nonce=\"n0nce\">rnFill(\"notes\")</script>"), "{fill}");
    assert!(chunks.last().unwrap().ends_with("</body></html>"));
}

/// A page whose boundary is an ordinary column once its data has come.
struct LoadsPlain {
    loaded: bool,
}
impl Component for LoadsPlain {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { loaded: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.loaded = true;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.loaded {
            return Node::column("page", [Node::column("late", [Node::label("it", "Arrived")])]);
        }
        if context.task_scope().task_count() == 0 {
            let delay = context.sleep(Duration::from_millis(20));
            context.spawn(delay);
        }
        let late = pending(context, "late", None, || Node::label("loading", "Loading…"));
        Node::column("page", [late])
    }
}

// The same as an address of an earlier pass (L7-F1): a boundary that was one
// stayed open, and its content was never sent.
#[test]
fn a_boundary_that_becomes_an_ordinary_node_is_filled() {
    let mut chunks = Vec::new();
    let page = Page::new::<LoadsPlain>(head(), ()).strategy(Strategy::Streamed);
    render_streamed(page, &cx("/"), None, &mut |chunk| {
        chunks.push(chunk);
        true
    });
    assert!(chunks[0].contains("Loading…") && !chunks[0].contains("Arrived"), "{chunks:#?}");
    let fill = &chunks[1];
    assert!(fill.contains("<template id=\"rn-f-late\">") && fill.contains("Arrived"), "{fill}");
}

thread_local! {
    /// How many chunks the reader of this thread's page has, and who waits
    /// for more.
    static CAME: Cell<usize> = const { Cell::new(0) };
    static AWAITED: RefCell<Vec<Waker>> = const { RefCell::new(Vec::new()) };
}

fn came(chunks: usize) {
    CAME.set(chunks);
    AWAITED.take().into_iter().for_each(Waker::wake);
}

/// Waits until the reader has `chunks` chunks.
async fn arrival(chunks: usize) {
    std::future::poll_fn(|context| {
        if CAME.get() >= chunks {
            return Poll::Ready(());
        }
        AWAITED.with_borrow_mut(|awaited| awaited.push(context.waker().clone()));
        Poll::Pending
    })
    .await;
}

/// A page in steps, each once its reader has so many chunks: `$at` counts
/// the steps.
macro_rules! in_steps {
    ($name:ident, $steps:expr, |$at:ident, $context:ident| $view:expr) => {
        struct $name {
            at: u32,
        }
        impl Component for $name {
            type Props = ();
            type Message = u32;
            fn new((): ()) -> Self {
                Self { at: 0 }
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::column("page", [])
            }
            fn update(&mut self, _: Event) {}
            fn message(&mut self, at: u32) {
                self.at = at;
            }
            fn render(&mut self, $context: &mut ComponentContext<'_, u32>) -> Node {
                if self.at == 0 && $context.task_scope().task_count() == 0 {
                    for (at, chunks) in (1..).zip($steps) {
                        $context.spawn(async move {
                            arrival(chunks).await;
                            at
                        });
                    }
                }
                let $at = self.at;
                $view
            }
        }
    };
}

/// A boundary `key` that has `text` once `there`, and says that it waits.
fn wait_for(context: &ComponentContext<'_, u32>, key: &str, there: bool, text: &str) -> Node {
    let loaded = there.then(|| Node::label(format!("{key}-text"), text));
    pending(context, key, loaded, || Node::label(format!("{key}-wait"), format!("({key})")))
}

in_steps!(Nested, [1, 2, 3], |at, context| {
    let outer = (at > 0).then(|| {
        let middle = (at > 1).then(|| {
            let [left, right] =
                ["left", "right"].map(|key| wait_for(context, key, at > 2, &key.to_uppercase()));
            Node::column("pair", [left, right])
        });
        pending(context, "middle", middle, || Node::label("middle-wait", "(middle)"))
    });
    Node::column("page", [pending(context, "outer", outer, || Node::label("o", "(outer)"))])
});

in_steps!(InnerFirst, [1, 1], |at, context| {
    let inner = wait_for(context, "inner", at > 0, "INNER");
    let outer = (at > 1).then_some(inner);
    Node::column("page", [pending(context, "outer", outer, || Node::label("o", "(outer)"))])
});

in_steps!(Leaves, [1, 2, 3], |at, context| {
    let outer = (at > 0).then(|| {
        let mut shown = vec![wait_for(context, "stays", at > 2, "STAYS")];
        if at < 2 {
            shown.push(wait_for(context, "goes", false, ""));
        }
        Node::column("both", shown)
    });
    Node::column("page", [pending(context, "outer", outer, || Node::label("o", "(outer)"))])
});

in_steps!(Missing, [1], |at, context| {
    if at > 0 {
        Node::label("missing", "MISSING")
    } else {
        Node::column("page", [wait_for(context, "found", false, "")])
    }
});

in_steps!(Load, [2], |at, context| {
    assert!(at == 0, "a load that fails on purpose");
    let [first, second] = ["first", "second"].map(|key| wait_for(context, key, false, ""));
    Node::column("load", [first, second])
});

in_steps!(Fails, [1, 2, 3], |at, context| {
    let outer = (at > 0).then(|| {
        let load = context.boundary::<Load>("load", (), SupervisionPolicy::Isolate, |_| {
            Node::label("failed", "FAILED")
        });
        let beside = wait_for(context, "beside", at > 1, "BESIDE");
        Node::column("both", [load, beside, wait_for(context, "stays", at > 2, "STAYS")])
    });
    Node::column("page", [pending(context, "outer", outer, || Node::label("o", "(outer)"))])
});

in_steps!(AtOnce, [2], |at, context| {
    let asked = request(context).is_some();
    let asked = wait_for(context, "asked", asked, "ASKED");
    Node::column("page", [asked, wait_for(context, "late", at > 0, "LATE")])
});

/// What is sent of the page of `C`, streamed whole and behind a cached shell,
/// to a reader that leaves once `enough` says so of what has come.
fn sent_until<C>(enough: fn(&[String]) -> bool) -> [Vec<String>; 2]
where
    C: Component<Props = ()> + 'static,
{
    let page = || Page::new::<C>(head(), ());
    came(0);
    let shell = page::prerender_shell(&page().partial(), &cx("/"));
    [(page().strategy(Strategy::Streamed), None), (page().partial(), Some(&shell))].map(
        |(page, shell)| {
            let mut chunks = Vec::new();
            came(0);
            render_streamed(page, &cx("/"), shell, &mut |chunk| {
                assert!(!chunk.is_empty(), "after {chunks:#?}");
                chunks.push(chunk);
                came(chunks.len());
                !enough(&chunks)
            });
            chunks
        },
    )
}

/// All that is sent of the page of `C`, streamed whole and behind a cached
/// shell. Each ends once.
fn sent<C: Component<Props = ()> + 'static>() -> [Vec<String>; 2] {
    let sent = sent_until::<C>(|_| false);
    for chunks in &sent {
        let (last, before) = chunks.split_last().unwrap();
        assert!(last.ends_with("</body></html>"), "{chunks:#?}");
        assert!(before.iter().all(|chunk| !chunk.contains("</body>")), "{chunks:#?}");
    }
    sent
}

/// Which of `chunks` fill the element `id`.
fn filled(chunks: &[String], id: &str) -> Vec<usize> {
    let template = format!("<template id=\"rn-f-{id}\">");
    (0..chunks.len()).filter(|at| chunks[*at].contains(&template)).collect()
}

/// Asserts that a browser shows `with` of `chunks` in the end, and `without`
/// where it runs no script.
fn assert_shown(test: &str, chunks: &[String], with: &str, without: &str) {
    let needs = ["Emulation.setScriptExecutionDisabled"];
    let Some(browser) = rustnative_web_testing::browser_with_or_skip(test, &needs) else { return };
    let server = rustnative_web_testing::StaticServer::start().unwrap();
    server.set("/", rustnative_web_testing::Response::ok("text/html", chunks.concat()));
    for (scripts, expected) in [(true, with), (false, without)] {
        let page = browser.page().unwrap();
        page.set_script_enabled(scripts).unwrap();
        page.goto(&server.url("/")).unwrap();
        let shown = "document.body.innerText.split(/\\s+/).filter(Boolean).join(' ')";
        assert_eq!(page.eval(shown).unwrap(), expected, "scripts: {scripts}");
        let busy = page.eval("document.querySelectorAll('[aria-busy]').length > 0").unwrap();
        assert_eq!(busy, !scripts, "scripts: {scripts}");
    }
}

// Found in the review of web-notes-per-render, as the tests below: only the
// boundaries of the first bytes were ever filled. One that came with the
// content of another was busy for good.
#[test]
fn a_boundary_in_the_content_of_another_is_filled_too() {
    let test = "a_boundary_in_the_content_of_another_is_filled_too";
    for chunks in sent::<Nested>() {
        let at = ["outer", "middle", "left", "right"].map(|id| filled(&chunks, id));
        assert_eq!(at, [[1], [2], [3], [3]], "{chunks:#?}");
        assert!(chunks[1].contains("(middle)") && chunks[2].contains("(left)"), "{chunks:#?}");
        assert_shown(test, &chunks, "LEFT RIGHT", "(outer)");
    }
}

#[test]
fn a_boundary_that_is_there_before_the_one_around_it_comes_with_it() {
    let test = "a_boundary_that_is_there_before_the_one_around_it_comes_with_it";
    for chunks in sent::<InnerFirst>() {
        assert_eq!([filled(&chunks, "outer").len(), filled(&chunks, "inner").len()], [1, 0]);
        assert!(!chunks.concat().contains("(inner)"), "{chunks:#?}");
        assert_shown(test, &chunks, "INNER", "(outer)");
    }
}

// Nothing was sent for it, and its fallback stayed.
#[test]
fn a_boundary_that_the_page_has_no_more_leaves_it() {
    let test = "a_boundary_that_the_page_has_no_more_leaves_it";
    for chunks in sent::<Leaves>() {
        assert_shown(test, &chunks, "STAYS", "(outer)");
    }
    for chunks in sent::<Missing>() {
        assert_shown(test, &chunks, "MISSING", "(found)");
    }
}

#[test]
fn a_boundary_whose_component_fails_shows_what_stands_in_for_it() {
    let test = "a_boundary_whose_component_fails_shows_what_stands_in_for_it";
    for chunks in sent::<Fails>() {
        // Once for both boundaries of it, with what was there beside them.
        let at = ["outer", "both", "beside", "stays"].map(|id| filled(&chunks, id));
        assert_eq!(at, [vec![1], vec![2], vec![], vec![3]], "{chunks:#?}");
        assert_eq!(chunks[2].matches("<template").count(), 1, "{}", chunks[2]);
        assert_shown(test, &chunks, "FAILED BESIDE STAYS", "(outer)");
    }
}

// What the request alone settles waited for the next boundary to change.
#[test]
fn what_a_cached_shell_leaves_open_is_sent_as_soon_as_it_is_there() {
    let [_, chunks] = sent::<AtOnce>();
    assert_eq!([filled(&chunks, "asked"), filled(&chunks, "late")], [[1], [2]], "{chunks:#?}");
}

#[test]
fn a_reader_that_leaves_between_two_boundaries_stops_the_render() {
    for chunks in sent_until::<Nested>(|chunks| chunks.len() == 2) {
        assert_eq!(chunks.len(), 2, "{chunks:#?}");
        assert_eq!(filled(&chunks, "outer"), [1]);
    }
}

/// A page that has another boundary each time one is there.
struct Endless(u64);
impl Component for Endless {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.0 += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.spawn(std::future::ready(()));
        let next = pending(context, &format!("next-{}", self.0), None, || Node::label("w", "…"));
        Node::column("page", [next])
    }
}

#[test]
fn a_page_whose_boundaries_never_end_ends_with_its_budget() {
    let budget = Duration::from_millis(100);
    let page = Page::new::<Endless>(head(), ()).strategy(Strategy::Streamed).budget(budget);
    let (mut end, mut came) = (String::new(), 0);
    render_streamed(page, &cx("/"), None, &mut |chunk| {
        end = chunk;
        came += 1;
        came < 100_000
    });
    assert!(end.ends_with("</body></html>"), "it goes on after {came} chunks");
}

#[test]
fn a_boundary_past_the_budget_stays_its_fallback() {
    let mut chunks = Vec::new();
    let page = Page::new::<Loads>(head(), 5_000)
        .strategy(Strategy::Streamed)
        .budget(Duration::from_millis(50));
    render_streamed(page, &cx("/"), None, &mut |chunk| {
        chunks.push(chunk);
        true
    });
    let all = chunks.concat();
    assert!(all.contains("Loading…") && !all.contains("second"), "{all}");
    assert!(all.ends_with("</body></html>"));
}

/// A page whose greeting reads the request.
struct Greets {
    name: Option<String>,
}
impl Component for Greets {
    type Props = ();
    type Message = String;
    fn new((): ()) -> Self {
        Self { name: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, name: String) {
        self.name = Some(name);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, String>) -> Node {
        if self.name.is_none()
            && context.task_scope().task_count() == 0
            && let Some(request) = request(context)
        {
            let name = request.query_param("name").unwrap_or_default();
            context.spawn(async move { name });
        }
        let greeting =
            self.name.as_ref().map(|name| Node::label("hello", format!("Hello, {name}")));
        Node::column(
            "page",
            [
                Node::label("title", "Greetings"),
                pending(context, "greeting", greeting, || Node::label("wait", "…")),
            ],
        )
    }
}

#[test]
fn a_partial_page_caches_its_shell_and_streams_its_hole() {
    let page = Page::new::<Greets>(head(), ()).partial();
    let shell = page::prerender_shell(&page, &cx("/greet"));
    let html = shell.html("one");
    assert!(html.contains(">Greetings</span>") && html.contains(">…</span>"), "{html}");
    assert!(!html.contains("Hello"));
    assert_eq!(shell.holes, vec!["greeting".to_owned()]);

    // Rendered with no request, the shell has no nonce of its own — never
    // an empty one, which the policy would block — and each response that
    // sends it gives it its own.
    assert!(html.contains("nonce=\"one\""), "{html}");
    assert!(!html.contains("nonce=\"\""));

    let mut chunks = Vec::new();
    let rendered = render_streamed(page, &cx("/greet?name=Ada"), Some(&shell), &mut |chunk| {
        chunks.push(chunk);
        true
    });
    assert!(
        chunks[0].starts_with(&shell.html("n0nce")),
        "the cached shell goes first, with this response's nonce"
    );
    assert!(chunks.concat().contains(">Hello, Ada</span>"));
    assert!(rendered.dynamic, "the greeting read the request");

    let explained = page::explain(&Page::new::<Greets>(head(), ()).partial(), &cx("/greet"));
    assert_eq!(explained["boundaries"][0]["boundary"], "greeting");
    assert_eq!(explained["boundaries"][0]["static"], false);
}

/// A page whose text is what a shell's nonce marker looks like.
struct Says;
impl Component for Says {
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
        Node::label("text", "rn-nonce-0 rn-shell-nonce-placeholder")
    }
    fn update(&mut self, _: Event) {}
}

// L7-F17
#[test]
fn a_shells_nonce_goes_only_where_the_shell_has_one() {
    let page = Page::new::<Says>(head(), ()).partial();
    let html = page::prerender_shell(&page, &cx("/")).html("s3cret");
    assert!(html.contains("rn-nonce-0 rn-shell-nonce-placeholder</span>"), "{html}");
    assert!(html.contains("<style data-rn nonce=\"s3cret\">"), "{html}");
}

/// A counter outside a boundary whose count changes while the page
/// streams, one inside it, and one after it.
struct Streams {
    /// How many of its two boundaries have their data.
    ready: i32,
}
impl Component for Streams {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { ready: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn message(&mut self, (): ()) {
        self.ready += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let first = self.ready == 0 && context.task_scope().task_count() == 0;
        if first && request(context).is_some() {
            for after in [5, 60] {
                let slept = context.sleep(Duration::from_millis(after));
                context.spawn(slept);
            }
        }
        let island = |context: &mut ComponentContext<'_, ()>, key: &str, count| {
            context.child_with_props::<Client<counter::Counter>, _>(
                key,
                counter::Counter { count },
                Client::new,
            )
        };
        // The boundary that is filled last comes first, and what was sent
        // before it changes as it is filled: a position given anew then
        // would be another island's.
        let a = island(context, "a", 10 + self.ready);
        let b = island(context, "b", 20);
        let last = (self.ready > 1).then(|| island(context, "last", 40));
        let last = pending(context, "wait-last", last, || Node::label("later-last", "…"));
        let late = (self.ready > 0).then(|| island(context, "late", 29 + self.ready));
        let late = pending(context, "wait", late, || Node::label("later", "…"));
        Node::column("page", [a, b, last, late])
    }
}

/// Each island's index with its count.
type Counts = Vec<(u64, String)>;

/// Each island's index with the count its markup shows, and with the count
/// its data has.
fn bindings(html: &str) -> (Counts, Counts) {
    let shown = html
        .split("data-rn-i=\"")
        .skip(1)
        .map(|part| {
            let (index, rest) = part.split_once('"').unwrap();
            let label = rest.split_once("</span>").unwrap().0;
            (index.parse().unwrap(), label.rsplit('>').next().unwrap().to_owned())
        })
        .collect();
    let data = html.split_once("id=\"rn-data\">").unwrap().1.split_once("</script>").unwrap().0;
    let data: Value = serde_json::from_str(data).unwrap();
    let specs = data["islands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|spec| (spec["i"].as_u64().unwrap(), spec["s"]["count"].to_string()))
        .collect();
    (shown, specs)
}

// L7-F19, L7.12
#[test]
fn every_streamed_island_attaches_to_the_markup_its_state_made() {
    let page = || Page::new::<Streams>(head(), ());
    let stream = |page: Page, shell: Option<&page::Shell>| {
        let mut html = String::new();
        render_streamed(page, &cx("/"), shell, &mut |chunk| {
            html.push_str(&chunk);
            true
        });
        html
    };
    let streamed = stream(page().strategy(Strategy::Streamed), None);
    let shell = page::prerender_shell(&page().partial(), &cx("/"));
    let partial = stream(page().partial(), Some(&shell));
    for html in [streamed, partial] {
        let (mut shown, specs) = bindings(&html);
        shown.sort();
        assert_eq!(shown, specs, "{html}");
        let counts: Vec<&str> = specs.iter().map(|(_, count)| count.as_str()).collect();
        assert_eq!(counts.len(), 4, "{html}");
        assert_eq!(counts[..2], ["10", "20"], "{html}");
    }
}

// Web review, 11: a page that was streamed, or whose shell was kept, loaded
// the site's font and never used it.
#[test]
fn a_page_has_the_sites_font_faces_however_it_is_sent() {
    let mut cx = cx("/");
    cx.fonts.push(Arc::new(rustnative_web::fonts::FontFace {
        url: "/_rn/f/site.ttf".into(),
        bytes: Vec::new(),
        css: "@font-face{font-family:Site;src:url(/_rn/f/site.ttf)}".into(),
    }));
    let page = || Page::new::<Streams>(head(), ());
    let stream = |page: Page, shell: Option<&page::Shell>| {
        let mut html = String::new();
        render_streamed(page, &cx, shell, &mut |chunk| {
            html.push_str(&chunk);
            true
        });
        html
    };
    let shell = page::prerender_shell(&page().partial(), &cx);
    for (how, html) in [
        ("whole", render(page(), &cx).html),
        ("streamed", stream(page().strategy(Strategy::Streamed), None)),
        ("partial", stream(page().partial(), Some(&shell))),
    ] {
        assert!(html.contains("rel=\"preload\" as=\"font\""), "{how}: {html}");
        assert_eq!(html.matches("@font-face{font-family:Site").count(), 1, "{how}: {html}");
    }
}

/// A drawing with a photograph in it, and the photograph itself.
struct Described;
impl Component for Described {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let described = |key: &str, by: &str| {
            Node::button(key, key).with_accessibility(
                AccessibilityInfo::new(AccessibilityRole::Button).described_by(by),
            )
        };
        Node::column(
            "page",
            [
                context.child::<Says>("first"),
                context.child::<Says>("second"),
                Node::label("hint", "Leaves the page"),
                described("own", "hint"),
                described("theirs", "text"),
            ],
        )
    }
}

// L7-F17: two components have a `text`, so naming it from outside them is
// naming neither; before, it was whichever a hash map gave first.
#[test]
fn a_relationship_names_a_node_of_its_own_component_only() {
    let html = render(Page::new::<Described>(head(), ()), &cx("/described")).html;
    let described = |text: &str| {
        let button = html.split("<button").find(|part| part.contains(&format!(">{text}</button>")));
        button.unwrap().split('>').next().unwrap().contains("aria-describedby=")
    };
    assert!(described("own"), "{html}");
    assert!(!described("theirs"), "{html}");
}

/// The keys of a shortcut, as its reader's keyboard has them.
struct Keys;
impl Component for Keys {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let every = KeyModifiers { shift: true, ctrl: true, alt: true, meta: true };
        let shortcut = Shortcut::new(KeyCode::Character('s'), every);
        Node::label("keys", shortcut.label_for(context.env(&keys::KEY_NAMES)))
    }
}

// A page showed the keys of the machine that rendered it.
#[test]
fn a_page_shows_its_readers_keys_and_never_the_servers() {
    let text = |cx: &PageContext| render(Page::new::<Keys>(head(), ()), cx).html;
    let shared = text(&cx("/"));
    assert!(shared.contains(">Ctrl+Alt+Shift+Meta+S<"), "{shared}");
    for (header, platform, keys) in [
        ("sec-ch-ua-platform", "\"macOS\"", "⌃⌥⇧⌘S"),
        ("sec-ch-ua-platform", "\"Windows\"", "Ctrl+Alt+Shift+Win+S"),
        ("sec-ch-ua-platform", "\"Android\"", "Ctrl+Alt+Shift+Meta+S"),
        ("user-agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X)", "⌃⌥⇧⌘S"),
        ("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:140.0)", "Ctrl+Alt+Shift+Super+S"),
        ("user-agent", "Mozilla/5.0 (Android 16; Mobile; rv:140.0)", "Ctrl+Alt+Shift+Meta+S"),
        ("user-agent", "Mozilla/5.0 (Linux; Android 16)", "Ctrl+Alt+Shift+Meta+S"),
    ] {
        let mut cx = cx("/");
        let request = cx.request.as_mut().unwrap();
        request.headers = vec![(header.to_owned(), platform.to_owned())].into();
        cx.key_names = request.key_names();
        let html = text(&cx);
        assert!(html.contains(&format!(">{keys}<")), "{platform}: {html}");
    }
}

/// [`Keys`] in the page, in a WebAssembly subtree and in a live session.
struct Everywhere;
impl Component for Everywhere {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let module = WasmProps::new("keys", "keys", ());
        let session = LiveProps::server("/live", ());
        let children = [
            context.child::<Keys>("page"),
            context.child_with_props::<WasmSubtree<Keys>, _>("module", module, WasmSubtree::new),
            context.child_with_props::<Live<Keys>, _>("session", session, Live::new),
        ];
        Node::column("page", children)
    }
}

// A module and a session do not know the reader's keys, and take the page's
// markup over: the page writes there what they will.
#[test]
fn what_a_module_or_a_session_takes_over_has_the_neutral_names() {
    let mut cx = cx("/");
    cx.key_names = KeyNames::Apple;
    let html = render(Page::new::<Everywhere>(head(), ()), &cx).html;
    assert_eq!(html.matches(">⌃⌥⇧⌘S<").count(), 1, "{html}");
    assert_eq!(html.matches(">Ctrl+Alt+Shift+Meta+S<").count(), 2, "{html}");
}

struct Gallery;
impl Component for Gallery {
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
        let photo =
            rustnative_core::ImageData::rgba(200, 100, vec![90; 200 * 100 * 4], false).unwrap();
        let area = rustnative_core::RectF::new(0.0, 0.0, 200.0, 100.0);
        let drawing = rustnative_core::DrawList::new().image(photo.clone(), area);
        let layout = rustnative_core::LayoutStyle::new();
        Node::column(
            "page",
            [Node::canvas("drawing", drawing, layout), Node::image("photo", photo)],
        )
    }
    fn update(&mut self, _: Event) {}
}

// L7-F13, L7-F17
#[test]
fn a_pages_images_are_files_under_the_applications_prefix() {
    let images = Arc::new(rustnative_web::image::ImageStore::new());
    let mut cx = cx("/app/gallery");
    cx.assets = "/app/_rn/".into();
    cx.images = Some(Arc::clone(&images));
    let html = render(Page::new::<Gallery>(head(), ()), &cx).html;
    assert!(!html.contains("data:image"), "{html}");
    let files = images.files();
    assert_eq!(files.len(), 1);
    let address = format!("/app/_rn/{}", files.keys().next().unwrap());
    assert!(html.contains(&format!("href=\"{address}\"")), "the drawing's: {html}");
    assert!(html.contains(&format!("src=\"{address}\"")), "{html}");
}

struct InTheBrowser;
impl Component for InTheBrowser {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        let props = WasmProps::new("gallery", "gallery", ());
        context.child_with_props::<WasmSubtree<Gallery>, _>("gallery", props, WasmSubtree::new)
    }
}

// L7-F17: the browser draws the subtree again and has no store: its markup
// carries the images, unlike a live subtree's.
#[test]
fn a_subtree_the_browser_renders_carries_its_images() {
    let images = Arc::new(rustnative_web::image::ImageStore::new());
    let mut cx = cx("/");
    cx.images = Some(Arc::clone(&images));
    let html = render(Page::new::<InTheBrowser>(head(), ()), &cx).html;
    assert_eq!(html.matches("data:image/webp").count(), 2, "{html}");
    assert!(images.files().is_empty());
}

#[test]
fn only_a_page_with_a_webassembly_subtree_asks_for_the_runtimes_part_for_one() {
    let part = rustnative_web::runtime::runtime_wasm_url("/_rn/");
    let preload = format!("<link rel=\"modulepreload\" href=\"{part}\">");
    let html = render(Page::new::<InTheBrowser>(head(), ()), &cx("/")).html;
    assert_eq!(html.matches(&preload).count(), 1, "{html}");
    // No page asks for the part that answers a tool's questions.
    let inspect = rustnative_web::runtime::runtime_inspect_url("/_rn/");
    assert!(!html.contains(&inspect), "{html}");
    let html = render(Page::new::<WithIsland>(head(), 0), &cx("/")).html;
    assert!(!html.contains(&part) && !html.contains(&inspect), "{html}");
}

in_steps!(LiveLater, [1], |at, context| {
    let props = LiveProps::server("/live", ());
    let live =
        (at > 0).then(|| context.child_with_props::<Live<Labelled>, _>("live", props, Live::new));
    Node::column("page", [pending(context, "later", live, || Node::label("wait", "(live)"))])
});

in_steps!(LiveAtOnce, [1], |at, context| {
    let props = LiveProps::server("/live", ());
    let live = context.child_with_props::<Live<Labelled>, _>("live", props, Live::new);
    Node::column("page", [live, wait_for(context, "later", at > 0, "LATER")])
});

// The split of the runtime: the page names the part, once and beside the
// runtime, whenever its first live subtree is rendered.
#[test]
fn only_a_page_with_a_live_subtree_names_the_runtimes_part_for_one() {
    let part = rustnative_web::runtime::runtime_live_url("/_rn/");
    let runtime = rustnative_web::runtime::runtime_url("/_rn/");
    let scripts = format!(
        "</script><script type=\"module\" async src=\"{part}\" nonce=\"n0nce\"></script>\
         <script type=\"module\" src=\"{runtime}\" nonce=\"n0nce\"></script></body></html>"
    );
    let whole = render(Page::new::<WithLive>(head(), ()), &cx("/")).html;
    let late = sent::<LiveLater>().map(|chunks| chunks.concat());
    let early = sent::<LiveAtOnce>().map(|chunks| chunks.concat());
    for html in [whole].into_iter().chain(late).chain(early) {
        assert!(html.ends_with(&scripts), "{html}");
        assert_eq!(html.matches("rn-live.").count(), 1, "{html}");
    }
    let mut offline = cx("/");
    offline.pwa = Some(Arc::new(rustnative_web::pwa::Pwa::new("Offline")));
    for html in [
        render(Page::new::<WithIsland>(head(), 0), &cx("/")).html,
        render(Page::new::<InTheBrowser>(head(), ()), &cx("/")).html,
        render(Page::new::<Static>(head(), ()), &offline).html,
    ] {
        assert!(html.contains(&runtime) && !html.contains("rn-live."), "{html}");
    }
}

// So a frame brings a page no subtree whose part it has not: only what a page
// renders is registered as one.
#[test]
fn a_sessions_frame_begins_no_subtree_of_its_own_on_the_page() {
    let html = render(Page::new::<Subtrees>(head(), ()), &cx("/")).html;
    assert_eq!(html.matches("data-rn-i=").count(), 4, "{html}");
    let mut tree = rustnative_core::ComponentTree::new(Subtrees);
    assert!(tree.render().is_ok());
    let names = tree.component_names(rustnative_core::ComponentId::ROOT);
    let options = serde_json::json!({ "scope": "i0-", "flow": null });
    let frame = rustnative_web::live::encode(&tree.unresolved_view(), &names, &options, None);
    let frame = frame.to_string();
    assert!(frame.contains("Name") && !frame.contains("data-rn-i"), "{frame}");
}

/// A field with a label, inside subtrees of its own.
struct Labelled;
impl Component for Labelled {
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
        let named = AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("title");
        let field = Node::text_input("field", "").with_accessibility(named);
        Node::column("both", [Node::label("title", "Name"), field])
    }
    fn update(&mut self, _: Event) {}
}

/// Live subtrees, several, inside whatever renders this.
struct Several;
impl Component for Several {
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
        Node::column("fields", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::live::{Live, LiveProps};
        let children = (0..6).map(|index| {
            let props = LiveProps::server("/live", ());
            context.child_with_props::<Live<Labelled>, _>(format!("live {index}"), props, Live::new)
        });
        let children: Vec<Node> = children.collect();
        Node::column("fields", children)
    }
}

/// Shows nothing but another component, whose nodes are then the subtree's
/// outermost.
struct Through;
impl Component for Through {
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
        Node::column("fields", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.child_with_props::<Several, _>("inside", (), Several::new)
    }
}

/// Such subtrees in WebAssembly and live, none the first component.
struct Subtrees;
impl Component for Subtrees {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::live::{Live, LiveProps};
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        let props = WasmProps::new("fields", "fields", ());
        let wasm =
            context.child_with_props::<WasmSubtree<Several>, _>("wasm", props, WasmSubtree::new);
        let props = LiveProps::server("/live", ());
        let live = context.child_with_props::<Live<Several>, _>("live", props, Live::new);
        let props = LiveProps::server("/live", ());
        let through = context.child_with_props::<Live<Through>, _>("through", props, Live::new);
        let props = WasmProps::new("fields", "through", ());
        let both =
            context.child_with_props::<WasmSubtree<Through>, _>("both", props, WasmSubtree::new);
        Node::column("page", [wasm, live, through, both])
    }
}

// L7-F17: a component's number in the page's tree is another one than in the
// session's or the module's, and named its elements.
#[test]
fn a_subtrees_first_frame_names_the_elements_as_the_page_does() {
    let html = render(Page::new::<Subtrees>(head(), ()), &cx("/")).html;
    let mut several = rustnative_core::ComponentTree::new(Several);
    let mut through = rustnative_core::ComponentTree::new(Through);
    assert!(several.render().is_ok() && through.render().is_ok());
    // The islands inside them are numbered before them.
    let roots = html.split(" data-rn-i=\"").skip(1);
    let scopes: Vec<&str> = roots.map(|rest| rest.split('"').next().unwrap()).collect();
    assert_eq!(scopes.len(), 4, "{html}");
    for (scope, own) in scopes.into_iter().zip([&several, &several, &through, &through]) {
        let names = own.component_names(rustnative_core::ComponentId::ROOT);
        let options = serde_json::json!({ "scope": format!("i{scope}-"), "flow": null });
        let view = own.unresolved_view();
        let frame = rustnative_web::live::encode(&view, &names, &options, None).to_string();
        for (attribute, count) in [("id", 19), ("aria-labelledby", 6)] {
            let written: Vec<&str> = frame
                .split(&format!("[\"{attribute}\",\""))
                .skip(1)
                .map(|rest| rest.split('"').next().unwrap())
                .collect();
            assert_eq!(written.len(), count, "{frame}");
            for name in written {
                assert!(html.contains(&format!(" {attribute}=\"{name}\"")), "{name}: {html}");
            }
        }
    }
}

// L7-F33
#[test]
fn a_page_with_no_language_declares_the_locale_it_renders_in() {
    let html = render(Page::new::<Says>(head(), ()), &cx("/")).html;
    assert!(html.starts_with("<!doctype html><html lang=\"en-US\" data-rn-build="), "{html}");
    let html = render(Page::new::<Says>(head(), ()).lang("pl"), &cx("/")).html;
    assert!(html.starts_with("<!doctype html><html lang=\"pl\" data-rn-build="), "{html}");
}

/// Says the locale and the direction it is rendered in.
struct Speaks;
impl Component for Speaks {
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
        Node::label("says", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let locale = context.env(&rustnative_core::keys::LOCALE);
        let direction = context.env(&rustnative_core::keys::LAYOUT_DIRECTION);
        Node::label("says", format!("in {} {direction:?}", locale.tag()))
    }
    fn update(&mut self, _: Event) {}
}

// Plan Task 3.6: `<html lang>` was the page's, and its text the default's.
#[test]
fn a_page_renders_in_the_language_it_is_declared_in() {
    let page = || Page::new::<Speaks>(head(), ());
    for (page, says, html) in [
        (page(), "in en-US Ltr", "<html lang=\"en-US\" data-"),
        (page().lang("de"), "in de Ltr", "<html lang=\"de\" data-"),
        (page().lang("ar"), "in ar Rtl", "<html lang=\"ar\" dir=\"rtl\" data-"),
        (page().lang("ar").rtl(false), "in ar Ltr", "<html lang=\"ar\" data-"),
        (page().rtl(true), "in en-US Rtl", "<html lang=\"en-US\" dir=\"rtl\" data-"),
    ] {
        let (cx, mut streamed) = (cx("/"), String::new());
        page::render_streamed(page.clone(), &cx, None, &mut |part| {
            streamed.push_str(&part);
            true
        });
        let shell = page::prerender_shell(&page, &cx).html("");
        for sent in [render(page, &cx).html, streamed, shell] {
            assert!(sent.contains(says) && sent.contains(html), "{says}: {sent}");
        }
    }
}

/// The page's own words, and those of a subtree that goes on in a module and
/// of one that goes on in a session.
struct Languages;
impl Component for Languages {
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
        Node::column("languages", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::live::{Live, LiveProps};
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        let props = WasmProps::new("app", "speaks", ());
        let module =
            context.child_with_props::<WasmSubtree<Speaks>, _>("module", props, WasmSubtree::new);
        let props = LiveProps::server("/live", ());
        let session = context.child_with_props::<Live<Speaks>, _>("session", props, Live::new);
        Node::column("languages", [module, session])
    }
}

// Review of `Page::lang`: what is sent first is what the other side renders
// too, a module and a session: each is told the page's language.
#[test]
fn a_subtree_is_rendered_in_the_language_it_goes_on_in() {
    let html = render(Page::new::<Languages>(head(), ()).lang("ar"), &cx("/")).html;
    assert_eq!(html.matches("in ar Rtl").count(), 2, "{html}");
    assert_eq!(html.matches(r#""env":{"dir":"rtl","locale":"ar"}"#).count(), 2, "{html}");
}

/// Says what it can do, below a page that is dark.
struct Asks;
impl Component for Asks {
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
        Node::label("asks", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_core::Capability::{Ime, Notifications, Storage};
        let can = context.capabilities();
        let can = [Ime, Storage, Notifications].map(|it| can.supports(it));
        Node::label("asks", format!("can {can:?}"))
    }
    fn update(&mut self, _: Event) {}
}

struct Asked;
impl Component for Asked {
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
        Node::column("asked", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_core::{ColorScheme, SizeClasses, keys};
        use rustnative_web::live::{Live, LiveProps};
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        context.provide_env(&keys::COLOR_SCHEME, ColorScheme::Dark);
        context.provide_env(&keys::SIZE_CLASS, SizeClasses::of(1200, 700));
        let page = context.child::<Asks>("page");
        let props = WasmProps::new("app", "asks", ());
        let module =
            context.child_with_props::<WasmSubtree<Asks>, _>("module", props, WasmSubtree::new);
        let props = LiveProps::server("/live", ());
        let session = context.child_with_props::<Live<Asks>, _>("session", props, Live::new);
        Node::column("asked", [page, module, session])
    }
}

// Plan Task 3.6, the Web's host traits: the markup said yes where the other
// side, a module or a session, says no.
#[test]
fn a_subtree_is_rendered_with_what_its_other_side_can_do() {
    let html = render(Page::new::<Asked>(head(), ()), &cx("/")).html;
    let said: Vec<&str> =
        html.split("can [").skip(1).map(|rest| rest.split(']').next().unwrap()).collect();
    assert_eq!(said, ["true, true, true", "true, true, false", "true, false, false"], "{html}");
    let provided =
        r#""env":{"dir":"ltr","locale":"en-US","provided":{"area":[840,600],"dark":true}}"#;
    assert_eq!(html.matches(provided).count(), 2, "a module and a session: {html}");
}

// Its review: an application that shares the component has no session.
#[test]
fn a_live_component_outside_a_page_keeps_the_persons_language() {
    use rustnative_core::{LayoutDirection, Locale, keys};
    let mut tree = rustnative_core::ComponentTree::new(Languages);
    tree.set_environment(&keys::LOCALE, Locale::new("ar"));
    tree.set_environment(&keys::LAYOUT_DIRECTION, LayoutDirection::Rtl);
    tree.render().unwrap();
    let shown = format!("{:?}", tree.view());
    assert_eq!(shown.matches("in ar Rtl").count(), 2, "{shown}");
}

/// A form of an input, a check box, and a button.
struct NewNote;
impl Component for NewNote {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        form(
            context,
            "new",
            "/notes",
            [
                Node::text_input("title", ""),
                Node::checkbox("pinned", "Pinned", false),
                Node::button("save", "Save"),
            ],
        )
    }
}

#[test]
fn a_form_posts_without_javascript() {
    let html = render(Page::new::<NewNote>(head(), ()), &cx("/new")).html;
    assert!(html.contains("<form id=\"new\""), "{html}");
    assert!(html.contains("method=\"post\" action=\"/notes\""), "{html}");
    assert!(html.contains("<input type=\"hidden\" name=\"_csrf\" value=\"t0ken\">"), "{html}");
    assert!(html.contains("<input type=\"text\" name=\"title\""), "{html}");
    assert!(html.contains("name=\"pinned\""), "{html}");
    assert!(html.contains("<button type=\"submit\" name=\"save\" value=\"save\""), "{html}");
}

/// A form's fields as a component of their own: two questions, a check
/// box, a slider, a choice, a text of several lines, a number, a date, and
/// a counter that runs in the browser.
struct Fields;
impl Component for Fields {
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
        Node::column("fields", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let question = |key: &str, yes: &str, no: &str| {
            Node::row(key, [Node::radio(yes, "Yes", true), Node::radio(no, "No", false)])
        };
        Node::column(
            "fields",
            [
                question("hungry", "eat", "fast"),
                question("tired", "sleep", "run"),
                Node::checkbox("pinned", "Pinned", false),
                Node::slider("volume", 3, 0, 10),
                Node::select("size", ["S", "M"], Some(1)),
                Node::multiline_text("notes", "one\ntwo"),
                Node::spinner("guests", 4, 1, 9),
                Node::date_picker("day", CalendarDate::new(2026, 2, 28).unwrap()),
                context.child_with_props::<Client<counter::Counter>, _>(
                    "counter",
                    counter::Counter::default(),
                    Client::new,
                ),
                Node::button("save", "Save"),
            ],
        )
    }
}

/// A form whose fields are a child component's, after `.0` others.
struct Survey(usize);
impl Component for Survey {
    type Props = usize;
    type Message = ();
    fn new(others: usize) -> Self {
        Self(others)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, others: usize) {
        self.0 = others;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children: Vec<Node> =
            (0..self.0).map(|n| context.child::<Says>(format!("other-{n}"))).collect();
        children.push(context.child::<Fields>("fields"));
        form(context, "survey", "/survey", children)
    }
}

/// The `name` of each named form control in `html`, with its `value`.
fn posted(html: &str) -> Vec<(String, String)> {
    let attribute = |tag: &str, name: &str| {
        let value = tag.split_once(&format!(" {name}=\""))?.1;
        Some(value.split_once('"')?.0.to_owned())
    };
    html.split('<')
        .filter(|tag| {
            ["input ", "select ", "textarea ", "button "].iter().any(|name| tag.starts_with(name))
        })
        .filter_map(|tag| {
            // A text of several lines is the element's, not an attribute's.
            let text = tag.strip_prefix("textarea ").and_then(|tag| tag.split_once('>'));
            let value = match text {
                Some((_, text)) => text.trim_start_matches('\n').to_owned(),
                None => attribute(tag, "value").unwrap_or_default(),
            };
            Some((attribute(tag, "name")?, value))
        })
        .filter(|(name, _)| name != "_csrf")
        .collect()
}

// L7-F25, L7-F26
#[test]
fn a_field_posts_under_its_components_path_in_the_form() {
    let html = |others| render(Page::new::<Survey>(head(), others), &cx("/survey")).html;
    let fields = posted(&html(0));
    let values = |name: &str| -> Vec<&str> {
        fields.iter().filter(|(field, _)| field == name).map(|(_, value)| value.as_str()).collect()
    };
    // Each row of radios is a question of its own, answered by a key.
    assert_eq!(values("fields.hungry"), ["eat", "fast"]);
    assert_eq!(values("fields.tired"), ["sleep", "run"]);
    for name in ["fields.pinned", "fields.volume", "fields.size"] {
        assert_eq!(values(name).len(), 1, "{name}: {fields:?}");
    }
    assert_eq!(values("fields.notes"), ["one\ntwo"]);
    assert_eq!(values("fields.guests"), ["4"]);
    assert_eq!(values("fields.day"), ["2026-02-28"]);
    assert_eq!(values("fields.save"), ["save"]);
    // The browser runs the counter with no form around it: its button does
    // not submit this one.
    assert!(values("add").is_empty(), "{fields:?}");
    // How many components come before the fields does not rename them.
    assert_eq!(posted(&html(3)), fields);
}

/// One question as a component, as a component library's radio group is:
/// every instance has the same keys.
struct Choice;
impl Component for Choice {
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
        let option = |n: usize| Node::radio(format!("option-{n}"), "An answer", n == 0);
        Node::column("group", [option(0), option(1)])
    }
    fn update(&mut self, _: Event) {}
}

/// A form below another component, with a field of its own and as many
/// choices as `.0` names.
struct Order(&'static [&'static str]);
impl Component for Order {
    type Props = &'static [&'static str];
    type Message = ();
    fn new(choices: &'static [&'static str]) -> Self {
        Self(choices)
    }
    fn props(&self) -> &&'static [&'static str] {
        &self.0
    }
    fn set_props(&mut self, choices: &'static [&'static str]) {
        self.0 = choices;
    }
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children = vec![Node::text_input("name", "")];
        children.extend(self.0.iter().map(|choice| context.child::<Choice>(*choice)));
        form(context, "order", "/order", children)
    }
}

// L7-F25
#[test]
fn a_component_used_twice_in_a_form_posts_two_values() {
    let html = |choices| render(Page::new::<Order>(head(), choices), &cx("/order")).html;
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let of = |choice: &str| {
        let name = format!("{choice}.group");
        [pair(&name, "option-0"), pair(&name, "option-1")]
    };
    let both = posted(&html(&["size", "colour"]));
    assert_eq!(both, [&[pair("name", "")][..], &of("size")[..], &of("colour")[..]].concat());
    // One more beside them, before them, renames nothing.
    let three = posted(&html(&["speed", "size", "colour"]));
    assert_eq!(three[3..], both[1..]);
}

// L7-F9: every page says its build, one that ships no script too.
#[test]
fn every_page_says_which_build_it_is_of() {
    let mut cx = cx("/");
    let page = |cx: &PageContext| render(Page::new::<Static>(head(), ()), cx).html;
    let own = format!("data-rn-build=\"{}\"", rustnative_web::runtime::hash());
    let html = page(&cx);
    assert!(!html.contains("<script") && html.contains(&own), "{html}");
    cx.build = "a\"b".into();
    assert!(page(&cx).contains("data-rn-build=\"a&quot;b\""));
    let shell = page::prerender_shell(&Page::new::<Static>(head(), ()).partial(), &cx);
    assert!(shell.html("n").contains("data-rn-build=\"a&quot;b\""));
}

/// Set when the task holding it is dropped.
#[derive(Clone)]
struct Dropped(Arc<AtomicBool>);
impl PartialEq for Dropped {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A root whose task would outlive the response.
struct Lingers(Dropped);
impl Component for Lingers {
    type Props = Dropped;
    type Message = ();
    fn new(dropped: Dropped) -> Self {
        Self(dropped)
    }
    fn props(&self) -> &Dropped {
        &self.0
    }
    fn set_props(&mut self, _: Dropped) {}
    fn view(&self) -> Node {
        Node::label("page", "page")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        if context.task_scope().task_count() == 0 {
            let flag = Flag(Arc::clone(&self.0.0));
            let forever = context.sleep(Duration::from_secs(3600));
            context.spawn(async move {
                forever.await;
                drop(flag);
            });
        }
        self.view()
    }
}

#[test]
fn the_requests_tasks_end_with_the_response() {
    let dropped = Arc::new(AtomicBool::new(false));
    let page = Page::new::<Lingers>(head(), Dropped(Arc::clone(&dropped)))
        .budget(Duration::from_millis(20));
    let rendered = render(page, &cx("/"));
    assert!(rendered.html.contains(">page</span>"));
    assert!(
        dropped.load(Ordering::SeqCst),
        "the task that would outlive the response was dropped with it"
    );
}

#[test]
fn a_document_carries_its_language_direction_and_alternates() {
    let head = head().alternate("fr", "https://example.com/fr/");
    let html = render(Page::new::<Static>(head, ()).lang("ar").rtl(true), &cx("/")).html;
    let start = "<!doctype html><html lang=\"ar\" dir=\"rtl\" data-rn-build=";
    assert!(html.starts_with(start), "{html}");
    assert!(
        html.contains("<link rel=\"alternate\" hreflang=\"fr\" href=\"https://example.com/fr/\">")
    );
}

/// A page in the locale it is given: a message with a number, and what the
/// component formats itself.
struct Balance(String);
impl Component for Balance {
    type Props = String;
    type Message = ();
    fn new(locale: String) -> Self {
        Self(locale)
    }
    fn props(&self) -> &String {
        &self.0
    }
    fn set_props(&mut self, _: String) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let locale = Locale::new(self.0.clone());
        context.provide_env(&keys::LOCALE, locale.clone());
        let service = context.services().locale_service();
        let sum = service.format_currency(&locale, 1234.5, "EUR");
        let count = context.child_with_props::<Count, _>("messages", (), Count::new);
        Node::column("page", [count, Node::label("sum", sum)])
    }
}

/// The message, in a component below the one that says the locale.
struct Count;
impl Component for Count {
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
        Node::label("count", Message::new("messages").arg("n", 1234))
    }
    fn update(&mut self, _: Event) {}
}

// L2-F15, the web's half: a page wrote `1,234` in every language.
#[test]
fn a_page_writes_numbers_as_its_locale_does() {
    let files = [("en", "messages = { $n } messages\n"), ("de", "messages = { $n } Nachrichten\n")];
    let catalogues = Catalogues::parse("en", &files).expect("two catalogues");
    let services = Services::default().with_catalogues(Arc::new(catalogues));
    for (locale, count, sum) in [
        ("en", "1,234\u{2069} messages", "€1,234.50"),
        ("de-DE", "1.234\u{2069} Nachrichten", "1.234,50\u{a0}€"),
        ("ar-EG", "١٬٢٣٤\u{2069} messages", "\u{200f}١٬٢٣٤٫٥٠\u{a0}€"),
    ] {
        let page = || Page::new::<Balance>(head(), locale.to_owned());
        let html = render(page(), &cx("/").services(services.clone())).html;
        assert!(html.contains(count) && html.contains(sum), "{locale}: {html}");
        // An application's own service goes before the table.
        let own = services.clone().with_locale_service(Arc::new(InvariantLocale));
        let html = render(page(), &cx("/").services(own)).html;
        assert!(html.contains("EUR 1,234.50"), "{locale}: {html}");
    }
}

// L9-F8: a reader that left stops the render after the chunk it refused.
#[test]
fn a_streamed_render_stops_when_its_reader_leaves() {
    let page = Page::new::<Loads>(head(), 30).strategy(Strategy::Streamed);
    let mut chunks = 0;
    render_streamed(page, &cx("/"), None, &mut |_| {
        chunks += 1;
        false
    });
    assert_eq!(chunks, 1, "nothing is rendered after the shell was refused");
}

/// A page whose one task wakes itself on every poll and never finishes.
struct Spins;
impl Component for Spins {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if context.task_scope().task_count() == 0 {
            context.spawn(std::future::poll_fn(|cx| {
                cx.waker().wake_by_ref();
                std::task::Poll::<()>::Pending
            }));
        }
        Node::column("page", [Node::label("title", "Spinning")])
    }
}

// L3-F22: one pass polls each ready task once, and the render's own loop
// keeps to its budget while a task stays ready.
#[test]
fn a_task_that_wakes_itself_forever_ends_with_the_budget() {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let page = Page::new::<Spins>(head(), ()).budget(Duration::from_millis(50));
        done.send(render(page, &cx("/")).html).unwrap();
    });
    let html = finished.recv_timeout(Duration::from_secs(20)).expect("the render ended");
    assert!(html.contains(">Spinning</span>") && html.ends_with("</body></html>"), "{html}");
}
