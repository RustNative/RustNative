//! A client module's items — its data types, functions, and the state
//! type's methods — and the translation of each function.

use std::collections::{HashMap, HashSet};

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::Visit;

use crate::compare::unnamed;
use crate::constant::{self, Not, Numbers};
use crate::emit::{Writer, ident, string, unraw};
use crate::ty::{FloatK, IntK, Ty, read};
use crate::{Translation, refuse};

/// A struct's fields.
#[derive(Debug, Clone)]
pub struct StructDef {
    /// Each field and its type, in order.
    pub fields: Vec<(String, Ty)>,
    /// A tuple struct (fields named `0`, `1`, …).
    pub tuple: bool,
    /// Whether it derives `Copy`.
    pub copy: bool,
    /// Whether it derives `Default`.
    pub default: bool,
}

/// A variant's shape.
#[derive(Debug, Clone)]
pub enum Shape {
    /// No fields.
    Unit,
    /// Fields by position.
    Tuple(Vec<Ty>),
    /// Named fields.
    Struct(Vec<(String, Ty)>),
}

/// An enum's variants.
#[derive(Debug, Clone)]
pub struct EnumDef {
    /// Each variant and its shape, in order.
    pub variants: Vec<(String, Shape)>,
    /// Whether it derives `Copy`.
    pub copy: bool,
    /// The variant marked `#[default]`.
    pub default: Option<String>,
}

/// How a method takes `self`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receiver {
    /// `self`: a copy when `Self` is `Copy`.
    Value,
    /// `&self`.
    Ref,
    /// `&mut self`: a cell, so `*self = ..` replaces the caller's value.
    Mut,
}

/// A function's or a method's signature.
#[derive(Debug, Clone)]
pub struct FnSig {
    /// The type of each parameter, without `self`.
    pub params: Vec<Ty>,
    /// What it returns.
    pub ret: Ty,
    /// How it takes `self`, if it does.
    pub receiver: Option<Receiver>,
}

/// Everything the translator knows about a client module.
#[derive(Debug, Default)]
pub struct Module {
    /// The module's name.
    pub name: String,
    /// Its structs, by name.
    pub structs: HashMap<String, StructDef>,
    /// Its enums, by name.
    pub enums: HashMap<String, EnumDef>,
    /// Its free functions, by name.
    pub fns: HashMap<String, FnSig>,
    /// Its methods, by type and name.
    pub methods: HashMap<(String, String), FnSig>,
    /// Its constants, by name.
    pub consts: HashMap<String, Ty>,
    /// Those that are values and not references: Rust makes a new value
    /// wherever one is named, and JavaScript has the one object (web
    /// review 7).
    pub const_values: HashSet<String>,
    /// What each of its types derives, by type.
    pub derived: HashMap<String, Vec<String>>,
    /// The traits it declares, by name, and their methods.
    pub traits: HashMap<String, Vec<String>>,
    /// The other names it gives to types: `type M = N;`, `use self::N as M;`.
    pub aliases: HashSet<String>,
    /// The type of the message its component's `update` takes.
    pub message: Ty,
    /// Whether one of its `move` closures writes to what it took with it: a
    /// copy of that closure counts by itself (L7-F12).
    pub counts: bool,
    /// Its functions that are seen to change nothing but what they are given.
    pub harmless: crate::changes::Harmless,
}

/// Whether the runtime orders values of `ty` as Rust does: a float by
/// itself with JavaScript's operators, everything else with `rn.cmp`. That
/// answers less, equal, or greater, and a NaN inside a vector, a tuple, or
/// an option is none of them (L7-F12).
pub fn orderable(ty: &Ty) -> bool {
    fn total(ty: &Ty) -> bool {
        match ty {
            Ty::Int(_) | Ty::Str | Ty::Char | Ty::Bool => true,
            Ty::Vec(inner) | Ty::Array(inner) | Ty::Iter(inner, _) | Ty::Opt(inner) => total(inner),
            Ty::Tuple(items) => items.iter().all(total),
            _ => false,
        }
    }
    matches!(ty, Ty::Float(_)) || total(ty)
}

/// Whether a value of `ty` is a JavaScript object that client logic can
/// write into. Into a framework value with no field the subset can assign
/// it cannot: its builder methods give a new one.
pub fn writable(ty: &Ty) -> bool {
    let fixed = ty.is_framework_copy() && crate::methods::framework_fields(ty).is_none();
    !ty.is_primitive() && !fixed
}

impl Module {
    /// A copy of the value that `js` reads. `rn.clone` leaves a function as
    /// it is; where one may count, its copy is another function.
    pub fn own(&self, js: &str) -> String {
        format!("{}({js})", if self.counts { "$own" } else { "rn.clone" })
    }

    /// Whether `name` is a type this module declares.
    pub fn is_local(&self, name: &str) -> bool {
        self.structs.contains_key(name) || self.enums.contains_key(name)
    }

    /// What `ty` is to the translator, among this module's types.
    pub fn read(&self, ty: &syn::Type) -> Ty {
        read(ty, &|name| self.is_local(name))
    }

    /// Whether `ty` is `Copy`, or may be: a type from outside the module
    /// does not say. A copy of one that was moved is only a copy.
    pub fn is_copy(&self, ty: &Ty) -> bool {
        let part = |item: &Ty| item.is_primitive() || self.is_copy(item);
        match ty {
            Ty::Opaque(_) => true,
            // Only the copy of one that counts is another.
            Ty::Fn(..) => self.counts,
            Ty::Adt(name) => {
                self.structs.get(name).is_some_and(|def| def.copy)
                    || self.enums.get(name).is_some_and(|def| def.copy)
            }
            Ty::Tuple(items) => items.iter().all(part),
            Ty::Array(inner) | Ty::Opt(inner) => part(inner),
            Ty::Res(ok, err) => part(ok) && part(err),
            framework => framework.is_framework_copy(),
        }
    }

    /// Whether a by-value read of a `ty` must copy: a `Copy` value that
    /// is a JavaScript object, which assignment would share (L7-F12). A
    /// framework value with no field the subset can assign may be shared:
    /// its builder methods give a new one.
    pub fn copies(&self, ty: &Ty) -> bool {
        self.is_copy(ty) && writable(ty)
    }

    /// The type in `ty` for which the runtime's `rn.eq` may not answer as
    /// its `PartialEq` does: one from outside the module, by itself or
    /// inside another, which may compare in any way (L7-F12). A type of the
    /// module derives it (see `underived`), and the framework's are known.
    pub fn outsider(&self, ty: &Ty) -> Option<String> {
        let outside = |ty: &Ty| match ty {
            // What the runtime itself makes, and what holds no value yet.
            Ty::Opaque(name) if matches!(name.as_str(), "VirtualRange" | "Ordering") => None,
            Ty::Opaque(name) => Some(name.clone()),
            _ => None,
        };
        self.within(ty, &outside, &mut HashSet::new())
    }

    /// The type of the module in `ty` that does not derive `wanted`: where
    /// Rust uses that trait all the same, its `impl` is written by hand, in
    /// a place or under a name the translator does not see.
    pub fn underived(&self, ty: &Ty, wanted: &str) -> Option<String> {
        let lacks = |ty: &Ty| match ty {
            Ty::Adt(name) => {
                let all = self.derived.get(name);
                let has = all.is_some_and(|all| all.iter().any(|it| it == wanted));
                (!has).then(|| name.clone())
            }
            _ => None,
        };
        self.within(ty, &lacks, &mut HashSet::new())
    }

    /// The first type for which `found` has an answer: `ty`, or one it holds.
    fn within(
        &self,
        ty: &Ty,
        found: &dyn Fn(&Ty) -> Option<String>,
        seen: &mut HashSet<String>,
    ) -> Option<String> {
        if let Some(answer) = found(ty) {
            return Some(answer);
        }
        match ty {
            Ty::Adt(name) => {
                if !seen.insert(name.clone()) {
                    return None;
                }
                let fields = self.structs.get(name).into_iter().flat_map(|def| &def.fields);
                let variants = self.enums.get(name).into_iter().flat_map(|def| &def.variants);
                let held = variants.flat_map(|(_, shape)| match shape {
                    Shape::Unit => Vec::new(),
                    Shape::Tuple(items) => items.iter().collect(),
                    Shape::Struct(fields) => fields.iter().map(|(_, ty)| ty).collect(),
                });
                fields.map(|(_, ty)| ty).chain(held).find_map(|ty| self.within(ty, found, seen))
            }
            Ty::Vec(inner)
            | Ty::Array(inner)
            | Ty::Opt(inner)
            | Ty::Mut(inner)
            | Ty::Iter(inner, _) => self.within(inner, found, seen),
            Ty::Res(ok, err) => {
                self.within(ok, found, seen).or_else(|| self.within(err, found, seen))
            }
            Ty::Tuple(items) => items.iter().find_map(|ty| self.within(ty, found, seen)),
            _ => None,
        }
    }

    /// Whether a value of `ty` can be JavaScript `null`: `()`, an
    /// `Option`, or a one-field tuple struct (which is its field) of one.
    pub fn nullable(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Unit | Ty::Opt(_) => true,
            Ty::Adt(name) => self.structs.get(name).is_some_and(|def| {
                def.tuple && def.fields.len() == 1 && self.nullable(&def.fields[0].1)
            }),
            _ => false,
        }
    }

    /// The JavaScript names declared at the module's top level, which no
    /// local may take: a `let` would put the module's name in its temporal
    /// dead zone for the whole block (L7-F12).
    pub fn top_level_names(&self) -> HashSet<String> {
        let mut names: HashSet<String> = ["rn", "fns"].into_iter().map(str::to_owned).collect();
        names.extend(self.fns.keys().map(|name| ident(name)));
        names.extend(self.consts.keys().map(|name| ident(name)));
        names.extend(self.structs.keys().map(|name| format!("{name}$default")));
        names.extend(self.methods.keys().map(|(ty, method)| format!("{ty}${method}")));
        names
    }

    /// A JavaScript expression for `ty`'s `Default::default()`.
    pub fn default_js(&self, ty: &Ty, span: Span) -> Result<String, syn::Error> {
        Ok(match ty {
            Ty::Int(_) | Ty::Float(_) => "0".into(),
            Ty::Bool => "false".into(),
            Ty::Str => "\"\"".into(),
            Ty::Char => "\"\\u0000\"".into(),
            Ty::Unit | Ty::Opt(_) => "null".into(),
            Ty::Vec(_) => "[]".into(),
            Ty::Tuple(items) => {
                let items: Result<Vec<String>, _> = items.iter().map(|item| self.default_js(item, span)).collect();
                format!("[{}]", items?.join(", "))
            }
            Ty::Adt(name) if self.structs.get(name).is_some_and(|def| def.default) => format!("{name}$default()"),
            Ty::Adt(name) => match self.enums.get(name).and_then(|def| def.default.clone()) {
                Some(variant) => string(&variant),
                None => return Err(refuse(span, &format!("`{name}::default()`"), "the type has no `Default`")),
            },
            Ty::Layout => "rn.layout()".into(),
            Ty::Container => "rn.containerStyle()".into(),
            Ty::Visual => "{ fg: null, bg: null, border: null, radius: null, font: null, padding: null, shadow: null }".into(),
            Ty::Input => "rn.inputInterest()".into(),
            Ty::Typography => "{ family: \"system-ui\", size: 14, weight: 400 }".into(),
            Ty::Insets | Ty::Margin => "{ top: 0, end: 0, bottom: 0, start: 0 }".into(),
            Ty::Constraints => "{ min_width: 0, max_width: null, min_height: 0, max_height: null }".into(),
            Ty::SizeMode => "\"Auto\"".into(),
            Ty::Alignment => "\"Stretch\"".into(),
            Ty::Date => "{ year: 1970, month: 1, day: 1 }".into(),
            other => return Err(refuse(span, &format!("`{other}::default()`"), "the subset has no default for it")),
        })
    }
}

/// The names that `tree` gives by `as`.
fn renamed(tree: &syn::UseTree, out: &mut HashSet<String>) {
    match tree {
        syn::UseTree::Rename(name) => {
            out.insert(unraw(&name.rename));
        }
        syn::UseTree::Path(path) => renamed(&path.tree, out),
        syn::UseTree::Group(group) => group.items.iter().for_each(|tree| renamed(tree, out)),
        syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
    }
}

/// Whether `items` derive or write `Default` for their type `name`.
fn defaults(items: &[syn::Item], name: &str) -> bool {
    let derived = |attrs: &[syn::Attribute]| derives(attrs).iter().any(|it| it == "Default");
    items.iter().any(|item| match item {
        syn::Item::Struct(item) => unraw(&item.ident) == name && derived(&item.attrs),
        syn::Item::Enum(item) => unraw(&item.ident) == name && derived(&item.attrs),
        syn::Item::Impl(item) => {
            let of = matches!(&*item.self_ty, syn::Type::Path(ty) if crate::ty::last_segment(&ty.path) == name);
            of && is_default(item)
        }
        _ => false,
    })
}

/// The framework's traits that a type of a client module may have: nothing
/// that is translated calls them.
const FOR_THE_SERVER: &[&str] = &["ApiSchema", "ServerFn"];

/// Whether `item` is the one `impl` of a trait that is translated: `Default`
/// itself, and not another trait that `use` calls so.
pub fn is_default(item: &syn::ItemImpl) -> bool {
    let named =
        item.trait_.as_ref().is_some_and(|(_, path, _)| crate::ty::last_segment(path) == "Default");
    let only =
        |it: &syn::ImplItem| matches!(it, syn::ImplItem::Fn(it) if it.sig.ident == "default");
    named && item.items.iter().all(only)
}

/// How a name is bound in a function.
#[derive(Debug, Clone)]
pub struct Binding {
    /// Its JavaScript: a variable, or for an alias of a place (`for x in
    /// v.iter_mut()` over primitives), that place.
    pub js: String,
    pub ty: Ty,
    /// A `&mut` borrow: `js` is the borrowed place (stable: see
    /// [`V::mutref`]), read and written through.
    pub mut_ref: bool,
}

pub use crate::ir::V;

/// One function's translation.
pub struct Cx<'a> {
    pub module: &'a Module,
    pub scopes: Vec<Vec<(String, Binding)>>,
    pub names: HashSet<String>,
    pub vars: Vec<Option<IntK>>,
    /// What each float literal without a type became, once that is known.
    pub floats: Vec<Option<FloatK>>,
    pub temps: u32,
    pub errors: Vec<syn::Error>,
    pub ret: Ty,
    pub w: Writer,
    pub css: &'a mut Vec<(String, String)>,
    pub tokens: &'a mut Vec<String>,
    pub server_fns: &'a mut Vec<syn::Path>,
    pub self_ty: Option<String>,
    /// Inside a loop used as a value: the temporary its `break` assigns.
    pub break_target: Option<Option<String>>,
    /// The label of the innermost `loop`, as JavaScript has it.
    pub break_label: Option<String>,
    /// The type a value-`break` gave.
    pub break_ty: Option<Ty>,
    /// The integer kinds rewritten arithmetic names (`rt::add::<K>`), by
    /// placeholder index.
    pub kinds: Vec<IntK>,
    /// The `move` closures being translated, innermost last: the scope
    /// depth each starts at, and the outer bindings it reads (L7-F21).
    pub moves: std::cell::RefCell<Vec<(usize, Vec<Binding>)>>,
    /// The variables that hold a function seen to change nothing outside
    /// itself.
    pub harmless: HashSet<String>,
}

impl<'a> Cx<'a> {
    pub fn new(
        module: &'a Module,
        css: &'a mut Vec<(String, String)>,
        tokens: &'a mut Vec<String>,
        server_fns: &'a mut Vec<syn::Path>,
    ) -> Self {
        Self {
            module,
            scopes: vec![Vec::new()],
            names: module.top_level_names(),
            vars: Vec::new(),
            floats: Vec::new(),
            temps: 0,
            errors: Vec::new(),
            ret: Ty::Unit,
            harmless: HashSet::new(),
            w: Writer::new(),
            css,
            tokens,
            server_fns,
            self_ty: None,
            break_target: None,
            break_label: None,
            break_ty: None,
            kinds: Vec::new(),
            moves: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// Binds `name` as a fresh JavaScript variable; returns its name.
    pub fn bind(&mut self, name: &str, ty: Ty) -> String {
        let base = ident(name);
        let mut js = base.clone();
        let mut counter = 1;
        while self.names.contains(&js) {
            js = format!("{base}${counter}");
            counter += 1;
        }
        self.names.insert(js.clone());
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name.to_owned(), Binding { js: js.clone(), ty, mut_ref: false }));
        }
        js
    }

    /// Binds `name` to an existing JavaScript expression (an alias).
    pub fn alias(&mut self, name: &str, js: String, ty: Ty) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name.to_owned(), Binding { js, ty, mut_ref: false }));
        }
    }

    /// Binds `name` as a `&mut` borrow of `place`.
    pub fn alias_mut(&mut self, name: &str, place: String, ty: Ty) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name.to_owned(), Binding { js: place, ty, mut_ref: true }));
        }
    }

    /// Binds `name` to a cell held in a fresh constant written by the
    /// caller: the binding is the cell's place, `name.$v`. Returns the
    /// constant's name.
    pub fn bind_cell(&mut self, name: &str, ty: Ty) -> String {
        let variable = self.bind(name, Ty::Unit);
        if let Some(scope) = self.scopes.last_mut() {
            scope.pop();
        }
        self.alias_mut(name, format!("{variable}.$v"), ty);
        variable
    }

    /// The binding `name` reads; a `move` closure that it is outside of
    /// captures it.
    pub fn lookup(&self, name: &str) -> Option<&Binding> {
        let (depth, binding) =
            self.scopes.iter().enumerate().rev().find_map(|(depth, scope)| {
                scope
                    .iter()
                    .rev()
                    .find(|(bound, _)| bound == name)
                    .map(|(_, binding)| (depth, binding))
            })?;
        for (start, captured) in self.moves.borrow_mut().iter_mut() {
            if depth < *start && !captured.iter().any(|known| known.js == binding.js) {
                captured.push(binding.clone());
            }
        }
        Some(binding)
    }

    /// Updates a binding's type (an integer literal's kind, learned later).
    pub fn temp(&mut self) -> String {
        self.temps += 1;
        let name = format!("$t{}", self.temps);
        self.names.insert(name.clone());
        name
    }

    pub fn fresh_int(&mut self) -> IntK {
        self.vars.push(None);
        IntK::Var(u32::try_from(self.vars.len() - 1).unwrap_or(0))
    }

    pub fn resolve(&self, kind: IntK) -> IntK {
        let mut kind = kind;
        for _ in 0..64 {
            match kind {
                IntK::Var(index) => match self.vars.get(index as usize).copied().flatten() {
                    Some(next) => kind = next,
                    None => return kind,
                },
                concrete => return concrete,
            }
        }
        kind
    }

    /// Makes two integer kinds one; `false` when they are different
    /// concrete kinds.
    pub fn unify_int(&mut self, a: IntK, b: IntK) -> bool {
        let (a, b) = (self.resolve(a), self.resolve(b));
        match (a, b) {
            (IntK::Var(x), IntK::Var(y)) if x == y => true,
            (IntK::Var(x), other) | (other, IntK::Var(x)) => {
                if let Some(slot) = self.vars.get_mut(x as usize) {
                    *slot = Some(other);
                }
                true
            }
            (a, b) => a == b,
        }
    }

    pub fn fresh_float(&mut self) -> FloatK {
        self.floats.push(None);
        FloatK::Var(u32::try_from(self.floats.len() - 1).unwrap_or(0))
    }

    /// What the type of each float literal became.
    pub fn float_kinds(&self) -> Vec<FloatK> {
        (0..self.floats.len())
            .map(|index| self.float(FloatK::Var(u32::try_from(index).unwrap_or(0))))
            .collect()
    }

    /// The float type `kind` is known to be, if it is.
    pub fn float(&self, kind: FloatK) -> FloatK {
        let mut kind = kind;
        // Each step goes to another literal's type, and never in a circle.
        for _ in 0..=self.floats.len() {
            let FloatK::Var(index) = kind else { break };
            let Some(next) = self.floats.get(index as usize).copied().flatten() else { break };
            kind = next;
        }
        kind
    }

    /// Makes two float types one, and gives it. Two different ones stay so:
    /// Rust refuses them itself, as each literal is written with its type.
    pub fn unify_float(&mut self, a: FloatK, b: FloatK) -> FloatK {
        let (a, b) = (self.float(a), self.float(b));
        let (literal, other) = if matches!(a, FloatK::Var(_)) { (a, b) } else { (b, a) };
        if let (FloatK::Var(index), true) = (literal, a != b)
            && let Some(slot) = self.floats.get_mut(index as usize)
        {
            *slot = Some(other);
        }
        other
    }

    /// Makes the float types in `got` those of `want`, where a value of
    /// `got` is one of `want`.
    pub fn meet(&mut self, want: &Ty, got: &Ty) {
        match (want, got) {
            (Ty::Float(x), Ty::Float(y)) => {
                self.unify_float(*x, *y);
            }
            (Ty::Vec(x) | Ty::Array(x), Ty::Vec(y) | Ty::Array(y))
            | (Ty::Opt(x), Ty::Opt(y))
            | (Ty::Iter(x, _), Ty::Iter(y, _))
            | (Ty::Mut(x), Ty::Mut(y)) => self.meet(x, y),
            (Ty::Tuple(x), Ty::Tuple(y)) => {
                x.iter().zip(y).for_each(|(x, y)| self.meet(x, y));
            }
            (Ty::Res(ok, err), Ty::Res(other, failed)) => {
                self.meet(ok, other);
                self.meet(err, failed);
            }
            _ => {}
        }
    }

    /// A float type as a JavaScript string literal, by a placeholder where
    /// it is not known yet.
    pub fn float_js(&self, kind: FloatK) -> String {
        match self.float(kind) {
            FloatK::Var(index) => format!("\"\u{1}k{index}\u{1}\""),
            known => format!("\"{}\"", known.name()),
        }
    }

    /// `js` rounded to its type: an `f32`'s operations are computed as an
    /// `f64`'s, and rounded.
    pub fn round(&self, js: &str, kind: FloatK) -> String {
        match self.float(kind) {
            FloatK::F32 => format!("Math.fround({js})"),
            FloatK::F64 => js.to_owned(),
            FloatK::Var(index) => format!("\u{1}r{index}\u{1}({js})"),
        }
    }

    /// The number written with `digits`.
    pub fn number(&self, digits: &str, kind: FloatK) -> String {
        match self.float(kind) {
            FloatK::Var(index) => format!("\u{1}n{index}:{digits}\u{1}"),
            known => number_js(digits, known),
        }
    }

    /// Whether a value of type `got` can stand where `want` is expected,
    /// making literal kinds one as [`Cx::unify`] does: integer kinds must
    /// agree, and an integer never stands for another scalar or the reverse.
    pub fn fits(&mut self, want: &Ty, got: &Ty) -> bool {
        let scalar = |ty: &Ty| matches!(ty, Ty::Float(_) | Ty::Bool | Ty::Char | Ty::Str);
        match (want, got) {
            (Ty::Int(x), Ty::Int(y)) => self.unify_int(*x, *y),
            (Ty::Float(_), Ty::Float(_)) => {
                self.meet(want, got);
                true
            }
            (Ty::Vec(x) | Ty::Array(x), Ty::Vec(y) | Ty::Array(y))
            | (Ty::Opt(x), Ty::Opt(y))
            | (Ty::Mut(x), Ty::Mut(y)) => self.fits(x, y),
            (Ty::Int(_), other) | (other, Ty::Int(_)) => !scalar(other),
            _ => true,
        }
    }

    /// Makes two types one where they hold integer literals; returns the
    /// (resolved) type.
    pub fn unify(&mut self, a: &Ty, b: &Ty) -> Ty {
        match (a, b) {
            (Ty::Int(x), Ty::Int(y)) => {
                self.unify_int(*x, *y);
                Ty::Int(self.resolve(*x))
            }
            (Ty::Float(x), Ty::Float(y)) => Ty::Float(self.unify_float(*x, *y)),
            (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
                Ty::Tuple(x.iter().zip(y).map(|(x, y)| self.unify(x, y)).collect())
            }
            (Ty::Res(ok, err), Ty::Res(other, failed)) => {
                Ty::Res(Box::new(self.unify(ok, other)), Box::new(self.unify(err, failed)))
            }
            (Ty::Vec(x), Ty::Vec(y) | Ty::Array(y)) => Ty::Vec(Box::new(self.unify(x, y))),
            (Ty::Array(x), Ty::Vec(y) | Ty::Array(y)) => Ty::Array(Box::new(self.unify(x, y))),
            (Ty::Mut(x), Ty::Mut(y)) => Ty::Mut(Box::new(self.unify(x, y))),
            (Ty::Opt(x), Ty::Opt(y)) => Ty::Opt(Box::new(self.unify(x, y))),
            (Ty::Iter(x, x_pulls), Ty::Iter(y, y_pulls)) => {
                Ty::Iter(Box::new(self.unify(x, y)), *x_pulls || *y_pulls)
            }
            // The one of two outside types whose name is known.
            (Ty::Opaque(name), Ty::Opaque(other)) if unnamed(other) && !unnamed(name) => a.clone(),
            (Ty::Opaque(_), other) | (other, Ty::Opaque(_)) => other.clone(),
            (a, _) => a.clone(),
        }
    }

    /// An integer kind as a JavaScript string literal; an unresolved
    /// literal's kind is a placeholder resolved when the function ends.
    pub fn kind_js(&self, kind: IntK) -> String {
        match self.resolve(kind) {
            IntK::Var(index) => format!("\"\u{1}{index}\u{1}\""),
            concrete => format!("\"{}\"", concrete.name()),
        }
    }

    pub fn error(&mut self, error: syn::Error) {
        self.errors.push(error);
    }

    /// Resolves the placeholders of literals' types in the written lines.
    pub fn finish(mut self) -> (Writer, Vec<syn::Error>) {
        let floats: Vec<FloatK> = self.float_kinds();
        let w = std::mem::take(&mut self.w);
        let Self { vars, errors, .. } = self;
        let float = |index: &str| {
            let index = index.parse::<usize>().ok();
            index.and_then(|index| floats.get(index).copied()).unwrap_or(FloatK::F64)
        };
        let resolve = |index: u32| {
            let mut kind = IntK::Var(index);
            for _ in 0..64 {
                match kind {
                    IntK::Var(index) => match vars.get(index as usize).copied().flatten() {
                        Some(next) => kind = next,
                        None => break,
                    },
                    _ => break,
                }
            }
            kind.name()
        };
        (
            w.map(|line| {
                let mut out = String::with_capacity(line.len());
                let mut parts = line.split('\u{1}');
                if let Some(first) = parts.next() {
                    out.push_str(first);
                }
                let mut inside = true;
                for part in parts {
                    if inside {
                        if let Some(index) = part.strip_prefix('k') {
                            out.push_str(float(index).name());
                        } else if let Some(index) = part.strip_prefix('r') {
                            let rounds = float(index) == FloatK::F32;
                            out.push_str(if rounds { "Math.fround" } else { "" });
                        } else if let Some((index, digits)) =
                            part.strip_prefix('n').and_then(|part| part.split_once(':'))
                        {
                            out.push_str(&number_js(digits, float(index)));
                        } else {
                            out.push_str(resolve(part.parse().unwrap_or(0)));
                        }
                    } else {
                        out.push_str(part);
                    }
                    inside = !inside;
                }
                out
            }),
            errors,
        )
    }
}

/// The JavaScript number that is the `kind` written with `digits`: an `f32`
/// by the exact value it has, as reading its digits as an `f64` and rounding
/// that can give its neighbour.
fn number_js(digits: &str, kind: FloatK) -> String {
    let value = match kind {
        FloatK::F32 => digits.parse::<f32>().map(f64::from),
        _ => digits.parse::<f64>(),
    };
    value.map_or_else(|_| digits.to_owned(), |value| format!("{value:?}"))
}

impl Writer {
    pub fn map(self, f: impl Fn(&str) -> String) -> Self {
        let (text, spans) = self.finish();
        let mut out = Self::new();
        for (line, span) in text.lines().zip(spans) {
            out.line(&f(line), span);
        }
        out
    }

    pub fn append(&mut self, other: Self) {
        let (text, spans) = other.finish();
        for (line, span) in text.lines().zip(spans) {
            self.line(line, span);
        }
    }
}

fn has_attr_path(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident(name))
}

pub fn derives(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut out = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("derive") {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a derive list it cannot read contributes no names; rustc reports the malformed attribute itself"
            )]
            let _ = attr.parse_nested_meta(|meta| {
                out.push(crate::ty::last_segment(&meta.path));
                Ok(())
            });
        }
    }
    out
}

/// Refuses the attributes that would make the browser's program another than
/// Rust's, wherever in the translated items they stand (web review 17): the
/// field of an enum's variant was not looked at, and a `#[cfg]` nowhere.
struct Attributes<'a>(&'a mut Vec<syn::Error>);

impl<'ast> Visit<'ast> for Attributes<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        use syn::Item::{Const, Enum, Fn, Impl, Struct};
        if matches!(item, Const(_) | Enum(_) | Fn(_) | Impl(_) | Struct(_)) {
            syn::visit::visit_item(self, item);
        }
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        let why = "the client module is translated before Rust decides whether that holds, and would \
                   have it in every build; choose outside the module";
        if attr.path().is_ident("serde") {
            check_serde(attr, self.0);
        } else if attr.path().is_ident("cfg") {
            self.0.push(refuse(attr.span(), "`#[cfg(..)]`", why));
        } else if attr.path().is_ident("cfg_attr") {
            // Lints and documentation may differ.
            let mut names = Vec::new();
            if let syn::Meta::List(list) = &attr.meta {
                names_in(list.tokens.clone(), &mut names);
            }
            let changes = |name: &String| {
                matches!(name.as_str(), "serde" | "derive" | "default" | "cfg" | "cfg_attr")
            };
            if let Some(name) = names.iter().find(|name| changes(name)) {
                self.0.push(refuse(attr.span(), &format!("`#[cfg_attr(.., {name})]`"), why));
            }
        }
    }
}

/// The names in `tokens`, in their order.
fn names_in(tokens: proc_macro2::TokenStream, out: &mut Vec<String>) {
    for token in tokens {
        match token {
            proc_macro2::TokenTree::Ident(name) => out.push(unraw(&name)),
            proc_macro2::TokenTree::Group(group) => names_in(group.stream(), out),
            _ => {}
        }
    }
}

/// A `#[serde(...)]` attribute that changes the JSON shape is refused: the
/// generated code reads fields by their Rust names.
fn check_serde(attr: &syn::Attribute, errors: &mut Vec<syn::Error>) {
    #[expect(clippy::let_underscore_must_use, reason = "a derive list it cannot read contributes no names; rustc reports the malformed attribute itself")]
        let _ = attr.parse_nested_meta(|meta| {
            let name = crate::ty::last_segment(&meta.path);
            if !matches!(name.as_str(), "default" | "deny_unknown_fields") {
                errors.push(refuse(
                    attr.span(),
                    &format!("`#[serde({name})]`"),
                    "it changes the JSON the state crosses to the browser in, which the generated code reads \
                     by the Rust names",
                ));
            }
            if meta.input.peek(syn::Token![=]) {
                let _: syn::Expr = meta.value()?.parse()?;
            } else if meta.input.peek(syn::token::Paren) {
                let _content;
                syn::parenthesized!(_content in meta.input);
            }
            Ok(())
        });
}

/// A field or variant name becomes an object key; `__proto__` as a key
/// sets the object's prototype instead (L7-F10).
fn check_key(name: &str, span: Span, errors: &mut Vec<syn::Error>) {
    if name == "__proto__" {
        errors.push(refuse(
            span,
            "a field or variant named `__proto__`",
            "in JavaScript that name sets an object's prototype; rename it",
        ));
    }
}

/// Refuses declared types the JavaScript cannot hold (L7-F12): an
/// `Option` whose `Some` would be `None` (`Option<()>`, `Option<Option<T>>`),
/// and a `&mut` anywhere but a parameter's own type.
fn check_declared(module: &syn::ItemMod, info: &Module, errors: &mut Vec<syn::Error>) {
    let Some((_, items)) = &module.content else { return };
    let mut check = |ty: &syn::Type, parameter: bool| {
        let read = info.read(ty);
        let inner = match (&read, parameter) {
            (Ty::Mut(inner), true) => (**inner).clone(),
            _ => read.clone(),
        };
        if inner.collapsing_option(&|ty| info.nullable(ty)) {
            errors.push(syn::Error::new(
                ty.span(),
                format!(
                    "the client subset does not translate a `{read}`: `Some(x)` is `x` in JavaScript, \
                     so an `Option` of `()` or of an `Option` would read `Some(None)` as `None`; use an enum"
                ),
            ));
        } else if !crate::expr::mut_allowed(&inner) || matches!(inner, Ty::Mut(_)) {
            errors.push(syn::Error::new(
                ty.span(),
                format!(
                    "the client subset does not translate a `{read}` here: a `&mut` is a parameter's \
                     type, not stored, returned, or nested"
                ),
            ));
        }
    };
    let signature = |sig: &syn::Signature, check: &mut dyn FnMut(&syn::Type, bool)| {
        for input in &sig.inputs {
            if let syn::FnArg::Typed(typed) = input {
                check(&typed.ty, true);
            }
        }
        if let syn::ReturnType::Type(_, ty) = &sig.output {
            check(ty, false);
        }
    };
    for item in items {
        match item {
            syn::Item::Struct(item) => item.fields.iter().for_each(|field| check(&field.ty, false)),
            syn::Item::Enum(item) => {
                for variant in &item.variants {
                    variant.fields.iter().for_each(|field| check(&field.ty, false));
                }
            }
            syn::Item::Const(item) => check(&item.ty, false),
            syn::Item::Fn(item) => signature(&item.sig, &mut check),
            syn::Item::Impl(item) => {
                for impl_item in &item.items {
                    if let syn::ImplItem::Fn(function) = impl_item {
                        signature(&function.sig, &mut check);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect(module: &syn::ItemMod, errors: &mut Vec<syn::Error>) -> Module {
    let mut out = Module { name: unraw(&module.ident), ..Module::default() };
    let Some((_, items)) = &module.content else { return out };
    for item in items {
        Attributes(errors).visit_item(item);
    }
    // Names first, so field types can refer to types declared later.
    for item in items {
        match item {
            syn::Item::Struct(item) => {
                out.structs.insert(
                    unraw(&item.ident),
                    StructDef { fields: Vec::new(), tuple: false, copy: false, default: false },
                );
            }
            syn::Item::Enum(item) => {
                out.enums.insert(
                    unraw(&item.ident),
                    EnumDef { variants: Vec::new(), copy: false, default: None },
                );
            }
            _ => {}
        }
    }
    let names: HashSet<String> = out.structs.keys().chain(out.enums.keys()).cloned().collect();
    let local = |name: &str| names.contains(name);
    for item in items {
        match item {
            syn::Item::Struct(item) => {
                if !item.generics.params.is_empty() {
                    errors.push(refuse(
                        item.generics.span(),
                        "a generic type",
                        "client data has one JSON shape",
                    ));
                }
                let derived = derives(&item.attrs);
                let tuple = matches!(item.fields, syn::Fields::Unnamed(_));
                let fields = item
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| {
                        let name = field.ident.as_ref().map_or_else(|| index.to_string(), unraw);
                        check_key(&name, field.span(), errors);
                        (name, read(&field.ty, &local))
                    })
                    .collect();
                out.structs.insert(
                    unraw(&item.ident),
                    StructDef {
                        fields,
                        tuple,
                        copy: derived.iter().any(|d| d == "Copy"),
                        default: derived.iter().any(|d| d == "Default"),
                    },
                );
                out.derived.insert(unraw(&item.ident), derived);
            }
            syn::Item::Enum(item) => {
                if !item.generics.params.is_empty() {
                    errors.push(refuse(
                        item.generics.span(),
                        "a generic type",
                        "client data has one JSON shape",
                    ));
                }
                let derived = derives(&item.attrs);
                let mut default = None;
                let variants = item
                    .variants
                    .iter()
                    .map(|variant| {
                        check_key(&unraw(&variant.ident), variant.ident.span(), errors);
                        if let syn::Fields::Named(fields) = &variant.fields {
                            for field in &fields.named {
                                if let Some(ident) = &field.ident {
                                    check_key(&unraw(ident), ident.span(), errors);
                                }
                            }
                        }
                        if has_attr_path(&variant.attrs, "default") {
                            default = Some(unraw(&variant.ident));
                        }
                        let shape = match &variant.fields {
                            syn::Fields::Unit => Shape::Unit,
                            syn::Fields::Unnamed(fields) => Shape::Tuple(
                                fields
                                    .unnamed
                                    .iter()
                                    .map(|field| read(&field.ty, &local))
                                    .collect(),
                            ),
                            syn::Fields::Named(fields) => Shape::Struct(
                                fields
                                    .named
                                    .iter()
                                    .map(|field| {
                                        (
                                            field.ident.as_ref().map(unraw).unwrap_or_default(),
                                            read(&field.ty, &local),
                                        )
                                    })
                                    .collect(),
                            ),
                        };
                        (unraw(&variant.ident), shape)
                    })
                    .collect();
                out.enums.insert(
                    unraw(&item.ident),
                    EnumDef { variants, copy: derived.iter().any(|d| d == "Copy"), default },
                );
                out.derived.insert(unraw(&item.ident), derived);
            }
            _ => {}
        }
    }
    for item in items {
        match item {
            syn::Item::Fn(item) => {
                out.fns.insert(unraw(&item.sig.ident), signature(&item.sig, &local));
            }
            syn::Item::Const(item) => {
                out.consts.insert(unraw(&item.ident), read(&item.ty, &local));
                if !matches!(*item.ty, syn::Type::Reference(_)) {
                    out.const_values.insert(unraw(&item.ident));
                }
            }
            syn::Item::Type(item) => {
                out.aliases.insert(unraw(&item.ident));
            }
            syn::Item::Use(item) => renamed(&item.tree, &mut out.aliases),
            syn::Item::Trait(item) => {
                let methods = item.items.iter().filter_map(|it| match it {
                    syn::TraitItem::Fn(method) => Some(unraw(&method.sig.ident)),
                    _ => None,
                });
                out.traits.insert(unraw(&item.ident), methods.collect());
            }
            syn::Item::Impl(item) => {
                let syn::Type::Path(self_ty) = &*item.self_ty else { continue };
                let type_name = crate::ty::last_segment(&self_ty.path);
                let second = item.items.iter().find_map(|it| match it {
                    syn::ImplItem::Fn(it) if it.sig.ident == "default" => Some(it.sig.ident.span()),
                    _ => None,
                });
                if let Some(span) = second.filter(|_| item.trait_.is_none())
                    && defaults(items, &type_name)
                {
                    errors.push(refuse(
                        span,
                        &format!("`{type_name}::default` beside the `Default` of `{type_name}`"),
                        "they are two functions, and Rust calls now one and now the other; give this one \
                         another name",
                    ));
                }
                if is_default(item) {
                    if let Some(def) = out.structs.get_mut(&type_name) {
                        def.default = true;
                    }
                } else if item.trait_.is_some() {
                    continue;
                }
                for impl_item in &item.items {
                    if let syn::ImplItem::Fn(function) = impl_item {
                        out.methods.insert(
                            (type_name.clone(), unraw(&function.sig.ident)),
                            signature(&function.sig, &local),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    out.harmless = crate::changes::harmless(&out, items);
    out.counts = crate::changes::counts(&out, items);
    out
}

fn signature(sig: &syn::Signature, local: &dyn Fn(&str) -> bool) -> FnSig {
    let receiver =
        sig.receiver().map(|receiver| match (&receiver.reference, &receiver.mutability) {
            (Some(_), Some(_)) => Receiver::Mut,
            (Some(_), None) => Receiver::Ref,
            (None, _) => match &*receiver.ty {
                syn::Type::Reference(reference) if reference.mutability.is_some() => Receiver::Mut,
                syn::Type::Reference(_) => Receiver::Ref,
                _ => Receiver::Value,
            },
        });
    let params = sig
        .inputs
        .iter()
        .filter_map(|input| match input {
            syn::FnArg::Typed(typed) => Some(read(&typed.ty, local)),
            syn::FnArg::Receiver(_) => None,
        })
        .collect();
    let ret = match &sig.output {
        syn::ReturnType::Default => Ty::Unit,
        syn::ReturnType::Type(_, ty) => read(ty, local),
    };
    FnSig { params, ret, receiver }
}

/// Writes resolved kinds in place of their placeholders: of the integers
/// that rewritten arithmetic names, and of the float literals.
struct Kinds<'a>(&'a [&'static str], &'a [FloatK]);

/// The suffix of a float literal whose type is not known yet: Rust is told
/// the type the browser computes with, so that it refuses another one.
pub const FLOAT_SUFFIX: &str = "rn_float_";

impl Kinds<'_> {
    /// The kind a placeholder identifier stands for.
    fn kind(&self, ident: &proc_macro2::Ident) -> Option<&'static str> {
        let index = ident.to_string().strip_prefix("__rn_int_")?.parse::<usize>().ok()?;
        self.0.get(index).copied()
    }

    /// The float literal `text` with the type that its placeholder became.
    fn number(&self, text: &str, span: Span) -> Option<syn::LitFloat> {
        let (digits, index) = text.split_once(FLOAT_SUFFIX)?;
        let kind = self.1.get(index.parse::<usize>().ok()?)?;
        Some(syn::LitFloat::new(&format!("{digits}{}", kind.name()), span))
    }

    fn tokens(&self, tokens: proc_macro2::TokenStream) -> proc_macro2::TokenStream {
        tokens
            .into_iter()
            .map(|token| match token {
                proc_macro2::TokenTree::Ident(ident) => match self.kind(&ident) {
                    Some(kind) => {
                        proc_macro2::TokenTree::Ident(proc_macro2::Ident::new(kind, ident.span()))
                    }
                    None => proc_macro2::TokenTree::Ident(ident),
                },
                proc_macro2::TokenTree::Group(group) => {
                    let mut inner =
                        proc_macro2::Group::new(group.delimiter(), self.tokens(group.stream()));
                    inner.set_span(group.span());
                    proc_macro2::TokenTree::Group(inner)
                }
                proc_macro2::TokenTree::Literal(literal) => {
                    let number = self.number(&literal.to_string(), literal.span());
                    proc_macro2::TokenTree::Literal(number.map_or(literal, |it| it.token()))
                }
                sign @ proc_macro2::TokenTree::Punct(_) => sign,
            })
            .collect()
    }
}

impl syn::visit_mut::VisitMut for Kinds<'_> {
    fn visit_type_mut(&mut self, ty: &mut syn::Type) {
        let kind = match &*ty {
            syn::Type::Path(path) if path.qself.is_none() => {
                path.path.get_ident().and_then(|ident| self.kind(ident))
            }
            _ => None,
        };
        if let Some(kind) = kind {
            let kind = syn::Ident::new(kind, ty.span());
            *ty = syn::parse_quote!(#kind);
            return;
        }
        syn::visit_mut::visit_type_mut(self, ty);
    }

    fn visit_lit_float_mut(&mut self, float: &mut syn::LitFloat) {
        if let Some(number) = self.number(&float.to_string(), float.span()) {
            *float = number;
        }
    }

    // An operand inside a macro's arguments (`format!("{}", n + 1)`) is a
    // placeholder in its tokens.
    fn visit_macro_mut(&mut self, mac: &mut syn::Macro) {
        mac.tokens = self.tokens(std::mem::take(&mut mac.tokens));
    }
}

/// Translates one function (or method of `self_ty`) into `w`.
fn function(
    module: &Module,
    function: &mut syn::ItemFn,
    js_name: &str,
    self_ty: Option<&str>,
    out: &mut Writer,
    shared: (&mut Vec<(String, String)>, &mut Vec<String>, &mut Vec<syn::Path>),
    errors: &mut Vec<syn::Error>,
) {
    let (css, tokens, server_fns) = shared;
    let mut cx = Cx::new(module, css, tokens, server_fns);
    cx.self_ty = self_ty.map(ToOwned::to_owned);
    if !function.sig.generics.params.is_empty() {
        cx.error(refuse(
            function.sig.generics.span(),
            "a generic function",
            "each call site's JavaScript is one function",
        ));
    }
    if function.sig.asyncness.is_some() {
        cx.error(refuse(
            function.sig.span(),
            "an `async fn`",
            "client logic requests asynchronous work through `fx`",
        ));
    }
    let mut params = Vec::new();
    // The `mut` parameters of a `Copy` type: each is a copy of its own, as
    // whoever calls the function by its name (`map(bump)`) may hand over a
    // place (L7-F12).
    let mut own = Vec::new();
    for input in &function.sig.inputs {
        match input {
            syn::FnArg::Receiver(written) => {
                let ty = Ty::Adt(self_ty.unwrap_or_default().to_owned());
                cx.names.insert("self".into());
                let receiver = signature(&function.sig, &|_| false).receiver;
                if receiver == Some(Receiver::Mut) {
                    // A cell: `*self = ..` writes the caller's place.
                    cx.alias_mut("self", "self.$v".into(), ty);
                } else {
                    if written.mutability.is_some() && module.copies(&ty) {
                        own.push("self".to_owned());
                    }
                    cx.alias("self", "self".into(), ty);
                }
                params.push("self".to_owned());
            }
            syn::FnArg::Typed(typed) => {
                let ty = module.read(&typed.ty);
                match (&*typed.pat, ty) {
                    (syn::Pat::Ident(pat), Ty::Mut(inner)) => {
                        params.push(cx.bind_cell(&unraw(&pat.ident), *inner));
                    }
                    (syn::Pat::Ident(pat), ty) => {
                        let copied = pat.mutability.is_some() && module.copies(&ty);
                        let param = cx.bind(&unraw(&pat.ident), ty);
                        if copied {
                            own.push(param.clone());
                        }
                        params.push(param);
                    }
                    (syn::Pat::Wild(_), _) => params.push(cx.temp()),
                    (other, _) => {
                        cx.error(refuse(
                            other.span(),
                            "a pattern parameter",
                            "name the parameter and destructure it in the body",
                        ));
                        params.push(cx.temp());
                    }
                }
            }
        }
    }
    cx.ret = match &function.sig.output {
        syn::ReturnType::Default => Ty::Unit,
        syn::ReturnType::Type(_, ty) => module.read(ty),
    };
    cx.w.open(
        &format!("function {js_name}({}) {{", params.join(", ")),
        Some(function.sig.ident.span()),
    );
    for param in own {
        cx.w.line(&format!("{param} = {};", module.own(&param)), None);
    }
    let ret = cx.ret.clone();
    cx.body(&mut function.block, &ret);
    cx.w.close("}");
    let kinds: Vec<&'static str> = cx.kinds.iter().map(|kind| cx.resolve(*kind).name()).collect();
    let floats = cx.float_kinds();
    syn::visit_mut::VisitMut::visit_block_mut(&mut Kinds(&kinds, &floats), &mut function.block);
    let (written, mut refusals) = cx.finish();
    out.append(written);
    errors.append(&mut refusals);
}

/// What a value of the module's type `state` looks like as data, as a hash:
/// the fields and variants of it and of each module type it holds. The
/// runtime reads a state it kept back only into a module of the same shape
/// (`L7-F16`).
fn shape(items: &[syn::Item], state: &str) -> String {
    use quote::ToTokens;

    let fields = |fields: &syn::Fields| -> String {
        fields
            .iter()
            .map(|field| {
                let name = field.ident.as_ref().map(unraw).unwrap_or_default();
                format!("{name}:{};", field.ty.to_token_stream())
            })
            .collect::<Vec<_>>()
            .concat()
    };
    let types: HashMap<String, String> = items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(item) => Some((unraw(&item.ident), fields(&item.fields))),
            syn::Item::Enum(item) => {
                let variants = item.variants.iter();
                let variants = variants.map(|it| format!("{}({})", it.ident, fields(&it.fields)));
                Some((unraw(&item.ident), variants.collect()))
            }
            _ => None,
        })
        .collect();
    let mut seen = vec![state.to_owned()];
    let mut text = String::new();
    let mut next = 0;
    while let Some(name) = seen.get(next).cloned() {
        next += 1;
        let Some(definition) = types.get(&name) else { continue };
        text.extend([name.as_str(), "=", definition.as_str(), "\n"]);
        for word in definition.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if types.contains_key(word) && !seen.iter().any(|known| known == word) {
                seen.push(word.to_owned());
            }
        }
    }
    rustnative_style::web::class_name("", &text)
}

/// Where the module's constants are in `items`, each after those that its
/// value needs: Rust takes them in any order, and JavaScript has none before
/// the line that makes it (web review 15). What the functions it calls need
/// counts too.
fn constants_in_order(items: &[syn::Item]) -> Vec<usize> {
    use quote::ToTokens;

    // By name: a constant with its place, a function or a method without.
    let mut known: HashMap<String, Vec<(Option<usize>, proc_macro2::TokenStream)>> = HashMap::new();
    let mut know = |name: &syn::Ident, place, tokens| {
        known.entry(unraw(name)).or_default().push((place, tokens));
    };
    for (index, item) in items.iter().enumerate() {
        match item {
            syn::Item::Const(item) => {
                know(&item.ident, Some(index), item.expr.to_token_stream());
            }
            syn::Item::Fn(item) => know(&item.sig.ident, None, item.block.to_token_stream()),
            syn::Item::Impl(item) => {
                for item in &item.items {
                    if let syn::ImplItem::Fn(method) = item {
                        know(&method.sig.ident, None, method.block.to_token_stream());
                    }
                }
            }
            _ => {}
        }
    }
    fn visit(
        name: &str,
        known: &mut HashMap<String, Vec<(Option<usize>, proc_macro2::TokenStream)>>,
        order: &mut Vec<usize>,
    ) {
        // Each once: taken out as it is come to.
        for (place, tokens) in known.remove(name).unwrap_or_default() {
            let mut needs = Vec::new();
            names_in(tokens, &mut needs);
            for name in needs {
                visit(&name, known, order);
            }
            order.extend(place);
        }
    }
    let mut order = Vec::new();
    for item in items {
        if let syn::Item::Const(item) = item {
            visit(&unraw(&item.ident), &mut known, &mut order);
        }
    }
    order
}

/// The state type, the one whose inherent methods are `view` and `update`,
/// and the message type `M` of its `update`'s `&mut Effects<M>` (web
/// review 14).
fn state_type(items: &[syn::Item], span: Span) -> Result<(String, syn::Type), syn::Error> {
    // Each type's inherent methods, in the order they are written.
    let mut types: Vec<(String, Vec<&syn::Signature>)> = Vec::new();
    for item in items {
        let syn::Item::Impl(item) = item else { continue };
        let (None, syn::Type::Path(ty)) = (&item.trait_, &*item.self_ty) else { continue };
        let name = crate::ty::last_segment(&ty.path);
        let methods = item.items.iter().filter_map(|item| match item {
            syn::ImplItem::Fn(function) => Some(&function.sig),
            _ => None,
        });
        match types.iter_mut().find(|(known, _)| *known == name) {
            Some((_, known)) => known.extend(methods),
            None => types.push((name, methods.collect())),
        }
    }
    let method = |methods: &[&syn::Signature], name: &str| -> Option<usize> {
        methods.iter().position(|sig| sig.ident == name)
    };
    types.retain(|(_, methods)| method(methods, "view").is_some());
    let Some((first, _)) = types.first() else {
        return Err(syn::Error::new(
            span,
            "a client module needs a state type with `fn view(&self) -> Node` and \
             `fn update(&mut self, event: Event, fx: &mut Effects<M>)` in an inherent impl",
        ));
    };
    let first = first.clone();
    types.retain(|(_, methods)| method(methods, "update").is_some());
    let [(state, methods)] = types.as_slice() else {
        let names: Vec<String> = types.iter().map(|(name, _)| format!("`{name}`")).collect();
        let text = if names.is_empty() {
            format!("`{first}` needs `fn update(&mut self, event: Event, fx: &mut Effects<M>)`")
        } else {
            format!(
                "{} each have a `view` and an `update`, and a client module has one state type: \
                 give the methods of the others another name",
                names.join(" and ")
            )
        };
        return Err(syn::Error::new(span, text));
    };
    let update = method(methods, "update").map(|index| methods[index]);
    let message = update.and_then(|update| {
        let syn::FnArg::Typed(fx) = update.inputs.iter().nth(2)? else { return None };
        let syn::Type::Reference(fx) = &*fx.ty else { return None };
        let syn::Type::Path(effects) = &*fx.elem else { return None };
        let syn::PathArguments::AngleBracketed(args) = &effects.path.segments.last()?.arguments
        else {
            return None;
        };
        match args.args.first()? {
            syn::GenericArgument::Type(message) => Some(message.clone()),
            _ => None,
        }
    });
    let message = message.ok_or_else(|| {
        let text = format!("`{state}::update` takes `fx: &mut Effects<M>` as its third parameter");
        syn::Error::new(span, text)
    })?;
    Ok((state.clone(), message))
}

pub fn translate_module(module: &mut syn::ItemMod) -> Result<Translation, Vec<syn::Error>> {
    let mut errors = Vec::new();
    let mut info = collect(module, &mut errors);
    check_declared(module, &info, &mut errors);
    let span = module.ident.span();
    let items = module.content.as_ref().map(|(_, items)| items.as_slice()).unwrap_or_default();
    let (state, message_type) = state_type(items, span).map_err(|error| vec![error])?;
    info.message = info.read(&message_type);
    let has_message = info.methods.contains_key(&(state.clone(), "message".to_owned()));
    let has_init = info.methods.contains_key(&(state.clone(), "init".to_owned()));

    let mut out = Writer::new();
    let mut css = Vec::new();
    let mut tokens = Vec::new();
    let mut server_fns = Vec::new();
    out.line(
        &format!("// Generated by #[rustnative_web::client] from `{}`. Do not edit.", info.name),
        None,
    );
    out.open("export default function (rn, fns) {", None);
    out.line("\"use strict\";", None);
    if info.counts {
        // A function that counts says how it is copied, with its count.
        out.line(
            "const $own = ($v) => typeof $v === \"function\" ? ($v.$copy ? $v.$copy() : $v) : Array.isArray($v) ? $v.map($own) : $v !== null && typeof $v === \"object\" && Object.getPrototypeOf($v) === Object.prototype ? Object.fromEntries(Object.entries($v).map(([$k, $item]) => [$k, $own($item)])) : $v;",
            None,
        );
    }
    // Defaults for the module's `Default` structs.
    let mut names: Vec<&String> = info.structs.keys().collect();
    names.sort();
    for name in names {
        let def = &info.structs[name];
        if !def.default {
            continue;
        }
        let manual = info.methods.contains_key(&(name.clone(), "default".to_owned()));
        if manual {
            continue;
        }
        let fields: Result<Vec<String>, syn::Error> = def
            .fields
            .iter()
            .map(|(field, ty)| {
                info.default_js(ty, span).map(|value| format!("{}: {value}", string(field)))
            })
            .collect();
        match fields {
            Ok(fields) if def.tuple && def.fields.len() == 1 => {
                let value =
                    fields[0].split_once(": ").map_or("null", |(_, value)| value).to_owned();
                out.line(&format!("function {name}$default() {{ return {value}; }}"), None);
            }
            Ok(fields) if def.tuple => {
                let values: Vec<&str> = fields
                    .iter()
                    .map(|field| field.split_once(": ").map_or("null", |(_, v)| v))
                    .collect();
                out.line(
                    &format!("function {name}$default() {{ return [{}]; }}", values.join(", ")),
                    None,
                );
            }
            Ok(fields) => out.line(
                &format!("function {name}$default() {{ return {{ {} }}; }}", fields.join(", ")),
                None,
            ),
            Err(error) => errors.push(error),
        }
    }
    let Some((_, items)) = &mut module.content else {
        return Err(vec![syn::Error::new(span, "`#[client]` needs an inline module")]);
    };
    let mut numbers = Numbers::new();
    for index in constants_in_order(items) {
        let Some(syn::Item::Const(item)) = items.get(index) else { continue };
        let mut cx = Cx::new(&info, &mut css, &mut tokens, &mut server_fns);
        let ty = info.read(&item.ty);
        // The Rust stays as written: a constant is evaluated when
        // it compiles, where an overflow is already an error, and a
        // checked `rt::` call is not `const`.
        let mut expr = item.expr.clone();
        match cx.expr(&mut expr, Some(&ty)) {
            // What rustc would refuse in a function it accepts here,
            // as the constant stays as it is written.
            Ok(_) if cx.float_kinds().iter().any(|it| matches!(it, FloatK::Var(_))) => {
                cx.error(refuse(
                    item.expr.span(),
                    "a float in a constant whose type the subset cannot see",
                    "write its type, as in `0.5_f32`",
                ));
            }
            Ok(value) if !value.has_statements() => {
                let line = format!("const {} = {};", ident(&unraw(&item.ident)), value.js);
                cx.w.line(&line, Some(item.ident.span()));
            }
            Ok(_) => {
                cx.error(refuse(item.expr.span(), "this constant", "a constant is one expression"));
            }
            Err(()) => {}
        }
        let (written, mut refusals) = cx.finish();
        if refusals.is_empty() && written.any(constant::is_wide) {
            let why = match constant::check(&item.expr, &numbers) {
                Err(Not::Counted) => {
                    "it, or a step to it, is beyond ±(2^53 − 1), and the browser computes it as the \
                     page loads"
                }
                Err(_) => {
                    "the browser computes it as the page loads, which must not go beyond \
                     ±(2^53 − 1), and the translator cannot say that it does not; write the number"
                }
                Ok(()) => "",
            };
            if !why.is_empty() {
                errors.push(refuse(item.expr.span(), "this constant", why));
            }
        }
        let number = constant::number(&item.expr, &numbers).ok();
        if number.is_some() || !matches!(ty, Ty::Int(_)) {
            numbers.insert(unraw(&item.ident), number);
        }
        out.append(written);
        errors.append(&mut refusals);
    }
    for item in items.iter_mut() {
        match item {
            syn::Item::Fn(item) => {
                let name = ident(&unraw(&item.sig.ident));
                function(
                    &info,
                    item,
                    &name,
                    None,
                    &mut out,
                    (&mut css, &mut tokens, &mut server_fns),
                    &mut errors,
                );
            }
            syn::Item::Impl(item) => {
                if let Some((_, path, _)) = item.trait_.as_ref().filter(|_| !is_default(item)) {
                    // Rust's operators and methods would call it and the
                    // browser's do not (L7-F12): `==` stays structural. The
                    // rule names what may stay, as `use` can give any trait
                    // any name: the module's own traits, whose methods are
                    // refused where they are called, and the server's.
                    let name = crate::ty::last_segment(path);
                    let own = info.traits.contains_key(&name) && crate::ty::is_own(path, 0);
                    if !own && !FOR_THE_SERVER.contains(&name.as_str()) {
                        let plain = |tokens| {
                            let text = crate::compare::source(tokens);
                            text.replace(" < ", "<").replace(" >", ">")
                        };
                        let written = plain(quote::quote!(#path));
                        let ty = &item.self_ty;
                        let of = plain(quote::quote!(#ty));
                        errors.push(refuse(
                            item.span(),
                            &format!("`impl {written} for {of}`"),
                            "the browser cannot know what it does, and would go on without it where Rust calls \
                             it; move it out of the module if only the server uses it, and else derive the \
                             trait or write methods of the type itself, under names of their own",
                        ));
                    }
                    continue;
                }
                let syn::Type::Path(self_ty) = &*item.self_ty else { continue };
                let type_name = crate::ty::last_segment(&self_ty.path);
                if info.aliases.contains(&type_name) {
                    // Its methods would not be found: a `clone` of the
                    // type's own would be the derived one.
                    errors.push(refuse(
                        self_ty.span(),
                        &format!("`impl {type_name}`"),
                        "it is another name of a type; write the `impl` for the name the type is declared by",
                    ));
                }
                for impl_item in &mut item.items {
                    let syn::ImplItem::Fn(method) = impl_item else { continue };
                    let mut function_item = syn::ItemFn {
                        attrs: Vec::new(),
                        vis: syn::Visibility::Inherited,
                        sig: method.sig.clone(),
                        block: Box::new(method.block.clone()),
                    };
                    let name = format!("{type_name}${}", unraw(&method.sig.ident));
                    function(
                        &info,
                        &mut function_item,
                        &name,
                        Some(&type_name),
                        &mut out,
                        (&mut css, &mut tokens, &mut server_fns),
                        &mut errors,
                    );
                    method.block = *function_item.block;
                }
            }
            // `macro_rules!` alone makes nothing.
            syn::Item::Macro(item) if item.ident.is_none() => {
                errors.push(refuse(
                    item.span(),
                    &format!("`{}!` among the items of the module", crate::ty::written(&item.mac.path)),
                    "the browser cannot know what it makes, which may be an `impl` or a function; write out \
                     what it makes, or move it out of the module if only the server uses it",
                ));
            }
            _ => {}
        }
    }
    // The runtime calls `update`, `message` and `init` with the state and
    // `fx` as values; a `&mut` parameter takes a cell, and the state may
    // be replaced (`*self = ..`), so each is called through a wrapper that
    // returns the state after the call.
    for method in ["update", "message", "init"] {
        let Some(sig) = info.methods.get(&(state.clone(), method.to_owned())) else { continue };
        let params: Vec<String> = (0..sig.params.len()).map(|index| format!("$a{index}")).collect();
        let arguments: Vec<String> =
            sig.params
                .iter()
                .zip(&params)
                .map(|(ty, name)| {
                    if matches!(ty, Ty::Mut(_)) {
                        format!("{{ $v: {name} }}")
                    } else {
                        name.clone()
                    }
                })
                .collect();
        let mutable = sig.receiver == Some(Receiver::Mut);
        let receiver = if mutable { "$c" } else { "$s" };
        out.line(
            &format!(
                "function $export${method}($s{}) {{ {}{state}${method}({receiver}{}); return {}; }}",
                params.iter().map(|name| ", ".to_owned() + name).collect::<String>(),
                if mutable { "const $c = { $v: $s }; " } else { "" },
                arguments.iter().map(|name| ", ".to_owned() + name).collect::<String>(),
                if mutable { "$c.$v" } else { "$s" },
            ),
            None,
        );
    }
    let optional = |method: &str| {
        if info.methods.contains_key(&(state.clone(), method.to_owned())) {
            format!("$export${method}")
        } else {
            "null".to_owned()
        }
    };
    out.line(
        &format!(
            "return {{ name: {}, shape: {}, update: {}, message: {}, init: {}, view: {state}$view }};",
            string(&info.name),
            string(&shape(items, &state)),
            optional("update"),
            optional("message"),
            optional("init")
        ),
        None,
    );
    out.close("}");
    if !errors.is_empty() {
        return Err(errors);
    }
    let (js, lines) = out.finish();
    let mut seen = HashSet::new();
    css.retain(|(class, _)| seen.insert(class.clone()));
    tokens.sort();
    tokens.dedup();
    let mut unique_fns: Vec<syn::Path> = Vec::new();
    for path in server_fns {
        let name = crate::ty::written(&path);
        if !unique_fns.iter().any(|existing| crate::ty::written(existing) == name) {
            unique_fns.push(path);
        }
    }
    Ok(Translation {
        js,
        lines,
        css,
        tokens,
        server_fns: unique_fns,
        // `r#` where the name needs it.
        state: if syn::parse_str::<syn::Ident>(&state).is_ok() {
            syn::Ident::new(&state, span)
        } else {
            syn::Ident::new_raw(&state, span)
        },
        message: message_type,
        has_message,
        has_init,
    })
}
