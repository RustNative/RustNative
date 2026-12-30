//! The web budget scenarios (`PLAN.md` Web milestone J, `C42-4`): what
//! `rustnative bench --target web` runs and measures against
//! `budgets/web.toml`. `--scenario web` prints one JSON object:
//!
//! - `route_script_kb`: the JavaScript the home route loads (the runtime and
//!   its island's module);
//! - `runtime_js_kb`: the runtime alone, as shipped;
//! - `runtime_live_js_kb`: its part for live subtrees, as shipped;
//! - `runtime_wasm_js_kb`: its part for WebAssembly subtrees, as shipped;
//! - `runtime_all_js_kb`: all of these, which a page with both loads;
//! - `unrelated_routes_script_growth_kb`: how much that grows when ten
//!   unrelated routes, each with a heavy module, join the site — nothing,
//!   because each route loads only its own modules;
//! - on a throttled profile (CPU ×4, 150 ms and 1.6 Mb/s), in headless
//!   Edge: `startup_ms` (to the islands being ready), `lcp_ms` (largest
//!   contentful paint), `cls` (cumulative layout shift), `js_heap_mb` (the
//!   page's JavaScript heap after a collection), and `inp_ms` (a
//!   click's interaction to next paint).

#![allow(
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::semicolon_if_nothing_returned,
    reason = "a measurement harness, with client logic written as an application would"
)]

mod screens;

use std::process::ExitCode;
use std::time::Duration;

use rustnative_server::{ServerApp, get};
use rustnative_web::export::Site;
use rustnative_web::{Head, Page};
use serde_json::json;

use screens::Route;

fn page(home: bool) -> Page {
    Page::new::<Route>(Head::new("Bench", "A page the web budget scenarios measure."), home)
        .lang("en")
}

fn home_script_bytes(unrelated: usize) -> usize {
    let mut site = Site::new().page("/", || page(true));
    for index in 0..unrelated {
        site = site.page(&format!("/report-{index}"), || page(false));
    }
    let folder =
        std::env::temp_dir().join(format!("rn-web-bench-{}-{unrelated}", std::process::id()));
    let report = site.export(&folder).expect("the export");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a scratch export in the temporary folder; a leftover is a stray, not a loss"
    )]
    let _ = std::fs::remove_dir_all(&folder);
    report.routes.iter().find(|route| route.path == "/").map_or(0, |route| route.script_bytes)
}

#[allow(clippy::cast_precision_loss, reason = "kilobytes")]
fn kilobytes(bytes: usize) -> f64 {
    bytes as f64 / 1024.0
}

fn browser_metrics() -> serde_json::Value {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let app = ServerApp::new().route("/", get(|| async { page(true) }).public());
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).expect("a port");
    let port = listener.local_addr().expect("an address").port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    let browser = rustnative_web_testing::Browser::launch()
        .expect("the browser started")
        .expect("a browser (Edge or Chrome)");
    let page = browser.page().expect("a page");
    page.throttle(4.0, Some((150, 1600))).expect("throttling");
    page.goto(&format!("http://localhost:{port}/")).expect("the page");
    page.wait_until(
        "document.documentElement.hasAttribute('data-rn-ready')",
        Duration::from_secs(30),
    )
    .expect("ready");
    page.click("#i0-add").expect("a click");
    page.wait_until(
        "document.getElementById('i0-count').textContent === '1'",
        Duration::from_secs(10),
    )
    .expect("the click");
    std::thread::sleep(Duration::from_millis(300));
    let metrics = page
        .eval(&format!(
            "(async () => (await import('{}')).metrics())()",
            rustnative_web::runtime::runtime_url("/_rn/")
        ))
        .expect("the metrics");
    // The page's live JavaScript heap once the island has run, collected
    // first so the number is what the page keeps, not garbage awaiting it.
    page.call("HeapProfiler.enable", json!({})).expect("the heap profiler");
    page.call("HeapProfiler.collectGarbage", json!({})).expect("a collection");
    let heap = page.call("Runtime.getHeapUsage", json!({})).expect("the heap usage");
    #[allow(clippy::cast_precision_loss, reason = "megabytes")]
    let js_heap_mb = heap["usedSize"].as_f64().unwrap_or(f64::MAX) / (1024.0 * 1024.0);
    json!({
        "js_heap_mb": js_heap_mb,
        "startup_ms": metrics["ready"].as_f64().unwrap_or(f64::MAX),
        "lcp_ms": metrics["lcp"].as_f64().unwrap_or(f64::MAX),
        "cls": metrics["cls"].as_f64().unwrap_or(f64::MAX),
        // Under the event-timing threshold (16 ms) there is no entry: the
        // interaction was that fast.
        "inp_ms": metrics["inp"].as_f64().unwrap_or(0.0),
    })
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    let scenario = arguments
        .iter()
        .position(|argument| argument == "--scenario")
        .and_then(|at| arguments.get(at + 1));
    if scenario.map(String::as_str) != Some("web") {
        eprintln!("usage: web-bench --scenario web");
        return ExitCode::FAILURE;
    }
    let alone = home_script_bytes(0);
    let beside = home_script_bytes(10);
    let mut measured = browser_metrics();
    measured["route_script_kb"] = json!(kilobytes(alone));
    let [own, live, wasm] = [
        rustnative_web::runtime::RUNTIME_JS,
        rustnative_web::runtime::RUNTIME_LIVE_JS,
        rustnative_web::runtime::RUNTIME_WASM_JS,
    ]
    .map(str::len);
    measured["runtime_js_kb"] = json!(kilobytes(own));
    measured["runtime_live_js_kb"] = json!(kilobytes(live));
    measured["runtime_wasm_js_kb"] = json!(kilobytes(wasm));
    measured["runtime_all_js_kb"] = json!(kilobytes(own + live + wasm));
    measured["unrelated_routes_script_growth_kb"] = json!(kilobytes(beside.saturating_sub(alone)));
    println!("{measured}");
    ExitCode::SUCCESS
}
