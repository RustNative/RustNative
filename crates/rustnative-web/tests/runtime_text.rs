//! The runtime as shipped: `build.rs` drops whole-line comments, blank
//! lines, indentation and types from `src/runtime/*.js`. These tests check that the
//! shipped text is the same program as the source, and that the home route's
//! script stays inside its budget without a browser to measure it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::must_use_candidate,
    missing_docs,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::process::Command;

use rustnative_web::runtime::{
    REBUILD_JS, RUNTIME_INSPECT_JS, RUNTIME_JS, RUNTIME_LIVE_JS, RUNTIME_WASM_JS, SW_JS,
};

const RN_SOURCE: &str = include_str!("../src/runtime/rn.js");
const REBUILD_SOURCE: &str = include_str!("../src/runtime/rebuild.js");
const LIVE_SOURCE: &str = include_str!("../src/runtime/rn-live.js");
const WASM_SOURCE: &str = include_str!("../src/runtime/rn-wasm.js");
const INSPECT_SOURCE: &str = include_str!("../src/runtime/rn-inspect.js");
const SW_SOURCE: &str = include_str!("../src/runtime/sw.js");

#[rustnative_web::client]
pub mod least {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Least {
        pub count: i32,
    }

    impl Least {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}

        pub fn view(&self) -> Node {
            Node::label("least", format!("{}", self.count))
        }
    }
}

#[test]
fn only_comments_types_and_indentation_are_dropped() {
    for (source, shipped) in [
        (RN_SOURCE, RUNTIME_JS),
        (REBUILD_SOURCE, REBUILD_JS),
        (LIVE_SOURCE, RUNTIME_LIVE_JS),
        (WASM_SOURCE, RUNTIME_WASM_JS),
        (INSPECT_SOURCE, RUNTIME_INSPECT_JS),
        (SW_SOURCE, SW_JS),
    ] {
        assert!(shipped.len() < source.len());
        assert!(!shipped.contains("/** @"), "a type is shipped");
        // Every shipped line is a source line, in order, at most unindented
        // and without its types.
        let untyped = |line: &str| {
            let mut parts = line.split("/** @type {");
            let first = parts.next().unwrap_or_default().to_owned();
            parts.fold(first, |text, part| {
                text + part.split_once("*/ ").map_or("", |(_, code)| code)
            })
        };
        let mut lines = source.lines();
        for line in shipped.lines() {
            assert!(
                lines.any(|original| original == line || untyped(original.trim_start()) == line),
                "not a source line, or out of order: {line}"
            );
        }
    }
    // The one template literal that spans lines keeps its blank line.
    assert!(REBUILD_JS.contains("`The build failed:\n\n${event.data}`;"));
}

#[test]
fn the_shipped_runtime_parses_and_exports_what_the_source_does() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE)");
        return;
    };
    let directory =
        std::env::temp_dir().join(format!("rn-runtime-text-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    for (name, text) in [
        ("source.mjs", RN_SOURCE),
        ("shipped.mjs", RUNTIME_JS),
        ("rebuild-source.mjs", REBUILD_SOURCE),
        ("rebuild-shipped.mjs", REBUILD_JS),
        ("live-source.mjs", LIVE_SOURCE),
        ("live-shipped.mjs", RUNTIME_LIVE_JS),
        ("wasm-source.mjs", WASM_SOURCE),
        ("wasm-shipped.mjs", RUNTIME_WASM_JS),
        ("inspect-source.mjs", INSPECT_SOURCE),
        ("inspect-shipped.mjs", RUNTIME_INSPECT_JS),
        ("sw-source.js", SW_SOURCE),
        ("sw-shipped.js", SW_JS),
    ] {
        std::fs::write(directory.join(name), text).unwrap();
    }
    for name in ["sw-source.js", "sw-shipped.js"] {
        let status = Command::new(&node).arg("--check").arg(directory.join(name)).status().unwrap();
        assert!(status.success(), "{name} does not parse");
    }
    let script = r#"
const both = (name) => Promise.all([import(`./${name}source.mjs`), import(`./${name}shipped.mjs`)]);
const shape = (m) => Object.keys(m).sort().map((k) => `${k}:${typeof m[k]}:${m[k]?.length}`).join("\n");
const all = await Promise.all(["", "rebuild-"].map(both));
// Called with the runtime, a part gives what it has.
for (const name of ["live-", "wasm-", "inspect-"]) all.push((await both(name)).map((part, at) => part.default(all[0][at])));
// Of a class, what each of its instances has.
all.push(all[2].map(({ prototype }) => Object.fromEntries(Object.getOwnPropertyNames(prototype).map((name) => [name, prototype[name]]))));
const said = all.map(([a, b]) =>
  shape(a) === shape(b) ? "same" : `source:\n${shape(a)}\nshipped:\n${shape(b)}`);
process.stdout.write(said.join());
"#;
    std::fs::write(directory.join("compare.mjs"), script).unwrap();
    let output = Command::new(&node).arg(directory.join("compare.mjs")).output().unwrap();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(stdout, "same,same,same,same,same,same");
}

// Each part finds the others by the hash in its own name: with one that only
// some of them made, a page of an earlier build would take a later part.
#[test]
fn the_parts_of_the_runtime_are_named_by_what_all_of_them_hold() {
    use rustnative_web::runtime::{
        hash, runtime_inspect_url, runtime_live_url, runtime_url, runtime_wasm_url,
    };
    let all = [RUNTIME_JS, RUNTIME_LIVE_JS, RUNTIME_WASM_JS, RUNTIME_INSPECT_JS].concat();
    let hash = hash();
    assert_eq!(hash, rustnative_web::hash::class_name("", &all));
    assert_eq!(
        [runtime_url("/"), runtime_live_url("/"), runtime_wasm_url("/"), runtime_inspect_url("/")],
        ["rn", "rn-live", "rn-wasm", "rn-inspect"].map(|part| format!("/{part}.{hash}.js"))
    );
}

/// `runtime_js_kb` (`budgets/web.toml`) counts the runtime,
/// `runtime_live_js_kb` and `runtime_wasm_js_kb` what a page with a live or a
/// WebAssembly subtree loads beside it, `runtime_all_js_kb` all of them (not
/// `rn-inspect.js`, which no page loads until a tool asks), and
/// `route_script_kb` the runtime and the home route's island module, as
/// `examples/web-bench` measures it in a browser: the runtime and the smallest
/// island module must fit under its `max`.
#[test]
fn the_runtime_and_the_least_island_fit_the_route_script_budget() {
    let budgets = include_str!("../../../budgets/web.toml");
    let max = |key: &str| -> f64 {
        let line = budgets.lines().find(|line| line.starts_with(key)).unwrap();
        line.split("max = ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap()
    };
    let module = <least::Least as rustnative_web::ClientLogic>::MODULE.js;
    #[expect(clippy::cast_precision_loss, reason = "kilobytes")]
    let kilobytes = |bytes: usize| bytes as f64 / 1024.0;
    for (key, bytes) in [
        ("runtime_js_kb", RUNTIME_JS.len()),
        ("runtime_live_js_kb", RUNTIME_LIVE_JS.len()),
        ("runtime_wasm_js_kb", RUNTIME_WASM_JS.len()),
        ("runtime_all_js_kb", RUNTIME_JS.len() + RUNTIME_LIVE_JS.len() + RUNTIME_WASM_JS.len()),
        ("route_script_kb", RUNTIME_JS.len() + module.len()),
    ] {
        let (size, max) = (kilobytes(bytes), max(key));
        assert!(size <= max, "{size:.1} KB over {key}'s max of {max} KB");
    }
}
