//! `rustnative upgrade` (`PLAN.md` Milestone 52, `C57-2`): the codemods
//! that carry an application across a breaking change, so the stability
//! policy (`docs/policy/stability.md`) is kept by tooling rather than by
//! the application's authors.
//!
//! A codemod is a syntax-aware rewrite: it parses each `.rs` and `.rsx`
//! file, markup and macro bodies included, finds exactly the constructs a
//! change affected, and edits those spans in place — the rest of the file,
//! its formatting and comments, is left byte for byte. A type is the
//! framework's because the file says so (its path, or what the scope it is in
//! imports or defines), not because of its name. What a codemod cannot rewrite with certainty it
//! reports with its position instead of guessing.
//!
//! What no codemod does is in one table ([`breaks`]): each place that the text
//! of the project shows is reported with what to do there, and what it cannot
//! show is listed for a person to look at.

mod breaks;
mod run_application;
mod search;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use rustnative_core::package::version_matches;
use syn::visit::Visit;

use crate::error::{Error, Result};
use crate::files::with_extension;
use crate::rust_source::{Source, macro_body};

/// One breaking change and its rewrite.
pub struct Codemod {
    /// The release that made the change.
    pub release: &'static str,
    /// What changed.
    pub summary: &'static str,
    /// The rewrite: of a file's text, given its path and the crate's
    /// source folder.
    pub rewrite: fn(&str, &Path, &Path) -> Rewrite,
}

/// What a codemod did to one file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rewrite {
    /// The new text (unchanged when nothing applied).
    pub text: String,
    /// Edits made, counted as they are applied.
    pub edits: usize,
    /// Places it could not rewrite with certainty: line (1-based), column
    /// (0-based), why.
    pub manual: Vec<(usize, usize, String)>,
}

/// How a codemod begins what it says of a file that is no Rust.
const NOT_READ: &str = "the file does not parse";

/// Every codemod, oldest first.
pub const CODEMODS: &[Codemod] = &[
    Codemod {
        release: "0.1.0",
        summary: "EdgeInsets' physical `left`/`right` became logical `start`/`end` (Milestone 39)",
        rewrite: logical_insets,
    },
    Codemod {
        release: "0.1.0",
        summary: "`run` takes the application itself, and an application's id is checked",
        rewrite: run_application::run_application,
    },
];

/// Byte offset of a line/column position (proc-macro2 columns count
/// characters).
fn offset(text: &str, line: usize, column: usize) -> usize {
    let start: usize = text.split_inclusive('\n').take(line.saturating_sub(1)).map(str::len).sum();
    let rest = text.get(start..).unwrap_or_default();
    start + rest.char_indices().nth(column).map_or(rest.len(), |(at, _)| at)
}

/// The type the change is about.
const INSETS: &str = "EdgeInsets";

/// Whether the crate `name` is the framework's own.
fn is_framework(name: &str) -> bool {
    name == "rustnative" || name.starts_with("rustnative_")
}

/// Whose `EdgeInsets` a path names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// The framework's.
    Framework,
    /// The application's own, or not an `EdgeInsets` at all.
    Other,
    /// This file does not say: it may be the framework's, re-exported.
    Unknown,
}

/// What one name means in a scope, as far as the file says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Meaning {
    /// The framework's `EdgeInsets`.
    Insets,
    /// It may be that: an `EdgeInsets` from elsewhere, or a name with more
    /// than one meaning here (under a `cfg`).
    Unsure,
    /// Something this file defines.
    Own,
    /// A module of this file that defines an `EdgeInsets` of its own.
    Defining,
    /// Something else, imported from this crate.
    From(String),
}

/// What the names in one scope (a module, or a block) mean.
#[derive(Debug, Clone, Default)]
struct Names {
    known: BTreeMap<String, Meaning>,
    /// Whether it imports everything from a module of the framework's.
    glob: bool,
    /// Whether it imports everything from somewhere this file does not show.
    others: bool,
    /// Whether it imports everything from the module around it.
    inherits: bool,
}

impl Names {
    fn of<'a>(items: impl Iterator<Item = &'a syn::Item> + Clone) -> Self {
        let mut names = Self::default();
        for item in items.clone() {
            match item {
                syn::Item::Use(import) => names.import(&import.tree, &mut Vec::new()),
                syn::Item::ExternCrate(item) => {
                    let shown = item.rename.as_ref().map_or(&item.ident, |(_, shown)| shown);
                    names.know(shown.to_string(), Meaning::From(item.ident.to_string()));
                }
                syn::Item::Struct(item) => names.know(item.ident.to_string(), Meaning::Own),
                syn::Item::Enum(item) => names.know(item.ident.to_string(), Meaning::Own),
                syn::Item::Union(item) => names.know(item.ident.to_string(), Meaning::Own),
                syn::Item::Trait(item) => names.know(item.ident.to_string(), Meaning::Own),
                syn::Item::Mod(item) => {
                    let inner = item.content.as_ref().map(|(_, items)| Self::of(items.iter()));
                    let defines =
                        inner.is_some_and(|it| it.known.get(INSETS) == Some(&Meaning::Own));
                    let meaning = if defines { Meaning::Defining } else { Meaning::Own };
                    names.know(item.ident.to_string(), meaning);
                }
                _ => {}
            }
        }
        // After the imports, which an alias can come before.
        for item in items {
            if let syn::Item::Type(alias) = item {
                let whose = match &*alias.ty {
                    syn::Type::Path(path) => names.whose(&segments(&path.path)),
                    _ => Whose::Other,
                };
                let meaning = match whose {
                    Whose::Framework => Meaning::Insets,
                    Whose::Unknown => Meaning::Unsure,
                    Whose::Other => Meaning::Own,
                };
                names.know(alias.ident.to_string(), meaning);
            }
        }
        names
    }

    fn know(&mut self, name: String, meaning: Meaning) {
        self.known
            .entry(name)
            .and_modify(|known| {
                if *known != meaning {
                    *known = Meaning::Unsure;
                }
            })
            .or_insert(meaning);
    }

    /// These, in a module whose `use super::*` is of `outer`: what a module
    /// names itself goes before what a glob brings.
    fn inheriting(mut self, outer: &Self) -> Self {
        for (name, meaning) in &outer.known {
            self.known.entry(name.clone()).or_insert_with(|| meaning.clone());
        }
        self.glob |= outer.glob;
        self.others |= outer.others;
        self
    }

    /// These, in a block inside `outer`, all of whose names it sees.
    fn within(mut self, outer: &Self) -> Self {
        // What a glob of the block's own brings goes before what is outside,
        // and this file does not say whether it brings an `EdgeInsets`.
        self.others |= self.inherits;
        let shadowed = match outer.known.get(INSETS) {
            None => false,
            Some(Meaning::Insets) => self.others,
            Some(_) => self.others || self.glob,
        };
        if shadowed {
            self.known.entry(INSETS.to_owned()).or_insert(Meaning::Unsure);
        }
        self.inheriting(outer)
    }

    fn import(&mut self, tree: &syn::UseTree, before: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(path) => {
                before.push(path.ident.to_string());
                self.import(&path.tree, before);
                before.pop();
            }
            syn::UseTree::Name(name) => {
                self.imported(&name.ident.to_string(), &name.ident.to_string(), before);
            }
            syn::UseTree::Rename(name) => {
                self.imported(&name.ident.to_string(), &name.rename.to_string(), before);
            }
            syn::UseTree::Glob(_) => match before.first().map(String::as_str) {
                Some(name) if is_framework(name) => self.glob = true,
                Some("std" | "core" | "alloc") => {}
                Some("super") if before.len() == 1 => self.inherits = true,
                _ => self.others = true,
            },
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.import(tree, before);
                }
            }
        }
    }

    /// `use before::name as shown;`
    fn imported(&mut self, name: &str, shown: &str, before: &[String]) {
        let from = before.first().map_or(name, String::as_str);
        // `use a::b::{self}` is `b`.
        let shown =
            if shown == "self" { before.last().map_or(from, String::as_str) } else { shown };
        let meaning = match (name == INSETS, is_framework(from)) {
            (true, true) => Meaning::Insets,
            // Its definition is elsewhere: it may be the framework's, passed on.
            (true, false) => Meaning::Unsure,
            (false, _) => Meaning::From(from.to_owned()),
        };
        self.know(shown.to_owned(), meaning);
    }

    /// Whose type `path` names here. Of a name that may be the framework's
    /// and may not, `Unknown`.
    fn whose(&self, path: &[String]) -> Whose {
        let (Some(first), Some(last)) = (path.first(), path.last()) else { return Whose::Other };
        let meaning = self.known.get(first);
        if path.len() == 1 {
            return match meaning {
                Some(Meaning::Insets) => Whose::Framework,
                Some(Meaning::Unsure) => Whose::Unknown,
                Some(Meaning::From(_)) | None if last == INSETS => {
                    // From a glob, if there is only one it can be from.
                    let sure = meaning.is_none() && self.glob && !self.others;
                    if sure { Whose::Framework } else { Whose::Unknown }
                }
                _ => Whose::Other,
            };
        }
        if last != INSETS {
            return Whose::Other;
        }
        match meaning {
            Some(Meaning::Defining) if path.len() == 2 => Whose::Other,
            Some(Meaning::From(from)) if is_framework(from) => Whose::Framework,
            None if is_framework(first) => Whose::Framework,
            _ => Whose::Unknown,
        }
    }
}

/// The items among a block's statements.
fn items(statements: &[syn::Stmt]) -> impl Iterator<Item = &syn::Item> + Clone {
    statements.iter().filter_map(|statement| match statement {
        syn::Stmt::Item(item) => Some(item),
        _ => None,
    })
}

fn segments(path: &syn::Path) -> Vec<String> {
    path.segments.iter().map(|segment| segment.ident.to_string()).collect()
}

/// The new name of one of the two renamed fields.
fn renamed(field: &str) -> Option<(&'static str, &'static str)> {
    match field {
        "left" => Some(("left", "start")),
        "right" => Some(("right", "end")),
        _ => None,
    }
}

#[derive(Default)]
struct Insets {
    names: Names,
    /// (line, column, old, new) of each field name to rename.
    renames: BTreeSet<(usize, usize, &'static str, &'static str)>,
    manual: Vec<(usize, usize, String)>,
}

impl Insets {
    fn report(&mut self, at: proc_macro2::Span, why: String) {
        let start = at.start();
        self.manual.push((start.line, start.column, why));
    }

    /// A macro whose body is not Rust that can be read: every renamed name
    /// in it, when it mentions the type.
    fn report_unread(&mut self, mac: &syn::Macro) {
        let mut idents = Vec::new();
        let mut pending: Vec<TokenStream> = vec![mac.tokens.clone()];
        while let Some(tokens) = pending.pop() {
            for token in tokens {
                match token {
                    TokenTree::Group(group) => pending.push(group.stream()),
                    TokenTree::Ident(ident) => idents.push(ident),
                    _ => {}
                }
            }
        }
        let may_be = |ident: &proc_macro2::Ident| {
            let meaning = self.names.known.get(&ident.to_string());
            *ident == INSETS || matches!(meaning, Some(Meaning::Insets | Meaning::Unsure))
        };
        if !idents.iter().any(may_be) {
            return;
        }
        let name = segments(&mac.path).join("::");
        for ident in idents {
            if let Some((old, new)) = renamed(&ident.to_string()) {
                self.report(
                    ident.span(),
                    format!("`{old}` inside `{name}!`: if this is EdgeInsets', it is now `{new}`"),
                );
            }
        }
    }
}

impl<'ast> Visit<'ast> for Insets {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let Some((_, items)) = &node.content else { return };
        let mut inner = Names::of(items.iter());
        if inner.inherits {
            inner = inner.inheriting(&self.names);
        }
        let outer = std::mem::replace(&mut self.names, inner);
        syn::visit::visit_item_mod(self, node);
        self.names = outer;
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        // A block's own items and imports, for as long as it lasts.
        let inner = Names::of(items(&node.stmts)).within(&self.names);
        let outer = std::mem::replace(&mut self.names, inner);
        syn::visit::visit_block(self, node);
        self.names = outer;
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        let whose = self.names.whose(&segments(&node.path));
        for field in &node.fields {
            let syn::Member::Named(name) = &field.member else { continue };
            let Some((old, new)) = renamed(&name.to_string()) else { continue };
            match whose {
                Whose::Framework => {
                    // `EdgeInsets { left, .. }` shorthand: the variable
                    // keeps its name, so write it out.
                    let new = match (field.colon_token, new) {
                        (Some(_), new) => new,
                        (None, "start") => "start: left",
                        (None, _) => "end: right",
                    };
                    let start = name.span().start();
                    self.renames.insert((start.line, start.column, old, new));
                }
                Whose::Unknown => self.report(
                    name.span(),
                    format!("if this `EdgeInsets` is the framework's, `{old}` is now `{new}`"),
                ),
                Whose::Other => {}
            }
        }
        syn::visit::visit_expr_struct(self, node);
    }

    fn visit_pat_struct(&mut self, node: &'ast syn::PatStruct) {
        if self.names.whose(&segments(&node.path)) != Whose::Other {
            for field in &node.fields {
                let syn::Member::Named(name) = &field.member else { continue };
                if let Some((old, new)) = renamed(&name.to_string()) {
                    self.report(
                        name.span(),
                        format!("a pattern binds EdgeInsets' `{old}`; bind `{new}`"),
                    );
                }
            }
        }
        syn::visit::visit_pat_struct(self, node);
    }

    fn visit_expr_field(&mut self, node: &'ast syn::ExprField) {
        // `.left` on an unknown type may not be EdgeInsets: reported, not
        // rewritten, unless the receiver is plainly an `EdgeInsets` value.
        if let syn::Member::Named(name) = &node.member
            && let Some((old, new)) = renamed(&name.to_string())
        {
            let whose = match &*node.base {
                // `EdgeInsets::all(2).left`
                syn::Expr::Call(call) => match &*call.func {
                    syn::Expr::Path(path) => {
                        let mut path = segments(&path.path);
                        path.pop();
                        match self.names.whose(&path) {
                            Whose::Framework => Whose::Framework,
                            _ => Whose::Unknown,
                        }
                    }
                    _ => Whose::Unknown,
                },
                syn::Expr::Struct(value) => self.names.whose(&segments(&value.path)),
                _ => Whose::Unknown,
            };
            let start = name.span().start();
            match whose {
                Whose::Framework => {
                    self.renames.insert((start.line, start.column, old, new));
                }
                Whose::Unknown => self.report(
                    name.span(),
                    format!("`.{old}`: if this is EdgeInsets, it is now `.{new}`"),
                ),
                Whose::Other => {}
            }
        }
        syn::visit::visit_expr_field(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let Some(statements) = macro_body(node) else {
            self.report_unread(node);
            return;
        };
        // Parsed here, so it does not live as long as the file: read by a
        // visitor of its own.
        let names = Names::of(items(&statements)).within(&self.names);
        let mut inner = Self { names, ..Self::default() };
        for statement in &statements {
            inner.visit_stmt(statement);
        }
        self.renames.append(&mut inner.renames);
        self.manual.append(&mut inner.manual);
    }
}

/// The 0.1.0 codemod.
fn logical_insets(text: &str, path: &Path, src_root: &Path) -> Rewrite {
    let unchanged = |line: usize, why: String| Rewrite {
        text: text.to_owned(),
        edits: 0,
        manual: vec![(line, 0, why)],
    };
    if !text.contains(INSETS) {
        return Rewrite { text: text.to_owned(), ..Rewrite::default() };
    }
    let source = match Source::read(text, path, src_root) {
        Ok(source) => source,
        Err((line, why)) => {
            return unchanged(line, format!("{NOT_READ} ({why}); nothing was changed"));
        }
    };
    let file = match syn::parse_file(&source.code) {
        Ok(file) => file,
        Err(error) => {
            let line = error.span().start().line;
            return unchanged(line, format!("{NOT_READ} ({error}); nothing was changed"));
        }
    };
    let mut names = Names::of(file.items.iter());
    // The module around the file is in another one.
    names.others |= names.inherits;
    let mut visitor = Insets { names, ..Insets::default() };
    visitor.visit_file(&file);

    let mut manual = visitor.manual;
    for (line, column, _) in &mut manual {
        (*line, *column) = source.position(*line, *column);
    }
    let mut edited = text.to_owned();
    let mut edits = 0;
    // From the end, so earlier offsets stay valid.
    for (line, column, old, new) in visitor.renames.into_iter().rev() {
        let (line, column) = source.position(line, column);
        let at = offset(text, line, column);
        if text.get(at..).is_some_and(|rest| rest.starts_with(old)) {
            edited.replace_range(at..at + old.len(), new);
            edits += 1;
        } else {
            manual.push((line, column, format!("`{old}` is now `{new}`")));
        }
    }
    manual.sort();
    Rewrite { text: edited, edits, manual }
}

/// Whether a change of `release` is newer than the version `from`.
fn is_newer(release: &str, from: &str) -> Result<bool> {
    let refused = |_| {
        Error::Usage(format!("cannot upgrade from {from:?}: it is one to three numbers, as 0.1.0"))
    };
    // As a version first: `>{from}` is also a range when `from` is `=0.1` or
    // `0.1, <0.2`.
    version_matches(">=0", from).map_err(refused)?;
    // From 0.1 is from 0.1.0: `>0.1` begins at 0.2.0, and would pass over what
    // changed in 0.1.1.
    let missing = 2_usize.saturating_sub(from.matches('.').count());
    let newer = format!(">{from}{}", ".0".repeat(missing));
    version_matches(&newer, release).map_err(refused)
}

/// The codemods newer than the version `from`.
fn newer_than(from: &str) -> Result<Vec<&'static Codemod>> {
    let mut due = Vec::new();
    for codemod in CODEMODS {
        if is_newer(codemod.release, from)? {
            due.push(codemod);
        }
    }
    Ok(due)
}

/// Runs every codemod newer than `from` over the project's `.rs` and `.rsx`
/// files, and reports what else changed since.
///
/// # Errors
///
/// `from` is not a version, or a file cannot be read or written.
pub fn run(root: &Path, from: &str, dry_run: bool) -> Result<()> {
    let due = newer_than(from)?;
    let table = is_newer(breaks::RELEASE, from)?;
    if due.is_empty() && !table {
        println!("upgrade: nothing to do from {from}");
        return Ok(());
    }
    // Without following links: one to a folder above would never end.
    let mut paths = with_extension(root, "rs")?;
    paths.extend(with_extension(root, "rsx")?);
    paths.sort();
    let mut files = Vec::<(PathBuf, String)>::new();
    for path in paths {
        let text = read(&path)?;
        files.push((path, text));
    }
    let src_root = root.join("src");
    let shown = |path: &Path| path.strip_prefix(root).unwrap_or(path).display().to_string();
    // A file that is no Rust is told once, and not by each that reads it.
    let mut unread = BTreeSet::new();
    for codemod in due {
        println!("upgrade: {} — {}", codemod.release, codemod.summary);
        for (path, text) in &mut files {
            let rewrite = (codemod.rewrite)(text, path, &src_root);
            let name = shown(path);
            for (line, column, why) in &rewrite.manual {
                if why.starts_with(NOT_READ) && !unread.insert(path.clone()) {
                    continue;
                }
                println!("  {name}:{line}:{}: by hand: {why}", column + 1);
            }
            if rewrite.edits > 0 {
                println!(
                    "  {name}: {} edit(s){}",
                    rewrite.edits,
                    if dry_run { " (dry run)" } else { "" }
                );
                if !dry_run {
                    crate::files::write(path, &rewrite.text)?;
                }
                *text = rewrite.text;
            }
        }
    }
    if table {
        let manifests = with_extension(root, "toml")?;
        for path in manifests.into_iter().filter(|path| path.ends_with("Cargo.toml")) {
            let text = read(&path)?;
            files.push((path, text));
        }
        let files = files.iter().map(|(path, text)| (path.as_path(), text.as_str()));
        let mut report = search::search(files, &src_root);
        report.unread.retain(|(path, ..)| !unread.contains(path));
        print!("{}", told(&report, shown));
    }
    Ok(())
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path)
        .map_err(|cause| Error::Io { what: format!("read {}", path.display()), cause })
}

/// What a person is told of a project: each place with what to do there, once
/// for each change, and then what they have to look for themselves.
fn told(report: &search::Report, shown: impl Fn(&Path) -> String) -> String {
    let mut lines = vec![format!(
        "upgrade: {} — what else changed where the project uses it (docs/migration.md has each, \
         under the heading in brackets)",
        breaks::RELEASE
    )];
    for found in &report.found {
        for (index, (path, line, column, what)) in found.places.iter().enumerate() {
            let (name, note) = (shown(path), found.change.note);
            lines.push(if index == 0 {
                format!("  {name}:{line}:{column}: `{what}`: {note} [{}]", found.heading)
            } else {
                format!("  {name}:{line}:{column}: `{what}`: the same")
            });
        }
    }
    for (path, line, why) in &report.unread {
        lines.push(format!("  {}:{line}: not read ({why}): look yourself", shown(path)));
    }
    lines.push(format!("upgrade: {} — look yourself: no text shows these", breaks::RELEASE));
    lines.extend(
        search::unseen().map(|(heading, change)| format!("  - {} [{heading}]", change.note)),
    );
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The corpus: before and after for every construct the codemods
    /// know, and the ones they must leave alone.
    #[test]
    fn the_corpus_upgrades_as_expected() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codemod-corpus");
        let mut checked = 0;
        for entry in std::fs::read_dir(&corpus).expect("the corpus exists").flatten() {
            let case = entry.path();
            let input = std::fs::read_to_string(case.join("input.rs")).expect("input.rs");
            let expected = std::fs::read_to_string(case.join("expected.rs")).expect("expected.rs");
            let mut rewrite = Rewrite { text: input, ..Rewrite::default() };
            for codemod in CODEMODS {
                let next = (codemod.rewrite)(&rewrite.text, &case.join("input.rs"), &case);
                rewrite.text = next.text;
                rewrite.manual.extend(next.manual);
            }
            assert_eq!(rewrite.text, expected, "{}", case.display());
            let manual = std::fs::read_to_string(case.join("manual.txt")).unwrap_or_default();
            assert_eq!(
                rewrite.manual.len(),
                manual.lines().filter(|line| !line.trim().is_empty()).count(),
                "{}",
                case.display()
            );
            assert!(syn::parse_file(&rewrite.text).is_ok(), "the result still parses");
            checked += 1;
        }
        assert!(checked >= 5);
    }

    fn rust(text: &str) -> Rewrite {
        logical_insets(text, Path::new("lib.rs"), Path::new("."))
    }

    #[test]
    fn upgrading_twice_changes_nothing_more() {
        let once = rust(
            "use rustnative_core::EdgeInsets;\n\
             fn f() -> EdgeInsets { EdgeInsets { top: 1, left: 2, bottom: 3, right: 4 } }",
        );
        assert_eq!(once.edits, 2);
        assert_eq!(rust(&once.text), Rewrite { text: once.text.clone(), ..Rewrite::default() });
    }

    // L10-F14: the name alone does not make it the framework's.
    #[test]
    fn a_type_is_rewritten_only_when_the_file_says_it_is_the_framework_s() {
        const VALUE: &str = "EdgeInsets { left: 1, right: 2 }";
        for (imports, value, edits, manual) in [
            ("use rustnative_core::EdgeInsets;", VALUE, 2, 0),
            ("use rustnative_core::layout::*;", VALUE, 2, 0),
            ("use rustnative_core as core;", "core::EdgeInsets { left: 1 }", 1, 0),
            ("use rustnative_core::EdgeInsets as Insets;", "Insets { left: 1 }", 1, 0),
            ("type Insets = rustnative_core::EdgeInsets;", "Insets { left: 1 }", 1, 0),
            ("struct EdgeInsets { left: i32, right: i32 }", VALUE, 0, 0),
            (
                "mod geo { pub struct EdgeInsets { pub left: i32 } }",
                "geo::EdgeInsets { left: 1 }",
                0,
                0,
            ),
            // Its definition is elsewhere: it may be a re-export.
            ("mod geo;", "geo::EdgeInsets { left: 1 }", 0, 1),
            ("use crate::geo::EdgeInsets;", VALUE, 0, 2),
            ("use rustnative_core::*; use crate::geo::EdgeInsets;", VALUE, 0, 2),
        ] {
            let done = rust(&format!("{imports}\nfn f() {{ {value}; }}\n"));
            assert_eq!((done.edits, done.manual.len()), (edits, manual), "{imports} {done:?}");
        }
    }

    // L10-F14: a name means what the nearest scope that has it says, and one
    // that may mean either is left alone and reported.
    #[test]
    fn a_name_means_what_the_nearest_scope_says() {
        const OURS: &str = "use rustnative_core::EdgeInsets;";
        const OWN: &str = "struct EdgeInsets { left: i32 }";
        const VALUE: &str = "fn f() { EdgeInsets { left: 1 }; }";
        for (source, edits, manual) in [
            (format!("{OURS} mod tests {{ use super::*; {VALUE} }}"), 1, 0),
            (format!("{OURS} mod tests {{ use super::*; {OWN} {VALUE} }}"), 0, 0),
            (format!("{OWN} mod tests {{ use super::*; {OURS} {VALUE} }}"), 1, 0),
            (
                format!("{OURS} mod tests {{ use super::*; use crate::geo::EdgeInsets; {VALUE} }}"),
                0,
                1,
            ),
            (
                format!(
                    "{OURS} fn g() {{ use crate::geo::EdgeInsets; EdgeInsets {{ left: 1 }}; }}"
                ),
                0,
                1,
            ),
            // Only in the function that has its own.
            (format!("{OURS} fn g() {{ {OWN} EdgeInsets {{ left: 1 }}; }} {VALUE}"), 1, 0),
            (format!("{OURS} fn g() {{ any!({{ {OWN} EdgeInsets {{ left: 1 }} }}); }}"), 0, 0),
            (format!("{OURS} fn g() {{ any!({OWN} EdgeInsets {{ left: 1 }};); }}"), 0, 0),
            (format!("use rustnative_core::*; type EdgeInsets = crate::Edges; {VALUE}"), 0, 0),
            (
                "use rustnative_core::layout as geo; mod a { use super::*; mod geo; fn f() { geo::EdgeInsets { left: 1 }; } }".into(),
                0,
                1,
            ),
            // Either glob may be the one that brings it.
            (format!("use rustnative_core::services::*; use crate::geo::*; {VALUE}"), 0, 1),
            (format!("use super::*; use rustnative_core::*; {VALUE}"), 0, 1),
            (format!("{OWN} fn g() {{ use rustnative_core::*; EdgeInsets {{ left: 1 }}; }}"), 0, 1),
            (format!("{OURS} fn g() {{ use crate::geo::*; EdgeInsets {{ left: 1 }}; }}"), 0, 1),
            (format!("use rustnative_core::*; use std::collections::*; {VALUE}"), 1, 0),
            (format!("#[cfg(a)] {OURS} #[cfg(not(a))] {OWN} {VALUE}"), 0, 1),
            ("use crate::geo::EdgeInsets as Insets; fn f() { Insets { left: 1 }; }".into(), 0, 1),
        ] {
            let done = rust(&source);
            assert_eq!((done.edits, done.manual.len()), (edits, manual), "{source}: {done:?}");
        }
    }

    // L10-F14: macros and markup, which `syn` leaves as tokens.
    #[test]
    fn what_is_inside_a_macro_is_rewritten_or_reported() {
        let done = rust(
            "use rustnative_core::EdgeInsets;\nfn f() {\n    \
             rsx! { <Label key=\"é\" text=\"a\" padding={EdgeInsets { left: 1, ..x }} /> };\n    \
             odd!(EdgeInsets => left);\n}\n",
        );
        assert!(done.text.contains("padding={EdgeInsets { start: 1, ..x }}"), "{}", done.text);
        assert_eq!(done.edits, 1);
        assert_eq!(done.manual.len(), 1, "{:?}", done.manual);
        assert_eq!((done.manual[0].0, done.manual[0].1), (4, 23));
        assert!(done.manual[0].2.contains("`odd!`"));
    }

    #[test]
    fn a_markup_file_is_rewritten_where_it_was_written() {
        let text = "use rustnative_core::EdgeInsets;\n\
                    fn f() -> Node { <Column key=\"c\"><Label key=\"k\" text=\"a\" padding={EdgeInsets { left: 1, ..x }} /></Column> }\n";
        let done = logical_insets(text, Path::new("src/view.rsx"), Path::new("src"));
        assert_eq!(done.text, text.replace("left: 1", "start: 1"), "{:?}", done.manual);
        assert_eq!(done.edits, 1);

        let broken =
            logical_insets("fn f() { <Label EdgeInsets", Path::new("src/v.rsx"), Path::new("src"));
        assert_eq!((broken.edits, broken.manual.len()), (0, 1));
    }

    // L5-F5: a version that is none was read as 0, and every codemod ran.
    #[test]
    fn an_upgrade_from_what_is_no_version_is_refused() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codemod-corpus");
        for from in ["banana", "", "0.x", "0.1.0-rc.1", "0.1, <0.2", "=0.1"] {
            let refused = run(&root, from, true);
            assert!(matches!(refused, Err(Error::Usage(_))), "{from:?}: {refused:?}");
        }
        assert!(run(&root, "0.1.0", true).is_ok());
        // 0 is 0.0.0, and not the whole series 0.x.
        for (from, due) in [("0", 2), ("0.0", 2), ("0.0.9", 2), ("0.1", 0), ("0.1.0", 0)] {
            let found = newer_than(from).unwrap();
            assert_eq!(found.iter().filter(|it| it.release == "0.1.0").count(), due, "{from}");
        }
    }

    // Second pass, D2: what no codemod does was in no answer of the command.
    #[test]
    fn what_no_codemod_does_is_told_with_its_place_and_what_to_do() {
        let root = Path::new("project");
        let path = root.join("src/lib.rs");
        let text = "use rustnative_sync::live::LiveClient;\nfn f(a: LiveClient) {}\n";
        let report = search::search([(path.as_path(), text)].into_iter(), &root.join("src"));
        let said = told(&report, |path| path.strip_prefix(root).unwrap().display().to_string());
        let lines = said.lines().collect::<Vec<_>>();
        assert!(lines[1].starts_with("  src/lib.rs:1:28: `LiveClient`: its last clone"), "{said}");
        assert!(lines[1].ends_with("[Live sessions]"), "{said}");
        assert_eq!(lines[2], "  src/lib.rs:2:9: `LiveClient`: the same");
        assert!(lines[3].contains("look yourself"), "{said}");
        assert_eq!(lines.len(), 4 + search::unseen().count());
    }
}
