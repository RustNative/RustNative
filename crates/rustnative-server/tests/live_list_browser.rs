//! The library's `ListView` and `TreeView` in a live subtree, in a real
//! browser: the arrows, the keyboard and Enter mean one row (second pass, C1).

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_components::behaviour::TreeItem;
use rustnative_components::{ListView, ListViewProps, TreeView, TreeViewProps};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Component, ComponentContext, Event, Node, Store,
};
use rustnative_server::{MethodRouter, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_with_or_skip;
use serde_json::{Value, json};

/// A list and a tree, and what each of them has.
struct Shelf {
    fruit: Store<Option<usize>>,
    file: Store<Option<String>>,
    opened: Store<Option<String>>,
    /// Each file that was opened.
    all: Vec<String>,
}

impl Component for Shelf {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self {
            fruit: Store::new("fruit", None),
            file: Store::new("file", None),
            opened: Store::new("opened", None),
            all: Vec::new(),
        }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("shelf", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let fruit = context.select(&self.fruit, |fruit| *fruit);
        let file = context.select(&self.file, Clone::clone);
        if let Some(opened) = context.select(&self.opened, Clone::clone) {
            self.opened.set(None);
            self.all.push(opened);
        }
        let list = ListViewProps {
            label: "Fruit".into(),
            items: (0..40).map(|index| format!("{} fruit", index + 1)).collect(),
            selected: self.fruit.clone(),
            ..ListViewProps::default()
        };
        let item = |id: &str, parent: Option<&str>| TreeItem {
            id: id.into(),
            label: id.into(),
            parent: parent.map(str::to_owned),
        };
        let tree = TreeViewProps {
            label: "Files".into(),
            items: vec![item("src", None), item("lib.rs", Some("src")), item("notes.txt", None)],
            selected: self.file.clone(),
            activated: self.opened.clone(),
        };
        // Texts, and one button: no component goes along these.
        let row = |node: Node, stop| {
            let info = AccessibilityInfo::new(AccessibilityRole::ListItem).focusable(stop);
            node.with_accessibility(info)
        };
        let news = ["Rain", "Sun"].map(|text| row(Node::label(text, text), false));
        let more = row(Node::button("more", "More"), true);
        let news = Node::column("news", news.into_iter().chain([more]))
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List).name("News"));
        let shown = [
            Node::text_input("name", ""),
            Node::label("fruit", format!("{fruit:?}")),
            Node::label("file", file.unwrap_or_default()),
            Node::label("opened", self.all.join(" ")),
            context.child_with_props::<ListView, _>("list", list, ListView::new),
            context.child_with_props::<TreeView, _>("tree", tree, TreeView::new),
            news,
        ];
        Node::column("shelf", shown)
    }
}

struct Shelves;

impl LiveApp for Shelves {
    type Root = Shelf;
    fn root(&self, _: Option<Value>) -> Shelf {
        Shelf::new(())
    }
}

/// The page the shelf is on.
struct Desk;

impl Component for Desk {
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
        Node::column("desk", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::server("/live", ());
        let live = context.child_with_props::<Live<Shelf>, _>("shelf", props, Live::new);
        Node::column("desk", [live])
    }
}

fn serve() -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let live = LiveServer::new(Shelves, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let page =
        || async { Page::new::<Desk>(Head::new("Desk", "A list, for its tests."), ()).lang("en") };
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

#[test]
fn the_keys_of_a_live_list_and_a_live_tree_mean_the_row_with_the_keyboard_in_a_browser() {
    const NAME: &str =
        "the_keys_of_a_live_list_and_a_live_tree_mean_the_row_with_the_keyboard_in_a_browser";
    let Some(browser) = browser_with_or_skip(NAME, &["Input.dispatchKeyEvent"]) else { return };
    let page = browser.page().unwrap();
    page.goto(&serve()).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.frames > 0)()"), WAIT).unwrap();

    let at = |text: &str| {
        let is = format!("document.activeElement.textContent.trim() === '{text}'");
        page.wait_until(&is, WAIT).unwrap_or_else(|error| {
            let now = page.eval("document.activeElement.outerHTML").unwrap();
            panic!("the keyboard is not at {text:?} but at {now}: {error}")
        });
    };
    let says = |key: &str, text: &str| {
        let is = format!("document.getElementById('i0-{key}').textContent === '{text}'");
        page.wait_until(&is, WAIT).unwrap_or_else(|error| {
            let now = page.eval(&format!("document.getElementById('i0-{key}').textContent"));
            panic!("{key} is {now:?}, not {text:?}: {error}")
        });
    };
    let stops = |role: &str| {
        let count = format!(
            "[...document.querySelectorAll('[role={role}]:not(#i0-more)')].filter((row) => row.tabIndex === 0).length"
        );
        page.eval(&count).unwrap()
    };

    page.eval(
        "{ globalThis.prevented = []; globalThis.refused = 0; \
           document.addEventListener('rn:live-refused', () => refused++); \
           addEventListener('keydown', (event) => { \
             if (event.key !== 'Tab') prevented = [...new Set([...prevented, event.defaultPrevented])]; \
           }); }",
    )
    .unwrap();

    // The list is one stop of Tab, and the arrows go along it.
    page.focus("#i0-name").unwrap();
    page.press("Tab").unwrap();
    at("1 fruit");
    assert_eq!(stops("listitem"), 1);
    page.press("ArrowDown").unwrap();
    says("fruit", "Some(0)");
    page.press("ArrowDown").unwrap();
    says("fruit", "Some(1)");
    at("2 fruit");
    page.press("End").unwrap();
    says("fruit", "Some(39)");
    page.press("Home").unwrap();
    says("fruit", "Some(0)");
    at("1 fruit");
    assert_eq!(page.eval("prevented").unwrap(), json!([true]), "none scrolled the page too");
    assert_eq!(stops("listitem"), 1);
    // A letter finds a row by its name.
    page.press("3").unwrap();
    says("fruit", "Some(2)");
    at("3 fruit");
    // One that is held on goes on, and fills no queue.
    for _ in 0..200 {
        page.call(
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown", "key": "ArrowDown", "code": "ArrowDown",
                "windowsVirtualKeyCode": 40, "autoRepeat": true,
            }),
        )
        .unwrap();
    }
    page.wait_until(&format!("(async () => {live}.unacknowledged.length === 0)()"), WAIT).unwrap();
    assert_eq!(page.eval("refused").unwrap(), 0);

    // The keyboard is not taken from the field for an answer that comes late.
    page.focus("[role=listitem]:not([tabindex='-1'])").unwrap();
    page.press("Home").unwrap();
    page.focus("#i0-name").unwrap();
    says("fruit", "Some(0)");
    page.wait_until(&format!("(async () => {live}.unacknowledged.length === 0)()"), WAIT).unwrap();
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "i0-name");

    // Where only one row can be pressed, the page scrolls as ever.
    page.focus("#i0-more").unwrap();
    page.eval("prevented = []").unwrap();
    page.press("ArrowDown").unwrap();
    assert_eq!(page.eval("prevented").unwrap(), json!([false]));

    // In the tree Enter opens the item the arrows reached, once and no other.
    page.click("[role=treeitem]").unwrap();
    says("file", "src");
    // The click opened the folder.
    for file in ["lib.rs", "notes.txt"] {
        page.press("ArrowDown").unwrap();
        says("file", file);
        at(file);
    }
    page.press("Enter").unwrap();
    says("opened", "notes.txt");
    says("file", "notes.txt");
    assert_eq!(stops("treeitem"), 1);

    // Before a list hears what is in sight of it, it has one row on the page.
    page.focus("[role=listitem]:not([tabindex='-1'])").unwrap();
    page.eval(
        "{ const row = document.activeElement; prevented = []; \
           for (const other of [...row.parentElement.querySelectorAll('[role=listitem]')]) \
             if (other !== row) other.remove(); }",
    )
    .unwrap();
    page.press("ArrowDown").unwrap();
    assert_eq!(page.eval("prevented").unwrap(), json!([true]), "the component's key");
}
