//! The codemod for `Platform::run`, which takes the application itself, and for
//! the id that `AppIdentity::new` and `with_app_id` check.
//!
//! It rewrites a call where the file shows all of it: a platform of the
//! framework's, and an application that the same function made and does not
//! name again. Where the file shows a part, as an application that something
//! unknown runs, or a call inside a macro, the place is named with what to do.
//! A run whose platform and application both come from elsewhere is left to
//! rustc, which names it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use proc_macro2::{LineColumn, Span, TokenStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned as _;
use syn::visit::Visit;

use super::search::{Token, flat};
use super::{NOT_READ, Rewrite, is_framework, offset, segments};
use crate::rust_source::Source;

const PLATFORMS: &[&str] = &[
    "HostPlatform",
    "WindowsPlatform",
    "LinuxPlatform",
    "AndroidPlatform",
    "TuiPlatform",
    "HeadlessPlatform",
];

/// The methods of a `Result`, some of them of crates that add one.
const OF_RESULT: &[&str] = &[
    "unwrap",
    "unwrap_or",
    "unwrap_or_else",
    "unwrap_or_default",
    "unwrap_err",
    "expect",
    "expect_err",
    "map",
    "map_or",
    "map_or_else",
    "map_err",
    "and",
    "and_then",
    "or",
    "or_else",
    "ok",
    "err",
    "is_ok",
    "is_ok_and",
    "is_err",
    "is_err_and",
    "inspect",
    "inspect_err",
    "as_ref",
    "as_mut",
    "context",
    "with_context",
    "wrap_err",
    "wrap_err_with",
];

/// The methods of a platform and of an identity that do not begin with `with_`.
const OF_THEIRS: &[&str] = &[
    "run", "app_id", "id", "toolkit", "session", "channel", "config", "realized", "embed", "clone",
];

/// What is done with a call's answer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// It is used as it was before.
    Plain,
    /// It is given to a method that this does not know.
    Unsure,
    /// It is taken for a `Result`: by one of its methods, or by a pattern.
    Handled,
    /// A `?` stands behind it.
    Tried,
}

/// What giving something to `method` says of it.
fn by_method(method: &str) -> Answer {
    if OF_RESULT.contains(&method) {
        Answer::Handled
    } else if method.starts_with("with_") || OF_THEIRS.contains(&method) {
        Answer::Plain
    } else {
        Answer::Unsure
    }
}

/// What the names of a file are, wherever they are imported.
#[derive(Default)]
struct Imports {
    paths: BTreeMap<String, Vec<String>>,
    own: BTreeSet<String>,
    /// Whether everything of a module of the framework's is imported.
    framework: bool,
    /// Whether everything is imported from somewhere this file does not show.
    others: bool,
    /// The fields of the file's own structs, with what they are.
    fields: BTreeMap<String, Kind>,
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
        let known = self.paths.get(&shown);
        let both = known.is_none_or(|known| *known == path || (ours(known) && ours(&path)));
        if both {
            self.paths.insert(shown, path);
        } else {
            self.own.insert(shown);
        }
    }

    /// The path that `path` is short for, if the file does not define it.
    fn full(&self, path: &[String]) -> Option<Vec<String>> {
        let first = path.first().filter(|first| !self.own.contains(*first))?;
        let known = self.paths.get(first);
        Some(
            known
                .into_iter()
                .flatten()
                .chain(&path[usize::from(known.is_some())..])
                .cloned()
                .collect(),
        )
    }

    /// Whether the file says that `path` is not the framework's.
    fn is_elsewhere(&self, path: &[String]) -> bool {
        let Some(full) = self.full(path) else { return true };
        let local = ["crate", "self", "super"].contains(&full[0].as_str());
        local || (self.paths.contains_key(&path[0]) && !ours(&full))
    }

    /// What a type is, and whether it is borrowed.
    fn kind_of_type(&self, ty: &syn::Type) -> Kind {
        let (ty, borrowed) = match ty {
            syn::Type::Reference(borrow) => (&*borrow.elem, true),
            ty => (ty, false),
        };
        let syn::Type::Path(path) = ty else { return Kind::Other };
        let named = segments(&path.path);
        let full = self.framework(&named);
        match full.as_ref().and_then(|full| full.last()).map(String::as_str) {
            Some("Application") if borrowed => Kind::Borrowed,
            Some("Application") => Kind::Application,
            Some(name) if PLATFORMS.contains(&name) => Kind::Platform,
            None if self.is_elsewhere(&named) => Kind::Own,
            _ => Kind::Other,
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

/// Finds what the fields of a file's structs are.
struct Fields<'a>(&'a mut Imports);

impl<'ast> Visit<'ast> for Fields<'_> {
    fn visit_field(&mut self, node: &'ast syn::Field) {
        let Some(name) = &node.ident else { return };
        let kind = self.0.kind_of_type(&node.ty);
        // Two structs, two meanings: neither is certain.
        let known = self.0.fields.entry(name.to_string()).or_insert(kind);
        if *known != kind {
            *known = Kind::Other;
        }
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
    /// A type of the project's own, or of another crate.
    Own,
    /// The file does not say.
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

/// The crates whose error is made of any other that can be sent.
const ANY_ERROR: &[&str] = &["anyhow", "eyre", "color_eyre"];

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
    /// What is done with the answer of what is visited next.
    answer: Answer,
    /// What is done with the calls that end there: the function answers it, or
    /// it has a name first.
    seen_to: BTreeMap<LineColumn, Answer>,
    /// Whether this is inside a macro, which is not rewritten.
    macros: bool,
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
            syn::Expr::Field(field) => match &field.member {
                syn::Member::Named(name) => {
                    self.imports.fields.get(&name.to_string()).copied().unwrap_or(Kind::Other)
                }
                syn::Member::Unnamed(_) => Kind::Other,
            },
            syn::Expr::MethodCall(call) => {
                let name = call.method.to_string();
                let same = name.starts_with("with_") || by_method(&name) == Answer::Handled;
                match self.kind(&call.receiver) {
                    // Any other can answer a platform of the framework's.
                    kind @ (Kind::Platform | Kind::Application | Kind::Own) if same => kind,
                    _ => Kind::Other,
                }
            }
            syn::Expr::Path(path) => match self.local(expr) {
                Some((_, local)) => local.kind,
                // A method of the project's own.
                None if path.path.is_ident("self") => Kind::Own,
                None if self.is_elsewhere(&path.path) => Kind::Own,
                None => Kind::Other,
            },
            syn::Expr::Call(call) => {
                let syn::Expr::Path(path) = &*call.func else { return Kind::Other };
                let Some(full) = self.imports.framework(&segments(&path.path)) else {
                    let makes = path.path.segments.last().is_some_and(|last| {
                        let name = last.ident.to_string();
                        name == "new" || name == "default" || name.starts_with(char::is_uppercase)
                    });
                    let own = makes && self.is_elsewhere(&path.path);
                    return if own { Kind::Own } else { Kind::Other };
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

    /// Whether `path` names a type that is not the framework's, or something of
    /// one: a function in lower case can answer anything.
    fn is_elsewhere(&self, path: &syn::Path) -> bool {
        let named = segments(path);
        let of_type = named.iter().any(|name| name.starts_with(char::is_uppercase));
        of_type && self.imports.is_elsewhere(&named)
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

    /// What is done with what is called `name` from `from` to `to`: whether a
    /// `?`, a method or a pattern takes it for a `Result`.
    fn answer_of(&self, name: &str, from: LineColumn, to: LineColumn) -> Answer {
        let mut answer = Answer::Plain;
        let mut depth = 0_usize;
        // The block in which another has the name, once its `let` is over.
        let (mut coming, mut hidden) = (None, None);
        for (at, token) in self.tokens.iter().enumerate() {
            if token.at <= from || token.at >= to {
                continue;
            }
            match token.text.as_str() {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => {
                    depth = depth.saturating_sub(1);
                    coming = coming.filter(|block| *block <= depth);
                    hidden = hidden.filter(|block| *block <= depth);
                }
                ";" if coming == Some(depth) => hidden = hidden.or(coming.take()),
                _ => {}
            }
            // A field has the name too, but `..name` is no field.
            let back = |by: usize| at.checked_sub(by).map_or("", |at| text(self.tokens, at));
            let field = back(1) == "." && back(2) != ".";
            if token.text != name || hidden.is_some() || field {
                continue;
            }
            if back(1) == "let" || (back(1) == "mut" && back(2) == "let") {
                coming = coming.or(Some(depth));
                continue;
            }
            let after = match text(self.tokens, at + 1) {
                "?" => Answer::Handled,
                // A field has no bracket.
                "." if text(self.tokens, at + 3) == "(" => by_method(text(self.tokens, at + 2)),
                _ => Answer::Plain,
            };
            let mut before = self.tokens[..at].iter().rev().map(|token| token.text.as_str());
            let taken = match before.find(|word| !["&", "mut"].contains(word)) {
                Some("match") => true,
                // `Ok(it) = name`
                Some("=") => before.next() == Some(")"),
                _ => false,
            };
            match after {
                _ if taken => return Answer::Handled,
                Answer::Handled => return Answer::Handled,
                Answer::Unsure => answer = Answer::Unsure,
                Answer::Plain | Answer::Tried => {}
            }
        }
        answer
    }

    /// The application given to something that this file does not show to be a
    /// platform.
    fn given_somewhere(&mut self, argument: &syn::Expr) {
        let lent = match argument {
            syn::Expr::Reference(borrow) if borrow.mutability.is_some() => {
                [Kind::Application, Kind::Borrowed].contains(&self.kind(&borrow.expr))
            }
            argument => self.kind(argument) == Kind::Borrowed,
        };
        if lent {
            self.report(
                argument.span().start(),
                "if this is a platform of the framework's, its `run` takes the application itself",
            );
        }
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
        let Some((shown, local)) = sure.filter(|_| !self.macros) else {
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
        } else if tried && self.fails == Fails::No {
            self.report(
                at,
                "the error of a run is a `RunError` now: look whether the `?` still goes into \
                 what this function answers",
            );
        }
    }

    /// An id given to something that this file does not show to be a platform.
    fn checks_somewhere(&mut self, at: LineColumn, end: LineColumn, answer: Answer) {
        let later = self.seen_to.get(&end).copied().filter(|_| answer == Answer::Plain);
        if ![Answer::Handled, Answer::Tried].contains(&later.unwrap_or(answer)) {
            self.report(
                at,
                "if this is a platform of the framework's, it checks the id and answers a \
                 `Result`: say what an error does",
            );
        }
    }

    /// A call that checks an id now, and ends at `end`.
    fn checks(&mut self, at: LineColumn, end: LineColumn, answer: Answer) {
        let answer = match answer {
            Answer::Plain => self.seen_to.get(&end).copied().unwrap_or(answer),
            answer => answer,
        };
        if [Answer::Handled, Answer::Tried].contains(&answer) {
            return;
        }
        if self.fails == Fails::No || self.macros || answer == Answer::Unsure {
            self.report(at, "this checks the id and answers a `Result`: say what an error does");
        } else {
            self.edits.push(Edit { from: end, to: end, text: "?" });
        }
    }

    /// A function's body, with what its parameters are and what it returns.
    fn body(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let fails = match &signature.output {
            syn::ReturnType::Type(_, answer) => fails(answer, self.imports),
            syn::ReturnType::Default => Fails::No,
        };
        let mut seen_to = BTreeMap::new();
        if matches!(&signature.output, syn::ReturnType::Type(_, answer) if is_result_type(answer)) {
            // It answered a platform or an identity before.
            answered(block.stmts.last(), Answer::Handled, &mut seen_to);
            Returns(&mut seen_to).visit_block(block);
        }
        let mut inner = Calls {
            imports: self.imports,
            tokens: self.tokens,
            scopes: vec![BTreeMap::new()],
            ends: vec![block.brace_token.span.close().start()],
            depth: 0,
            fails: if signature.asyncness.is_some() { Fails::No } else { fails },
            answer: Answer::Plain,
            seen_to,
            macros: false,
            edits: Vec::new(),
            manual: Vec::new(),
        };
        for input in &signature.inputs {
            if let syn::FnArg::Typed(input) = input
                && let syn::Pat::Ident(name) = &*input.pat
            {
                let kind = self.imports.kind_of_type(&input.ty);
                inner.know(&name.ident, name.mutability.map(|mutable| mutable.span), kind);
            }
        }
        inner.visit_block(block);
        self.edits.append(&mut inner.edits);
        self.manual.append(&mut inner.manual);
    }

    /// `visit`, of what is given to something that does `answer` with it.
    fn given_to(&mut self, answer: Answer, visit: impl FnOnce(&mut Self)) {
        self.answer = answer;
        visit(self);
        self.answer = Answer::Plain;
    }

    /// Names what is in a macro whose text is not a list of expressions.
    fn in_tokens(&mut self, stream: TokenStream) {
        const THERE: &str = "this may have to change, and no codemod writes in this macro: `run` \
                             takes the application itself, and an id is checked";
        let mut tokens = Vec::new();
        flat(stream, &mut tokens);
        for (at, token) in tokens.iter().enumerate() {
            let next = |words: &[&str]| {
                words.iter().enumerate().all(|(on, word)| text(&tokens, at + 1 + on) == *word)
            };
            let runs = token.text == "run" && next(&["(", "&", "mut"]);
            let checks = token.text == "with_app_id"
                || (token.text == "AppIdentity" && next(&[":", ":", "new"]));
            if runs || (checks && !is_seen_to(&tokens[at..])) {
                self.report(token.at, THERE);
            }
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

fn text(tokens: &[Token], at: usize) -> &str {
    tokens.get(at).map_or("", |token| token.text.as_str())
}

/// Whether the first call in `tokens` is given to a `?` or a method of `Result`.
fn is_seen_to(tokens: &[Token]) -> bool {
    let mut depth = 0_usize;
    let close = tokens.iter().position(|token| {
        match token.text.as_str() {
            "(" => depth += 1,
            ")" if depth == 1 => return true,
            ")" => depth = depth.saturating_sub(1),
            _ => {}
        }
        false
    });
    let Some(close) = close else { return false };
    match text(tokens, close + 1) {
        "?" => true,
        "." => by_method(text(tokens, close + 2)) == Answer::Handled,
        _ => false,
    }
}

fn is_result_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else { return false };
    path.path.segments.last().is_some_and(|last| last.ident == "Result")
}

/// Whether `pattern` takes a `Result` apart.
fn is_of_result(pattern: &syn::Pat) -> bool {
    match pattern {
        syn::Pat::TupleStruct(it) => {
            it.path.segments.last().is_some_and(|last| last.ident == "Ok" || last.ident == "Err")
        }
        syn::Pat::Or(it) => it.cases.iter().any(is_of_result),
        syn::Pat::Paren(it) => is_of_result(&it.pat),
        syn::Pat::Reference(it) => is_of_result(&it.pat),
        _ => false,
    }
}

/// Where the calls end that the last statement of a function or a block answers,
/// and what is `done` with that.
fn answered(last: Option<&syn::Stmt>, done: Answer, into: &mut BTreeMap<LineColumn, Answer>) {
    let Some(syn::Stmt::Expr(expr, None)) = last else { return };
    answers(expr, done, into);
}

fn answers(expr: &syn::Expr, done: Answer, into: &mut BTreeMap<LineColumn, Answer>) {
    match expr {
        syn::Expr::Call(_) | syn::Expr::MethodCall(_) => {
            into.insert(expr.span().end(), done);
        }
        syn::Expr::Paren(inner) => answers(&inner.expr, done, into),
        syn::Expr::Reference(inner) => answers(&inner.expr, done, into),
        syn::Expr::Block(inner) => answered(inner.block.stmts.last(), done, into),
        syn::Expr::Unsafe(inner) => answered(inner.block.stmts.last(), done, into),
        syn::Expr::If(inner) => {
            answered(inner.then_branch.stmts.last(), done, into);
            if let Some((_, other)) = &inner.else_branch {
                answers(other, done, into);
            }
        }
        syn::Expr::Match(inner) => {
            inner.arms.iter().for_each(|arm| answers(&arm.body, done, into));
        }
        _ => {}
    }
}

/// Where the calls end that a function's `return`s answer.
struct Returns<'a>(&'a mut BTreeMap<LineColumn, Answer>);

impl<'ast> Visit<'ast> for Returns<'_> {
    fn visit_expr_return(&mut self, node: &'ast syn::ExprReturn) {
        if let Some(expr) = &node.expr {
            answers(expr, Answer::Handled, self.0);
        }
        syn::visit::visit_expr_return(self, node);
    }
    // These return from somewhere else.
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

/// Whether a `?` of any error goes into what a function answers, by what the
/// names in it are: one that the application defines is not known.
fn fails(answer: &syn::Type, imports: &Imports) -> Fails {
    let any = |path: &[String]| path.first().is_some_and(|first| ANY_ERROR.contains(&&**first));
    let syn::Type::Path(path) = answer else { return Fails::No };
    let Some(last) = path.path.segments.last().filter(|last| last.ident == "Result") else {
        return Fails::No;
    };
    let Some(full) = imports.full(&segments(&path.path)) else { return Fails::No };
    let error = match &last.arguments {
        syn::PathArguments::AngleBracketed(arguments) => arguments.args.iter().nth(1),
        _ => None,
    };
    if any(&full) && error.is_none() {
        return Fails::Sent;
    }
    let Some(syn::GenericArgument::Type(syn::Type::Path(error))) = error else { return Fails::No };
    let named = segments(&error.path);
    let ends =
        |path: &[String], names: &[&str]| path.last().is_some_and(|last| names.contains(&&**last));
    let whole =
        imports.full(&named).is_some_and(|full| any(&full) && ends(&full, &["Error", "Report"]));
    if whole || imports.framework(&named).is_some_and(|full| ends(&full, &["AppError"])) {
        return Fails::Sent;
    }
    let Some(error) = error.path.segments.last() else { return Fails::No };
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
        let (pattern, typed) = match &node.pat {
            syn::Pat::Type(typed) => (&*typed.pat, Some(&*typed.ty)),
            pattern => (pattern, None),
        };
        if let (Some(init), Some(until)) = (&node.init, self.ends.last().copied()) {
            let end = init.expr.span().end();
            let later = match pattern {
                _ if typed.is_some_and(is_result_type) => Answer::Handled,
                syn::Pat::Ident(name) => self.answer_of(&name.ident.to_string(), end, until),
                pattern if is_of_result(pattern) => Answer::Handled,
                _ => Answer::Plain,
            };
            answers(&init.expr, later, &mut self.seen_to);
        }
        syn::visit::visit_local(self, node);
        let syn::Pat::Ident(name) = pattern else { return };
        let made = node.init.as_ref().map_or(Kind::Other, |init| self.kind(&init.expr));
        // `Result<HostPlatform, _>` is as good as one: it is taken apart later.
        let typed = typed.filter(|ty| !is_result_type(ty));
        let kind = typed.map_or(made, |ty| self.imports.kind_of_type(ty));
        let whole =
            !matches!(node.init.as_ref().map(|init| &*init.expr), Some(syn::Expr::Reference(_)));
        let kind = if kind == Kind::Application && !whole { Kind::Borrowed } else { kind };
        self.know(&name.ident, name.mutability.map(|mutable| mutable.span), kind);
    }

    fn visit_expr_try(&mut self, node: &'ast syn::ExprTry) {
        self.given_to(Answer::Tried, |calls| calls.visit_expr(&node.expr));
    }

    fn visit_expr_match(&mut self, node: &'ast syn::ExprMatch) {
        let apart = node.arms.iter().any(|arm| is_of_result(&arm.pat));
        let answer = if apart { Answer::Handled } else { Answer::Plain };
        self.given_to(answer, |calls| calls.visit_expr(&node.expr));
        for arm in &node.arms {
            self.visit_arm(arm);
        }
    }

    fn visit_expr_let(&mut self, node: &'ast syn::ExprLet) {
        let answer = if is_of_result(&node.pat) { Answer::Handled } else { Answer::Plain };
        self.given_to(answer, |calls| calls.visit_expr(&node.expr));
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let list = Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
        let Ok(list) = node.parse_body_with(list) else {
            self.in_tokens(node.tokens.clone());
            return;
        };
        let name = node.path.segments.last().map(|last| last.ident.to_string());
        // `matches!` and `assert_matches!` take a pattern.
        let apart = name.is_some_and(|name| name.ends_with("matches"));
        let before = std::mem::replace(&mut self.macros, true);
        for expr in &list {
            let answer = if apart { Answer::Handled } else { Answer::Plain };
            self.given_to(answer, |calls| calls.visit_expr(expr));
        }
        self.macros = before;
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let answer = std::mem::replace(&mut self.answer, Answer::Plain);
        let method = node.method.to_string();
        let kind = self.kind(&node.receiver);
        if method == "run"
            && let (Some(argument), 1) = (node.args.first(), node.args.len())
        {
            match kind {
                Kind::Platform => self.given(argument, answer == Answer::Tried),
                Kind::Own => {}
                _ => self.given_somewhere(argument),
            }
        }
        if method == "with_app_id" {
            let (at, end) = (node.method.span().start(), node.paren_token.span.close().end());
            match kind {
                Kind::Platform => self.checks(at, end, answer),
                Kind::Own => {}
                _ => self.checks_somewhere(at, end, answer),
            }
        }
        self.given_to(by_method(&method), |calls| calls.visit_expr(&node.receiver));
        for argument in &node.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        let answer = std::mem::replace(&mut self.answer, Answer::Plain);
        if let syn::Expr::Path(path) = &*node.func {
            if self.is_identity(&path.path) {
                self.checks(path.span().start(), node.paren_token.span.close().end(), answer);
            }
            let full = self.imports.framework(&segments(&path.path));
            let runs = full.is_some_and(|full| full == ["rustnative_host", "run"]);
            if runs && let Some(argument) = node.args.first() {
                self.given(argument, answer == Answer::Tried);
            }
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        // What is around a call and is not one hands nothing on.
        if !matches!(
            node,
            syn::Expr::MethodCall(_)
                | syn::Expr::Call(_)
                | syn::Expr::Paren(_)
                | syn::Expr::Reference(_)
        ) {
            self.answer = Answer::Plain;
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
            let why = format!("{NOT_READ} ({why}); nothing was changed");
            return unchanged(vec![(line, 0, why)]);
        }
    };
    let mut tokens = Vec::new();
    flat(stream, &mut tokens);
    let mut imports = Imports::default();
    imports.visit_file(&file);
    Fields(&mut imports).visit_file(&file);
    let mut calls = Calls {
        imports: &imports,
        tokens: &tokens,
        scopes: Vec::new(),
        ends: Vec::new(),
        depth: 0,
        fails: Fails::No,
        answer: Answer::Plain,
        seen_to: BTreeMap::new(),
        macros: false,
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
             use crate::Runner;\nfn main() -> {answer} {{\n{body}\n}}\n"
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
            // It may be a platform.
            (format!("{MADE} mine.run(&mut app)?; Ok(())"), 0, 1),
            (
                format!(
                    "{MADE} let mut p = match b {{ true => tui(), _ => gui() }}; p.run(&mut app)?; Ok(())"
                ),
                0,
                1,
            ),
            // Not the framework's platform, or nothing that runs.
            (format!("{MADE} Runner::new().run(&mut app)?; Ok(())"), 0, 0),
            (format!("{MADE} self.run(&mut app)?; Ok(())"), 0, 0),
            // Either may answer a platform of the framework's.
            (format!("{MADE} self.platform().run(&mut app)?; Ok(())"), 0, 1),
            (format!("{MADE} Runner::platform().run(&mut app)?; Ok(())"), 0, 1),
            (
                "let p = match b { true => tui(), _ => gui() }; go(p.with_app_id(ID)); Ok(())"
                    .into(),
                0,
                1,
            ),
            (
                "let p = match b { true => tui(), _ => gui() }; go(p.with_app_id(ID)?); Ok(())"
                    .into(),
                0,
                0,
            ),
            ("go(Runner::new().with_app_id(ID)); Ok(())".into(), 0, 0),
            ("mine.run(&mut job)?; Ok(())".into(), 0, 0),
            (format!("{MADE} HostPlatform::new().run(app)?; Ok(())"), 0, 0),
            // In a macro.
            (format!("{MADE} assert!(HostPlatform::new().run(&mut app).is_ok()); Ok(())"), 0, 1),
            (format!("{MADE} mine! {{ it => HostPlatform::new().run(&mut app); }} Ok(())"), 0, 1),
            ("show!(AppIdentity::new(ID, NAME)); Ok(())".into(), 0, 1),
            ("mine! { it => AppIdentity::new(ID, NAME); } Ok(())".into(), 0, 1),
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

    // Found in review: each of these got a second `?`, or was named on every
    // run, in a project that had done its part by hand.
    #[test]
    fn what_was_done_by_hand_is_left_alone() {
        const ID: &str = "HostPlatform::new().with_app_id(ID)";
        for body in [
            "match AppIdentity::new(ID, NAME) { Ok(id) => go(id), Err(error) => tell(&error) }"
                .into(),
            "if let Ok(id) = AppIdentity::new(ID, NAME) { go(id) }".into(),
            "while let Err(error) = AppIdentity::new(ID, NAME) { tell(&error) }".into(),
            "let Ok(id) = AppIdentity::new(ID, NAME) else { return end() };".into(),
            "assert!(matches!(AppIdentity::new(ID, NAME), Err(_)));".into(),
            "assert!(AppIdentity::new(ID, NAME).is_ok());".into(),
            "mine! { it => AppIdentity::new(ID, NAME)?; it => p.with_app_id(ID).unwrap(); }".into(),
            format!("let made = {ID}; match made {{ Ok(p) => go(p), Err(error) => tell(&error) }}"),
            format!("let made = {ID}; if let Err(error) = &made {{ tell(error) }}"),
            format!("let made = {ID}; let p = made?;"),
            format!("let made = {ID}; let p = made.unwrap();"),
            format!("let made: Result<HostPlatform, InvalidAppId> = {ID};"),
            format!("let made = if dev {{ {ID} }} else {{ {ID} }}; let p = made?;"),
            format!(
                "let made = match b {{ true => {ID}, _ => {{ log(); {ID} }} }}; go(made.unwrap());"
            ),
            "match &AppIdentity::new(ID, NAME) { Ok(id) => go(id), Err(error) => tell(error) }"
                .into(),
            format!("let made = {ID}; {{ let made = 3; go(made); }} let p = made?;"),
            format!("let made = {ID}; let made = made?; go(made);"),
            format!("let p = {ID}.context(\"an id\")?;"),
            format!("let p = {ID}.with_context(|| \"an id\")?;"),
            format!("let p = {ID}.inspect_err(|error| tell(error))?;"),
        ] {
            for answer in [ANY, "anyhow::Result<()>", "()"] {
                let done = function(answer, &body);
                assert_eq!((done.edits, done.manual), (0, Vec::new()), "{answer}: {body}");
            }
        }
        // The function answers it.
        for body in [ID.to_owned(), format!("if b {{ return {ID}; }} {ID}")] {
            let done = function("Result<HostPlatform, InvalidAppId>", &body);
            assert_eq!((done.edits, done.manual), (0, Vec::new()), "{body}");
        }
        // What is only used further is not done, and an unknown method is asked of.
        for (body, edits, manual) in [
            ("let id = AppIdentity::new(ID, NAME); go(id.clone()); go(&id.name); Ok(())", 1, 0),
            // Of another that has the name.
            (
                "let id = AppIdentity::new(ID, NAME); go(id); let user = args.id.unwrap(); Ok(())",
                1,
                0,
            ),
            (
                "let id = AppIdentity::new(ID, NAME); go(id); let id = other(); go(id?); Ok(())",
                1,
                0,
            ),
            (
                "let id = AppIdentity::new(ID, NAME); { let mut id = other(); id?; } go(id); Ok(())",
                1,
                0,
            ),
            (
                "let id = if b { AppIdentity::new(ID, NAME) } else { AppIdentity::new(OF, NAME) }; go(id); Ok(())",
                2,
                0,
            ),
            ("let id = AppIdentity::new(ID, NAME).logged()?; Ok(())", 0, 1),
            ("let id = AppIdentity::new(ID, NAME); go(id.logged()); Ok(())", 0, 1),
        ] {
            let done = function(ANY, body);
            assert_eq!((done.edits, done.manual.len()), (edits, manual), "{body}: {done:?}");
        }
    }

    // Found in review: they were passed over without a word.
    #[test]
    fn what_a_struct_holds_and_what_a_function_is_given_is_named() {
        let head =
            "use rustnative_core::{Application, Platform};\nuse rustnative_host::HostPlatform;\n";
        for (code, manual) in [
            (
                "fn start(platform: &mut impl Platform, app: &mut Application) { platform.run(app) }",
                1,
            ),
            (
                "fn start<P: Platform>(platform: &mut P, app: &mut Application) { platform.run(app) }",
                1,
            ),
            (
                "struct Shell { platform: HostPlatform, app: Application }\n\
                 impl Shell { fn go(&mut self) { self.platform.run(&mut self.app) } }",
                1,
            ),
            (
                "struct Shell { platform: Mine, app: Application }\n\
                 impl Shell { fn go(&mut self) { self.platform.run(&mut self.app) } }",
                1,
            ),
            ("struct Mine;\nfn go(mine: &mut Mine, app: &mut Application) { mine.run(app) }", 0),
        ] {
            let done = rust(&format!("{head}{code}\n"));
            assert_eq!((done.edits, done.manual.len()), (0, manual), "{code}: {done:?}");
        }
        // One that is given whole needs no `mut` any more.
        let done = rust(&format!(
            "{head}fn go(mut app: Application) {{ let _ = HostPlatform::new().run(&mut app); }}\n"
        ));
        assert_eq!((done.edits, done.manual.len()), (2, 0), "{done:?}");
        assert!(
            done.text.contains("fn go(app: Application) { let _ = HostPlatform::new().run(app); }")
        );
    }

    // Found in review: an application's own `AppError` got a `?` that it may
    // have no `From` for.
    #[test]
    fn whose_error_it_is_goes_by_what_the_file_says() {
        for (head, answer, edits) in [
            ("use rustnative_core::AppError;", "Result<(), AppError>", 1),
            ("", "Result<(), rustnative_core::AppError>", 1),
            ("use crate::AppError;", "Result<(), AppError>", 0),
            ("enum AppError {}", "Result<(), AppError>", 0),
            ("", "Result<(), AppError>", 0),
            ("use anyhow::Result;", "Result<()>", 1),
            ("use color_eyre::eyre::Result;", "Result<()>", 1),
            ("use anyhow::Result;\nmod tests { use anyhow::Result; }", "Result<()>", 1),
            ("", "anyhow::Result<(), Mine>", 0),
            ("", "Result<(), anyhow::Error>", 1),
            ("use std::io::Result;", "Result<()>", 0),
            ("type Result<T> = std::result::Result<T, Mine>;", "Result<()>", 0),
        ] {
            let done = rust(&format!(
                "{head}\nuse rustnative_host::AppIdentity;\n\
                 fn main() -> {answer} {{ let id = AppIdentity::new(ID, NAME); Ok(()) }}\n"
            ));
            assert_eq!(
                (done.edits, done.manual.len()),
                (edits, 1 - edits),
                "{head} {answer}: {done:?}"
            );
        }
        // What the run fails with is another type than before.
        let run = "let app = Application::new(Root, w); HostPlatform::new().run(&mut app)?; Ok(())";
        let done = function("Result<(), WindowsError>", run);
        assert_eq!((done.edits, done.manual.len()), (1, 1), "{done:?}");
        assert!(done.manual[0].2.contains("`RunError`"));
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
