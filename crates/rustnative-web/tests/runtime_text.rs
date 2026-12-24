//! The runtime as shipped: `build.rs` drops whole-line comments, blank lines
//! and indentation from `src/runtime/*.js`. These tests check that the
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

use rustnative_web::runtime::{RUNTIME_JS, SW_JS};

const RN_SOURCE: &str = include_str!("../src/runtime/rn.js");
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
fn only_whole_lines_and_indentation_are_dropped() {
    for (source, shipped) in [(RN_SOURCE, RUNTIME_JS), (SW_SOURCE, SW_JS)] {
        assert!(shipped.len() < source.len());
        // Every shipped line is a source line, in order, at most unindented.
        let mut lines = source.lines();
        for line in shipped.lines() {
            assert!(
                lines.any(|original| original == line || original.trim_start() == line),
                "not a source line, or out of order: {line}"
            );
        }
    }
    // The one template literal that spans lines keeps its blank line.
    assert!(RUNTIME_JS.contains("`The build failed:\n\n${event.data}`;"));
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
const [a, b] = await Promise.all([import("./source.mjs"), import("./shipped.mjs")]);
const shape = (m) => Object.keys(m).sort().map((k) => `${k}:${typeof m[k]}:${m[k]?.length}`).join("\n");
process.stdout.write(shape(a) === shape(b) ? "same" : `source:\n${shape(a)}\nshipped:\n${shape(b)}`);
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
    assert_eq!(stdout, "same");
}

/// `route_script_kb` (`budgets/web.toml`) counts the runtime and the home
/// route's island module, as `examples/web-bench` measures it in a browser:
/// the runtime and the smallest island module must fit under its `max`.
#[test]
fn the_runtime_and_the_least_island_fit_the_route_script_budget() {
    let budgets = include_str!("../../../budgets/web.toml");
    let line = budgets.lines().find(|line| line.starts_with("route_script_kb")).unwrap();
    let max: f64 = line.split("max = ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
    let module = <least::Least as rustnative_web::ClientLogic>::MODULE.js;
    #[expect(clippy::cast_precision_loss, reason = "kilobytes")]
    let kilobytes = (RUNTIME_JS.len() + module.len()) as f64 / 1024.0;
    assert!(kilobytes <= max, "{kilobytes:.1} KB over route_script_kb's max of {max} KB");
}
