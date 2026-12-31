//! WebAssembly subtrees in a real browser (`PLAN.md` Web milestones A and
//! F): the example module builds for `wasm32-unknown-unknown`; a page loads
//! it only when it has a subtree that runs it; the subtree attaches to the
//! server's markup without a difference, handles events, runs a timer on the
//! host's clock, and runs in a Web Worker; and the same client component as
//! generated JavaScript, as WebAssembly, and as WebAssembly in a worker
//! leaves identical DOM after the same events. A task that is always ready
//! leaves clicks and painting to the person, on the page and in a worker.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unused_async,
    missing_docs,
    reason = "tests"
)]

use std::path::Path;
use std::time::Duration;

use rustnative_core::{ColorScheme, Component, ComponentContext, Event, Node, keys};
use rustnative_server::{ServerApp, get};
use rustnative_web::wasm::{WasmProps, WasmSubtree};
use rustnative_web::{Client, Head, Page, Strategy};
use rustnative_web_testing::{
    browser_or_skip, browser_with_or_skip, cargo_for_another_target, wasm_target_or_skip,
};
use web_subtree::busy::{Busy, BusyProps};
use web_subtree::counter::Counter;
use web_subtree::editor::Editor;
use web_subtree::loaded::Loaded;
use web_subtree::notes::{Notes, NotesProps};
use web_subtree::pair::Pair;
use web_subtree::place::Place;
use web_subtree::rows::Rows;
use web_subtree::spoken::Spoken;

const TARGET: &str = "wasm32-unknown-unknown";

/// The example, built for the browser; `None` where `test` is skipped.
fn module(test: &str) -> Option<Vec<u8>> {
    wasm_target_or_skip(test).then(|| built("web-subtree"))
}

/// The module of `package`.
fn built(package: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target/wasm");
    let output = cargo_for_another_target()
        .current_dir(&root)
        .args(["build", "-p", package, "--target", TARGET, "--release", "--target-dir"])
        .arg(&target)
        .output()
        .expect("cargo starts");
    assert!(
        output.status.success(),
        "the example does not build for {TARGET}:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let file = format!("{}.wasm", package.replace('-', "_"));
    std::fs::read(target.join(TARGET).join("release").join(file)).unwrap()
}

// Both passed as skipped after any failed build, a compile error too.
#[test]
#[should_panic(expected = "no-such-example")]
fn an_example_that_does_not_build_fails_with_what_cargo_said() {
    built("no-such-example");
}

/// A page with one subtree, as generated JavaScript, WebAssembly, or
/// WebAssembly in a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Js,
    Wasm,
    Worker,
    Notes,
    Pair,
    PairInWorker,
    Loaded {
        worker: bool,
        sends: bool,
    },
    Busy {
        worker: bool,
        tells: bool,
    },
    Spoken {
        worker: bool,
    },
    Editor {
        worker: bool,
    },
    Rows {
        worker: bool,
    },
    /// `dark`: the page provides that scheme around it.
    Place {
        worker: bool,
        dark: bool,
    },
    Plain,
}

struct Host(Kind);

impl Component for Host {
    type Props = Kind;
    type Message = ();
    fn new(kind: Kind) -> Self {
        Self(kind)
    }
    fn props(&self) -> &Kind {
        &self.0
    }
    fn set_props(&mut self, kind: Kind) {
        self.0 = kind;
    }
    fn view(&self) -> Node {
        Node::column("host", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let start = Counter { count: 1, ..Counter::default() };
        let subtree = match self.0 {
            Kind::Js => {
                context.child_with_props::<Client<Counter>, _>("subtree", start, Client::new)
            }
            Kind::Wasm | Kind::Worker => {
                let props = WasmProps::new("web-subtree", "counter", start);
                let props = if self.0 == Kind::Worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Client<Counter>>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Notes => {
                let props =
                    WasmProps::new("web-subtree", "notes", NotesProps { text: "hi".into() });
                context.child_with_props::<WasmSubtree<Notes>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Pair | Kind::PairInWorker => {
                let props = WasmProps::new("web-subtree", "pair", ());
                let props = if self.0 == Kind::Pair { props } else { props.in_worker() };
                context.child_with_props::<WasmSubtree<Pair>, _>("subtree", props, WasmSubtree::new)
            }
            Kind::Loaded { worker, sends } => {
                let props = WasmProps::new("web-subtree", "loaded", sends);
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Loaded>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Busy { worker, tells } => {
                let props = WasmProps::new("web-subtree", "busy", BusyProps { tells });
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Busy>, _>("subtree", props, WasmSubtree::new)
            }
            Kind::Spoken { worker } => {
                let props = WasmProps::new("web-subtree", "spoken", ());
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Spoken>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Editor { worker } => {
                let props = WasmProps::new("web-subtree", "editor", ());
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Editor>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Rows { worker } => {
                let props = WasmProps::new("web-subtree", "rows", ());
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Rows>, _>("subtree", props, WasmSubtree::new)
            }
            Kind::Place { worker, dark } => {
                if dark {
                    context.provide_env(&keys::COLOR_SCHEME, ColorScheme::Dark);
                }
                let props = WasmProps::new("web-subtree", "place", ());
                let props = if worker { props.in_worker() } else { props };
                context.child_with_props::<WasmSubtree<Place>, _>(
                    "subtree",
                    props,
                    WasmSubtree::new,
                )
            }
            Kind::Plain => Node::label("plain", "Nothing runs here"),
        };
        Node::column("host", [Node::label("title", "Subtree"), subtree])
    }
}

fn page(kind: Kind) -> Page {
    Page::new::<Host>(
        Head::new("Subtree", "A page served to a real browser by the subtree tests."),
        kind,
    )
}

fn serve(module: Vec<u8>) -> String {
    let app = ServerApp::new()
        .route("/js", get(|| async { page(Kind::Js) }).public())
        .route("/wasm", get(|| async { page(Kind::Wasm) }).public())
        .route("/worker", get(|| async { page(Kind::Worker) }).public())
        .route("/notes", get(|| async { page(Kind::Notes) }).public())
        .route("/pair", get(|| async { page(Kind::Pair) }).public())
        .route("/pair-in-worker", get(|| async { page(Kind::PairInWorker) }).public())
        .route("/plain", get(|| async { page(Kind::Plain) }).public())
        .resource("/watched-worker.js", || {
            let runtime = rustnative_web::runtime::runtime_url("/_rn/");
            let part = rustnative_web::runtime::runtime_wasm_url("/_rn/");
            let script = format!(
                "import * as rn from '{runtime}';\nimport wasm from '{part}';\n\
                 const {{ wasmWorker }} = wasm(rn);\n{WATCHED}"
            );
            let mut response = rustnative_server::Response::new(script.into());
            for (name, value) in [
                ("content-type", "text/javascript"),
                ("content-security-policy", "script-src 'self' 'wasm-unsafe-eval'"),
            ] {
                response.headers_mut().insert(name, http::HeaderValue::from_static(value));
            }
            response
        })
        .wasm_module("web-subtree", module);
    let app = [false, true].into_iter().fold(app, |app, worker| {
        let kind = move |sends| Kind::Loaded { worker, sends };
        let at = |name: &str| format!("/{name}{}", if worker { "-in-worker" } else { "" });
        let app = app
            .route(&at("loaded"), get(move || async move { page(kind(false)) }).public())
            .route(&at("loaded-there"), get(move || async move { there(kind(false)) }).public())
            .route(&at("sent"), get(move || async move { page(kind(true)) }).public());
        let spoken = move || async move { page(Kind::Spoken { worker }).lang("ar") };
        let place = |dark| move || async move { page(Kind::Place { worker, dark }) };
        let app = app
            .route(&at("spoken"), get(spoken).public())
            .route(
                &at("editor"),
                get(move || async move { page(Kind::Editor { worker }) }).public(),
            )
            .route(&at("rows"), get(move || async move { page(Kind::Rows { worker }) }).public())
            .route(&at("place"), get(place(false)).public())
            .route(&at("dark-place"), get(place(true)).public());
        [false, true].into_iter().fold(app, |app, tells| {
            let kind = Kind::Busy { worker, tells };
            app.route(&busy(worker, tells), get(move || async move { page(kind) }).public())
        })
    });
    listen(app)
}

fn listen(app: ServerApp) -> String {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    format!("http://localhost:{port}")
}

/// A page the server leaves to the browser to render.
fn there(kind: Kind) -> Page {
    page(kind).strategy(Strategy::ClientOnly)
}

/// Where the page is whose task never waits, and what its component does.
fn busy(worker: bool, tells: bool) -> String {
    format!(
        "/busy-{}-{}",
        if worker { "worker" } else { "page" },
        if tells { "tells" } else { "still" }
    )
}

/// The runtime's worker, which counts what goes in and out of its module: the
/// resumes asked for and not yet reported run, the pumps, the views it sends.
const WATCHED: &str = r"
const seen = { most: 0, pumps: 0, views: 0 };
let open = 0;
const { instantiateStreaming } = WebAssembly;
WebAssembly.instantiateStreaming = async (response, imports) => {
  const { rn_wake } = imports.rn;
  imports.rn.rn_wake = (delay) => { if (delay < 0) seen.most = Math.max(seen.most, ++open); rn_wake(delay); };
  const { instance } = await instantiateStreaming(response, imports);
  const rn_pump = (resumed) => { seen.pumps++; open -= resumed; return instance.exports.rn_pump(resumed); };
  return { instance: { exports: { ...instance.exports, rn_pump } } };
};
const post = self.postMessage.bind(self);
self.postMessage = (message) => { if (message.type === 'view') seen.views++; post(message); };
self.addEventListener('message', ({ data }) => { if (data.type === 'seen') post({ type: 'seen', ...seen }); });
wasmWorker();
";

const WAIT: Duration = Duration::from_secs(15);

fn rt() -> String {
    format!("import('{}')", rustnative_web::runtime::runtime_url("/_rn/"))
}

// The worker kept a module and never answered with it: a subtree was there
// without a network for as long as the browser's own cache had its module.
#[test]
fn a_webassembly_subtree_of_an_installed_page_works_without_a_network() {
    let name = "a_webassembly_subtree_of_an_installed_page_works_without_a_network";
    let Some(module) = module(name) else { return };
    let needs =
        ["Target.getTargets", "Network.emulateNetworkConditions", "Network.clearBrowserCache"];
    let Some(browser) = browser_with_or_skip(name, &needs) else { return };
    let app = ServerApp::new()
        .route("/wasm", get(|| async { page(Kind::Wasm) }).public())
        .route("/worker", get(|| async { page(Kind::Worker) }).public())
        .wasm_module("web-subtree", module)
        .pwa(rustnative_web::pwa::Pwa::new("Subtrees"));
    let origin = listen(app);
    let page = browser.page().unwrap();
    let count = |page: &rustnative_web_testing::Page, count: i32| {
        let shown =
            format!("document.getElementById('i0-count')?.textContent === 'Count: {count}'");
        let waited = page.wait_until(&shown, WAIT);
        assert!(waited.is_ok(), "not {count}: {:?}", page.console());
    };
    let open = |path: &str| {
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    };
    open("/wasm");
    page.wait_until("navigator.serviceWorker.controller !== null", WAIT).unwrap();
    // A visit it controls: the page and what it loads are kept.
    for path in ["/wasm", "/worker"] {
        open(path);
        page.click("#i0-add").unwrap();
        count(&page, 2);
    }
    let has_module = "(async () => { for (const name of await caches.keys()) \
         for (const { url } of await (await caches.open(name)).keys()) \
         if (url.endsWith('.wasm')) return true; return false; })()";
    page.wait_until(has_module, WAIT).unwrap();

    // No network, and nothing in the browser's own cache.
    page.set_offline_everywhere(true).unwrap();
    page.call("Network.clearBrowserCache", serde_json::json!({})).unwrap();
    let rt = rt();
    for (path, runs) in [("/wasm", "WasmIsland"), ("/worker", "WorkerIsland")] {
        open(path);
        page.click("#i0-add").unwrap();
        count(&page, 2);
        let island = format!("(async () => (await {rt}).islands[0].constructor.name)()");
        assert_eq!(page.eval(&island).unwrap(), runs, "{path}");
    }
}

// Review of `Page::lang`: the markup was in the page's language, and the module
// that went on with it in the default one.
#[test]
fn a_webassembly_subtree_goes_on_in_its_pages_language() {
    let name = "a_webassembly_subtree_goes_on_in_its_pages_language";
    let Some(module) = module(name) else { return };
    let Some(browser) = browser_or_skip(name) else { return };
    let origin = serve(module);
    for path in ["/spoken", "/spoken-in-worker"] {
        let page = browser.page().unwrap();
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        page.click("#i0-ask").unwrap();
        let said = "document.getElementById('i0-said').textContent";
        page.wait_until(&format!("{said}.endsWith(', 1')"), WAIT).unwrap();
        assert_eq!(page.eval(said).unwrap(), "ar right to left, 1", "{path}");
        let console = page.console();
        assert!(!console.iter().any(|line| line.contains("rn:mismatch")), "{path}: {console:?}");
    }
}

// Plan Task 3.6, the Web's host traits: a module read the defaults in every
// browser. Its first view is still the server's, which knows none.
#[test]
fn a_webassembly_subtree_hears_what_the_persons_browser_is_like() {
    let name = "a_webassembly_subtree_hears_what_the_persons_browser_is_like";
    let Some(module) = module(name) else { return };
    let needs = ["Emulation.setEmulatedMedia", "Emulation.setDeviceMetricsOverride"];
    let Some(browser) = browser_with_or_skip(name, &needs) else { return };
    let origin = serve(module);
    let media = |page: &rustnative_web_testing::Page, features: &[(&str, &str)]| {
        let features: Vec<_> = features
            .iter()
            .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
            .collect();
        page.call("Emulation.setEmulatedMedia", serde_json::json!({ "features": features }))
            .unwrap();
    };
    for path in ["/place", "/place-in-worker", "/dark-place", "/dark-place-in-worker"] {
        let page = browser.page().unwrap();
        let provided = path.starts_with("/dark");
        media(
            &page,
            &[
                ("prefers-color-scheme", "light"),
                ("prefers-reduced-motion", "reduce"),
                ("prefers-contrast", "more"),
            ],
        );
        page.emulate(None, Some(500)).unwrap();
        page.goto(&format!("{origin}{path}")).unwrap();
        let sent = page.eval("fetch(location.href).then((page) => page.text())").unwrap();
        let assumed = format!(
            "{} Full Standard Fine 1024 Medium [true, true, false]",
            if provided { "Dark" } else { "Light" }
        );
        assert!(sent.as_str().unwrap().contains(&assumed), "{path}: {sent}");
        let is = |expected: &str| {
            let shown =
                format!("document.getElementById('i0-place')?.textContent === '{expected}'");
            let waited = page.wait_until(&shown, WAIT);
            let is = page.eval("document.getElementById('i0-place')?.textContent");
            assert!(waited.is_ok(), "{path}: {is:?} is not {expected}: {:?}", page.console());
        };
        let scheme = if provided { "Dark" } else { "Light" };
        // A worker has neither a storage nor a clipboard, whatever the page has.
        let can = if path.ends_with("-in-worker") { "false, false" } else { "true, true" };
        is(&format!("{scheme} Reduced High Fine 500 Compact [{can}, false]"));
        // Each changed by itself while it runs; the page's own scheme stays.
        // All three are named each time: one that is not is the machine's,
        // and Windows Server has its motion reduced.
        let other = ("prefers-color-scheme", if provided { "light" } else { "dark" });
        let more = ("prefers-contrast", "more");
        media(&page, &[other, ("prefers-reduced-motion", "reduce"), more]);
        is(&format!("Dark Reduced High Fine 500 Compact [{can}, false]"));
        let full = ("prefers-reduced-motion", "no-preference");
        media(&page, &[other, full, more]);
        is(&format!("Dark Full High Fine 500 Compact [{can}, false]"));
        media(&page, &[other, full, ("prefers-contrast", "no-preference")]);
        is(&format!("Dark Full Standard Fine 500 Compact [{can}, false]"));
        page.emulate(None, Some(900)).unwrap();
        is(&format!("Dark Full Standard Fine 900 Expanded [{can}, false]"));
        let console = page.console();
        assert!(!console.iter().any(|line| line.contains("rn:mismatch")), "{path}: {console:?}");
    }
}

#[test]
fn webassembly_subtrees_in_a_browser() {
    const NAME: &str = "webassembly_subtrees_in_a_browser";
    // Built first: a browser runs under a time limit, which a cold build
    // would use up.
    let Some(module) = module(NAME) else { return };
    let Some(browser) = browser_or_skip(NAME) else { return };
    let origin = serve(module);
    let rt = rt();
    let fetched_wasm =
        "performance.getEntriesByType('resource').some((entry) => entry.name.endsWith('.wasm'))";

    // Pages with no subtree never fetch a module.
    let plain = browser.page().unwrap();
    plain.goto(&format!("{origin}/plain")).unwrap();
    assert_eq!(plain.eval(fetched_wasm).unwrap(), false);

    let pages: Vec<_> = ["js", "wasm", "worker"]
        .iter()
        .map(|path| {
            let page = browser.page().unwrap();
            page.goto(&format!("{origin}/{path}")).unwrap();
            page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT)
                .unwrap();
            page.wait_until(
                "document.getElementById('i0-count')?.textContent === 'Count: 1'",
                WAIT,
            )
            .unwrap();
            page
        })
        .collect();
    let [js, wasm, worker] = [&pages[0], &pages[1], &pages[2]];
    // None loads what answers a tool's questions.
    let part = |name| {
        let loaded = "performance.getEntriesByType('resource')";
        format!("{loaded}.some((entry) => entry.name.includes('/{name}.'))")
    };
    for page in &pages {
        assert_eq!(page.eval(&part("rn")).unwrap(), true);
        assert_eq!(page.eval(&part("rn-inspect")).unwrap(), false);
    }
    assert_eq!(js.eval(fetched_wasm).unwrap(), false, "the JavaScript page loads no module");
    assert_eq!(wasm.eval(fetched_wasm).unwrap(), true);
    assert_eq!(
        wasm.eval(&format!("(async () => (await {rt}).islands[0].constructor.name)()")).unwrap(),
        "WasmIsland"
    );
    assert_eq!(
        worker.eval(&format!("(async () => (await {rt}).islands[0].constructor.name)()")).unwrap(),
        "WorkerIsland"
    );

    // Compiling WebAssembly is allowed on the page that runs it, and only there.
    let policy =
        "fetch(location.href).then((response) => response.headers.get('content-security-policy'))";
    assert!(wasm.eval(policy).unwrap().as_str().unwrap().contains("'wasm-unsafe-eval'"));
    assert!(!js.eval(policy).unwrap().as_str().unwrap().contains("wasm-unsafe-eval"));

    // The same events, the same DOM.
    let island = "document.querySelector('[data-rn-i=\"0\"]').outerHTML";
    let same = |step: &str| {
        let expected = js.eval(island).unwrap();
        for (name, page) in [("wasm", wasm), ("worker", worker)] {
            assert_eq!(page.eval(island).unwrap(), expected, "{name} after {step}");
        }
    };
    same("attaching");
    for (name, page) in [("js", js), ("wasm", wasm), ("worker", worker)] {
        page.click("#i0-add").unwrap();
        page.click("#i0-add").unwrap();
        if page
            .wait_until("document.getElementById('i0-count').textContent === 'Count: 3'", WAIT)
            .is_err()
        {
            panic!(
                "{name}: {} {:?}",
                page.eval("document.getElementById('i0-count').textContent").unwrap(),
                page.console()
            );
        }
    }
    same("two clicks");
    for (name, page) in [("js", js), ("wasm", wasm), ("worker", worker)] {
        page.focus("#i0-name").unwrap();
        page.type_text("Ada").unwrap();
        if page
            .wait_until("document.getElementById('i0-greeting').textContent === 'Hello, Ada'", WAIT)
            .is_err()
        {
            panic!(
                "{name}: {} {:?}",
                page.eval("document.getElementById('i0-greeting').textContent").unwrap(),
                page.console()
            );
        }
    }
    same("typing");
    for page in [js, wasm, worker] {
        page.click("#i0-on").unwrap();
        page.click("#i0-reset").unwrap();
        page.wait_until("document.getElementById('i0-count').textContent === 'Count: 0'", WAIT)
            .unwrap();
    }
    same("a toggle and a reset");
    for page in [js, wasm, worker] {
        let console = page.console();
        assert!(
            console
                .iter()
                .all(|line| !line.contains("rn:mismatch")
                    && !line.contains("Content Security Policy")),
            "{console:?}"
        );
    }

    // A component inside the subtree hears what is done to it, and the other
    // does not (`L7-F17`): the module looked its nodes up by their own keys,
    // which name nodes of the subtree's root alone.
    for path in ["pair", "pair-in-worker"] {
        let pair = browser.page().unwrap();
        pair.goto(&format!("{origin}/{path}")).unwrap();
        pair.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        // One expression: the page's policy refuses a list of statements to
        // Safari's driver.
        pair.eval("(() => { globalThis.of = (key) => document.querySelectorAll(`[id$='~${key}']`); of('add')[1].click(); of('add')[1].click(); })()")
            .unwrap();
        let counts = "[...of('count')].map((it) => it.textContent).join()";
        let heard = pair.wait_until(&format!("{counts} === 'Count: 0,Count: 2'"), WAIT);
        assert!(heard.is_ok(), "{path}: {} {:?}", pair.eval(counts).unwrap(), pair.console());
        pair.eval("of('name')[0].focus()").unwrap();
        pair.type_text("Ada").unwrap();
        pair.wait_until("of('greeting')[0].textContent === 'Hello, Ada'", WAIT).unwrap();
        assert_eq!(pair.eval("of('greeting')[1].textContent").unwrap(), "Hello, ");
        let console = pair.console();
        assert!(console.iter().all(|line| !line.contains("rn:mismatch")), "{console:?}");
    }

    // A component that a task which is ready at once put in the place of
    // another: the server's markup is from after the task, so the module's
    // first view is not as it, and the next one is, down to the names, which
    // the view that was not taken gives nothing to (`L7-F17`). A page that is
    // rendered in the browser has nothing to compare. And a message that the
    // first render sent there arrives, though it wakes nobody.
    for (path, ran) in [
        ("loaded", true),
        ("loaded-in-worker", true),
        ("loaded-there", false),
        ("loaded-there-in-worker", false),
        ("sent", false),
        ("sent-in-worker", false),
    ] {
        let loaded = browser.page().unwrap();
        loaded.goto(&format!("{origin}/{path}")).unwrap();
        loaded.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        let sent = loaded.eval("fetch(location.href).then((it) => it.text())").unwrap();
        assert_eq!(sent.as_str().unwrap().contains("Count: 7"), ran, "{path}: on the server");
        // By any name where the server gave this one none.
        let of = |key: &str| {
            let name = if ran { "/part~" } else { "~" };
            format!("document.querySelector(`[id$='{name}{key}']`)")
        };
        let there =
            loaded.wait_until(&format!("{}?.textContent === 'Count: 7'", of("count")), WAIT);
        assert!(there.is_ok(), "{path}: {:?}", loaded.console());
        loaded.eval(&format!("{}.click()", of("add"))).unwrap();
        let count = format!("{}.textContent", of("count"));
        let heard = loaded.wait_until(&format!("{count} === 'Count: 8'"), WAIT);
        assert!(heard.is_ok(), "{path}: {:?}", loaded.console());
        let console = loaded.console();
        assert!(console.iter().all(|line| !line.contains("rn:mismatch")), "{path}: {console:?}");
    }

    // Full Rust in the browser: replicated text merged, and a timer on the
    // host's clock.
    let notes = browser.page().unwrap();
    notes.goto(&format!("{origin}/notes")).unwrap();
    notes.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    notes
        .wait_until("document.getElementById('i0-ticks')?.textContent === 'Ticks: 3'", WAIT)
        .unwrap();
    notes.click("#i0-type-left").unwrap();
    notes.click("#i0-type-left").unwrap();
    notes.click("#i0-type-right").unwrap();
    notes.wait_until("document.getElementById('i0-right').textContent === 'hib'", WAIT).unwrap();
    assert_eq!(notes.eval("document.getElementById('i0-left').textContent").unwrap(), "hiaa");
    notes.click("#i0-merge").unwrap();
    notes.wait_until(
        "document.getElementById('i0-left').textContent.length === 5 && \
         document.getElementById('i0-left').textContent === document.getElementById('i0-right').textContent",
        WAIT,
    )
    .unwrap();
    let merged = notes.eval("document.getElementById('i0-left').textContent").unwrap();
    let merged = merged.as_str().unwrap();
    assert!(merged.starts_with("hi") && merged.contains("aa") && merged.contains('b'), "{merged}");
    let console = notes.console();
    assert!(console.iter().all(|line| !line.contains("rn:mismatch")), "{console:?}");
}

/// A task that wakes itself on every poll (L3-F22): the person's clicks are
/// answered and the page is painted while it runs, on the page's own thread
/// and in a worker, whether or not each step changes what is shown.
#[test]
fn a_task_that_is_always_ready_leaves_clicks_and_painting_in_a_browser() {
    const NAME: &str = "a_task_that_is_always_ready_leaves_clicks_and_painting_in_a_browser";
    let Some(module) = module(NAME) else { return };
    let Some(browser) = browser_or_skip(NAME) else { return };
    let origin = serve(module);
    let rt = rt();
    for (worker, tells) in [(true, false), (true, true), (false, false), (false, true)] {
        let path = busy(worker, tells);
        let page = browser.page().unwrap();
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        // A click is told the steps the task has made by then.
        let steps = "Number(document.getElementById('i0-poked').textContent)";
        let mut before = 0;
        for _ in 0..3 {
            page.click("#i0-poke").unwrap();
            page.wait_until(&format!("{steps} > {before}"), WAIT)
                .unwrap_or_else(|_| panic!("{path}: a click: {:?}", page.console()));
            before = page.eval(steps).unwrap().as_u64().unwrap();
        }
        // Painted meanwhile, and one resume of the module at a time.
        let got = page
            .eval(&format!(
                "(async () => {{ const {{ islands: [island] }} = await {rt}; \
                   let open = 0, least = 0, most = 0, frames = 0; \
                   if (island.subtree) {{ \
                     const {{ wake, subtree: {{ pump }} }} = island; \
                     island.wake = function (delay) {{ if (delay < 0) most = Math.max(most, ++open); wake.call(this, delay); }}; \
                     island.subtree.pump = (resumed) => {{ if (resumed) least = Math.min(least, --open); return pump(resumed); }}; \
                   }} \
                   const told = () => document.getElementById('i0-told').textContent, first = told(); \
                   const until = performance.now() + 1000; \
                   while (performance.now() < until) {{ await new Promise(requestAnimationFrame); frames++; }} \
                   return [frames, most - least, told() !== first]; }})()"
            ))
            .unwrap();
        assert!(got[0].as_u64().unwrap() >= 10, "{path}: frames: {got}");
        assert_eq!(got[1], u64::from(!worker), "{path}: resumes at a time: {got}");
        assert_eq!(got[2], tells, "{path}: what each step tells is shown: {got}");
        // The last click is heard, and nothing runs on.
        page.click("#i0-stop").unwrap();
        page.click("#i0-poke").unwrap();
        page.wait_until(&format!("{steps} > {before}"), WAIT).unwrap();
        before = page.eval(steps).unwrap().as_u64().unwrap();
        page.click("#i0-poke").unwrap();
        let still = format!("new Promise((done) => setTimeout(() => done({steps}), 100))");
        assert_eq!(page.eval(&still).unwrap(), before, "{path}: it stopped");
        let console = page.console();
        assert!(
            !console
                .iter()
                // Edge asks for an icon that no page here names.
                .filter(|line| !line.ends_with("/favicon.ico)"))
                .any(|line| line.starts_with("error") || line.contains("rn:")),
            "{path}: {console:?}"
        );
    }

    // In the worker too one resume at a time; and it sends the page no view
    // that is as the last one, nor another before the page has taken that.
    // Before the page has said whether it takes the first, nothing runs; if
    // the server's markup is another, one more view comes, and it goes on.
    for tells in [false, true] {
        let path = busy(true, tells);
        let page = browser.page().unwrap();
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        let got = page
            .eval(&format!(
                "(async () => {{ const {{ islands: [{{ spec, scope, flow }}] }} = await {rt}; \
                   const worker = new Worker('/watched-worker.js', {{ type: 'module' }}); \
                   const next = (type) => new Promise((done, failed) => {{ worker.onerror = failed; \
                     worker.onmessage = ({{ data }}) => {{ if (data.type === type) done(data); if (data.type === 'error') failed(data.message); }}; }}); \
                   const seen = async (from) => {{ for (;;) {{ worker.postMessage({{ type: 'seen' }}); const now = await next('seen'); if (now.pumps > from + 200) return now; }} }}; \
                   worker.postMessage({{ type: 'init', url: new URL(spec.m, location).href, component: spec.component, props: spec.s, scope, flow }}); \
                   await next('view'); await new Promise((done) => setTimeout(done, 100)); \
                   worker.postMessage({{ type: 'seen' }}); const got = [await next('seen')]; \
                   const second = next('view'); worker.postMessage({{ type: 'other' }}); await second; got.push(await seen(0)); \
                   for (const message of [{{ type: 'drawn' }}, {{ type: 'event', event: {{ type: 'Click', target: 'poke' }}, sequence: 1 }}]) {{ \
                     worker.postMessage(message); got.push(await seen(got.at(-1).pumps)); }} \
                   worker.terminate(); return got.map(({{ most, pumps, views }}) => [most, views, pumps > 0]); }})()"
            ))
            .unwrap();
        let drawn = 2 + u64::from(tells);
        let expected = [(0, 1, false), (1, 2, true), (1, drawn, true), (1, drawn + 1, true)];
        assert_eq!(got, serde_json::json!(expected), "{path}");
    }
}

// U41b
#[test]
fn the_hidden_field_stands_at_the_caret_a_subtree_names() {
    const NAME: &str = "the_hidden_field_stands_at_the_caret_a_subtree_names";
    let Some(module) = module(NAME) else { return };
    let Some(browser) = browser_with_or_skip(NAME, &["Page.addScriptToEvaluateOnNewDocument"])
    else {
        return;
    };
    let origin = serve(module);
    // An `EditContext`'s bounds cannot be read, so the browser has none.
    let without = "delete HTMLElement.prototype.editContext; delete globalThis.EditContext;";
    for path in ["editor", "editor-in-worker"] {
        let page = browser.page().unwrap();
        page.call("Emulation.setFocusEmulationEnabled", serde_json::json!({ "enabled": true }))
            .unwrap();
        page.call(
            "Page.addScriptToEvaluateOnNewDocument",
            serde_json::json!({ "source": without }),
        )
        .unwrap();
        page.goto(&format!("{origin}/{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        page.focus("#i0-editor").unwrap();
        for (typed, text, caret) in [("a", "a", 8), ("bc", "abc", 24)] {
            page.call("Input.insertText", serde_json::json!({ "text": typed })).unwrap();
            let drawn = format!("document.getElementById('i0-editor').textContent === '{text}'");
            page.wait_until(&drawn, WAIT).unwrap();
            let at = "(() => { const node = document.getElementById('i0-editor'); \
                      const box = node.getBoundingClientRect(); \
                      const field = node.shadowRoot.firstChild.getBoundingClientRect(); \
                      return [field.x - box.x, field.y - box.y, field.height]; })()";
            assert_eq!(page.eval(at).unwrap(), serde_json::json!([caret, 5, 14]), "{path}: {text}");
        }
    }
}

// Second pass, C1: a module's request for the keyboard was dropped, and the
// arrow that made it scrolled the page as well.
#[test]
fn a_subtree_moves_the_keyboard_along_its_rows_in_a_browser() {
    const NAME: &str = "a_subtree_moves_the_keyboard_along_its_rows_in_a_browser";
    let Some(module) = module(NAME) else { return };
    let Some(browser) = browser_with_or_skip(NAME, &["Input.dispatchKeyEvent"]) else { return };
    let origin = serve(module);
    for path in ["rows", "rows-in-worker"] {
        let page = browser.page().unwrap();
        page.goto(&format!("{origin}/{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        page.eval("addEventListener('keydown', (event) => { globalThis.last = event; })").unwrap();
        page.focus("#i0-row-0").unwrap();
        // Two at once: a worker's answer to the first is never drawn.
        for _ in 0..2 {
            page.press("ArrowDown").unwrap();
            assert_eq!(page.eval("last.defaultPrevented").unwrap(), true, "{path}");
        }
        let at = "document.activeElement.id === 'i0-row-2'";
        page.wait_until(at, WAIT).unwrap_or_else(|error| {
            panic!("{path}: at {:?}: {error}", page.eval("document.activeElement.id"))
        });
        page.press("Enter").unwrap();
        let clicked = "document.getElementById('i0-clicked').textContent === '[2]'";
        page.wait_until(clicked, WAIT).unwrap();
    }
}
