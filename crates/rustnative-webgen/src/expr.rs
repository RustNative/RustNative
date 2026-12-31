//! Statements and expressions.
//!
//! Every expression translates to a [`V`]: statements that must run first
//! (`pre`), then a JavaScript expression. Control flow in value position —
//! an `if`, a `match`, a block, a `loop` that breaks with a value — becomes
//! statements assigning a temporary, so `return`, `break`, and `continue`
//! inside it mean what they mean in Rust (an arrow function around it would
//! change what they return from).
//!
//! The Rust is rewritten in the same walk: integer arithmetic becomes
//! `rt`'s checked arithmetic, and `rsx!` its builder expansion, so the Rust
//! that compiles is the Rust that was translated.

use proc_macro2::Span;
use quote::ToTokens;
use syn::spanned::Spanned;

use crate::changes::keeps_its_function;
use crate::compare::Written;
use crate::emit::{string, unraw};
use crate::ir::{Seq, V};
use crate::items::{Cx, FLOAT_SUFFIX, Shape, writable};
use crate::refuse;
use crate::ty::{FloatK, IntK, Ty, is_own, last_segment};

pub(crate) type R<T> = Result<T, ()>;

const RT: &str = "::rustnative_web::client::rt";

/// `expr` without the parentheses around it, which a function argument
/// does not need (and `unused_parens` would flag in the user's crate).
pub(crate) fn bare(mut expr: &syn::Expr) -> &syn::Expr {
    while let syn::Expr::Paren(inner) = expr {
        expr = &inner.expr;
    }
    expr
}

/// `rt::name::<kind>(args)`: the operator's integer type is named, so Rust
/// infers each operand from it as it does for the operator.
fn rt_call(name: &str, kind: &syn::Type, span: Span, args: &[&syn::Expr]) -> syn::Expr {
    let name = syn::Ident::new(name, span);
    let args = args.iter().map(|arg| bare(arg));
    syn::parse_quote_spanned!(span=> ::rustnative_web::client::rt::#name::<#kind>(#(#args),*))
}

/// Flattens statements and a value: `pre` then `js`.
pub fn seq(pre: Vec<String>, js: impl Into<String>, ty: Ty) -> V {
    V::with(pre, js, ty)
}

impl Cx<'_> {
    /// Records a refusal and fails the current expression.
    pub(crate) fn fail<T>(&mut self, span: Span, what: &str, why: &str) -> R<T> {
        self.error(refuse(span, what, why));
        Err(())
    }

    /// Runs `f` writing into a fresh writer; returns what it wrote.
    pub fn capture(&mut self, f: impl FnOnce(&mut Self)) -> String {
        let saved = std::mem::take(&mut self.w);
        f(self);
        let written = std::mem::replace(&mut self.w, saved);
        let (text, _) = written.finish();
        text.trim_end().to_owned()
    }

    /// An integer kind as a Rust type: a placeholder the function's
    /// resolved kind replaces when it ends, as a literal's kind may be
    /// decided by later use.
    pub fn kind_type(&mut self, kind: IntK, span: Span) -> syn::Type {
        self.kinds.push(kind);
        let name = syn::Ident::new(&format!("__rn_int_{}", self.kinds.len() - 1), span);
        syn::parse_quote!(#name)
    }

    // ------------------------------------------------------ blocks ----

    /// A function body: its statements, and its tail as the return value.
    pub fn body(&mut self, block: &mut syn::Block, ret: &Ty) {
        tail_macro(block);
        self.push_scope();
        let count = block.stmts.len();
        for (index, statement) in block.stmts.iter_mut().enumerate() {
            let last = index + 1 == count;
            match statement {
                syn::Stmt::Expr(expr, None) if last => {
                    if *ret == Ty::Unit {
                        self.statement_expr(expr);
                    } else if let Ok(value) = self.expr(expr, Some(ret)) {
                        let span = expr.span();
                        let js = self.flush(value);
                        self.w.line(&format!("return {js};"), Some(span));
                    }
                }
                other => self.stmt(other),
            }
        }
        self.pop_scope();
    }

    /// A block's statements; its tail, if any, assigned to `target`.
    pub fn block_into(
        &mut self,
        block: &mut syn::Block,
        target: Option<&str>,
        expect: Option<&Ty>,
    ) -> Ty {
        tail_macro(block);
        self.push_scope();
        let count = block.stmts.len();
        let mut ty = Ty::Unit;
        for (index, statement) in block.stmts.iter_mut().enumerate() {
            let last = index + 1 == count;
            match statement {
                syn::Stmt::Expr(expr, None) if last => match target {
                    Some(target) => {
                        if let Ok(value) = self.kept(expr, expect) {
                            ty = value.ty.clone();
                            let span = expr.span();
                            let js = self.flush(value);
                            self.w.line(&format!("{target} = {js};"), Some(span));
                        }
                    }
                    None => self.statement_expr(expr),
                },
                other => self.stmt(other),
            }
        }
        self.pop_scope();
        ty
    }

    pub fn stmt(&mut self, statement: &mut syn::Stmt) {
        match statement {
            syn::Stmt::Local(local) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "an unsupported local was already recorded as a diagnostic by `local`"
                )]
                let _ = self.local(local);
            }
            syn::Stmt::Expr(expr, _) => self.statement_expr(expr),
            syn::Stmt::Macro(mac) => {
                let span = mac.span();
                let mut expr = syn::Expr::Macro(syn::ExprMacro {
                    attrs: mac.attrs.clone(),
                    mac: mac.mac.clone(),
                });
                self.statement_expr(&mut expr);
                if let syn::Expr::Macro(rewritten) = expr {
                    mac.mac = rewritten.mac;
                } else {
                    // An `rsx!` expanded in statement position: keep the
                    // statement's value discarded.
                    *statement = syn::Stmt::Expr(expr, Some(syn::Token![;](span)));
                }
            }
            syn::Stmt::Item(item) => {
                self.error(refuse(
                    item.span(),
                    "an item inside a function",
                    "declare it in the module",
                ));
            }
        }
    }

    fn local(&mut self, local: &mut syn::Local) -> R<()> {
        let span = local.span();
        let (pat, declared) = match &local.pat {
            syn::Pat::Type(typed) => ((*typed.pat).clone(), Some(self.module.read(&typed.ty))),
            other => (other.clone(), None),
        };
        let Some(init) = &mut local.init else {
            // `let x;` assigned later.
            if let syn::Pat::Ident(ident) = &pat {
                let ty = declared.unwrap_or(Ty::Opaque("_".into()));
                let js = self.bind(&unraw(&ident.ident), ty);
                self.w.line(&format!("let {js};"), Some(span));
                return Ok(());
            }
            return self.fail(span, "a `let` without a value", "give it a value");
        };
        if let (Some(Ty::Mut(_)), _)
        | (_, syn::Expr::Reference(syn::ExprReference { mutability: Some(_), .. })) =
            (&declared, bare(&init.expr))
        {
            // `let r = &mut place;`: `r` is that place (L7-F12).
            let syn::Pat::Ident(pat_ident) = &pat else {
                return self.fail(
                    span,
                    "a pattern bound to a `&mut`",
                    "bind the `&mut` to a variable",
                );
            };
            if init.diverge.is_some() {
                return self.fail(
                    span,
                    "`let .. else` with a `&mut`",
                    "bind the `&mut` to a variable",
                );
            }
            let borrow = self.mut_place(&mut init.expr)?;
            let place = borrow.mutref.clone().unwrap_or_default();
            let ty = borrow.ty.clone();
            self.flush(borrow);
            self.alias_mut(&unraw(&pat_ident.ident), place, ty);
            return Ok(());
        }
        // Before the initializer is rewritten.
        let harmless = keeps_its_function(&local.pat, &init.expr)
            && self.changes_when_called(&init.expr).is_none();
        let ref_mut = binds_ref_mut(&pat);
        let genuine = matched_through_mut(self, &init.expr);
        let value = if ref_mut {
            // `ref mut` borrows the matched place itself (L7-F12).
            self.stable_place(&mut init.expr)?
        } else {
            match (&pat, &mut *init.expr) {
                (syn::Pat::Wild(_), syn::Expr::Tuple(tuple)) => {
                    self.tuple(tuple, declared.as_ref(), false)?
                }
                (_, init) => self.expr(init, declared.as_ref())?,
            }
        };
        let ty = match &declared {
            Some(declared) => self.unify(declared, &value.ty),
            None => value.ty.clone(),
        };
        if let Some((_, diverge)) = &mut init.diverge {
            // `let PAT = value else { .. };`
            let (scrutinee, _, through_mut) = self.scrutinee(value, span);
            let through_mut = through_mut && (genuine || !ref_mut);
            let (condition, bindings) = self.pattern(&pat, &scrutinee, &ty)?;
            crate::pat::bind_only(self.module, &mut local.pat);
            self.w.open(
                &format!("if (!({})) {{", condition.unwrap_or_else(|| "true".into())),
                Some(span),
            );
            self.push_scope();
            self.statement_expr(diverge);
            self.pop_scope();
            self.w.close("}");
            for (name, value, ty) in bindings {
                self.bind_pattern(&name, &value, ty, through_mut, Some(span));
            }
            return Ok(());
        }
        if let syn::Pat::Ident(pat_ident) = &pat
            && pat_ident.subpat.is_none()
            && !ref_mut
        {
            let name = unraw(&pat_ident.ident);
            if let Some(place) = value.mutref.clone() {
                // `let r = other_ref;`, `let x =` an unwrapped `v.get_mut(0)`
                self.flush(value);
                self.alias_mut(&name, place, ty);
                return Ok(());
            }
            let js = self.flush(value);
            let variable = self.bind(&name, ty);
            self.w.line(&format!("let {variable} = {js};"), Some(span));
            if harmless {
                self.harmless.insert(variable);
            }
            return Ok(());
        }
        let (scrutinee, _, through_mut) = self.scrutinee(value, span);
        let through_mut = through_mut && (genuine || !ref_mut);
        let (_, bindings) = self.pattern(&pat, &scrutinee, &ty)?;
        for (name, value, ty) in bindings {
            self.bind_pattern(&name, &value, ty, through_mut, Some(span));
        }
        Ok(())
    }

    /// An expression in statement position.
    pub fn statement_expr(&mut self, expr: &mut syn::Expr) {
        let span = expr.span();
        let result: R<()> = match expr {
            syn::Expr::If(_) => self.if_expr(expr, None, None).map(|_| ()),
            syn::Expr::Match(_) => self.match_expr(expr, None, None).map(|_| ()),
            syn::Expr::Block(block) => self.unlabelled(block).map(|()| {
                self.w.open("{", Some(span));
                self.block_into(&mut block.block, None, None);
                self.w.close("}");
            }),
            syn::Expr::Loop(_) | syn::Expr::While(_) | syn::Expr::ForLoop(_) => {
                self.loop_expr(expr, None).map(|_| ())
            }
            syn::Expr::Return(ret) => {
                let value = match &mut ret.expr {
                    Some(value) => {
                        let expect = self.ret.clone();
                        self.expr(value, Some(&expect)).map(Some)
                    }
                    None => Ok(None),
                };
                value.map(|value| match value {
                    Some(value) => {
                        let js = self.flush(value);
                        self.w.line(&format!("return {js};"), Some(span));
                    }
                    None => self.w.line("return;", Some(span)),
                })
            }
            syn::Expr::Break(brk) => {
                let label = brk
                    .label
                    .as_ref()
                    .map(|label| format!(" {}", label_js(label)))
                    .unwrap_or_default();
                let named = brk.label.as_ref().map(label_js);
                if brk.expr.is_some() && named.is_some() && named != self.break_label {
                    // The value would be the innermost `loop`'s here.
                    self.fail(
                        span,
                        "a `break` that gives an outer loop its value",
                        "set a variable first",
                    )
                } else if let Some(value) = &mut brk.expr {
                    match self.break_target.clone().flatten() {
                        Some(target) => self.kept(value, None).map(|value| {
                            let ty = value.ty.clone();
                            let js = self.flush(value);
                            let known = self.break_ty.take().unwrap_or(Ty::Unit);
                            self.break_ty = Some(self.either(known, ty));
                            self.w.line(&format!("{target} = {js};"), Some(span));
                            self.w.line(&format!("break{label};"), Some(span));
                        }),
                        None => self.fail(
                            span,
                            "`break` with a value here",
                            "only a `loop` used as a value breaks with one",
                        ),
                    }
                } else {
                    self.w.line(&format!("break{label};"), Some(span));
                    Ok(())
                }
            }
            syn::Expr::Continue(cont) => {
                let label = cont
                    .label
                    .as_ref()
                    .map(|label| format!(" {}", label_js(label)))
                    .unwrap_or_default();
                self.w.line(&format!("continue{label};"), Some(span));
                Ok(())
            }
            _ => {
                let mark = self.w.mark();
                let result = self.expr_ref(expr, None).map(|value| {
                    let js = self.flush(value);
                    if !js.is_empty() && js != "undefined" && js != "null" {
                        self.w.line(&format!("{js};"), Some(span));
                    }
                });
                self.w.attribute(mark, span);
                result
            }
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the value is consumed only to end its borrow; errors were recorded as diagnostics"
        )]
        let _ = result;
    }

    /// Refuses a value of type `ty` where its type decides how it is written
    /// and it is not known yet: an `f32` would be written as an `f64`.
    pub(crate) fn learned(&mut self, ty: &Ty, span: Span) -> R<()> {
        if !ty.is_unseen() {
            return Ok(());
        }
        self.fail(
            span,
            "the text of a value whose type the translator does not see",
            "write the type where the variable is made, as in `let mut last: Option<f32> = None;`",
        )
    }

    /// Refuses a float in a pattern where the type of the value, `ty`, is not
    /// known yet: an `f32` is not equal to an `f64`'s literal.
    pub(crate) fn unlearned_float(&mut self, ty: &Ty, literal: &Ty, span: Span) -> R<()> {
        if !ty.is_unseen() || !matches!(literal, Ty::Float(_)) {
            return Ok(());
        }
        self.fail(
            span,
            "a float in a pattern for a value whose type the translator does not see",
            "write the type where the variable is made, as in `let mut last: Option<f32> = None;`",
        )
    }

    /// What a variable written without its type turns out to hold, once
    /// something of a known type is put in it: `place` is given a value of
    /// `ty`.
    pub(crate) fn learn(&mut self, place: &syn::Expr, ty: &Ty) {
        let syn::Expr::Path(path) = bare(place) else { return };
        let Some(name) = path.path.get_ident().map(unraw) else { return };
        let Some(known) = self.lookup(&name).map(|binding| binding.ty.clone()) else { return };
        if known.is_unseen() {
            let learned = self.unify(&known, ty);
            let bindings = self.scopes.iter_mut().rev().flat_map(|scope| scope.iter_mut().rev());
            if let Some((_, binding)) = bindings.into_iter().find(|(bound, _)| *bound == name) {
                binding.ty = learned;
            }
        }
    }

    // ------------------------------------------------- expressions ----

    /// A by-value read of `expr`: a `Copy` value read from a place is a
    /// copy, where JavaScript would share the object (L7-F12).
    pub(crate) fn expr(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let value = self.expr_ref(expr, expect)?;
        // `()` is `null`, and what a function gives that returns nothing is
        // not.
        let value = match value.js.as_str() {
            _ if value.ty != Ty::Unit => value,
            "null" => value,
            "undefined" => value.map(|_| "null".to_owned()),
            _ => value.map(|js| format!("({js}, null)")),
        };
        if let Some(expect) = expect {
            // A variable that holds a literal is what is expected of it.
            self.meet(expect, &value.ty);
        }
        if value.mutref.is_some()
            && self.module.took.counts
            && matches!(value.ty, Ty::Fn(..))
            && !matches!(expect, Some(Ty::Mut(_)))
        {
            // `&mut f` given as a function: it counts in `f`, and is no copy.
            return Ok(value.map(|js| format!("((...$a) => {js}(...$a))")));
        }
        if value.mutref.is_none() && reads_place(expr) && self.module.copies(&value.ty) {
            return Ok(value.map(|js| self.module.own(js)));
        }
        Ok(self.own_const(expr, value))
    }

    /// `value`, read from `expr`, as a value of its own if it is a constant
    /// or a part of one: naming a constant makes a new value in Rust, and a
    /// write into it (`self.draft = EMPTY; self.draft.rows.push(..)`) must
    /// not change the constant (web review 7).
    pub fn own_const(&self, expr: &syn::Expr, value: V) -> V {
        let mut root = bare(expr);
        loop {
            root = match root {
                syn::Expr::Field(field) => bare(&field.base),
                syn::Expr::Index(index) => bare(&index.expr),
                _ => break,
            };
        }
        let name = match root {
            syn::Expr::Path(path) => path.path.get_ident().map(unraw),
            _ => None,
        };
        let constant = name.is_some_and(|name| {
            self.module.const_values.contains(&name) && self.lookup(&name).is_none()
        });
        if constant && writable(&value.ty) { value.map(|js| self.module.own(js)) } else { value }
    }

    /// A by-value read of what is kept: an element, a branch's value, a
    /// closure's result. A `&mut` there would be kept as the value it
    /// borrows, and a write through it lost (L7-F12).
    pub(crate) fn kept(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let span = expr.span();
        let value = self.expr(expr, expect)?;
        if value.mutref.is_some() {
            return self.not_kept(span, value.ty);
        }
        Ok(value)
    }

    /// The refusal of a `&mut` to a `ty` that would be kept.
    pub(crate) fn not_kept(&mut self, span: Span, ty: Ty) -> R<V> {
        self.fail(
            span,
            &described(&Ty::Mut(Box::new(ty))),
            "a `&mut` is passed to a function, bound to a variable, or yielded by `iter_mut`; it is not stored",
        )
    }

    /// `expr` without the copy a by-value read makes: for what is read
    /// through (a field's base, a receiver, a scrutinee).
    pub(crate) fn expr_ref(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let value = self.expr_any(expr, expect)?;
        // `None` is `null`: `Some(x)` is `x`, so an `x` that can itself be
        // `null` (`()`, an `Option`) would read as `None` (L7-F12).
        if value.ty.collapsing_option(&|ty| self.module.nullable(ty)) {
            return self.fail(
                expr.span(),
                &described(&value.ty),
                "`Some(x)` is `x` in JavaScript, so an `Option` of `()` or of an `Option` would read `Some(None)` as `None`; use an enum",
            );
        }
        if let Ty::Mut(inner) = value.ty.clone() {
            // A `&mut` that is a value (a cell): the place it reads.
            let mut seq = Seq::new();
            let cell = seq.add_const(self, value);
            let place = format!("{}.$v", seq.get(cell));
            return Ok(seq.finish(place.clone(), *inner).borrowing(place));
        }
        if !mut_allowed(&value.ty) {
            return self.fail(
                expr.span(),
                &described_mut(&value.ty),
                "a `&mut` is passed to a function, bound to a variable, or yielded by `iter_mut`; it is not stored",
            );
        }
        Ok(value)
    }

    /// `expr` as a `&mut` borrow: `&mut place`, a `&mut` variable, or a
    /// value that is a `&mut` (`v.get_mut(0)`, unwrapped).
    pub(crate) fn mut_place(&mut self, expr: &mut syn::Expr) -> R<V> {
        match expr {
            syn::Expr::Paren(inner) => self.mut_place(&mut inner.expr),
            syn::Expr::Group(inner) => self.mut_place(&mut inner.expr),
            syn::Expr::Reference(reference) if reference.mutability.is_some() => {
                self.stable_place(&mut reference.expr)
            }
            other => {
                let span = other.span();
                let value = self.expr_ref(other, None)?;
                if value.mutref.is_some() {
                    return Ok(value);
                }
                self.fail(
                    span,
                    "writing through this",
                    "the subset writes through `&mut place` and the variables, parameters and `iter_mut` items that hold one",
                )
            }
        }
    }

    /// A place whose JavaScript reads and writes the same location however
    /// often and whenever it is evaluated: an index is read once, here, and
    /// checked here, as Rust checks it when it borrows.
    pub(crate) fn stable_place(&mut self, expr: &mut syn::Expr) -> R<V> {
        let span = expr.span();
        match expr {
            syn::Expr::Paren(inner) => self.stable_place(&mut inner.expr),
            syn::Expr::Group(inner) => self.stable_place(&mut inner.expr),
            syn::Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => {
                self.mut_place(&mut unary.expr)
            }
            syn::Expr::Path(path) if path.path.segments.len() == 1 && path.qself.is_none() => {
                let name = unraw(&path.path.segments[0].ident);
                match self.lookup(&name) {
                    Some(binding) => Ok(V::borrow(binding.js.clone(), binding.ty.clone())),
                    None if self.module.consts.contains_key(&name) => {
                        let value = self.expr(expr, None)?;
                        self.spill_place(value)
                    }
                    None => self.fail(
                        span,
                        &format!("`{name}`"),
                        "it is not a variable of this function",
                    ),
                }
            }
            syn::Expr::Field(field) => {
                let base = self.stable_place(&mut field.base)?;
                let value = self.field(&base, &field.member, span)?;
                let place = value.js.clone();
                Ok(value.borrowing(place))
            }
            syn::Expr::Index(index) => {
                let base = self.stable_place(&mut index.expr)?;
                let Ty::Vec(element) = base.ty.unarray() else {
                    return self.fail(
                        span,
                        "this index",
                        "only a `Vec` or an array is indexed in the subset",
                    );
                };
                let position = self.expr(&mut index.index, Some(&Ty::Int(IntK::Usize)))?;
                let mut seq = Seq::new();
                let base = seq.place(self, base);
                let position = seq.add(self, position);
                let at = self.temp();
                seq.statement(format!("const {at} = rn.idx({base}, {});", seq.get(position)));
                let place = format!("{base}[{at}]");
                Ok(seq.finish(place.clone(), *element).borrowing(place))
            }
            other => {
                // What a `&mut` borrows (`v.get_mut(0)`, unwrapped), or a
                // temporary: borrowed where it is made.
                let value = self.expr(other, None)?;
                if value.mutref.is_some() {
                    return Ok(value);
                }
                self.spill_place(value)
            }
        }
    }

    /// `value` in a variable of its own, as a place.
    fn spill_place(&mut self, value: V) -> R<V> {
        let ty = value.ty.clone();
        let mut seq = Seq::new();
        let index = seq.add(self, value);
        let temp = self.temp();
        seq.statement(format!("let {temp} = {};", seq.get(index)));
        Ok(seq.finish(temp.clone(), ty).borrowing(temp))
    }

    /// A cell (`{ $v }`) over `borrow`'s place, for a `&mut` parameter: the
    /// cell itself when the place is one's `$v`.
    pub fn cell(borrow: &V) -> String {
        let place = borrow.mutref.clone().unwrap_or_else(|| borrow.js.clone());
        if let Some(cell) = place.strip_suffix(".$v")
            && crate::ir::simple_read(cell)
            && !cell.contains('.')
        {
            return cell.to_owned();
        }
        crate::pat::cell_over(&place)
    }

    /// Binds a pattern's binding: a `&mut` one (an `iter_mut` item, a
    /// `get_mut` result) to the place its cell reads, one matched through a
    /// `&mut` (`match self`) to its place, and any other to a copy when
    /// its type is `Copy` (L7-F12).
    pub fn bind_pattern(
        &mut self,
        name: &str,
        value: &str,
        ty: Ty,
        through_mut: bool,
        span: Option<Span>,
    ) {
        match ty {
            Ty::Mut(inner) => {
                let cell = self.bind_cell(name, *inner);
                self.w.line(&format!("const {cell} = {value};"), span);
            }
            ty if through_mut => self.alias_mut(name, value.to_owned(), ty),
            ty => {
                let read =
                    if self.module.copies(&ty) { self.module.own(value) } else { value.to_owned() };
                let variable = self.bind(name, ty);
                self.w.line(&format!("let {variable} = {read};"), span);
            }
        }
    }

    /// A scrutinee: its JavaScript, read once, and whether it is matched
    /// through a `&mut` (its bindings are then places in it).
    pub fn scrutinee(&mut self, value: V, span: Span) -> (String, Ty, bool) {
        let ty = value.ty.clone();
        if let Some(place) = value.mutref.clone() {
            self.flush(value);
            return (place, ty, true);
        }
        let js = self.flush(value);
        let scrutinee = self.temp();
        self.w.line(&format!("const {scrutinee} = {js};"), Some(span));
        (scrutinee, ty, false)
    }

    /// The scrutinee of `pat`: the matched place itself when `pat` binds
    /// `ref mut` (its bindings then write into it), else its value.
    fn scrutinee_of(
        &mut self,
        expr: &mut syn::Expr,
        pat: &syn::Pat,
        span: Span,
    ) -> R<(String, Ty, bool)> {
        if !binds_ref_mut(pat) {
            let value = self.expr_ref(expr, None)?;
            // What the pattern binds is moved out of it.
            let value = self.own_const(expr, value);
            return Ok(self.scrutinee(value, span));
        }
        let genuine = matched_through_mut(self, expr);
        let value = self.stable_place(expr)?;
        let (scrutinee, ty, through_mut) = self.scrutinee(value, span);
        Ok((scrutinee, ty, through_mut && genuine))
    }

    fn expr_any(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let span = expr.span();
        match expr {
            syn::Expr::Lit(literal) => self.literal(&mut literal.lit, expect),
            syn::Expr::Paren(inner) => {
                let value = self.expr_ref(&mut inner.expr, expect)?;
                if value.mutref.is_some() {
                    return Ok(value);
                }
                Ok(value.map(|js| format!("({js})")))
            }
            syn::Expr::Group(inner) => self.expr_ref(&mut inner.expr, expect),
            // A `&mut` is a borrow of a place (L7-F12); a shared reference
            // reads what it refers to, which nothing changes while it lives.
            syn::Expr::Reference(reference) if reference.mutability.is_some() => {
                self.stable_place(&mut reference.expr)
            }
            // Of a `&mut` variable too: it is no `&mut` itself.
            syn::Expr::Reference(reference) => {
                Ok(self.expr_ref(&mut reference.expr, expect)?.map(str::to_owned))
            }
            syn::Expr::Path(path) => self.path_value(path, expect),
            syn::Expr::Unary(_) => self.unary(expr, expect),
            syn::Expr::Binary(_) => self.binary(expr, expect),
            syn::Expr::Assign(assign) => {
                // Rust evaluates the assigned value, then the place.
                if let syn::Expr::Path(path) = bare(&assign.left)
                    && let Some(ident) = path.path.get_ident()
                        && self.lookup(&unraw(ident)).is_some_and(|binding| binding.mut_ref) {
                            return self.fail(span, "reassigning a `&mut` variable", "assign through it with `*`, or bind a new one");
                        }
                let place = self.place(&mut assign.left)?;
                let ty = place.ty.clone();
                let value = self.expr(&mut assign.right, Some(&ty))?;
                self.unify(&ty, &value.ty);
                self.learn(&assign.left, &value.ty);
                let mut seq = Seq::new();
                let value = seq.add_written(self, value, &place, false);
                let place = seq.place(self, place);
                Ok(seq.finish_statement(|operands| format!("{place} = {};", operands[value])))
            }
            syn::Expr::Field(field) => {
                let base = self.expr_ref(&mut field.base, None)?;
                self.field(&base, &field.member, span)
            }
            // An index that writes may put another array in the place it is
            // an index of, which Rust reads after all of them.
            syn::Expr::Index(_) if self.index_writes(expr) => self.place(expr),
            syn::Expr::Index(index) => {
                let base = self.expr_ref(&mut index.expr, None)?;
                if matches!(*index.index, syn::Expr::Range(_)) {
                    return self.fail(span, "slicing", "the subset indexes collections one element at a time");
                }
                let position = self.expr(&mut index.index, Some(&Ty::Int(IntK::Usize)))?;
                let Some(element) = (match &base.ty {
                    Ty::Vec(inner) | Ty::Array(inner) => Some((**inner).clone()),
                    Ty::Str => None,
                    _ => None,
                }) else {
                    return self.fail(span, &format!("indexing a {}", base.ty), "strings are indexed by bytes in Rust and by UTF-16 units in JavaScript");
                };
                let mut seq = Seq::new();
                let base = seq.add(self, base);
                let position = seq.add(self, position);
                let js = format!("rn.at({}, {})", seq.get(base), seq.get(position));
                Ok(seq.finish(js, element))
            }
            syn::Expr::MethodCall(_) => self.method_call(expr, expect),
            syn::Expr::Call(_) => self.call(expr, expect),
            syn::Expr::Macro(_) => self.macro_expr(expr, expect),
            syn::Expr::If(_) => {
                let target = self.temp();
                let mut pre = vec![format!("let {target};")];
                let captured = self.capture_result(|cx| cx.if_expr(expr, Some(&target), expect));
                let (text, ty) = captured?;
                pre.push(text);
                Ok(seq(pre, target, ty))
            }
            syn::Expr::Match(_) => {
                let target = self.temp();
                let mut pre = vec![format!("let {target};")];
                let (text, ty) = self.capture_result(|cx| cx.match_expr(expr, Some(&target), expect))?;
                pre.push(text);
                Ok(seq(pre, target, ty))
            }
            syn::Expr::Block(block) => {
                self.unlabelled(block)?;
                let target = self.temp();
                let mut pre = vec![format!("let {target};")];
                let mut ty = Ty::Unit;
                let text = self.capture(|cx| {
                    cx.w.open("{", Some(span));
                    ty = cx.block_into(&mut block.block, Some(&target), expect);
                    cx.w.close("}");
                });
                pre.push(text);
                Ok(seq(pre, target, ty))
            }
            syn::Expr::Loop(_) => {
                let target = self.temp();
                let mut pre = vec![format!("let {target};")];
                let (text, ty) = self.capture_result(|cx| cx.loop_expr(expr, Some(&target)))?;
                pre.push(text);
                Ok(seq(pre, target, ty))
            }
            syn::Expr::While(_) | syn::Expr::ForLoop(_) | syn::Expr::Return(_) | syn::Expr::Break(_) | syn::Expr::Continue(_) => {
                let text = self.capture(|cx| cx.statement_expr(expr));
                Ok(seq(vec![text], "undefined", Ty::Unit))
            }
            syn::Expr::Tuple(tuple) => self.tuple(tuple, expect, true),
            syn::Expr::Array(array) => {
                let element = match expect {
                    Some(Ty::Vec(inner) | Ty::Array(inner)) => Some((**inner).clone()),
                    _ => None,
                };
                let mut seq = Seq::new();
                let mut ty = element.clone();
                for item in &mut array.elems {
                    let value = self.kept(item, ty.as_ref())?;
                    ty = Some(match ty {
                        // `vec![Q { .. }] == vec![3]`: no `Q` for all that
                        // one was expected.
                        Some(existing) if !crate::compare::apart(&existing, &value.ty) => {
                            self.unify(&existing, &value.ty)
                        }
                        _ => value.ty.clone(),
                    });
                    seq.add(self, value);
                }
                let js = format!("[{}]", seq.operands().join(", "));
                Ok(seq.finish(js, Ty::Array(Box::new(ty.unwrap_or(Ty::Opaque("_".into()))))))
            }
            syn::Expr::Repeat(repeat) => {
                let value = self.kept(&mut repeat.expr, None)?;
                let count = self.expr(&mut repeat.len, Some(&Ty::Int(IntK::Usize)))?;
                let element = value.ty.clone();
                let mut seq = Seq::new();
                // Evaluated once, and cloned into each element.
                let value = seq.add_once(self, value);
                let count = seq.add(self, count);
                let js = format!("Array.from({{ length: {} }}, () => {})", seq.get(count), self.module.own(seq.get(value)));
                Ok(seq.finish(js, Ty::Array(Box::new(element))))
            }
            syn::Expr::Closure(closure) => self.closure(closure, expect),
            syn::Expr::Struct(_) => self.struct_literal(expr, expect),
            syn::Expr::Cast(_) => self.cast(expr),
            syn::Expr::Range(range) => {
                let kind = match expect {
                    Some(Ty::Iter(inner, _)) | Some(Ty::Vec(inner)) => match **inner {
                        Ty::Int(kind) => kind,
                        _ => self.fresh_int(),
                    },
                    _ => self.fresh_int(),
                };
                let (Some(start), Some(end)) = (&mut range.start, &mut range.end) else {
                    return self.fail(span, "an open range", "give both ends");
                };
                let start = self.expr(start, Some(&Ty::Int(kind)))?;
                let end = self.expr(end, Some(&Ty::Int(kind)))?;
                let kind = self.counted(&start.ty, &end.ty, span)?;
                let mut seq = Seq::new();
                let start = seq.add(self, start);
                let end = seq.add(self, end);
                // An inclusive range may end at the type's maximum, where
                // `end + 1` would overflow.
                let inclusive = matches!(range.limits, syn::RangeLimits::Closed(_));
                let js = format!("rn.range({}, {}, {inclusive})", seq.get(start), seq.get(end));
                Ok(seq.finish(js, Ty::iter_over(Ty::Int(kind))))
            }
            syn::Expr::Let(_) => self.fail(span, "`let` outside an `if` or `while` condition", "bind with `let` in a statement"),
            syn::Expr::Try(_) => self.fail(span, "the `?` operator", "match on the `Option` or `Result`"),
            syn::Expr::Async(_) | syn::Expr::Await(_) => {
                self.fail(span, "asynchronous code", "client logic requests asynchronous work through `fx` and handles the answer in `message`")
            }
            syn::Expr::Unsafe(_) => self.fail(span, "`unsafe`", "there is no memory to reach in the browser"),
            _ => self.fail(span, "this expression", "the subset does not translate it"),
        }
    }

    /// A tuple, whose elements are `kept` unless it is discarded as it is
    /// made (`let _ = (event, fx);`).
    fn tuple(&mut self, tuple: &mut syn::ExprTuple, expect: Option<&Ty>, kept: bool) -> R<V> {
        if tuple.elems.is_empty() {
            return Ok(V::new("null", Ty::Unit));
        }
        let expected: Vec<Option<Ty>> = match expect {
            Some(Ty::Tuple(items)) => items.iter().cloned().map(Some).collect(),
            _ => vec![None; tuple.elems.len()],
        };
        let mut seq = Seq::new();
        let mut types = Vec::new();
        let expected = expected.into_iter().chain(std::iter::repeat(None));
        for (element, expected) in tuple.elems.iter_mut().zip(expected) {
            let value = if kept {
                self.kept(element, expected.as_ref())?
            } else {
                self.expr(element, expected.as_ref())?
            };
            types.push(value.ty.clone());
            seq.add(self, value);
        }
        let js = format!("[{}]", seq.operands().join(", "));
        Ok(seq.finish(js, Ty::Tuple(types)))
    }

    /// Like [`Self::capture`], for a step that returns a type.
    pub(crate) fn capture_result(&mut self, f: impl FnOnce(&mut Self) -> R<Ty>) -> R<(String, Ty)> {
        let mut result = Err(());
        let text = self.capture(|cx| result = f(cx));
        result.map(|ty| (text, ty))
    }

    fn literal(&mut self, literal: &mut syn::Lit, expect: Option<&Ty>) -> R<V> {
        match literal {
            syn::Lit::Int(int) => {
                let kind = if int.suffix().is_empty() {
                    match expect {
                        Some(Ty::Int(kind)) => *kind,
                        Some(Ty::Float(kind)) => {
                            let js = self.number(int.base10_digits(), *kind);
                            return Ok(V::new(js, Ty::Float(*kind)));
                        }
                        _ => self.fresh_int(),
                    }
                } else if let Some(kind) = IntK::from_name(int.suffix()) {
                    kind
                } else if int.suffix() == "f64" || int.suffix() == "f32" {
                    let kind = if int.suffix() == "f32" { FloatK::F32 } else { FloatK::F64 };
                    return Ok(V::new(self.number(int.base10_digits(), kind), Ty::Float(kind)));
                } else {
                    return self.fail(int.span(), "this literal", "its type is not in the subset");
                };
                let digits = int.base10_digits();
                if digits.len() > 15
                    && digits.parse::<u64>().is_ok_and(|value| value > 9_007_199_254_740_991)
                {
                    return self.fail(
                        int.span(),
                        "this literal",
                        "it is beyond ±(2^53 − 1), which JavaScript cannot represent exactly",
                    );
                }
                Ok(V::new(digits, Ty::Int(kind)))
            }
            syn::Lit::Float(float) => {
                let digits = float.base10_digits().to_owned();
                let suffix = float.suffix().to_owned();
                let kind = match (suffix.as_str(), expect) {
                    ("f32", _) => FloatK::F32,
                    ("f64", _) => FloatK::F64,
                    ("", _) => {
                        // Its type may be decided by what it meets later.
                        // Rust is told the one the browser computes with.
                        let kind = self.fresh_float();
                        if let Some(Ty::Float(known)) = expect {
                            self.unify_float(kind, *known);
                        }
                        let point = if digits.ends_with('.') { "0" } else { "" };
                        let index = self.floats.len() - 1;
                        let text = format!("{digits}{point}{FLOAT_SUFFIX}{index}");
                        *float = syn::LitFloat::new(&text, float.span());
                        kind
                    }
                    (suffix, _) => {
                        // One that was read before, in a copy that was kept.
                        let index = suffix.strip_prefix(FLOAT_SUFFIX);
                        let Some(index) = index.and_then(|it| it.parse::<u32>().ok()) else {
                            let span = float.span();
                            return self.fail(
                                span,
                                "this literal",
                                "its type is not in the subset",
                            );
                        };
                        FloatK::Var(index)
                    }
                };
                Ok(V::new(self.number(&digits, kind), Ty::Float(kind)))
            }
            syn::Lit::Str(text) => Ok(V::new(string(&text.value()), Ty::Str)),
            syn::Lit::Char(ch) => Ok(V::new(string(&ch.value().to_string()), Ty::Char)),
            syn::Lit::Bool(value) => {
                Ok(V::new(if value.value { "true" } else { "false" }, Ty::Bool))
            }
            // `b'0'` is a `u8` (L7-F12).
            syn::Lit::Byte(byte) => Ok(V::new(byte.value().to_string(), Ty::Int(IntK::U8))),
            syn::Lit::ByteStr(_) | syn::Lit::CStr(_) => self.fail(
                literal.span(),
                "a byte or C string literal",
                "client data is text and numbers; write a `&str`, or a `Vec<u8>` of `b'..'` values",
            ),
            other => self.fail(other.span(), "this literal", "the subset does not translate it"),
        }
    }

    /// Whether `place` is a part of a variable, and an index in it writes.
    fn index_writes(&self, place: &syn::Expr) -> bool {
        let (mut at, mut writes) = (place, false);
        loop {
            at = match bare(at) {
                syn::Expr::Field(field) => &field.base,
                syn::Expr::Index(index) => {
                    writes |= self.changes(&index.index).is_some();
                    &index.expr
                }
                syn::Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => &unary.expr,
                syn::Expr::Path(path) => {
                    let name = path.path.get_ident().map(unraw);
                    return writes && name.is_some_and(|name| self.lookup(&name).is_some());
                }
                _ => return false,
            };
        }
    }

    // ------------------------------------------------------ places ----

    /// An assignable place: its statements, then its JavaScript, and its
    /// type.
    pub(crate) fn place(&mut self, expr: &mut syn::Expr) -> R<V> {
        let span = expr.span();
        match expr {
            syn::Expr::Paren(inner) => self.place(&mut inner.expr),
            // `*r = ..` writes the place `r` borrows (L7-F12).
            syn::Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => {
                self.mut_place(&mut unary.expr)
            }
            syn::Expr::Path(path) if path.path.segments.len() == 1 => {
                let name = unraw(&path.path.segments[0].ident);
                match self.lookup(&name) {
                    Some(binding) => Ok(V::new(binding.js.clone(), binding.ty.clone())),
                    None => self.fail(
                        span,
                        &format!("`{name}`"),
                        "it is not a variable of this function",
                    ),
                }
            }
            syn::Expr::Field(field) => {
                let base = self.place(&mut field.base)?;
                self.field(&base, &field.member, span)
            }
            syn::Expr::Index(index) => {
                let base = self.place(&mut index.expr)?;
                let Ty::Vec(element) = base.ty.unarray() else {
                    return self.fail(span, "this index", "only a `Vec` is indexed in the subset");
                };
                let position = self.expr(&mut index.index, Some(&Ty::Int(IntK::Usize)))?;
                // Read once, here: what is written may use the place twice,
                // and a later index may change what this one reads.
                let mut seq = Seq::new();
                let base = seq.place(self, base);
                let position = seq.add(self, position);
                let at = self.temp();
                seq.statement(format!("const {at} = rn.idx({base}, {});", seq.get(position)));
                Ok(seq.finish(format!("{base}[{at}]"), *element))
            }
            syn::Expr::MethodCall(_) | syn::Expr::Call(_) => {
                // A `&mut` a call returns (`v.get_mut(0)`, unwrapped).
                let value = self.expr_ref(expr, None)?;
                if value.mutref.is_some() {
                    return Ok(value);
                }
                self.fail(span, "assigning to this", "assign to a variable, a field, or an element")
            }
            _ => {
                self.fail(span, "assigning to this", "assign to a variable, a field, or an element")
            }
        }
    }

    pub(crate) fn field(&mut self, base: &V, member: &syn::Member, span: Span) -> R<V> {
        let ty = base.ty.clone();
        let js = base.js.clone();
        // The field of `base`: its statements, a new expression and type.
        let at = |field_js: String, field_ty: Ty| base.clone().map(|_| field_js).typed(field_ty);
        match (member, &ty) {
            (syn::Member::Named(name), Ty::Adt(adt)) => {
                let name = unraw(name);
                let Some(def) = self.module.structs.get(adt) else {
                    return self.fail(span, &format!("`.{name}`"), "only a struct has fields");
                };
                let Some((_, field_ty)) = def.fields.iter().find(|(field, _)| *field == name)
                else {
                    return self.fail(
                        span,
                        &format!("`.{name}`"),
                        &format!("`{adt}` has no such field"),
                    );
                };
                let field_ty = field_ty.clone();
                Ok(at(format!("{js}.{name}"), field_ty))
            }
            (syn::Member::Unnamed(index), Ty::Adt(adt)) => {
                let def = self.module.structs.get(adt).cloned();
                let Some(def) = def else {
                    return self.fail(span, "a tuple field", "only a struct has fields");
                };
                let index = index.index as usize;
                let Some((_, field_ty)) = def.fields.get(index) else {
                    return self.fail(span, "this field", "no such field");
                };
                // A one-field tuple struct is its field in JSON.
                if def.fields.len() == 1 {
                    return Ok(at(js, field_ty.clone()));
                }
                Ok(at(format!("{js}[{index}]"), field_ty.clone()))
            }
            (syn::Member::Unnamed(index), Ty::Tuple(items)) => {
                let index = index.index as usize;
                let Some(item) = items.get(index) else {
                    return self.fail(span, "this field", "no such element");
                };
                Ok(at(format!("{js}[{index}]"), item.clone()))
            }
            (syn::Member::Named(name), framework) => {
                let name = unraw(name);
                let field_ty = crate::methods::framework_field(framework, &name);
                match field_ty {
                    Some(field_ty) => Ok(at(format!("{js}.{name}"), field_ty)),
                    None => self.fail(
                        span,
                        &format!("`.{name}` on {ty}"),
                        "the subset does not know that field",
                    ),
                }
            }
            _ => self.fail(span, "this field", &format!("{ty} has no fields the subset knows")),
        }
    }

    // --------------------------------------------------- operators ----

    fn unary(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::Unary(unary) = expr else { return Err(()) };
        let span = unary.span();
        match unary.op {
            // `*r` reads what `r` refers to; a by-value read copies it.
            syn::UnOp::Deref(_) => Ok(self.expr_ref(&mut unary.expr, expect)?.map(str::to_owned)),
            syn::UnOp::Not(_) => {
                let value = self.expr(&mut unary.expr, Some(&Ty::Bool))?;
                if value.ty != Ty::Bool {
                    return self.fail(
                        span,
                        "`!` on an integer",
                        "bitwise operators are not in the subset",
                    );
                }
                Ok(value.map(|js| format!("!{}", paren(js))))
            }
            syn::UnOp::Neg(_) => {
                // A negative literal is a literal.
                if let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Int(_) | syn::Lit::Float(_),
                    ..
                }) = &*unary.expr
                {
                    let value = self.expr(&mut unary.expr, expect)?;
                    // An integer has no negative zero.
                    if value.js == "0" && matches!(value.ty, Ty::Int(_)) {
                        return Ok(value);
                    }
                    return Ok(value.map(|js| format!("-{js}")));
                }
                let value = self.expr(&mut unary.expr, expect)?;
                match value.ty.clone() {
                    Ty::Int(kind) => {
                        let kind_js = self.kind_js(kind);
                        let operand = (*unary.expr).clone();
                        let kind_ty = self.kind_type(kind, span);
                        *expr = rt_call("neg", &kind_ty, span, &[&operand]);
                        Ok(value.map(|js| format!("rn.neg({js}, {kind_js})")))
                    }
                    Ty::Float(_) => Ok(value.map(|js| format!("(-{})", paren(js)))),
                    other => {
                        self.fail(span, &format!("`-` on {other}"), "only numbers are negated")
                    }
                }
            }
            _ => self.fail(span, "this operator", "not in the subset"),
        }
    }

    fn binary(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::Binary(binary) = expr else { return Err(()) };
        let span = binary.span();
        use syn::BinOp as B;
        let op = binary.op;
        // Short-circuiting operators keep their right side conditional.
        if matches!(op, B::And(_) | B::Or(_)) {
            let left = self.expr(&mut binary.left, Some(&Ty::Bool))?;
            let right = self.expr(&mut binary.right, Some(&Ty::Bool))?;
            let symbol = if matches!(op, B::And(_)) { "&&" } else { "||" };
            if !right.has_statements() {
                return Ok(left.map(|left| format!("({left} {symbol} {})", right.js)));
            }
            // The right side's statements run only when it is evaluated.
            let target = self.temp();
            let condition = if symbol == "&&" { target.clone() } else { format!("!{target}") };
            let left = self.capture(|cx| {
                let left = cx.flush(left);
                cx.w.line(&format!("let {target} = {left};"), None);
            });
            let right = self.capture(|cx| {
                let right = cx.flush(right);
                cx.w.line(&format!("{target} = {right};"), None);
            });
            return Ok(seq(
                vec![left, format!("if ({condition}) {{\n{right}\n}}")],
                target,
                Ty::Bool,
            ));
        }
        let compound = matches!(
            op,
            B::AddAssign(_) | B::SubAssign(_) | B::MulAssign(_) | B::DivAssign(_) | B::RemAssign(_)
        );
        if compound {
            // For numbers Rust evaluates the right side, then the place;
            // `String += ..` is `AddAssign::add_assign(&mut place, ..)`, a
            // call, which borrows the place first (L7-F12). The place is
            // read once either way, its index into a constant.
            let place = self.stable_place(&mut binary.left)?;
            let ty = place.ty.clone();
            let right = self.expr(&mut binary.right, Some(&ty))?;
            let ty = self.unify(&ty, &right.ty);
            let name = match op {
                B::AddAssign(_) => "add",
                B::SubAssign(_) => "sub",
                B::MulAssign(_) => "mul",
                B::DivAssign(_) => "div",
                _ => "rem",
            };
            let symbol = match name {
                "add" => "+",
                "sub" => "-",
                "mul" => "*",
                "div" => "/",
                _ => "%",
            };
            if let Ty::Int(kind) = &ty {
                // The Rust keeps that order too: the right side into a
                // local first.
                let left = (*binary.left).clone();
                let rhs = (*binary.right).clone();
                let local = syn::Ident::new("__rn_rhs", span);
                let kind_ty = self.kind_type(*kind, span);
                if plain_place(&left) {
                    let call = rt_call(name, &kind_ty, span, &[&left, &syn::parse_quote!(#local)]);
                    *expr = syn::parse_quote_spanned!(span=> { let #local = #rhs; #left = #call; });
                } else {
                    // Its index may do something, so the place is found once.
                    let left = bare(&left);
                    let place = syn::Ident::new("__rn_place", span);
                    let operands = [&syn::parse_quote!(*#place), &syn::parse_quote!(#local)];
                    let call = rt_call(name, &kind_ty, span, &operands);
                    *expr = syn::parse_quote_spanned!(span=> {
                        let #local = #rhs;
                        let #place = &mut #left;
                        *#place = #call;
                    });
                }
            } else if !(matches!(ty, Ty::Float(_)) || ty == Ty::Str && name == "add") {
                return self.fail(
                    span,
                    &format!("`{}` on {ty}", op.to_token_stream()),
                    "only numbers and strings",
                );
            }
            let kind_js = if let Ty::Int(kind) = &ty { self.kind_js(*kind) } else { String::new() };
            let mut seq = Seq::new();
            let (place, right) = if ty == Ty::Str {
                let place = seq.place(self, place);
                (place, seq.add(self, right))
            } else {
                let right = seq.add_written(self, right, &place, true);
                (seq.place(self, place), right)
            };
            return Ok(seq.finish_statement(|operands| {
                let right = &operands[right];
                match &ty {
                    Ty::Int(_) => format!("{place} = rn.{name}({place}, {right}, {kind_js});"),
                    Ty::Float(kind) => {
                        let sum = format!("{place} {symbol} {right}");
                        format!("{place} = {};", self.round(&sum, *kind))
                    }
                    _ => format!("{place} = {place} {symbol} {right};"),
                }
            }));
        }
        let arithmetic = matches!(op, B::Add(_) | B::Sub(_) | B::Mul(_) | B::Div(_) | B::Rem(_));
        let written = matches!(op, B::Eq(_) | B::Ne(_)).then(|| Written::binary(binary));
        let left_expect = if arithmetic { expect.cloned() } else { None };
        let left = self.expr(&mut binary.left, left_expect.as_ref())?;
        let right_expect = left.ty.clone();
        let right = self.expr(&mut binary.right, Some(&right_expect))?;
        if let Some(written) = &written {
            self.alike(span, written, &left.ty, &right.ty)?;
        }
        let ty = self.unify(&left.ty, &right.ty);
        let mut seq = Seq::new();
        let a = seq.add(self, left);
        let b = seq.add(self, right);
        let (a, b) = (seq.get(a).to_owned(), seq.get(b).to_owned());
        let pre = seq.finish("", Ty::Unit);
        if arithmetic {
            let name = match op {
                B::Add(_) => "add",
                B::Sub(_) => "sub",
                B::Mul(_) => "mul",
                B::Div(_) => "div",
                _ => "rem",
            };
            return match &ty {
                Ty::Int(kind) => {
                    let js = format!("rn.{name}({a}, {b}, {})", self.kind_js(*kind));
                    let (l, r) = ((*binary.left).clone(), (*binary.right).clone());
                    let kind_ty = self.kind_type(*kind, span);
                    *expr = rt_call(name, &kind_ty, span, &[&l, &r]);
                    Ok(pre.map(|_| js).typed(Ty::Int(*kind)))
                }
                Ty::Float(kind) => {
                    let symbol = match name {
                        "add" => "+",
                        "sub" => "-",
                        "mul" => "*",
                        "div" => "/",
                        _ => "%",
                    };
                    let js = format!("{a} {symbol} {b}");
                    let whole = self.float(*kind) == FloatK::F64;
                    let js = if whole { format!("({js})") } else { self.round(&js, *kind) };
                    Ok(pre.map(|_| js).typed(Ty::Float(*kind)))
                }
                Ty::Str if name == "add" => Ok(pre.map(|_| format!("({a} + {b})")).typed(Ty::Str)),
                other => self.fail(
                    span,
                    &format!("`{}` on {other}", op.to_token_stream()),
                    "arithmetic is on numbers, `+` also on strings",
                ),
            };
        }
        let comparison = match op {
            B::Eq(_) => "==",
            B::Ne(_) => "!=",
            B::Lt(_) => "<",
            B::Le(_) => "<=",
            B::Gt(_) => ">",
            B::Ge(_) => ">=",
            _ => {
                return self.fail(
                    span,
                    &format!("`{}`", op.to_token_stream()),
                    "bitwise operators and shifts are not in the subset",
                );
            }
        };
        let numeric = ty.is_numeric() || matches!(ty, Ty::Bool);
        if let Some(written) = &written {
            self.compared(span, written, &ty)?;
        } else {
            self.ordered(span, &format!("`{comparison}` on"), &ty)?;
        }
        let js = match comparison {
            "==" | "!=" => {
                let negate = comparison == "!=";
                if ty.is_primitive() {
                    format!("({a} {} {b})", if negate { "!==" } else { "===" })
                } else {
                    format!("{}rn.eq({a}, {b})", if negate { "!" } else { "" })
                }
            }
            order if numeric => format!("({a} {order} {b})"),
            order => format!("(rn.cmp({a}, {b}) {order} 0)"),
        };
        Ok(pre.map(|_| js).typed(Ty::Bool))
    }

    fn cast(&mut self, expr: &mut syn::Expr) -> R<V> {
        let syn::Expr::Cast(cast) = expr else { return Err(()) };
        let span = cast.span();
        let target = self.module.read(&cast.ty);
        // A float literal is of the type it is cast to, as in Rust.
        let float = matches!(bare(&cast.expr), syn::Expr::Lit(it) if matches!(it.lit, syn::Lit::Float(_)))
            && matches!(target, Ty::Float(_));
        let value = self.expr(&mut cast.expr, float.then_some(&target))?;
        match (&value.ty, &target) {
            (from @ (Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Char), Ty::Int(kind)) => {
                let kind = *kind;
                // The runtime is told the source's type, never guesses it
                // from the value (L7-F28, L7.16): a whole `f64` saturates,
                // an integer wraps.
                let source = match from {
                    Ty::Float(_) => "float",
                    Ty::Int(_) => "int",
                    Ty::Bool => "bool",
                    _ => "char",
                };
                let kind_js = self.kind_js(kind);
                let operand = bare(&cast.expr).clone();
                let ty = &cast.ty;
                let path: syn::Path = syn::parse_str(&format!("{RT}::cast")).map_err(|_| ())?;
                let path_float: syn::Path =
                    syn::parse_str(&format!("{RT}::cast_float")).map_err(|_| ())?;
                // Any other source (`bool`, `char`) stays an `as` cast.
                match from {
                    Ty::Int(_) => {
                        *expr = syn::parse_quote_spanned!(span=> #path::<_, #ty>(#operand));
                    }
                    Ty::Float(_) => {
                        *expr = syn::parse_quote_spanned!(span=> #path_float::<#ty>(#operand));
                    }
                    _ => {}
                }
                Ok(value
                    .map(|js| format!("rn.castInt({js}, {kind_js}, \"{source}\")"))
                    .typed(Ty::Int(kind)))
            }
            (Ty::Int(_) | Ty::Float(_) | Ty::Bool, Ty::Float(kind)) => {
                let name = self.float_js(*kind);
                Ok(value.map(|js| format!("rn.castFloat({js}, {name})")).typed(Ty::Float(*kind)))
            }
            (Ty::Int(_), Ty::Char) => {
                Ok(value.map(|js| format!("rn.charFromU8({js})")).typed(Ty::Char))
            }
            (from, to) => self.fail(
                span,
                &format!("`{from} as {to}`"),
                "the subset casts between numbers, and from `u8` to `char`",
            ),
        }
    }

    // ------------------------------------------------ control flow ----

    /// An `if`, writing its branches; each branch's value goes to
    /// `target` when there is one.
    pub(crate) fn if_expr(
        &mut self,
        expr: &mut syn::Expr,
        target: Option<&str>,
        expect: Option<&Ty>,
    ) -> R<Ty> {
        let syn::Expr::If(if_expr) = expr else { return Err(()) };
        let span = if_expr.span();
        let has_let = contains_let(&if_expr.cond);
        let mut ty;
        if has_let {
            // `if let` (and chains of them): bind inside, remember whether
            // it matched, and run `else` when it did not.
            let matched = self.temp();
            self.w.line(&format!("let {matched} = false;"), Some(span));
            self.w.open("{", Some(span));
            self.push_scope();
            let depth = self.condition_chain(&mut if_expr.cond)?;
            self.w.line(&format!("{matched} = true;"), None);
            ty = self.block_into(&mut if_expr.then_branch, target, expect);
            for _ in 0..depth {
                self.w.close("}");
            }
            self.pop_scope();
            self.w.close("}");
            if let Some((_, otherwise)) = &mut if_expr.else_branch {
                self.w.open(&format!("if (!{matched}) {{"), None);
                let other = self.else_branch(otherwise, target, expect)?;
                ty = self.either(ty, other);
                self.w.close("}");
            }
            return Ok(ty);
        }
        let condition = self.expr(&mut if_expr.cond, Some(&Ty::Bool))?;
        let js = self.flush(condition);
        self.w.open(&format!("if ({js}) {{"), Some(span));
        ty = self.block_into(&mut if_expr.then_branch, target, expect);
        if let Some((_, otherwise)) = &mut if_expr.else_branch {
            self.w.close("} else {");
            self.w.open("", None);
            let other = self.else_branch(otherwise, target, expect)?;
            ty = self.either(ty, other);
        }
        self.w.close("}");
        Ok(ty)
    }

    /// Refuses a block with a label: a `break` would leave it.
    fn unlabelled(&mut self, block: &syn::ExprBlock) -> R<()> {
        if block.label.is_none() {
            return Ok(());
        }
        self.fail(block.span(), "a block with a label", "use a function that returns, or a `loop`")
    }

    /// The type of a value that is one of two branches': where one has none
    /// (it returns, or goes on with a loop) the other's.
    fn either(&mut self, one: Ty, other: Ty) -> Ty {
        match (one, other) {
            (Ty::Unit, ty) | (ty, Ty::Unit) => ty,
            (one, other) => self.unify(&one, &other),
        }
    }

    fn else_branch(
        &mut self,
        otherwise: &mut syn::Expr,
        target: Option<&str>,
        expect: Option<&Ty>,
    ) -> R<Ty> {
        match otherwise {
            syn::Expr::Block(block) => Ok(self.block_into(&mut block.block, target, expect)),
            syn::Expr::If(_) => self.if_expr(otherwise, target, expect),
            other => {
                let value = self.kept(other, expect)?;
                let ty = value.ty.clone();
                let js = self.flush(value);
                if let Some(target) = target {
                    self.w.line(&format!("{target} = {js};"), None);
                }
                Ok(ty)
            }
        }
    }

    /// Writes nested `if`s for a condition of `let`s and booleans joined by
    /// `&&`; returns how many it opened.
    fn condition_chain(&mut self, condition: &mut syn::Expr) -> R<usize> {
        match condition {
            syn::Expr::Binary(binary) if matches!(binary.op, syn::BinOp::And(_)) => {
                let left = self.condition_chain(&mut binary.left)?;
                let right = self.condition_chain(&mut binary.right)?;
                Ok(left + right)
            }
            syn::Expr::Let(pattern) => {
                let span = pattern.span();
                let (scrutinee, ty, through_mut) =
                    self.scrutinee_of(&mut pattern.expr, &pattern.pat, span)?;
                let (test, bindings) = self.pattern(&pattern.pat, &scrutinee, &ty)?;
                crate::pat::bind_only(self.module, &mut pattern.pat);
                self.w.open(
                    &format!("if ({}) {{", test.unwrap_or_else(|| "true".into())),
                    Some(span),
                );
                for (name, value, ty) in bindings {
                    self.bind_pattern(&name, &value, ty, through_mut, None);
                }
                Ok(1)
            }
            other => {
                let value = self.expr(other, Some(&Ty::Bool))?;
                let js = self.flush(value);
                self.w.open(&format!("if ({js}) {{"), None);
                Ok(1)
            }
        }
    }

    pub(crate) fn match_expr(
        &mut self,
        expr: &mut syn::Expr,
        target: Option<&str>,
        expect: Option<&Ty>,
    ) -> R<Ty> {
        let syn::Expr::Match(match_expr) = expr else { return Err(()) };
        let span = match_expr.span();
        let arms: Vec<syn::Pat> = match_expr.arms.iter().map(|arm| arm.pat.clone()).collect();
        let any = syn::Pat::Or(syn::PatOr {
            attrs: Vec::new(),
            leading_vert: None,
            cases: arms.into_iter().collect(),
        });
        let (scrutinee, ty, through_mut) = self.scrutinee_of(&mut match_expr.expr, &any, span)?;
        // A name of its own: a match in this one may make no temporary.
        let label = self.temp().replacen("$t", "$m", 1);
        self.w.open(&format!("{label}: {{"), Some(span));
        let mut result = Ty::Unit;
        for arm in &mut match_expr.arms {
            let arm_span = arm.pat.span();
            self.push_scope();
            let (test, bindings) = match self.pattern(&arm.pat, &scrutinee, &ty) {
                Ok(pattern) => pattern,
                Err(()) => {
                    self.pop_scope();
                    continue;
                }
            };
            crate::pat::bind_only(self.module, &mut arm.pat);
            self.w.open(
                &format!("if ({}) {{", test.unwrap_or_else(|| "true".into())),
                Some(arm_span),
            );
            for (name, value, ty) in bindings {
                self.bind_pattern(&name, &value, ty, through_mut, None);
            }
            let mut guard_open = false;
            if let Some((_, guard)) = &mut arm.guard
                && let Ok(guard) = self.expr(guard, Some(&Ty::Bool))
            {
                let js = self.flush(guard);
                self.w.open(&format!("if ({js}) {{"), None);
                guard_open = true;
            }
            let arm_ty = match &mut *arm.body {
                syn::Expr::Block(block) if self.unlabelled(block).is_err() => Ty::Unit,
                syn::Expr::Block(block) => self.block_into(
                    &mut block.block,
                    target,
                    expect.or(Some(&result)).filter(|ty| **ty != Ty::Unit),
                ),
                body => {
                    let expected =
                        expect.cloned().or_else(|| (result != Ty::Unit).then(|| result.clone()));
                    match target {
                        Some(target) => match self.kept(body, expected.as_ref()) {
                            Ok(value) => {
                                let ty = value.ty.clone();
                                let js = self.flush(value);
                                self.w.line(&format!("{target} = {js};"), None);
                                ty
                            }
                            Err(()) => Ty::Unit,
                        },
                        None => {
                            self.statement_expr(body);
                            Ty::Unit
                        }
                    }
                }
            };
            if result == Ty::Unit || matches!(result, Ty::Opaque(_)) {
                result = arm_ty;
            } else {
                result = self.unify(&result, &arm_ty);
            }
            self.w.line(&format!("break {label};"), None);
            if guard_open {
                self.w.close("}");
            }
            self.w.close("}");
            self.pop_scope();
        }
        self.w.line("rn.panic(\"no match arm matched\");", None);
        self.w.close("}");
        Ok(result)
    }

    /// The label a loop is written with. One that a loop inside it has too is
    /// refused: Rust takes the inner one, and JavaScript does not load a file
    /// with such a loop.
    fn loop_label(&mut self, label: Option<&syn::Label>, body: &syn::Block) -> R<String> {
        struct Again<'a>(&'a syn::Label, bool);
        impl<'ast> syn::visit::Visit<'ast> for Again<'_> {
            fn visit_label(&mut self, label: &'ast syn::Label) {
                self.1 |= label.name.ident == self.0.name.ident;
            }
        }
        let Some(label) = label else { return Ok(String::new()) };
        let mut again = Again(label, false);
        syn::visit::Visit::visit_block(&mut again, body);
        if again.1 {
            return self.fail(
                label.span(),
                &format!("the label `{}` on a loop inside a loop of that label", label.name),
                "give one of them another name",
            );
        }
        Ok(format!("{}: ", label_js(&label.name)))
    }

    pub(crate) fn loop_expr(&mut self, expr: &mut syn::Expr, target: Option<&str>) -> R<Ty> {
        let span = expr.span();
        match expr {
            syn::Expr::Loop(looped) => {
                let label = self.loop_label(looped.label.as_ref(), &looped.body)?;
                self.w.open(&format!("{label}while (true) {{"), Some(span));
                let saved = self.break_target.replace(target.map(ToOwned::to_owned));
                let name = looped.label.as_ref().map(|label| label_js(&label.name));
                let outside = std::mem::replace(&mut self.break_label, name);
                let outer = self.break_ty.take();
                self.block_into(&mut looped.body, None, None);
                self.break_target = saved;
                self.break_label = outside;
                self.w.close("}");
                Ok(std::mem::replace(&mut self.break_ty, outer).unwrap_or(Ty::Unit))
            }
            syn::Expr::While(looped) => {
                let label = self.loop_label(looped.label.as_ref(), &looped.body)?;
                if contains_let(&looped.cond) {
                    self.w.open(&format!("{label}while (true) {{"), Some(span));
                    self.push_scope();
                    let depth = self.condition_chain(&mut looped.cond)?;
                    self.block_into(&mut looped.body, None, None);
                    self.w.line("continue;", None);
                    for _ in 0..depth {
                        self.w.close("}");
                    }
                    self.w.line("break;", None);
                    self.pop_scope();
                    self.w.close("}");
                    return Ok(Ty::Unit);
                }
                self.w.open(&format!("{label}while (true) {{"), Some(span));
                let condition = self.expr(&mut looped.cond, Some(&Ty::Bool))?;
                let js = self.flush(condition);
                self.w.line(&format!("if (!({js})) break;"), None);
                self.block_into(&mut looped.body, None, None);
                self.w.close("}");
                Ok(Ty::Unit)
            }
            syn::Expr::ForLoop(looped) => {
                let label = self.loop_label(looped.label.as_ref(), &looped.body)?;
                // A range loops by counting.
                if let syn::Expr::Range(range) = &mut *looped.expr
                    && let (Some(start), Some(end), syn::Pat::Ident(pat)) =
                        (&mut range.start, &mut range.end, &*looped.pat)
                {
                    let kind = self.fresh_int();
                    let start = self.expr(start, Some(&Ty::Int(kind)))?;
                    let end = self.expr(end, Some(&Ty::Int(kind)))?;
                    let ty = Ty::Int(self.counted(&start.ty, &end.ty, range.span())?);
                    let mut seq = Seq::new();
                    seq.add(self, start);
                    seq.add(self, end);
                    let [start, end]: [String; 2] = seq.write(self).try_into().map_err(|_| ())?;
                    let bound = self.temp();
                    let comparison = if matches!(range.limits, syn::RangeLimits::Closed(_)) {
                        "<="
                    } else {
                        "<"
                    };
                    self.push_scope();
                    // What the body does to a `mut` variable of its own
                    // is nothing to the count (web review, the small
                    // ones).
                    let counter = pat.mutability.is_some().then(|| self.temp());
                    let variable = self.bind(&unraw(&pat.ident), ty);
                    let count = counter.as_ref().unwrap_or(&variable);
                    self.w.open(&format!("{label}for (let {count} = {start}, {bound} = {end}; {count} {comparison} {bound}; {count}++) {{"), Some(span));
                    if counter.is_some() {
                        self.w.line(&format!("let {variable} = {count};"), None);
                    }
                    self.block_into(&mut looped.body, None, None);
                    self.w.close("}");
                    self.pop_scope();
                    return Ok(Ty::Unit);
                }
                // An array that is `Copy` is gone over as it was: the body
                // may write into it.
                let iterable = self.expr(&mut looped.expr, None)?;
                // `for x in &mut v`: `x` is a `&mut` to each element.
                let iterable = lent_each(iterable);
                self.for_each(looped, iterable, &label, span)
            }
            _ => Err(()),
        }
    }

    /// The integer type that a range from `start` to `end` counts in: the
    /// browser counts nothing else.
    fn counted(&mut self, start: &Ty, end: &Ty, span: Span) -> R<IntK> {
        match self.unify(start, end) {
            Ty::Int(kind) if matches!((start, end), (Ty::Int(_), Ty::Int(_))) => Ok(kind),
            other => {
                let other = if matches!(start, Ty::Int(_)) { end.clone() } else { other };
                self.fail(
                    span,
                    &format!("a range of `{other}`"),
                    "the browser counts integers; for characters go over a text, as in \
                     `\"abc\".chars()`, and give a number from outside its type first, as in \
                     `let last: u32 = page.last;`",
                )
            }
        }
    }

    /// `value` where Rust takes an `impl IntoIterator` (of `element`, if
    /// that is known): an `Option` is none or one of what it holds, and in
    /// JavaScript no list (L7-F12). A `Result` is refused.
    pub(crate) fn listed(&mut self, value: V, element: Option<&Ty>, span: Span) -> R<V> {
        match value.ty.clone() {
            Ty::Opt(inner) => {
                if let Some(element) = element {
                    self.fits(element, &inner);
                }
                let list = value.map(|js| format!("rn.it([{js}].filter(($x) => $x !== null))"));
                Ok(list.typed(Ty::iter_over(*inner)))
            }
            Ty::Res(..) => self.result_as_list(span),
            Ty::Opaque(name) if name == "Result" => self.result_as_list(span),
            // It may be an `Option`, or a map.
            Ty::Opaque(_) => self.unknown_as_list(span),
            _ => Ok(value),
        }
    }

    pub(crate) fn unknown_as_list<T>(&mut self, span: Span) -> R<T> {
        self.fail(
            span,
            "a value of an unknown type taken as a list",
            "give it its type first, as in `let tags: Vec<String> = post.tags.clone();`",
        )
    }

    pub(crate) fn result_as_list<T>(&mut self, span: Span) -> R<T> {
        self.fail(
            span,
            "a `Result` taken as a list",
            "take its `.ok()`, an `Option`, or match on it",
        )
    }

    fn for_each(
        &mut self,
        looped: &mut syn::ExprForLoop,
        iterable: V,
        label: &str,
        span: Span,
    ) -> R<Ty> {
        let iterable = self.listed(iterable, None, span)?;
        let Some(element) = iterable.ty.element() else {
            return self.fail(
                span,
                &format!("iterating {}", iterable.ty),
                "the subset iterates vectors, iterators, ranges, and strings' characters",
            );
        };
        let js = self.flush(iterable);
        let item = self.temp();
        self.push_scope();
        self.w.open(&format!("{label}for (const {item} of {js}) {{"), Some(span));
        let (_, bindings) = self.pattern(&looped.pat, &item, &element)?;
        for (name, value, ty) in bindings {
            self.bind_pattern(&name, &value, ty, false, None);
        }
        self.block_into(&mut looped.body, None, None);
        self.w.close("}");
        self.pop_scope();
        Ok(Ty::Unit)
    }

    // ---------------------------------------------------- closures ----

    pub(crate) fn closure(&mut self, closure: &mut syn::ExprClosure, expect: Option<&Ty>) -> R<V> {
        let span = closure.span();
        let params: Vec<Ty> = match expect {
            // A closure passed where a function of known parameters goes
            // (`impl Fn(&mut i32)`).
            Some(Ty::Fn(params, _)) if params.len() == closure.inputs.len() => params.clone(),
            Some(Ty::Fn(..)) | None => vec![Ty::Opaque("_".into()); closure.inputs.len()],
            Some(Ty::Tuple(items)) => items.clone(),
            Some(other) => vec![other.clone(); closure.inputs.len()],
        };
        self.closure_with(closure, &params, span)
    }

    /// A `move` closure: its body reads its own copies of the outer
    /// variables it captures, taken where the closure is written, not the
    /// variables themselves as a JavaScript closure would (L7-F21).
    fn move_closure(&mut self, closure: &mut syn::ExprClosure, params: &[Ty], span: Span) -> R<V> {
        self.moves.borrow_mut().push((self.scopes.len(), Vec::new()));
        let capture = closure.capture.take();
        let function = self.closure_with(closure, params, span);
        closure.capture = capture;
        let (_, captured) = self.moves.borrow_mut().pop().unwrap_or_default();
        let function = function?;
        if captured.is_empty() {
            return Ok(function);
        }
        let mut names = Vec::new();
        let mut copies = Vec::new();
        for binding in captured {
            if binding.mut_ref {
                return self.fail(
                    span,
                    "a `move` closure capturing a `&mut`",
                    "pass the `&mut` to the closure as a parameter, or drop the `move`",
                );
            }
            if !binding.js.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                return self.fail(
                    span,
                    "a `move` closure capturing a borrowed element",
                    "copy the element into a variable before the closure",
                );
            }
            copies.push(match binding.ty {
                ty if ty.is_primitive() => binding.js.clone(),
                Ty::Fn(..) if !self.module.took.counts => binding.js.clone(),
                _ => self.module.own(&binding.js),
            });
            names.push(binding.js);
        }
        let (names, copies) = (names, copies.join(", "));
        if self.module.took.counts {
            // A copy starts from what this one has come to.
            let again: Vec<String> = names.iter().map(|name| self.module.own(name)).collect();
            let (names, again) = (names.join(", "), again.join(", "));
            return Ok(function.map(|js| {
                format!(
                    "(($new) => ($new = ({names}) => {{ const $f = {js}; $f.$copy = () => $new({again}); return $f; }})({copies}))()"
                )
            }));
        }
        Ok(function.map(|js| format!("(({}) => {js})({copies})", names.join(", "))))
    }

    /// A closure whose parameters have `params`' types.
    pub(crate) fn closure_with(
        &mut self,
        closure: &mut syn::ExprClosure,
        params: &[Ty],
        span: Span,
    ) -> R<V> {
        if closure.capture.is_some() {
            return self.move_closure(closure, params, span);
        }
        self.push_scope();
        let mut names = Vec::new();
        let mut destructure = Vec::new();
        let mut param_types = Vec::new();
        for (input, ty) in closure
            .inputs
            .iter()
            .zip(params.iter().cloned().chain(std::iter::repeat(Ty::Opaque("_".into()))))
        {
            let (pat, ty) = match input {
                syn::Pat::Type(typed) => ((*typed.pat).clone(), self.module.read(&typed.ty)),
                other => (other.clone(), ty),
            };
            param_types.push(ty.clone());
            match &pat {
                // An `iter_mut` item: a cell, read and written through.
                syn::Pat::Ident(ident) if matches!(ty, Ty::Mut(_)) => {
                    let Ty::Mut(inner) = ty else { return Err(()) };
                    names.push(self.bind_cell(&unraw(&ident.ident), *inner));
                }
                // A `mut` one of a `Copy` type is bound below, to a copy
                // of its own: the caller may hand over a place (L7-F12).
                syn::Pat::Ident(ident)
                    if ident.mutability.is_none() || !self.module.copies(&ty) =>
                {
                    names.push(self.bind(&unraw(&ident.ident), ty));
                }
                syn::Pat::Wild(_) => names.push(self.temp()),
                syn::Pat::Reference(reference)
                    if !matches!(ty, Ty::Mut(_))
                        && matches!(&*reference.pat, syn::Pat::Ident(ident) if ident.mutability.is_none()) =>
                {
                    let syn::Pat::Ident(ident) = &*reference.pat else { return Err(()) };
                    names.push(self.bind(&unraw(&ident.ident), ty));
                }
                other => {
                    let argument = self.temp();
                    names.push(argument.clone());
                    destructure.push((other.clone(), argument, ty));
                }
            }
        }
        let mut result_ty = Ty::Unit;
        let body = self.capture(|cx| {
            for (pat, argument, ty) in destructure {
                if let Ok((_, bindings)) = cx.pattern(&pat, &argument, &ty) {
                    for (name, value, ty) in bindings {
                        cx.bind_pattern(&name, &value, ty, false, None);
                    }
                }
            }
            if let Ok(value) = cx.kept(&mut closure.body, None) {
                result_ty = value.ty.clone();
                let js = cx.flush(value);
                cx.w.line(&format!("return {js};"), Some(span));
            }
        });
        self.pop_scope();
        Ok(V::new(
            format!("(({}) => {{\n{body}\n}})", names.join(", ")),
            Ty::Fn(param_types, Box::new(result_ty)),
        ))
    }

    // ------------------------------------------------ struct literals ----

    fn struct_literal(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::Struct(literal) = expr else { return Err(()) };
        let span = literal.span();
        let segments: Vec<String> =
            literal.path.segments.iter().map(|segment| unraw(&segment.ident)).collect();
        let name = segments.last().cloned().unwrap_or_default();
        let owner =
            if segments.len() >= 2 { segments[segments.len() - 2].clone() } else { String::new() };
        let owner = if owner == "Self" { self.self_ty.clone().unwrap_or_default() } else { owner };
        // A module struct, or `Self`.
        let struct_name =
            if name == "Self" { self.self_ty.clone().unwrap_or_default() } else { name.clone() };
        let own = is_own(&literal.path, 0);
        if let Some(def) = self.module.structs.get(&struct_name).filter(|_| own).cloned() {
            let mut seq = Seq::new();
            let mut fields = Vec::new();
            for field in &mut literal.fields {
                let syn::Member::Named(member) = &field.member else {
                    return self.fail(
                        field.span(),
                        "a numbered field",
                        "write a tuple struct with its constructor",
                    );
                };
                let member = unraw(member);
                let Some((_, ty)) = def.fields.iter().find(|(name, _)| *name == member) else {
                    return self.fail(
                        field.span(),
                        &format!("`{member}`"),
                        &format!("`{struct_name}` has no such field"),
                    );
                };
                let value = self.expr(&mut field.expr, Some(ty))?;
                fields.push((member, seq.add(self, value)));
            }
            let base = match &mut literal.rest {
                Some(rest) => {
                    let base = if is_default_call(rest) {
                        match self.module.default_js(&Ty::Adt(struct_name.clone()), span) {
                            Ok(js) => js,
                            Err(error) => {
                                self.error(error);
                                return Err(());
                            }
                        }
                    } else {
                        // Rust evaluates the fields, then `..base`; a spread
                        // comes first in a JavaScript object literal, so the
                        // fields are read before it (L7-F29).
                        let value = self.expr(rest, Some(&Ty::Adt(struct_name.clone())))?;
                        seq.settle(self);
                        let base = seq.add(self, value);
                        self.module.own(seq.get(base))
                    };
                    format!("...{base}, ")
                }
                None => String::new(),
            };
            let fields: Vec<String> = fields
                .iter()
                .map(|(member, index)| format!("{}: {}", string(member), seq.get(*index)))
                .collect();
            let js = format!("{{ {base}{} }}", fields.join(", "));
            return Ok(seq.finish(js, Ty::Adt(struct_name)));
        }
        // A module enum's struct variant.
        let own = is_own(&literal.path, 1);
        if let Some(def) = self.module.enums.get(&owner).filter(|_| own).cloned() {
            let Some((_, Shape::Struct(shape))) =
                def.variants.iter().find(|(variant, _)| *variant == name)
            else {
                return self.fail(
                    span,
                    &format!("`{owner}::{name} {{ .. }}`"),
                    "no such struct variant",
                );
            };
            let mut seq = Seq::new();
            let mut fields = Vec::new();
            for field in &mut literal.fields {
                let syn::Member::Named(member) = &field.member else { return Err(()) };
                let member = unraw(member);
                let ty = shape.iter().find(|(name, _)| *name == member).map(|(_, ty)| ty.clone());
                let value = self.expr(&mut field.expr, ty.as_ref())?;
                // A `Copy` value put in a variant is a copy (L7-F12).
                fields.push((member, seq.add(self, value)));
            }
            let fields: Vec<String> = fields
                .iter()
                .map(|(member, index)| format!("{}: {}", string(member), seq.get(*index)))
                .collect();
            let js = format!("{{ {}: {{ {} }} }}", string(&name), fields.join(", "));
            return Ok(seq.finish(js, Ty::Adt(owner)));
        }
        crate::methods::framework_struct(self, literal, &owner, &name, expect)
    }
}

/// A block's last statement written as a macro with no semicolon (`rsx! {}`,
/// `format!(..)`) is its value: syn reads it as a macro statement.
fn tail_macro(block: &mut syn::Block) {
    if let Some(syn::Stmt::Macro(mac)) = block.stmts.last()
        && mac.semi_token.is_none()
    {
        let expr =
            syn::Expr::Macro(syn::ExprMacro { attrs: mac.attrs.clone(), mac: mac.mac.clone() });
        if let Some(last) = block.stmts.last_mut() {
            *last = syn::Stmt::Expr(expr, None);
        }
    }
}

/// Whether a value read from `expr` may be a place's own object: a
/// variable, a field, an element, `*r`, or what a method returns
/// (`o`, unwrapped). Any other expression makes a new value.
/// A type as the subject of a refusal: "an `Option<()>`", "a `u8`", "an
/// `f64`", or the description itself ("an iterator over ..").
pub fn described(ty: &Ty) -> String {
    let text = ty.to_string();
    if text.starts_with("a ") || text.starts_with("an ") {
        return text;
    }
    // By sound: "an `i32`", "an `f64`", "a `u8`", "a `usize`".
    let mut chars = text.chars();
    let first = chars.next().unwrap_or('_');
    let vowel = matches!(first, 'A' | 'E' | 'I' | 'O' | 'a' | 'e' | 'i' | 'o')
        || (first == 'f' && chars.next().is_some_and(|second| second.is_ascii_digit()));
    if vowel { format!("an `{text}`") } else { format!("a `{text}`") }
}

/// A value holding a `&mut` as the subject of a refusal: "a `&mut i32`",
/// "a `Vec` holding a `&mut i32`". The rest of the type is not written, as
/// the types the translator reads a shared `&` through do not keep it.
fn described_mut(ty: &Ty) -> String {
    fn held(ty: &Ty) -> Option<&Ty> {
        match ty {
            Ty::Mut(_) => Some(ty),
            Ty::Vec(inner) | Ty::Array(inner) | Ty::Opt(inner) | Ty::Iter(inner, _) => held(inner),
            Ty::Res(ok, err) => held(ok).or_else(|| held(err)),
            Ty::Tuple(items) => items.iter().find_map(held),
            Ty::Fn(params, output) => params.iter().find_map(held).or_else(|| held(output)),
            _ => None,
        }
    }
    let shape = match ty {
        Ty::Vec(_) => "a `Vec`",
        Ty::Array(_) => "an array",
        Ty::Opt(_) => "an `Option`",
        Ty::Res(..) => "a `Result`",
        Ty::Tuple(_) => "a tuple",
        Ty::Iter(..) => "an iterator",
        Ty::Fn(..) => "a function",
        _ => return described(ty),
    };
    match held(ty) {
        Some(inner) => format!("{shape} holding {}", described(inner)),
        None => described(ty),
    }
}

/// `&mut v` where its elements are taken one by one: a `&mut` to each of a
/// `Vec`, or to the one of an `Option` (L7-F12). Anything else as it is.
pub fn lent_each(value: V) -> V {
    match (value.mutref.clone(), value.ty.unarray()) {
        (Some(place), Ty::Vec(element)) => {
            value.map(|_| format!("rn.itMut({place})")).typed(Ty::iter_over(Ty::Mut(element)))
        }
        (Some(place), Ty::Opt(inner)) if !matches!(*inner, Ty::Mut(_)) => {
            let cell = crate::pat::cell_over(&place);
            let one = format!("({place} === null ? [] : [{cell}])");
            value.map(|_| one).typed(Ty::iter_over(Ty::Mut(inner)))
        }
        _ => value,
    }
}

/// Whether `pat` binds a name with `ref mut`.
fn binds_ref_mut(pat: &syn::Pat) -> bool {
    struct RefMut(bool);
    impl<'ast> syn::visit::Visit<'ast> for RefMut {
        fn visit_pat_ident(&mut self, ident: &'ast syn::PatIdent) {
            self.0 |= ident.by_ref.is_some() && ident.mutability.is_some();
            syn::visit::visit_pat_ident(self, ident);
        }
    }
    let mut visitor = RefMut(false);
    syn::visit::Visit::visit_pat(&mut visitor, pat);
    visitor.0
}

/// Whether `expr` is a `&mut` (a `&mut place` or a variable holding one),
/// so a pattern on it binds places by default.
fn matched_through_mut(cx: &Cx<'_>, expr: &syn::Expr) -> bool {
    match bare(expr) {
        syn::Expr::Reference(reference) => reference.mutability.is_some(),
        syn::Expr::Path(path) => path
            .path
            .get_ident()
            .and_then(|ident| cx.lookup(&unraw(ident)))
            .is_some_and(|binding| binding.mut_ref),
        _ => false,
    }
}

pub fn reads_place(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Paren(inner) => reads_place(&inner.expr),
        syn::Expr::Group(inner) => reads_place(&inner.expr),
        syn::Expr::Path(_) | syn::Expr::Field(_) | syn::Expr::Index(_) => true,
        // Some give what is in a collection; a clone is no one else's.
        syn::Expr::MethodCall(call) => call.method != "clone",
        syn::Expr::Unary(unary) => matches!(unary.op, syn::UnOp::Deref(_)),
        _ => false,
    }
}

/// Whether `ty` holds a `&mut` only where the subset has one: an
/// `Option`'s (`get_mut`) or an iterator's item (`iter_mut`).
pub fn mut_allowed(ty: &Ty) -> bool {
    fn none(ty: &Ty) -> bool {
        match ty {
            Ty::Mut(_) => false,
            Ty::Vec(inner) | Ty::Array(inner) | Ty::Opt(inner) | Ty::Iter(inner, _) => none(inner),
            // A function may take a `&mut`; it is called with a cell.
            Ty::Fn(params, output) => params.iter().all(item) && none(output),
            Ty::Res(ok, err) => none(ok) && none(err),
            Ty::Tuple(items) => items.iter().all(none),
            _ => true,
        }
    }
    /// A `&mut` of a type holding none, or a type holding none.
    fn item(ty: &Ty) -> bool {
        match ty {
            Ty::Mut(target) => none(target),
            other => none(other),
        }
    }
    match ty {
        Ty::Opt(inner) => item(inner),
        // `iter_mut()`, and its `enumerate()` and `zip(..)`.
        Ty::Iter(inner, _) => match &**inner {
            Ty::Tuple(items) => items.iter().all(item),
            other => item(other),
        },
        other => none(other),
    }
}

/// Whether finding the place `expr` twice does nothing: a variable, or a
/// field of one.
fn plain_place(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Paren(inner) => plain_place(&inner.expr),
        syn::Expr::Group(inner) => plain_place(&inner.expr),
        syn::Expr::Field(field) => plain_place(&field.base),
        syn::Expr::Unary(unary) => plain_place(&unary.expr),
        syn::Expr::Path(_) => true,
        _ => false,
    }
}

pub fn contains_let(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Let(_) => true,
        syn::Expr::Binary(binary) if matches!(binary.op, syn::BinOp::And(_)) => {
            contains_let(&binary.left) || contains_let(&binary.right)
        }
        syn::Expr::Paren(inner) => contains_let(&inner.expr),
        _ => false,
    }
}

pub fn label_js(lifetime: &syn::Lifetime) -> String {
    format!("L_{}", unraw(&lifetime.ident))
}

pub fn paren(js: &str) -> String {
    let simple = js.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.');
    if simple { js.to_owned() } else { format!("({js})") }
}

/// `Default::default()` or `T::default()`.
pub fn is_default_call(expr: &syn::Expr) -> bool {
    matches!(expr, syn::Expr::Call(call) if matches!(&*call.func, syn::Expr::Path(path) if last_segment(&path.path) == "default"))
}
