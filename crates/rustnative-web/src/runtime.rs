//! The browser runtime's source: fixed JavaScript the framework ships
//! (never generated), served as a hashed, immutable asset.
//!
//! `runtime/rn.js` holds the client subset's semantics (Rust's integer
//! overflow, float and string formatting), the realizer that mirrors
//! [`crate::dom`] and [`crate::css`], the DOM patcher, and the island
//! runtime: attaching generated modules to server-rendered markup,
//! delivering events, and carrying out effects.

/// `rn.js`, as shipped: `build.rs` drops its whole-line comments, blank
/// lines and indentation.
pub const RUNTIME_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/rn.js"));

/// `rebuild.js`, which the runtime loads from beside itself in a page of a
/// development run only: a server serves it only there.
pub const REBUILD_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/rebuild.js"));

/// `rn-live.js`, as shipped: the runtime's part for live subtrees, which a
/// page with one names beside the runtime.
pub const RUNTIME_LIVE_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/rn-live.js"));

/// `rn-wasm.js`, as shipped: the runtime's part for WebAssembly subtrees,
/// which it loads from beside itself where a page has one.
pub const RUNTIME_WASM_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/rn-wasm.js"));

/// `rn-inspect.js`, as shipped: the runtime's part that answers the inspection
/// protocol, which it loads from beside itself when it is first asked. No page
/// loads it by itself.
pub const RUNTIME_INSPECT_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/rn-inspect.js"));

/// `sw.js`, the service worker (`crate::pwa`), shipped as `rn.js` is,
/// before its build's values are written in.
pub const SW_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/sw.js"));

/// The runtime's own hash, of all its files: what their URLs carry, and the
/// build of a page that is told no other ([`crate::PageContext`]`::build`).
#[must_use]
pub fn hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| {
        let parts = [RUNTIME_JS, RUNTIME_LIVE_JS, RUNTIME_WASM_JS, RUNTIME_INSPECT_JS];
        crate::hash::class_name("", &parts.concat())
    })
}

/// The runtime's URL below `base` (`/_rn/`): its name carries its hash, so
/// it is cached forever and replaced by a new URL when it changes.
#[must_use]
pub fn runtime_url(base: &str) -> String {
    format!("{base}rn.{}.js", hash())
}

/// The URL below `base` of the runtime's part for live subtrees
/// ([`RUNTIME_LIVE_JS`]), with the one hash too.
#[must_use]
pub fn runtime_live_url(base: &str) -> String {
    format!("{base}rn-live.{}.js", hash())
}

/// The URL below `base` of the runtime's part for WebAssembly subtrees
/// ([`RUNTIME_WASM_JS`]): the runtime finds it by its own name, so both carry
/// the one hash.
#[must_use]
pub fn runtime_wasm_url(base: &str) -> String {
    format!("{base}rn-wasm.{}.js", hash())
}

/// The URL below `base` of the runtime's part that answers the inspection
/// protocol ([`RUNTIME_INSPECT_JS`]), found by its name as well.
#[must_use]
pub fn runtime_inspect_url(base: &str) -> String {
    format!("{base}rn-inspect.{}.js", hash())
}

/// The Web Worker script a worker-run WebAssembly subtree starts: it imports
/// both parts of the runtime, beside it, and hands itself over.
#[must_use]
pub fn worker_js() -> String {
    let (runtime, wasm) = (runtime_url("./"), runtime_wasm_url("./"));
    format!(
        "import * as rn from \"{runtime}\";\nimport wasm from \"{wasm}\";\nwasm(rn).wasmWorker();\n"
    )
}

/// The worker script's URL below `base`.
#[must_use]
pub fn worker_url(base: &str) -> String {
    format!("{base}worker.{}.js", crate::hash::class_name("", &worker_js()))
}
