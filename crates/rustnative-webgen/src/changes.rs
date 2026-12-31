//! What a sort's function may change outside itself. Only what is seen to
//! change nothing is taken: each kind of expression, each method and each
//! function it may use is named here, so one that is new to the subset is
//! refused until somebody has looked at it.

use std::collections::{HashMap, HashSet};

use proc_macro2::{Span, TokenStream, TokenTree};
use syn::visit::Visit;

use crate::emit::unraw;
use crate::expr::{R, bare};
use crate::ir::V;
use crate::items::{Cx, FnSig, Module, Receiver};
use crate::ty::{IntK, Ty, is_own};

/// The methods that only read what they are called on, and call no function.
const READING: &[&str] = &[
    "abs",
    "abs_diff",
    "acos",
    "as_deref",
    "as_ref",
    "as_str",
    "asin",
    "atan",
    "atan2",
    "borrow",
    "cbrt",
    "ceil",
    "chain",
    "chars",
    "checked_add",
    "checked_div",
    "checked_mul",
    "checked_rem",
    "checked_sub",
    "clamp",
    "clone",
    "cloned",
    "cmp",
    "collect",
    "concat",
    "contains",
    "copied",
    "cos",
    "count",
    "day",
    "ends_with",
    "enumerate",
    "eq",
    "eq_ignore_ascii_case",
    "err",
    "exp",
    "expect",
    "first",
    "flatten",
    "floor",
    "fract",
    "get",
    "hypot",
    "into",
    "into_iter",
    "into_vec",
    "is_alphabetic",
    "is_alphanumeric",
    "is_ascii_alphabetic",
    "is_ascii_digit",
    "is_ascii_lowercase",
    "is_ascii_punctuation",
    "is_ascii_uppercase",
    "is_empty",
    "is_err",
    "is_finite",
    "is_infinite",
    "is_lowercase",
    "is_nan",
    "is_negative",
    "is_none",
    "is_numeric",
    "is_ok",
    "is_positive",
    "is_power_of_two",
    "is_sign_negative",
    "is_some",
    "is_uppercase",
    "is_whitespace",
    "iter",
    "join",
    "last",
    "len",
    "len_utf8",
    "lines",
    "ln",
    "log",
    "log10",
    "log2",
    "max",
    "min",
    "month",
    "ne",
    "ok",
    "ok_or",
    "or",
    "parse",
    "partial_cmp",
    "pow",
    "powf",
    "powi",
    "product",
    "rem_euclid",
    "repeat",
    "rev",
    "round",
    "saturating_add",
    "saturating_mul",
    "saturating_sub",
    "signum",
    "sin",
    "skip",
    "split",
    "split_whitespace",
    "sqrt",
    "starts_with",
    "step_by",
    "sum",
    "tan",
    "then_some",
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_degrees",
    "to_digit",
    "to_lowercase",
    "to_owned",
    "to_radians",
    "to_string",
    "to_uppercase",
    "to_vec",
    "trim",
    "trim_end",
    "trim_start",
    "trunc",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "xor",
    "year",
    "zip",
];

/// The methods that change what they are called on, or may: the function may
/// call them on what is its own.
const WRITING: &[&str] = &[
    "all",
    "any",
    "append",
    "as_deref_mut",
    "as_mut",
    "by_ref",
    "clear",
    "dedup",
    "drain",
    "extend",
    "extend_from_slice",
    "find",
    "first_mut",
    "get_mut",
    "insert",
    "insert_str",
    "iter_mut",
    "last_mut",
    "next",
    "nth",
    "pop",
    "position",
    "push",
    "push_str",
    "remove",
    "replace",
    "retain",
    "reverse",
    "sort",
    "sort_by",
    "sort_by_cached_key",
    "sort_by_key",
    "sort_unstable",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "swap",
    "swap_remove",
    "take",
    "truncate",
];

/// The methods whose last argument is a function that they call.
const CALLING: &[&str] = &[
    "all",
    "and_then",
    "any",
    "filter",
    "filter_map",
    "find",
    "flat_map",
    "fold",
    "for_each",
    "is_err_and",
    "is_none_or",
    "is_ok_and",
    "is_some_and",
    "map",
    "map_err",
    "map_or",
    "map_or_else",
    "max_by_key",
    "min_by_key",
    "ok_or_else",
    "or_else",
    "position",
    "retain",
    "sort_by",
    "sort_by_cached_key",
    "sort_by_key",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "unwrap_or_else",
];

/// Methods that only read their arguments: a `&mut` may be one.
const LOOKING: &[&str] = &[
    "cmp",
    "contains",
    "ends_with",
    "eq",
    "eq_ignore_ascii_case",
    "extend_from_slice",
    "ne",
    "partial_cmp",
    "push_str",
    "starts_with",
];

/// The functions that belong to no value: they make one, or write only to the
/// `&mut` they are given.
const FUNCTIONS: &[(&str, &str)] = &[
    ("Arc", "new"),
    ("Box", "new"),
    ("From", "from"),
    ("Into", "into"),
    ("Rc", "new"),
    ("String", "from"),
    ("String", "new"),
    ("String", "with_capacity"),
    ("Vec", "from"),
    ("Vec", "new"),
    ("Vec", "with_capacity"),
    ("char", "from"),
    ("char", "from_u32"),
    ("cmp", "max"),
    ("cmp", "min"),
    ("mem", "replace"),
    ("mem", "swap"),
    ("mem", "take"),
];

/// What a refusal calls a function without a name.
const UNNAMED: &str = "{ .. }";

/// The functions of the module that are seen to change nothing but what they
/// are given: by type, which is empty for a free one, and by name.
pub(crate) type Harmless = HashSet<(String, String)>;

/// Looks for what a function may change outside itself. What it does not
/// know, it takes for a change.
struct Changes<'a, 'b> {
    module: &'a Module,
    /// The module's functions taken for harmless.
    harmless: &'a Harmless,
    /// Where the function is written, when it is a closure.
    cx: Option<&'a Cx<'b>>,
    /// The type that `Self` is.
    self_ty: Option<&'a str>,
    /// The names the function binds itself, by scope, and whether each is a
    /// closure seen here, which may be called.
    own: Vec<HashMap<String, bool>>,
    /// The first thing it may change.
    found: Option<String>,
    /// Whether it may write to a variable that is not its own.
    wrote: bool,
    /// Whether it may give away a variable that is not its own.
    gave: bool,
}

impl Changes<'_, '_> {
    fn found(&mut self, name: impl Into<String>) {
        self.found.get_or_insert_with(|| name.into());
    }

    /// Whether `name` is the function's own, and then whether it is a closure
    /// seen here.
    fn own(&self, name: &str) -> Option<bool> {
        self.own.iter().rev().find_map(|scope| scope.get(name).copied())
    }

    /// `place` is written. It must be the function's own, or a part of it, or
    /// what a method or a function gave, which is looked at by itself.
    fn written(&mut self, place: &syn::Expr) {
        match bare(place) {
            syn::Expr::Field(field) => self.written(&field.base),
            syn::Expr::Index(index) => self.written(&index.expr),
            syn::Expr::Unary(unary) => self.written(&unary.expr),
            syn::Expr::Tuple(tuple) => tuple.elems.iter().for_each(|it| self.written(it)),
            syn::Expr::Array(array) => array.elems.iter().for_each(|it| self.written(it)),
            syn::Expr::Path(path) => {
                let name = path.path.get_ident().map(unraw);
                if name.as_ref().is_none_or(|name| self.own(name).is_none()) {
                    self.wrote = true;
                    self.found(name.unwrap_or_else(|| crate::ty::written(&path.path)));
                }
            }
            syn::Expr::Infer(_)
            | syn::Expr::MethodCall(_)
            | syn::Expr::Call(_)
            | syn::Expr::Lit(_)
            | syn::Expr::Macro(_)
            | syn::Expr::Range(_)
            | syn::Expr::Reference(_)
            | syn::Expr::Struct(_) => {}
            _ => self.found(UNNAMED),
        }
    }

    /// `value` is taken as it is, and may be written to by its next owner.
    fn given(&mut self, value: &syn::Expr) {
        match bare(value) {
            syn::Expr::Field(field) => self.given(&field.base),
            // Out of a `Box`.
            syn::Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => {
                self.given(&unary.expr);
            }
            // A function's name counts too: a variable can have the same.
            syn::Expr::Path(path) => {
                let name = path.path.get_ident().map(unraw);
                self.gave |= name.is_some_and(|name| name != "None" && self.own(&name).is_none());
            }
            _ => {}
        }
    }

    /// `path` is named, to be read when `reads`, or else handed on: to a
    /// function, to another name, to a `match`. A `&mut` can be written
    /// through then.
    fn named(&mut self, path: &syn::ExprPath, reads: bool) {
        let Some(name) = path.path.get_ident().map(unraw) else {
            // A constant, a variant, or a function.
            let last = path.path.segments.last().map(|it| unraw(&it.ident)).unwrap_or_default();
            if !last.starts_with(char::is_uppercase) && !self.known(path) {
                self.found(crate::ty::written(&path.path));
            }
            return;
        };
        if self.own(&name).is_some() {
            return;
        }
        if let Some(binding) = self.cx.and_then(|cx| cx.lookup(&name)) {
            let lent = binding.mut_ref || holds_mut(&binding.ty);
            if lent && !reads || matches!(binding.ty, Ty::Effects(_)) {
                self.found(name);
            }
        } else if !name.starts_with(char::is_uppercase) && !self.known(path) {
            self.found(name);
        }
    }

    /// An operand that is only read, whatever it is.
    fn read(&mut self, expr: &syn::Expr) {
        match bare(expr) {
            syn::Expr::Path(path) => self.named(path, true),
            syn::Expr::Field(field) => self.read(&field.base),
            syn::Expr::Index(index) => {
                self.read(&index.expr);
                self.visit_expr(&index.index);
            }
            syn::Expr::Unary(unary) => self.read(&unary.expr),
            syn::Expr::Reference(reference) if reference.mutability.is_none() => {
                self.read(&reference.expr);
            }
            other => self.visit_expr(other),
        }
    }

    /// The module's own function that `path` names, and its type's name.
    fn of_module(&self, path: &syn::Path) -> Option<(&FnSig, (String, String))> {
        let name = unraw(&path.segments.last()?.ident);
        if is_own(path, 0) {
            let sig = self.module.fns.get(&name)?;
            return Some((sig, (String::new(), name)));
        }
        let key = (self.owner(path)?, name);
        self.module.methods.get(&key).filter(|_| is_own(path, 1)).map(|sig| (sig, key))
    }

    /// The type, or the module, before the last name of `path`.
    fn owner(&self, path: &syn::Path) -> Option<String> {
        let owner = unraw(&path.segments.iter().rev().nth(1)?.ident);
        if owner == "Self" { self.self_ty.map(ToOwned::to_owned) } else { Some(owner) }
    }

    /// Whether a call of the function that `path` names changes nothing but
    /// what it is given.
    fn known(&self, path: &syn::ExprPath) -> bool {
        if path.qself.is_some() {
            return false;
        }
        let path = &path.path;
        if let Some(name) = path.get_ident().map(unraw) {
            if let Some(closure) = self.own(&name) {
                return closure;
            }
            if let Some((cx, binding)) = self.cx.and_then(|cx| Some((cx, cx.lookup(&name)?))) {
                return cx.harmless.contains(&binding.js);
            }
        }
        if let Some((_, key)) = self.of_module(path) {
            return self.harmless.contains(&key);
        }
        let Some(name) = path.segments.last().map(|it| unraw(&it.ident)) else { return false };
        let types = |name: &str| {
            self.module.structs.contains_key(name) || self.module.enums.contains_key(name)
        };
        let Some(owner) = self.owner(path) else {
            return matches!(name.as_str(), "Some" | "Ok" | "Err") || types(&name);
        };
        if owner == "self" || types(&owner) {
            // A variant, or a derived `default`, which asks those of the parts.
            return name.starts_with(char::is_uppercase) || name == "default" && self.defaults();
        }
        if matches!(name.as_str(), "take" | "unwrap_or_default") && !self.defaults() {
            return false;
        }
        let number = IntK::from_name(&owner).is_some() || matches!(owner.as_str(), "f32" | "f64");
        FUNCTIONS.contains(&(owner.as_str(), name.as_str()))
            || number && matches!(name.as_str(), "from" | "try_from")
            || (number || matches!(owner.as_str(), "String" | "Vec" | "Option" | "char" | "str"))
                && READING.contains(&name.as_str())
    }

    /// `function` is given to one that calls it.
    fn function(&mut self, function: &syn::Expr) {
        match bare(function) {
            syn::Expr::Closure(closure) => self.visit_expr_closure(closure),
            syn::Expr::Path(path) if self.known(path) => {}
            syn::Expr::Path(path) => self.found(crate::ty::written(&path.path)),
            syn::Expr::Reference(reference) if reference.mutability.is_none() => {
                self.function(&reference.expr);
            }
            _ => self.found(UNNAMED),
        }
    }

    /// The arguments of a function with these parameters, where it is known.
    fn arguments<'e>(
        &mut self,
        args: impl IntoIterator<Item = &'e syn::Expr>,
        params: Option<&[Ty]>,
    ) {
        for (index, arg) in args.into_iter().enumerate() {
            self.given(arg);
            match params.and_then(|params| params.get(index)) {
                Some(param) if !holds_mut(param) => self.read(arg),
                _ => self.visit_expr(arg),
            }
        }
    }

    fn call(&mut self, call: &syn::ExprCall) {
        let path = match bare(&call.func) {
            syn::Expr::Path(path) => path,
            closure => {
                self.function(closure);
                return self.arguments(&call.args, None);
            }
        };
        if !self.known(path) {
            self.found(crate::ty::written(&path.path));
        }
        let variable = path.path.get_ident().map(unraw).is_some_and(|name| {
            self.own(&name).is_some() || self.cx.is_some_and(|cx| cx.lookup(&name).is_some())
        });
        let known = self.of_module(&path.path).filter(|_| !variable);
        let known = known.map(|(sig, _)| (sig.receiver, sig.params.clone()));
        let mut args = call.args.iter();
        if let Some((Some(receiver), _)) = &known
            && let Some(this) = args.next()
        {
            if *receiver == Receiver::Value {
                self.given(this);
            }
            if *receiver == Receiver::Mut { self.visit_expr(this) } else { self.read(this) }
        }
        self.arguments(args, known.as_ref().map(|(_, params)| params.as_slice()));
    }

    /// The type of the module that `receiver` is known to be of. Its methods
    /// hide the built-in ones of their name.
    fn type_of(&self, receiver: &syn::Expr) -> Option<&str> {
        let syn::Expr::Path(path) = bare(receiver) else { return None };
        let name = unraw(path.path.get_ident()?);
        if name == "self" && self.self_ty.is_some() {
            return self.self_ty;
        }
        if self.own(&name).is_some() {
            return None;
        }
        match &self.cx?.lookup(&name)?.ty {
            Ty::Adt(name) => Some(name),
            _ => None,
        }
    }

    /// Whether a value may be made with `Default` unseen: a hand-written one
    /// is the module's own code.
    fn defaults(&self) -> bool {
        let mut written = self.module.methods.keys().filter(|(_, name)| name == "default");
        written.all(|key| self.harmless.contains(key))
    }

    fn method(&mut self, call: &syn::ExprMethodCall) {
        let name = unraw(&call.method);
        let mut own: Vec<(&(String, String), &FnSig)> =
            self.module.methods.iter().filter(|((_, method), _)| *method == name).collect();
        let mut built_in = true;
        if let Some(of) = self.type_of(&call.receiver)
            && own.iter().any(|((it, _), _)| it == of)
        {
            own.retain(|((it, _), _)| it == of);
            built_in = false;
        }
        // Where the receiver's type is not known here, the call may be of the
        // module's method or of the built-in one, and both must be harmless.
        // `text.replace(a, b)`; what a place held has one argument.
        let text = name == "replace" && call.args.len() == 2;
        let calls = built_in && CALLING.contains(&name.as_str());
        let writes = built_in && WRITING.contains(&name.as_str()) && !text;
        let known = text || calls || writes || READING.contains(&name.as_str());
        if own.iter().any(|(key, _)| !self.harmless.contains(*key))
            || own.is_empty() && !known
            || built_in && name == "unwrap_or_default" && !self.defaults()
        {
            self.found(name.clone());
        }
        if writes
            || own.is_empty() && !known
            || own.iter().any(|(_, sig)| sig.receiver == Some(Receiver::Mut))
        {
            self.written(&call.receiver);
        }
        let lends = |name: &str| {
            WRITING.contains(&name)
                || crate::methods::ONLY_READ.contains(&name)
                || ["as_", "to_", "trim", "chars"].iter().any(|it| name.starts_with(it))
        };
        let taken = |(_, sig): &(_, &FnSig)| sig.receiver == Some(Receiver::Value);
        if built_in && !lends(&name) || own.iter().any(taken) {
            self.given(&call.receiver);
        }
        // `into_iter` of a `&mut` lends each item to be written.
        if built_in && name == "into_iter" {
            self.visit_expr(&call.receiver);
        } else {
            self.read(&call.receiver);
        }
        let functions = match name.as_str() {
            _ if !calls => 0,
            "map_or_else" => 2,
            _ => 1,
        };
        let values = call.args.len().saturating_sub(functions);
        let looks = !built_in || !known || LOOKING.contains(&name.as_str());
        for (index, arg) in call.args.iter().enumerate() {
            self.given(arg);
            let lent = |(_, sig): &(_, &FnSig)| sig.params.get(index).is_none_or(holds_mut);
            if index >= values {
                self.function(arg);
            } else if looks && !own.iter().any(lent) {
                self.read(arg);
            } else {
                self.visit_expr(arg);
            }
        }
    }

    fn scoped(&mut self, inside: impl FnOnce(&mut Self)) {
        self.own.push(HashMap::new());
        inside(self);
        self.own.pop();
    }
}

/// Whether `let pat = init;` names a closure or a function that no later
/// assignment can replace by another. A closure's type is its own, so a `mut`
/// one, which writes to what it keeps, stays the same unless its type is
/// written (`fn(i32) -> i32`).
pub(crate) fn keeps_its_function(pat: &syn::Pat, init: &syn::Expr) -> bool {
    let (pat, typed) = match pat {
        syn::Pat::Type(typed) => (&*typed.pat, true),
        pat => (pat, false),
    };
    let syn::Pat::Ident(name) = pat else { return false };
    match bare(init) {
        syn::Expr::Closure(_) => name.mutability.is_none() || !typed,
        syn::Expr::Path(_) => name.mutability.is_none(),
        _ => false,
    }
}

/// Whether a value of type `ty` is or holds a `&mut`.
fn holds_mut(ty: &Ty) -> bool {
    match ty {
        Ty::Mut(_) => true,
        Ty::Vec(inner) | Ty::Array(inner) | Ty::Opt(inner) | Ty::Iter(inner, _) => holds_mut(inner),
        Ty::Tuple(items) => items.iter().any(holds_mut),
        Ty::Res(ok, err) => holds_mut(ok) || holds_mut(err),
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Changes<'_, '_> {
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        match expr {
            syn::Expr::Path(path) => {
                self.given(expr);
                self.named(path, false);
            }
            syn::Expr::Field(_) | syn::Expr::Index(_) => {
                self.given(expr);
                self.read(expr);
            }
            syn::Expr::Unary(unary) => {
                self.given(expr);
                self.read(&unary.expr);
            }
            syn::Expr::Reference(reference) => {
                if reference.mutability.is_some() {
                    self.written(&reference.expr);
                }
                self.read(&reference.expr);
            }
            syn::Expr::Assign(assign) => {
                self.written(&assign.left);
                self.visit_expr(&assign.right);
                self.read(&assign.left);
            }
            syn::Expr::Binary(binary) => {
                use syn::BinOp as B;
                if !matches!(
                    binary.op,
                    B::Add(_)
                        | B::Sub(_)
                        | B::Mul(_)
                        | B::Div(_)
                        | B::Rem(_)
                        | B::And(_)
                        | B::Or(_)
                        | B::BitXor(_)
                        | B::BitAnd(_)
                        | B::BitOr(_)
                        | B::Shl(_)
                        | B::Shr(_)
                        | B::Eq(_)
                        | B::Lt(_)
                        | B::Le(_)
                        | B::Ne(_)
                        | B::Ge(_)
                        | B::Gt(_)
                ) {
                    self.written(&binary.left);
                }
                self.read(&binary.left);
                self.read(&binary.right);
            }
            syn::Expr::Call(call) => self.call(call),
            syn::Expr::MethodCall(call) => self.method(call),
            syn::Expr::Array(_)
            | syn::Expr::Block(_)
            | syn::Expr::Break(_)
            | syn::Expr::Cast(_)
            | syn::Expr::Closure(_)
            | syn::Expr::Continue(_)
            | syn::Expr::ForLoop(_)
            | syn::Expr::Group(_)
            | syn::Expr::If(_)
            | syn::Expr::Infer(_)
            | syn::Expr::Let(_)
            | syn::Expr::Lit(_)
            | syn::Expr::Loop(_)
            | syn::Expr::Macro(_)
            | syn::Expr::Match(_)
            | syn::Expr::Paren(_)
            | syn::Expr::Range(_)
            | syn::Expr::Repeat(_)
            | syn::Expr::Return(_)
            | syn::Expr::Struct(_)
            | syn::Expr::Try(_)
            | syn::Expr::Tuple(_)
            | syn::Expr::While(_) => syn::visit::visit_expr(self, expr),
            _ => self.found(UNNAMED),
        }
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scoped(|it| syn::visit::visit_expr_closure(it, closure));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.scoped(|it| {
            it.visit_pat(&each.pat);
            it.visit_block(&each.body);
        });
    }

    // What an `if let` binds is there in its own branch alone.
    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.scoped(|it| {
            it.visit_expr(&branch.cond);
            it.visit_block(&branch.then_branch);
        });
        if let Some((_, other)) = &branch.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.scoped(|it| syn::visit::visit_expr_while(it, each));
    }

    // The value is computed before its names are there.
    fn visit_expr_let(&mut self, bound: &'ast syn::ExprLet) {
        self.visit_expr(&bound.expr);
        self.visit_pat(&bound.pat);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let mut closure = false;
        if let Some(init) = &local.init {
            closure = keeps_its_function(&local.pat, &init.expr)
                && match bare(&init.expr) {
                    syn::Expr::Path(path) => self.known(path),
                    _ => true,
                };
            self.visit_expr(&init.expr);
            if let Some((_, other)) = &init.diverge {
                self.visit_expr(other);
            }
        }
        self.visit_pat(&local.pat);
        let pat = match &local.pat {
            syn::Pat::Type(typed) => &*typed.pat,
            pat => pat,
        };
        if let (true, syn::Pat::Ident(pat), Some(scope)) = (closure, pat, self.own.last_mut()) {
            scope.insert(unraw(&pat.ident), true);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scoped(|it| syn::visit::visit_arm(it, arm));
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scoped(|it| syn::visit::visit_block(it, block));
    }

    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        if pat.by_ref.is_some() && pat.mutability.is_some() {
            self.found(unraw(&pat.ident));
        }
        if let Some(scope) = self.own.last_mut() {
            scope.insert(unraw(&pat.ident), false);
        }
        syn::visit::visit_pat_ident(self, pat);
    }

    // A function written inside could have the name of another.
    fn visit_item(&mut self, _: &'ast syn::Item) {
        self.found(UNNAMED);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name =
            mac.path.segments.last().map(|segment| unraw(&segment.ident)).unwrap_or_default();
        let tokens = mac.tokens.clone();
        let whole = match name.as_str() {
            "matches" => syn::parse::Parser::parse2(matched, tokens).map(|(value, pat, guard)| {
                self.read(&value);
                self.scoped(|it| {
                    it.visit_pat(&pat);
                    if let Some(guard) = &guard {
                        it.visit_expr(guard);
                    }
                });
            }),
            // It keeps its values.
            "vec" => {
                values(tokens, false).map(|values| values.iter().for_each(|it| self.visit_expr(it)))
            }
            "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "debug_assert_eq"
            | "debug_assert_ne" | "format" | "panic" | "todo" | "unimplemented" | "unreachable" => {
                values(tokens, true).map(|values| values.iter().for_each(|it| self.read(it)))
            }
            _ => {
                self.found(format!("{name}!"));
                values(tokens, true).map(|values| values.iter().for_each(|it| self.read(it)))
            }
        };
        if whole.is_err() {
            self.found(format!("{name}!"));
        }
    }
}

/// The arguments of `matches!`.
fn matched(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(syn::Expr, syn::Pat, Option<syn::Expr>)> {
    let value = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
    let guard = if input.peek(syn::Token![if]) {
        input.parse::<syn::Token![if]>()?;
        Some(input.parse()?)
    } else {
        None
    };
    input.parse::<Option<syn::Token![,]>>()?;
    Ok((value, pat, guard))
}

/// The values among a macro's arguments: `a, b` and `a; n`, and `name = a`
/// after the text of one that `formats`. Elsewhere that is an assignment.
fn values(tokens: TokenStream, formats: bool) -> syn::Result<Vec<syn::Expr>> {
    let parser = |input: syn::parse::ParseStream<'_>| {
        let mut values: Vec<syn::Expr> = Vec::new();
        while !input.is_empty() {
            let text = |value: &syn::Expr| {
                matches!(value, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(_), .. }))
            };
            if formats
                && values.iter().any(text)
                && input.peek(syn::Ident)
                && input.peek2(syn::Token![=])
                && !input.peek2(syn::Token![==])
            {
                input.parse::<syn::Ident>()?;
                input.parse::<syn::Token![=]>()?;
            }
            values.push(input.parse()?);
            if input.peek(syn::Token![;]) {
                input.parse::<syn::Token![;]>()?;
            } else if !input.is_empty() {
                input.parse::<syn::Token![,]>()?;
            }
        }
        Ok(values)
    };
    syn::parse::Parser::parse2(parser, tokens)
}

/// The functions among `items` that are seen to change nothing but what they
/// are given. All are taken for it first, since they may call one another;
/// then each that is not, and each that calls it, is left out.
pub(crate) fn harmless(module: &Module, items: &[syn::Item]) -> Harmless {
    let mut bodies = Vec::new();
    for item in items {
        match item {
            syn::Item::Fn(item) => bodies.push((String::new(), &item.sig, &*item.block)),
            syn::Item::Impl(item) => {
                let syn::Type::Path(of) = &*item.self_ty else { continue };
                let of = crate::ty::last_segment(&of.path);
                for inner in &item.items {
                    if let syn::ImplItem::Fn(function) = inner {
                        bodies.push((of.clone(), &function.sig, &function.block));
                    }
                }
            }
            _ => {}
        }
    }
    let key = |of: &String, sig: &syn::Signature| (of.clone(), unraw(&sig.ident));
    let mut harmless: Harmless = bodies.iter().map(|(of, sig, _)| key(of, sig)).collect();
    loop {
        let mut left = harmless.clone();
        for (of, sig, block) in &bodies {
            let self_ty = (!of.is_empty()).then_some(of.as_str());
            let own = vec![HashMap::from([("self".to_owned(), false)])];
            let mut changes = Changes {
                module,
                harmless: &harmless,
                cx: None,
                self_ty,
                own,
                found: None,
                wrote: false,
                gave: false,
            };
            for input in &sig.inputs {
                if let syn::FnArg::Typed(typed) = input {
                    changes.visit_pat(&typed.pat);
                }
            }
            changes.visit_block(block);
            if changes.found.is_some() || sig.asyncness.is_some() {
                left.remove(&key(of, sig));
            }
        }
        if left.len() == harmless.len() {
            return harmless;
        }
        harmless = left;
    }
}

/// What the closures of a module do with what they took.
#[derive(Debug, Default, Clone, Copy)]
pub struct Took {
    /// A `move` closure may write to it, or give it away to be written: a copy
    /// of that closure has one of its own (L7-F12).
    pub counts: bool,
    /// A closure without `move` may give it away (`let mut w = v;`): the
    /// browser's reads the variable itself, and so would its clone.
    pub gives: bool,
}

pub(crate) fn took(module: &Module, items: &[syn::Item]) -> Took {
    struct Closures<'a>(&'a Module, Took);
    impl<'ast> Visit<'ast> for Closures<'_> {
        fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
            let mut changes = Changes {
                module: self.0,
                harmless: &self.0.harmless,
                cx: None,
                self_ty: None,
                own: Vec::new(),
                found: None,
                wrote: false,
                gave: false,
            };
            changes.visit_expr_closure(closure);
            let moves = closure.capture.is_some();
            self.1.counts |= moves && (changes.wrote || changes.gave);
            self.1.gives |= !moves && changes.gave;
            syn::visit::visit_expr_closure(self, closure);
        }

        // Any macro may have one in its arguments, whatever it makes of them.
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            self.tokens(mac.tokens.clone());
        }
    }
    impl Closures<'_> {
        fn tokens(&mut self, tokens: TokenStream) {
            let tokens: Vec<TokenTree> = tokens.into_iter().collect();
            let mut after = false;
            for (at, token) in tokens.iter().enumerate() {
                let takes = matches!(token, TokenTree::Ident(word) if word == "move");
                // The arguments of a `move` closure, which was read whole.
                if std::mem::replace(&mut after, takes) && !takes {
                    continue;
                }
                match token {
                    TokenTree::Group(group) => self.tokens(group.stream()),
                    TokenTree::Punct(sign) if sign.as_char() != '|' => {}
                    TokenTree::Ident(_) if !takes => {}
                    TokenTree::Literal(_) => {}
                    _ => {
                        let rest = tokens[at..].iter().cloned().collect();
                        let closure = |input: syn::parse::ParseStream<'_>| {
                            let closure: syn::ExprClosure = input.parse()?;
                            input.parse::<TokenStream>()?;
                            Ok(closure)
                        };
                        match syn::parse::Parser::parse2(closure, rest) {
                            Ok(closure) => self.visit_expr_closure(&closure),
                            Err(_) if takes => self.1 = Took { counts: true, gives: true },
                            // The other `|` of its arguments, or an "or".
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    }
    let mut closures = Closures(module, Took::default());
    for item in items {
        closures.visit_item(item);
    }
    closures.1
}

impl Cx<'_> {
    fn looks(&self) -> Changes<'_, '_> {
        Changes {
            module: self.module,
            harmless: &self.module.harmless,
            cx: Some(self),
            self_ty: self.self_ty.as_deref(),
            own: Vec::new(),
            found: None,
            wrote: false,
            gave: false,
        }
    }

    /// What computing `expr` may change, if anything.
    pub(crate) fn changes(&self, expr: &syn::Expr) -> Option<String> {
        let mut changes = self.looks();
        changes.visit_expr(expr);
        changes.found
    }

    /// What a call of `function` may change outside itself, if anything. A
    /// sort calls its key function or comparator a different number of times,
    /// and on other elements, in the browser than in Rust, and its effects
    /// would show it (L7-F12).
    ///
    /// `function` is a closure written in its place, or the name of one or of
    /// a function: a value computed there could hold what it counts beside
    /// itself, and one handed in comes from where nobody looks.
    pub(crate) fn changes_when_called(&self, function: &syn::Expr) -> Option<String> {
        let mut changes = self.looks();
        changes.function(function);
        changes.found
    }

    /// Translates the `function` of a sort, `what`, which takes `params`, and
    /// refuses it when it may change something outside itself. A part of it
    /// that is not in the subset at all is refused as that.
    pub(crate) fn unchanging(
        &mut self,
        function: &mut syn::Expr,
        params: &[Ty],
        what: &str,
        why: &str,
        span: Span,
    ) -> R<V> {
        let changed = self.changes_when_called(function);
        let errors = self.errors.len();
        let value = crate::methods::closure_arg(self, function, params)?;
        let Some(name) = changed.filter(|_| self.errors.len() == errors) else {
            return Ok(value);
        };
        self.fail(
            span,
            &format!("{what} that may change something outside itself (`{name}`)"),
            &format!(
                "{why}; write the closure there, and call in it only what changes nothing: \
                 the module's own functions, and methods that read"
            ),
        )
    }
}
