//! `docs/env-vars.md` lists every environment variable a framework library
//! reads, under the file that reads it (`L3-F44`, indicator `L3.10.10`).
//!
//! The scan is textual: every `env::var`, `env::var_os`, `env::vars`, and
//! `env::vars_os` call (spaces and a turbofish allowed), every
//! `use std::env::{var, …}` import (a call through it has no `env::` to
//! find, so the import counts as a read of a computed name), and every
//! `getenv` and `GetEnvironmentVariable*` call, in a library crate's `src`,
//! outside test modules (a `#[cfg(test)]` or
//! `#[cfg(all(test, …))]` module, inline — wherever it sits — or in its
//! own file). A call with a
//! literal name must have that name in a row for its file; a call with a
//! computed name (a helper's parameter) makes its file need at least one
//! row; and every row's name must still appear, quoted, in each file it
//! lists, so a row cannot outlive the read it describes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Crates that never ship inside an application.
const TOOLING: [&str; 8] = [
    "rustnative",
    "rustnative-build",
    "rustnative-macros",
    "rustnative-server-macros",
    "rustnative-markup",
    "rustnative-webgen",
    "rustnative-web-testing",
    "rustnative-conformance",
];

/// What a release build does with a variable.
const RELEASE: [&str; 4] = ["honoured", "ignored", "test only", "build only"];

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn is_test_cfg(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test")
}

/// The line after the attributes that start at `at`.
fn item_after(lines: &[&str], at: usize) -> Option<usize> {
    (at + 1..lines.len()).find(|&index| !lines[index].trim_start().starts_with("#["))
}

/// The module name `line` declares in its own file (`mod name;`).
fn file_module(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let line =
        line.strip_prefix("pub(crate) ").or_else(|| line.strip_prefix("pub ")).unwrap_or(line);
    line.strip_prefix("mod ")?.strip_suffix(';')
}

/// Every library source file, and its text with test modules left out.
fn sources() -> BTreeMap<String, String> {
    let root = crates();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&root).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !TOOLING.contains(&name.as_str()) {
            rust_files(&entry.path().join("src"), &mut files);
        }
    }
    let mut test_files = BTreeSet::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if !is_test_cfg(line) {
                continue;
            }
            if let Some(module) = item_after(&lines, index).and_then(|at| file_module(lines[at])) {
                let directory = file.parent().unwrap();
                test_files.insert(directory.join(format!("{module}.rs")));
                test_files.insert(directory.join(module).join("mod.rs"));
                // A `foo.rs` with `mod bar;` keeps `bar` in `foo/bar.rs`.
                if let Some(stem) = file.file_stem() {
                    test_files.insert(directory.join(stem).join(format!("{module}.rs")));
                }
            }
        }
    }
    let mut sources = BTreeMap::new();
    for file in files {
        if test_files.contains(&file) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let mut kept = Vec::new();
        let mut index = 0;
        while index < lines.len() {
            let line = lines[index];
            let inline_test_module =
                is_test_cfg(line).then(|| item_after(&lines, index)).flatten().filter(|&at| {
                    let item = lines[at].trim_start();
                    item.starts_with("mod ") && item.ends_with('{')
                });
            if let Some(at) = inline_test_module {
                // Skip the module to its closing brace: a test module may
                // sit inside another module, with library code after it.
                index = closing_line(&lines, at) + 1;
                continue;
            }
            kept.push(line);
            index += 1;
        }
        let relative = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        sources.insert(relative, kept.join("\n"));
    }
    sources
}

/// The line whose `}` closes the block opened on line `start` (by brace
/// count; the end of the file if it never closes).
fn closing_line(lines: &[&str], start: usize) -> usize {
    let mut depth = 0_i64;
    for (index, line) in lines.iter().enumerate().skip(start) {
        for c in line.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return index;
        }
    }
    lines.len()
}

/// The functions that read the environment, after `env::` or alone (the
/// operating system's own).
const ENV_CALLS: [&str; 4] = ["var", "var_os", "vars", "vars_os"];
const OS_CALLS: [&str; 4] =
    ["getenv", "GetEnvironmentVariable", "GetEnvironmentVariableW", "GetEnvironmentVariableA"];

/// The argument text of every environment read in `text` (U37 fix round 1:
/// spaces, a turbofish, `vars_os`, imported functions, and the operating
/// system's calls; U37 fix round 2: `std::env` under another name, and a
/// nested import).
fn reads(original: &str) -> Vec<String> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut found = Vec::new();
    // `env::` and every name `std::env` is imported as.
    let mut modules = vec!["env".to_owned()];
    let spaced = original.split_whitespace().collect::<Vec<_>>().join(" ").replace(" ::", "::");
    let spaced = spaced.replace(":: ", "::");
    for statement in spaced.split(';') {
        let Some(at) = statement.find("use std") else { continue };
        let path = statement.get(at..).unwrap_or_default();
        if let Some((_, alias)) = path.split_once("env as ") {
            modules.push(alias.chars().take_while(|&c| ident(c)).collect());
        }
        // `std::env::var`, `std::env::{var, args}`, `std::{env::var_os}`.
        let imports = path.split("env::").skip(1).any(|after| {
            let list = after
                .strip_prefix('{')
                .map_or(after, |list| list.split('}').next().unwrap_or(list));
            let named = |item: &str| item.split_whitespace().next().unwrap_or_default().to_owned();
            list.split([',', '}']).any(|item| ENV_CALLS.contains(&named(item).as_str()))
        });
        if imports {
            found.push(path.to_owned());
        }
    }
    let text: String = original.split_whitespace().collect::<Vec<_>>().join("");
    let mut at = 0;
    while let Some(start) = text.get(at..).and_then(|rest| rest.find(|c: char| ident(c))) {
        let start = at + start;
        let rest = text.get(start..).unwrap_or_default();
        let name: String = rest.chars().take_while(|&c| ident(c)).collect();
        at = start + name.len();
        let before = text.get(..start).unwrap_or_default();
        let through = |module: &String| {
            before
                .strip_suffix("::")
                .and_then(|path| path.strip_suffix(module.as_str()))
                .is_some_and(|path| !path.ends_with(ident))
        };
        let is_call = (modules.iter().any(through) && ENV_CALLS.contains(&name.as_str()))
            || (OS_CALLS.contains(&name.as_str()) && !before.ends_with("fn"));
        if !is_call {
            continue;
        }
        let mut after = text.get(at..).unwrap_or_default();
        if let Some(generic) = after.strip_prefix("::<") {
            after = generic.split_once('>').map_or("", |(_, after)| after);
        }
        if let Some(arguments) = after.strip_prefix('(') {
            let argument = arguments.split_once(')').map_or(arguments, |(argument, _)| argument);
            found.push(argument.to_owned());
        }
    }
    found
}

// U37 fix round 1 (review L2): the scan sees what the review found it
// missed.
#[test]
fn the_scan_sees_every_form_of_read() {
    let text = r#"
        let a = std::env::var ::<&str>("A");
        let b = env::vars_os();
        use std::env::{var, args};
        let c = unsafe { libc::getenv(name) };
        let d = GetEnvironmentVariableW(w, buffer, 0);
        let e = env :: var_os ( "E" );
        use std::env as host;
        let f = host::var("F");
        use std::{env::var_os, fs};
    "#;
    let found = reads(text);
    assert!(found.contains(&"\"A\"".to_owned()), "{found:?}");
    assert!(found.contains(&"\"E\"".to_owned()), "{found:?}");
    assert!(found.contains(&"\"F\"".to_owned()), "an alias of std::env: {found:?}");
    assert!(found.iter().any(|read| read.starts_with("use std::env::")), "{found:?}");
    assert!(found.iter().any(|read| read.starts_with("use std::{env::var_os")), "{found:?}");
    assert_eq!(found.len(), 8, "{found:?}");
    assert_eq!(reads("let v = myenv::var(\"X\"); use std::env;"), Vec::<String>::new());
    assert_eq!(reads("let v = variable(\"X\"); fn getenv_like() {}"), Vec::<String>::new());
}

struct Row {
    name: String,
    files: Vec<String>,
    release: String,
}

fn rows() -> Vec<Row> {
    let doc = std::fs::read_to_string(crates().join("../docs/env-vars.md"))
        .expect("docs/env-vars.md lists the environment variables the framework reads");
    doc.lines()
        .filter(|line| line.starts_with("| `"))
        .map(|line| {
            let cells: Vec<&str> = line.split(" | ").collect();
            let ticked = |cell: &str| cell.trim_matches(['|', ' ', '`']).to_owned();
            Row {
                name: ticked(cells[0]),
                files: cells[1].split(", ").map(ticked).collect(),
                release: cells[2].to_owned(),
            }
        })
        .collect()
}

/// The part of a row's name a file must quote: all of it, or what comes
/// before a `<placeholder>` or a `*`.
fn quoted_part(name: &str) -> &str {
    name.split(['<', '*']).next().unwrap_or(name)
}

// L3-F44
#[test]
fn every_environment_read_is_in_the_inventory() {
    let sources = sources();
    let rows = rows();
    let mut missing = Vec::new();
    for (file, text) in &sources {
        let listed: Vec<&Row> =
            rows.iter().filter(|row| row.files.iter().any(|listed| listed == file)).collect();
        for argument in reads(text) {
            match argument.strip_prefix('"').and_then(|name| name.strip_suffix('"')) {
                Some(name) if !listed.iter().any(|row| row.name == name) => {
                    missing.push(format!("{file}: `{name}` is read but not listed for this file"));
                }
                None if listed.is_empty() => {
                    missing.push(format!("{file}: reads `{argument}`, and no row lists the file"));
                }
                Some(_) | None => {}
            }
        }
    }
    assert!(missing.is_empty(), "docs/env-vars.md is missing:\n{}", missing.join("\n"));
}

// L3-F44
#[test]
fn every_inventory_row_names_a_read_that_still_exists() {
    let sources = sources();
    let mut stale = Vec::new();
    for row in rows() {
        if !RELEASE.iter().any(|kind| row.release.starts_with(kind)) {
            stale.push(format!(
                "`{}`: release column `{}` is not one of {RELEASE:?}",
                row.name, row.release
            ));
        }
        for file in &row.files {
            let Some(text) = sources.get(file) else {
                stale.push(format!(
                    "`{}`: {file} is not a library source file outside tests",
                    row.name
                ));
                continue;
            };
            let quoted = format!("\"{}", quoted_part(&row.name));
            if !quoted_part(&row.name).is_empty() && !text.contains(&quoted) {
                stale.push(format!("`{}`: {file} does not mention it", row.name));
            }
            if reads(text).is_empty() {
                stale.push(format!("`{}`: {file} reads no environment variable", row.name));
            }
        }
    }
    assert!(stale.is_empty(), "docs/env-vars.md has stale rows:\n{}", stale.join("\n"));
}

// L3-F44
#[test]
fn the_core_reads_the_environment_in_one_place() {
    let readers: Vec<String> = sources()
        .into_iter()
        .filter(|(file, text)| file.starts_with("rustnative-core/") && !reads(text).is_empty())
        .map(|(file, _)| file)
        .collect();
    assert_eq!(readers, ["rustnative-core/src/env.rs"], "the release rule lives in env.rs");
}
