//! Section 2's invariants as tests (`PLAN.md` Milestone 65, C129; plan
//! Task 1.11). Each failure names the principle it breaks.
//!
//! Every check is a function over a repository root (and `cargo metadata`'s
//! output), run on this repository and on the canary in
//! `tests/architecture-canary/` — a repository in miniature that breaks
//! each rule once — which every check must reject (gap E12: an instrument
//! whose path or pattern stopped matching would otherwise pass forever).

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
#![allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const BACKENDS: [&str; 5] = [
    "rustnative-windows",
    "rustnative-linux",
    "rustnative-android",
    "rustnative-tui",
    "rustnative-web",
];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn canary() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/architecture-canary")
}

fn metadata() -> Value {
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(repository())
        .output()
        .expect("cargo metadata runs");
    assert!(out.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("cargo metadata prints JSON")
}

fn canary_metadata() -> Value {
    serde_json::from_slice(&std::fs::read(canary().join("metadata.json")).unwrap()).unwrap()
}

/// A package's normal (not dev or build) dependencies: name and target.
fn deps_of(meta: &Value, krate: &str) -> Vec<(String, Option<String>)> {
    let package = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == krate)
        .unwrap_or_else(|| panic!("{krate} is a workspace package"));
    package["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|dependency| dependency["kind"].is_null())
        .map(|dependency| {
            (
                dependency["name"].as_str().unwrap().to_owned(),
                dependency["target"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// Every `.rs` file under `dir`, sorted.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            std::fs::read_dir(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether a line opens a file's unit tests: a column-0 `#[cfg(test)]`, or
/// a `cfg` that requires `test` (`#[cfg(all(test, feature = "x"))]`).
fn opens_unit_tests(line: &str) -> bool {
    line.starts_with("#[cfg(")
        && !line.contains("not(test")
        && line.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|word| word == "test")
}

/// A file's code lines with their numbers: comments are skipped, and so is
/// everything from its unit tests on (they may be platform-specific where
/// the code is not).
fn code_lines(path: &Path) -> Vec<(usize, String)> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .enumerate()
        .take_while(|(_, line)| !opens_unit_tests(line))
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .map(|(number, line)| (number + 1, line.to_owned()))
        .collect()
}

/// The top-level module a file under `src` belongs to (`lib` for `lib.rs`).
fn top_module(src: &Path, file: &Path) -> String {
    let first = file.strip_prefix(src).unwrap().components().next().unwrap();
    first.as_os_str().to_string_lossy().trim_end_matches(".rs").to_owned()
}

fn located(root: &Path, file: &Path, line: usize) -> String {
    format!("{}:{line}", file.strip_prefix(root).unwrap_or(file).display()).replace('\\', "/")
}

/// Whether `line` names `binding::` as a path root: not `x::binding::`
/// (`std::os::windows::`, `crate::gtk::`) and not part of a longer name.
fn names_root(line: &str, binding: &str) -> bool {
    let needle = format!("{binding}::");
    line.match_indices(&needle).any(|(at, _)| {
        // `at` is a match's start, so a character boundary: `get` is `Some`.
        line.get(..at)
            .unwrap_or_default()
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == ':'))
    })
}

// ---- 2.4: the core depends on no backend and no OS binding ----------------

const CORE_FORBIDDEN: [&str; 10] = [
    "windows-sys",
    "windows",
    "gtk4",
    "jni",
    "ndk",
    "rustnative-windows",
    "rustnative-linux",
    "rustnative-android",
    "rustnative-tui",
    "rustnative-web",
];

fn core_dependency_violations(meta: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    for (name, target) in deps_of(meta, "rustnative-core") {
        if CORE_FORBIDDEN.contains(&name.as_str()) {
            bad.push(format!("2.4: rustnative-core must not depend on {name}"));
        }
        // `secret`'s owner check and `O_NOFOLLOW` (OWED, Task 1.11): Unix
        // only, and only there.
        if name == "libc" && target.as_deref() != Some("cfg(unix)") {
            bad.push(format!("2.4: rustnative-core depends on libc beyond Unix ({target:?})"));
        }
    }
    bad
}

fn backend_dependency_violations(meta: &Value, backends: &[&str]) -> Vec<String> {
    let mut bad = Vec::new();
    for backend in backends {
        let deps = deps_of(meta, backend);
        for other in backends.iter().filter(|other| *other != backend) {
            if deps.iter().any(|(name, _)| name == other) {
                bad.push(format!(
                    "{backend} must not depend on {other}; shared code belongs in a platform group"
                ));
            }
        }
    }
    bad
}

#[test]
fn principle_2_4_the_core_depends_on_no_backend_and_no_os_binding() {
    let bad = core_dependency_violations(&metadata());
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn no_backend_depends_on_another_backend() {
    let bad = backend_dependency_violations(&metadata(), &BACKENDS);
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- 2.4 in the source: no platform conditionals in the core -------------

/// The core's files that may branch on the host: the filesystem's
/// permission and replace semantics, through `std` (OWED, Task 1.11: one
/// module should own them; `crash` repeats `secret`'s private files).
const CORE_OS_FILES: [&str; 3] = ["fs.rs", "secret.rs", "crash.rs"];
const PLATFORM_CFGS: [&str; 4] = ["target_os", "target_family", "windows", "unix"];

/// Whether an attribute or macro (joined onto one line) is a `cfg`,
/// `cfg!`, or `cfg_attr` on the host. A `cfg_attr` that only sets a lint
/// level (`allow`, `expect`) is not code: it quiets a toolchain's misfire.
fn is_platform_cfg(text: &str) -> bool {
    text.match_indices("cfg").any(|(at, _)| {
        let rest = text.get(at + 3..).unwrap_or_default();
        let Some((open, rest)) = ["(", "!(", "_attr("]
            .iter()
            .find_map(|open| rest.strip_prefix(open).map(|rest| (*open, rest)))
        else {
            return false;
        };
        let lint_level = open == "_attr(" && (rest.contains("allow(") || rest.contains("expect("));
        !lint_level
            && rest
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| PLATFORM_CFGS.contains(&word))
    })
}

fn core_cfg_violations(root: &Path) -> (usize, Vec<String>) {
    let src = root.join("crates/rustnative-core/src");
    let files = rust_files(&src);
    let mut bad = Vec::new();
    for file in &files {
        let relative = file.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if CORE_OS_FILES.contains(&relative.as_str()) {
            continue;
        }
        let lines = code_lines(file);
        for (index, (number, line)) in lines.iter().enumerate() {
            if !line.contains("cfg") {
                continue;
            }
            // An attribute may span lines: join until its brackets close.
            let mut text = line.trim().to_owned();
            for (_, next) in &lines[index + 1..] {
                if text.matches('(').count() <= text.matches(')').count() {
                    break;
                }
                text.push(' ');
                text.push_str(next.trim());
            }
            if is_platform_cfg(&text) {
                bad.push(format!(
                    "2.4: the core branches on the host at {}: {text}",
                    located(root, file, *number)
                ));
            }
        }
    }
    (files.len(), bad)
}

#[test]
fn the_core_source_has_no_platform_conditionals() {
    let (scanned, bad) = core_cfg_violations(&repository());
    assert!(scanned > 100, "only {scanned} files found: the walk is looking in the wrong place");
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- The core's module map is its layering --------------------------------

/// The module map in `lib.rs`'s docs, top to bottom: each row's modules
/// (`[`a`]/[`b`]` share a rank).
fn module_map(lib: &str) -> Vec<Vec<String>> {
    let table = lib.split("//! # Module map").nth(1).expect("lib.rs has a module map");
    table
        .lines()
        .skip_while(|line| !line.starts_with("//! |---"))
        .skip(1)
        .take_while(|line| line.starts_with("//! |"))
        .map(|row| {
            let first = row.trim_start_matches("//! |").split('|').next().unwrap();
            first
                .split('`')
                .skip(1)
                .step_by(2)
                .map(|name| name.trim_start_matches("mod@").to_owned())
                .collect()
        })
        .collect()
}

/// What `lib.rs` re-exports at the root, by name: `pub use <module>::…;`
/// maps each name it brings in to `<module>`, so `crate::Node` counts as a
/// reference to `node`.
fn root_exports(lib: &str, modules: &[String]) -> HashMap<String, String> {
    let mut exports = HashMap::new();
    for statement in lib.split("\npub use ").skip(1) {
        let statement = statement.split(';').next().unwrap();
        let Some((module, rest)) = statement.split_once("::") else { continue };
        if !modules.iter().any(|known| known == module) {
            continue;
        }
        for item in rest.split(['{', '}', ',']) {
            let name = item.rsplit(" as ").next().unwrap().rsplit("::").next().unwrap().trim();
            if !name.is_empty() && name != "self" {
                exports.insert(name.to_owned(), module.to_owned());
            }
        }
    }
    exports
}

/// The leading names after a `crate::`: one, or each item of a `{…}` group.
fn referenced_names(after: &str) -> Vec<String> {
    let name = |text: &str| -> String {
        text.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
    };
    match after.strip_prefix('{') {
        Some(group) => group.split('}').next().unwrap().split(',').map(name).collect(),
        None => vec![name(after)],
    }
}

fn layering_violations(root: &Path) -> Vec<String> {
    let src = root.join("crates/rustnative-core/src");
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let map = module_map(&lib);
    let rank = |module: &str| map.iter().position(|row| row.iter().any(|name| name == module));
    let mut bad = Vec::new();
    let mut modules = Vec::new();
    for entry in std::fs::read_dir(&src).unwrap() {
        let module = top_module(&src, &entry.unwrap().path());
        if module != "lib" && rank(&module).is_none() {
            bad.push(format!("the module map does not list `{module}`"));
        }
        modules.push(module);
    }
    let exports = root_exports(&lib, &modules);
    for file in rust_files(&src) {
        let module = top_module(&src, &file);
        let Some(own) = rank(&module) else { continue };
        for (number, line) in code_lines(&file) {
            for (at, _) in line.match_indices("crate::") {
                for name in referenced_names(line.get(at + 7..).unwrap_or_default()) {
                    let target =
                        if modules.contains(&name) { Some(&name) } else { exports.get(&name) };
                    let Some(target) = target else { continue };
                    if rank(target).is_some_and(|other| other > own) {
                        bad.push(format!(
                            "`{module}` refers to `{target}`, below it in the module map, at {}",
                            located(root, &file, number)
                        ));
                    }
                }
            }
        }
    }
    bad.sort();
    bad.dedup();
    bad
}

/// Ignored until the cycles recorded in OWED.md (Task 1.11) are broken;
/// the nightly workflow runs it with `--ignored`.
#[test]
#[ignore = "the core's module cycles are owed (OWED.md, Task 1.11); nightly runs it"]
fn the_core_modules_refer_only_up_the_module_map() {
    let bad = layering_violations(&repository());
    assert!(bad.is_empty(), "{} layering violations:\n{}", bad.len(), bad.join("\n"));
}

// ---- Backend ownership modules --------------------------------------------

/// Per backend: its host binding crates, and the top-level modules allowed
/// to name them. Seeded with today's modules (Task 1.11 step 4); narrowing
/// them to one ownership module each is wave-6 work (U42–U45).
const OWNERS: [(&str, &[&str], &[&str]); 4] = [
    (
        "rustnative-windows",
        &["windows_sys", "windows", "windows_core", "windows_numerics"],
        &[
            "crash", "error", "ffi", "isolated", "mappers", "native", "platform", "services",
            "surface",
        ],
    ),
    (
        "rustnative-linux",
        &["gtk", "gdk4_x11", "gdk4_wayland", "gio", "glib", "libc"],
        &[
            "capability_tests",
            "desktop",
            "gtk",
            "lib",
            "mappers",
            "platform",
            "services",
            "toolkit",
        ],
    ),
    ("rustnative-android", &["jni", "libc"], &["jni_host", "lib", "looper"]),
    ("rustnative-tui", &["libc", "windows_sys"], &["services", "term"]),
];

fn ownership_violations(root: &Path, owners: &[(&str, &[&str], &[&str])]) -> Vec<String> {
    let mut bad = Vec::new();
    for (backend, bindings, allowed) in owners {
        let src = root.join("crates").join(backend).join("src");
        for file in rust_files(&src) {
            let module = top_module(&src, &file);
            if allowed.contains(&module.as_str()) {
                continue;
            }
            for (number, line) in code_lines(&file) {
                if let Some(binding) = bindings.iter().find(|binding| names_root(&line, binding)) {
                    bad.push(format!(
                        "{backend}: `{module}` names {binding}, which only {allowed:?} may, at {}",
                        located(root, &file, number)
                    ));
                }
            }
        }
    }
    bad
}

#[test]
fn only_a_backends_ownership_modules_name_its_host_binding() {
    let bad = ownership_violations(&repository(), &OWNERS);
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- Examples name no backend ---------------------------------------------

/// Examples that exist to show or measure one backend.
const BACKEND_EXAMPLES: [&str; 3] = ["gdi-font-diagnostic", "android-device-tests", "bench-app"];
const BACKEND_PATHS: [&str; 3] =
    ["rustnative_windows::", "rustnative_linux::", "rustnative_android::"];
/// The Android entry point has no host-neutral spelling yet (OWED, Task
/// 1.11: `rustnative-host` should re-export it).
const ANDROID_ENTRY: &str = "rustnative_android::export_main!";

fn example_violations(root: &Path) -> (usize, Vec<String>) {
    let mut bad = Vec::new();
    let mut scanned = 0;
    for entry in std::fs::read_dir(root.join("examples")).unwrap() {
        let example = entry.unwrap().path();
        let name = example.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("adoption-") || BACKEND_EXAMPLES.contains(&name.as_str()) {
            continue;
        }
        let src = example.join("src");
        if !src.is_dir() {
            continue;
        }
        for file in rust_files(&src) {
            scanned += 1;
            for (number, line) in code_lines(&file) {
                let line = line.replace(ANDROID_ENTRY, "");
                if BACKEND_PATHS.iter().any(|path| line.contains(path)) {
                    bad.push(format!(
                        "example `{name}` names a backend at {}: an application names none (2.4); \
                         use rustnative-host",
                        located(root, &file, number)
                    ));
                }
            }
        }
    }
    (scanned, bad)
}

#[test]
fn examples_name_no_backend() {
    let (scanned, bad) = example_violations(&repository());
    assert!(
        scanned > 20,
        "only {scanned} example files found: the walk is looking in the wrong place"
    );
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- E12: every check rejects the canary ----------------------------------

#[test]
fn every_check_rejects_the_canary() {
    let root = canary();
    let meta = canary_metadata();
    let expect = |check: &str, found: &[String], want: &[&str]| {
        for want in want {
            assert!(
                found.iter().any(|line| line.contains(want)),
                "{check} missed `{want}` in the canary; it found {found:#?}"
            );
        }
        assert_eq!(found.len(), want.len(), "{check} found more than the canary holds: {found:#?}");
    };
    expect(
        "the core's dependencies",
        &core_dependency_violations(&meta),
        &["must not depend on windows-sys", "libc beyond Unix"],
    );
    expect(
        "backend dependencies",
        &backend_dependency_violations(&meta, &["rustnative-windows", "rustnative-linux"]),
        &["rustnative-windows must not depend on rustnative-linux"],
    );
    expect(
        "the core's source",
        &core_cfg_violations(&root).1,
        &[
            "low.rs:3: #[cfg(windows)]",
            "low.rs:5: if cfg!(target_os = \"linux\")",
            "low.rs:9: #[cfg( all(unix, feature = \"x\") )]",
        ],
    );
    expect(
        "the module map",
        &layering_violations(&root),
        &[
            "the module map does not list `unlisted`",
            "`low` refers to `high`, below it in the module map, at crates/rustnative-core/src/low.rs:2",
            "`low` refers to `high`, below it in the module map, at crates/rustnative-core/src/low.rs:7",
            "`low` refers to `fs`, below it in the module map, at crates/rustnative-core/src/low.rs:8",
            "`low` refers to `high`, below it in the module map, at crates/rustnative-core/src/low.rs:8",
        ],
    );
    expect(
        "ownership modules",
        &ownership_violations(&root, &[("rustnative-windows", &["windows_sys"], &["native"])]),
        &["`stray` names windows_sys"],
    );
    expect("examples", &example_violations(&root).1, &["example `demo` names a backend"]);
}
