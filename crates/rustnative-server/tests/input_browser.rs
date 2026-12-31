//! Input, navigation, and browser services in a real browser (`PLAN.md`
//! Web milestones D, G, and E): an input method's composition ends in the
//! same `TextChanged`; Tab moves through the islands' controls in document
//! order; a captured pointer's moves keep arriving outside its node; links
//! navigate in the page and back and forward restore each page with its
//! islands' state; a deep link renders its route on the server; the page's
//! visibility reaches the islands; storage, the clipboard, and HTTP round
//! trip; and the capability answer says what the browser has.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::match_same_arms,
    clippy::needless_pass_by_value,
    clippy::must_use_candidate,
    clippy::semicolon_if_nothing_returned,
    clippy::unused_async,
    missing_docs,
    reason = "tests, with client logic written as an application would"
)]

use std::time::Duration;

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_server::{ServerApp, get};
use rustnative_web::form::link;
use rustnative_web::{Client, Head, Page, request};
use rustnative_web_testing::{browser_or_skip, browser_with_or_skip, skipped};
use serde::Deserialize;
use serde_json::{Value, json};

#[rustnative_web::client]
pub mod pad {
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Composition, Event, KeyCode, LayoutStyle, Node,
        NodeId, SizeMode,
    };
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Pad {
        pub log: Vec<String>,
        pub text: String,
        pub down: bool,
    }

    impl Pad {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            match event {
                Event::PointerDown { target, pointer } if target == NodeId::from_key("pad") => {
                    self.down = true;
                    self.log.push("down".to_owned());
                    fx.capture_pointer("pad", pointer.pointer_id());
                }
                Event::PointerDown { target, .. } if target == NodeId::from_key("editor") => {
                    self.log.push("press".to_owned());
                }
                Event::PointerMove { pointer, .. } if self.down => {
                    let position = pointer.position();
                    self.log.push(format!("move {} {}", position.x, position.y));
                }
                Event::PointerUp { pointer, .. } if self.down => {
                    self.down = false;
                    self.log.push("up".to_owned());
                    fx.release_pointer("pad", pointer.pointer_id());
                }
                Event::TextChanged { target, value } if target == NodeId::from_key("ime") => {
                    self.text = value
                }
                Event::KeyDown { key: KeyCode::Backspace, .. } => self.log.push("back".to_owned()),
                Event::Composition { composition: Composition::Updated { text, .. }, .. } => {
                    self.log.push(format!("composing {text}"));
                }
                Event::Composition { composition: Composition::Committed { text }, .. } => {
                    self.log.push(format!("committed {text}"));
                }
                Event::TextInput { text, .. } => {
                    self.log.push(format!("text {text}"));
                    fx.set_caret_area("editor", 40, 5, 1, 14);
                }
                _ => {}
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "pads",
                [
                    Node::label_with_layout(
                        "pad",
                        "Drag here",
                        LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(100)),
                    ),
                    // An editor that draws its own text.
                    Node::label_with_layout(
                        "editor",
                        "",
                        LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(30)),
                    )
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::TextInput)
                            .name("Notes")
                            .focusable(true),
                    ),
                    Node::text_input("ime", self.text.clone()),
                ],
            )
        }
    }
}

#[rustnative_web::client]
pub mod services {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use rustnative_web::capability::CapabilityError;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Services {
        pub stored: String,
        pub pasted: String,
        pub fetched: String,
        pub caps: Vec<String>,
    }

    pub enum Msg {
        Stored(Result<(), CapabilityError>),
        Loaded(Result<Option<String>, CapabilityError>),
        Pasted(Result<String, CapabilityError>),
        Fetched(Result<String, CapabilityError>),
        Capabilities(Vec<String>),
    }

    impl Services {
        pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {
            if let Event::Click { target } = event {
                if target == NodeId::from_key("save") {
                    fx.store("note", &"kept".to_owned(), Msg::Stored);
                    fx.load("note", Msg::Loaded);
                } else if target == NodeId::from_key("copy") {
                    fx.copy("copied text");
                } else if target == NodeId::from_key("paste") {
                    fx.read_clipboard(Msg::Pasted);
                } else if target == NodeId::from_key("fetch") {
                    fx.http_get("/api/ping", Msg::Fetched);
                } else if target == NodeId::from_key("caps") {
                    fx.capabilities(Msg::Capabilities);
                }
            }
        }

        pub fn message(&mut self, message: Msg, fx: &mut Effects<Msg>) {
            let _ = fx;
            match message {
                Msg::Stored(Ok(())) => {}
                Msg::Stored(Err(error)) => self.stored = format!("error: {error}"),
                Msg::Loaded(Ok(value)) => self.stored = value.unwrap_or_default(),
                Msg::Loaded(Err(error)) => self.stored = format!("error: {error}"),
                Msg::Pasted(Ok(text)) => self.pasted = text,
                Msg::Pasted(Err(error)) => self.pasted = format!("error: {error}"),
                Msg::Fetched(Ok(text)) => self.fetched = text,
                Msg::Fetched(Err(error)) => self.fetched = format!("error: {error}"),
                Msg::Capabilities(names) => self.caps = names,
            }
        }

        pub fn view(&self) -> Node {
            Node::column(
                "services",
                [
                    Node::button("save", "Save"),
                    Node::button("copy", "Copy"),
                    Node::button("paste", "Paste"),
                    Node::button("fetch", "Fetch"),
                    Node::button("caps", "Capabilities"),
                    Node::label("stored", self.stored.clone()),
                    Node::label("pasted", self.pasted.clone()),
                    Node::label("fetched", self.fetched.clone()),
                ],
            )
        }
    }
}

#[rustnative_web::client]
pub mod count {
    use rustnative_core::{Event, Lifecycle, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Count {
        pub count: i32,
        pub hidden: i32,
        pub shown: i32,
    }

    impl Count {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            match event {
                Event::Click { target } if target == NodeId::from_key("inc") => self.count += 1,
                Event::Lifecycle(Lifecycle::Suspending) => self.hidden += 1,
                Event::Lifecycle(Lifecycle::Resuming) => self.shown += 1,
                _ => {}
            }
        }

        pub fn view(&self) -> Node {
            Node::row(
                "counter",
                [
                    Node::label("value", format!("{}", self.count)),
                    Node::button("inc", "More"),
                    Node::label("life", format!("{} {}", self.hidden, self.shown)),
                ],
            )
        }
    }
}

/// Two islands side by side.
struct Input;

impl Component for Input {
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
        Node::column("input", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let pad = context.child_with_props::<Client<pad::Pad>, _>(
            "pad",
            pad::Pad::default(),
            Client::new,
        );
        let services = context.child_with_props::<Client<services::Services>, _>(
            "services",
            services::Services::default(),
            Client::new,
        );
        Node::column("input", [pad, services])
    }
}

/// `/a` and `/b`: a counter each, and a link to the other.
struct Nav {
    here: &'static str,
}

#[derive(Deserialize)]
struct Start {
    #[serde(default)]
    start: i32,
}

impl Component for Nav {
    type Props = &'static str;
    type Message = ();
    fn new(here: &'static str) -> Self {
        Self { here }
    }
    fn props(&self) -> &&'static str {
        &self.here
    }
    fn set_props(&mut self, here: &'static str) {
        self.here = here;
    }
    fn view(&self) -> Node {
        Node::column("nav", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        // A typed query parameter: `/b?start=5` starts the counter at 5.
        let start = request(context)
            .and_then(|request| request.query_as::<Start>().ok())
            .map_or(0, |query| query.start);
        let counter = context.child_with_props::<Client<count::Count>, _>(
            "count",
            count::Count { count: start, ..Default::default() },
            Client::new,
        );
        let (other, text) = if self.here == "a" { ("/b", "Go to B") } else { ("/a", "Go to A") };
        Node::column(
            "nav",
            [
                Node::label("here", self.here.to_uppercase()),
                counter,
                link(context, "go", text, other),
            ],
        )
    }
}

fn head(title: &str) -> Head {
    Head::new(title, "A page served to a real browser by the input and navigation tests.")
}

async fn input() -> Page {
    Page::new::<Input>(head("Input"), ())
}

async fn a() -> Page {
    Page::new::<Nav>(head("A"), "a")
}

async fn b() -> Page {
    Page::new::<Nav>(head("B"), "b")
}

async fn ping() -> &'static str {
    "pong"
}

fn serve() -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let app = ServerApp::new()
        .route("/input", get(input).public())
        .route("/a", get(a).public())
        .route("/b", get(b).public())
        .route("/api/ping", get(ping).public())
        // Reading the clipboard is a declared capability; nothing else is.
        .capabilities(&[rustnative_core::Capability::Clipboard]);
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    format!("http://localhost:{port}")
}

const WAIT: Duration = Duration::from_secs(10);

fn rt() -> String {
    format!("import('{}')", rustnative_web::runtime::runtime_url("/_rn/"))
}

fn state(page: &rustnative_web_testing::Page, island: usize) -> Value {
    page.eval(&format!("(async () => (await {}).islands[{island}].state)()", rt())).unwrap()
}

fn ready(page: &rustnative_web_testing::Page) {
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
}

// L6-F66, U41b: the same client logic in a native window names the caret to
// the window's input method.
#[test]
fn a_client_components_caret_is_the_trees_own_request() {
    use rustnative_core::{Composition, InputRequest, NodeId, Rect};
    let mut tree =
        rustnative_core::ComponentTree::new(Client::<pad::Pad>::new(pad::Pad::default()));
    drop(tree.render());
    let editor = NodeId::from_key("editor");
    tree.dispatch(Event::FocusGained { target: editor });
    let composition = Composition::Committed { text: "a".into() };
    tree.dispatch(Event::Composition { target: Some(editor), composition });
    drop(tree.render());
    let caret = InputRequest::SetCaretArea { node: editor, area: Rect::new(40, 5, 1, 14) };
    assert_eq!(tree.take_input_requests(), [caret]);
}

// U41b: composing in a node that draws its own text, with the browser's
// `EditContext` and with the hidden field that stands in for it.
#[test]
fn an_editor_that_draws_its_own_text_is_composed_in_by_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "an_editor_that_draws_its_own_text_is_composed_in_by_a_browser",
        &["Page.addScriptToEvaluateOnNewDocument", "Input.imeSetComposition"],
    ) else {
        return;
    };
    let origin = serve();
    let without = "delete HTMLElement.prototype.editContext; delete globalThis.EditContext;";
    for (host, script) in [("EditContext", ""), ("a hidden field", without)] {
        let page = browser.page().unwrap();
        page.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).unwrap();
        page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": script })).unwrap();
        page.goto(&format!("{origin}/input")).unwrap();
        ready(&page);
        let log =
            || -> Vec<String> { serde_json::from_value(state(&page, 0)["log"].clone()).unwrap() };
        let logged = |count: usize| {
            let rt = rt();
            let at_least =
                format!("(async () => (await {rt}).islands[0].state.log.length >= {count})()");
            page.wait_until(&at_least, WAIT).unwrap();
        };

        page.focus("#i0-editor").unwrap();
        assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-editor", "{host}");
        page.call("Input.insertText", json!({ "text": "a" })).unwrap();
        logged(1);
        assert_eq!(log(), ["text a"], "{host}: typed");
        page.call(
            "Input.imeSetComposition",
            json!({ "text": "にほ", "selectionStart": 2, "selectionEnd": 2 }),
        )
        .unwrap();
        logged(2);
        page.call("Input.insertText", json!({ "text": "日本" })).unwrap();
        page.wait_until(
            &format!(
                "(async () => (await {}).islands[0].state.log.at(-1) === 'text 日本')()",
                rt()
            ),
            WAIT,
        )
        .unwrap();
        let mut heard = log();
        // A browser may show the final text as composed before it commits it.
        heard.retain(|line| line != "composing 日本");
        assert_eq!(heard, ["text a", "composing にほ", "committed 日本", "text 日本"], "{host}");

        // The hidden field, where the browser shows the candidates, is at the
        // caret the component names. An `EditContext`'s bounds cannot be read.
        if host != "EditContext" {
            let away = "(() => { const node = document.getElementById('i0-editor'); \
                        const box = node.getBoundingClientRect(); \
                        const at = node.shadowRoot.firstChild.getBoundingClientRect(); \
                        return [at.x - box.x, at.y - box.y, at.height, \
                                node.shadowRoot.firstChild.value]; })()";
            assert_eq!(page.eval(away).unwrap(), json!([40, 5, 14, " a日本"]));
        }

        // One Backspace each: the key as a keyboard has it, and as a touch
        // keyboard's change of the text, which the browser makes (I2).
        page.press("Backspace").unwrap();
        logged(heard.len() + 1);
        let unnamed = |kind: &str| {
            json!({
                "type": kind, "key": "Unidentified", "windowsVirtualKeyCode": 229,
                "commands": if kind == "keyUp" { json!([]) } else { json!(["deleteBackward"]) },
            })
        };
        page.call("Input.insertText", json!({ "text": "b" })).unwrap();
        page.call("Input.dispatchKeyEvent", unnamed("rawKeyDown")).unwrap();
        page.call("Input.dispatchKeyEvent", unnamed("keyUp")).unwrap();
        page.call("Input.insertText", json!({ "text": "c" })).unwrap();
        page.wait_until(
            &format!("(async () => (await {}).islands[0].state.log.at(-1) === 'text c')()", rt()),
            WAIT,
        )
        .unwrap();
        let before = log();
        assert_eq!(before[before.len() - 4..], ["back", "text b", "back", "text c"], "{host}");

        // A press in the editor while composing: the word is committed first,
        // once, where the caret was; what is typed next is new text (R4).
        page.call(
            "Input.imeSetComposition",
            json!({ "text": "か", "selectionStart": 1, "selectionEnd": 1 }),
        )
        .unwrap();
        logged(before.len() + 1);
        page.click("#i0-editor").unwrap();
        logged(before.len() + 4);
        assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-editor", "{host}");
        page.call("Input.insertText", json!({ "text": "d" })).unwrap();
        page.wait_until(
            &format!("(async () => (await {}).islands[0].state.log.at(-1) === 'text d')()", rt()),
            WAIT,
        )
        .unwrap();
        assert_eq!(
            log()[before.len()..],
            ["composing か", "committed か", "text か", "press", "text d"],
            "{host}: pressed while composing"
        );
        page.press("Tab").unwrap();
        assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-ime", "{host}");
    }
}

// Safari's first run, D: the hidden field is in the editor, so that the browser
// shows the place that is typed at (over an iPhone's keyboard), wherever the
// editor is, and moves nothing that shows it already. It was fixed to the
// window, and nothing scrolled.
#[test]
fn a_browser_shows_the_place_that_is_typed_at() {
    let Some(browser) = browser_or_skip("a_browser_shows_the_place_that_is_typed_at") else {
        return;
    };
    let origin = serve();
    let without = "delete HTMLElement.prototype.editContext; delete globalThis.EditContext;";
    // `named`: the component names its caret, at the editor's top. The editor
    // is `height` high; `before` moves it and scrolls.
    let scrolls = |named: bool, height: u32, before: &str| -> Value {
        let page = browser.page().unwrap();
        page.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).unwrap();
        page.goto(&format!("{origin}/input")).unwrap();
        if page.eval("'EditContext' in globalThis").unwrap() == true {
            page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": without }))
                .unwrap();
            page.goto(&format!("{origin}/input")).unwrap();
        }
        ready(&page);
        page.eval(&format!(
            "(async () => {{ \
               const [island] = (await {}).islands; \
               if (!{named}) island.carets = new (class extends Map {{ set() {{}} }}); \
               const editor = globalThis.editor = document.getElementById('i0-editor'); \
               editor.style.cssText = 'flex:none;height:{height}px'; \
               globalThis.box = document.createElement('div'); \
               island.root.replaceWith(box); box.append(island.root); \
               globalThis.at = () => [Math.round(scrollY), Math.round(box.scrollTop)]; \
               {before} \
               editor.focus({{ preventScroll: true }}); \
               if (!globalThis.bars) return; \
               const sheet = new CSSStyleSheet(); \
               sheet.replaceSync('textarea::-webkit-scrollbar {{ width: 17px; height: 17px }}'); \
               editor.shadowRoot.adoptedStyleSheets = [sheet]; }})()",
            rt()
        ))
        .unwrap();
        let focused = page.eval("at()").unwrap();
        page.call("Input.insertText", json!({ "text": "a" })).unwrap();
        let typed = "(async () => (await RT).islands[0].state.log.includes('text a'))()";
        page.wait_until(&typed.replace("RT", &rt()), WAIT).unwrap();
        let shown = "(() => { const field = editor.shadowRoot.firstChild.getBoundingClientRect(); \
             const its = editor.getBoundingClientRect(); const frame = box.getBoundingClientRect(); \
             const inside = (outer) => field.top >= outer.top - 1 && field.bottom <= outer.bottom + 1; \
             return [inside(its), inside(frame), inside({ top: 0, bottom: innerHeight }), \
                     document.activeElement === editor]; })()";
        page.wait_until(&format!("{shown}.every(Boolean)"), WAIT).unwrap();
        json!([focused, page.eval("at()").unwrap()])
    };
    let low = "box.style.paddingTop = '3000px';";
    let list = "box.style.cssText = 'height:200px;overflow:auto'; \
                island.root.style.cssText = 'padding-top:2000px;height:auto';";
    for named in [true, false] {
        // Low on the page, or in a list: shown with the first letter.
        let page = scrolls(named, 60, low);
        assert_eq!(page[0], json!([0, 0]), "{named}");
        assert!(page[1][0].as_i64().unwrap() > 2000, "{named}: {page}");
        // Where scroll bars take room, as on Windows: the hidden field is as
        // high as a letter, and one of its own left nothing of it to show.
        let page = scrolls(named, 60, &format!("{low} globalThis.bars = true;"));
        assert!(page[1][0].as_i64().unwrap() > 2000, "{named}, with bars: {page}");
        let list = scrolls(named, 60, list);
        assert_eq!(list[0], json!([0, 0]), "{named}");
        assert!(list[1][1].as_i64().unwrap() > 1500, "{named}: {list}");
        // In a modal dialog, which the rest of the page is under.
        let dialog = "globalThis.modal = document.createElement('dialog'); document.body.append(modal); \
                      modal.append(box); modal.showModal();";
        assert_eq!(scrolls(named, 60, dialog), json!([[0, 0], [0, 0]]), "{named}");
    }
    // The middle of a long editor whose caret is not known stays in view.
    let page = scrolls(false, 5000, "scrollTo(0, 2500);");
    assert_eq!(page, json!([[2500, 0], [2500, 0]]));
    let middle = "box.style.cssText = 'height:200px;overflow:auto'; box.scrollTop = 2500;";
    assert_eq!(scrolls(false, 5000, middle), json!([[0, 2500], [0, 2500]]));
}

// U41b, second review, 6 to 9, with a browser's own keys and editing where
// there is no `EditContext`: Safari through `safaridriver`, Firefox, and
// Chromium with its own taken away.
// What an input method does is sent as WebKit sends it, since a driver has
// none.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one page goes through all of it, each step from the one before"
)]
fn a_drawn_editors_hidden_field_follows_the_browsers_own_editing() {
    const NAME: &str = "a_drawn_editors_hidden_field_follows_the_browsers_own_editing";
    const CTRL: u8 = 2;
    let Some(browser) = browser_or_skip(NAME) else {
        return;
    };
    let origin = serve();
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/input")).unwrap();
    let stands_in = page.eval("'EditContext' in globalThis").unwrap() == true;
    if stands_in {
        let without = "delete HTMLElement.prototype.editContext; delete globalThis.EditContext;";
        page.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": without })).unwrap();
        page.goto(&format!("{origin}/input")).unwrap();
    }
    ready(&page);
    let mac = page.eval("/^Mac/.test(navigator.platform)").unwrap() == true;
    // What the browser would have done with each key, had nobody kept it.
    page.eval(
        "(() => { globalThis.field = () => document.getElementById('i0-editor').shadowRoot.firstChild; \
         globalThis.kept = {}; \
         addEventListener('keydown', (event) => { kept[event.key] = event.defaultPrevented; }); \
         globalThis.change = (count, text) => { const at = field().value.length; \
           field().setSelectionRange(at - count, at); \
           return document.execCommand('insertText', false, text); }; })()",
    )
    .unwrap();
    let log = || -> Vec<String> { serde_json::from_value(state(&page, 0)["log"].clone()).unwrap() };
    let read = std::cell::Cell::new(0);
    // What the component heard since it was last asked, once it is `count`.
    let heard = |count: usize| {
        let rt = rt();
        let all = read.get() + count;
        let there = format!("(async () => (await {rt}).islands[0].state.log.length >= {all})()");
        page.wait_until(&there, WAIT).unwrap_or_else(|_| panic!("{count} of {:?}", log()));
        let new = log().split_off(read.get());
        read.set(read.get() + new.len());
        new
    };
    let field = || page.eval("[field().value, field().selectionStart]").unwrap();
    let change = |count: usize, text: &str| {
        assert_eq!(page.eval(&format!("change({count}, {})", json!(text))).unwrap(), true);
    };

    page.focus("#i0-editor").unwrap();
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-editor");
    page.press("a").unwrap();
    page.press("b").unwrap();
    assert_eq!(heard(2), ["text a", "text b"], "typed");
    assert_eq!(field(), json!([" ab", 3]));
    page.press("Backspace").unwrap();
    assert_eq!(heard(1), ["back"]);
    assert_eq!(field(), json!([" a", 2]), "it takes a letter of what is typed");

    // A press on the node in focus: Safari puts the caret at the start of
    // the field for it, where a letter would be read as a deletion.
    for _ in 0..2 {
        page.click("#i0-editor").unwrap();
        assert_eq!(heard(1), ["press"]);
        page.press("c").unwrap();
        assert_eq!(heard(1), ["text c"], "typed after a press");
    }
    page.click("#i0-editor").unwrap();
    assert_eq!(heard(1), ["press"]);
    assert_eq!(field(), json!([" ", 1]), "after a press");
    // A drag that ends in the editor, and one that ends outside the island
    // and so is no click there.
    page.eval(
        "(() => { const outside = document.createElement('p'); outside.id = 'outside'; \
          outside.textContent = 'outside'; document.body.append(outside); \
          globalThis.clicks = 0; document.getElementById('i0-editor').closest('[data-rn-i]') \
            .addEventListener('click', () => { clicks++; }); })()",
    )
    .unwrap();
    for (to, clicks) in [("#i0-editor", 1), ("#outside", 0)] {
        page.eval("(clicks = 0, 0)").unwrap();
        // `center` scrolls: to the end of the drag first.
        page.center(to).unwrap();
        let place = |selector: &str| {
            let at = format!(
                "(() => {{ const r = document.querySelector('{selector}').getBoundingClientRect(); \
                   return [r.left + 20, r.top + r.height / 2]; }})()"
            );
            let at = page.eval(&at).unwrap();
            (at[0].as_f64().unwrap(), at[1].as_f64().unwrap())
        };
        let ((x, y), (to_x, to_y)) = (place("#i0-editor"), place(to));
        page.mouse("mouseMoved", x, y, 0).unwrap();
        page.mouse("mousePressed", x, y, 1).unwrap();
        page.mouse("mouseMoved", to_x + 30.0, to_y, 1).unwrap();
        page.mouse("mouseReleased", to_x + 30.0, to_y, 1).unwrap();
        assert_eq!(heard(1), ["press"]);
        assert_eq!(
            page.eval("[clicks, document.activeElement.id]").unwrap(),
            json!([clicks, "i0-editor"])
        );
        page.press("d").unwrap();
        assert_eq!(heard(1), ["text d"], "typed after a drag to {to}");
    }

    // A letter while the button is still down.
    let (x, y) = page.center("#i0-editor").unwrap();
    page.mouse("mouseMoved", x, y, 0).unwrap();
    page.mouse("mousePressed", x, y, 1).unwrap();
    page.press("h").unwrap();
    page.mouse("mouseReleased", x, y, 1).unwrap();
    assert_eq!(heard(2), ["press", "text h"]);

    // Backspace takes of a Hangul syllable what the browser takes of it in a
    // field of its own, and the component hears of that.
    let own = "(() => { globalThis.own = document.createElement('textarea'); document.body.append(own); })()";
    page.eval(own).unwrap();
    for typed in ["\u{d55c}", "\u{1112}\u{1161}\u{11ab}"] {
        let set = format!(
            "(own.focus(), own.value = ' ' + {0}, own.setSelectionRange(9, 9), 0)",
            json!(typed)
        );
        page.eval(&set).unwrap();
        page.press("Backspace").unwrap();
        page.wait_until(&format!("own.value !== ' ' + {}", json!(typed)), WAIT).unwrap();
        let left = page.eval("own.value.slice(1)").unwrap().as_str().unwrap().to_owned();
        page.focus("#i0-editor").unwrap();
        change(0, typed);
        assert_eq!(heard(1), [format!("text {typed}")]);
        page.press("Backspace").unwrap();
        let mut taken = vec!["back".to_owned()];
        taken.extend((!left.is_empty()).then(|| format!("text {left}")));
        assert_eq!(heard(taken.len()), taken, "of {typed}");
        assert_eq!(field()[0], format!(" {left}"));
    }
    page.eval("own.remove()").unwrap();
    page.click("#i0-editor").unwrap();
    assert_eq!(heard(1), ["press"]);

    // 6: a keyboard changes what it typed, also past the limit.
    change(0, "wrd");
    assert_eq!(heard(1), ["text wrd"]);
    change(3, "word");
    assert_eq!(heard(3), ["back", "back", "text ord"], "a word is corrected");
    page.press("Enter").unwrap();
    change(0, &format!("{}correctd  ", "word ".repeat(18)));
    heard(1);
    assert_eq!(field(), json!([" correctd  ", 11]), "the word stays with its spaces");
    change(10, "corrected  ");
    assert_eq!(heard(4), ["back", "back", "back", "text ed  "]);

    // 9: these letters with Ctrl move and delete in any field of a Mac.
    page.press("Enter").unwrap();
    for letter in "bfaepndhkto".chars().filter(|letter| mac || *letter == 'a') {
        page.press("x").unwrap();
        heard(1);
        page.eval("(kept = {}, 0)").unwrap();
        page.press_with(&letter.to_string(), CTRL).unwrap();
        page.wait_until(&format!("'{letter}' in kept"), WAIT).unwrap();
        let kept = page.eval(&format!("kept['{letter}']")).unwrap();
        assert_eq!(kept, true, "Ctrl+{letter} is the component's");
        assert_eq!(field(), json!([" ", 1]), "Ctrl+{letter}");
    }
    if mac {
        page.press("x").unwrap();
        heard(1);
        // Safari's driver names this key U+001C, and a keyboard `ArrowLeft`.
        let left = "!field().dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', \
            code: 'ArrowLeft', keyCode: 37, altKey: true, bubbles: true, composed: true, cancelable: true }))";
        assert_eq!(page.eval(left).unwrap(), true, "Option+Left is the component's");
        assert_eq!(field(), json!([" ", 1]));
    }

    // 8: Safari deletes what was composed to commit it. Prevented, the word
    // would be there twice.
    // An event made in Chromium takes no `inputType` that only Safari has: it is
    // set on the event itself.
    let composed = "(() => { const at = field(); \
        const send = (type, inputType, data) => { const Kind = type.startsWith('comp') ? CompositionEvent : InputEvent; \
          const event = new Kind(type, { bubbles: true, composed: true, cancelable: type === 'beforeinput', data }); \
          Object.defineProperty(event, 'inputType', { value: inputType }); \
          return !at.dispatchEvent(event); }; \
        const put = (inputType, value, data) => { const stopped = send('beforeinput', inputType, data); \
          if (!stopped) at.value = value; send('input', inputType, data); return stopped; }; \
        const before = at.value; \
        send('compositionstart', undefined, ''); \
        const stopped = [put('insertCompositionText', before + 'にほ', 'にほ'), \
          put('deleteByComposition', before, null), put('insertFromComposition', before + '日本', '日本')]; \
        send('compositionend', undefined, '日本'); \
        return [...stopped, at.value]; })()";
    assert_eq!(page.eval(composed).unwrap(), json!([false, false, false, " 日本"]));
    let mut word = heard(3);
    if word.last().is_none_or(|line| line != "text 日本") {
        word.extend(heard(1));
    }
    // What is composed may be empty for a moment, or the final text already.
    word.retain(|line| line != "composing " && line != "composing 日本");
    assert_eq!(word, ["composing にほ", "committed 日本", "text 日本"], "entered once");

    // A press while composing commits what is composed, once, and the field
    // starts again.
    let begun = "(() => { const at = field(); \
        const send = (Kind, type, data) => at.dispatchEvent(new Kind(type, { bubbles: true, composed: true, data, inputType: 'insertCompositionText' })); \
        send(CompositionEvent, 'compositionstart', ''); \
        at.value += 'か'; send(InputEvent, 'input', 'か'); return at.value; })()";
    assert_eq!(page.eval(begun).unwrap(), " 日本か");
    assert_eq!(heard(1), ["composing か"]);
    page.eval("(globalThis.composedIn = field(), 0)").unwrap();
    page.click("#i0-editor").unwrap();
    assert_eq!(heard(3), ["committed か", "text か", "press"]);
    assert_eq!(field(), json!([" ", 1]), "a press while composing");
    page.press("e").unwrap();
    assert_eq!(heard(1), ["text e"], "typed after a press while composing");
    // What the input method says of it late is of no node, and then the field
    // it was composed in goes.
    page.eval(
        "(() => { composedIn.value += 'x'; \
          composedIn.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, data: 'x' })); \
          composedIn.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, composed: true, data: 'か' })); })()",
    )
    .unwrap();
    page.wait_until("!composedIn.isConnected", WAIT).unwrap();
    page.press("f").unwrap();
    assert_eq!(heard(1), ["text f"], "nothing was heard of it");

    // The page stays where it is as an editor that is seen takes the focus, by
    // a press or without one, and is typed in.
    page.eval(
        "(() => { globalThis.root = document.getElementById('i0-editor').closest('[data-rn-i]'); \
          root.style.cssText = 'padding:2000px 0 3000px;height:auto'; })()",
    )
    .unwrap();
    // Chromium, which has its own way of editing taken away here, always shows
    // the field itself when a script gives such a node the focus: the top of an
    // editor that is taller than the screen.
    let tall = (!stands_in).then_some((2500, -900));
    for (height, top) in [(30, 300), (30, 5)].into_iter().chain(tall) {
        // A press, where all of the editor is seen: Safari scrolls to the caret.
        for press in [true, false].into_iter().filter(|press| !press || top >= 0) {
            // Without the focus of another field: Safari scrolls to one late.
            page.eval(&format!(
                "(() => {{ document.activeElement.blur(); \
                   const editor = document.getElementById('i0-editor'); \
                   editor.style.cssText = 'flex:none;height:{height}px'; \
                   scrollTo(0, scrollY + editor.getBoundingClientRect().top - ({top})); }})()"
            ))
            .unwrap();
            let at = page.eval("scrollY").unwrap();
            if press {
                let left = "document.getElementById('i0-editor').getBoundingClientRect().left + 20";
                let x = page.eval(left).unwrap().as_f64().unwrap();
                let y = f64::from(top.max(0)) + 10.0;
                page.mouse("mouseMoved", x, y, 0).unwrap();
                page.mouse("mousePressed", x, y, 1).unwrap();
                page.mouse("mouseReleased", x, y, 1).unwrap();
                assert_eq!(heard(1), ["press"]);
            } else {
                page.focus("#i0-editor").unwrap();
            }
            assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-editor");
            assert_eq!(page.eval("scrollY").unwrap(), at, "{height} at {top}, press: {press}");
            page.press("g").unwrap();
            assert_eq!(heard(1), ["text g"]);
            // The component names its caret at the editor's top: shown, if it
            // is not seen, as in any field.
            if top >= 0 {
                let typed = page.eval("scrollY").unwrap();
                assert_eq!(typed, at, "{height} at {top}, press: {press}, typed in");
            }
        }
    }
    page.eval("(root.style.cssText = '', scrollTo(0, 0), 0)").unwrap();

    // 7: what was typed does not stay in the page, also of an island that
    // has ended.
    page.focus("#i0-ime").unwrap();
    assert_eq!(page.eval("field().value").unwrap(), "", "the focus left");
    page.focus("#i0-editor").unwrap();
    page.press("s").unwrap();
    assert_eq!(heard(1), ["text s"]);
    page.eval(&format!("(async () => {{ (await {}).islands[0].end(); return 0; }})()", rt()))
        .unwrap();
    assert_eq!(page.eval("field().value").unwrap(), " s");
    page.eval("document.activeElement.blur()").unwrap();
    assert_eq!(page.eval("field().value").unwrap(), "", "the island had ended");
}

// U41b in Safari: a press gave the focus to the hidden field where the caret
// was before, and in an editor higher than the window the page went there.
#[test]
fn a_press_in_a_long_editor_leaves_the_page_where_it_is() {
    const NAME: &str = "a_press_in_a_long_editor_leaves_the_page_where_it_is";
    let Some(browser) = browser_or_skip(NAME) else { return };
    let origin = serve();
    let page = browser.page().unwrap();
    page.goto(&format!("{origin}/input")).unwrap();
    ready(&page);
    page.eval(&format!(
        "(async () => {{ globalThis.island = (await {}).islands[0]; \
           globalThis.editor = document.getElementById('i0-editor'); \
           island.root.style.cssText = 'padding:2000px 0 3000px;height:auto'; \
           editor.style.cssText = 'flex:none;height:2500px'; \
           editor.focus({{ preventScroll: true }}); }})()",
        rt()
    ))
    .unwrap();
    let logged = |count: usize| {
        let there =
            format!("(async () => (await {}).islands[0].state.log.length === {count})()", rt());
        page.wait_until(&there, WAIT).unwrap();
    };
    // By the page's own clock: what was due in it before has run by then.
    let pause = |ms: u32| {
        page.eval(&format!("new Promise((done) => setTimeout(done, {ms}, 0))")).unwrap();
    };
    // Safari does it to about every third press, some time after the last.
    for count in 1..=12 {
        page.eval(
            "(() => { document.activeElement.blur(); island.caret('editor', [20, 5, 1, 14]); \
               scrollTo(0, scrollY + editor.getBoundingClientRect().top + 900); })()",
        )
        .unwrap();
        pause(300);
        let at = page.eval("scrollY").unwrap();
        let left = page.eval("editor.getBoundingClientRect().left + 20").unwrap().as_f64().unwrap();
        page.mouse("mouseMoved", left, 200.0, 0).unwrap();
        page.mouse("mousePressed", left, 200.0, 1).unwrap();
        page.mouse("mouseReleased", left, 200.0, 1).unwrap();
        logged(count);
        pause(200);
        assert_eq!(page.eval("scrollY").unwrap(), at, "press {count}");
        assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-editor");
    }
}

#[test]
fn a_page_that_is_left_and_come_back_to_tells_its_components() {
    let Some(browser) =
        browser_or_skip("a_page_that_is_left_and_come_back_to_tells_its_components")
    else {
        return;
    };
    let page = browser.page().unwrap();
    page.goto(&format!("{}/a", serve())).unwrap();
    ready(&page);
    let life = "document.getElementById('i0-life').textContent";
    assert_eq!(page.eval(life).unwrap(), "0 0");
    // Both of what a browser says, as no driver hides a page everywhere.
    page.eval(
        "(() => { globalThis.show = (hidden) => { \
           const say = (name, value) => Object.defineProperty(document, name, { configurable: true, get: () => value }); \
           say('hidden', hidden); say('visibilityState', hidden ? 'hidden' : 'visible'); \
           document.dispatchEvent(new Event('visibilitychange')); }; })()",
    )
    .unwrap();
    for (hidden, told) in [(true, "1 0"), (false, "1 1")] {
        page.eval(&format!("show({hidden})")).unwrap();
        page.wait_until(&format!("{life} === '{told}'"), WAIT).unwrap();
    }
}

/// Whether `test` may write the clipboard; if not, says that it is skipped.
/// A browser's clipboard is the system's, without a window too: on the
/// computer of whoever runs the tests, their own.
fn clipboard_or_skip(test: &str) -> bool {
    let may = std::env::var("RUSTNATIVE_CLIPBOARD_TESTS").as_deref() == Ok("1");
    if !may {
        skipped(
            test,
            "it overwrites the system's clipboard, so it runs only with RUSTNATIVE_CLIPBOARD_TESTS=1",
        );
    }
    may
}

// By itself, for it alone writes the clipboard.
#[test]
fn what_is_copied_in_a_browser_can_be_pasted() {
    const NAME: &str = "what_is_copied_in_a_browser_can_be_pasted";
    if !clipboard_or_skip(NAME) {
        return;
    }
    let Some(browser) = browser_with_or_skip(NAME, &["Browser.grantPermissions"]) else {
        return;
    };
    let origin = serve();
    let page = browser.page().unwrap();
    page.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).unwrap();
    page.goto(&format!("{origin}/input")).unwrap();
    ready(&page);
    page.grant(&origin, &["clipboardReadWrite", "clipboardSanitizedWrite"]).unwrap();
    page.click("#i1-copy").unwrap();
    page.click("#i1-paste").unwrap();
    page.wait_until("document.getElementById('i1-pasted').textContent !== ''", WAIT).unwrap();
    let pasted = page.eval("document.getElementById('i1-pasted').textContent").unwrap();
    // Not `assert_eq!`: it prints what was read, perhaps the person's own.
    let error = pasted.as_str().filter(|text| text.starts_with("error: "));
    assert!(pasted == "copied text", "not what was copied; {}", error.unwrap_or("another text"));
}

#[test]
fn input_navigation_and_services_in_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "input_navigation_and_services_in_a_browser",
        &["Input.imeSetComposition", "Emulation.setScriptExecutionDisabled"],
    ) else {
        return;
    };
    let origin = serve();
    let rt = rt();

    let page = browser.page().unwrap();
    page.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).unwrap();
    page.goto(&format!("{origin}/input")).unwrap();
    ready(&page);

    // An input method: composition events, and the committed text as the
    // control's value.
    page.focus("#i0-ime").unwrap();
    page.eval("(window.composed = 0, addEventListener('compositionend', () => { composed++; }))")
        .unwrap();
    page.call(
        "Input.imeSetComposition",
        json!({ "text": "にほ", "selectionStart": 2, "selectionEnd": 2 }),
    )
    .unwrap();
    page.call("Input.insertText", json!({ "text": "日本" })).unwrap();
    // The page counts the browser's own events, so what follows is read once
    // the last of them has gone by (U36 R12).
    page.wait_until(
        &format!("(async () => composed > 0 && (await {rt}).islands[0].state.text === '日本')()"),
        WAIT,
    )
    .unwrap();
    // The field owns its input: its text, and nothing of the composition or
    // of typing, which gave the same text again (U36 R2).
    assert_eq!(state(&page, 0)["log"], json!([]), "one delivery");

    // Tab: the islands' controls in document order.
    page.press("Tab").unwrap();
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "i1-save");
    page.press("Tab").unwrap();
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "i1-copy");

    // A captured pointer: its moves arrive outside the pad, and so does
    // its release.
    let (x, y) = page.center("#i0-pad").unwrap();
    let mouse = |kind: &str, x: f64, y: f64| {
        page.call(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": u8::from(kind != "mouseReleased"), "clickCount": 1 }),
        )
        .unwrap();
    };
    mouse("mouseMoved", x, y);
    mouse("mousePressed", x, y);
    page.wait_until(&format!("(async () => (await {rt}).islands[0].state.down)()"), WAIT).unwrap();
    mouse("mouseMoved", x + 300.0, y + 200.0);
    mouse("mouseReleased", x + 300.0, y + 200.0);
    page.wait_until(&format!("(async () => !(await {rt}).islands[0].state.down)()"), WAIT).unwrap();
    let log: Vec<String> = serde_json::from_value(state(&page, 0)["log"].clone()).unwrap();
    let outside = log.iter().filter_map(|line| line.strip_prefix("move ")).any(|position| {
        position.split(' ').next().and_then(|x| x.parse::<i32>().ok()).is_some_and(|x| x > 100)
    });
    assert!(outside, "a move outside the pad reached it: {log:?}");
    assert_eq!(log.last().map(String::as_str), Some("up"), "{log:?}");

    // Storage and HTTP.
    page.click("#i1-save").unwrap();
    page.wait_until("document.getElementById('i1-stored').textContent === 'kept'", WAIT).unwrap();
    page.click("#i1-fetch").unwrap();
    page.wait_until("document.getElementById('i1-fetched').textContent === 'pong'", WAIT).unwrap();

    // What the browser has: the headless browser has storage and HTTP, and
    // no Bluetooth or sensors.
    page.click("#i1-caps").unwrap();
    page.wait_until(
        &format!("(async () => (await {rt}).islands[1].state.caps.length > 0)()"),
        WAIT,
    )
    .unwrap();
    let caps: Vec<String> = serde_json::from_value(state(&page, 1)["caps"].clone()).unwrap();
    for present in ["fetch", "store", "load", "copy", "db_put"] {
        assert!(caps.iter().any(|name| name == present), "{present} in {caps:?}");
    }
    for absent in ["bluetooth", "sensor"] {
        assert!(!caps.iter().any(|name| name == absent), "no {absent} in {caps:?}");
    }
    // The permissions policy closes what the application did not declare.
    let policy = page.eval("document.permissionsPolicy ? document.permissionsPolicy.allowsFeature('geolocation') : false").unwrap();
    assert_eq!(policy, false);

    // Navigation in the page: the runtime stays loaded, the head follows,
    // and back and forward restore each page with its island's state.
    let nav = browser.page().unwrap();
    nav.goto(&format!("{origin}/a")).unwrap();
    ready(&nav);
    nav.eval("window.stayed = true").unwrap();
    for _ in 0..3 {
        nav.click("#i0-inc").unwrap();
    }
    nav.wait_until("document.getElementById('i0-value').textContent === '3'", WAIT).unwrap();
    nav.click("#go").unwrap();
    nav.wait_until(
        "location.pathname === '/b' && document.getElementById('here')?.textContent === 'B'",
        WAIT,
    )
    .unwrap();
    ready(&nav);
    assert_eq!(nav.eval("document.title").unwrap(), "B");
    assert_eq!(nav.eval("window.stayed === true").unwrap(), true, "no full load");
    nav.wait_until("document.getElementById('i0-value')?.textContent === '0'", WAIT).unwrap();
    nav.click("#i0-inc").unwrap();
    nav.wait_until("document.getElementById('i0-value').textContent === '1'", WAIT).unwrap();
    nav.back().unwrap();
    nav.wait_until(
        "location.pathname === '/a' && document.getElementById('i0-value')?.textContent === '3'",
        WAIT,
    )
    .unwrap();
    nav.forward().unwrap();
    nav.wait_until(
        "location.pathname === '/b' && document.getElementById('i0-value')?.textContent === '1'",
        WAIT,
    )
    .unwrap();
    assert_eq!(nav.eval("window.stayed === true").unwrap(), true);

    // A deep link renders its route on the server, typed query included.
    let deep = browser.page().unwrap();
    deep.set_script_enabled(false).unwrap();
    deep.goto(&format!("{origin}/b?start=5")).unwrap();
    assert_eq!(deep.eval("document.getElementById('i0-value').textContent").unwrap(), "5");
    assert_eq!(deep.eval("document.getElementById('go').getAttribute('href')").unwrap(), "/a");
    let console = nav.console();
    assert!(
        console
            .iter()
            .all(|line| !line.contains("rn:mismatch") && !line.contains("Content Security Policy")),
        "{console:?}"
    );
}
