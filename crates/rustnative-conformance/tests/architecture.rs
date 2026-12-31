//! Section 2's invariants as tests (`PLAN.md` Milestone 65, C129; plan
//! Task 1.11). Each failure names the principle it breaks.
//!
//! Every check is a function over a repository root (and `cargo metadata`'s
//! output), run on this repository and on the canary in
//! `tests/architecture-canary/` — a repository in miniature that breaks
//! each rule once — which every check must reject (gap E12: an instrument
//! whose path or pattern stopped matching would otherwise pass forever).
//!
//! The source checks read Rust, not lines: each file is parsed with `syn`,
//! every item whose `cfg` holds only in test builds is dropped (a test-only
//! `use`, `fn`, `impl`, field, variant, arm, statement, or `mod` and its
//! file), and what remains is scanned as tokens, so comments and strings
//! are not code and nothing after a test-only item is skipped.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
#![allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use serde_json::Value;
use syn::punctuated::Punctuated;
use syn::visit_mut::{self, VisitMut};
use syn::{Attribute, Meta, Token};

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

// ---- Reading the source ----------------------------------------------------

/// Whether a `cfg` predicate holds only in test builds: `test`, an `all(…)`
/// with such an arm, or an `any(…)` of nothing else. `not(test)` and
/// `any(test, unix)` hold outside tests too.
fn requires_test(meta: &Meta) -> bool {
    let arms = |list: &syn::MetaList| {
        list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .map(|arms| arms.into_iter().collect::<Vec<_>>())
            .unwrap_or_default()
    };
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") => arms(list).iter().any(requires_test),
        Meta::List(list) if list.path.is_ident("any") => {
            let arms = arms(list);
            !arms.is_empty() && arms.iter().all(requires_test)
        }
        _ => false,
    }
}

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg") && attr.parse_args::<Meta>().is_ok_and(|m| requires_test(&m))
    })
}

fn item_attrs(item: &syn::Item) -> &[Attribute] {
    use syn::Item;
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::ExternCrate(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::ForeignMod(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::TraitAlias(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[Attribute] {
    use syn::ImplItem;
    match item {
        ImplItem::Const(item) => &item.attrs,
        ImplItem::Fn(item) => &item.attrs,
        ImplItem::Type(item) => &item.attrs,
        ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[Attribute] {
    use syn::TraitItem;
    match item {
        TraitItem::Const(item) => &item.attrs,
        TraitItem::Fn(item) => &item.attrs,
        TraitItem::Type(item) => &item.attrs,
        TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn stmt_attrs(stmt: &syn::Stmt) -> &[Attribute] {
    match stmt {
        syn::Stmt::Local(local) => &local.attrs,
        syn::Stmt::Item(item) => item_attrs(item),
        syn::Stmt::Macro(mac) => &mac.attrs,
        syn::Stmt::Expr(expr, _) => expr_attrs(expr),
    }
}

/// An expression's attributes (`#[cfg(test)] crate::x::y();` as a
/// statement; U26 re-review 1, item 3).
fn expr_attrs(expr: &syn::Expr) -> &[Attribute] {
    use syn::Expr as E;
    match expr {
        E::Array(e) => &e.attrs,
        E::Assign(e) => &e.attrs,
        E::Async(e) => &e.attrs,
        E::Await(e) => &e.attrs,
        E::Binary(e) => &e.attrs,
        E::Block(e) => &e.attrs,
        E::Break(e) => &e.attrs,
        E::Call(e) => &e.attrs,
        E::Cast(e) => &e.attrs,
        E::Closure(e) => &e.attrs,
        E::Const(e) => &e.attrs,
        E::Continue(e) => &e.attrs,
        E::Field(e) => &e.attrs,
        E::ForLoop(e) => &e.attrs,
        E::Group(e) => &e.attrs,
        E::If(e) => &e.attrs,
        E::Index(e) => &e.attrs,
        E::Infer(e) => &e.attrs,
        E::Let(e) => &e.attrs,
        E::Lit(e) => &e.attrs,
        E::Loop(e) => &e.attrs,
        E::Macro(e) => &e.attrs,
        E::Match(e) => &e.attrs,
        E::MethodCall(e) => &e.attrs,
        E::Paren(e) => &e.attrs,
        E::Path(e) => &e.attrs,
        E::Range(e) => &e.attrs,
        E::RawAddr(e) => &e.attrs,
        E::Reference(e) => &e.attrs,
        E::Repeat(e) => &e.attrs,
        E::Return(e) => &e.attrs,
        E::Struct(e) => &e.attrs,
        E::Try(e) => &e.attrs,
        E::TryBlock(e) => &e.attrs,
        E::Tuple(e) => &e.attrs,
        E::Unary(e) => &e.attrs,
        E::Unsafe(e) => &e.attrs,
        E::While(e) => &e.attrs,
        E::Yield(e) => &e.attrs,
        _ => &[],
    }
}

/// Drops every test-only item, and records the files of test-only `mod x;`
/// declarations (relative to the declaring file's module directory).
#[derive(Default)]
struct StripTests {
    /// Inline modules entered, from the file's own.
    inline: Vec<String>,
    /// Test-only module files: (path below the module directory, or a
    /// `#[path]` relative to the file's directory).
    test_modules: Vec<(PathBuf, bool)>,
}

impl StripTests {
    fn keep_items(&mut self, items: &mut Vec<syn::Item>) {
        items.retain(|item| {
            if !test_only(item_attrs(item)) {
                return true;
            }
            let syn::Item::Mod(module) = item else { return false };
            if module.content.is_none() {
                let path = module.attrs.iter().find_map(|attr| match &attr.meta {
                    Meta::NameValue(pair) if pair.path.is_ident("path") => match &pair.value {
                        syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. }) => {
                            Some(path.value())
                        }
                        _ => None,
                    },
                    _ => None,
                });
                self.test_modules.push(if let Some(path) = path {
                    (PathBuf::from(path), true)
                } else {
                    let mut below: PathBuf = self.inline.iter().collect();
                    below.push(module.ident.to_string());
                    (below, false)
                });
            }
            false
        });
    }
}

impl VisitMut for StripTests {
    fn visit_file_mut(&mut self, file: &mut syn::File) {
        self.keep_items(&mut file.items);
        visit_mut::visit_file_mut(self, file);
    }
    fn visit_item_mod_mut(&mut self, module: &mut syn::ItemMod) {
        if let Some((_, items)) = &mut module.content {
            self.inline.push(module.ident.to_string());
            self.keep_items(items);
            visit_mut::visit_item_mod_mut(self, module);
            self.inline.pop();
        }
    }
    fn visit_item_impl_mut(&mut self, item: &mut syn::ItemImpl) {
        item.items.retain(|item| !test_only(impl_item_attrs(item)));
        visit_mut::visit_item_impl_mut(self, item);
    }
    fn visit_item_trait_mut(&mut self, item: &mut syn::ItemTrait) {
        item.items.retain(|item| !test_only(trait_item_attrs(item)));
        visit_mut::visit_item_trait_mut(self, item);
    }
    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        block.stmts.retain(|stmt| !test_only(stmt_attrs(stmt)));
        visit_mut::visit_block_mut(self, block);
    }
    fn visit_fields_named_mut(&mut self, fields: &mut syn::FieldsNamed) {
        fields.named = std::mem::take(&mut fields.named)
            .into_iter()
            .filter(|field| !test_only(&field.attrs))
            .collect();
        visit_mut::visit_fields_named_mut(self, fields);
    }
    fn visit_fields_unnamed_mut(&mut self, fields: &mut syn::FieldsUnnamed) {
        fields.unnamed = std::mem::take(&mut fields.unnamed)
            .into_iter()
            .filter(|field| !test_only(&field.attrs))
            .collect();
        visit_mut::visit_fields_unnamed_mut(self, fields);
    }
    fn visit_item_enum_mut(&mut self, item: &mut syn::ItemEnum) {
        item.variants = std::mem::take(&mut item.variants)
            .into_iter()
            .filter(|variant| !test_only(&variant.attrs))
            .collect();
        visit_mut::visit_item_enum_mut(self, item);
    }
    fn visit_expr_match_mut(&mut self, expr: &mut syn::ExprMatch) {
        expr.arms.retain(|arm| !test_only(&arm.attrs));
        visit_mut::visit_expr_match_mut(self, expr);
    }
    fn visit_expr_struct_mut(&mut self, expr: &mut syn::ExprStruct) {
        expr.fields = std::mem::take(&mut expr.fields)
            .into_iter()
            .filter(|field| !test_only(&field.attrs))
            .collect();
        visit_mut::visit_expr_struct_mut(self, expr);
    }
}

/// A source file as the build outside tests sees it: its tokens with every
/// test-only item dropped, and its text (to quote a reported line).
struct Source {
    path: PathBuf,
    tokens: TokenStream,
    text: String,
}

impl Source {
    fn line(&self, number: usize) -> &str {
        self.text.lines().nth(number.saturating_sub(1)).unwrap_or_default().trim()
    }
}

/// Every `.rs` file under `dir` that is not a test-only module's, parsed
/// and stripped of its test-only items.
fn sources(dir: &Path) -> Vec<Source> {
    let mut parsed = Vec::new();
    let mut test_files: Vec<PathBuf> = Vec::new();
    for path in rust_files(dir) {
        let text = std::fs::read_to_string(&path).unwrap();
        let mut file = syn::parse_file(&text)
            .unwrap_or_else(|error| panic!("{} does not parse: {error}", path.display()));
        let mut strip = StripTests::default();
        strip.visit_file_mut(&mut file);
        let parent = path.parent().unwrap().to_path_buf();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        // A `mod x;` in `lib.rs`, `main.rs`, or `mod.rs` is beside it; in
        // `a.rs`, it is in `a/`.
        let module_dir = if ["lib", "main", "mod"].contains(&stem.as_str()) {
            parent.clone()
        } else {
            parent.join(&stem)
        };
        for (below, by_path) in strip.test_modules {
            if by_path {
                test_files.push(parent.join(below));
            } else {
                let base = module_dir.join(below);
                test_files.push(base.with_extension("rs"));
                test_files.push(base);
            }
        }
        parsed.push(Source { path, tokens: file.into_token_stream(), text });
    }
    parsed.retain(|source| !test_files.iter().any(|test| source.path.starts_with(test)));
    parsed
}

/// Calls `visit` with every token of `stream`, at any depth, and the tokens
/// beside it (its own level's).
fn each_token(stream: TokenStream, visit: &mut dyn FnMut(&[TokenTree], usize)) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    for at in 0..tokens.len() {
        visit(&tokens, at);
        if let TokenTree::Group(group) = &tokens[at] {
            each_token(group.stream(), visit);
        }
    }
}

fn is_punct(token: Option<&TokenTree>, c: char, spacing: Option<Spacing>) -> bool {
    matches!(token, Some(TokenTree::Punct(p)) if p.as_char() == c
        && spacing.is_none_or(|spacing| p.spacing() == spacing))
}

/// Whether `::` follows `tokens[at]`.
fn path_follows(tokens: &[TokenTree], at: usize) -> bool {
    is_punct(tokens.get(at + 1), ':', Some(Spacing::Joint))
        && is_punct(tokens.get(at + 2), ':', None)
}

/// Whether `tokens[at]` begins a path: no `::` before it (`std::os::windows`
/// does not begin with `windows`).
fn begins_path(tokens: &[TokenTree], at: usize) -> bool {
    at < 2 || !(is_punct(tokens.get(at - 1), ':', None) && is_punct(tokens.get(at - 2), ':', None))
}

fn ident_is(token: Option<&TokenTree>, name: &str) -> bool {
    matches!(token, Some(TokenTree::Ident(ident)) if ident == name)
}

/// Every place `stream` names `root::…` as a path's first segment: its line.
fn root_paths(stream: &TokenStream, roots: &[&str]) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        if let TokenTree::Ident(ident) = &tokens[at] {
            let name = ident.to_string();
            if roots.contains(&name.as_str()) && path_follows(tokens, at) && begins_path(tokens, at)
            {
                found.push((ident.span().start().line, name));
            }
        }
    });
    found
}

fn top_module(src: &Path, file: &Path) -> String {
    let first = file.strip_prefix(src).unwrap().components().next().unwrap();
    first.as_os_str().to_string_lossy().trim_end_matches(".rs").to_owned()
}

fn located(root: &Path, file: &Path, line: usize) -> String {
    format!("{}:{line}", file.strip_prefix(root).unwrap_or(file).display()).replace('\\', "/")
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

/// The core's own few calls of an operating system: this crate, on this
/// target, for the core alone.
const CORE_CALLS: (&str, &str) = ("rustnative-file-access", "cfg(windows)");

/// Every package but the core that depends on [`CORE_CALLS`].
fn core_calls_violations(meta: &Value) -> Vec<String> {
    let packages = meta["packages"].as_array().unwrap();
    packages
        .iter()
        .filter(|package| package["name"] != "rustnative-core")
        .filter(|package| {
            let mut dependencies = package["dependencies"].as_array().unwrap().iter();
            dependencies.any(|dependency| dependency["name"] == CORE_CALLS.0)
        })
        .map(|package| {
            format!("2.4: {} is for the core alone, not {}", CORE_CALLS.0, package["name"])
        })
        .collect()
}

fn core_dependency_violations(meta: &Value) -> Vec<String> {
    let mut bad = Vec::new();
    for (name, target) in deps_of(meta, "rustnative-core") {
        if CORE_FORBIDDEN.contains(&name.as_str()) {
            bad.push(format!("2.4: rustnative-core must not depend on {name}"));
        }
        // `fs`'s owner check, `O_NOFOLLOW` and lock, through `rustix`: Unix
        // only.
        if ["libc", "rustix"].contains(&name.as_str()) && target.as_deref() != Some("cfg(unix)") {
            bad.push(format!("2.4: rustnative-core depends on {name} beyond Unix ({target:?})"));
        }
        // What `std` lacks to keep a replaced file's access list.
        if name == CORE_CALLS.0 && target.as_deref() != Some(CORE_CALLS.1) {
            bad.push(format!("2.4: rustnative-core depends on {name} beyond Windows ({target:?})"));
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
    let bad = core_calls_violations(&metadata());
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn no_backend_depends_on_another_backend() {
    let bad = backend_dependency_violations(&metadata(), &BACKENDS);
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- 2.4 in the source: no platform conditionals in the core -------------

/// The core's files that may branch on the host: the filesystem's
/// permission and replace semantics, through `std`, which one module owns
/// (Task 1.11).
const CORE_OS_FILES: [&str; 2] = ["fs.rs", "fs/access.rs"];
const PLATFORM_CFGS: [&str; 4] = ["target_os", "target_family", "windows", "unix"];

fn names_platform(stream: &TokenStream) -> bool {
    let mut found = false;
    each_token(stream.clone(), &mut |tokens, at| {
        found |= matches!(&tokens[at], TokenTree::Ident(ident)
            if PLATFORM_CFGS.iter().any(|word| ident == word));
    });
    found
}

/// Whether a `cfg_attr(<predicate>, <attributes>)` only sets lint levels:
/// that quiets a toolchain's misfire, and is not code.
fn lint_levels_only(attributes: &[TokenTree]) -> bool {
    attributes.split(|token| is_punct(Some(token), ',', None)).all(|attribute| {
        attribute.first().is_none_or(|first| {
            ["allow", "expect", "warn", "deny", "forbid"]
                .iter()
                .any(|lint| ident_is(Some(first), lint))
        })
    })
}

/// The lines where `stream` branches on the host: a `cfg` or `cfg_attr`
/// attribute, or `cfg!`, whose predicate names the platform.
fn platform_cfgs(stream: &TokenStream) -> Vec<usize> {
    let mut lines = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        let TokenTree::Ident(ident) = &tokens[at] else { return };
        let (group, attribute) = match (tokens.get(at + 1), tokens.get(at + 2)) {
            (Some(TokenTree::Group(group)), _) if at == 0 => (group, true),
            (Some(TokenTree::Punct(bang)), Some(TokenTree::Group(group)))
                if bang.as_char() == '!' && ident == "cfg" =>
            {
                (group, false)
            }
            _ => return,
        };
        if group.delimiter() != Delimiter::Parenthesis {
            return;
        }
        let branches = if ident == "cfg" {
            names_platform(&group.stream())
        } else if ident == "cfg_attr" && attribute {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            let comma = inner.iter().position(|token| is_punct(Some(token), ',', None));
            let (predicate, rest) = inner.split_at(comma.unwrap_or(inner.len()));
            names_platform(&predicate.iter().cloned().collect())
                && !lint_levels_only(rest.get(1..).unwrap_or_default())
        } else {
            false
        };
        if branches {
            lines.push(ident.span().start().line);
        }
    });
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn core_cfg_violations(root: &Path) -> (usize, Vec<String>) {
    let src = root.join("crates/rustnative-core/src");
    let files = sources(&src);
    let mut bad = Vec::new();
    for source in &files {
        let relative = source.path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if CORE_OS_FILES.contains(&relative.as_str()) {
            continue;
        }
        for line in platform_cfgs(&source.tokens) {
            bad.push(format!(
                "2.4: the core branches on the host at {}: {}",
                located(root, &source.path, line),
                source.line(line)
            ));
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

// ---- Every lock of the core is one it counts --------------------------------

/// The types a lock can be taken through; the core's own is `lock::Lock`,
/// whose count is what `lock::call_out` asserts on.
const PLAIN_LOCKS: [&str; 7] =
    ["Mutex", "RwLock", "FairMutex", "ReentrantMutex", "ReentrantLock", "Condvar", "parking_lot"];

fn plain_locks(stream: &TokenStream) -> Vec<usize> {
    let mut lines = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        if let TokenTree::Ident(ident) = &tokens[at]
            && PLAIN_LOCKS.iter().any(|name| ident == name)
        {
            lines.push(ident.span().start().line);
        }
    });
    lines.dedup();
    lines
}

// E.2 beyond the scheduler (U35 fix round 1, review L2)
#[test]
fn the_core_takes_no_lock_its_callbacks_check_cannot_see() {
    let probe: TokenStream = "struct A { b: std::sync::Mutex<u8> }".parse().unwrap();
    assert_eq!(plain_locks(&probe), [1], "the check sees a plain lock");
    let root = repository();
    let src = root.join("crates/rustnative-core/src");
    let mut bad = Vec::new();
    for source in sources(&src) {
        if source.path == src.join("lock.rs") {
            continue;
        }
        for line in plain_locks(&source.tokens) {
            let at = located(&root, &source.path, line);
            bad.push(format!("use `crate::lock::Lock` at {at}: {}", source.line(line)));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- The core reads no clock a browser does not have -----------------------

/// The core's files that read the standard library's clock, which is a panic
/// on `wasm32-unknown-unknown`: [`Clock`](rustnative_core::Clock)'s own, which
/// a browser's host replaces, and what only a native host reaches (its frames
/// and startup, crash reports, the inspector's socket, a server's sockets,
/// state in files).
const CLOCK_FILES: [&str; 7] = [
    "clock.rs",
    "crash.rs",
    "inspect/server.rs",
    "listen/deadline.rs",
    "pace.rs",
    "perf.rs",
    "services/file_state.rs",
];

fn clock_reads(stream: &TokenStream) -> Vec<usize> {
    let mut lines = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        let clock = ident_is(tokens.get(at), "Instant") || ident_is(tokens.get(at), "SystemTime");
        if clock && path_follows(tokens, at) && ident_is(tokens.get(at + 3), "now") {
            lines.extend(tokens.get(at).map(|token| token.span().start().line));
        }
    });
    lines.sort_unstable();
    lines.dedup();
    lines
}

// U51c review 3: every write to a store in memory read it for its deadline.
#[test]
fn the_core_reads_the_systems_clock_only_where_a_browser_does_not_come() {
    let probe: TokenStream = "map.or_insert_with(std::time::Instant::now)".parse().unwrap();
    assert_eq!(clock_reads(&probe), [1], "the check sees a read");
    let root = repository();
    let src = root.join("crates/rustnative-core/src");
    let (mut bad, mut seen) = (Vec::new(), HashSet::new());
    for source in sources(&src) {
        let relative = source.path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let known = CLOCK_FILES.iter().find(|file| **file == relative);
        for line in clock_reads(&source.tokens) {
            match known {
                Some(file) => drop(seen.insert(*file)),
                None => bad.push(format!(
                    "use the scheduler's or the services' clock at {}: {}",
                    located(&root, &source.path, line),
                    source.line(line)
                )),
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    assert_eq!(seen.len(), CLOCK_FILES.len(), "a file that reads it no more leaves the list");
}

// ---- Nothing makes a hard link --------------------------------------------

/// Android's policy lets no application make a hard link, wherever the file
/// is (`neverallow all_untrusted_apps file_type:file link`), and no test on a
/// host shows it. A crate that never comes to Android could be let off here.
const HARD_LINKS: [&str; 2] = ["hard_link", "linkat"];

fn hard_links(stream: &TokenStream) -> Vec<usize> {
    let mut lines = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        if let TokenTree::Ident(ident) = &tokens[at]
            && HARD_LINKS.iter().any(|name| ident == name)
        {
            lines.push(ident.span().start().line);
        }
    });
    lines
}

// L3-F37 on Android: what a cut-off write left could not be set aside.
#[test]
fn no_crate_makes_a_hard_link() {
    let probe: TokenStream = "std::fs::hard_link(from, to)".parse().unwrap();
    assert_eq!(hard_links(&probe), [1], "the check sees a link");
    let root = repository();
    let (mut bad, mut crates) = (Vec::new(), 0);
    for krate in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = krate.unwrap().path().join("src");
        if !src.is_dir() {
            continue;
        }
        crates += 1;
        for source in sources(&src) {
            for line in hard_links(&source.tokens) {
                let at = located(&root, &source.path, line);
                bad.push(format!("copy or rename the file at {at}: {}", source.line(line)));
            }
        }
    }
    assert!(crates > 10, "the crates are found: {crates}");
    assert!(bad.is_empty(), "{bad:#?}");
}

// ---- Every way out is known, and what it carries --------------------------

#[path = "logins/places.rs"]
mod places;

/// The calls that make a request or open a connection.
const WAYS_OUT: [(&str, &[&str]); 3] = [
    ("HttpRequest", &["new", "get"]),
    ("TcpStream", &["connect", "connect_timeout"]),
    ("TcpSocket", &["new_v4", "new_v6", "from_std_stream"]),
];
/// Those that a function makes by itself.
const HANDSHAKES: [&str; 5] = [
    "client_async",
    "client_async_with_config",
    "connect_async",
    "connect_async_with_config",
    "connect_async_with_tls_connector",
];

fn ways_out(stream: &TokenStream) -> Vec<usize> {
    let mut lines = Vec::new();
    each_token(stream.clone(), &mut |tokens, at| {
        let TokenTree::Ident(ident) = &tokens[at] else { return };
        let called = |(owner, calls): &(&str, &[&str])| {
            ident == owner
                && path_follows(tokens, at)
                && calls.iter().any(|call| ident_is(tokens.get(at + 3), call))
        };
        if WAYS_OUT.iter().any(called) || HANDSHAKES.iter().any(|name| ident == name) {
            lines.push(ident.span().start().line);
        }
    });
    lines
}

fn way_out_violations(root: &Path, places: &[(&str, usize, places::Carries)]) -> Vec<String> {
    let mut bad = Vec::new();
    let mut listed: HashSet<&str> = HashSet::new();
    for krate in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = krate.unwrap().path().join("src");
        if !src.is_dir() {
            continue;
        }
        for source in sources(&src) {
            // A feature's, not a `cfg(test)`'s: what runs on Android's device.
            if source.path.components().any(|part| part.as_os_str() == "device_tests") {
                continue;
            }
            let lines = ways_out(&source.tokens);
            let file = source.path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let known = places.iter().find(|(path, ..)| *path == file);
            listed.extend(known.map(|(path, ..)| *path));
            let expected = known.map_or(0, |(_, count, _)| *count);
            if lines.len() != expected {
                let carries = match known {
                    Some((.., places::Carries::Login(names))) => format!("the login of {names:?}"),
                    Some((.., places::Carries::Not(why))) => (*why).to_owned(),
                    None => "nothing that is known".to_owned(),
                };
                bad.push(format!(
                    "{file} makes requests or connections at {lines:?}, and {expected} are known \
                     there, which carry {carries}: what says who somebody is asks \
                     `CallerHeaders` or `in_the_clear` first; then say so in logins/places.rs"
                ));
            }
        }
    }
    let gone = places.iter().filter(|(path, ..)| !listed.contains(path));
    bad.extend(gone.map(|(path, ..)| format!("{path} is no more, and leaves logins/places.rs")));
    bad
}

// A login went out in plain text from six clients, each with a request of its
// own. What such a place carries is said in the list, and `logins.rs` tries it.
#[test]
fn every_request_and_connection_is_known_with_what_it_carries() {
    let bad = way_out_violations(&repository(), places::PLACES);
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

/// Each `crate::<name>` in `stream` — one name, or each item of a
/// `crate::{…}` group, or the same through `super::` chains that reach the
/// crate root from a file at `depth` — with the line of the name; a glob
/// of the root (`crate::*`, `super::*` at depth 1) is the name `*`.
fn crate_references(stream: &TokenStream, depth: usize) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    references_at(stream.clone(), depth, &mut found);
    found
}

/// The crate-root names `stream` refers to: `crate::x`, `crate::{x, y}`,
/// and a `super::` chain as long as `depth`, the module depth of the code
/// (1 in a top-level module's file, one more in each inline or nested
/// module), which reaches the crate root too (U26 re-review 1, item 4).
fn references_at(stream: TokenStream, depth: usize, found: &mut Vec<(usize, String)>) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    for at in 0..tokens.len() {
        if let TokenTree::Group(group) = &tokens[at] {
            let inline_module = at >= 2
                && ident_is(tokens.get(at - 2), "mod")
                && group.delimiter() == Delimiter::Brace;
            references_at(group.stream(), depth + usize::from(inline_module), found);
            continue;
        }
        if !begins_path(&tokens, at) {
            continue;
        }
        let mut next = at;
        if ident_is(tokens.get(at), "crate") && path_follows(&tokens, at) {
            next = at + 3;
        } else {
            let mut supers = 0;
            while ident_is(tokens.get(next), "super") && path_follows(&tokens, next) {
                supers += 1;
                next += 3;
            }
            if supers == 0 || supers != depth {
                continue;
            }
        }
        match tokens.get(next) {
            Some(TokenTree::Ident(name)) => {
                found.push((name.span().start().line, name.to_string()));
            }
            // A glob of the root: reported as `*` (U26 re-review 2, item 6).
            Some(TokenTree::Punct(glob)) if glob.as_char() == '*' => {
                found.push((glob.span().start().line, "*".to_owned()));
            }
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
                let items: Vec<TokenTree> = group.stream().into_iter().collect();
                for item in items.split(|token| is_punct(Some(token), ',', None)) {
                    match item.first() {
                        Some(TokenTree::Ident(name)) => {
                            found.push((name.span().start().line, name.to_string()));
                        }
                        Some(TokenTree::Punct(glob)) if glob.as_char() == '*' => {
                            found.push((glob.span().start().line, "*".to_owned()));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// Each reference from a module to one below it in the module map, and
/// each module the map does not list.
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
    for source in sources(&src) {
        let module = top_module(&src, &source.path);
        let Some(own) = rank(&module) else { continue };
        // `src/x.rs` and `src/x/mod.rs` are at depth 1, `src/x/y.rs` at 2.
        let relative = source.path.strip_prefix(&src).unwrap();
        let depth = relative.components().count()
            - usize::from(relative.file_name().is_some_and(|name| name == "mod.rs"));
        for (line, name) in crate_references(&source.tokens, depth) {
            if name == "*" {
                // Every root name, with no path: the edges it makes cannot
                // be seen, so the glob itself is refused.
                bad.push(format!(
                    "`{module}` glob-imports the crate root, which hides what it refers to, at {}",
                    located(root, &source.path, line)
                ));
                continue;
            }
            let target = if modules.contains(&name) { Some(&name) } else { exports.get(&name) };
            let Some(target) = target else { continue };
            if rank(target).is_some_and(|other| other > own) {
                bad.push(format!(
                    "`{module}` refers to `{target}`, below it in the module map, at {}",
                    located(root, &source.path, line)
                ));
            }
        }
    }
    bad.sort();
    bad.dedup();
    bad
}

/// The references down the module map that stand today, one `from -> to`
/// per line. There are none since U51c.
const LAYERING_RATCHET: &str = "tools/ratchets/core-layering.txt";

/// The layering as a ratchet: a module the map does not list, an edge down
/// the map that the ratchet does not list (a new one), and a listed edge
/// that no longer occurs (remove it, so the list only shrinks).
fn layering_ratchet(root: &Path) -> Vec<String> {
    let listed: Vec<String> = std::fs::read_to_string(root.join(LAYERING_RATCHET))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let mut found: HashMap<String, Vec<String>> = HashMap::new();
    let mut bad = Vec::new();
    for violation in layering_violations(root) {
        let Some((edge, at)) = violation.strip_prefix('`').and_then(|rest| {
            let (from, rest) = rest.split_once("` refers to `")?;
            let (to, at) = rest.split_once("`, below it in the module map, at ")?;
            Some((format!("{from} -> {to}"), at.to_owned()))
        }) else {
            bad.push(violation);
            continue;
        };
        found.entry(edge).or_default().push(at);
    }
    let mut new: Vec<_> = found.iter().filter(|(edge, _)| !listed.contains(edge)).collect();
    new.sort();
    for (edge, at) in new {
        bad.push(format!("new reference down the module map: {edge} (at {})", at.join(", ")));
    }
    for edge in listed.iter().filter(|edge| !found.contains_key(*edge)) {
        bad.push(format!("{edge} no longer occurs: remove it from {LAYERING_RATCHET}"));
    }
    bad
}

#[test]
fn the_core_modules_refer_only_up_the_module_map() {
    let bad = layering_ratchet(&repository());
    assert!(bad.is_empty(), "{} layering failures:\n{}", bad.len(), bad.join("\n"));
}

// ---- Script modes ------------------------------------------------------------

/// Every shell script, and every script a workflow runs directly, is
/// executable in the index (`tools/ratchets/modes.py`; U26 re-review 1,
/// item 2): here too, not only in `gate.sh lint`, because a gate script
/// without its bit cannot run the gate that would report it. Needs the
/// repository's `.git` and a Python 3.11 or later.
#[test]
fn every_script_keeps_its_executable_bit() {
    let root = repository();
    if !root.join(".git").exists() {
        println!("skipped: not a git checkout");
        return;
    }
    let script = root.join("tools/ratchets/modes.py");
    // Windows' `python3` can be a store stub that only prints a hint.
    let python = ["python3", "python"]
        .into_iter()
        .find(|python| {
            Command::new(python).arg("--version").output().is_ok_and(|out| out.status.success())
        })
        .expect("a Python 3 interpreter, as `python3` or `python`");
    let output = Command::new(python).arg("-I").arg(&script).current_dir(&root).output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// ---- Backend ownership modules --------------------------------------------
/// Per backend: its host binding crates, and the top-level modules allowed
/// to name them. Seeded with today's modules (Task 1.11 step 4); narrowing
/// them to one ownership module each is wave-6 work (U42–U45).
const OWNERS: [(&str, &[&str], &[&str]); 5] = [
    (
        "rustnative-windows",
        &["windows_sys", "windows", "windows_core", "windows_numerics"],
        &["crash", "ffi", "isolated", "mappers", "native", "platform", "services"],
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
    ("rustnative-android", &["jni"], &["jni_host"]),
    ("rustnative-android", &["libc"], &["looper"]),
    ("rustnative-tui", &["libc", "windows_sys"], &["term"]),
];

fn ownership_violations(root: &Path, owners: &[(&str, &[&str], &[&str])]) -> Vec<String> {
    let mut bad = Vec::new();
    for (backend, bindings, allowed) in owners {
        let src = root.join("crates").join(backend).join("src");
        for source in sources(&src) {
            let module = top_module(&src, &source.path);
            if allowed.contains(&module.as_str()) {
                continue;
            }
            for (line, binding) in root_paths(&source.tokens, bindings) {
                bad.push(format!(
                    "{backend}: `{module}` names {binding}, which only {allowed:?} may, at {}",
                    located(root, &source.path, line)
                ));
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
const BACKEND_CRATES: [&str; 3] = ["rustnative_windows", "rustnative_linux", "rustnative_android"];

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
        for source in sources(&src) {
            scanned += 1;
            for (line, _) in root_paths(&source.tokens, &BACKEND_CRATES) {
                bad.push(format!(
                    "example `{name}` names a backend at {}: an application names none (2.4); \
                     use rustnative-host",
                    located(root, &source.path, line)
                ));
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

// ---- No test sends real input to a person's desktop -------------------------

/// What makes Windows send real mouse or keyboard input: its own calls, and
/// what a UI Automation client asks an element to do, for which Windows
/// presses keys that no keyboard has (U51k).
const SENDS_INPUT: [&str; 4] = ["SendInput", "SetCursorPos", "mouse_event", "keybd_event"];
const CLIENT_ACTS: [&str; 18] = [
    "AddToSelection",
    "Close",
    "Collapse",
    "DoDefaultAction",
    "Expand",
    "Invoke",
    "Move",
    "Realize",
    "RemoveFromSelection",
    "Resize",
    "Scroll",
    "ScrollIntoView",
    "Select",
    "SetFocus",
    "SetScrollPercent",
    "SetValue",
    "SetWindowVisualState",
    "Toggle",
];

/// A function of the Windows backend: what it names, and whether it is a test,
/// and one that a plain `cargo test` leaves out. A method goes by its type's
/// name, as whoever names the type may call it, or drop it. (A function
/// that is handed on by its name, not called, goes unseen; so does what a
/// `macro_rules!` of the file does.)
struct TestFn {
    name: String,
    at: String,
    names: Vec<String>,
    sends: bool,
    /// Takes the lock of the tests that open the clipboard, or is a test that
    /// opens it ([`CLIPBOARD_OPENERS`]).
    opens_clipboard: bool,
    is_test: bool,
    /// Why it is ignored, if it is; empty where it does not say.
    ignored: Option<String>,
}

/// Every function in the files of the Windows backend that `wanted` names.
fn windows_functions(root: &Path, wanted: impl Fn(&Path) -> bool) -> Vec<TestFn> {
    let mut functions = Vec::new();
    for path in rust_files(&root.join("crates/rustnative-windows/src")) {
        if wanted(&path) {
            let file = syn::parse_file(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let mut found = TestFns { root, path: &path, of: None, functions: &mut functions };
            syn::visit::visit_file(&mut found, &file);
        }
    }
    functions
}

/// Every test in the `*integration.rs` files of the Windows backend that may
/// send real input, itself or through a function in those files, and is not
/// ignored: a person who runs the tests has it on the desktop in front of
/// them.
fn input_violations(root: &Path) -> (usize, Vec<String>) {
    let functions =
        windows_functions(root, |path| path.to_string_lossy().ends_with("integration.rs"));
    let mut senders: Vec<&TestFn> = functions.iter().filter(|function| function.sends).collect();
    let mut at = 0;
    while let Some(sender) = senders.get(at).copied() {
        senders.extend(
            functions
                .iter()
                .filter(|caller| caller.names.contains(&sender.name))
                .filter(|caller| !senders.iter().any(|known| std::ptr::eq(*known, *caller)))
                .collect::<Vec<_>>(),
        );
        at += 1;
    }
    let bad = senders
        .iter()
        .filter(|function| function.is_test && function.ignored.is_none())
        .map(|function| format!("`{}` may send real input, at {}", function.name, function.at))
        .collect();
    (senders.iter().filter(|function| function.is_test).count(), bad)
}

/// Collects a file's functions.
struct TestFns<'a> {
    root: &'a Path,
    path: &'a Path,
    /// The type whose methods are being read.
    of: Option<String>,
    functions: &'a mut Vec<TestFn>,
}

impl TestFns<'_> {
    fn add(&mut self, attrs: &[Attribute], name: &syn::Ident, body: &syn::Block) {
        let has = |wanted: &str| attrs.iter().any(|attr| attr.path().is_ident(wanted));
        let ignored = attrs.iter().find(|attr| attr.path().is_ident("ignore"));
        let ignored = ignored.map(|attr| match attr.meta.require_name_value() {
            Ok(syn::MetaNameValue {
                value: syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(why), .. }),
                ..
            }) => why.value(),
            _ => String::new(),
        });
        let is_test = has("test");
        let (mut names, mut sends, mut opens_clipboard) = (Vec::new(), false, false);
        // Tokens, as an action may be asked for in a macro.
        each_token(body.to_token_stream(), &mut |tokens, at| {
            let Some(TokenTree::Ident(word)) = tokens.get(at) else { return };
            let word = word.to_string();
            let is_method = at > 0 && is_punct(tokens.get(at - 1), '.', None);
            let is_call = matches!(
                tokens.get(at + 1),
                Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis
            );
            opens_clipboard |=
                word == "test_lock" || (is_test && CLIPBOARD_OPENERS.contains(&word.as_str()));
            sends |= SENDS_INPUT.contains(&word.as_str())
                || (is_method && is_call && CLIENT_ACTS.contains(&word.as_str()));
            // A function that is called, or a type.
            if !is_method && (is_call || word.starts_with(char::is_uppercase)) {
                names.push(word);
            }
        });
        self.functions.push(TestFn {
            name: self.of.clone().unwrap_or_else(|| name.to_string()),
            at: located(self.root, self.path, name.span().start().line),
            names,
            sends,
            opens_clipboard,
            is_test,
            ignored,
        });
    }
}

impl<'ast> syn::visit::Visit<'ast> for TestFns<'_> {
    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        self.add(&function.attrs, &function.sig.ident, &function.block);
    }

    fn visit_item_impl(&mut self, block: &'ast syn::ItemImpl) {
        if let syn::Type::Path(of) = &*block.self_ty {
            self.of = of.path.segments.last().map(|segment| segment.ident.to_string());
        }
        syn::visit::visit_item_impl(self, block);
        self.of = None;
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        self.add(&function.attrs, &function.sig.ident, &function.block);
    }
}

#[test]
fn no_test_sends_real_input_unless_it_is_asked_for() {
    let (found, bad) = input_violations(&repository());
    assert!(found > 10, "only {found} tests that send input found: the walk misses them");
    assert!(
        bad.is_empty(),
        "mark each `#[ignore = \"…: run it on a desktop of its own; CI runs it with --ignored\"]`: \
         {bad:#?}"
    );
}

// ---- No test opens a person's clipboard unless it is asked for ---------------

/// How the reason begins for which a test of the clipboard is ignored. Who runs
/// the ignored tests on a desktop in use finds by it the ones to leave out.
const OPENS_CLIPBOARD: &str = "opens the clipboard";

/// What opens it: a field does when it is sent one of the messages.
const CLIPBOARD_OPENERS: [&str; 7] = [
    "Clipboard",
    "WM_COPY",
    "WM_CUT",
    "WM_PASTE",
    "WindowsClipboard",
    "read_text_now",
    "write_text_now",
];

/// How many functions of the Windows backend take the lock of the clipboard's
/// tests or are a test that opens it, and each that is not ignored for
/// [`OPENS_CLIPBOARD`]. A function that takes the lock and is no test counts
/// too: the test it takes it for would go unseen. (A driver that opens the
/// clipboard of a window station it makes itself takes no lock. A test that has
/// Ctrl+C or Ctrl+V pressed, and nothing else of these, goes unseen.)
fn clipboard_violations(root: &Path) -> (usize, Vec<String>) {
    let mut takers = windows_functions(root, |_| true);
    takers.retain(|function| function.opens_clipboard);
    let marked = |why: &String| why.starts_with(OPENS_CLIPBOARD);
    let bad = takers
        .iter()
        .filter(|function| !function.ignored.as_ref().is_some_and(marked))
        .map(|function| format!("`{}` opens the clipboard, at {}", function.name, function.at))
        .collect();
    (takers.len(), bad)
}

#[test]
fn no_test_opens_the_clipboard_unless_it_is_asked_for() {
    let (found, bad) = clipboard_violations(&repository());
    assert!(found >= 5, "only {found} tests of the clipboard found: the walk misses them");
    assert!(
        bad.is_empty(),
        "take the lock in the test itself, and mark it `#[ignore = \"{OPENS_CLIPBOARD}, …: run it \
         in a window station of its own; CI runs it with --ignored\"]`: {bad:#?}"
    );
}

/// What writes the system's clipboard on Linux or in a browser: with the
/// spaces between tokens left out, as rustfmt breaks lines.
const WRITES_CLIPBOARD: [&str; 5] = [
    ".clipboard().set_",
    "LinuxClipboard.write_text(",
    "services::all(&Desktop",
    "\"clipboardReadWrite\"",
    "\"clipboardSanitizedWrite\"",
];

/// What a test asks before it does: the switch, or a private X server.
const ASKS_FIRST: [&str; 2] = ["clipboard_or_skip(", "\"RUSTNATIVE_PRIVATE_X\""];

/// How many tests outside the Windows backend write the system's clipboard
/// themselves, and each that does not ask first. (One that does it through a
/// function, or a driver, goes unseen, and so does one that clicks what copies
/// on a page and grants it nothing.)
fn clipboard_writers(root: &Path) -> (usize, Vec<String>) {
    struct Tests(Vec<(String, usize, String)>);
    impl<'ast> syn::visit::Visit<'ast> for Tests {
        fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
            // `#[tokio::test]` too.
            let is_test = |attr: &Attribute| {
                attr.path().segments.last().is_some_and(|last| last.ident == "test")
            };
            if function.attrs.iter().any(is_test) {
                let mut body = function.block.to_token_stream().to_string();
                body.retain(|c| !c.is_whitespace());
                let name = &function.sig.ident;
                self.0.push((name.to_string(), name.span().start().line, body));
            }
        }
    }
    let (mut found, mut bad) = (0, Vec::new());
    for path in rust_files(&root.join("crates")) {
        let text = std::fs::read_to_string(&path).unwrap();
        // The canary's files, seen from the repository, are no tests of it;
        // those of the Windows backend have the check above.
        let other = path.strip_prefix(root).unwrap().components().any(|part| {
            ["architecture-canary", "rustnative-windows"]
                .map(Some)
                .contains(&part.as_os_str().to_str())
        });
        if other || !text.to_lowercase().contains("clipboard") {
            continue;
        }
        let mut tests = Tests(Vec::new());
        syn::visit::visit_file(&mut tests, &syn::parse_file(&text).unwrap());
        for (name, line, body) in tests.0 {
            if WRITES_CLIPBOARD.iter().any(|write| body.contains(write)) {
                found += 1;
                if !ASKS_FIRST.iter().any(|ask| body.contains(ask)) {
                    let at = located(root, &path, line);
                    bad.push(format!("`{name}` writes the clipboard, at {at}"));
                }
            }
        }
    }
    (found, bad)
}

#[test]
fn no_test_writes_the_clipboard_unless_it_is_asked_to() {
    let (found, bad) = clipboard_writers(&repository());
    assert!(found >= 5, "only {found} tests that write the clipboard found: the walk misses them");
    assert!(
        bad.is_empty(),
        "skip it, or the part that does, unless RUSTNATIVE_CLIPBOARD_TESTS is 1 \
         (`clipboard_or_skip`): {bad:#?}"
    );
    // Without it they would all be skipped, and CI be green.
    for workflow in ["ci.yml", "nightly.yml", "mutants.yml"] {
        let text = std::fs::read_to_string(repository().join(".github/workflows").join(workflow));
        let sets = text.unwrap().contains("\n  RUSTNATIVE_CLIPBOARD_TESTS: \"1\"\n");
        assert!(sets, "{workflow} sets RUSTNATIVE_CLIPBOARD_TESTS for all its jobs");
    }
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
        &[
            "must not depend on windows-sys",
            "libc beyond Unix",
            "rustnative-file-access beyond Windows",
        ],
    );
    expect(
        "the core's own calls",
        &core_calls_violations(&meta),
        &["for the core alone, not \"rustnative-linux\""],
    );
    expect(
        "backend dependencies",
        &backend_dependency_violations(&meta, &["rustnative-windows", "rustnative-linux"]),
        &["rustnative-windows must not depend on rustnative-linux"],
    );
    expect(
        "the core's source",
        &core_cfg_violations(&root).1,
        &["low.rs:3:", "low.rs:5:", "low.rs:9:", "low.rs:24:"],
    );
    let below = |line: usize, target: &str| {
        format!(
            "`low` refers to `{target}`, below it in the module map, at \
             crates/rustnative-core/src/low.rs:{line}"
        )
    };
    let glob = |line: usize| {
        format!(
            "`low` glob-imports the crate root, which hides what it refers to, at \
             crates/rustnative-core/src/low.rs:{line}"
        )
    };
    let layering = [
        "the module map does not list `unlisted`".to_owned(),
        below(2, "high"),
        below(7, "high"),
        below(8, "fs"),
        below(8, "high"),
        below(21, "high"),
        below(34, "high"),
        below(36, "high"),
        below(44, "high"),
        below(48, "high"),
        below(50, "fs"),
        glob(54),
        glob(56),
    ];
    expect(
        "the module map",
        &layering_violations(&root),
        &layering.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    expect(
        "the layering ratchet",
        &layering_ratchet(&root),
        &[
            "the module map does not list `unlisted`",
            // The places sort as strings.
            "new reference down the module map: low -> fs (at crates/rustnative-core/src/low.rs:50, \
             crates/rustnative-core/src/low.rs:8)",
            "low -> gone no longer occurs",
            "glob-imports the crate root, which hides what it refers to, at \
             crates/rustnative-core/src/low.rs:54",
            "glob-imports the crate root, which hides what it refers to, at \
             crates/rustnative-core/src/low.rs:56",
        ],
    );
    expect(
        "ownership modules",
        &ownership_violations(&root, &[("rustnative-windows", &["windows_sys"], &["native"])]),
        &["stray.rs:2", "stray.rs:5"],
    );
    let known = [
        ("crates/rustnative-linux/src/caller.rs", 1, places::Carries::Not("one is known")),
        ("crates/rustnative-linux/src/gone.rs", 1, places::Carries::Login(&["gone"])),
    ];
    expect(
        "the ways out",
        &way_out_violations(&root, &known),
        &[
            "caller.rs makes requests or connections at [1, 2, 3, 4], and 1 are known",
            "gone.rs is no more",
        ],
    );
    expect("examples", &example_violations(&root).1, &["main.rs:3", "main.rs:7", "main.rs:8"]);
    expect(
        "real input",
        &input_violations(&root).1,
        &[
            "`it_asks_through_a_function` may",
            "`it_moves_the_cursor` may",
            "`it_asks_in_a_macro` may",
            "`it_scrolls` may",
            "`it_closes` may",
            "`it_moves` may",
            "`it_resizes` may",
        ],
    );
    expect(
        "the clipboard",
        &clipboard_violations(&root).1,
        &[
            "`it_reads` opens",
            "`it_writes_slowly` opens",
            "`held` opens",
            "`it_copies` opens",
            "`it_holds_it` opens",
        ],
    );
    expect(
        "the clipboard on Linux and in a browser",
        &clipboard_writers(&root).1,
        &["`it_copies_on_gtk` writes", "`it_copies_in_a_browser` writes"],
    );
}

// ---- L0-F4: one reading of a rectangle's extent -----------------------------

/// Whether `expr` reads a `width` or `height` field, through parentheses,
/// references, and casts: a rectangle's extent as the source spells it.
fn is_extent(expr: &syn::Expr) -> bool {
    use syn::Expr as E;
    match expr {
        E::Field(field) => {
            matches!(&field.member, syn::Member::Named(name) if name == "width" || name == "height")
        }
        E::Paren(inner) => is_extent(&inner.expr),
        E::Group(inner) => is_extent(&inner.expr),
        E::Reference(inner) => is_extent(&inner.expr),
        E::Cast(inner) => is_extent(&inner.expr),
        _ => false,
    }
}

/// Whether `path` names `item` of a number type: `u32::default`,
/// `<u32 as Default>::default`. A `Default::default` that leaves the type to
/// where it stands does: beside an extent, that is the extent's.
fn of_a_number(path: &syn::Expr, item: &str, unsigned: bool) -> bool {
    let syn::Expr::Path(path) = path else { return false };
    let mut names = path.path.segments.iter().rev().map(|segment| segment.ident.to_string());
    if names.next().as_deref() != Some(item) {
        return false;
    }
    let owner = match path.qself.as_ref().map(|of| &*of.ty) {
        Some(syn::Type::Path(of)) => of.path.segments.last().map(|last| last.ident.to_string()),
        Some(syn::Type::Infer(_)) => return true,
        Some(_) => None,
        None => names.next(),
    };
    let Some(owner) = owner else { return false };
    let (sign, bits) = owner.split_at_checked(1).unwrap_or_default();
    path.qself.is_none() && owner == "Default"
        || (sign == "u" || !unsigned && matches!(sign, "i" | "f"))
            && matches!(bits, "8" | "16" | "32" | "64" | "128" | "size")
}

/// `0`, however written: `{ 0 }`, `u32::MIN`, or the zero `i32::default()`
/// makes. The default of anything but a number is no zero.
fn is_zero(expr: &syn::Expr) -> bool {
    use syn::Expr as E;
    match expr {
        E::Lit(syn::ExprLit { lit: syn::Lit::Int(int), .. }) => int.base10_digits() == "0",
        E::Call(call) => call.args.is_empty() && of_a_number(&call.func, "default", false),
        E::Path(_) => of_a_number(expr, "MIN", true),
        E::Block(inner) => {
            matches!(inner.block.stmts.as_slice(), [syn::Stmt::Expr(value, None)] if is_zero(value))
        }
        E::Paren(inner) => is_zero(&inner.expr),
        E::Group(inner) => is_zero(&inner.expr),
        _ => false,
    }
}

/// The last segment of a called path: `max` in `std::cmp::max(..)`.
fn called_name(func: &syn::Expr) -> Option<String> {
    match func {
        syn::Expr::Path(path) => path.path.segments.last().map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

/// Whether `max`/`clamp` over `operands` (a method's receiver first) bounds
/// an extent below at zero: `x.width.max(0)`, `0.max(x.width)`,
/// `max(x.width, 0)`, `x.width.clamp(0, ..)`.
fn clamps_at_zero(name: &str, operands: &[&syn::Expr]) -> bool {
    match (name, operands) {
        ("max", [a, b]) => is_extent(a) && is_zero(b) || is_zero(a) && is_extent(b),
        ("clamp", [value, low, _]) => is_extent(value) && is_zero(low),
        _ => false,
    }
}

/// Whether `expr` converts an extent fallibly to an unsigned size:
/// `u32::try_from(x.width)` (any unsigned target), or `x.width.try_into()`,
/// whose target the source does not name, or either with `.ok()` or
/// `.map(..)` after it. `i32::try_from(size.width)` reads an unsigned `Size`
/// into layout's `i32`, which is not this clamp.
fn converts_extent(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Call(call) => {
            let syn::Expr::Path(func) = &*call.func else { return false };
            let mut segments = func.path.segments.iter().rev().map(|s| s.ident.to_string());
            segments.next().as_deref() == Some("try_from")
                && matches!(
                    segments.next().as_deref(),
                    Some("u8" | "u16" | "u32" | "u64" | "u128" | "usize")
                )
                && call.args.len() == 1
                && is_extent(&call.args[0])
        }
        syn::Expr::MethodCall(call) if call.args.is_empty() => {
            call.method == "try_into" && is_extent(&call.receiver)
                || call.method == "ok" && converts_extent(&call.receiver)
        }
        syn::Expr::MethodCall(call) => call.method == "map" && converts_extent(&call.receiver),
        _ => false,
    }
}

/// Whether `method` with `args` reads a failure as zero: `unwrap_or(0)`,
/// `unwrap_or_default()`, `unwrap_or_else(|_| 0)`, `map_or(0, ..)`,
/// `map_or_else(u32::default, ..)`.
fn fails_as_zero(method: &str, args: &Punctuated<syn::Expr, Token![,]>) -> bool {
    match (method, args.first()) {
        ("unwrap_or_default", None) => true,
        ("unwrap_or" | "map_or", Some(zero)) => is_zero(zero),
        ("unwrap_or_else" | "map_or_else", Some(otherwise)) => match otherwise {
            syn::Expr::Closure(otherwise) => is_zero(&otherwise.body),
            named => of_a_number(named, "default", false),
        },
        _ => false,
    }
}

/// Whether `expr` is one of the hand clamps L0-F4 removed.
///
/// Out of its reach, as they take following a value from one expression to
/// another: a clamp written as a branch (`if rect.width < 0 { 0 } else { .. }`,
/// or a `match` on the conversion), and one of an extent first bound to a name
/// (`let Rect { width, .. } = rect; width.max(0)`).
fn clamps_extent_by_hand(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::MethodCall(call) => {
            let method = call.method.to_string();
            let operands: Vec<&syn::Expr> =
                std::iter::once(&*call.receiver).chain(&call.args).collect();
            clamps_at_zero(&method, &operands)
                // A failed conversion read as zero is the same clamp.
                || fails_as_zero(&method, &call.args) && converts_extent(&call.receiver)
        }
        syn::Expr::Call(call) => match called_name(&call.func).as_deref() {
            Some("dimension_to_u32") => call.args.len() == 1 && is_extent(&call.args[0]),
            Some(name) => clamps_at_zero(name, &call.args.iter().collect::<Vec<_>>()),
            None => false,
        },
        _ => false,
    }
}

/// Collects the line of every hand clamp, in macro arguments too.
#[derive(Default)]
struct HandClamps {
    lines: Vec<usize>,
}

impl VisitMut for HandClamps {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        if clamps_extent_by_hand(expr) {
            self.lines.push(syn::spanned::Spanned::span(expr).start().line);
        }
        visit_mut::visit_expr_mut(self, expr);
    }
    fn visit_macro_mut(&mut self, mac: &mut syn::Macro) {
        // `format!`, `assert!`, `vec!` and the like take expressions; a
        // macro whose arguments are not expressions is skipped.
        if let Ok(arguments) =
            mac.parse_body_with(Punctuated::<syn::Expr, Token![,]>::parse_terminated)
        {
            for mut argument in arguments {
                self.visit_expr_mut(&mut argument);
            }
        }
    }
}

/// The places in `source` that turn a `Rect`'s signed extent into a size by
/// hand, each as `(line number, line)`. `Rect::size` is the one place that
/// reads a negative extent (as empty); code that clamps on its own is the
/// copy L0-F4 removed. The source is read as parsed Rust with its test-only
/// items dropped, so a clamp split across lines or spelled as `max(x, 0)`,
/// `clamp(0, ..)` or `try_from(..).unwrap_or(0)` is found.
fn hand_clamped_extents(source: &Source) -> Vec<(usize, String)> {
    // Parsed again from the text: a file's printed tokens do not always
    // parse back (`sources` keeps tokens, which the other checks scan).
    let mut file = syn::parse_file(&source.text).unwrap();
    StripTests::default().visit_file_mut(&mut file);
    let mut clamps = HandClamps::default();
    clamps.visit_file_mut(&mut file);
    clamps.lines.sort_unstable();
    clamps.lines.dedup();
    clamps.lines.into_iter().map(|line| (line, source.line(line).to_owned())).collect()
}

/// `text` as `sources` reads a file: parsed, with its test-only items dropped.
fn source_of(text: &str) -> Source {
    let mut file = syn::parse_file(text).unwrap();
    StripTests::default().visit_file_mut(&mut file);
    Source { path: PathBuf::new(), tokens: file.into_token_stream(), text: text.to_owned() }
}

/// Every spelling of the clamp the U30 re-review found the text match
/// missing, and those its re-review 2 found missing after it (lines 25 to 29)
/// and U51k's after that (32 to 37, and 40 to 43 with a default whose type is
/// not in its path), beside the ones it found, and reads that are not a clamp
/// of an extent (lines 18 to 24, 30, 31, 38, 39 and 44) or are test-only (48).
const CLAMP_SPELLINGS: &str = r#"fn f(rect: Rect, client: RECT, total: i32) {
    let a = rect.width.max(0);
    let b = Size::new(dimension_to_u32(rect.height), 0);
    let c = max(rect.width, 0);
    let d = rect.width.clamp(0, i32::MAX);
    let e = u32::try_from(rect.width).unwrap_or(0);
    let f = rect
        .height
        .max(0);
    let g = rect.width .max(0);
    let h = std::cmp::max(0, rect.height);
    let i = i32::max(rect.width, 0);
    let j = (rect.height as i64).max(0);
    let k = 0.max(rect.width);
    let l = rect.width.try_into().unwrap_or(0);
    let m = u32::try_from(rect.height).unwrap_or_default();
    let u = vec![format!("{}", rect.width.max(0))];
    let n = rect.size();
    let o = dimension_to_u32(client.right - client.left);
    let p = rect.width.saturating_sub(4).max(0);
    let q = total.max(rect.width);
    let r = rect.width.max(1);
    let s = u32::try_from(width).unwrap_or(0);
    let t = i32::try_from(size.height).unwrap_or(0);
    let v = u32::try_from(rect.width).ok().unwrap_or(0);
    let w = u32::try_from(rect.width).unwrap_or_else(|_| 0);
    let x = u32::try_from(rect.height).map_or(0, |height| height + 1);
    let y = rect.width.max(i32::default());
    let z = rect.height.try_into().ok().unwrap_or_default();
    let aa = u32::try_from(rect.width).unwrap_or_else(|_| 1);
    let ab = u32::try_from(rect.width).ok().map_or(1, |width| width);
    let ac = u32::try_from(rect.width).unwrap_or_else(|_| { 0 });
    let ad = u32::try_from(rect.width).map_or_else(|_| 0, |width| width + 1);
    let ae = u32::try_from(rect.width).ok().unwrap_or_else(u32::default);
    let af = u32::try_from(rect.width).map(|width| width + 1).unwrap_or(0);
    let ag = u32::try_from(rect.width).unwrap_or(u32::MIN);
    let ah = rect.width.max({ 0 });
    let ai = rect.width.max(Margin::default());
    let aj = rect.width.max(i32::MIN);
    let ak = rect.width.max(Default::default());
    let al = u32::try_from(rect.width).unwrap_or_else(Default::default);
    let am = rect.width.max(<i32 as Default>::default());
    let an = rect.width.max(<_>::default());
    let ao = rect.width.max(<Margin as Default>::default());
}
#[cfg(test)]
mod tests {
    fn t(rect: Rect) -> i32 { rect.width.max(0) }
}"#;

#[test]
fn hand_clamped_extents_are_found() {
    let found = hand_clamped_extents(&source_of(CLAMP_SPELLINGS));
    assert_eq!(
        found.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
        [
            2, 3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 15, 16, 17, 25, 26, 27, 28, 29, 32, 33, 34, 35,
            36, 37, 40, 41, 42, 43
        ]
    );
}

#[test]
fn nothing_clamps_a_rectangles_extent_by_hand() {
    let root = repository();
    let mut bad = Vec::new();
    let mut scanned = 0;
    for krate in BACKENDS.iter().chain(&["rustnative-headless", "rustnative-core"]) {
        for source in sources(&root.join("crates").join(krate).join("src")) {
            scanned += 1;
            for (line, text) in hand_clamped_extents(&source) {
                bad.push(format!("{}: {text}", located(&root, &source.path, line)));
            }
        }
    }
    assert!(scanned > 200, "only {scanned} files scanned: the walk is looking in the wrong place");
    assert!(bad.is_empty(), "read the extent through `Rect::size` instead:\n{}", bad.join("\n"));
}
