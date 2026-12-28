//! `rustnative upgrade` (`PLAN.md` Milestone 52, `C57-2`): the codemods
//! that carry an application across a breaking change, so the stability
//! policy (`docs/policy/stability.md`) is kept by tooling rather than by
//! the application's authors.
//!
//! A codemod is a syntax-aware rewrite: it parses each `.rs` and `.rsx`
//! file, markup and macro bodies included, finds exactly the constructs a
//! change affected, and edits those spans in place — the rest of the file,
//! its formatting and comments, is left byte for byte. A type is the
//! framework's because the file says so (its path, or what it imports), not
//! because of its name. What a codemod cannot rewrite with certainty it
//! reports with its position instead of guessing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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

/// Every codemod, oldest first.
pub const CODEMODS: &[Codemod] = &[Codemod {
    release: "0.1.0",
    summary: "EdgeInsets' physical `left`/`right` became logical `start`/`end` (Milestone 39)",
    rewrite: logical_insets,
}];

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

/// What the names in one module mean, as far as the file says.
#[derive(Debug, Clone, Default)]
struct Names {
    /// Names for the framework's type (`use … as Insets` included).
    ours: BTreeSet<String>,
    /// Whether the module defines an `EdgeInsets` of its own.
    defines: bool,
    /// Whether it imports everything from the framework.
    glob: bool,
    /// Whether it imports everything from the module around it.
    inherits: bool,
    /// The crate each imported module comes from.
    modules: BTreeMap<String, String>,
    /// Modules in this file that define an `EdgeInsets` of their own.
    defining: BTreeSet<String>,
}

impl Names {
    fn of(items: &[syn::Item]) -> Self {
        let mut names = Self::default();
        for item in items {
            match item {
                syn::Item::Use(import) => names.import(&import.tree, &mut Vec::new()),
                syn::Item::Struct(item) if item.ident == INSETS => names.defines = true,
                syn::Item::Enum(item) if item.ident == INSETS => names.defines = true,
                syn::Item::Mod(item) => {
                    let inner = item.content.as_ref().map(|(_, items)| Self::of(items));
                    if inner.is_some_and(|inner| inner.defines) {
                        names.defining.insert(item.ident.to_string());
                    }
                }
                _ => {}
            }
        }
        // After the imports, which an alias can come before.
        for item in items {
            if let syn::Item::Type(alias) = item {
                if let syn::Type::Path(path) = &*alias.ty {
                    if names.whose(&segments(&path.path)) == Whose::Framework {
                        names.ours.insert(alias.ident.to_string());
                    }
                }
            }
        }
        names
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
            syn::UseTree::Glob(_) => {
                self.glob |= before.first().is_some_and(|name| is_framework(name));
                self.inherits |= *before == ["super"];
            }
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
        if name == INSETS && is_framework(from) {
            self.ours.insert(shown.to_owned());
        } else {
            // `use a::b::{self}` is `b`.
            let shown =
                if shown == "self" { before.last().map_or(from, String::as_str) } else { shown };
            self.modules.insert(shown.to_owned(), from.to_owned());
        }
    }

    /// Whose type `path` names here.
    fn whose(&self, path: &[String]) -> Whose {
        let (Some(first), Some(last)) = (path.first(), path.last()) else { return Whose::Other };
        if path.len() == 1 {
            return if self.ours.contains(last) {
                Whose::Framework
            } else if last != INSETS || self.defines {
                Whose::Other
            } else if self.glob && !self.modules.contains_key(last) {
                Whose::Framework
            } else {
                Whose::Unknown
            };
        }
        if last != INSETS || self.defining.contains(first) {
            Whose::Other
        } else if is_framework(self.modules.get(first).unwrap_or(first)) {
            Whose::Framework
        } else {
            Whose::Unknown
        }
    }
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
        if !idents
            .iter()
            .any(|ident| *ident == INSETS || self.names.ours.contains(&ident.to_string()))
        {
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
        let mut inner = Names::of(items);
        if inner.inherits {
            inner.ours.extend(self.names.ours.iter().cloned());
            inner.glob |= self.names.glob;
            for (module, from) in &self.names.modules {
                inner.modules.entry(module.clone()).or_insert_with(|| from.clone());
            }
        }
        let outer = std::mem::replace(&mut self.names, inner);
        syn::visit::visit_item_mod(self, node);
        self.names = outer;
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        // A block's own imports, for as long as it lasts.
        let outer = self.names.clone();
        for statement in &node.stmts {
            if let syn::Stmt::Item(syn::Item::Use(import)) = statement {
                self.names.import(&import.tree, &mut Vec::new());
            }
        }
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
        if let syn::Member::Named(name) = &node.member {
            if let Some((old, new)) = renamed(&name.to_string()) {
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
        let mut inner = Self { names: self.names.clone(), ..Self::default() };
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
            return unchanged(
                line,
                format!("the file does not parse ({why}); nothing was changed"),
            );
        }
    };
    let file = match syn::parse_file(&source.code) {
        Ok(file) => file,
        Err(error) => {
            let line = error.span().start().line;
            return unchanged(
                line,
                format!("the file does not parse ({error}); nothing was changed"),
            );
        }
    };
    let mut visitor = Insets { names: Names::of(&file.items), ..Insets::default() };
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

/// The codemods newer than the version `from`.
fn newer_than(from: &str) -> Result<Vec<&'static Codemod>> {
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
    let mut due = Vec::new();
    for codemod in CODEMODS {
        if version_matches(&newer, codemod.release).map_err(refused)? {
            due.push(codemod);
        }
    }
    Ok(due)
}

/// Runs every codemod newer than `from` over the project's `.rs` files.
///
/// # Errors
///
/// `from` is not a version, or a file cannot be read or written.
pub fn run(root: &Path, from: &str, dry_run: bool) -> Result<()> {
    let due = newer_than(from)?;
    if due.is_empty() {
        println!("upgrade: nothing to do from {from}");
        return Ok(());
    }
    // Without following links: one to a folder above would never end.
    let mut files = with_extension(root, "rs")?;
    files.extend(with_extension(root, "rsx")?);
    files.sort();
    let src_root = root.join("src");
    for codemod in due {
        println!("upgrade: {} — {}", codemod.release, codemod.summary);
        for path in &files {
            let text = std::fs::read_to_string(path)
                .map_err(|cause| Error::Io { what: format!("read {}", path.display()), cause })?;
            let rewrite = (codemod.rewrite)(&text, path, &src_root);
            let shown = path.strip_prefix(root).unwrap_or(path).display();
            for (line, column, why) in &rewrite.manual {
                println!("  {shown}:{line}:{}: by hand: {why}", column + 1);
            }
            if rewrite.edits > 0 {
                println!(
                    "  {shown}: {} edit(s){}",
                    rewrite.edits,
                    if dry_run { " (dry run)" } else { "" }
                );
                if !dry_run {
                    crate::files::write(path, &rewrite.text)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The corpus: before and after for every construct the codemod
    /// knows, and the ones it must leave alone.
    #[test]
    fn the_corpus_upgrades_as_expected() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codemod-corpus");
        let mut checked = 0;
        for entry in std::fs::read_dir(&corpus).expect("the corpus exists").flatten() {
            let case = entry.path();
            let input = std::fs::read_to_string(case.join("input.rs")).expect("input.rs");
            let expected = std::fs::read_to_string(case.join("expected.rs")).expect("expected.rs");
            let rewrite = logical_insets(&input, &case.join("input.rs"), &case);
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
        assert!(checked >= 4);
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
        for (from, due) in [("0", 1), ("0.0", 1), ("0.0.9", 1), ("0.1", 0), ("0.1.0", 0)] {
            let found = newer_than(from).unwrap();
            assert_eq!(found.iter().filter(|it| it.release == "0.1.0").count(), due, "{from}");
        }
    }
}
