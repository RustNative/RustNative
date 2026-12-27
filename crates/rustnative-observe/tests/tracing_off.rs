//! What tracing costs while it is off, counted in allocations rather than
//! time (plan Task 8.6, L9d.4; `budgets/core.toml`,
//! `tracing_off_request_ratio`).

#![allow(clippy::expect_used, reason = "a test: a failure is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use rustnative_core::{HttpRequest, HttpService};
use rustnative_observe::server::{Caller, middleware};
use rustnative_observe::{Level, StdoutExporter, Telemetry, TracedHttp, Tracer, conventions};
use rustnative_server::local::InProcess;
use rustnative_server::{ServerApp, get};

thread_local! {
    /// Allocations made on this thread: each test counts its own.
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only a
// thread-local counter, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // A thread whose locals are gone counts nothing.
        ALLOCATIONS.try_with(|count| count.set(count.get() + 1)).unwrap_or_default();
        // SAFETY: the caller upholds `alloc`'s contract, which is `System`'s.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, so from `System`.
        unsafe { System.dealloc(pointer, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A tracer with an exporter and no consent.
fn off() -> Tracer {
    let telemetry = Telemetry::default();
    let stdout = StdoutExporter::new().expect("a thread");
    Tracer::new("app", &telemetry, vec![Box::new(stdout)])
}

const REQUESTS: usize = 20;

/// The allocations of [`REQUESTS`] requests, once the service is warm. The
/// runtime is this thread's own, so the service's work is counted too.
async fn cost(http: &dyn HttpService) -> usize {
    let mut before = 0;
    for request in 0..2 * REQUESTS {
        if request == REQUESTS {
            before = ALLOCATIONS.with(Cell::get);
        }
        let request = HttpRequest::get("https://api.example.com/hello");
        let response = http.execute(request).await.expect("answers");
        assert_eq!(response.status(), 200);
    }
    ALLOCATIONS.with(Cell::get) - before
}

fn app() -> ServerApp {
    ServerApp::new().route("/hello", get(|| async { "hello" }).public())
}

#[tokio::test]
async fn tracing_that_is_off_costs_a_request_nothing_measurable() {
    let budget = include_str!("../../../budgets/core.toml");
    let max: f64 = budget
        .lines()
        .find(|line| line.starts_with("tracing_off_request_ratio"))
        .and_then(|line| line.split("max = ").nth(1))
        .and_then(|rest| rest.split([',', ' ', '}']).next())
        .and_then(|max| max.parse().ok())
        .expect("budgets/core.toml has tracing_off_request_ratio = { max = N, ... }");
    let (before, after) = middleware(off(), Caller::Untrusted);
    let plain = cost(&InProcess(app().into_service())).await;
    let traced = cost(&InProcess(app().before(before).after(after).into_service())).await;
    #[expect(clippy::cast_precision_loss, reason = "allocation counts are far below 2^52")]
    let ratio = traced as f64 / plain as f64;
    assert!(ratio <= max, "traced {traced}, plain {plain}: {ratio:.3}");

    // The client's wrapper is a service around a service: its boxed future
    // is all it adds.
    let service: Arc<dyn HttpService> = Arc::new(InProcess(app().into_service()));
    let http = TracedHttp::new(Arc::clone(&service), off());
    let (direct, wrapped) = (cost(&*service).await, cost(&http).await);
    assert!(wrapped <= direct + REQUESTS, "wrapped {wrapped}, direct {direct}");
}

#[test]
fn a_span_that_is_not_recorded_allocates_nothing() {
    let tracer = off();
    let before = ALLOCATIONS.with(Cell::get);
    let span = tracer.span("render", None).attribute(conventions::COMPONENT, "NoteList");
    tracer.log(Level::Info, "rendered", &[("rows", 12.into())], span.context());
    span.fail("no");
    drop(span);
    assert_eq!(ALLOCATIONS.with(Cell::get) - before, 0);
}
