//! What a constant of a 64-bit type comes to, and each step on the way: the
//! Rust compiles it as it is written, up to 2^64, and the browser computes it
//! as the page loads, up to 2^53.

use std::collections::HashMap;

use syn::visit::Visit;

use crate::emit::unraw;
use crate::ty::IntK;

/// The integers the module's constants are, by name; `None` is one that is
/// no integer.
pub type Numbers = HashMap<String, Option<i128>>;

/// The greatest integer the browser counts to.
const MOST: i128 = 9_007_199_254_740_991;

/// Why an expression has no value here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Not {
    /// It, or a step to it, is beyond what the browser counts.
    Counted,
    /// It is an integer this does not compute.
    Known,
    /// It is no integer.
    Integer,
}

/// Whether JavaScript `line` computes in a 64-bit integer type.
pub fn is_wide(line: &str) -> bool {
    [", \"u64\"", ", \"i64\"", ", \"usize\"", ", \"isize\""].iter().any(|kind| line.contains(kind))
}

/// Computes every integer in `expr`.
pub fn check(expr: &syn::Expr, numbers: &Numbers) -> Result<(), Not> {
    let mut check = Check { numbers, found: Ok(()) };
    check.visit_expr(expr);
    check.found
}

struct Check<'a> {
    numbers: &'a Numbers,
    found: Result<(), Not>,
}

impl<'ast> Visit<'ast> for Check<'_> {
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let computes = match expr {
            syn::Expr::Binary(binary) => sign(binary.op).is_some(),
            syn::Expr::Unary(unary) => matches!(unary.op, syn::UnOp::Neg(_)),
            syn::Expr::Cast(cast) => kind(&cast.ty).is_some(),
            syn::Expr::MethodCall(call) => {
                let name = unraw(&call.method);
                matches!(name.as_str(), "pow" | "abs" | "abs_diff" | "rem_euclid")
                    || name.starts_with("checked_")
                    || name.starts_with("saturating_")
            }
            _ => false,
        };
        if computes {
            match number(expr, self.numbers) {
                Ok(_) => return,
                Err(Not::Integer) => {}
                Err(not) => {
                    self.found = Err(not);
                    return;
                }
            }
        }
        syn::visit::visit_expr(self, expr);
    }
}

/// The value of `expr`, an integer.
pub fn number(expr: &syn::Expr, numbers: &Numbers) -> Result<i128, Not> {
    let value = match expr {
        syn::Expr::Paren(inner) => number(&inner.expr, numbers)?,
        syn::Expr::Group(inner) => number(&inner.expr, numbers)?,
        syn::Expr::Lit(literal) => match &literal.lit {
            syn::Lit::Int(int) if matches!(int.suffix(), "f32" | "f64") => {
                return Err(Not::Integer);
            }
            syn::Lit::Int(int) => int.base10_parse().map_err(|_| Not::Counted)?,
            syn::Lit::Byte(byte) => byte.value().into(),
            syn::Lit::Char(char) => u32::from(char.value()).into(),
            syn::Lit::Bool(bool) => bool.value.into(),
            _ => return Err(Not::Integer),
        },
        syn::Expr::Path(path) => named(&path.path, numbers)?,
        syn::Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            -number(&unary.expr, numbers)?
        }
        syn::Expr::Binary(binary) => {
            let operation = sign(binary.op).ok_or(Not::Integer)?;
            let (a, b) = (number(&binary.left, numbers)?, number(&binary.right, numbers)?);
            operation(a, b).ok_or(Not::Known)?
        }
        syn::Expr::Cast(cast) => {
            let kind = kind(&cast.ty).ok_or(Not::Integer)?;
            let value = number(&cast.expr, numbers).map_err(|not| match not {
                Not::Integer => Not::Known,
                not => not,
            })?;
            wrapped(value, kind)
        }
        syn::Expr::MethodCall(call) if call.method == "pow" && call.args.len() == 1 => {
            let (base, power) = (number(&call.receiver, numbers)?, number(&call.args[0], numbers)?);
            let power = u32::try_from(power).map_err(|_| Not::Known)?;
            base.checked_pow(power).ok_or(Not::Counted)?
        }
        _ => return Err(Not::Known),
    };
    if value.abs() > MOST { Err(Not::Counted) } else { Ok(value) }
}

/// The constant `path` names: one of the module, or an integer type's.
fn named(path: &syn::Path, numbers: &Numbers) -> Result<i128, Not> {
    let names: Vec<String> = path.segments.iter().map(|segment| unraw(&segment.ident)).collect();
    match names.as_slice() {
        [name] => numbers.get(name).ok_or(Not::Known)?.ok_or(Not::Integer),
        [.., owner, name] => match crate::methods::int_const(owner, name) {
            Some(value) => value.parse().map_err(|_| Not::Known),
            None => Err(Not::Integer),
        },
        [] => Err(Not::Known),
    }
}

/// What an arithmetic operator does; `None` for any other operator.
fn sign(op: syn::BinOp) -> Option<fn(i128, i128) -> Option<i128>> {
    Some(match op {
        syn::BinOp::Add(_) => i128::checked_add,
        syn::BinOp::Sub(_) => i128::checked_sub,
        syn::BinOp::Mul(_) => i128::checked_mul,
        syn::BinOp::Div(_) => i128::checked_div,
        syn::BinOp::Rem(_) => i128::checked_rem,
        _ => return None,
    })
}

fn kind(ty: &syn::Type) -> Option<IntK> {
    let syn::Type::Path(path) = ty else { return None };
    IntK::from_name(&crate::ty::last_segment(&path.path))
}

/// `value` as the `kind` that `as` makes of it.
fn wrapped(value: i128, kind: IntK) -> i128 {
    let (bits, signed) = match kind {
        IntK::I8 => (8, true),
        IntK::I16 => (16, true),
        IntK::I32 | IntK::Var(_) => (32, true),
        IntK::I64 | IntK::Isize => (64, true),
        IntK::U8 => (8, false),
        IntK::U16 => (16, false),
        IntK::U32 => (32, false),
        IntK::U64 | IntK::Usize => (64, false),
    };
    let range = 1_i128 << bits;
    let value = value.rem_euclid(range);
    if signed && value >= range / 2 { value - range } else { value }
}
