//! Patterns: a test on a value and the bindings it makes.
//!
//! Data crosses to the browser as serde's JSON, so a pattern tests that
//! shape: `None` is `null`, `Some(x)` is `x`, a unit variant is its name as
//! a string, and a variant with data is an object with one key — its name.
//! Framework events are objects tagged by `type`.

use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};

use crate::emit::{ident, string, unraw};
use crate::expr::R;
use crate::items::{Cx, Module, Shape};
use crate::ty::{IntK, Ty, is_own, last_segment};

type Bindings = Vec<(String, String, Ty)>;

fn and(tests: Vec<String>) -> Option<String> {
    let tests: Vec<String> = tests.into_iter().filter(|test| test != "true").collect();
    if tests.is_empty() { None } else { Some(tests.join(" && ")) }
}

/// Has rustc refuse each name `pat` binds that is a constant after all: one
/// that a `use` brought in, which the translator cannot see. `limit` would
/// then be compared in Rust and bound in the browser; `limit @ _` is a
/// binding in both, or an error.
pub fn bind_only(module: &Module, pat: &mut syn::Pat) {
    struct Names<'a>(&'a Module);
    impl VisitMut for Names<'_> {
        fn visit_field_pat_mut(&mut self, field: &mut syn::FieldPat) {
            visit_mut::visit_field_pat_mut(self, field);
            // `{ x }` is `{ x: x }`, and only that takes the `@ _`.
            if let syn::Pat::Ident(syn::PatIdent { subpat: Some(_), .. }) = &*field.pat {
                field.colon_token.get_or_insert_with(<syn::Token![:]>::default);
            }
        }

        fn visit_pat_ident_mut(&mut self, name: &mut syn::PatIdent) {
            let text = unraw(&name.ident);
            let known = text.starts_with(char::is_uppercase) || self.0.consts.contains_key(&text);
            if name.subpat.is_none() && !known {
                name.subpat = Some((<syn::Token![@]>::default(), Box::new(syn::parse_quote!(_))));
            }
            visit_mut::visit_pat_ident_mut(self, name);
        }
    }
    Names(module).visit_pat_mut(pat);
}

/// Each pattern of `elems` with the position of the element it matches in a
/// value of `arity` elements: after a `..`, from the end. `None` where that
/// asks for an arity that is not known.
fn places(
    elems: &Punctuated<syn::Pat, syn::Token![,]>,
    arity: Option<usize>,
) -> Option<Vec<(usize, &syn::Pat)>> {
    let rest = elems.iter().position(|it| matches!(it, syn::Pat::Rest(_)));
    let rest = rest.unwrap_or(elems.len());
    let named = elems.iter().enumerate().filter(|(index, _)| *index != rest);
    let place = |(index, pat)| {
        // From the end, as far as `pat` is from the end of the patterns.
        let after = || arity?.checked_sub(elems.len() - index);
        Some((if index < rest { index } else { after()? }, pat))
    };
    named.map(place).collect()
}

/// A cell (`{ $v }`) over `place`.
pub fn cell_over(place: &str) -> String {
    format!("{{ get $v() {{ return {place}; }}, set $v($n) {{ {place} = $n; }} }}")
}

impl Cx<'_> {
    /// Tests `value` (a JavaScript expression of type `ty`) against `pat`.
    pub(crate) fn pattern(
        &mut self,
        pat: &syn::Pat,
        value: &str,
        ty: &Ty,
    ) -> R<(Option<String>, Bindings)> {
        let span = pat.span();
        if let Ty::Mut(inner) = ty
            && let Some(through) = self.through_cell(pat, value, inner)
        {
            return through;
        }
        match pat {
            syn::Pat::Wild(_) | syn::Pat::Rest(_) => Ok((None, Vec::new())),
            syn::Pat::Paren(inner) => self.pattern(&inner.pat, value, ty),
            syn::Pat::Reference(reference) => self.pattern(&reference.pat, value, ty),
            syn::Pat::Type(typed) => {
                let declared = self.module.read(&typed.ty);
                let ty = self.unify(&declared, ty);
                self.pattern(&typed.pat, value, &ty)
            }
            syn::Pat::Ident(binding) => {
                let name = unraw(&binding.ident);
                if binding.subpat.is_none()
                    && let Some(test) = self.named(&name, value, ty, span)?
                {
                    return Ok((test, Vec::new()));
                }
                // `ref mut x` is a cell over the matched place (L7-F12).
                let mut bindings = if binding.by_ref.is_some() && binding.mutability.is_some() {
                    vec![(name, cell_over(value), Ty::Mut(Box::new(ty.clone())))]
                } else {
                    vec![(name, value.to_owned(), ty.clone())]
                };
                let mut test = None;
                if let Some((_, sub)) = &binding.subpat {
                    let (inner, more) = self.pattern(sub, value, ty)?;
                    test = inner;
                    bindings.extend(more);
                }
                Ok((test, bindings))
            }
            syn::Pat::Lit(literal) => {
                let mut expr = syn::Expr::Lit(literal.clone());
                let literal = self.expr(&mut expr, Some(ty))?;
                self.unlearned_float(ty, &literal.ty, span)?;
                if let (Ty::Int(a), Ty::Int(b)) = (ty, &literal.ty) {
                    self.unify_int(*a, *b);
                }
                Ok((Some(format!("{value} === {}", literal.js)), Vec::new()))
            }
            syn::Pat::Range(range) => {
                let mut tests = Vec::new();
                if let Some(start) = &range.start {
                    let mut start = (**start).clone();
                    let start = self.expr(&mut start, Some(ty))?;
                    self.unlearned_float(ty, &start.ty, span)?;
                    tests.push(if ty.is_numeric() {
                        format!("{value} >= {}", start.js)
                    } else {
                        format!("rn.cmp({value}, {}) >= 0", start.js)
                    });
                }
                if let Some(end) = &range.end {
                    let mut end = (**end).clone();
                    let end = self.expr(&mut end, Some(ty))?;
                    self.unlearned_float(ty, &end.ty, span)?;
                    let closed = matches!(range.limits, syn::RangeLimits::Closed(_));
                    let op = if closed { "<=" } else { "<" };
                    tests.push(if ty.is_numeric() {
                        format!("{value} {op} {}", end.js)
                    } else {
                        format!("rn.cmp({value}, {}) {op} 0", end.js)
                    });
                }
                Ok((and(tests), Vec::new()))
            }
            syn::Pat::Or(or) => {
                // `None` once one of them matches everything.
                let mut tests = Some(Vec::new());
                let mut bindings: Option<Bindings> = None;
                for case in &or.cases {
                    let (test, case_bindings) = self.pattern(case, value, ty)?;
                    tests = tests.zip(test).map(|(mut tests, test)| {
                        tests.push(format!("({test})"));
                        tests
                    });
                    if !case_bindings.is_empty() {
                        if bindings.is_some() {
                            return self.fail(
                                span,
                                "bindings in several alternatives",
                                "bind in one pattern per arm",
                            );
                        }
                        bindings = Some(case_bindings);
                    }
                }
                // In parentheses of their own: `&&` with the test beside
                // them would take the first alternative alone.
                let test = tests.map(|tests| format!("({})", tests.join(" || ")));
                Ok((test, bindings.unwrap_or_default()))
            }
            syn::Pat::Tuple(tuple) => {
                let outside = matches!(ty, Ty::Opaque(_));
                let unknown = if outside { ty.clone() } else { Ty::Opaque("_".into()) };
                let items = if let Ty::Tuple(items) = ty { Some(items.clone()) } else { None };
                let elems = places(&tuple.elems, items.as_ref().map(Vec::len));
                let Some(elems) = elems else { return self.uncounted(span) };
                let items = items.unwrap_or_default();
                let of = |index: usize| items.get(index).unwrap_or(&unknown).clone();
                let parts =
                    elems.into_iter().map(|(at, pat)| (pat, format!("{value}[{at}]"), of(at)));
                self.parts(None, parts.collect())
            }
            syn::Pat::TupleStruct(tuple) => self.tuple_struct(tuple, value, ty),
            syn::Pat::Path(path) => self.unit_path(&path.path, value, ty, span),
            syn::Pat::Struct(pattern) => self.struct_pattern(pattern, value, ty),
            syn::Pat::Slice(_) => {
                self.fail(span, "a slice pattern", "match on the length and index")
            }
            _ => self.fail(span, "this pattern", "the subset does not translate it"),
        }
    }

    /// The patterns `parts` of a value, each with the place and the type of
    /// what it matches, after the test of the whole.
    fn parts(
        &mut self,
        test: Option<String>,
        parts: Vec<(&syn::Pat, String, Ty)>,
    ) -> R<(Option<String>, Bindings)> {
        let mut tests: Vec<String> = test.into_iter().collect();
        let mut bindings = Vec::new();
        for (pat, place, ty) in parts {
            let (test, more) = self.pattern(pat, &place, &ty)?;
            tests.extend(test);
            bindings.extend(more);
        }
        Ok((and(tests), bindings))
    }

    fn uncounted<T>(&mut self, span: Span) -> R<T> {
        self.fail(
            span,
            "`..` before an element of this value",
            "the subset cannot see how many elements it has; name its type, or write `_` for each",
        )
    }

    /// `pat` matched against the cell `value` over an `inner` (an
    /// `iter_mut` item, the `Some` of `get_mut`), where it looks into the
    /// value: what it binds are cells over the parts, as Rust binds them by
    /// `&mut` (L7-F12). `None` where it takes the cell as it is.
    fn through_cell(
        &mut self,
        pat: &syn::Pat,
        value: &str,
        inner: &Ty,
    ) -> Option<R<(Option<String>, Bindings)>> {
        let place = format!("{value}.$v");
        match pat {
            syn::Pat::Wild(_)
            | syn::Pat::Rest(_)
            | syn::Pat::Paren(_)
            | syn::Pat::Type(_)
            | syn::Pat::Or(_) => None,
            // `&mut x` reads the value.
            syn::Pat::Reference(reference) => Some(self.pattern(&reference.pat, &place, inner)),
            _ => match self.pattern(pat, &place, inner) {
                // The name of the whole: the cell.
                Ok((_, bindings))
                    if matches!(pat, syn::Pat::Ident(_))
                        && bindings.iter().any(|(_, bound, _)| *bound == place) =>
                {
                    None
                }
                Ok((test, bindings)) => {
                    let cells = bindings.into_iter().map(|(name, part, ty)| match ty {
                        Ty::Mut(_) => (name, part, ty),
                        ty => (name, cell_over(&part), Ty::Mut(Box::new(ty))),
                    });
                    Some(Ok((test, cells.collect())))
                }
                Err(()) => Some(Err(())),
            },
        }
    }

    /// What the single name `name` tests where Rust compares with it
    /// instead of binding it: a unit variant brought in by `use`, a unit
    /// struct, a constant. `None`: it is a binding.
    fn named(&mut self, name: &str, value: &str, ty: &Ty, span: Span) -> R<Option<Option<String>>> {
        if let Ty::Adt(adt) = ty
            && let Some(def) = self.module.enums.get(adt)
        {
            let mut units = def.variants.iter().filter(|(_, it)| matches!(it, Shape::Unit));
            if units.any(|(variant, _)| variant == name) {
                return Ok(Some(Some(format!("{value} === {}", string(name)))));
            }
        }
        if name == "None" {
            return Ok(Some(Some(format!("{value} === null"))));
        }
        if let Some(constant) = self.module.consts.get(name).cloned() {
            return self.same(value, ty, &ident(name), &constant, span).map(|it| Some(Some(it)));
        }
        if self.module.structs.get(name).is_some_and(|def| def.fields.is_empty()) {
            return Ok(Some(None));
        }
        if name.starts_with(char::is_uppercase) {
            return self.fail(
                span,
                &format!("the pattern `{name}`"),
                "a name with a capital is a constant or a variant, and the client module declares no \
                 constant of that name; name a variant with its enum (`Kind::Name`), and declare a \
                 constant in the module",
            );
        }
        Ok(None)
    }

    /// The test that `value` equals `js`, a constant or a variant without
    /// data of the type `constant`.
    fn same(&mut self, value: &str, ty: &Ty, js: &str, constant: &Ty, span: Span) -> R<String> {
        let ty = self.unify(constant, ty);
        // A variant: its name, or `null`.
        if ty.is_primitive() || js.starts_with('"') || js == "null" {
            return Ok(format!("{value} === {js}"));
        }
        if let Some(outside) = self.module.outsider(&ty) {
            return self.fail(
                span,
                &format!("a pattern that compares with a constant of `{outside}`"),
                "the browser cannot know what is equal for a type it has not seen; write the pattern out",
            );
        }
        Ok(format!("rn.eq({value}, {js})"))
    }

    fn unit_path(
        &mut self,
        path: &syn::Path,
        value: &str,
        ty: &Ty,
        span: Span,
    ) -> R<(Option<String>, Bindings)> {
        let name = last_segment(path);
        let owner = path.segments.iter().nth_back(1).map(|owner| unraw(&owner.ident));
        let Some(owner) = owner else {
            return self.fail(span, "this path pattern", "name the variant with its enum");
        };
        if name == "None" && owner == "Option" {
            return Ok((Some(format!("{value} === null")), Vec::new()));
        }
        if owner == "AccessibleAction" && matches!(name.as_str(), "SetValue" | "SetRangeValue") {
            return self.fail(span, &format!("`{owner}::{name}`"), "a page never sends it");
        }
        // The value the same path has in an expression: a variant's name, a
        // number's limit.
        let mut path = syn::ExprPath { attrs: Vec::new(), qself: None, path: path.clone() };
        let named = self.path_value(&mut path, Some(ty))?;
        let test = self.same(value, ty, &named.js, &named.ty, span)?;
        Ok((Some(test), Vec::new()))
    }

    fn tuple_struct(
        &mut self,
        tuple: &syn::PatTupleStruct,
        value: &str,
        ty: &Ty,
    ) -> R<(Option<String>, Bindings)> {
        let span = tuple.span();
        let name = last_segment(&tuple.path);
        let owner = if tuple.path.segments.len() >= 2 {
            unraw(&tuple.path.segments[tuple.path.segments.len() - 2].ident)
        } else {
            String::new()
        };
        let owner = if owner == "Self" { self.self_ty.clone().unwrap_or_default() } else { owner };
        let single = |cx: &mut Self, inner: String, ty: Ty, test: String| {
            let Some(elems) = places(&tuple.elems, Some(1)) else { return cx.uncounted(span) };
            let parts = elems.into_iter().map(|(_, pat)| (pat, inner.clone(), ty.clone()));
            cx.parts(Some(test), parts.collect())
        };
        // The module's own before the framework's of the same name.
        let own = is_own(&tuple.path, 1);
        if let Some(def) = self.module.enums.get(&owner).filter(|_| own).cloned() {
            let Some((_, Shape::Tuple(fields))) =
                def.variants.iter().find(|(variant, _)| *variant == name)
            else {
                return self.fail(span, &format!("`{owner}::{name}(..)`"), "no such tuple variant");
            };
            let test = format!("rn.tag({value}) === {}", string(&name));
            if fields.len() == 1 {
                return single(self, format!("{value}.{name}"), fields[0].clone(), test);
            }
            let elems = places(&tuple.elems, Some(fields.len()));
            let Some(elems) = elems else { return self.uncounted(span) };
            let fields = elems.into_iter().filter_map(|(at, pat)| {
                Some((pat, format!("{value}.{name}[{at}]"), fields.get(at)?.clone()))
            });
            return self.parts(Some(test), fields.collect());
        }
        match (owner.as_str(), name.as_str()) {
            ("", "Some") | ("Option", "Some") => {
                let inner = match ty {
                    Ty::Opt(inner) => (**inner).clone(),
                    // From outside the module, as the whole is.
                    Ty::Opaque(_) => ty.clone(),
                    _ => Ty::Opaque("_".into()),
                };
                single(self, value.to_owned(), inner, format!("{value} !== null"))
            }
            ("", "Ok") | ("Result", "Ok") | ("", "Err") | ("Result", "Err") => {
                let inner = match ty {
                    Ty::Res(ok, _) if name == "Ok" => (**ok).clone(),
                    Ty::Res(_, err) => (**err).clone(),
                    Ty::Opaque(_) => ty.clone(),
                    _ => Ty::Opaque("_".into()),
                };
                single(self, format!("{value}.{name}"), inner, format!("\"{name}\" in {value}"))
            }
            ("Event", "Lifecycle") => single(
                self,
                format!("{value}.value"),
                Ty::Lifecycle,
                format!("{value}.type === \"Lifecycle\""),
            ),
            ("KeyCode", "Character") => single(
                self,
                format!("{value}.Character"),
                Ty::Char,
                format!("rn.tag({value}) === \"Character\""),
            ),
            ("KeyCode", "Function") => single(
                self,
                format!("{value}.Function"),
                Ty::Int(IntK::U8),
                format!("rn.tag({value}) === \"Function\""),
            ),
            ("CapabilityError", "Status") => single(
                self,
                format!("{value}.Status"),
                Ty::Int(IntK::U16),
                format!("rn.tag({value}) === \"Status\""),
            ),
            ("SocketEvent", "Message" | "Failed") | ("CapabilityError", "Failed") => single(
                self,
                format!("{value}.{name}"),
                Ty::Str,
                format!("rn.tag({value}) === {}", string(&name)),
            ),
            ("SizeMode", "Fixed") => single(
                self,
                format!("{value}.Fixed"),
                Ty::Int(IntK::I32),
                format!("rn.tag({value}) === \"Fixed\""),
            ),
            _ => {
                let own = is_own(&tuple.path, 0);
                if let Some(def) = self.module.structs.get(&name).filter(|_| own).cloned() {
                    if def.fields.len() == 1 {
                        let field = def.fields[0].1.clone();
                        return single(self, value.to_owned(), field, "true".into());
                    }
                    let elems = places(&tuple.elems, Some(def.fields.len()));
                    let Some(elems) = elems else { return self.uncounted(span) };
                    let fields = elems.into_iter().filter_map(|(at, pat)| {
                        Some((pat, format!("{value}[{at}]"), def.fields.get(at)?.1.clone()))
                    });
                    return self.parts(None, fields.collect());
                }
                self.fail(
                    span,
                    &format!("`{name}(..)`"),
                    "the subset matches module types, `Option`, `Result`, and framework events",
                )
            }
        }
    }

    fn struct_pattern(
        &mut self,
        pattern: &syn::PatStruct,
        value: &str,
        ty: &Ty,
    ) -> R<(Option<String>, Bindings)> {
        let span = pattern.span();
        let name = last_segment(&pattern.path);
        let owner = if pattern.path.segments.len() >= 2 {
            unraw(&pattern.path.segments[pattern.path.segments.len() - 2].ident)
        } else {
            String::new()
        };
        let owner = if owner == "Self" { self.self_ty.clone().unwrap_or_default() } else { owner };
        let module = self.module;
        let own_enum = module.enums.get(&owner).filter(|_| is_own(&pattern.path, 1));
        let own_name = if name == "Self" { self.self_ty.as_deref() } else { Some(name.as_str()) };
        let own_struct =
            own_name.filter(|_| is_own(&pattern.path, 0)).and_then(|name| module.structs.get(name));
        let tagged = |fields: Vec<(String, Ty)>| {
            let test = format!("rn.tag({value}) === {}", string(&name));
            (Some(test), format!("{value}.{name}"), fields)
        };
        let (test, base, fields) = if let Some(def) = own_enum {
            let variant = def.variants.iter().find(|(variant, _)| *variant == name);
            let Some((_, Shape::Struct(fields))) = variant else {
                return self.fail(
                    span,
                    &format!("`{owner}::{name} {{ .. }}`"),
                    "no such struct variant",
                );
            };
            tagged(fields.clone())
        } else if let Some(def) = own_struct {
            (None, value.to_owned(), def.fields.clone())
        } else if owner == "Event" {
            let Some(fields) = crate::methods::event_fields(&name) else {
                return self.fail(
                    span,
                    &format!("`Event::{name}`"),
                    "the browser does not deliver this event",
                );
            };
            (Some(format!("{value}.type === {}", string(&name))), value.to_owned(), fields)
        } else if let Some(fields) = crate::methods::framework_variant_fields(&owner, &name) {
            tagged(fields)
        } else if let Some(fields) = crate::methods::framework_struct_fields(&name)
            .filter(|_| !owner.starts_with(char::is_uppercase))
        {
            (None, value.to_owned(), fields)
        } else {
            let _ = ty;
            return self.fail(
                span,
                &format!("`{name} {{ .. }}`"),
                "the subset matches module types and framework events",
            );
        };
        let mut tests: Vec<String> = test.into_iter().collect();
        let mut bindings = Vec::new();
        for field in &pattern.fields {
            let syn::Member::Named(member) = &field.member else {
                return self.fail(field.span(), "a numbered field", "name the field");
            };
            let member = unraw(member);
            let Some((_, field_ty)) = fields.iter().find(|(name, _)| *name == member) else {
                return self.fail(field.span(), &format!("`{member}`"), "no such field");
            };
            let (inner, more) = self.pattern(&field.pat, &format!("{base}.{member}"), field_ty)?;
            tests.extend(inner);
            bindings.extend(more);
        }
        Ok((and(tests), bindings))
    }
}
