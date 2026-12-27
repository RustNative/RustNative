//! The first frame of a live subtree in a real browser (`L7-F17`): it finds
//! the elements the page was served with, those of the components inside the
//! subtree too, so what a person began before the connection goes on.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rustnative_core::environment::SizeClass;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Component, ComponentContext, Event, Node, NodeId,
};
use rustnative_server::{ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_or_skip;
use serde_json::{Value, json};

/// A component without props that is all in its `render` and `update`.
macro_rules! component {
    ($name:ident { $($field:ident: $type:ty),* }, $render:item, $update:item) => {
        #[derive(Default)]
        struct $name { $($field: $type),* }
        impl Component for $name {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self::default()
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::column("empty", [])
            }
            $render
            $update
        }
    };
}

// A field its label names, by the ids of the two, and how wide it is.
component!(
    Name { text: String },
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let class = context.container_classes("name").map(|classes| classes.width);
        let wide = class.is_some_and(|class| class != SizeClass::Compact);
        let title = Node::label("title", "Name");
        let named = AccessibilityInfo::new(AccessibilityRole::TextInput).labelled_by("title");
        Node::column(
            "name",
            [
                title,
                Node::text_input("field", self.text.clone()).with_accessibility(named),
                Node::label("width", if wide { "wide" } else { "narrow" }),
            ],
        )
    },
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.text = value;
        }
    }
);

// A count, and another component inside it.
component!(
    Counter { count: u32 },
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let name = context.child_with_props::<Name, _>("whose name", (), Name::new);
        Node::column(
            "counter",
            [Node::label("count", self.count.to_string()), Node::button("add", "Add"), name],
        )
    },
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target.local_key().as_deref() == Some("add"))
        {
            self.count += 1;
        }
    }
);

// The one that takes its place under its key, with a field of the same key.
component!(
    Other {},
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("counter", [Node::label("count", "other")])
    },
    fn update(&mut self, _: Event) {}
);

component!(
    Part { other: bool },
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let child = if self.other {
            context.child_with_props::<Other, _>("a~b", (), Other::new)
        } else {
            context.child_with_props::<Counter, _>("a~b", (), Counter::new)
        };
        Node::column("part", [Node::button("swap~", "Swap"), child])
    },
    fn update(&mut self, event: Event) {
        self.other |=
            matches!(event, Event::Click { target } if target == NodeId::from_key("swap~"));
    }
);

// The page numbers its components otherwise than the session does its own:
// one of them is before the live subtree.
component!(
    Around {},
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let before = context.child_with_props::<Other, _>("before", (), Other::new);
        let part = context.child_with_props::<Live<Part>, _>(
            "live",
            LiveProps::server("/live", ()),
            Live::new,
        );
        Node::column("around", [before, part])
    },
    fn update(&mut self, _: Event) {}
);

/// Sessions that start when they are told to.
struct Parts(Mutex<Receiver<()>>);

impl LiveApp for Parts {
    type Root = Part;
    fn root(&self, _: Option<Value>) -> Part {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).recv().unwrap();
        Part::new(())
    }
}

fn serve() -> (String, Sender<()>) {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (start, started) = channel();
    let live = LiveServer::new(Parts(Mutex::new(started)), Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let page = || async {
        Page::new::<Around>(Head::new("Around", "A live subtree of components, for its tests."), ())
            .lang("en")
    };
    let app = live.mount(ServerApp::new().route("/", get(page).public()), "/live");
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    (format!("http://localhost:{port}/"), start)
}

const WAIT: Duration = Duration::from_secs(20);

// L7-F17: a component's elements were named by its number in the tree of the
// page or of the session, so the first frame drew every subtree with a
// component in it anew.
#[test]
fn a_first_frame_finds_the_elements_of_the_components_in_it() {
    let Some(browser) = browser_or_skip("a_first_frame_finds_the_elements_of_the_components_in_it")
    else {
        return;
    };
    let (address, start) = serve();
    let page = browser.page().unwrap();
    page.goto(&address).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    let marked = page
        .eval(
            // One expression: Safari's driver gives a list of statements to
            // the page's own `eval`, which its policy refuses.
            "(() => { globalThis.part = document.querySelector('[data-rn-i]'); \
             globalThis.all = () => [...document.querySelectorAll('[data-rn-i], [data-rn-i] *')]; \
             globalThis.of = (key) => all().find((it) => it.id.endsWith(`~${key}`)); \
             for (const it of all()) it.marked = true; \
             globalThis.field = of('field'); field.focus(); field.value = 'Ada'; \
             field.dispatchEvent(new Event('input', { bubbles: true })); \
             return [all().length > 6, document.getElementById(field.getAttribute('aria-labelledby'))?.textContent]; })()",
        )
        .unwrap();
    assert_eq!(marked, json!([true, "Name"]), "the page's own markup");

    start.send(()).unwrap();
    // The child hears its click and is told its width: both by its name.
    page.wait_until("(of('add').click(), of('count').textContent !== '0')", WAIT).unwrap();
    page.wait_until("of('width').textContent === 'wide'", WAIT).unwrap();
    let kept = page
        .eval(
            "[all().filter((it) => !it.marked).map((it) => it.id), \
              part === document.querySelector('[data-rn-i]'), \
              field.isConnected, document.activeElement === field, field.value]",
        )
        .unwrap();
    assert_eq!(kept, json!([[], true, true, true, "Ada"]), "{:?}", page.console());

    // Another component under the same key is another one.
    page.eval("part.querySelector('button').click()").unwrap();
    page.wait_until("of('count').textContent === 'other'", WAIT).unwrap();
    assert_eq!(
        page.eval("[of('counter').marked, of('count').marked]").unwrap(),
        json!([null, null])
    );
}
