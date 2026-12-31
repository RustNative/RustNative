//! The first frame of a live subtree in a real browser (`L7-F17`): it finds
//! the elements the page was served with, those of the components inside the
//! subtree too, so what a person began before the connection goes on.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rustnative_core::environment::{SizeClass, keys};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Capability, Component, ComponentContext, Event,
    MotionPreference, Node, NodeId,
};
use rustnative_server::{MethodRouter, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::{browser_or_skip, browser_with_or_skip};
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

// Two fields that take one word, and then are read-only or disabled, and a
// number that is 10 at least.
component!(
    Word { words: [String; 2], number: i64, done: u32 },
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        let [fixed, off] = self.words.clone();
        let info = AccessibilityInfo::new(AccessibilityRole::TextInput).name("Word");
        let info = info.read_only(!fixed.is_empty());
        Node::column(
            "words",
            [
                Node::label("heard", format!("{fixed}, {off}, {}", self.number)),
                Node::text_input("fixed", fixed).with_accessibility(info),
                Node::text_input("off", off.clone()).disabled(!off.is_empty()),
                Node::spinner("number", self.number.max(10), 10, 99),
                Node::button("done", self.done.to_string()),
            ],
        )
    },
    fn update(&mut self, event: Event) {
        let key = event.target().and_then(NodeId::local_key);
        match event {
            Event::TextChanged { value, .. } => {
                self.words[usize::from(key.as_deref() == Some("off"))] = value;
            }
            Event::ValueChanged { value, .. } => self.number = value,
            Event::Click { .. } => self.done += 1,
            _ => {}
        }
    }
);

component!(
    Form {},
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let words = LiveProps::server("/live-words", ());
        context.child_with_props::<Live<Word>, _>("live", words, Live::new)
    },
    fn update(&mut self, _: Event) {}
);

struct Words;

impl LiveApp for Words {
    type Root = Word;
    fn root(&self, _: Option<Value>) -> Word {
        Word::new(())
    }
}

// Says where it is and what the person's browser is like.
component!(
    Place {},
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let place = format!(
            "{} {:?} {:?} {:?} {} {}",
            context.env(&keys::LOCALE).tag(),
            context.env(&keys::LAYOUT_DIRECTION),
            context.env(&keys::COLOR_SCHEME),
            context.env(&keys::REDUCED_MOTION),
            context.env(&keys::WINDOW_WIDTH),
            context.capabilities().supports(Capability::Ime),
        );
        Node::label("place", place)
    },
    fn update(&mut self, _: Event) {}
);

component!(
    InPlace {},
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.provide_env(&keys::REDUCED_MOTION, MotionPreference::Reduced);
        let props = LiveProps::server("/live-place", ());
        context.child_with_props::<Live<Place>, _>("live", props, Live::new)
    },
    fn update(&mut self, _: Event) {}
);

struct Places;

impl LiveApp for Places {
    type Root = Place;
    fn root(&self, _: Option<Value>) -> Place {
        Place::new(())
    }
}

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
    let words = LiveServer::new(Words, Duration::from_secs(30));
    words.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let form =
        || async { Page::new::<Form>(Head::new("Form", "Fields, for tests."), ()).lang("en") };
    let places = LiveServer::new(Places, Duration::from_secs(30));
    places.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let place = || async {
        Page::new::<InPlace>(Head::new("Place", "A live subtree that says where it is."), ())
            .lang("ar")
    };
    let app = ServerApp::new().route("/", get(page).public()).route("/words", get(form).public());
    let app = app.route("/place", get(place).public());
    let app = live.mount::<()>(app, "/live", MethodRouter::public);
    let app = words.mount::<()>(app, "/live-words", MethodRouter::public);
    let app = places.mount::<()>(app, "/live-place", MethodRouter::public);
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

// A person types on while the server closes the field: what came too late is
// not taken, and does not stay on the screen as if it were.
#[test]
fn a_field_closed_under_a_persons_hands_shows_what_the_server_has() {
    let Some(browser) =
        browser_or_skip("a_field_closed_under_a_persons_hands_shows_what_the_server_has")
    else {
        return;
    };
    let (address, _start) = serve();
    let page = browser.page().unwrap();
    page.goto(&format!("{address}words")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.eval(
        "(globalThis.of = (key) => document.querySelector(`[id$=\"${key}\"]`), \
         globalThis.type = (key, value) => { const field = of(key); field.focus(); \
           field.value = value; field.dispatchEvent(new Event('input', { bubbles: true })); }, \
         of('done').click())",
    )
    .unwrap();
    // The session is there: each value goes to it, and not only the last.
    page.wait_until("of('done').textContent === '1'", WAIT).unwrap();
    page.eval("['fixed', 'off'].forEach((key) => { type(key, 'a'); type(key, 'ab'); })").unwrap();
    page.wait_until("of('heard').textContent.startsWith('a, a, ')", WAIT).unwrap();
    // Nothing more is on its way once a later click is answered.
    page.eval("of('done').click()").unwrap();
    page.wait_until("of('done').textContent === '2'", WAIT).unwrap();
    let shown = page
        .eval("[of('heard').textContent, of('fixed').value, of('fixed').readOnly, of('off').value, of('off').disabled]")
        .unwrap();
    assert_eq!(shown, json!(["a, a, 0", "a", true, "a", true]), "{:?}", page.console());
}

// The 1 of a 15 is no number of a field that begins at 10. It is not sent, and
// is left to the person until they leave the field.
#[test]
fn a_number_is_sent_once_it_is_in_its_range() {
    let Some(browser) = browser_or_skip("a_number_is_sent_once_it_is_in_its_range") else {
        return;
    };
    let (address, _start) = serve();
    let page = browser.page().unwrap();
    page.goto(&format!("{address}words")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.eval(
        "(globalThis.of = (key) => document.querySelector(`[id$=\"${key}\"]`), \
         globalThis.type = (value) => { const field = of('number'); field.focus(); \
           field.value = value; field.dispatchEvent(new Event('input', { bubbles: true })); }, \
         type('1'), of('done').click(), 0)",
    )
    .unwrap();
    page.wait_until("of('done').textContent === '1'", WAIT).unwrap();
    let shown = "[of('heard').textContent, of('number').value]";
    assert_eq!(page.eval(shown).unwrap(), json!([", , 0", "1"]), "{:?}", page.console());
    page.eval("type('15')").unwrap();
    page.wait_until("of('heard').textContent === ', , 15'", WAIT).unwrap();
    page.eval("(type('150'), of('number').blur())").unwrap();
    page.wait_until("of('number').value === '15'", WAIT).unwrap();
}

// A page that is shown again from memory is of whoever was there. Until the
// server says that they still are, its session does not go on: it would send
// again, as whoever is there now, what was not acknowledged.
#[test]
fn a_session_of_a_page_shown_again_goes_on_once_its_person_is_known() {
    let name = "a_session_of_a_page_shown_again_goes_on_once_its_person_is_known";
    let Some(browser) = browser_or_skip(name) else { return };
    let (address, _start) = serve();
    let page = browser.page().unwrap();
    page.goto(&format!("{address}words")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/_rn/");
    let begun = page
        .eval(&format!(
            "(async () => {{ const {{ islands }} = await import('{runtime}'); \
               const real = fetch, Socket = WebSocket; globalThis.begun = 0; \
               globalThis.fetch = (url, init) => init?.method === 'HEAD' \
                 ? new Promise((go) => {{ globalThis.answer = go; }}) \
                   .then(() => real(url, {{ ...init, signal: undefined }})) : real(url, init); \
               globalThis.WebSocket = class extends Socket {{ \
                 constructor(url) {{ super(url); begun++; }} }}; \
               for (const type of ['pagehide', 'pageshow']) \
                 dispatchEvent(new PageTransitionEvent(type, {{ persisted: true }})); \
               islands[0].socket?.close(); islands[0].connect(); return begun; }})()"
        ))
        .unwrap();
    assert_eq!(begun, 0, "it does not go on before the answer");
    page.eval("(answer(), true)").unwrap();
    page.wait_until("begun > 0", WAIT).unwrap();
    page.eval("document.querySelector('[id$=\"done\"]').click()").unwrap();
    let answered = "document.querySelector('[id$=\"done\"]').textContent === '1'";
    let waited = page.wait_until(answered, WAIT);
    assert!(waited.is_ok(), "{:?}", page.console());
}

// OWED (web-hosts) and plan Task 3.6: a session knew neither its page's
// language nor the person's browser. Its first frame is the server's markup;
// then it hears the rest, and each change.
#[test]
fn a_session_goes_on_in_its_page_and_hears_what_the_browser_is_like() {
    let name = "a_session_goes_on_in_its_page_and_hears_what_the_browser_is_like";
    let Some(browser) = browser_with_or_skip(name, &["Emulation.setEmulatedMedia"]) else { return };
    let (address, _start) = serve();
    let page = browser.page().unwrap();
    let scheme = |value: &str| {
        let feature = json!({ "name": "prefers-color-scheme", "value": value });
        page.call("Emulation.setEmulatedMedia", json!({ "features": [feature] })).unwrap();
    };
    scheme("dark");
    page.goto(&format!("{address}place")).unwrap();
    let sent = page.eval("fetch(location.href).then((page) => page.text())").unwrap();
    assert!(sent.as_str().unwrap().contains("ar Rtl Light Reduced 1024 true"), "{sent}");
    let is = |scheme: &str| {
        let shown = "document.querySelector('[data-rn-i]')?.textContent";
        let expected = format!("`ar Rtl {scheme} Reduced ${{innerWidth}} true`");
        let waited = page.wait_until(&format!("{shown} === {expected}"), WAIT);
        assert!(waited.is_ok(), "{scheme}: {:?} {:?}", page.eval(shown), page.console());
    };
    is("Dark");
    scheme("light");
    is("Light");
}
