//! What a refused comparison says (L7-F12): the expression as it was
//! written, why the browser cannot answer it, and the line that makes it
//! answerable.

use proc_macro2::{Delimiter, Spacing, Span, TokenStream, TokenTree};
use quote::ToTokens;

use crate::emit::unraw;
use crate::expr::R;
use crate::items::{Cx, orderable};
use crate::ty::Ty;

/// Why ordering a module type is refused (L7-F12): its derived order is
/// declaration order and field-wise, which the runtime does not know.
const ORDER_REFUSAL: &str = "the subset orders numbers, strings, characters, and booleans, and vectors, tuples, and options of \
     them, but no floats inside those (a NaN there has no order); a derived order on a module type is not \
     reproduced";

/// Why comparing a value from outside the module is refused (L7-F12): the
/// runtime compares field by field, and the type's `PartialEq` may not.
const EQ_REFUSAL: &str = "the browser cannot know what `==` means for a type it has not seen";

/// One of the two values a comparison is of.
#[derive(Debug, Clone)]
struct Side {
    /// As written, without the borrow or the parentheses around it.
    text: String,
    /// What a `let` would call it: the field's or the variable's own name.
    name: String,
}

impl Side {
    fn of(mut expr: &syn::Expr) -> Self {
        loop {
            expr = match expr {
                syn::Expr::Paren(inner) => &inner.expr,
                syn::Expr::Reference(inner) => &inner.expr,
                syn::Expr::Unary(syn::ExprUnary { op: syn::UnOp::Deref(_), expr, .. }) => expr,
                _ => break,
            }
        }
        let name = match expr {
            syn::Expr::Field(syn::ExprField { member: syn::Member::Named(name), .. }) => {
                unraw(name)
            }
            syn::Expr::Path(path) => {
                path.path.get_ident().map_or_else(|| "value".to_owned(), unraw)
            }
            _ => "value".to_owned(),
        };
        Self { text: source(expr.to_token_stream()), name }
    }
}

/// A comparison as it was written. It is read before the translation, which
/// rewrites the Rust (`i + 1` becomes `rt::add(i, 1)`).
#[derive(Debug, Clone, Default)]
pub struct Written {
    text: String,
    /// The vector of a `.contains()`.
    list: Option<String>,
    /// Two values for `==`, the one sought for `.contains()`, none for
    /// `.dedup()`.
    sides: Vec<Side>,
}

impl Written {
    /// `left == right`, `left != right`.
    pub fn binary(binary: &syn::ExprBinary) -> Self {
        Self {
            text: source(binary.to_token_stream()),
            list: None,
            sides: vec![Side::of(&binary.left), Side::of(&binary.right)],
        }
    }

    /// `left.eq(right)`, `list.contains(value)`, `list.dedup()`; nothing for
    /// a method that compares nothing.
    pub fn method(call: &syn::ExprMethodCall) -> Self {
        let method = unraw(&call.method);
        if !matches!(method.as_str(), "eq" | "ne" | "contains" | "dedup") {
            return Self::default();
        }
        let receiver = Side::of(&call.receiver);
        let list = (method == "contains").then(|| receiver.text.clone());
        let two = matches!(method.as_str(), "eq" | "ne");
        let sides = two.then_some(receiver).into_iter().chain(call.args.iter().map(Side::of));
        Self { text: source(call.to_token_stream()), list, sides: sides.collect() }
    }

    /// `assert_eq!(left, right)`.
    pub fn assertion(name: &str, values: &[syn::Expr]) -> Self {
        let sides: Vec<_> = values.iter().map(Side::of).collect();
        let texts: Vec<_> = values.iter().map(|value| source(value.to_token_stream())).collect();
        Self { text: format!("{name}!({})", texts.join(", ")), list: None, sides }
    }

    /// What to write instead, when `outside` is the type the module does
    /// not see and `ty` the one compared, which is it or holds it.
    fn instead(&self, outside: &str, ty: &Ty) -> String {
        let whole = *ty == Ty::Opaque(outside.to_owned());
        let side = self.sides.first().filter(|_| whole);
        if unnamed(outside) {
            // A field of outside data, or a variable that came from some.
            let name = outside.trim_start_matches('.');
            let named = syn::parse_str::<syn::Ident>(name).is_ok();
            let (text, name) = match side {
                Some(side) => (side.text.clone(), side.name.as_str()),
                None if named => (format!("item.{name}"), name),
                None => ("value".to_owned(), "value"),
            };
            return format!(
                ". Write the type of `{text}` first, `{}`, with the type it has if that is not \
                 `String`, and compare `{name}`",
                typed(name, &text)
            );
        }
        let held = if whole { String::new() } else { format!(", and `{ty}` holds a `{outside}`") };
        let example = match (side, self.sides.get(1), &self.list) {
            (Some(value), _, Some(list)) => format!(
                "`{list}.iter().any(|item| {{ {} id == {}.id }})`",
                typed("id", "item.id"),
                value.text
            ),
            (Some(left), Some(right), None) => {
                format!("`{}` and then `id == {}.id`", typed("id", &dotted(left, "id")), right.text)
            }
            _ => format!("`{}`", typed("id", "item.id")),
        };
        format!(
            "{held}. Compare the field of `{outside}` that decides, with its type written first, as in \
             {example}, or define `{outside}` in this module"
        )
    }
}

/// Whether a value of type `ty` is a function, or holds one that may be a
/// closure: what a type of the module holds is a `fn`, which took nothing.
fn holds_fn(ty: &Ty) -> bool {
    match ty {
        Ty::Fn(..) => true,
        Ty::Vec(inner) | Ty::Array(inner) | Ty::Opt(inner) | Ty::Iter(inner, _) => holds_fn(inner),
        Ty::Tuple(items) => items.iter().any(holds_fn),
        Ty::Res(ok, err) => holds_fn(ok) || holds_fn(err),
        _ => false,
    }
}

/// Whether a type of the module stands in `a` where another type stands in
/// `b`, or the other way round. A type that is not known is no other one.
pub fn apart(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Opaque(_), _) | (_, Ty::Opaque(_)) => false,
        (Ty::Mut(a), b) | (b, Ty::Mut(a)) => apart(a, b),
        (Ty::Adt(a), Ty::Adt(b)) => a != b,
        (Ty::Adt(_), _) | (_, Ty::Adt(_)) => true,
        (Ty::Vec(a) | Ty::Array(a), Ty::Vec(b) | Ty::Array(b)) | (Ty::Opt(a), Ty::Opt(b)) => {
            apart(a, b)
        }
        (Ty::Res(ok, err), Ty::Res(other, failed)) => apart(ok, other) || apart(err, failed),
        (Ty::Tuple(a), Ty::Tuple(b)) => a.iter().zip(b).any(|(a, b)| apart(a, b)),
        _ => false,
    }
}

fn dotted(side: &Side, field: &str) -> String {
    format!("{}.{field}", side.text)
}

/// The line that gives a value from outside the module its type. `String`
/// stands for the type, which the translator does not know; the copy is
/// right for every type.
fn typed(name: &str, value: &str) -> String {
    format!("let {name}: String = {value}.clone();")
}

/// Whether an outside value has no type name to speak of: a field that was
/// read by name (`.id`), or a variable no annotation says the type of.
pub fn unnamed(outside: &str) -> bool {
    outside.starts_with('.') || matches!(outside, "_" | "?")
}

impl Cx<'_> {
    /// Refuses a comparison for equality of values of `ty` that the runtime
    /// does not compare as Rust does.
    pub(crate) fn compared(&mut self, span: Span, written: &Written, ty: &Ty) -> R<()> {
        let Some(outside) = self.module.outsider(ty) else {
            return self.derives(span, &format!("`{}`", written.text), ty, "PartialEq");
        };
        let why = format!("{EQ_REFUSAL}{}", written.instead(&outside, ty));
        self.fail(span, &format!("`{}`", written.text), &why)
    }

    /// Refuses a comparison of a type of the module with another type: its
    /// `PartialEq<Other>` is written by hand, outside the module.
    pub(crate) fn alike(&mut self, span: Span, written: &Written, a: &Ty, b: &Ty) -> R<()> {
        if !apart(a, b) {
            return Ok(());
        }
        let what = format!("`{}`", written.text);
        let why = format!(
            "a `{a}` is compared with a `{b}` by an `impl` that is written by hand, which the browser does \
             not call; compare the fields"
        );
        self.fail(span, &what, &why)
    }

    /// Refuses `what`, which clones a `ty`, if a type of the module in it
    /// does not derive `Clone`.
    pub(crate) fn cloned(&mut self, span: Span, what: &str, ty: &Ty) -> R<()> {
        if self.module.took.gives && holds_fn(ty) {
            let why = "a closure of this module may give away what it took (`let mut w = v;`), and its \
                       clone would share that in the browser; write `move` before it, and each has its own";
            return self.fail(span, &format!("{what} of a function"), why);
        }
        self.derives(span, what, ty, "Clone")
    }

    fn derives(&mut self, span: Span, what: &str, ty: &Ty, wanted: &str) -> R<()> {
        let Some(name) = self.module.underived(ty, wanted) else { return Ok(()) };
        let why = format!(
            "`{name}` does not derive `{wanted}` in this module, and the browser does not call one that is \
             written by hand elsewhere; derive it"
        );
        self.fail(span, what, &why)
    }

    /// Refuses `what` (`<`, `.sort()`, …), which orders values of `ty`, if
    /// the runtime does not order them as Rust does.
    pub(crate) fn ordered(&mut self, span: Span, what: &str, ty: &Ty) -> R<()> {
        if orderable(ty) {
            return Ok(());
        }
        self.unordered(span, what, ty)
    }

    /// Refuses `what`, which orders values of `ty`.
    pub(crate) fn unordered<T>(&mut self, span: Span, what: &str, ty: &Ty) -> R<T> {
        let (of, instead) = match ty {
            Ty::Opaque(outside) if unnamed(outside) => (
                "a value whose type is not written in this module".to_owned(),
                Written::default().instead(outside, ty),
            ),
            _ => (ty.to_string(), String::new()),
        };
        self.fail(span, &format!("{what} {of}"), &format!("{ORDER_REFUSAL}{instead}"))
    }
}

/// Rust's tokens as a person writes them: `a.id == b.id`, where the tokens
/// by themselves print as `a . id == b . id`.
pub fn source(tokens: TokenStream) -> String {
    /// What stands before the next token.
    #[derive(PartialEq, Clone, Copy)]
    enum Before {
        /// Nothing, or what the next token belongs to: `&`, `.`, `::`.
        Prefix,
        /// The first half of an operator.
        Half,
        /// A name, a literal, a group.
        Value,
        /// An operator or a comma, which a space follows.
        Operator,
    }
    let mut text = String::new();
    let mut before = Before::Prefix;
    let mut generics = 0_u32;
    let mut closure = false;
    for tree in tokens {
        let spaced = matches!(before, Before::Value | Before::Operator);
        match tree {
            TokenTree::Group(group) => {
                let inner = source(group.stream());
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{ ", " }"),
                    Delimiter::None => ("", ""),
                };
                let apart = before == Before::Operator
                    || (spaced && matches!(group.delimiter(), Delimiter::Brace | Delimiter::None));
                text.push_str(if apart { " " } else { "" });
                for part in [open, inner.as_str(), close] {
                    text.push_str(part);
                }
                before = Before::Value;
            }
            TokenTree::Punct(punct) => {
                let sign = punct.as_char();
                let joint = punct.spacing() == Spacing::Joint;
                let first = before != Before::Value && before != Before::Half;
                before = match sign {
                    '.' => Before::Prefix,
                    '?' => Before::Value,
                    ',' | ';' => Before::Operator,
                    ':' if before == Before::Half => Before::Prefix,
                    ':' if joint => Before::Half,
                    ':' => Before::Operator,
                    '<' if before == Before::Prefix && !text.is_empty() => {
                        generics += 1;
                        Before::Prefix
                    }
                    '>' if generics > 0 => {
                        generics -= 1;
                        Before::Value
                    }
                    '|' if closure => {
                        closure = false;
                        Before::Operator
                    }
                    '!' if !joint && before == Before::Value => Before::Prefix,
                    '&' | '*' | '-' | '!' | '|' if first => {
                        closure |= sign == '|';
                        text.push_str(if spaced { " " } else { "" });
                        Before::Prefix
                    }
                    _ => {
                        text.push_str(if spaced { " " } else { "" });
                        if joint && before != Before::Half {
                            Before::Half
                        } else {
                            Before::Operator
                        }
                    }
                };
                text.push(sign);
            }
            word => {
                text.push_str(if spaced { " " } else { "" });
                text.push_str(&word.to_string());
                before = Before::Value;
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_expression_is_quoted_as_it_was_written() {
        for text in [
            "a.id == b.id",
            "*a != &b.rows[i + 1].id",
            "crate::shop::find(&a, -1) == Some(b.clone())",
            "rows.iter().any(|row| row.id == wanted)",
            "a.id.parse::<u32>() == Ok(3)",
            "(1, \"x . y\") == (!done, 'c')",
            "list.contains(&Money { cents: 5, unit })",
            "vec![a, b] >= f(0..2)",
        ] {
            let tokens: proc_macro2::TokenStream = text.parse().unwrap();
            assert_eq!(super::source(tokens), text);
        }
    }
}
