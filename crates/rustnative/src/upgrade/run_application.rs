//! The codemod for `Platform::run`, which takes the application itself, and for
//! the id that `AppIdentity::new` and `with_app_id` check.
//!
//! It rewrites a call where the file shows all of it: a platform of the
//! framework's, and an application that the same function made and does not
//! name again. Every other place is named, with what to do.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use proc_macro2::{LineColumn, Span, TokenStream};
use syn::spanned::Spanned as _;
use syn::visit::Visit;

use super::search::{Token, flat};
use super::{Rewrite, is_framework, offset, segments};
use crate::rust_source::Source;

const PLATFORMS: &[&str] = &[
    "HostPlatform",
    "WindowsPlatform",
    "LinuxPlatform",
    "AndroidPlatform",
    "TuiPlatform",
    "HeadlessPlatform",
];

/// The methods of a `Result` that a call with one may already be given to.
const HANDLED: &[&str] = &[
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_else",
    "unwrap_or_default",
    "map",
    "map_err",
    "and_then",
    "or_else",
    "ok",
    "err",
    "is_ok",
    "is_err",
];

/// What the names of a file are, wherever they are imported.
#[derive(Default)]
struct Imports {
    paths: BTreeMap<String, Vec<String>>,
    own: BTreeSet<String>,
    /// Whether everything of a module of the framework's is imported.
    framework: bool,
    /// Whether everything is imported from somewhere this file does not show.
    others: bool,
}

impl Imports {
    fn import(&mut self, tree: &syn::UseTree, before: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(path) => {
                before.push(path.ident.to_string());
                self.import(&path.tree, before);
                before.pop();
            }
            syn::UseTree::Name(name) => self.name(&name.ident.to_string(), None, before),
            syn::UseTree::Rename(name) => {
                self.name(&name.ident.to_string(), Some(name.rename.to_string()), before);
            }
            syn::UseTree::Glob(_) => match before.first().map(String::as_str) {
                Some(first) if is_framework(first) => self.framework = true,
                // The rest of this file, as far as it is one of its modules.
                Some("std" | "core" | "alloc" | "super") => {}
                _ => self.others = true,
            },
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.import(tree, before);
                }
            }
        }
    }

    fn name(&mut self, name: &str, shown: Option<String>, before: &[String]) {
        let mut path = before.to_vec();
        if name != "self" {
            path.push(name.to_owned());
        }
        let Some(shown) = shown.or_else(|| path.last().cloned()) else { return };
        // Two meanings, under a `cfg` each: neither is certain, unless both are
        // the framework's.
        let both = self.paths.get(&shown).is_none_or(|known| ours(known) && ours(&path));
        if both {
            self.paths.insert(shown, path);
        } else {
            self.own.insert(shown);
        }
    }

    /// The path that `path` is short for, if that is the framework's.
    fn framework(&self, path: &[String]) -> Option<Vec<String>> {
        let first = path.first()?;
        if self.own.contains(first) {
            return None;
        }
        let full = match self.paths.get(first) {
            Some(known) => known.iter().chain(&path[1..]).cloned().collect(),
            None if is_framework(first) => path.to_vec(),
            None if self.framework && !self.others => {
                std::iter::once("rustnative".to_owned()).chain(path.iter().cloned()).collect()
            }
            None => return None,
        };
        ours(&full).then_some(full)
    }
}

fn ours(path: &[String]) -> bool {
    path.first().is_some_and(|first| is_framework(first))
}

impl<'ast> Visit<'ast> for Imports {
    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        self.import(&node.tree, &mut Vec::new());
    }
    fn visit_item(&mut self, node: &'ast syn::Item) {
        let name = match node {
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Trait(item) => Some(&item.ident),
            syn::Item::Fn(item) => Some(&item.sig.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            _ => None,
        };
        self.own.extend(name.map(ToString::to_string));
        syn::visit::visit_item(self, node);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Application,
    /// An application that is borrowed: `application: &mut Application`.
    Borrowed,
    Platform,
    Other,
}

/// A variable of a function.
#[derive(Clone, Copy)]
struct Local {
    kind: Kind,
    /// Its `mut`, where the application is made.
    mutable: Option<Span>,
    /// Where it is named first, and where the block it is in ends.
    from: LineColumn,
    until: LineColumn,
    /// How many loops and closures it is in.
    depth: usize,
}

/// What an error of the function is made into by a `?`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fails {
    /// Of any error.
    Any,
    /// Of any error that can be sent, which that of a run is not.
    Sent,
    /// Not known.
    No,
}

/// One change of the text: what is taken out, from a place to another, and what
/// is put there.
struct Edit {
    from: LineColumn,
    to: LineColumn,
    text: &'static str,
}

struct Calls<'a> {
    imports: &'a Imports,
    tokens: &'a [Token],
    scopes: Vec<BTreeMap<String, Local>>,
    ends: Vec<LineColumn>,
    depth: usize,
    fails: Fails,
    /// Whether what is visited next is given to a `?` or a method of `Result`.
    handled: bool,
    edits: Vec<Edit>,
    manual: Vec<(usize, usize, String)>,
}

impl Calls<'_> {
    fn report(&mut self, at: LineColumn, why: &str) {
        self.manual.push((at.line, at.column, why.to_owned()));
    }

    fn local(&self, expr: &syn::Expr) -> Option<(String, Local)> {
        let syn::Expr::Path(path) = expr else { return None };
        let name = path.path.get_ident()?.to_string();
        let local = self.scopes.iter().rev().find_map(|scope| scope.get(&name))?;
        Some((name, *local))
    }

    /// What `expr` is, as far as the file shows it.
    fn kind(&self, expr: &syn::Expr) -> Kind {
        match expr {
            syn::Expr::Paren(inner) => self.kind(&inner.expr),
            syn::Expr::Try(inner) => self.kind(&inner.expr),
            syn::Expr::Reference(inner) => self.kind(&inner.expr),
            syn::Expr::MethodCall(call) => {
                let name = call.method.to_string();
                let same = name.starts_with("with_") || HANDLED.contains(&name.as_str());
                if same { self.kind(&call.receiver) } else { Kind::Other }
            }
            syn::Expr::Path(_) => self.local(expr).map_or(Kind::Other, |(_, local)| local.kind),
            syn::Expr::Call(call) => {
                let syn::Expr::Path(path) = &*call.func else { return Kind::Other };
                let Some(full) = self.imports.framework(&segments(&path.path)) else {
                    return Kind::Other;
                };
                let [before @ .., last] = full.as_slice() else { return Kind::Other };
                match before.last().map(String::as_str) {
                    Some("Application") => Kind::Application,
                    Some(name) if PLATFORMS.contains(&name) => Kind::Platform,
                    Some("rustnative_host") if last == "terminal" || last == "platform" => {
                        Kind::Platform
                    }
                    _ => Kind::Other,
                }
            }
            _ => Kind::Other,
        }
    }

    /// Whether `path` is the framework's `AppIdentity::new`.
    fn is_identity(&self, path: &syn::Path) -> bool {
        let full = self.imports.framework(&segments(path));
        full.is_some_and(|full| full.ends_with(&["AppIdentity".to_owned(), "new".to_owned()]))
    }

    fn know(&mut self, name: &syn::Ident, mutable: Option<Span>, kind: Kind) {
        let Some(until) = self.ends.last().copied() else { return };
        let from = name.span().start();
        let local = Local { kind, mutable, from, until, depth: self.depth };
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), local);
        }
    }

    /// Where `name` is named between two places, in a text too, as `format!`
    /// takes it.
    fn named(&self, name: &str, from: LineColumn, to: LineColumn) -> usize {
        let within = self.tokens.iter().filter(|token| token.at > from && token.at < to);
        let inline = format!("{{{name}");
        within
            .filter(|token| {
                token.text == name || (token.text.starts_with('"') && token.text.contains(&inline))
            })
            .count()
    }

    /// The application given to a run: `argument` of a platform's `run`.
    fn given(&mut self, argument: &syn::Expr, tried: bool) {
        const GONE: &str = "`run` takes the application itself, and it is gone afterwards: give it \
                            without `&mut`";
        let syn::Expr::Reference(borrow) = argument else {
            if self.kind(argument) == Kind::Borrowed {
                self.report(
                    argument.span().start(),
                    "`run` takes the application itself: this function has to take an \
                     `Application`, not a borrow of one",
                );
            }
            return;
        };
        if borrow.mutability.is_none() {
            return;
        }
        let at = borrow.and_token.span.start();
        let name = borrow.expr.span().start();
        let sure = self.local(&borrow.expr).filter(|(shown, local)| {
            local.kind == Kind::Application
                && local.depth == self.depth
                && self.named(shown, name, local.until) == 0
        });
        let Some((shown, local)) = sure else {
            self.report(at, GONE);
            return;
        };
        self.edits.push(Edit { from: at, to: name, text: "" });
        // Nothing else needs it to be one that changes.
        if let Some(mutable) = local.mutable
            && self.named(&shown, local.from, name) == 0
        {
            self.edits.push(Edit { from: mutable.start(), to: local.from, text: "" });
        }
        if tried && self.fails == Fails::Sent {
            self.report(
                at,
                "the error of a run cannot be sent to another thread: \
                 `.map_err(RunError::into_error)` before the `?`",
            );
        }
    }

    /// A call that checks an id now, and ends at `end`.
    fn checks(&mut self, at: LineColumn, end: LineColumn, handled: bool) {
        if handled {
            return;
        }
        if self.fails == Fails::No {
            self.report(at, "this checks the id and answers a `Result`: say what an error does");
        } else {
            self.edits.push(Edit { from: end, to: end, text: "?" });
        }
    }

    /// A function's body, with what its parameters are and what it returns.
    fn body(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let fails = match &signature.output {
            syn::ReturnType::Type(_, answer) => fails(answer),
            syn::ReturnType::Default => Fails::No,
        };
        let mut inner = Calls {
            imports: self.imports,
            tokens: self.tokens,
            scopes: vec![BTreeMap::new()],
            ends: vec![block.brace_token.span.close().start()],
            depth: 0,
            fails: if signature.asyncness.is_some() { Fails::No } else { fails },
            handled: false,
            edits: Vec::new(),
            manual: Vec::new(),
        };
        for input in &signature.inputs {
            if let syn::FnArg::Typed(input) = input
                && let syn::Pat::Ident(name) = &*input.pat
            {
                let kind = self.kind_of_type(&input.ty);
                inner.know(&name.ident, None, kind);
            }
        }
        inner.visit_block(block);
        self.edits.append(&mut inner.edits);
        self.manual.append(&mut inner.manual);
    }

    fn kind_of_type(&self, ty: &syn::Type) -> Kind {
        let (ty, borrowed) = match ty {
            syn::Type::Reference(borrow) => (&*borrow.elem, true),
            ty => (ty, false),
        };
        let syn::Type::Path(path) = ty else { return Kind::Other };
        let full = self.imports.framework(&segments(&path.path));
        match full.as_ref().and_then(|full| full.last()).map(String::as_str) {
            Some("Application") if borrowed => Kind::Borrowed,
            Some("Application") => Kind::Application,
            Some(name) if PLATFORMS.contains(&name) => Kind::Platform,
            _ => Kind::Other,
        }
    }

    /// `visit`, in one more loop or closure.
    fn deeper(&mut self, visit: impl FnOnce(&mut Self)) {
        self.depth += 1;
        visit(self);
        self.depth -= 1;
    }

    /// `visit`, where a `?` goes elsewhere than out of the function.
    fn apart(&mut self, visit: impl FnOnce(&mut Self)) {
        let fails = std::mem::replace(&mut self.fails, Fails::No);
        self.deeper(visit);
        self.fails = fails;
    }
}

/// Whether a `?` of any error goes into what a function answers.
fn fails(answer: &syn::Type) -> Fails {
    let syn::Type::Path(path) = answer else { return Fails::No };
    let Some(last) = path.path.segments.last().filter(|last| last.ident == "Result") else {
        return Fails::No;
    };
    let first = path.path.segments.first().map(|first| first.ident.to_string());
    if first.is_some_and(|first| first == "anyhow" || first == "eyre") {
        return Fails::Sent;
    }
    let syn::PathArguments::AngleBracketed(arguments) = &last.arguments else { return Fails::No };
    let error = arguments.args.iter().nth(1);
    let Some(syn::GenericArgument::Type(syn::Type::Path(error))) = error else { return Fails::No };
    let Some(error) = error.path.segments.last() else { return Fails::No };
    if error.ident == "AppError" {
        return Fails::Sent;
    }
    let syn::PathArguments::AngleBracketed(inner) = &error.arguments else { return Fails::No };
    match inner.args.first() {
        Some(syn::GenericArgument::Type(syn::Type::TraitObject(object)))
            if error.ident == "Box" =>
        {
            let mut bounds = object.bounds.iter().filter_map(|bound| match bound {
                syn::TypeParamBound::Trait(bound) => bound.path.segments.last(),
                _ => None,
            });
            if bounds.any(|bound| bound.ident == "Send") { Fails::Sent } else { Fails::Any }
        }
        _ => Fails::No,
    }
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.body(&node.sig, &node.block);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.body(&node.sig, &node.block);
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        self.scopes.push(BTreeMap::new());
        self.ends.push(node.brace_token.span.close().start());
        syn::visit::visit_block(self, node);
        self.ends.pop();
        self.scopes.pop();
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        syn::visit::visit_local(self, node);
        let (pattern, typed) = match &node.pat {
            syn::Pat::Type(typed) => (&*typed.pat, Some(&*typed.ty)),
            pattern => (pattern, None),
        };
        let syn::Pat::Ident(name) = pattern else { return };
        let made = node.init.as_ref().map_or(Kind::Other, |init| self.kind(&init.expr));
        let kind = typed.map_or(made, |ty| self.kind_of_type(ty));
        let whole =
            !matches!(node.init.as_ref().map(|init| &*init.expr), Some(syn::Expr::Reference(_)));
        let kind = if kind == Kind::Application && !whole { Kind::Borrowed } else { kind };
        self.know(&name.ident, name.mutability.map(|mutable| mutable.span), kind);
    }

    fn visit_expr_try(&mut self, node: &'ast syn::ExprTry) {
        self.handled = true;
        self.visit_expr(&node.expr);
        self.handled = false;
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let handled = std::mem::take(&mut self.handled);
        let method = node.method.to_string();
        let platform = self.kind(&node.receiver) == Kind::Platform;
        if platform
            && method == "run"
            && let (Some(argument), 1) = (node.args.first(), node.args.len())
        {
            self.given(argument, handled);
        }
        if platform && method == "with_app_id" {
            self.checks(node.method.span().start(), node.paren_token.span.close().end(), handled);
        }
        self.handled = HANDLED.contains(&method.as_str());
        self.visit_expr(&node.receiver);
        self.handled = false;
        for argument in &node.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        let handled = std::mem::take(&mut self.handled);
        if let syn::Expr::Path(path) = &*node.func {
            if self.is_identity(&path.path) {
                self.checks(path.span().start(), node.paren_token.span.close().end(), handled);
            }
            let full = self.imports.framework(&segments(&path.path));
            let runs = full.is_some_and(|full| full == ["rustnative_host", "run"]);
            if runs && let Some(argument) = node.args.first() {
                self.given(argument, handled);
            }
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        // What is around a call and is not one hands nothing on.
        if !matches!(node, syn::Expr::MethodCall(_) | syn::Expr::Call(_) | syn::Expr::Paren(_)) {
            self.handled = false;
        }
        syn::visit::visit_expr(self, node);
    }

    fn visit_expr_closure(&mut self, node: &'ast syn::ExprClosure) {
        self.apart(|calls| syn::visit::visit_expr_closure(calls, node));
    }

    fn visit_expr_async(&mut self, node: &'ast syn::ExprAsync) {
        self.apart(|calls| syn::visit::visit_expr_async(calls, node));
    }

    fn visit_expr_loop(&mut self, node: &'ast syn::ExprLoop) {
        self.deeper(|calls| syn::visit::visit_expr_loop(calls, node));
    }

    fn visit_expr_while(&mut self, node: &'ast syn::ExprWhile) {
        self.deeper(|calls| syn::visit::visit_expr_while(calls, node));
    }

    fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
        self.deeper(|calls| syn::visit::visit_expr_for_loop(calls, node));
    }
}

/// The 0.1.0 codemod for `Platform::run`.
pub fn run_application(text: &str, path: &Path, src_root: &Path) -> Rewrite {
    let unchanged = |manual| Rewrite { text: text.to_owned(), edits: 0, manual };
    if !["Application", "AppIdentity", "with_app_id"].iter().any(|name| text.contains(name)) {
        return unchanged(Vec::new());
    }
    let read = Source::read(text, path, src_root).and_then(|source| {
        let line = |error: syn::Error| (error.span().start().line, error.to_string());
        let file = syn::parse_file(&source.code).map_err(line)?;
        let stream: TokenStream = syn::parse_str(&source.code).map_err(line)?;
        Ok((source, file, stream))
    });
    let (source, file, stream) = match read {
        Ok(read) => read,
        Err((line, why)) => {
            let why = format!("the file does not parse ({why}); nothing was changed");
            return unchanged(vec![(line, 0, why)]);
        }
    };
    let mut tokens = Vec::new();
    flat(stream, &mut tokens);
    let mut imports = Imports::default();
    imports.visit_file(&file);
    let mut calls = Calls {
        imports: &imports,
        tokens: &tokens,
        scopes: Vec::new(),
        ends: Vec::new(),
        depth: 0,
        fails: Fails::No,
        handled: false,
        edits: Vec::new(),
        manual: Vec::new(),
    };
    calls.visit_file(&file);

    let mut manual = calls.manual;
    for (line, column, _) in &mut manual {
        (*line, *column) = source.position(*line, *column);
    }
    let place = |at: LineColumn| {
        let (line, column) = source.position(at.line, at.column);
        offset(text, line, column)
    };
    let mut spans = Vec::new();
    for edit in &calls.edits {
        let (from, to) = (place(edit.from), place(edit.to));
        // What is there, which a lowered file could have elsewhere.
        let there = text.get(from..to).is_some_and(|old| match edit.text {
            "" => old.starts_with('&') || old.starts_with("mut"),
            _ => old.is_empty() && text.get(..from).is_some_and(|before| before.ends_with(')')),
        });
        if there {
            spans.push((from, to, edit.text));
        } else {
            let (line, column) = source.position(edit.from.line, edit.from.column);
            manual.push((line, column, "`run` takes the application itself".to_owned()));
        }
    }
    spans.sort_unstable();
    let edits = spans.len();
    let mut edited = text.to_owned();
    // From the end, so earlier offsets stay valid.
    for (from, to, new) in spans.into_iter().rev() {
        edited.replace_range(from..to, new);
    }
    manual.sort();
    Rewrite { text: edited, edits, manual }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rust(text: &str) -> Rewrite {
        run_application(text, Path::new("lib.rs"), Path::new("."))
    }

    /// `body` in a function that answers `answer`, with the usual imports.
    fn function(answer: &str, body: &str) -> Rewrite {
        rust(&format!(
            "use rustnative_core::{{AppError, Application}};\nuse rustnative_host::{{AppIdentity, HostPlatform}};\n\
             fn main() -> {answer} {{\n{body}\n}}\n"
        ))
    }

    const ANY: &str = "Result<(), Box<dyn std::error::Error>>";

    // Second pass, D2: what `rustnative new` made before 0.1.0 compiles after the
    // codemod, as the page's own lines make it (`tests/cli.rs`).
    #[test]
    fn a_project_from_before_gets_the_lines_that_the_page_has() {
        let before = include_str!("../../tests/fixtures/new-project-before-0.1.0.rs");
        let done = rust(before);
        assert_eq!(done.manual, []);
        let after = before
            .replace("AppIdentity::new(APP_ID, APP_NAME);", "AppIdentity::new(APP_ID, APP_NAME)?;")
            .replace("run(&mut application", "run(application");
        assert_eq!(done.text, after, "`mut` stays: the theme is set");
        assert_eq!(done.edits, 3);
        assert_eq!(rust(&done.text), Rewrite { text: after, ..Rewrite::default() }, "twice");
    }

    #[test]
    fn a_call_is_rewritten_only_where_the_file_shows_all_of_it() {
        const MADE: &str = "let mut app = Application::new(Root, window);";
        for (body, edits, manual) in [
            // The `mut` goes with the borrow.
            (format!("{MADE} HostPlatform::new().run(&mut app)?; Ok(())"), 2, 0),
            (format!("{MADE} HostPlatform::new().with_app_id(ID).run(&mut app)?; Ok(())"), 3, 0),
            (format!("{MADE} let mut p = HostPlatform::new(); p.run(&mut app)?; Ok(())"), 2, 0),
            // It is named again, or in a loop: it is gone after the first.
            (format!("{MADE} HostPlatform::new().run(&mut app)?; drop(app); Ok(())"), 0, 1),
            (
                format!("{MADE} HostPlatform::new().run(&mut app)?; println!(\"{{app}}\"); Ok(())"),
                0,
                1,
            ),
            (format!("{MADE} loop {{ HostPlatform::new().run(&mut app)?; }}"), 0, 1),
            // Not made here.
            ("HostPlatform::new().run(&mut make())?; Ok(())".into(), 0, 1),
            ("HostPlatform::new().run(&mut self.app)?; Ok(())".into(), 0, 1),
            // Not the framework's platform, or nothing that runs.
            (format!("{MADE} mine.run(&mut app)?; Ok(())"), 0, 0),
            (format!("{MADE} HostPlatform::new().run(app)?; Ok(())"), 0, 0),
            // An id that is checked.
            ("let id = AppIdentity::new(ID, NAME).unwrap(); Ok(())".into(), 0, 0),
            ("let id = AppIdentity::new(ID, NAME)?; Ok(())".into(), 0, 0),
            ("let make = || AppIdentity::new(ID, NAME); Ok(())".into(), 0, 1),
        ] {
            let done = function(ANY, &body);
            assert_eq!((done.edits, done.manual.len()), (edits, manual), "{body}: {done:?}");
            assert!(syn::parse_file(&done.text).is_ok(), "{}", done.text);
        }
    }

    #[test]
    fn a_question_mark_goes_only_where_its_error_does() {
        let body = "let id = AppIdentity::new(ID, NAME); Ok(())";
        for (answer, edits) in [
            (ANY, 1),
            ("Result<(), Box<dyn Error + Send + Sync>>", 1),
            ("Result<(), AppError>", 1),
            ("anyhow::Result<()>", 1),
            ("Result<(), String>", 0),
            ("std::io::Result<()>", 0),
            ("()", 0),
        ] {
            let done = function(answer, body);
            assert_eq!((done.edits, done.manual.len()), (edits, 1 - edits), "{answer}: {done:?}");
        }
        // The error of a run cannot be sent as it is.
        let run = "let app = Application::new(Root, w); HostPlatform::new().run(&mut app)?; Ok(())";
        let done = function("Result<(), Box<dyn Error + Send + Sync>>", run);
        assert_eq!((done.edits, done.manual.len()), (1, 1), "{done:?}");
        assert!(done.manual[0].2.contains("into_error"));
    }

    #[test]
    fn a_function_that_is_lent_the_application_is_named() {
        let done = rust(
            "use rustnative_core::Application;\nuse rustnative_host::HostPlatform;\n\
             fn start(app: &mut Application) {\n    let _ = HostPlatform::new().run(app);\n}\n",
        );
        assert_eq!(done.edits, 0);
        assert_eq!(done.manual.len(), 1, "{done:?}");
        assert_eq!((done.manual[0].0, done.manual[0].1), (4, 36));
        // A platform of the application's own is its own matter.
        let own = "struct HostPlatform;\nfn f() { let mut app = rustnative_core::Application::new(r, w); HostPlatform.run(&mut app); }";
        assert_eq!(rust(own), Rewrite { text: own.into(), ..Rewrite::default() });
    }
}
