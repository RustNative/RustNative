//! Every library crate the workspace publishes documents its whole public
//! API: each `crates/*/src/lib.rs` carries `#![deny(missing_docs)]` (or
//! `forbid`), so an undocumented public item is a compile error rather than
//! a gap someone notices later.
//!
//! The attribute lives in each crate rather than in `[workspace.lints]`,
//! which would also reach the examples, benchmarks, integration tests and
//! build-script output that are not API.
//!
//! The attribute's text is not the level in effect (L4-F20): a later
//! `#![allow(missing_docs)]`, or one on a module or an item, wins. So every
//! source file of every library crate is parsed, and any attribute that
//! lowers `missing_docs` — `allow`, `warn`, or `expect`, also inside
//! `cfg_attr` — fails the guard. (What a macro expands to is out of reach
//! of a source read; the framework's own macros emit no such attribute.)

use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit_mut::VisitMut;

/// Crates whose public API is undocumented today, each with what is owed.
/// An entry is removed when the crate is documented; the guard fails if an
/// entry outlives its gap.
const OWED: &[(&str, &str)] = &[(
    "rustnative-webgen",
    "the compiler's public items in items.rs (L4-F20; OWED.md); webgen allows missing_docs crate-wide",
)];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Whether `tokens` hold `allow(… missing_docs …)`, `warn(…)`, or
/// `expect(…)` at any depth.
fn lowers_missing_docs(tokens: TokenStream) -> bool {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    tokens.iter().enumerate().any(|(index, token)| match token {
        TokenTree::Ident(ident) if ["allow", "warn", "expect"].contains(&&*ident.to_string()) => {
            matches!(tokens.get(index + 1), Some(TokenTree::Group(group))
            if group.stream().into_iter().any(|inner| {
                matches!(&inner, TokenTree::Ident(name) if name == "missing_docs")
            }))
        }
        TokenTree::Group(group) => lowers_missing_docs(group.stream()),
        _ => false,
    })
}

/// Every attribute in a file that lowers `missing_docs`.
#[derive(Default)]
struct Lowering(Vec<String>);

impl VisitMut for Lowering {
    fn visit_attribute_mut(&mut self, attribute: &mut syn::Attribute) {
        let tokens = attribute.to_token_stream();
        if lowers_missing_docs(tokens.clone()) {
            self.0.push(tokens.to_string());
        }
    }
}

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The `path` a manifest's `[lib]` table names, if it names one.
fn lib_path(manifest: &str) -> Option<String> {
    let table = manifest.split("\n[lib]").nth(1)?;
    let table = table.split("\n[").next().unwrap_or_default();
    table.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "path").then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// The library root of the crate in `krate`, as Cargo finds it: `[lib]`'s
/// `path`, else `src/lib.rs`. `Ok(None)` for a crate with no library;
/// `Err` for one whose manifest declares a library Cargo would not find
/// (U38 fix round 1, review L2: a custom path used to be skipped).
fn library_root(krate: &Path) -> Result<Option<PathBuf>, String> {
    let manifest = std::fs::read_to_string(krate.join("Cargo.toml")).unwrap_or_default();
    let declared = manifest.starts_with("[lib]") || manifest.contains("\n[lib]");
    let root = match lib_path(&format!("\n{manifest}")) {
        Some(path) => krate.join(path),
        None => krate.join("src").join("lib.rs"),
    };
    if root.is_file() {
        Ok(Some(root))
    } else if declared {
        Err(format!(
            "{}: declares a library whose root {} is missing",
            krate.display(),
            root.display()
        ))
    } else {
        Ok(None)
    }
}

/// What keeps the crate whose library root is `lib` from denying missing
/// docs. Every source file beside the root and below it is read.
fn problems(lib: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let Ok(source) = std::fs::read_to_string(lib) else {
        problems.push(format!("{}: cannot be read", lib.display()));
        return problems;
    };
    let src = lib.parent().unwrap_or(lib);
    let denies = syn::parse_file(&source).is_ok_and(|file| {
        file.attrs.iter().any(|attribute| {
            let text = attribute.to_token_stream().to_string().replace(' ', "");
            text == "#![deny(missing_docs)]" || text == "#![forbid(missing_docs)]"
        })
    });
    if !denies {
        problems.push(format!("{}: no #![deny(missing_docs)]", lib.display()));
    }
    let mut files = Vec::new();
    sources(src, &mut files);
    files.sort();
    for path in files {
        let Ok(source) = std::fs::read_to_string(&path) else { continue };
        if !source.contains("missing_docs") {
            // No attribute in it can name the lint.
            continue;
        }
        let Ok(mut file) = syn::parse_file(&source) else {
            problems.push(format!("{}: does not parse", path.display()));
            continue;
        };
        let mut lowering = Lowering::default();
        lowering.visit_file_mut(&mut file);
        problems.extend(
            lowering.0.into_iter().map(|attribute| format!("{}: {attribute}", path.display())),
        );
    }
    problems
}

#[test]
fn every_library_crate_denies_missing_docs_in_effect() {
    let crates = workspace().join("crates");
    let Ok(entries) = std::fs::read_dir(&crates) else {
        // A published copy of this crate has no workspace to read.
        return;
    };
    let mut lacking = Vec::new();
    let mut stale = Vec::new();
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for krate in paths {
        let name = krate.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let found = match library_root(&krate) {
            Ok(Some(lib)) => problems(&lib),
            Ok(None) => continue,
            Err(problem) => vec![problem],
        };
        let owed = OWED.iter().any(|(owed, _)| *owed == name);
        match (owed, found.is_empty()) {
            (true, true) => stale.push(name),
            (false, false) => lacking.extend(found),
            _ => {}
        }
    }
    assert!(
        lacking.is_empty(),
        "library crates whose missing_docs is not denied in effect:\n{}",
        lacking.join("\n")
    );
    assert!(
        stale.is_empty(),
        "documented now; remove from OWED (and OWED.md): {}",
        stale.join(", ")
    );
}

// L4.9: the guard fails on the violation the finding found — a deny
// followed by a crate-level allow — and on those a module or an item makes.
#[test]
fn the_guard_reads_the_level_in_effect() {
    let check = |source: &str| {
        let mut file = syn::parse_file(source).expect("parses");
        let mut lowering = Lowering::default();
        lowering.visit_file_mut(&mut file);
        lowering.0.len()
    };
    assert_eq!(
        check("#![deny(missing_docs)]\n#![allow(clippy::x, missing_docs, reason = \"\")]"),
        1
    );
    assert_eq!(check("#[allow(missing_docs)]\npub fn f() {}"), 1);
    assert_eq!(check("mod m {\n#![warn(missing_docs)]\n}"), 1);
    assert_eq!(check("#![cfg_attr(test, expect(missing_docs))]"), 1);
    assert_eq!(check("#![deny(missing_docs)]\n#![allow(clippy::too_many_lines)]"), 0);
    assert_eq!(check("/// Documented.\npub fn f() {}"), 0);
}

// U38 fix round 1 (review L2): a library at a custom `[lib] path` is read
// from there, and one whose root is missing is reported, not skipped.
#[test]
fn a_custom_library_path_is_where_the_guard_reads() {
    assert_eq!(
        lib_path("\n[package]\nname = \"x\"\n[lib]\npath = \"code/root.rs\"\n"),
        Some("code/root.rs".to_owned())
    );
    assert_eq!(lib_path("\n[package]\nname = \"x\"\n[lib]\nproc-macro = true\n"), None);
    assert_eq!(lib_path("\n[package]\npath = \"not/a/lib.rs\"\n[dependencies]\n"), None);
    let krate = std::env::temp_dir().join(format!("rn-missing-docs-{}", std::process::id()));
    let code = krate.join("code");
    std::fs::create_dir_all(&code).expect("a scratch crate");
    std::fs::write(
        krate.join("Cargo.toml"),
        "[package]\nname = \"x\"\n\n[lib]\npath = \"code/root.rs\"\n",
    )
    .expect("its manifest");
    let missing = library_root(&krate);
    std::fs::write(code.join("root.rs"), "//! X.\n#![allow(missing_docs)]\n").expect("its root");
    let found = library_root(&krate).map(|root| root.map(|root| problems(&root)));
    let removed = std::fs::remove_dir_all(&krate);
    assert!(removed.is_ok(), "the scratch crate is removed: {removed:?}");
    assert!(
        missing.is_err_and(|problem| problem.contains("is missing")),
        "a missing root is reported"
    );
    let found = found.expect("the root is found").expect("it is a library");
    assert_eq!(found.len(), 2, "no deny, and an allow, at the custom root: {found:?}");
}
