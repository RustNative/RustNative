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

/// `sw.js`, the service worker (`crate::pwa`), shipped as `rn.js` is,
/// before its build's values are written in.
pub const SW_JS: &str = include_str!(concat!(env!("OUT_DIR"), "/sw.js"));

/// The runtime's own hash: what its URL carries, and the build of a page
/// that is told no other ([`crate::PageContext`]`::build`).
#[must_use]
pub fn hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| crate::hash::class_name("", RUNTIME_JS))
}

/// The runtime's URL below `base` (`/_rn/`): its name carries its hash, so
/// it is cached forever and replaced by a new URL when it changes.
#[must_use]
pub fn runtime_url(base: &str) -> String {
    format!("{base}rn.{}.js", hash())
}

/// The Web Worker script a worker-run WebAssembly subtree starts: it imports
/// the runtime, beside it, and hands itself over.
#[must_use]
pub fn worker_js() -> String {
    format!("import {{ wasmWorker }} from \"./rn.{}.js\";\nwasmWorker();\n", hash())
}

/// The worker script's URL below `base`.
#[must_use]
pub fn worker_url(base: &str) -> String {
    format!("{base}worker.{}.js", crate::hash::class_name("", &worker_js()))
}
