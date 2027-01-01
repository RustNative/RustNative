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
//!
//! A computed name is somewhere a literal: an argument of the helper, an
//! entry of a list, a key looked up in the variables another file collected
//! ([`names`]). So every literal of a library that has a variable's shape,
//! or is the name of a row, must be in a row for its file too, whether or
//! not a read is in sight. One that names something else is in
//! [`OTHER_NAMES`]. What this does not see is a new name of one word
//! (`EDITOR`) that is looked up by a computed name.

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

/// `text` with its comments, and the contents of its string (raw ones
/// too) and character literals, blanked: a `use` in prose or in test data
/// is not one.
fn code_only(text: &str) -> String {
    code_and_strings(text).0
}

/// [`code_only`], and what the string literals held, but for the names given
/// to `env!` and `option_env!`, which are read as the crate is built.
fn code_and_strings(text: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut strings = Vec::new();
    let mut keep = |out: &str, string: Option<&[char]>| {
        if !out.trim_end().ends_with("env!(") {
            strings.extend(string.map(|string| string.iter().collect::<String>()));
        }
    };
    let mut at = 0;
    while let Some(&c) = chars.get(at) {
        let next = chars.get(at + 1).copied();
        if c == '/' && next == Some('/') {
            while chars.get(at).is_some_and(|&c| c != '\n') {
                at += 1;
            }
        } else if c == '/' && next == Some('*') {
            at += 2;
            while at < chars.len() && !(chars[at - 1] == '*' && chars[at] == '/') {
                at += 1;
            }
            at += 1;
            out.push(' ');
        } else if c == 'r'
            && matches!(next, Some('"' | '#'))
            && !at
                .checked_sub(1)
                .and_then(|before| chars.get(before))
                .is_some_and(|&c| (c.is_ascii_alphanumeric() || c == '_') && c != 'b')
        {
            // A raw string, `r"..."` or `r#"..."#` (or `br..`).
            let hashes = chars[at + 1..].iter().take_while(|&&c| c == '#').count();
            let open = at + 1 + hashes;
            if chars.get(open) == Some(&'"') {
                let close = (open + 1..chars.len()).find(|&end| {
                    chars[end] == '"' && (1..=hashes).all(|n| chars.get(end + n) == Some(&'#'))
                });
                keep(&out, chars.get(open + 1..close.unwrap_or(chars.len())));
                at = close.map_or(chars.len(), |end| end + 1 + hashes);
                out.push_str("\"\"");
            } else {
                out.push(c);
                at += 1;
            }
        } else if c == '"' {
            at += 1;
            let start = at;
            while let Some(&c) = chars.get(at) {
                at += if c == '\\' { 2 } else { 1 };
                if c == '"' {
                    break;
                }
            }
            keep(&out, chars.get(start..at.saturating_sub(1)));
            out.push_str("\"\"");
        } else if c == '\'' && (next == Some('\\') || chars.get(at + 2) == Some(&'\'')) {
            // A character literal (`'"'`, `'\n'`), not a lifetime.
            at += 2;
            while chars.get(at).is_some_and(|&c| c != '\'') {
                at += 1;
            }
            at += 1;
            out.push_str("' '");
        } else {
            out.push(c);
            at += 1;
        }
    }
    (out, strings)
}

/// The literals in `text` that have the shape of a variable's name, or are
/// one of `known`: capitals and digits with an underscore between them.
fn names(text: &str, known: &BTreeSet<&str>) -> BTreeSet<String> {
    let shaped = |name: &str| {
        name.starts_with(|c: char| c.is_ascii_uppercase())
            && name.contains('_')
            && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    let strings = code_and_strings(text).1;
    strings.into_iter().filter(|name| shaped(name) || known.contains(name.as_str())).collect()
}

/// Literals with the shape of a variable's name that are something else:
/// the file, and what the name is or starts with.
const OTHER_NAMES: [(&str, &str); 21] = [
    // The names of keys, as a shell takes them.
    ("rustnative-android/src/device_tests/input.rs", "DPAD_"),
    // Android's permissions.
    ("rustnative-android/src/device_tests/services.rs", "BLUETOOTH_CONNECT"),
    ("rustnative-android/src/device_tests/services.rs", "READ_MEDIA_"),
    // What Android says of a window that is not shown.
    ("rustnative-android/src/on_screen.rs", "NOT_VISIBLE"),
    // The error codes of a foreign interface.
    ("rustnative-interop/src/generate.rs", "INVALID_ARGUMENT"),
    ("rustnative-interop/src/generate.rs", "INVALID_HANDLE"),
    ("rustnative-interop/src/generate.rs", "TIMED_OUT"),
    ("rustnative-interop/src/generate.rs", "WRONG_THREAD"),
    ("rustnative-interop/src/idl.rs", "INVALID_ARGUMENT"),
    ("rustnative-interop/src/idl.rs", "INVALID_HANDLE"),
    ("rustnative-interop/src/idl.rs", "TIMED_OUT"),
    ("rustnative-interop/src/idl.rs", "WRONG_THREAD"),
    // The environment it makes up for the terminal under test.
    ("rustnative-tui/src/harness.rs", "COLORTERM"),
    ("rustnative-tui/src/harness.rs", "TERM"),
    // Names of messages and windows, for diagnostics.
    ("rustnative-windows/src/native/message_loop.rs", "WM_"),
    ("rustnative-windows/src/native/rendering/controls.rs", "CONTAINER_"),
    ("rustnative-windows/src/native/rendering/native_controls.rs", "DTM_"),
    ("rustnative-windows/src/native/rendering/native_controls.rs", "EM_"),
    ("rustnative-windows/src/native/rendering/tabs.rs", "TCM_INSERTITEMW"),
    // Set for the program the updater starts, not read.
    ("rustnative-windows/src/update.rs", "RUSTNATIVE_UPDATE_ROOT"),
    ("rustnative-windows/src/update.rs", "RUSTNATIVE_VERSION"),
];

/// Every `use` declaration in `code` ([`code_only`]): its tree, its words
/// separated by single spaces, and whether it is `pub`.
fn use_declarations(code: &str) -> Vec<(String, bool)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut found = Vec::new();
    for (at, _) in code.match_indices("use") {
        let before = code.get(..at).unwrap_or_default();
        let after = code.get(at + 3..).unwrap_or_default();
        if before.ends_with(word)
            || !after.starts_with(|c: char| c.is_whitespace() || c == ':' || c == '{')
        {
            continue;
        }
        // What stands before `use`: a statement boundary, `pub`, or
        // `pub(..)`.
        let mut start = before.trim_end();
        let mut public = false;
        if let Some(scope) = start
            .strip_suffix(')')
            .and_then(|rest| rest.rfind('(').and_then(|open| rest.get(..open)))
            && scope.trim_end().ends_with("pub")
        {
            start = scope.trim_end();
        }
        if let Some(rest) = start.strip_suffix("pub").filter(|rest| !rest.ends_with(word)) {
            public = true;
            start = rest.trim_end();
        }
        if !(start.is_empty() || start.ends_with([';', '{', '}', ']'])) {
            continue;
        }
        let tree = after.split(';').next().unwrap_or_default();
        found.push((tree.split_whitespace().collect::<Vec<_>>().join(" "), public));
    }
    found
}

/// One leaf of a `use` tree: its path, the name it is brought in under,
/// and whether it is a glob.
struct Leaf {
    path: Vec<String>,
    renamed: bool,
    glob: bool,
}

/// Reads one `use` tree from `tokens` at `at` under `prefix` into `out`.
fn use_tree(
    tokens: &[String],
    at: &mut usize,
    prefix: &[String],
    out: &mut Vec<Leaf>,
) -> Option<()> {
    let mut path = prefix.to_vec();
    loop {
        match tokens.get(*at)?.as_str() {
            "{" => {
                *at += 1;
                loop {
                    if tokens.get(*at)? == "}" {
                        *at += 1;
                        return Some(());
                    }
                    use_tree(tokens, at, &path, out)?;
                    match tokens.get(*at)?.as_str() {
                        "," => *at += 1,
                        "}" => {}
                        _ => return None,
                    }
                }
            }
            "*" => {
                *at += 1;
                out.push(Leaf { path, renamed: false, glob: true });
                return Some(());
            }
            "::" | "," | "}" | "as" => return None,
            word => {
                path.push(word.to_owned());
                *at += 1;
                match tokens.get(*at).map(String::as_str) {
                    Some("::") => *at += 1,
                    Some("as") => {
                        *at += 2;
                        out.push(Leaf { path, renamed: true, glob: false });
                        return Some(());
                    }
                    _ => {
                        out.push(Leaf { path, renamed: false, glob: false });
                        return Some(());
                    }
                }
            }
        }
    }
}

/// The leaves of the `use` tree `tree` (no leading `::`), or `None` for one
/// this parser does not know (a macro's `$`, anything but paths, groups,
/// globs and renames).
fn leaves(tree: &str) -> Option<Vec<Leaf>> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = tree.chars().collect();
    let mut at = 0;
    while let Some(&c) = chars.get(at) {
        if c.is_whitespace() {
            at += 1;
        } else if c == ':' && chars.get(at + 1) == Some(&':') {
            tokens.push("::".to_owned());
            at += 2;
        } else if "{},*".contains(c) {
            tokens.push(c.to_string());
            at += 1;
        } else if c.is_ascii_alphanumeric() || c == '_' {
            let word: String = chars[at..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect();
            at += word.len();
            tokens.push(word);
        } else {
            return None;
        }
    }
    let (mut out, mut at) = (Vec::new(), 0);
    use_tree(&tokens, &mut at, &[], &mut out)?;
    (at == tokens.len()).then_some(out)
}

/// Whether the `use` declaration `tree` imports a function that reads the
/// environment, or reaches `std::env` in a form this scan does not fully
/// follow, which then counts as a read and must be listed (U37 fix round
/// 3: fail closed). Followed: `use std::env;` (calls then read `env::`)
/// and `use std::env::name;` or `use std::env::{name, ..};` with plain
/// names. Everything else that reaches `std::env` counts: a glob, `self`,
/// a rename, a leading `::`, a group nested or not right after
/// `std::env::`, `pub use`, a renamed or globbed `std`, and a tree this
/// parser cannot read that mentions `std` or `env` (a macro's body).
fn use_reads(tree: &str, public: bool) -> bool {
    let absolute = tree.starts_with("::");
    let Some(leaves) = leaves(tree.trim_start_matches("::")) else {
        return tree.contains("std") || tree.contains("env");
    };
    let reaches = |leaf: &Leaf| {
        let path: Vec<&str> =
            leaf.path.iter().map(String::as_str).filter(|segment| *segment != "self").collect();
        path.starts_with(&["std", "env"]) || (path == ["std"] && (leaf.renamed || leaf.glob))
    };
    if !leaves.iter().any(reaches) {
        return false;
    }
    let compact: String = tree.split_whitespace().collect();
    let plain_group = compact
        .strip_prefix("std::env::{")
        .is_some_and(|rest| !rest.contains('{') && !rest.contains("self"));
    let followed = !public
        && !absolute
        && (compact == "std::env"
            || plain_group
            || (compact.starts_with("std::env::") && !compact.contains('{')))
        && leaves
            .iter()
            .all(|leaf| !leaf.renamed && !leaf.glob && !leaf.path.iter().any(|s| s == "self"));
    !followed
        || leaves
            .iter()
            .any(|leaf| leaf.path.len() == 3 && ENV_CALLS.contains(&leaf.path[2].as_str()))
}

/// The argument text of every environment read in `text`, and the text of
/// every `use` declaration that imports one or reaches `std::env` in a form
/// not followed ([`use_reads`]). U37 fix rounds 1–3: spaces, a turbofish,
/// `vars_os`, imports, and the operating system's calls.
fn reads(original: &str) -> Vec<String> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut found: Vec<String> = use_declarations(&code_only(original))
        .into_iter()
        .filter(|(tree, public)| use_reads(tree, *public))
        .map(|(tree, public)| format!("{}use {tree}", if public { "pub " } else { "" }))
        .collect();
    let text: String = original.split_whitespace().collect::<Vec<_>>().join("");
    let mut at = 0;
    while let Some(start) = text.get(at..).and_then(|rest| rest.find(|c: char| ident(c))) {
        let start = at + start;
        let rest = text.get(start..).unwrap_or_default();
        let name: String = rest.chars().take_while(|&c| ident(c)).collect();
        at = start + name.len();
        let before = text.get(..start).unwrap_or_default();
        let through_env = before.strip_suffix("env::").is_some_and(|path| !path.ends_with(ident));
        let is_call = (through_env && ENV_CALLS.contains(&name.as_str()))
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

// U37 fix rounds 1–3 (review L2, re-review N4): the scan sees every form
// of read the reviews found, and fails closed on an import of `std::env`
// it does not follow.
#[test]
fn the_scan_sees_every_form_of_read() {
    let text = r#"
        let a = std::env::var ::<&str>("A");
        let b = env::vars_os();
        let c = unsafe { libc::getenv(name) };
        let d = GetEnvironmentVariableW(w, buffer, 0);
        let e = env :: var_os ( "E" );
        use std::env::{var, args};
    "#;
    let found = reads(text);
    for read in ["\"A\"", "", "name", "w,buffer,0", "\"E\"", "use std::env::{var, args}"] {
        assert!(found.contains(&read.to_owned()), "{read}: {found:?}");
    }
    assert_eq!(found.len(), 6, "{found:?}");
    // Each import of `std::env` the scan does not follow is a read.
    for form in [
        "use std::env as host;",
        "use std::{env::var_os, fs};",
        "use std::env::*;",
        "use std::env::{self};",
        "use std::env::{self as e};",
        "use ::std::env as e;",
        "use ::std::env::var;",
        "pub use std::env;",
        "pub(crate) use std::env::args;",
        "use std::{env::{var as v}};",
        "use std::env::{var as v};",
        "use std as s;",
        "use std::*;",
        "use std::{self as s};",
        "macro_rules! m { ($p:path) => { use $p::env::var; } }",
        "fn f() { use std::env::var_os; }",
    ] {
        assert_eq!(reads(form).len(), 1, "{form}: {:?}", reads(form));
    }
    // Imports the scan follows, and text that only looks like one.
    for form in [
        "use std::env;",
        "use std::env::args;",
        "use std::env::{args, consts};",
        "use std::fs::{self, File};",
        "use core::fmt;",
        "let v = myenv::var(\"X\");",
        "let v = variable(\"X\"); fn getenv_like() {}",
        "// use std::env::*;",
        "let s = \"use std::env::*;\";",
        "let s = r#\"a \"quoted\" use std::env::*; b\"#;",
        "let c = '\"'; let s = \"x\"; // because: use std as s;",
        "fn reuse() {} let abuse = 1;",
    ] {
        assert_eq!(reads(form), Vec::<String>::new(), "{form}");
    }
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

impl Row {
    /// Whether this is the row of variable `name`: its own, or one for every
    /// name that starts as it does (`HTTP_*`).
    fn is_for(&self, name: &str) -> bool {
        let start = quoted_part(&self.name);
        self.name == name || (start != self.name && !start.is_empty() && name.starts_with(start))
    }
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

// L3-F44: `NO_MOTION`, looked up in what another file collected, and
// `RUSTNATIVE_LIMIT_MEMORY_BYTES`, read through a helper, were in no row.
#[test]
fn every_name_a_library_looks_up_is_in_the_inventory() {
    let rows = rows();
    let known = rows.iter().map(|row| row.name.as_str()).collect();
    let mut missing = Vec::new();
    let mut others = BTreeSet::new();
    for (file, text) in &sources() {
        // The core asks for a variable by name, and reads it in one place.
        let core = file.starts_with("rustnative-core/");
        let reader = if core { "rustnative-core/src/env.rs" } else { file };
        for name in names(text, &known) {
            let other =
                OTHER_NAMES.iter().find(|(at, start)| at == file && name.starts_with(start));
            if let Some(other) = other {
                others.insert(*other);
            } else if !rows
                .iter()
                .any(|row| row.is_for(&name) && row.files.iter().any(|listed| listed == reader))
            {
                missing.push(format!("{file}: `{name}` is named but not listed for {reader}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "docs/env-vars.md is missing (or OTHER_NAMES, if it is no variable):\n{}",
        missing.join("\n")
    );
    assert_eq!(others.len(), OTHER_NAMES.len(), "OTHER_NAMES lists more than {others:?}");
}

#[test]
fn a_computed_name_is_seen_wherever_it_is_written() {
    let text = r##"
        // "IN_A_COMMENT"
        let limit = number("LIMIT_BYTES");
        let locale = ["LC_ALL", r#"LC_RAW"#, "LANG"].iter().find_map(get);
        let odd = ("Not_ONE", "NOT-ONE", "ONEWORD", "an ERROR_CODE", "_NOR", "1_NOR", "\"");
        let built = (env!("OUT_DIR"), option_env!( "CI_JOB" ), concat!("PART_", "x"));
    "##;
    let found = names(text, &BTreeSet::from(["LANG"]));
    assert_eq!(
        found.iter().collect::<Vec<_>>(),
        ["LANG", "LC_ALL", "LC_RAW", "LIMIT_BYTES", "PART_"]
    );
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
