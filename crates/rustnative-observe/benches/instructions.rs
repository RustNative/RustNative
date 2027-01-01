//! What `tools/gate/instructions.py` counts under `valgrind`: only what
//! [`counted_by_callgrind`] runs, so neither the building of a case nor its warming up
//! is in the count. It is here because this is the crate that sees both the
//! core and a traced server.

#![allow(clippy::expect_used, reason = "a benchmark: a failure is the run failing")]

use std::hint::black_box;

use rustnative_core::{
    Component, ComponentTree, Event, HttpRequest, HttpService, LayoutEngine, Node, NodeId, Size,
    TreeDiff, TreeSnapshot,
};
use rustnative_observe::server::{Caller, middleware};
use rustnative_observe::{StdoutExporter, Telemetry, Tracer};
use rustnative_server::local::InProcess;
use rustnative_server::{ServerApp, get};

/// Counting starts where this is entered and stops where it is left. Every
/// function with this in its name turns it over, so nothing else may have it.
#[inline(never)]
fn counted_by_callgrind(work: &mut dyn FnMut()) {
    work();
}

/// One changed child among `count` keyed ones.
fn diff(count: usize) {
    let tree = |changed: bool| {
        let text = |index| if changed && index == count / 2 { "changed" } else { "same" };
        let children = (0..count).map(|index| Node::label(format!("item-{index}"), text(index)));
        TreeSnapshot::from_node(&Node::column("root", children)).expect("unique keys")
    };
    let (previous, next) = (tree(false), tree(true));
    let mut found = 0;
    counted_by_callgrind(&mut || {
        found = black_box(TreeDiff::between(&previous, &next)).operations().len();
    });
    assert_eq!(found, 1);
}

/// About `count` nodes: a column of rows of nine labels that wrap.
fn layout(count: usize) {
    let rows = (0..count / 10).map(|row| {
        let cells = (0..9).map(|cell| Node::label(format!("cell-{row}-{cell}"), "words that wrap"));
        Node::row(format!("row-{row}"), cells)
    });
    let snapshot = TreeSnapshot::from_node(&Node::column("root", rows)).expect("unique keys");
    let mut placed = 0;
    counted_by_callgrind(&mut || {
        placed = black_box(LayoutEngine::new().layout(&snapshot, Size::new(800, 600))).len();
    });
    assert_eq!(placed, count / 10 * 10 + 1);
}

/// A button and `LABELS` labels, whose texts are new at each click.
#[derive(Default)]
struct Labels {
    clicks: usize,
}

const LABELS: usize = 10_000;

impl Component for Labels {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self::default()
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn update(&mut self, _event: Event) {
        self.clicks += 1;
    }

    fn view(&self) -> Node {
        let text = format!("after {}", self.clicks);
        let labels = (0..LABELS).map(|index| Node::label(format!("item-{index}"), text.clone()));
        Node::column("root", std::iter::once(Node::button("next", "Next")).chain(labels))
    }
}

/// A click, and the render it asks for of a component that has rendered
/// before: with one more tree of nodes to drop than the first has.
fn render() {
    let mut tree = ComponentTree::new(Labels::default());
    let target = NodeId::from_key("next");
    let mut click = || assert!(tree.dispatch(Event::Click { target }));
    click();
    counted_by_callgrind(&mut click);
    assert_eq!(tree.last_render_log().len(), 1);
}

/// Twice this many stay below what one address may ask of a server at once.
const REQUESTS: usize = 50;

/// Requests to a warm server, with the tracing middleware and no consent, or
/// without the middleware.
fn request(traced: bool) {
    let mut app = ServerApp::new().route("/hello", get(|| async { "hello" }).public());
    if traced {
        let stdout = StdoutExporter::new().expect("a thread");
        let off = Tracer::new("app", &Telemetry::default(), vec![Box::new(stdout)]);
        let (before, after) = middleware(off, Caller::Untrusted);
        app = app.before(before).after(after);
    }
    let service = InProcess(app.into_service());
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
    let ask = || {
        for _ in 0..REQUESTS {
            let request = HttpRequest::get("https://api.example.com/hello");
            let answer = runtime.block_on(service.execute(request)).expect("answers");
            assert_eq!(answer.status(), 200);
        }
    };
    ask();
    counted_by_callgrind(&mut || ask());
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("diff-1e4") => diff(10_000),
        Some("diff-1e5") => diff(100_000),
        Some("layout-1e3") => layout(1_000),
        Some("layout-1e4") => layout(10_000),
        Some("render-1e4") => render(),
        Some("request-plain") => request(false),
        Some("request-traced") => request(true),
        // `cargo bench` and `cargo test --benches` run it with their own.
        _ => println!("run by tools/gate/instructions.py"),
    }
}
