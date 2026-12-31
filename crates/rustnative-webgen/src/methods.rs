//! Paths, calls, method calls, and macros: the standard library and
//! framework surface the subset translates, one table per receiver type.

use std::fmt::Write as _;

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::spanned::Spanned;

use crate::compare::Written;
use crate::emit::{ident, string, unraw};
use crate::expr::{R, bare, described, paren, reads_place, seq};
use crate::ir::Seq;
use crate::items::{Cx, Shape, V};
use crate::ty::{FloatK, IntK, Ty, is_own, last_segment};

const USIZE: Ty = Ty::Int(IntK::Usize);

/// The fields of a framework event the browser delivers.
pub fn event_fields(variant: &str) -> Option<Vec<(String, Ty)>> {
    let target = || ("target".to_owned(), Ty::NodeId);
    let optional_target = || ("target".to_owned(), Ty::Opt(Box::new(Ty::NodeId)));
    Some(match variant {
        "Click" | "FocusGained" | "FocusLost" | "PointerEnter" | "PointerLeave" => vec![target()],
        "TextChanged" => vec![target(), ("value".into(), Ty::Str)],
        "TextInput" => vec![optional_target(), ("text".into(), Ty::Str)],
        "KeyDown" | "KeyUp" => vec![
            optional_target(),
            ("key".into(), Ty::KeyCode),
            ("modifiers".into(), Ty::Modifiers),
        ],
        "TabSelected" => vec![target(), ("index".into(), USIZE)],
        "Toggled" => vec![target(), ("on".into(), Ty::Bool)],
        "ValueChanged" => vec![target(), ("value".into(), Ty::Int(IntK::I64))],
        "SelectionChanged" => vec![target(), ("index".into(), Ty::Opt(Box::new(USIZE)))],
        "DateChanged" => vec![target(), ("date".into(), Ty::Date)],
        "DeepLink" => vec![("url".into(), Ty::Str)],
        "PointerDown" | "PointerMove" | "PointerUp" | "PointerCancel" => {
            vec![target(), ("pointer".into(), Ty::Pointer)]
        }
        "Wheel" => vec![target(), ("delta".into(), Ty::Wheel)],
        "Composition" => vec![optional_target(), ("composition".into(), Ty::Composition)],
        "Clipboard" => vec![optional_target(), ("action".into(), Ty::Clipboard)],
        "AccessibilityAction" => vec![
            target(),
            ("element".into(), Ty::Opt(Box::new(Ty::NodeId))),
            ("action".into(), Ty::Action),
        ],
        "VisibleRangeChanged" => {
            vec![target(), ("range".into(), Ty::Opaque("VirtualRange".into()))]
        }
        _ => return None,
    })
}

/// The numbers of `EdgeInsets`, or of a `Margin`, and its type.
fn edges(name: &str) -> (Ty, Ty) {
    if name == "Margin" {
        (Ty::Int(IntK::I32), Ty::Margin)
    } else {
        (Ty::Int(IntK::U32), Ty::Insets)
    }
}

/// A framework struct's fields, for patterns.
pub fn framework_struct_fields(name: &str) -> Option<Vec<(String, Ty)>> {
    Some(match name {
        "KeyModifiers" => ["shift", "ctrl", "alt", "meta"]
            .iter()
            .map(|field| ((*field).to_owned(), Ty::Bool))
            .collect(),
        "EdgeInsets" | "Margin" => ["top", "end", "bottom", "start"]
            .iter()
            .map(|field| ((*field).to_owned(), edges(name).0))
            .collect(),
        "Typography" => vec![
            ("family".into(), Ty::Str),
            ("size".into(), Ty::Int(IntK::U16)),
            ("weight".into(), Ty::Int(IntK::U16)),
        ],
        "Point" => vec![("x".into(), Ty::Int(IntK::I32)), ("y".into(), Ty::Int(IntK::I32))],
        "Position" => ["latitude", "longitude", "accuracy"]
            .iter()
            .map(|field| ((*field).to_owned(), Ty::Float(FloatK::F64)))
            .collect(),
        "FileData" => vec![("name".into(), Ty::Str), ("text".into(), Ty::Str)],
        _ => return None,
    })
}

/// The fields of a framework enum's struct variant, for patterns.
pub fn framework_variant_fields(owner: &str, variant: &str) -> Option<Vec<(String, Ty)>> {
    Some(match (owner, variant) {
        ("WheelDelta", "Lines" | "Pixels") => {
            vec![("x".into(), Ty::Int(IntK::I32)), ("y".into(), Ty::Int(IntK::I32))]
        }
        ("Composition", "Updated") => vec![("text".into(), Ty::Str), ("cursor".into(), USIZE)],
        ("Composition", "Committed") => vec![("text".into(), Ty::Str)],
        ("ClipboardAction", "Paste") => vec![("text".into(), Ty::Opt(Box::new(Ty::Str)))],
        _ => return None,
    })
}

/// A capability effect: its name in the runtime, and what it takes (a
/// reply is a function to the component's message).
pub fn capability_signature(method: &str, message: &Ty) -> Option<(&'static str, Vec<Ty>)> {
    let reply = || Ty::Fn(Vec::new(), Box::new(message.clone()));
    Some(match method {
        "http_get" => ("httpGet", vec![Ty::Str, reply()]),
        "http_post" => ("httpPost", vec![Ty::Str, Ty::Str, reply()]),
        "share" => ("share", vec![Ty::Str, Ty::Str, Ty::Str, reply()]),
        "locate" => ("locate", vec![reply()]),
        "permission" => ("permission", vec![Ty::Str, reply()]),
        "request_permission" => ("requestPermission", vec![Ty::Str, reply()]),
        "open_file" => ("openFile", vec![Ty::Str, reply()]),
        "save_file" => ("saveFile", vec![Ty::Str, Ty::Str, reply()]),
        "db_put" => ("dbPut", vec![Ty::Str, Ty::Str, Ty::Opaque("_".into()), reply()]),
        "db_get" => ("dbGet", vec![Ty::Str, Ty::Str, reply()]),
        "cache_put" => ("cachePut", vec![Ty::Str, reply()]),
        "cache_get" => ("cacheGet", vec![Ty::Str, reply()]),
        "read_clipboard" => ("readClipboard", vec![reply()]),
        "socket_open" => ("socketOpen", vec![Ty::Str, Ty::Str, reply()]),
        "socket_send" => ("socketSend", vec![Ty::Str, Ty::Str]),
        "socket_close" => ("socketClose", vec![Ty::Str]),
        "worker" => ("worker", vec![Ty::Str, Ty::Opaque("_".into()), reply()]),
        "vibrate" => ("vibrate", vec![Ty::Int(IntK::U32)]),
        "online" => ("online", vec![reply()]),
        "media" => ("media", vec![Ty::Bool, Ty::Bool, reply()]),
        "bluetooth" => ("bluetooth", vec![Ty::Str, reply()]),
        "sensor" => ("sensor", vec![Ty::Str, reply()]),
        "capabilities" => ("capabilities", vec![reply()]),
        "capture_pointer" => ("capturePointer", vec![Ty::Str, Ty::Int(IntK::U32)]),
        "release_pointer" => ("releasePointer", vec![Ty::Str, Ty::Int(IntK::U32)]),
        "set_caret_area" => {
            let length = || Ty::Int(IntK::I32);
            ("setCaretArea", vec![Ty::Str, length(), length(), length(), length()])
        }
        _ => return None,
    })
}

/// A field of a framework value.
pub fn framework_field(ty: &Ty, name: &str) -> Option<Ty> {
    // Data from outside the module: its fields are read by name, and
    // their types are unknown.
    if matches!(ty, Ty::Opaque(kind) if kind != "VirtualRange") {
        return Some(Ty::Opaque(format!(".{name}")));
    }
    let fields = framework_fields(ty)?;
    fields.into_iter().find(|(field, _)| field == name).map(|(_, ty)| ty)
}

/// The fields of a framework type that client logic may read and assign.
pub fn framework_fields(ty: &Ty) -> Option<Vec<(String, Ty)>> {
    Some(match ty {
        Ty::Modifiers => framework_struct_fields("KeyModifiers")?,
        Ty::Point => framework_struct_fields("Point")?,
        Ty::Position => framework_struct_fields("Position")?,
        Ty::FileData => framework_struct_fields("FileData")?,
        Ty::Insets => framework_struct_fields("EdgeInsets")?,
        Ty::Margin => framework_struct_fields("Margin")?,
        Ty::Typography => framework_struct_fields("Typography")?,
        Ty::Opaque(kind) if kind == "VirtualRange" => {
            vec![("first".into(), USIZE), ("last_exclusive".into(), USIZE)]
        }
        _ => return None,
    })
}

/// A framework enum's unit variant: its JavaScript and type.
pub(crate) fn unit_variant(owner: &str, name: &str) -> Option<(String, Ty)> {
    let quoted = || string(name);
    Some(match owner {
        "SizeMode" if matches!(name, "Auto" | "Fill") => (quoted(), Ty::SizeMode),
        "Alignment" => (quoted(), Ty::Alignment),
        "Overflow" => (quoted(), Ty::Overflow),
        "LayoutDirection" => (quoted(), Ty::Direction),
        "Track" if name == "Auto" => (quoted(), Ty::Track),
        "Axis" => (quoted(), Ty::Axis),
        "Cursor" => (quoted(), Ty::Cursor),
        "GesturePolicy" if matches!(name, "Exclusive" | "DeferToHost" | "Simultaneous") => {
            (quoted(), Ty::Policy)
        }
        "ControlState" => (
            string(match name {
                "Hovered" => "hover",
                "Focused" => "focus",
                "Pressed" => "active",
                "Disabled" => "disabled",
                _ => "normal",
            }),
            Ty::ControlState,
        ),
        "CheckedState" => (
            string(match name {
                "Checked" => "true",
                "Unchecked" => "false",
                _ => "mixed",
            }),
            Ty::Checked,
        ),
        "LiveRegion" => (
            match name {
                "Polite" => string("polite"),
                "Assertive" => string("assertive"),
                _ => "null".into(),
            },
            Ty::Live,
        ),
        "KeyCode" => (quoted(), Ty::KeyCode),
        "Lifecycle" => (quoted(), Ty::Lifecycle),
        "AccessibilityRole" => (quoted(), Ty::Role),
        // As the page names it (`AccessibleActionKind::name`); `SetValue`
        // and `SetRangeValue` carry a value, which a page never sends.
        "AccessibleAction" => (
            string(match name {
                "Invoke" => "invoke",
                "Increment" => "increment",
                "Decrement" => "decrement",
                "Expand" => "expand",
                "Collapse" => "collapse",
                "Toggle" => "toggle",
                "Select" => "select",
                "ScrollIntoView" => "scroll_into_view",
                "Focus" => "focus",
                _ => return None,
            }),
            Ty::Action,
        ),
        "Control" if name == "Separator" => (quoted(), Ty::Control),
        "PointerKind" => (quoted(), Ty::PointerKind),
        "PointerButton" => (quoted(), Ty::PointerButton),
        "PermissionState" => (quoted(), Ty::Permission),
        "Composition" if matches!(name, "Started" | "Cancelled") => (quoted(), Ty::Composition),
        "ClipboardAction" if matches!(name, "Copy" | "Cut" | "PasteFailed") => {
            (quoted(), Ty::Clipboard)
        }
        "SocketEvent" if matches!(name, "Opened" | "Closed") => (quoted(), Ty::SocketEvent),
        "CapabilityError" if name == "Unavailable" => (quoted(), Ty::CapabilityError),
        _ => return None,
    })
}

pub(crate) fn int_const(kind: &str, name: &str) -> Option<String> {
    let (min, max): (i64, i64) = match kind {
        "i8" => (-128, 127),
        "i16" => (-32_768, 32_767),
        "i32" => (-2_147_483_648, 2_147_483_647),
        "u8" => (0, 255),
        "u16" => (0, 65_535),
        "u32" => (0, 4_294_967_295),
        _ => return None,
    };
    match name {
        "MAX" => Some(max.to_string()),
        "MIN" => Some(min.to_string()),
        _ => None,
    }
}

/// A float constant; an `f32` one has `f32`'s value (L7-F12).
fn float_const(name: &str, f32: bool) -> Option<String> {
    if f32 {
        let exact = match name {
            "EPSILON" => Some("1.1920928955078125e-7"),
            "MAX" => Some("3.4028234663852886e38"),
            "MIN" => Some("(-3.4028234663852886e38)"),
            "MIN_POSITIVE" => Some("1.1754943508222875e-38"),
            "INFINITY" | "NEG_INFINITY" | "NAN" => None,
            _ => return float_const(name, false).map(|value| format!("Math.fround({value})")),
        };
        if let Some(exact) = exact {
            return Some(exact.to_owned());
        }
    }
    Some(
        match name {
            "PI" => "Math.PI",
            "E" => "Math.E",
            "TAU" => "(2 * Math.PI)",
            "SQRT_2" => "Math.SQRT2",
            "LN_2" => "Math.LN2",
            "LN_10" => "Math.LN10",
            "INFINITY" => "Infinity",
            "NEG_INFINITY" => "(-Infinity)",
            "NAN" => "NaN",
            "EPSILON" => "Number.EPSILON",
            "MAX" => "Number.MAX_VALUE",
            "MIN" => "(-Number.MAX_VALUE)",
            "MIN_POSITIVE" => "2.2250738585072014e-308",
            _ => return None,
        }
        .to_owned(),
    )
}

/// The methods of the subset that change what they are called on.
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
    "get_or_insert_with",
    "insert",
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
    "set",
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

impl Cx<'_> {
    /// Whether `function` (a sort's key function or comparator) may write
    /// anything but its own variables: its effects would show how many
    /// times, and on what, the sort calls it, which differs between Rust's
    /// sort and the browser's (L7-F12).
    pub(crate) fn writes(&self, function: &syn::Expr) -> bool {
        struct Own(std::collections::HashSet<String>);
        impl<'ast> syn::visit::Visit<'ast> for Own {
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.0.insert(unraw(&pat.ident));
                syn::visit::visit_pat_ident(self, pat);
            }
        }
        struct Writes<'a, 'b> {
            cx: &'a Cx<'b>,
            own: std::collections::HashSet<String>,
            found: bool,
        }
        impl Writes<'_, '_> {
            /// Whether `place` is, or is a part of, a variable from outside.
            fn outer(&self, place: &syn::Expr) -> bool {
                match place {
                    syn::Expr::Paren(inner) => self.outer(&inner.expr),
                    syn::Expr::Group(inner) => self.outer(&inner.expr),
                    syn::Expr::Field(field) => self.outer(&field.base),
                    syn::Expr::Index(index) => self.outer(&index.expr),
                    syn::Expr::Unary(unary) => self.outer(&unary.expr),
                    syn::Expr::Path(path) => {
                        path.path.get_ident().is_none_or(|name| !self.own.contains(&unraw(name)))
                    }
                    _ => false,
                }
            }

            fn calls(&self, method: &str, receiver: &syn::Expr) -> bool {
                let written =
                    |sig: &crate::items::FnSig| sig.receiver == Some(crate::items::Receiver::Mut);
                let methods = &self.cx.module.methods;
                let own = methods.iter().any(|((_, name), sig)| name == method && written(sig));
                (own || WRITING.contains(&method)) && self.outer(receiver)
            }
        }
        impl<'ast> syn::visit::Visit<'ast> for Writes<'_, '_> {
            fn visit_expr(&mut self, expr: &'ast syn::Expr) {
                self.found |= match expr {
                    syn::Expr::Assign(assign) => self.outer(&assign.left),
                    syn::Expr::Binary(binary) => {
                        matches!(
                            binary.op,
                            syn::BinOp::AddAssign(_)
                                | syn::BinOp::SubAssign(_)
                                | syn::BinOp::MulAssign(_)
                                | syn::BinOp::DivAssign(_)
                                | syn::BinOp::RemAssign(_)
                        ) && self.outer(&binary.left)
                    }
                    syn::Expr::Reference(reference) if reference.mutability.is_some() => {
                        self.outer(&reference.expr)
                    }
                    syn::Expr::MethodCall(call) => self.calls(&unraw(&call.method), &call.receiver),
                    // A closure of its own, or a `&mut` handed on.
                    syn::Expr::Path(path) => path.path.get_ident().map(unraw).is_some_and(|name| {
                        !self.own.contains(&name)
                            && self.cx.lookup(&name).is_some_and(|binding| {
                                self.cx.writers.contains(&binding.js)
                                    || matches!(binding.ty, Ty::Effects(_))
                            })
                    }),
                    syn::Expr::Macro(mac) => mac.mac.path.segments.last().is_some_and(|segment| {
                        matches!(
                            unraw(&segment.ident).as_str(),
                            "print" | "println" | "eprint" | "eprintln"
                        )
                    }),
                    _ => false,
                };
                syn::visit::visit_expr(self, expr);
            }

            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                self.found |= pat.by_ref.is_some() && pat.mutability.is_some();
                syn::visit::visit_pat_ident(self, pat);
            }
        }
        let mut own = Own(std::collections::HashSet::new());
        syn::visit::Visit::visit_expr(&mut own, function);
        let mut writes = Writes { cx: self, own: own.0, found: false };
        syn::visit::Visit::visit_expr(&mut writes, function);
        writes.found
    }
}

/// A JavaScript function writing an error of type `ty` as `{:?}` does,
/// for a panic message; `None` where the subset does not write it.
fn error_debug(cx: &Cx<'_>, ty: &Ty) -> Option<String> {
    Some(match ty {
        Ty::Str => "(($e) => rn.debugString($e, \"\\\"\"))".to_owned(),
        Ty::Char => "(($e) => rn.debugString($e, \"'\"))".to_owned(),
        Ty::Int(_) | Ty::Bool => "String".to_owned(),
        Ty::Float(kind) => format!("(($e) => rn.debugFloat($e, {}))", cx.float_js(*kind)),
        Ty::Unit => "(() => \"()\")".to_owned(),
        Ty::ParseError => "rn.debugError".to_owned(),
        _ => return None,
    })
}

/// Rewrites `receiver.method(..)` in the Rust to
/// `rt::Checked(receiver).method(..)`: an integer method whose overflow the
/// runtime reports (`abs`, `pow`, `sum`, `product`, and the checked and saturating
/// operations, whose 64-bit results beyond ±(2⁵³ − 1) JavaScript cannot
/// hold), so Rust reports it the same way in every build.
fn checked_receiver(call: &mut syn::ExprMethodCall) {
    let receiver = &call.receiver;
    let span = call.method.span();
    *call.receiver =
        syn::parse_quote_spanned!(span=> ::rustnative_web::client::rt::Checked(#receiver));
}

/// Arguments of a call, each translated against its expected type, in
/// written order; the operands are read after the last one is added.
fn arguments(
    cx: &mut Cx<'_>,
    args: &mut syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    expected: &[Ty],
) -> R<(Seq, Vec<String>, Vec<Ty>)> {
    let mut seq = Seq::new();
    let (js, types) = arguments_into(cx, &mut seq, args, expected)?;
    Ok((seq, js, types))
}

/// [`arguments`], added after the operands `seq` already has (a
/// receiver's); returns the arguments as they read once all are added.
fn arguments_into(
    cx: &mut Cx<'_>,
    seq: &mut Seq,
    args: &mut syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    expected: &[Ty],
) -> R<(Vec<String>, Vec<Ty>)> {
    arguments_with(cx, seq, args, expected, false)
}

/// [`arguments_into`] for a method the runtime implements: its expression
/// may read an argument lazily (`r === null ? a : r`) or twice, so each is
/// read once, as Rust evaluates it.
fn arguments_once(
    cx: &mut Cx<'_>,
    seq: &mut Seq,
    args: &mut syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    expected: &[Ty],
) -> R<(Vec<String>, Vec<Ty>)> {
    arguments_with(cx, seq, args, expected, true)
}

fn arguments_with(
    cx: &mut Cx<'_>,
    seq: &mut Seq,
    args: &mut syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
    expected: &[Ty],
    once: bool,
) -> R<(Vec<String>, Vec<Ty>)> {
    let start = seq.operands().len();
    let mut types = Vec::new();
    for (index, arg) in args.iter_mut().enumerate() {
        let expect = expected.get(index);
        let value = if let Some(Ty::Mut(target)) = expect {
            // A `&mut` parameter takes a cell over the borrowed place
            // (L7-F12).
            let borrow = cx.mut_place(arg)?;
            if !cx.fits(target, &borrow.ty) {
                cx.error(syn::Error::new(
                    arg.span(),
                    format!(
                        "this argument borrows a `{}` where a `{target}` is expected",
                        borrow.ty
                    ),
                ));
                return Err(());
            }
            let cell = Cx::cell(&borrow);
            let ty = Ty::Mut(Box::new(borrow.ty.clone()));
            borrow.map(|_| cell).typed(ty)
        } else if let (syn::Expr::Closure(closure), Some(Ty::Fn(..) | Ty::Tuple(_))) =
            (&mut *arg, expect)
        {
            cx.closure(closure, expect)?
        } else {
            let value = cx.expr(arg, expect)?;
            let value = match expect {
                Some(Ty::Vec(element)) => cx.listed(value, Some(element), arg.span())?,
                Some(Ty::Iter(element, _)) => {
                    cx.listed(crate::expr::lent_each(value), Some(element), arg.span())?
                }
                _ => value,
            };
            // Where a `&T` is expected a `&mut` is one; where nothing is
            // known it would be kept (`Some(r)`, `v.push(r)`).
            let unknown = match expect {
                Some(Ty::Opaque(name)) => name == "_",
                Some(_) => false,
                None => true,
            };
            if unknown && value.mutref.is_some() {
                cx.not_kept(arg.span(), value.ty)?
            } else {
                value
            }
        };
        if let (Some(expect), false) = (expect, matches!(value.ty, Ty::Fn(..)))
            && !cx.fits(expect, &value.ty)
        {
            let found = match value.ty {
                Ty::Int(kind) => Ty::Int(cx.resolve(kind)),
                ref other => other.clone(),
            };
            cx.error(syn::Error::new(
                arg.span(),
                format!("this argument is a `{found}` where a `{expect}` is expected"),
            ));
            return Err(());
        }
        types.push(value.ty.clone());
        if once && !matches!(value.ty, Ty::Fn(..)) {
            seq.add_once(cx, value);
        } else {
            seq.add(cx, value);
        }
    }
    Ok((seq.operands()[start..].to_vec(), types))
}

fn variant_constructor(name: &str, fields: usize) -> String {
    match fields {
        0 => string(name),
        1 => format!("(($a) => ({{ {}: $a }}))", string(name)),
        n => {
            let params: Vec<String> = (0..n).map(|index| format!("$a{index}")).collect();
            format!(
                "(({}) => ({{ {}: [{}] }}))",
                params.join(", "),
                string(name),
                params.join(", ")
            )
        }
    }
}

/// A closure argument: its parameter types.
fn closure_arg(cx: &mut Cx<'_>, arg: &mut syn::Expr, params: &[Ty]) -> R<V> {
    let span = arg.span();
    match arg {
        syn::Expr::Closure(closure) => cx.closure_with(closure, params, span),
        other => cx.expr(other, Some(&Ty::Fn(Vec::new(), Box::new(Ty::Opaque("_".into()))))),
    }
}

impl Cx<'_> {
    /// The parameter types an indirect call (a closure, a `fn` value)
    /// lowers its arguments against, so a `&mut` parameter takes a cell as
    /// it does in a named call (L7-F12); a `&mut` argument to a function
    /// whose parameters the translator does not know is refused.
    fn indirect_params(
        &mut self,
        callee: &Ty,
        args: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
        span: Span,
    ) -> R<Vec<Ty>> {
        match callee {
            Ty::Fn(params, _) if params.len() == args.len() && params.iter().any(|param| matches!(param, Ty::Mut(_))) => {
                Ok(params.clone())
            }
            _ if args.iter().any(|arg| {
                matches!(arg, syn::Expr::Reference(syn::ExprReference { mutability: Some(_), .. }))
            }) =>
            {
                self.fail(
                    span,
                    "a `&mut` passed to a function whose parameters the translator does not know",
                    "give the closure's parameters their types (`|x: &mut i32|`), or call a named function",
                )
            }
            _ => Ok(Vec::new()),
        }
    }
}

/// Whether pulling `ty`, an iterator, runs a `map` closure.
fn runs_a_map(ty: &Ty) -> bool {
    matches!(ty, Ty::Iter(_, true))
}

fn result_of(ty: &Ty) -> Ty {
    match ty {
        Ty::Fn(_, output) => (**output).clone(),
        other => other.clone(),
    }
}

impl Cx<'_> {
    // ------------------------------------------------------------ paths ----

    pub(crate) fn path_value(&mut self, path: &mut syn::ExprPath, expect: Option<&Ty>) -> R<V> {
        let span = path.span();
        if path.qself.is_some() {
            return self.fail(span, "a qualified path", "call through the type");
        }
        let segments: Vec<String> =
            path.path.segments.iter().map(|segment| unraw(&segment.ident)).collect();
        if segments.len() == 1 {
            let name = &segments[0];
            if let Some(binding) = self.lookup(name) {
                if binding.mut_ref {
                    return Ok(V::borrow(binding.js.clone(), binding.ty.clone()));
                }
                return Ok(V::new(binding.js.clone(), binding.ty.clone()));
            }
            if name == "None" {
                // `None::<T>` names its type.
                let named =
                    path.path.segments.last().and_then(|segment| match &segment.arguments {
                        syn::PathArguments::AngleBracketed(args) => {
                            args.args.iter().find_map(|arg| match arg {
                                syn::GenericArgument::Type(ty) => Some(self.module.read(ty)),
                                _ => None,
                            })
                        }
                        _ => None,
                    });
                let ty = match (named, expect) {
                    (Some(named), _) => Ty::Opt(Box::new(named)),
                    (None, Some(Ty::Opt(_))) => expect.cloned().unwrap_or(Ty::Unit),
                    _ => Ty::Opt(Box::new(Ty::Opaque("_".into()))),
                };
                return Ok(V::new("null", ty));
            }
            if let Some(ty) = self.module.consts.get(name) {
                return Ok(V::new(ident(name), ty.clone()));
            }
            if let Some(sig) = self.module.fns.get(name) {
                return Ok(V::new(
                    ident(name),
                    Ty::Fn(sig.params.clone(), Box::new(sig.ret.clone())),
                ));
            }
            match name.as_str() {
                "Some" => {
                    return Ok(V::new(
                        "(($x) => $x)",
                        Ty::Fn(Vec::new(), Box::new(Ty::Opt(Box::new(Ty::Opaque("_".into()))))),
                    ));
                }
                "Ok" | "Err" => {
                    return Ok(V::new(
                        variant_constructor(name, 1),
                        Ty::Fn(Vec::new(), Box::new(Ty::Opaque("Result".into()))),
                    ));
                }
                _ => {}
            }
            return self.fail(
                span,
                &format!("`{name}`"),
                "it is not a variable, constant, or function of the client module",
            );
        }
        let owner = segments[segments.len() - 2].clone();
        let owner = if owner == "Self" { self.self_ty.clone().unwrap_or_default() } else { owner };
        let name = segments.last().cloned().unwrap_or_default();
        let own = is_own(&path.path, 1);
        if let Some(def) = self.module.enums.get(&owner).filter(|_| own).cloned() {
            let Some((_, shape)) = def.variants.iter().find(|(variant, _)| *variant == name) else {
                return self.fail(span, &format!("`{owner}::{name}`"), "no such variant");
            };
            return Ok(match shape {
                Shape::Unit => V::new(string(&name), Ty::Adt(owner)),
                Shape::Tuple(fields) => V::new(
                    variant_constructor(&name, fields.len()),
                    Ty::Fn(Vec::new(), Box::new(Ty::Adt(owner))),
                ),
                Shape::Struct(_) => {
                    return self.fail(
                        span,
                        &format!("`{owner}::{name}`"),
                        "a struct variant is built with its fields",
                    );
                }
            });
        }
        let method = self.module.methods.get(&(owner.clone(), name.clone()));
        if let Some(sig) = method.filter(|_| own) {
            let receiver = match sig.receiver {
                Some(crate::items::Receiver::Mut) => {
                    Some(Ty::Mut(Box::new(Ty::Adt(owner.clone()))))
                }
                Some(_) => Some(Ty::Adt(owner.clone())),
                None => None,
            };
            let params = receiver.into_iter().chain(sig.params.iter().cloned()).collect();
            return Ok(V::new(
                format!("{owner}${name}"),
                Ty::Fn(params, Box::new(sig.ret.clone())),
            ));
        }
        if let Some((js, ty)) = unit_variant(&owner, &name) {
            return Ok(V::new(js, ty));
        }
        if let Some(value) = int_const(&owner, &name) {
            return Ok(V::new(value, Ty::Int(IntK::from_name(&owner).unwrap_or(IntK::I32))));
        }
        if matches!(owner.as_str(), "i64" | "u64" | "isize" | "usize")
            && matches!(name.as_str(), "MAX" | "MIN")
        {
            return self.fail(
                span,
                &format!("`{owner}::{name}`"),
                "it is beyond ±(2^53 − 1), which JavaScript cannot represent exactly",
            );
        }
        let named = |kind: &str| segments.iter().any(|segment| segment == kind);
        if owner == "consts" && !named("f32") && !named("f64") {
            return self.fail(
                span,
                &format!("`consts::{name}`"),
                "it is an `f32` or an `f64`; write which, as in `std::f64::consts::PI`",
            );
        }
        if (owner == "f64" || owner == "f32" || owner == "consts")
            && let Some(value) = float_const(&name, named("f32"))
        {
            let kind = if named("f32") { FloatK::F32 } else { FloatK::F64 };
            return Ok(V::new(value, Ty::Float(kind)));
        }
        if owner == "Option" && name == "Some" {
            return Ok(V::new(
                "(($x) => $x)",
                Ty::Fn(Vec::new(), Box::new(Ty::Opt(Box::new(Ty::Opaque("_".into()))))),
            ));
        }
        self.fail(span, &format!("`{}`", segments.join("::")), "the subset does not know it")
    }

    // ------------------------------------------------------------ calls ----

    pub(crate) fn call(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::Call(call) = expr else { return Err(()) };
        let span = call.span();
        let (own, segments, qself_ty) = match &*call.func {
            syn::Expr::Path(path) => (
                is_own(&path.path, 1),
                path.path.segments.iter().map(|segment| unraw(&segment.ident)).collect::<Vec<_>>(),
                path.qself.as_ref().map(|qself| self.module.read(&qself.ty)),
            ),
            _ => {
                let callee = self.expr(&mut call.func, None)?;
                let ty = result_of(&callee.ty);
                let params = self.indirect_params(&callee.ty, &call.args, span)?;
                let mut all = Seq::new();
                let callee = all.add(self, callee);
                let (args, _) = arguments_into(self, &mut all, &mut call.args, &params)?;
                let js = format!("{}({})", paren(all.get(callee)), args.join(", "));
                return Ok(all.finish(js, ty));
            }
        };
        let name = segments.last().cloned().unwrap_or_default();
        // `<T as Default>::default()`.
        if let Some(ty) = qself_ty {
            if name == "default" {
                return self.default_value(&ty, span);
            }
            return self.fail(span, "a qualified call", "call the method directly");
        }
        if segments.len() == 1 {
            if let Some(binding) = self.lookup(&name).cloned() {
                let params = self.indirect_params(&binding.ty, &call.args, span)?;
                let (pre, args, _) = arguments(self, &mut call.args, &params)?;
                return Ok(pre.finish(
                    format!("{}({})", binding.js, args.join(", ")),
                    result_of(&binding.ty),
                ));
            }
            match name.as_str() {
                "Some" => {
                    let inner = match expect {
                        Some(Ty::Opt(inner)) => Some((**inner).clone()),
                        _ => None,
                    };
                    let (pre, args, types) =
                        arguments(self, &mut call.args, &inner.into_iter().collect::<Vec<_>>())?;
                    return Ok(pre.finish(
                        args.join(""),
                        Ty::Opt(Box::new(types.into_iter().next().unwrap_or(Ty::Unit))),
                    ));
                }
                "Ok" | "Err" => {
                    let (ok, err) = match expect {
                        Some(Ty::Res(ok, err)) => ((**ok).clone(), (**err).clone()),
                        _ => (Ty::Opaque("_".into()), Ty::Opaque("_".into())),
                    };
                    let expected = if name == "Ok" { vec![ok.clone()] } else { vec![err.clone()] };
                    let (pre, args, types) = arguments(self, &mut call.args, &expected)?;
                    let value = types.into_iter().next().unwrap_or(Ty::Unit);
                    let ty = if name == "Ok" {
                        Ty::Res(Box::new(value), Box::new(err))
                    } else {
                        Ty::Res(Box::new(ok), Box::new(value))
                    };
                    return Ok(pre.finish(format!("{{ {name}: {} }}", args.join("")), ty));
                }
                _ => {}
            }
            if let Some(sig) = self.module.fns.get(&name).cloned() {
                let (pre, args, _) = arguments(self, &mut call.args, &sig.params)?;
                return Ok(pre.finish(format!("{}({})", ident(&name), args.join(", ")), sig.ret));
            }
            if let Some(def) = self.module.structs.get(&name).cloned()
                && def.tuple
            {
                let types: Vec<Ty> = def.fields.iter().map(|(_, ty)| ty.clone()).collect();
                let (pre, args, _) = arguments(self, &mut call.args, &types)?;
                let js = if args.len() == 1 {
                    args[0].clone()
                } else {
                    format!("[{}]", args.join(", "))
                };
                return Ok(pre.finish(js, Ty::Adt(name)));
            }
            return self.fail(
                span,
                &format!("`{name}(..)`"),
                "it is not a function of the client module",
            );
        }
        let owner = segments[segments.len() - 2].clone();
        let owner = if owner == "Self" { self.self_ty.clone().unwrap_or_default() } else { owner };
        // A module enum's tuple variant.
        if let Some(def) = self.module.enums.get(&owner).filter(|_| own).cloned()
            && let Some((_, Shape::Tuple(fields))) =
                def.variants.iter().find(|(variant, _)| *variant == name)
        {
            let (pre, args, _) = arguments(self, &mut call.args, fields)?;
            let js = if args.len() == 1 {
                format!("{{ {}: {} }}", string(&name), args[0])
            } else {
                format!("{{ {}: [{}] }}", string(&name), args.join(", "))
            };
            return Ok(pre.finish(js, Ty::Adt(owner)));
        }
        // A module type's associated function or method.
        let method = self.module.methods.get(&(owner.clone(), name.clone()));
        if let Some(sig) = method.filter(|_| own).cloned() {
            let mut expected = Vec::new();
            match sig.receiver {
                Some(crate::items::Receiver::Mut) => {
                    expected.push(Ty::Mut(Box::new(Ty::Adt(owner.clone()))));
                }
                Some(_) => expected.push(Ty::Adt(owner.clone())),
                None => {}
            }
            expected.extend(sig.params.iter().cloned());
            let (pre, args, _) = arguments(self, &mut call.args, &expected)?;
            return Ok(pre.finish(format!("{owner}${name}({})", args.join(", ")), sig.ret));
        }
        if name == "default" && (own && self.module.is_local(&owner) || owner == "Default") {
            let ty = if owner == "Default" {
                match expect {
                    Some(ty) if !ty.is_unseen() || !matches!(ty, Ty::Opaque(_)) => ty.clone(),
                    _ => {
                        return self.fail(
                            span,
                            "a `Default::default()` whose type the translator does not see",
                            "write it, as in `let count: i32 = Default::default();`",
                        );
                    }
                }
            } else {
                Ty::Adt(owner)
            };
            return self.default_value(&ty, span);
        }
        self.framework_call(&owner, &name, call, expect, span)
    }

    fn default_value(&mut self, ty: &Ty, span: Span) -> R<V> {
        match self.module.default_js(ty, span) {
            Ok(js) => Ok(V::new(js, ty.clone())),
            Err(error) => {
                self.error(error);
                Err(())
            }
        }
    }

    #[allow(clippy::cognitive_complexity, reason = "one arm per framework function")]
    fn framework_call(
        &mut self,
        owner: &str,
        name: &str,
        call: &mut syn::ExprCall,
        expect: Option<&Ty>,
        span: Span,
    ) -> R<V> {
        let int = |kind: IntK| Ty::Int(kind);
        let layout = Ty::Layout;
        let simple = |cx: &mut Self,
                      call: &mut syn::ExprCall,
                      expected: &[Ty],
                      js: &dyn Fn(&[String]) -> String,
                      ty: Ty|
         -> R<V> {
            // These write one of theirs to more than one side.
            let twice = matches!(name, "all" | "symmetric");
            let mut pre = Seq::new();
            let (args, _) = arguments_with(cx, &mut pre, &mut call.args, expected, twice)?;
            Ok(pre.finish(js(&args), ty))
        };
        let node_key = |args: &[String]| format!("String({})", args[0]);
        match (owner, name) {
            ("Node", "label") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str],
                &|a| format!("rn.label({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "label_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, layout.clone()],
                &|a| format!("rn.label({}, {}, {})", node_key(a), a[1], a[2]),
                Ty::Node,
            ),
            ("Node", "button") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str],
                &|a| format!("rn.button({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "button_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, layout.clone()],
                &|a| format!("rn.button({}, {}, {})", node_key(a), a[1], a[2]),
                Ty::Node,
            ),
            ("Node", "text_input") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str],
                &|a| format!("rn.textInput({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "text_input_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, layout.clone()],
                &|a| format!("rn.textInput({}, {}, {})", node_key(a), a[1], a[2]),
                Ty::Node,
            ),
            ("Node", "column") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Node))],
                &|a| format!("rn.column({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "column_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Node)), layout.clone(), Ty::Container],
                &|a| format!("rn.column({}, {}, {}, {})", node_key(a), a[1], a[2], a[3]),
                Ty::Node,
            ),
            ("Node", "row") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Node))],
                &|a| format!("rn.row({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "row_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Node)), layout.clone(), Ty::Container],
                &|a| format!("rn.row({}, {}, {}, {})", node_key(a), a[1], a[2], a[3]),
                Ty::Node,
            ),
            ("Node", "grid") => simple(
                self,
                call,
                &[Ty::Str, Ty::Grid, layout.clone(), Ty::Vec(Box::new(Ty::Node))],
                &|a| format!("rn.grid({}, {}, {}, {})", node_key(a), a[1], a[2], a[3]),
                Ty::Node,
            ),
            ("Node", "virtual_list_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::VirtualList, layout.clone(), Ty::Vec(Box::new(Ty::Node))],
                &|a| format!("rn.virtualList({}, {}, {}, {})", node_key(a), a[1], a[2], a[3]),
                Ty::Node,
            ),
            ("Node", "virtual_list") => simple(
                self,
                call,
                &[Ty::Str, Ty::VirtualList, Ty::Vec(Box::new(Ty::Node))],
                &|a| format!("rn.virtualList({}, {}, rn.layout(), {})", node_key(a), a[1], a[2]),
                Ty::Node,
            ),
            ("Node", "tab_bar") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Str)), USIZE, layout.clone()],
                &|a| format!("rn.tabBar({}, [...{}], {}, {})", node_key(a), a[1], a[2], a[3]),
                Ty::Node,
            ),
            ("Node", "control") => simple(
                self,
                call,
                &[Ty::Str, Ty::Control],
                &|a| format!("rn.control({}, {})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "control_with_layout") => simple(
                self,
                call,
                &[Ty::Str, Ty::Control, layout.clone()],
                &|a| format!("rn.control({}, {}, {})", node_key(a), a[1], a[2]),
                Ty::Node,
            ),
            ("Node", "checkbox") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, Ty::Bool],
                &|a| {
                    format!(
                        "rn.control({}, {{ Checkbox: {{ label: {}, checked: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2]
                    )
                },
                Ty::Node,
            ),
            ("Node", "toggle") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, Ty::Bool],
                &|a| {
                    format!(
                        "rn.control({}, {{ Toggle: {{ label: {}, on: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2]
                    )
                },
                Ty::Node,
            ),
            ("Node", "radio") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str, Ty::Bool],
                &|a| {
                    format!(
                        "rn.control({}, {{ Radio: {{ label: {}, selected: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2]
                    )
                },
                Ty::Node,
            ),
            ("Node", "slider") => simple(
                self,
                call,
                &[Ty::Str, int(IntK::I64), int(IntK::I64), int(IntK::I64)],
                &|a| {
                    format!(
                        "rn.control({}, {{ Slider: {{ value: {}, min: {}, max: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2],
                        a[3]
                    )
                },
                Ty::Node,
            ),
            ("Node", "spinner") => simple(
                self,
                call,
                &[Ty::Str, int(IntK::I64), int(IntK::I64), int(IntK::I64)],
                &|a| {
                    format!(
                        "rn.control({}, {{ Spinner: {{ value: {}, min: {}, max: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2],
                        a[3]
                    )
                },
                Ty::Node,
            ),
            ("Node", "progress") => simple(
                self,
                call,
                &[Ty::Str, Ty::Opt(Box::new(int(IntK::U8)))],
                &|a| {
                    format!("rn.control({}, {{ Progress: {{ percent: {} }} }})", node_key(a), a[1])
                },
                Ty::Node,
            ),
            ("Node", "select") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Str)), Ty::Opt(Box::new(USIZE))],
                &|a| {
                    format!(
                        "rn.control({}, {{ Select: {{ options: [...{}].map(String), selected: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2]
                    )
                },
                Ty::Node,
            ),
            ("Node", "list_box") => simple(
                self,
                call,
                &[Ty::Str, Ty::Vec(Box::new(Ty::Str)), Ty::Opt(Box::new(USIZE))],
                &|a| {
                    format!(
                        "rn.control({}, {{ ListBox: {{ items: [...{}].map(String), selected: {} }} }})",
                        node_key(a),
                        a[1],
                        a[2]
                    )
                },
                Ty::Node,
            ),
            ("Node", "date_picker") => simple(
                self,
                call,
                &[Ty::Str, Ty::Date],
                &|a| format!("rn.control({}, {{ DatePicker: {{ date: {} }} }})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "separator") => simple(
                self,
                call,
                &[Ty::Str],
                &|a| format!("rn.control({}, \"Separator\")", node_key(a)),
                Ty::Node,
            ),
            ("Node", "link") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str],
                &|a| format!("rn.control({}, {{ Link: {{ text: {} }} }})", node_key(a), a[1]),
                Ty::Node,
            ),
            ("Node", "multiline_text") => simple(
                self,
                call,
                &[Ty::Str, Ty::Str],
                &|a| {
                    format!(
                        "rn.control({}, {{ MultilineText: {{ value: {} }} }})",
                        node_key(a),
                        a[1]
                    )
                },
                Ty::Node,
            ),
            ("Node", other) => self.fail(
                span,
                &format!("`Node::{other}`"),
                "drawn, native, and foreign content is not in the subset",
            ),
            ("String", "new") => Ok(V::new("\"\"", Ty::Str)),
            ("String", "from" | "from_str") => {
                simple(self, call, &[Ty::Str], &|a| format!("String({})", a[0]), Ty::Str)
            }
            ("String", "with_capacity") => {
                let (mut pre, ..) = arguments(self, &mut call.args, &[USIZE])?;
                // What the browser has no use for is still computed.
                pre.settle(self);
                Ok(pre.finish("\"\"", Ty::Str))
            }
            ("Vec", "new") => Ok(V::new(
                "[]",
                expect
                    .filter(|ty| matches!(ty, Ty::Vec(_)))
                    .cloned()
                    .unwrap_or_else(|| Ty::Vec(Box::new(Ty::Opaque("_".into())))),
            )),
            ("Vec", "with_capacity") => {
                let (mut pre, ..) = arguments(self, &mut call.args, &[USIZE])?;
                pre.settle(self);
                Ok(pre.finish(
                    "[]",
                    expect
                        .filter(|ty| matches!(ty, Ty::Vec(_)))
                        .cloned()
                        .unwrap_or_else(|| Ty::Vec(Box::new(Ty::Opaque("_".into())))),
                ))
            }
            ("NodeId", "from_key") => {
                simple(self, call, &[Ty::Str], &|a| format!("String({})", a[0]), Ty::NodeId)
            }
            ("LayoutStyle", "new" | "default") => Ok(V::new("rn.layout()", Ty::Layout)),
            ("ColumnStyle" | "RowStyle", "new" | "default") => {
                Ok(V::new("rn.containerStyle()", Ty::Container))
            }
            ("EdgeInsets" | "Margin", "all") => simple(
                self,
                call,
                &[edges(owner).0],
                &|a| format!("rn.insets({0}, {0}, {0}, {0})", a[0]),
                edges(owner).1,
            ),
            ("EdgeInsets" | "Margin", "symmetric") => simple(
                self,
                call,
                &[edges(owner).0, edges(owner).0],
                &|a| format!("rn.insets({0}, {1}, {0}, {1})", a[0], a[1]),
                edges(owner).1,
            ),
            ("EdgeInsets" | "Margin", "logical") => simple(
                self,
                call,
                &[edges(owner).0, edges(owner).0, edges(owner).0, edges(owner).0],
                &|a| format!("rn.insets({}, {}, {}, {})", a[0], a[1], a[2], a[3]),
                edges(owner).1,
            ),
            ("Constraints", "new" | "default") => Ok(V::new(
                "{ min_width: 0, max_width: null, min_height: 0, max_height: null }",
                Ty::Constraints,
            )),
            ("GridStyle", "new") => simple(
                self,
                call,
                &[Ty::Vec(Box::new(Ty::Track))],
                &|a| {
                    format!(
                        "{{ columns: [...{}], rows: [], gap: 0, padding: rn.insets(0, 0, 0, 0) }}",
                        a[0]
                    )
                },
                Ty::Grid,
            ),
            ("GridPlacement", "at") => simple(
                self,
                call,
                &[USIZE, USIZE],
                &|a| format!("{{ row: {}, column: {}, row_span: 1, column_span: 1 }}", a[0], a[1]),
                Ty::Placement,
            ),
            ("Track", "Fixed") => simple(
                self,
                call,
                &[int(IntK::I32)],
                &|a| format!("{{ Fixed: {} }}", a[0]),
                Ty::Track,
            ),
            ("Track", "Fraction") => simple(
                self,
                call,
                &[int(IntK::U16)],
                &|a| format!("{{ Fraction: {} }}", a[0]),
                Ty::Track,
            ),
            ("SizeMode", "Fixed") => simple(
                self,
                call,
                &[int(IntK::U32)],
                &|a| format!("{{ Fixed: {} }}", a[0]),
                Ty::SizeMode,
            ),
            ("ItemExtent", "Fixed" | "Estimated") => simple(
                self,
                call,
                &[int(IntK::U32)],
                &|a| format!("{{ {name}: {} }}", a[0]),
                Ty::Extent,
            ),
            ("VirtualListStyle", "new") => simple(
                self,
                call,
                &[USIZE, Ty::Extent],
                &|a| {
                    format!(
                        "{{ item_count: {}, extent: {}, overscan: 2, axis: \"Vertical\" }}",
                        a[0], a[1]
                    )
                },
                Ty::VirtualList,
            ),
            ("AccessibilityInfo", "new") => {
                simple(self, call, &[Ty::Role], &|a| format!("rn.a11yOf({})", a[0]), Ty::A11y)
            }
            ("VisualStyle", "new" | "default") => Ok(V::new("rn.visual()", Ty::Visual)),
            ("InputInterest", "new" | "default") => Ok(V::new("rn.inputInterest()", Ty::Input)),
            ("Color", "rgb") => simple(
                self,
                call,
                &[int(IntK::U8), int(IntK::U8), int(IntK::U8)],
                &|a| format!("rn.hex({}, {}, {})", a[0], a[1], a[2]),
                Ty::Color,
            ),
            ("Color", "rgba") => simple(
                self,
                call,
                &[int(IntK::U8), int(IntK::U8), int(IntK::U8), int(IntK::U8)],
                &|a| format!("rn.hex({}, {}, {}, {})", a[0], a[1], a[2], a[3]),
                Ty::Color,
            ),
            ("CalendarDate", "new") => simple(
                self,
                call,
                &[int(IntK::I32), int(IntK::U8), int(IntK::U8)],
                &|a| format!("rn.date({}, {}, {})", a[0], a[1], a[2]),
                Ty::Opt(Box::new(Ty::Date)),
            ),
            ("KeyCode", "Character") => simple(
                self,
                call,
                &[Ty::Char],
                &|a| format!("{{ Character: {} }}", a[0]),
                Ty::KeyCode,
            ),
            ("KeyCode", "Function") => simple(
                self,
                call,
                &[int(IntK::U8)],
                &|a| format!("{{ Function: {} }}", a[0]),
                Ty::KeyCode,
            ),
            ("Box" | "Rc" | "Arc", "new") => {
                let (pre, args, types) = arguments(
                    self,
                    &mut call.args,
                    &expect.into_iter().cloned().collect::<Vec<_>>(),
                )?;
                Ok(pre.finish(args.join(""), types.into_iter().next().unwrap_or(Ty::Unit)))
            }
            ("mem", "take") => {
                let Some(argument) = call.args.first_mut() else { return Err(()) };
                let place = self.place(strip_ref(argument))?;
                let ty = place.ty.clone();
                let default = match self.module.default_js(&ty, span) {
                    Ok(js) => js,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let taken = self.temp();
                let mut all = Seq::new();
                let place = all.place(self, place);
                all.statement(format!("const {taken} = {place};"));
                all.statement(format!("{place} = {default};"));
                Ok(all.finish(taken, ty))
            }
            ("mem", "replace") => {
                let mut args = call.args.iter_mut();
                let (Some(target), Some(value)) = (args.next(), args.next()) else {
                    return Err(());
                };
                // `replace(&mut place, value)`: the place, then the value.
                let place = self.place(strip_ref(target))?;
                let ty = place.ty.clone();
                let value = self.expr(value, Some(&ty))?;
                let taken = self.temp();
                let mut all = Seq::new();
                let place = all.place(self, place);
                let value = all.add(self, value);
                let value = all.get(value).to_owned();
                all.statement(format!("const {taken} = {place};"));
                all.statement(format!("{place} = {value};"));
                Ok(all.finish(taken, ty))
            }
            ("mem", "swap") => {
                let mut args = call.args.iter_mut();
                let (Some(a), Some(b)) = (args.next(), args.next()) else { return Err(()) };
                let a = self.place(strip_ref(a))?;
                let b = self.place(strip_ref(b))?;
                let mut all = Seq::new();
                let a = all.place(self, a);
                let b = all.place(self, b);
                all.statement(format!("[{a}, {b}] = [{b}, {a}];"));
                Ok(all.finish("undefined", Ty::Unit))
            }
            ("cmp", "max" | "min") => {
                let (mut pre, _, types) = arguments(self, &mut call.args, &[])?;
                let ty = self.unify(&types[0], &types[1]);
                if !ty.is_numeric() {
                    self.ordered(span, &format!("`cmp::{name}` of"), &ty)?;
                    // Each is read twice below: read once first.
                    pre.settle(self);
                }
                let args = pre.operands().to_vec();
                let js = if ty.is_numeric() {
                    format!("Math.{name}({}, {})", args[0], args[1])
                } else if name == "max" {
                    format!("(rn.cmp({0}, {1}) > 0 ? {0} : {1})", args[0], args[1])
                } else {
                    format!("(rn.cmp({0}, {1}) <= 0 ? {0} : {1})", args[0], args[1])
                };
                Ok(pre.finish(js, ty))
            }
            (kind, "from") if IntK::from_name(kind).is_some() || kind == "f64" || kind == "f32" => {
                let (pre, args, types) = arguments(self, &mut call.args, &[])?;
                let ty = crate::ty::read(&syn::parse_str(kind).map_err(|_| ())?, &|_| false);
                let js = self.converted(&args[0], &types[0], &ty, span)?;
                Ok(pre.finish(js, ty))
            }
            (kind, "try_from") if IntK::from_name(kind).is_some() => {
                let kind = IntK::from_name(kind).unwrap_or(IntK::I32);
                let (pre, args, types) = arguments(self, &mut call.args, &[])?;
                if !matches!(types[0], Ty::Int(_)) {
                    return self.fail(
                        span,
                        &format!("`{}::try_from` of {}", kind.name(), described(&types[0])),
                        "the subset makes an integer of another integer so; give a value from \
                         outside its type first, as in `let id: i64 = item.id;`",
                    );
                }
                Ok(pre.finish(
                    format!("rn.tryFrom({}, {})", args[0], self.kind_js(kind)),
                    Ty::Res(Box::new(Ty::Int(kind)), Box::new(Ty::ParseError)),
                ))
            }
            ("char", "from") => simple(
                self,
                call,
                &[int(IntK::U8)],
                &|a| format!("String.fromCodePoint({})", a[0]),
                Ty::Char,
            ),
            ("char", "from_u32") => simple(
                self,
                call,
                &[int(IntK::U32)],
                &|a| format!("rn.charFromU32({})", a[0]),
                Ty::Opt(Box::new(Ty::Char)),
            ),
            ("IntoIterator", "into_iter") => {
                let list = Ty::iter_over(Ty::Opaque("_".into()));
                let (pre, args, types) = arguments(self, &mut call.args, &[list])?;
                let element = types[0].element().unwrap_or(Ty::Opaque("_".into()));
                Ok(pre.finish(format!("rn.it({})", args[0]), Ty::iter_over(element)))
            }
            ("Into" | "From", "into" | "from") => {
                // `Into::<u32>::into(flag)` names what it makes.
                let named = named_type(&call.func).map(|ty| self.module.read(&ty));
                let (pre, args, types) = arguments(self, &mut call.args, &[])?;
                let to = named.as_ref().or(expect);
                let ty = self.target_type(to, span)?;
                let js = self.converted(&args[0], &types[0], &ty, span)?;
                Ok(pre.finish(js, ty))
            }
            ("IntoChildren", "extend_into") => {
                let mut args = call.args.iter_mut();
                let (Some(children), Some(target)) = (args.next(), args.next()) else {
                    return Err(());
                };
                let children = self.expr(children, None)?;
                let target = self.place(strip_ref(target))?;
                let mut all = Seq::new();
                let children = all.add(self, children);
                let target = all.place(self, target);
                Ok(all.finish_statement(|operands| {
                    format!("rn.extendChildren({target}, {});", operands[children])
                }))
            }
            _ => self.fail(
                span,
                &format!("`{owner}::{name}`"),
                "the subset does not know this function",
            ),
        }
    }

    // ----------------------------------------------------- method calls ----

    pub(crate) fn method_call(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::MethodCall(call) = expr else { return Err(()) };
        let span = call.method.span();
        let method = unraw(&call.method);
        let written = Written::method(call);
        // Methods that change a string in place need its place.
        if matches!(
            method.as_str(),
            "push_str" | "push" | "clear" | "insert_str" | "truncate" | "pop"
        ) && let Ok(place) = self.place_quiet(&mut call.receiver)
            && place.ty == Ty::Str
        {
            let mut all = Seq::new();
            let place = all.place(self, place);
            let (args, _) = arguments_into(self, &mut all, &mut call.args, &[Ty::Str])?;
            let js = match method.as_str() {
                "push_str" | "push" => format!("{place} = {place} + {}", args[0]),
                "clear" => format!("{place} = \"\""),
                "pop" => {
                    let last = self.temp();
                    all.statement(format!("const {last} = [...{place}].pop() ?? null;"));
                    all.statement(format!("if ({last} !== null) {place} = {place}.slice(0, {place}.length - {last}.length);"));
                    return Ok(all.finish(last, Ty::Opt(Box::new(Ty::Char))));
                }
                _ => {
                    return self.fail(
                        span,
                        &format!("`String::{method}`"),
                        "strings are indexed by bytes in Rust",
                    );
                }
            };
            return Ok(all.finish_statement(|_| format!("{js};")));
        }
        if let Some(borrow) = self.borrow_inside(call, &method) {
            return borrow;
        }
        if method == "take" || method == "replace" {
            let place = self.place_quiet(&mut call.receiver);
            if let Ok(place @ V { ty: Ty::Opt(_), .. }) = place {
                let Ty::Opt(inner) = place.ty.clone() else { return Err(()) };
                let mut all = Seq::new();
                let place = all.place(self, place);
                let taken = self.temp();
                if method == "take" {
                    all.statement(format!("const {taken} = {place};"));
                    all.statement(format!("{place} = null;"));
                } else {
                    // The receiver, then the argument, then the swap.
                    let (args, _) =
                        arguments_into(self, &mut all, &mut call.args, &[(*inner).clone()])?;
                    let value = args[0].clone();
                    all.statement(format!("const {taken} = {place};"));
                    all.statement(format!("{place} = {value};"));
                }
                return Ok(all.finish(taken, Ty::Opt(inner)));
            }
        }
        let turbofish: Vec<syn::Type> = call
            .turbofish
            .as_ref()
            .map(|turbofish| {
                turbofish
                    .args
                    .iter()
                    .filter_map(|argument| match argument {
                        syn::GenericArgument::Type(ty) => Some(ty.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        // A module method's receiver: a cell over its place for `&mut
        // self` (L7-F12), so it is read as a place that stays put; the
        // translation of a trial is kept only when it is that.
        let takes_mut = |cx: &Self, ty: &Ty| match ty {
            Ty::Adt(adt) => cx
                .module
                .methods
                .get(&(adt.clone(), method.clone()))
                .is_some_and(|sig| sig.receiver == Some(crate::items::Receiver::Mut)),
            _ => false,
        };
        let any_mut = self.module.methods.iter().any(|((_, name), sig)| {
            *name == method && sig.receiver == Some(crate::items::Receiver::Mut)
        });
        let mut stable = None;
        if any_mut {
            let mut trial = (*call.receiver).clone();
            let errors = self.errors.len();
            match self.stable_place(&mut trial) {
                Ok(place) if takes_mut(self, &place.ty) => {
                    *call.receiver = trial;
                    stable = Some(place);
                }
                _ => self.errors.truncate(errors),
            }
        }
        let receiver = match stable {
            Some(place) => place,
            None => {
                let receiver = self.expr_ref(&mut call.receiver, None)?;
                let sig = match &receiver.ty {
                    Ty::Adt(adt) => self.module.methods.get(&(adt.clone(), method.clone())),
                    _ => None,
                };
                let reads = match sig {
                    Some(sig) => sig.receiver == Some(crate::items::Receiver::Ref),
                    None => ONLY_READ.contains(&method.as_str()),
                };
                if reads { receiver } else { self.own_const(&call.receiver, receiver) }
            }
        };
        let receiver_ty = receiver.ty.clone();
        match &receiver_ty {
            Ty::Adt(adt) => {
                if let Some(sig) = self.module.methods.get(&(adt.clone(), method.clone())).cloned()
                {
                    let mut all = Seq::new();
                    let receiver = match sig.receiver {
                        Some(crate::items::Receiver::Mut) => {
                            if receiver.mutref.is_none() {
                                return self.fail(
                                    span,
                                    &format!("`{adt}::{method}` on this"),
                                    "a `&mut self` method is called on a place",
                                );
                            }
                            let over = Cx::cell(&receiver);
                            receiver.map(|_| over)
                        }
                        Some(crate::items::Receiver::Value) if self.module.copies(&receiver_ty) => {
                            receiver.map(|js| format!("rn.clone({js})"))
                        }
                        _ => receiver,
                    };
                    all.add(self, receiver);
                    arguments_into(self, &mut all, &mut call.args, &sig.params)?;
                    let js = format!("{adt}${method}({})", all.operands().join(", "));
                    return Ok(all.finish(js, sig.ret));
                }
                match method.as_str() {
                    "clone" => Ok(receiver.map(|js| format!("rn.clone({js})"))),
                    "eq" | "ne" => {
                        let mut all = Seq::new();
                        all.add(self, receiver);
                        arguments_into(
                            self,
                            &mut all,
                            &mut call.args,
                            std::slice::from_ref(&receiver_ty),
                        )?;
                        self.compared(span, &written, &receiver_ty)?;
                        let negate = if method == "ne" { "!" } else { "" };
                        let js = format!("{negate}rn.eq({}, {})", all.get(0), all.get(1));
                        Ok(all.finish(js, Ty::Bool))
                    }
                    _ => self.fail(
                        span,
                        &format!("`{adt}::{method}`"),
                        "it is not a method of the client module",
                    ),
                }
            }
            Ty::Effects(_) => self.effect(receiver, &method, &turbofish, call, span),
            _ => self.builtin_method(receiver, &method, &turbofish, call, expect, &written, span),
        }
    }

    /// The methods that borrow the inside of their receiver as a `&mut`:
    /// `as_mut` and `as_deref_mut`, an `Option` of a cell over its place,
    /// and `get_or_insert_with`, the place itself. As a value read from the
    /// place it would be a copy, and a write to it lost (L7-F12). `None`
    /// where `method` is none of them for this receiver.
    fn borrow_inside(&mut self, call: &mut syn::ExprMethodCall, method: &str) -> Option<R<V>> {
        if !matches!(method, "as_mut" | "as_deref_mut" | "get_or_insert_with") {
            return None;
        }
        // On a copy, as in `place_quiet`.
        let errors = self.errors.len();
        let mut attempt = (*call.receiver).clone();
        let place = self.stable_place(&mut attempt);
        self.errors.truncate(errors);
        let place = place.ok()?;
        let inner = match &place.ty {
            Ty::Opt(inner) if !matches!(**inner, Ty::Mut(_)) => (**inner).clone(),
            Ty::Opt(_) | Ty::Res(..) | Ty::Iter(..) => return None,
            Ty::Adt(name) if self.module.methods.contains_key(&(name.clone(), method.into())) => {
                return None;
            }
            // A `Box` is what it holds.
            _ if method == "as_mut" => {
                *call.receiver = attempt;
                return Some(Ok(place));
            }
            _ => return None,
        };
        *call.receiver = attempt;
        let mut all = Seq::new();
        let place = all.place(self, place);
        if method == "get_or_insert_with" {
            let make = closure_arg(self, call.args.first_mut()?, &[]);
            return Some(make.map(|make| {
                self.meet(&inner, &result_of(&make.ty));
                let make = all.operand(self, make);
                all.statement(format!("if ({place} === null) {place} = {}();", make.js));
                all.finish(place.clone(), inner).borrowing(place)
            }));
        }
        let held = Cx::cell(&V::borrow(place.clone(), inner.clone()));
        let held = format!("({place} === null ? null : {held})");
        Some(Ok(all.finish(held, Ty::Opt(Box::new(Ty::Mut(Box::new(inner)))))))
    }

    /// A place, without reporting when it is not one.
    fn place_quiet(&mut self, expr: &mut syn::Expr) -> R<V> {
        // On a copy: translating rewrites the Rust (`rt::*`), and a failed
        // attempt is translated again by the caller.
        let errors = self.errors.len();
        let mut attempt = expr.clone();
        let result = self.place(&mut attempt);
        self.errors.truncate(errors);
        if result.is_ok() {
            *expr = attempt;
        }
        result
    }

    fn effect(
        &mut self,
        fx: V,
        method: &str,
        turbofish: &[syn::Type],
        call: &mut syn::ExprMethodCall,
        span: Span,
    ) -> R<V> {
        let message = self.module.message.clone();
        let (expected, js_args): (Vec<Ty>, fn(&[String], &str) -> String) = match method {
            "call" => {
                let Some(function) = turbofish.first() else {
                    return self.fail(
                        span,
                        "`fx.call` without the function",
                        "write `fx.call::<F>(input, reply)`",
                    );
                };
                let syn::Type::Path(path) = function else { return Err(()) };
                self.server_fns.push(path.path.clone());
                let name = crate::ty::written(&path.path);
                let mut all = Seq::new();
                all.add(self, fx);
                arguments_into(
                    self,
                    &mut all,
                    &mut call.args,
                    &[
                        Ty::Opaque("Input".into()),
                        Ty::Res(Box::new(Ty::Opaque("Output".into())), Box::new(Ty::ServerFnError)),
                    ],
                )?;
                return Ok(all.finish_statement(|a| {
                    format!("{}.call(fns[{}], {}, {});", a[0], string(&name), a[1], a[2])
                }));
            }
            "after" => (vec![Ty::Int(IntK::U64), message.clone()], |a, fx| {
                format!("{fx}.after({}, {})", a[0], a[1])
            }),
            "navigate" => (vec![Ty::Str], |a, fx| format!("{fx}.navigate(String({}))", a[0])),
            "back" => (vec![], |_, fx| format!("{fx}.back()")),
            "focus" => (vec![Ty::Str], |a, fx| format!("{fx}.focus(String({}))", a[0])),
            "copy" => (vec![Ty::Str], |a, fx| format!("{fx}.copy(String({}))", a[0])),
            "store" => (
                vec![
                    Ty::Str,
                    Ty::Opaque("_".into()),
                    Ty::Fn(Vec::new(), Box::new(message.clone())),
                ],
                |a, fx| format!("{fx}.store(String({}), rn.clone({}), {})", a[0], a[1], a[2]),
            ),
            "load" => (vec![Ty::Str, Ty::Fn(Vec::new(), Box::new(message.clone()))], |a, fx| {
                format!("{fx}.load(String({}), {})", a[0], a[1])
            }),
            "notify" => (vec![Ty::Str, Ty::Str], |a, fx| {
                format!("{fx}.notify(String({}), String({}))", a[0], a[1])
            }),
            "publish" => (vec![Ty::Str, Ty::Opaque("_".into())], |a, fx| {
                format!("{fx}.publish(String({}), rn.clone({}))", a[0], a[1])
            }),
            "subscribe" => {
                (vec![Ty::Str, Ty::Fn(Vec::new(), Box::new(message.clone()))], |a, fx| {
                    format!("{fx}.subscribe(String({}), {})", a[0], a[1])
                })
            }
            "download" => (vec![Ty::Str, Ty::Str], |a, fx| {
                format!("{fx}.download(String({}), String({}))", a[0], a[1])
            }),
            "js" => (
                vec![
                    Ty::Str,
                    Ty::Str,
                    Ty::Opaque("Value".into()),
                    Ty::Fn(Vec::new(), Box::new(message.clone())),
                ],
                |a, fx| format!("{fx}.js(String({}), String({}), {}, {})", a[0], a[1], a[2], a[3]),
            ),
            other => {
                if let Some((extra, expected)) = capability_signature(other, &message) {
                    let mut all = Seq::new();
                    all.add(self, fx);
                    arguments_once(self, &mut all, &mut call.args, &expected)?;
                    return Ok(all.finish_statement(|a| {
                        let mut args = a[1..].to_vec();
                        // Values crossing to the runtime are copies, as in Rust.
                        if (other == "db_put" || other == "worker")
                            && let Some(value) = args.get_mut(if other == "db_put" { 2 } else { 1 })
                        {
                            *value = format!("rn.clone({value})");
                        }
                        format!("{}.{extra}({});", a[0], args.join(", "))
                    }));
                }
                return self.fail(span, &format!("`fx.{other}`"), "no such effect");
            }
        };
        let mut all = Seq::new();
        all.add(self, fx);
        arguments_once(self, &mut all, &mut call.args, &expected)?;
        Ok(all.finish_statement(|a| format!("{};", js_args(&a[1..], &a[0]))))
    }

    #[allow(clippy::cognitive_complexity, reason = "one table per receiver type")]
    #[allow(clippy::too_many_arguments, reason = "a method's receiver, name, and call site")]
    fn builtin_method(
        &mut self,
        receiver: V,
        method: &str,
        turbofish: &[syn::Type],
        call: &mut syn::ExprMethodCall,
        expect: Option<&Ty>,
        written: &Written,
        span: Span,
    ) -> R<V> {
        let ty = receiver.ty.clone();
        let mut all = Seq::new();
        // The receiver is read first, and once: a by-value one into a
        // constant, so arguments read after it cannot change it.
        // One that is `Copy` too, where it is taken whole.
        let taken = match &ty {
            Ty::Array(_) => matches!(method, "into_iter" | "map" | "into"),
            Ty::Opt(_) | Ty::Res(..) => !call.args.is_empty(),
            _ => false,
        };
        let receiver = if ty.is_primitive() {
            all.add_const(self, receiver)
        } else if taken && self.module.is_copy(&ty) && reads_place(&call.receiver) {
            let own = self.module.copies(&ty);
            let receiver =
                if own { receiver.map(|js| format!("rn.clone({js})")) } else { receiver };
            all.add_const(self, receiver)
        } else {
            all.add_once(self, receiver)
        };
        let r = paren(all.get(receiver));
        let unknown = |cx: &mut Self, ty: &Ty| -> R<V> {
            cx.fail(span, &format!("`.{method}()` on {ty}"), "the subset does not know this method")
        };
        macro_rules! args {
            ($($ty:expr),*) => {{
                let expected = [$($ty),*];
                let (args, types) = arguments_once(self, &mut all, &mut call.args, &expected)?;
                (args, types)
            }};
        }
        macro_rules! done {
            ($js:expr, $ty:expr) => {
                return Ok(all.finish($js, $ty))
            };
        }
        // Methods every value has.
        match method {
            "clone" | "to_owned" | "cloned" | "copied"
                if !matches!(ty, Ty::Iter(..) | Ty::Opt(_)) =>
            {
                if ty.is_primitive() {
                    done!(r, ty);
                }
                done!(format!("rn.clone({r})"), ty);
            }
            "as_str" | "as_ref" | "borrow" | "as_deref"
                if !matches!(ty, Ty::Opt(_) | Ty::Res(..)) =>
            {
                done!(r, ty);
            }
            "into" => {
                let target = self.target_type(expect, span)?;
                let js = self.converted(&r, &ty, &target, span)?;
                done!(js, target);
            }
            "to_string" => {
                self.learned(&ty, span)?;
                let js = match &ty {
                    Ty::Str | Ty::Char | Ty::NodeId => r.clone(),
                    Ty::Int(_) => format!("String({r})"),
                    Ty::Float(kind) => format!("rn.float({r}, {})", self.float_js(*kind)),
                    Ty::Bool => format!("String({r})"),
                    Ty::ServerFnError | Ty::ParseError | Ty::CapabilityError => {
                        format!("rn.errorText({r})")
                    }
                    Ty::Date => format!("rn.dateText({r})"),
                    Ty::Opaque(_) => format!("rn.display({r}, \"any\")"),
                    other => {
                        return self.fail(
                            span,
                            &format!("`.to_string()` on {other}"),
                            "it has no `Display` the subset knows",
                        );
                    }
                };
                done!(js, Ty::Str);
            }
            "eq" | "ne" if matches!(ty, Ty::Iter(..)) => {
                return self.fail(
                    span,
                    &format!("`.{method}()` of an iterator"),
                    "collect both, and compare the vectors with `==`",
                );
            }
            "eq" | "ne" => {
                let (args, types) = args!(ty.clone());
                let ty = self.unify(&ty, &types[0]);
                self.compared(span, written, &ty)?;
                let js = if ty.is_primitive() {
                    format!("({r} === {})", args[0])
                } else {
                    format!("rn.eq({r}, {})", args[0])
                };
                done!(if method == "ne" { format!("!{js}") } else { js }, Ty::Bool);
            }
            "partial_cmp" if matches!(ty, Ty::Float(_)) => {
                return self.unordered(span, "`.partial_cmp()` on", &ty);
            }
            "cmp" | "partial_cmp" if ty.is_numeric() || ty == Ty::Str || ty == Ty::Char => {
                let (args, _) = args!(ty.clone());
                done!(format!("rn.cmp({r}, {})", args[0]), Ty::Opaque("Ordering".into()));
            }
            _ => {}
        }
        match ty.clone() {
            Ty::Str => match method {
                "len" => done!(format!("rn.utf8len({r})"), USIZE),
                "is_empty" => done!(format!("({r} === \"\")"), Ty::Bool),
                "trim" => done!(format!("rn.trim({r})"), Ty::Str),
                "trim_start" => done!(format!("rn.trimStart({r})"), Ty::Str),
                "trim_end" => done!(format!("rn.trimEnd({r})"), Ty::Str),
                "to_uppercase" => done!(format!("{r}.toUpperCase()"), Ty::Str),
                "to_lowercase" => done!(format!("{r}.toLowerCase()"), Ty::Str),
                "to_ascii_uppercase" => done!(format!("rn.asciiUpper({r})"), Ty::Str),
                "to_ascii_lowercase" => done!(format!("rn.asciiLower({r})"), Ty::Str),
                "contains" | "starts_with" | "ends_with" => {
                    let args = self.pattern_first(&mut all, method, call, span)?;
                    let js = match method {
                        "contains" => "includes",
                        "starts_with" => "startsWith",
                        _ => "endsWith",
                    };
                    done!(format!("{r}.{js}({})", args[0]), Ty::Bool);
                }
                "eq_ignore_ascii_case" => {
                    let (args, _) = args!(Ty::Str);
                    done!(format!("(rn.asciiLower({r}) === rn.asciiLower({}))", args[0]), Ty::Bool);
                }
                "replace" => {
                    let args = self.pattern_first(&mut all, method, call, span)?;
                    done!(format!("rn.replaceAll({r}, {}, {})", args[0], args[1]), Ty::Str);
                }
                "repeat" => {
                    let (args, _) = args!(USIZE);
                    done!(format!("{r}.repeat({})", args[0]), Ty::Str);
                }
                "split" => {
                    let args = self.pattern_first(&mut all, method, call, span)?;
                    done!(format!("rn.it(rn.split({r}, {}))", args[0]), Ty::iter_over(Ty::Str));
                }
                "split_whitespace" => done!(format!("rn.it(rn.splitWhitespace({r}))"), Ty::iter_over(Ty::Str)),
                "lines" => done!(format!("rn.it(rn.lines({r}))"), Ty::iter_over(Ty::Str)),
                "chars" => done!(format!("rn.it([...{r}])"), Ty::iter_over(Ty::Char)),
                "parse" => {
                    let target = turbofish.first().map(|ty| self.module.read(ty)).or_else(|| match expect {
                        Some(Ty::Res(ok, _)) => Some((**ok).clone()),
                        _ => None,
                    });
                    let js = match &target {
                        Some(Ty::Int(kind)) => {
                            // A 64-bit value beyond 2^53 is an overflow in
                            // both languages (L7-F12). Borrowed, as
                            // `str::parse` does: the text may be a field.
                            let text = &call.receiver;
                            *call.receiver = syn::parse_quote_spanned!(call.method.span()=> &#text);
                            checked_receiver(call);
                            format!("rn.parseInt_({r}, {})", self.kind_js(*kind))
                        }
                        Some(Ty::Float(kind)) => format!("rn.parseFloat_({r}, {})", self.float_js(*kind)),
                        Some(Ty::Bool) => format!("rn.parseBool({r})"),
                        _ => return self.fail(span, "`.parse()` without its type", "write `.parse::<i32>()` (numbers and `bool`)"),
                    };
                    done!(js, Ty::Res(Box::new(target.unwrap_or(Ty::Unit)), Box::new(Ty::ParseError)));
                }
                _ => unknown(self, &ty),
            },
            Ty::Char => match method {
                "is_whitespace" => done!(format!("rn.isWhitespace({r})"), Ty::Bool),
                "is_alphabetic" => done!(format!("rn.isAlphabetic({r})"), Ty::Bool),
                "is_numeric" => done!(format!("rn.isNumeric({r})"), Ty::Bool),
                "is_alphanumeric" => done!(format!("rn.isAlphanumeric({r})"), Ty::Bool),
                "is_uppercase" => done!(format!("/^\\p{{Uppercase}}$/u.test({r})"), Ty::Bool),
                "is_lowercase" => done!(format!("/^\\p{{Lowercase}}$/u.test({r})"), Ty::Bool),
                "is_ascii_digit" => done!(format!("/^[0-9]$/.test({r})"), Ty::Bool),
                "is_ascii_alphabetic" => done!(format!("/^[A-Za-z]$/.test({r})"), Ty::Bool),
                "is_ascii_uppercase" => done!(format!("/^[A-Z]$/.test({r})"), Ty::Bool),
                "is_ascii_lowercase" => done!(format!("/^[a-z]$/.test({r})"), Ty::Bool),
                "is_ascii_punctuation" => done!(format!("/^[!-/:-@\\[-`{{-~]$/.test({r})"), Ty::Bool),
                "to_ascii_uppercase" => done!(format!("rn.asciiUpper({r})"), Ty::Char),
                "to_ascii_lowercase" => done!(format!("rn.asciiLower({r})"), Ty::Char),
                "to_digit" => {
                    let (args, _) = args!(Ty::Int(IntK::U32));
                    done!(format!("rn.toDigit({r}, {})", args[0]), Ty::Opt(Box::new(Ty::Int(IntK::U32))));
                }
                "len_utf8" => done!(format!("rn.utf8len({r})"), USIZE),
                _ => unknown(self, &ty),
            },
            Ty::Int(kind) => {
                let k = self.kind_js(kind);
                match method {
                    "abs" => {
                        checked_receiver(call);
                        done!(format!("rn.neg({r} < 0 ? {r} : -{r}, {k})"), Ty::Int(kind));
                    }
                    "pow" => {
                        let (args, _) = args!(Ty::Int(IntK::U32));
                        checked_receiver(call);
                        done!(format!("rn.pow({r}, {}, {k})", args[0]), Ty::Int(kind));
                    }
                    "min" | "max" => {
                        let (args, _) = args!(Ty::Int(kind));
                        done!(format!("Math.{method}({r}, {})", args[0]), Ty::Int(kind));
                    }
                    "clamp" => {
                        let (args, _) = args!(Ty::Int(kind), Ty::Int(kind));
                        done!(format!("rn.clamp({r}, {}, {}, false)", args[0], args[1]), Ty::Int(kind));
                    }
                    "signum" => done!(format!("Math.sign({r})"), Ty::Int(kind)),
                    "is_positive" => done!(format!("({r} > 0)"), Ty::Bool),
                    "is_negative" => done!(format!("({r} < 0)"), Ty::Bool),
                    "checked_add" | "checked_sub" | "checked_mul" | "checked_div" | "checked_rem" => {
                        let (args, _) = args!(Ty::Int(kind));
                        if matches!(method, "checked_add" | "checked_sub" | "checked_mul") {
                            checked_receiver(call);
                        }
                        let operation = method.strip_prefix("checked_").unwrap_or(method);
                        done!(format!("rn.checked(\"{operation}\", {r}, {}, {k})", args[0]), Ty::Opt(Box::new(Ty::Int(kind))));
                    }
                    "saturating_add" | "saturating_sub" | "saturating_mul" => {
                        let (args, _) = args!(Ty::Int(kind));
                        checked_receiver(call);
                        let operation = method.strip_prefix("saturating_").unwrap_or(method);
                        done!(format!("rn.saturating(\"{operation}\", {r}, {}, {k})", args[0]), Ty::Int(kind));
                    }
                    "rem_euclid" => {
                        let (args, _) = args!(Ty::Int(kind));
                        done!(format!("rn.remEuclid({r}, {}, {k})", args[0]), Ty::Int(kind));
                    }
                    "abs_diff" => {
                        let (args, _) = args!(Ty::Int(kind));
                        let unsigned = match self.resolve(kind) {
                            IntK::I8 => IntK::U8,
                            IntK::I16 => IntK::U16,
                            IntK::I32 => IntK::U32,
                            IntK::I64 => IntK::U64,
                            IntK::Isize => IntK::Usize,
                            other => other,
                        };
                        let k = self.kind_js(unsigned);
                        checked_receiver(call);
                        done!(format!("rn.absDiff({r}, {}, {k})", args[0]), Ty::Int(unsigned));
                    }
                    "is_power_of_two" => done!(format!("rn.isPowerOfTwo({r})"), Ty::Bool),
                    _ => unknown(self, &ty),
                }
            }
            Ty::Float(kind) => {
                let wrap = |cx: &Self, js: String| cx.round(&js, kind);
                let unary = |name: &str| -> Option<&'static str> {
                    Some(match name {
                        "abs" => "Math.abs",
                        "floor" => "Math.floor",
                        "ceil" => "Math.ceil",
                        "trunc" => "Math.trunc",
                        "sqrt" => "Math.sqrt",
                        "sin" => "Math.sin",
                        "cos" => "Math.cos",
                        "tan" => "Math.tan",
                        "asin" => "Math.asin",
                        "acos" => "Math.acos",
                        "atan" => "Math.atan",
                        "exp" => "Math.exp",
                        "ln" => "Math.log",
                        "log10" => "Math.log10",
                        "log2" => "Math.log2",
                        "cbrt" => "Math.cbrt",
                        "round" => "rn.round",
                        "signum" => "rn.signum",
                        "fract" => "rn.fract",
                        _ => return None,
                    })
                };
                if let Some(function) = unary(method) {
                    done!(wrap(self, format!("{function}({r})")), Ty::Float(kind));
                }
                match method {
                    "powi" | "powf" | "min" | "max" | "atan2" | "hypot" => {
                        let expected = if method == "powi" { Ty::Int(IntK::I32) } else { Ty::Float(kind) };
                        let (args, _) = args!(expected);
                        let function = match method {
                            "powi" | "powf" => "Math.pow",
                            "min" => "rn.fmin",
                            "max" => "rn.fmax",
                            "atan2" => "Math.atan2",
                            _ => "Math.hypot",
                        };
                        let mut js = format!("{function}({r}, {})", args[0]);
                        if method == "powf" {
                            // Of 1 any power is 1, and of -1 an endless one:
                            // NaN in JavaScript.
                            let one = format!("({r} === 1 || {r} === -1 && Math.abs({}) === Infinity)", args[0]);
                            js = format!("({one} ? 1 : {js})");
                        }
                        done!(wrap(self, js), Ty::Float(kind));
                    }
                    "clamp" => {
                        let (args, _) = args!(Ty::Float(kind), Ty::Float(kind));
                        done!(format!("rn.clamp({r}, {}, {}, true)", args[0], args[1]), Ty::Float(kind));
                    }
                    "is_nan" => done!(format!("Number.isNaN({r})"), Ty::Bool),
                    "is_finite" => done!(format!("Number.isFinite({r})"), Ty::Bool),
                    "is_infinite" => done!(format!("(Math.abs({r}) === Infinity)"), Ty::Bool),
                    "is_sign_negative" => done!(format!("({r} < 0 || Object.is({r}, -0))"), Ty::Bool),
                    // By a factor that is itself of the type, as in Rust.
                    "to_degrees" | "to_radians" => {
                        let degrees = method == "to_degrees";
                        let factor = if degrees { "180 / Math.PI" } else { "Math.PI / 180" };
                        let factor = wrap(self, factor.to_owned());
                        done!(wrap(self, format!("({r} * ({factor}))")), Ty::Float(kind));
                    }
                    _ => unknown(self, &ty),
                }
            }
            Ty::Bool => match method {
                "then_some" => {
                    let (args, types) = args!(Ty::Opaque("_".into()));
                    done!(format!("({r} ? {} : null)", args[0]), Ty::Opt(Box::new(types[0].clone())));
                }
                _ => unknown(self, &ty),
            },
            Ty::NodeId => match method {
                "local_key" => done!(r, Ty::Opt(Box::new(Ty::Str))),
                _ => unknown(self, &ty),
            },
            Ty::Pointer => match method {
                "pointer_id" => done!(format!("{r}.pointer_id"), Ty::Int(IntK::U32)),
                "kind" => done!(format!("{r}.kind"), Ty::PointerKind),
                "position" => done!(format!("{r}.position"), Ty::Point),
                "button" => done!(format!("{r}.button"), Ty::Opt(Box::new(Ty::PointerButton))),
                "buttons" => done!(format!("{r}.buttons"), Ty::PointerButtons),
                "modifiers" => done!(format!("{r}.modifiers"), Ty::Modifiers),
                "pressure" => done!(format!("{r}.pressure"), Ty::Opt(Box::new(Ty::Float(FloatK::F32)))),
                "region" => done!(format!("{r}.region"), Ty::Opt(Box::new(Ty::Int(IntK::U32)))),
                "tilt" => done!(
                    format!("{r}.tilt"),
                    Ty::Opt(Box::new(Ty::Tuple(vec![Ty::Float(FloatK::F32), Ty::Float(FloatK::F32)])))
                ),
                "roll" => done!(format!("{r}.roll"), Ty::Opt(Box::new(Ty::Float(FloatK::F32)))),
                "hover_distance" => done!(format!("{r}.hover"), Ty::Opt(Box::new(Ty::Float(FloatK::F32)))),
                "coalesced" => done!(format!("{r}.coalesced"), Ty::Vec(Box::new(Ty::Pointer))),
                "predicted" => done!(format!("{r}.predicted"), Ty::Vec(Box::new(Ty::Pointer))),
                _ => unknown(self, &ty),
            },
            Ty::PointerButtons => match method {
                "contains" => {
                    let (args, _) = args!(Ty::PointerButton);
                    done!(format!("rn.hasButton({r}, {})", args[0]), Ty::Bool);
                }
                "is_empty" => done!(format!("({r} === 0)"), Ty::Bool),
                _ => unknown(self, &ty),
            },
            Ty::Date => match method {
                "year" => done!(format!("{r}.year"), Ty::Int(IntK::I32)),
                "month" | "day" => done!(format!("{r}.{method}"), Ty::Int(IntK::U8)),
                _ => unknown(self, &ty),
            },
            Ty::ServerFnError | Ty::ParseError | Ty::CapabilityError => unknown(self, &ty),
            Ty::Opt(inner) => {
                let inner = *inner;
                match method {
                    "is_some" => done!(format!("({r} !== null)"), Ty::Bool),
                    "is_none" => done!(format!("({r} === null)"), Ty::Bool),
                    "unwrap" => done!(format!("rn.unwrap({r})"), inner),
                    "expect" => {
                        let (args, _) = args!(Ty::Str);
                        done!(format!("rn.unwrap({r}, {})", args[0]), inner);
                    }
                    "unwrap_or" => {
                        let (args, _) = args!(inner.clone());
                        done!(format!("rn.or({r}, {})", args[0]), inner);
                    }
                    "unwrap_or_default" => {
                        let default = match self.module.default_js(&inner, span) {
                            Ok(js) => js,
                            Err(error) => {
                                self.error(error);
                                return Err(());
                            }
                        };
                        done!(format!("rn.or({r}, {default})"), inner);
                    }
                    "unwrap_or_else" => {
                        let Some(argument) = call.args.first_mut() else { return Err(()) };
                        let make = closure_arg(self, argument, &[])?;
                        self.meet(&inner, &result_of(&make.ty));
                        let make = all.operand(self, make);
                        done!(format!("rn.orElse({r}, {})", make.js), inner);
                    }
                    "map" | "and_then" | "filter" | "is_some_and" | "is_none_or" | "map_or" | "map_or_else" | "ok_or" | "ok_or_else" | "or" | "or_else" | "xor" | "zip" => {
                        self.option_combinator(all, &r, inner, method, call, span)
                    }
                    "as_mut" | "as_deref_mut" if !matches!(inner, Ty::Mut(_)) => {
                        unknown(self, &Ty::Opt(Box::new(inner)))
                    }
                    "copied" | "cloned" => {
                        // Of a `&mut`: the value its cell reads (L7-F12).
                        let (value, inner) = match inner {
                            Ty::Mut(lent) => (format!("({r} === null ? null : {r}.$v)"), *lent),
                            inner => (r, inner),
                        };
                        let js = if inner.is_primitive() { value } else { format!("rn.clone({value})") };
                        done!(js, Ty::Opt(Box::new(inner)));
                    }
                    "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" => {
                        done!(r, Ty::Opt(Box::new(inner)));
                    }
                    "iter" | "into_iter" => done!(format!("rn.it({r} === null ? [] : [{r}])"), Ty::iter_over(inner)),
                    _ => unknown(self, &Ty::Opt(Box::new(inner))),
                }
            }
            Ty::Res(ok, err) => {
                let (ok, err) = (*ok, *err);
                match method {
                    "is_ok" => done!(format!("(\"Ok\" in {r})"), Ty::Bool),
                    "is_err" => done!(format!("(\"Err\" in {r})"), Ty::Bool),
                    "ok" => done!(format!("(\"Ok\" in {r} ? {r}.Ok : null)"), Ty::Opt(Box::new(ok))),
                    "err" => done!(format!("(\"Err\" in {r} ? {r}.Err : null)"), Ty::Opt(Box::new(err))),
                    // The panic shows the error's `Debug` (L7-F12).
                    "unwrap" | "expect" => {
                        let Some(debug) = error_debug(self, &err) else {
                            return self.fail(
                                span,
                                &format!("`.{method}()` of a `Result` whose error is a {err}"),
                                "its panic message writes the error with `{:?}`, which the subset does not write for this type; match on the `Result`",
                            );
                        };
                        let what = if method == "expect" { args!(Ty::Str).0.remove(0) } else { "null".to_owned() };
                        done!(format!("rn.unwrapOk({r}, {what}, {debug})"), ok);
                    }
                    "unwrap_or" => {
                        let (args, _) = args!(ok.clone());
                        done!(format!("(\"Ok\" in {r} ? {r}.Ok : {})", args[0]), ok);
                    }
                    "unwrap_or_default" => {
                        let default = match self.module.default_js(&ok, span) {
                            Ok(js) => js,
                            Err(error) => {
                                self.error(error);
                                return Err(());
                            }
                        };
                        done!(format!("(\"Ok\" in {r} ? {r}.Ok : {default})"), ok);
                    }
                    "unwrap_or_else" => {
                        let Some(argument) = call.args.first_mut() else { return Err(()) };
                        let make = closure_arg(self, argument, &[err])?;
                        self.meet(&ok, &result_of(&make.ty));
                        let make = all.operand(self, make);
                        done!(format!("(\"Ok\" in {r} ? {r}.Ok : {}({r}.Err))", make.js), ok);
                    }
                    "map" | "map_err" | "and_then" | "is_ok_and" | "is_err_and" => {
                        let Some(argument) = call.args.first_mut() else { return Err(()) };
                        let parameter = if method == "map_err" || method == "is_err_and" { err.clone() } else { ok.clone() };
                        let function = closure_arg(self, argument, &[parameter])?;
                        let function = all.operand(self, function);
                        let out = result_of(&function.ty);
                        let f = function.js;
                        match method {
                            "map" => done!(format!("(\"Ok\" in {r} ? {{ Ok: {f}({r}.Ok) }} : {r})"), Ty::Res(Box::new(out), Box::new(err))),
                            "map_err" => done!(format!("(\"Err\" in {r} ? {{ Err: {f}({r}.Err) }} : {r})"), Ty::Res(Box::new(ok), Box::new(out))),
                            "and_then" => done!(format!("(\"Ok\" in {r} ? {f}({r}.Ok) : {r})"), out),
                            "is_ok_and" => done!(format!("(\"Ok\" in {r} && {f}({r}.Ok))"), Ty::Bool),
                            _ => done!(format!("(\"Err\" in {r} && {f}({r}.Err))"), Ty::Bool),
                        }
                    }
                    _ => unknown(self, &Ty::Res(Box::new(ok), Box::new(err))),
                }
            }
            // The browser has one list for both, and the array's `map` gives
            // an array: made here, as Rust makes it.
            Ty::Array(element) if method == "map" => {
                let mapped = self.iter_method(all, &r, *element, false, method, turbofish, call, expect, span)?;
                let item = mapped.ty.element().unwrap_or(Ty::Opaque("_".into()));
                Ok(mapped.map(|js| format!("{js}.collect()")).typed(Ty::Array(Box::new(item))))
            }
            Ty::Vec(element) | Ty::Array(element) => self.vec_method(all, &r, *element, method, call, written, span),
            Ty::Iter(element, pulls) => self.iter_method(all, &r, *element, pulls, method, turbofish, call, expect, span),
            Ty::Tuple(_) => unknown(self, &ty),
            Ty::Node => self.node_method(all, &r, method, call, span),
            Ty::Layout | Ty::Container | Ty::Grid | Ty::Constraints | Ty::VirtualList | Ty::A11y | Ty::Visual | Ty::Placement | Ty::Input => {
                self.builder_method(all, &r, &ty, method, call, span)
            }
            Ty::Opaque(_) => self.fail(span, &format!("`.{method}()` on data from outside the module"), "the subset cannot see its type; bind it with a type annotation or declare the type in the client module"),
            other => unknown(self, &other),
        }
    }

    /// The type an `into` makes, which only what it is written for says.
    fn target_type(&mut self, expect: Option<&Ty>, span: Span) -> R<Ty> {
        match expect {
            Some(ty) if !matches!(ty, Ty::Opaque(name) if name == "_") => Ok(ty.clone()),
            _ => self.fail(
                span,
                "an `into` whose type the translator does not see",
                "write the type, as in `let text: String = name.into();` or `u32::from(flag)`",
            ),
        }
    }

    /// `value`, a `from`, as the `to` that its `From` makes of it.
    fn converted(&mut self, value: &str, from: &Ty, to: &Ty, span: Span) -> R<String> {
        Ok(match (from, to) {
            (Ty::Str | Ty::Char | Ty::Opaque(_), Ty::Str) => format!("String({value})"),
            (Ty::Int(_), Ty::Int(kind)) => {
                format!("rn.castInt({value}, {}, \"int\")", self.kind_js(*kind))
            }
            (Ty::Bool, Ty::Int(kind)) => {
                format!("rn.castInt({value}, {}, \"bool\")", self.kind_js(*kind))
            }
            (Ty::Char, Ty::Int(kind)) => {
                format!("rn.castInt({value}, {}, \"char\")", self.kind_js(*kind))
            }
            (Ty::Int(_) | Ty::Float(_) | Ty::Bool, Ty::Float(kind)) => {
                self.round(&format!("Number({value})"), *kind)
            }
            (Ty::Int(kind), Ty::Char) => {
                self.unify_int(*kind, IntK::U8);
                format!("String.fromCodePoint({value})")
            }
            // `Some` of it, which is it.
            (from, Ty::Opt(inner)) if !matches!(from, Ty::Opt(_)) => {
                if !self.is_one(from, inner) {
                    return self.no_conversion(from, to, span);
                }
                value.to_owned()
            }
            (Ty::Int(_) | Ty::Float(_) | Ty::Str | Ty::Bool, Ty::Opaque(name))
                if name == "Value" =>
            {
                value.to_owned()
            }
            _ if self.is_one(from, to) => value.to_owned(),
            _ => return self.no_conversion(from, to, span),
        })
    }

    fn no_conversion(&mut self, from: &Ty, to: &Ty, span: Span) -> R<String> {
        self.fail(
            span,
            &format!("`into` from {} to {}", described(from), described(to)),
            "the subset does not know this conversion; build the value, or give one from outside \
             its type first, as in `let id: u32 = item.id;`",
        )
    }

    /// Whether the two are one type; an array is a `Vec` in the browser.
    fn is_one(&mut self, from: &Ty, to: &Ty) -> bool {
        match (from, to) {
            (Ty::Int(x), Ty::Int(y)) => self.unify_int(*x, *y),
            (Ty::Float(_), Ty::Float(_)) => {
                self.meet(to, from);
                true
            }
            (Ty::Vec(x) | Ty::Array(x), Ty::Vec(y))
            | (Ty::Array(x), Ty::Array(y))
            | (Ty::Opt(x), Ty::Opt(y)) => {
                matches!((&**x, &**y), (Ty::Opaque(name), _) | (_, Ty::Opaque(name)) if name == "_")
                    || self.is_one(x, y)
            }
            (Ty::Tuple(x), Ty::Tuple(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| self.is_one(x, y))
            }
            (from, to) => from == to,
        }
    }

    /// The arguments of a method of text that is told first what to look
    /// for: a text or a character. The browser takes anything else there,
    /// a function or an array, for the text it would be written as.
    fn pattern_first(
        &mut self,
        all: &mut Seq,
        method: &str,
        call: &mut syn::ExprMethodCall,
        span: Span,
    ) -> R<Vec<String>> {
        let instead = match method {
            "contains" => "ask each character, as in `text.chars().any(|c| c.is_ascii_digit())`",
            "starts_with" => {
                "ask the first character, as in `text.chars().take(1).any(|c| c.is_ascii_digit())`"
            }
            "ends_with" => {
                "ask the last character, as in `text.chars().last().is_some_and(|c| c.is_ascii_digit())`"
            }
            "split" => "make the separators one first, as in `text.replace(';', \",\").split(',')`",
            _ => "write it once for each",
        };
        let refused = |cx: &mut Self, what: &str| {
            cx.fail(
                span,
                &format!("`.{method}()` with {what}"),
                &format!("the subset looks for a `&str` or a `char`; {instead}"),
            )
        };
        if matches!(call.args.first(), Some(syn::Expr::Closure(_))) {
            return refused(self, "a closure");
        }
        let (args, types) = arguments_once(self, all, &mut call.args, &[Ty::Str, Ty::Str])?;
        match types.first() {
            Some(Ty::Str | Ty::Char) => Ok(args),
            Some(other) => {
                let what = described(other);
                refused(self, &what)
            }
            None => Err(()),
        }
    }

    fn option_combinator(
        &mut self,
        mut all: Seq,
        r: &str,
        inner: Ty,
        method: &str,
        call: &mut syn::ExprMethodCall,
        span: Span,
    ) -> R<V> {
        let mut args = call.args.iter_mut();
        match method {
            "map" | "and_then" | "filter" | "is_some_and" | "is_none_or" => {
                let Some(argument) = args.next() else { return Err(()) };
                let function = closure_arg(self, argument, std::slice::from_ref(&inner))?;
                let function = all.operand(self, function);
                let f = function.js;
                let out = result_of(&function.ty);
                Ok(match method {
                    "map" => all.finish(
                        format!("({r} === null ? null : {f}({r}))"),
                        Ty::Opt(Box::new(out)),
                    ),
                    "and_then" => all.finish(format!("({r} === null ? null : {f}({r}))"), out),
                    "filter" => all.finish(
                        format!("({r} !== null && {f}({r}) ? {r} : null)"),
                        Ty::Opt(Box::new(inner)),
                    ),
                    "is_some_and" => all.finish(format!("({r} !== null && {f}({r}))"), Ty::Bool),
                    _ => all.finish(format!("({r} === null || {f}({r}))"), Ty::Bool),
                })
            }
            "map_or" | "map_or_else" => {
                let (Some(default), Some(function)) = (args.next(), args.next()) else {
                    return Err(());
                };
                let default = if method == "map_or" {
                    self.expr(default, None)?
                } else {
                    closure_arg(self, default, &[])?
                };
                let function = closure_arg(self, function, &[inner])?;
                // A literal in one is of the type of the other.
                self.meet(&result_of(&default.ty), &result_of(&function.ty));
                let default = all.operand(self, default);
                let function = all.operand(self, function);
                let fallback =
                    if method == "map_or" { default.js } else { format!("{}()", default.js) };
                Ok(all.finish(
                    format!("({r} === null ? {fallback} : {}({r}))", function.js),
                    result_of(&function.ty),
                ))
            }
            "ok_or" | "ok_or_else" => {
                let Some(argument) = args.next() else { return Err(()) };
                let error = if method == "ok_or" {
                    self.expr(argument, None)?
                } else {
                    closure_arg(self, argument, &[])?
                };
                let error = all.operand(self, error);
                let value = if method == "ok_or" { error.js } else { format!("{}()", error.js) };
                let error_ty = if method == "ok_or" { error.ty } else { result_of(&error.ty) };
                Ok(all.finish(
                    format!("({r} === null ? {{ Err: {value} }} : {{ Ok: {r} }})"),
                    Ty::Res(Box::new(inner), Box::new(error_ty)),
                ))
            }
            "or" | "or_else" | "xor" | "zip" => {
                let Some(argument) = args.next() else { return Err(()) };
                let other = if method == "or_else" {
                    closure_arg(self, argument, &[])?
                } else {
                    self.expr(argument, None)?
                };
                if method != "zip" {
                    self.meet(&Ty::Opt(Box::new(inner.clone())), &result_of(&other.ty));
                }
                let second = match &other.ty {
                    Ty::Opt(second) => (**second).clone(),
                    _ => Ty::Opaque("_".into()),
                };
                let other = all.operand(self, other);
                let o = if method == "or_else" { format!("{}()", other.js) } else { other.js };
                Ok(match method {
                    "or" | "or_else" => {
                        all.finish(format!("({r} !== null ? {r} : {o})"), Ty::Opt(Box::new(inner)))
                    }
                    "xor" => all.finish(
                        format!("(({r} === null) !== ({o} === null) ? ({r} ?? {o}) : null)"),
                        Ty::Opt(Box::new(inner)),
                    ),
                    _ => all.finish(
                        format!("({r} !== null && {o} !== null ? [{r}, {o}] : null)"),
                        Ty::Opt(Box::new(Ty::Tuple(vec![inner, second]))),
                    ),
                })
            }
            _ => self.fail(span, &format!("`Option::{method}`"), "not in the subset"),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "a method's receiver, name, and call site")]
    fn vec_method(
        &mut self,
        mut all: Seq,
        r: &str,
        element: Ty,
        method: &str,
        call: &mut syn::ExprMethodCall,
        written: &Written,
        span: Span,
    ) -> R<V> {
        let vec = Ty::Vec(Box::new(element.clone()));
        macro_rules! args {
            ($($ty:expr),*) => {{
                let expected = [$($ty),*];
                let (args, types) = arguments_once(self, &mut all, &mut call.args, &expected)?;
                (args, types)
            }};
        }
        let eq = |element: &Ty, a: &str, b: &str| {
            if element.is_primitive() { format!("{a} === {b}") } else { format!("rn.eq({a}, {b})") }
        };
        Ok(match method {
            "len" => all.finish(format!("{r}.length"), USIZE),
            "is_empty" => all.finish(format!("({r}.length === 0)"), Ty::Bool),
            "push" => {
                let (args, types) = args!(element.clone());
                self.learn(&call.receiver, &Ty::Vec(Box::new(types[0].clone())));
                let copied = if self.module.is_copy(&types[0]) {
                    format!("rn.clone({})", args[0])
                } else {
                    args[0].clone()
                };
                all.statement(format!("{r}.push({copied});"));
                all.finish("undefined", Ty::Unit)
            }
            "pop" => {
                all.finish(format!("({r}.length ? {r}.pop() : null)"), Ty::Opt(Box::new(element)))
            }
            "insert" => {
                let (args, types) = args!(USIZE, element.clone());
                self.learn(&call.receiver, &Ty::Vec(Box::new(types[1].clone())));
                all.statement(format!("rn.vecInsert({r}, {}, {});", args[0], args[1]));
                all.finish("undefined", Ty::Unit)
            }
            "remove" => {
                let (args, _) = args!(USIZE);
                all.finish(format!("rn.vecRemove({r}, {})", args[0]), element)
            }
            "swap_remove" => {
                let (args, _) = args!(USIZE);
                all.finish(format!("rn.swapRemove({r}, {})", args[0]), element)
            }
            "clear" => {
                all.statement(format!("{r}.length = 0;"));
                all.finish("undefined", Ty::Unit)
            }
            "truncate" => {
                let (args, _) = args!(USIZE);
                all.statement(format!("if ({r}.length > {0}) {r}.length = {0};", args[0]));
                all.finish("undefined", Ty::Unit)
            }
            "contains" => {
                let (args, types) = args!(element.clone());
                let element = self.unify(&element, &types[0]);
                self.compared(span, written, &element)?;
                let test = eq(&element, "$x", &args[0]);
                all.finish(format!("{r}.some(($x) => {test})"), Ty::Bool)
            }
            "get" => {
                let (args, _) = args!(USIZE);
                all.finish(
                    format!("({0} < {r}.length ? {r}[{0}] : null)", args[0]),
                    Ty::Opt(Box::new(element)),
                )
            }
            // A `&mut` to an element is a cell over it (L7-F12).
            "get_mut" => {
                let (args, _) = args!(USIZE);
                all.finish(
                    format!("({0} < {r}.length ? rn.cellAt({r}, {0}) : null)", args[0]),
                    Ty::Opt(Box::new(Ty::Mut(Box::new(element)))),
                )
            }
            "first_mut" => all.finish(
                format!("({r}.length ? rn.cellAt({r}, 0) : null)"),
                Ty::Opt(Box::new(Ty::Mut(Box::new(element)))),
            ),
            "last_mut" => all.finish(
                format!("({r}.length ? rn.cellAt({r}, {r}.length - 1) : null)"),
                Ty::Opt(Box::new(Ty::Mut(Box::new(element)))),
            ),
            "first" => {
                all.finish(format!("({r}.length ? {r}[0] : null)"), Ty::Opt(Box::new(element)))
            }
            "last" => all.finish(
                format!("({r}.length ? {r}[{r}.length - 1] : null)"),
                Ty::Opt(Box::new(element)),
            ),
            "sort" | "sort_unstable" => {
                self.ordered(span, &format!("`.{method}()` of"), &element)?;
                all.statement(format!("{r}.sort(rn.cmp);"));
                all.finish("undefined", Ty::Unit)
            }
            "sort_by_key" | "sort_unstable_by_key" | "sort_by_cached_key" => {
                let Some(argument) = call.args.first_mut() else { return Err(()) };
                if method != "sort_by_cached_key" && self.writes(argument) {
                    return self.fail(
                        span,
                        &format!("a `.{method}()` key function that assigns"),
                        "the browser's sort calls it a different number of times, on other elements, than Rust's; \
                         compute what it records before or after sorting, or use `sort_by_cached_key`",
                    );
                }
                let key = closure_arg(self, argument, &[element])?;
                let key_ty = result_of(&key.ty);
                if key_ty != Ty::Opaque("_".into()) {
                    self.ordered(span, &format!("`.{method}()` by"), &key_ty)?;
                }
                let key = all.operand(self, key);
                if method == "sort_by_cached_key" {
                    // The key is computed once per element, in order, as
                    // Rust computes it.
                    all.statement(format!(
                        "{{ const $k = {}; const $keyed = {r}.map(($x) => [$k($x), $x]); $keyed.sort(($a, $b) => rn.cmp($a[0], $b[0])); $keyed.forEach(($pair, $i) => {{ {r}[$i] = $pair[1]; }}); }}",
                        key.js
                    ));
                } else {
                    all.statement(format!(
                        "{{ const $k = {}; {r}.sort(($a, $b) => rn.cmp($k($a), $k($b))); }}",
                        key.js
                    ));
                }
                all.finish("undefined", Ty::Unit)
            }
            "sort_by" | "sort_unstable_by" => {
                let Some(argument) = call.args.first_mut() else { return Err(()) };
                if self.writes(argument) {
                    return self.fail(
                        span,
                        &format!("a `.{method}()` comparator that assigns"),
                        "the browser's sort compares other pairs, a different number of times, than Rust's; \
                         keep the comparator free of side effects",
                    );
                }
                let compare = closure_arg(self, argument, &[element.clone(), element])?;
                let compare = all.operand(self, compare);
                all.statement(format!("{r}.sort({});", compare.js));
                all.finish("undefined", Ty::Unit)
            }
            "reverse" => {
                all.statement(format!("{r}.reverse();"));
                all.finish("undefined", Ty::Unit)
            }
            "retain" => {
                let Some(argument) = call.args.first_mut() else { return Err(()) };
                let keep = closure_arg(self, argument, &[element])?;
                let keep = all.operand(self, keep);
                all.statement(format!("rn.retain({r}, {});", keep.js));
                all.finish("undefined", Ty::Unit)
            }
            "dedup" => {
                self.compared(span, written, &element)?;
                all.statement(format!("rn.dedup({r});"));
                all.finish("undefined", Ty::Unit)
            }
            "extend" | "append" | "extend_from_slice" => {
                let (args, types) = args!(Ty::Vec(Box::new(element)));
                if let Some(item) = types[0].element() {
                    self.learn(&call.receiver, &Ty::Vec(Box::new(item)));
                }
                all.statement(format!("{r}.push(...rn.clone([...{}]));", args[0]));
                if method == "append" {
                    all.statement(format!("{}.length = 0;", args[0]));
                }
                all.finish("undefined", Ty::Unit)
            }
            "swap" => {
                let (args, _) = args!(USIZE, USIZE);
                all.statement(format!("rn.swap({r}, {}, {});", args[0], args[1]));
                all.finish("undefined", Ty::Unit)
            }
            "join" | "concat" if element == Ty::Str => {
                let (args, _) = if method == "join" {
                    args!(Ty::Str)
                } else {
                    (vec!["\"\"".to_owned()], Vec::new())
                };
                all.finish(format!("{r}.join({})", args[0]), Ty::Str)
            }
            "to_vec" | "into_vec" => all.finish(format!("rn.clone({r})"), vec),
            "iter" | "iter_mut" | "into_iter" | "drain" => {
                if method == "drain" {
                    let whole = |arg: &syn::Expr| matches!(arg, syn::Expr::Range(range) if range.start.is_none() && range.end.is_none());
                    if !call.args.iter().all(whole) {
                        return self.fail(
                            span,
                            "`.drain()` of a part",
                            "the browser takes everything out: write `drain(..)`, or take a part \
                             with `remove`, `truncate` or `retain`",
                        );
                    }
                    let taken = self.temp();
                    all.statement(format!("const {taken} = {r}.splice(0);"));
                    return Ok(all.finish(format!("rn.it({taken})"), Ty::iter_over(element)));
                }
                if method == "iter_mut" {
                    return Ok(all.finish(
                        format!("rn.itMut({r})"),
                        Ty::iter_over(Ty::Mut(Box::new(element))),
                    ));
                }
                all.finish(format!("rn.it({r})"), Ty::iter_over(element))
            }
            _ => {
                return self.fail(
                    span,
                    &format!("`.{method}()` on {vec}"),
                    "the subset does not know this method",
                );
            }
        })
    }

    /// A method of an iterator over `element`; `pulls`: pulling it runs a
    /// `map` closure (see [`Ty::Iter`]).
    #[allow(clippy::too_many_arguments, reason = "a method's receiver, name, and call site")]
    fn iter_method(
        &mut self,
        mut all: Seq,
        r: &str,
        element: Ty,
        pulls: bool,
        method: &str,
        turbofish: &[syn::Type],
        call: &mut syn::ExprMethodCall,
        expect: Option<&Ty>,
        span: Span,
    ) -> R<V> {
        // An iterator is an `rn.It`, pulled lazily as Rust pulls one
        // (L7-F12): `it` reads the receiver as one.
        let it = format!("rn.it({r})");
        // An adapter keeps whether pulling it runs a `map` closure.
        let iter = |ty: Ty| Ty::Iter(Box::new(ty), pulls);
        let mut function = |cx: &mut Self, params: &[Ty], all: &mut Seq| -> R<V> {
            let Some(argument) = call.args.first_mut() else { return Err(()) };
            let value = closure_arg(cx, argument, params)?;
            Ok(all.operand(cx, value))
        };
        Ok(match method {
            "map" => {
                let f = function(self, &[element], &mut all)?;
                all.finish(
                    format!("{it}.map({})", f.js),
                    Ty::Iter(Box::new(result_of(&f.ty)), true),
                )
            }
            "filter" => {
                let f = function(self, std::slice::from_ref(&element), &mut all)?;
                all.finish(format!("{it}.filter({})", f.js), iter(element))
            }
            "filter_map" => {
                let f = function(self, &[element], &mut all)?;
                let out = match result_of(&f.ty) {
                    Ty::Opt(inner) => *inner,
                    other => other,
                };
                all.finish(format!("{it}.filterMap({})", f.js), iter(out))
            }
            "flat_map" | "flatten" => {
                let (f, produced) = if method == "flatten" {
                    ("(($x) => $x)".to_owned(), element)
                } else {
                    let f = function(self, &[element], &mut all)?;
                    let produced = result_of(&f.ty);
                    (f.js, produced)
                };
                if matches!(&produced, Ty::Res(..))
                    || matches!(&produced, Ty::Opaque(name) if name == "Result")
                {
                    return self.result_as_list(span);
                }
                if matches!(&produced, Ty::Opaque(_)) {
                    return self.unknown_as_list(span);
                }
                let option = matches!(produced, Ty::Opt(_));
                let inner = produced.element().unwrap_or(Ty::Opaque("_".into()));
                all.finish(format!("{it}.flatMap({f}, {option})"), iter(inner))
            }
            "enumerate" => {
                all.finish(format!("{it}.enumerate()"), iter(Ty::Tuple(vec![USIZE, element])))
            }
            "rev" => all.finish(format!("{it}.rev()"), iter(element)),
            "skip" | "take" | "step_by" => {
                let (args, _) = arguments_once(self, &mut all, &mut call.args, &[USIZE])?;
                let adapter = if method == "step_by" { "stepBy" } else { method };
                all.finish(format!("{it}.{adapter}({})", args[0]), iter(element))
            }
            "chain" => {
                let (args, types) =
                    arguments_once(self, &mut all, &mut call.args, &[iter(element.clone())])?;
                let pulls = pulls || types.first().is_some_and(runs_a_map);
                all.finish(format!("{it}.chain({})", args[0]), Ty::Iter(Box::new(element), pulls))
            }
            "zip" => {
                if pulls {
                    // Rust's `Zip` of random-access iterators skips the
                    // receiver's extra item, so a `map` closure there runs
                    // once fewer than the generic pull order calls it. The
                    // type carries the `map`, through bindings, blocks and
                    // adapters, so no spelling of it reaches `zip`.
                    return self.fail(
                        span,
                        "a `zip` of an iterator that runs a `map` closure",
                        "`zip` first and map the pairs, or collect the mapped values before zipping",
                    );
                }
                let list = iter(Ty::Opaque("_".into()));
                let (args, types) = arguments_once(self, &mut all, &mut call.args, &[list])?;
                let other = types[0].element().unwrap_or(Ty::Opaque("_".into()));
                let pulls = types.first().is_some_and(runs_a_map);
                all.finish(
                    format!("{it}.zip({})", args[0]),
                    Ty::Iter(Box::new(Ty::Tuple(vec![element, other])), pulls),
                )
            }
            "count" => all.finish(format!("{it}.count()"), USIZE),
            "sum" | "product" => {
                // `sum::<f32>()` names its type, which decides a literal's
                // and one the translator does not see.
                let named = turbofish.first().map(|ty| self.module.read(ty));
                if let Some(named) = &named {
                    self.meet(named, &element);
                }
                let ty = match (element, named.as_ref().or(expect)) {
                    (Ty::Opaque(_), Some(known)) => known.clone(),
                    (element, _) => element,
                };
                let kind = match &ty {
                    Ty::Opt(_) | Ty::Res(..) => {
                        return self.fail(
                            span,
                            &format!("`.{method}()` of {}", described(&ty)),
                            "take out the values first, as in `for value in values.iter().flatten()`",
                        );
                    }
                    Ty::Int(kind) => {
                        checked_receiver(call);
                        self.kind_js(*kind)
                    }
                    Ty::Float(kind) => self.float_js(*kind),
                    _ => {
                        return self.fail(
                            span,
                            &format!("`.{method}()` of {}", described(&ty)),
                            "the browser must know the number's type: write it, as in `sum::<u32>()`",
                        );
                    }
                };
                all.finish(format!("rn.{method}({it}, {kind})"), ty)
            }
            "min" | "max" => {
                self.ordered(span, &format!("`.{method}()` of"), &element)?;
                all.finish(
                    format!("rn.minMax({it}, {})", if method == "max" { 1 } else { -1 }),
                    Ty::Opt(Box::new(element)),
                )
            }
            "min_by_key" | "max_by_key" => {
                let f = function(self, std::slice::from_ref(&element), &mut all)?;
                let key_ty = result_of(&f.ty);
                if key_ty != Ty::Opaque("_".into()) {
                    self.ordered(span, &format!("`.{method}()` by"), &key_ty)?;
                }
                all.finish(
                    format!(
                        "rn.byKey({it}, {}, {})",
                        f.js,
                        if method == "max_by_key" { 1 } else { -1 }
                    ),
                    Ty::Opt(Box::new(element)),
                )
            }
            "any" | "all" => {
                let f = function(self, &[element], &mut all)?;
                all.finish(format!("{it}.{method}({})", f.js), Ty::Bool)
            }
            "find" => {
                let f = function(self, std::slice::from_ref(&element), &mut all)?;
                all.finish(format!("{it}.find({})", f.js), Ty::Opt(Box::new(element)))
            }
            "position" => {
                let f = function(self, &[element], &mut all)?;
                all.finish(format!("{it}.position({})", f.js), Ty::Opt(Box::new(USIZE)))
            }
            "last" => all.finish(format!("{it}.last()"), Ty::Opt(Box::new(element))),
            "nth" => {
                let (args, _) = arguments_once(self, &mut all, &mut call.args, &[USIZE])?;
                all.finish(format!("{it}.nth({})", args[0]), Ty::Opt(Box::new(element)))
            }
            "fold" => {
                let mut args = call.args.iter_mut();
                let (Some(initial), Some(step)) = (args.next(), args.next()) else {
                    return Err(());
                };
                let initial = self.expr(initial, expect)?;
                let step = closure_arg(self, step, &[initial.ty.clone(), element])?;
                let initial = all.operand(self, initial);
                let step = all.operand(self, step);
                all.finish(format!("{it}.fold({}, {})", initial.js, step.js), initial.ty)
            }
            "for_each" => {
                let f = function(self, &[element], &mut all)?;
                all.statement(format!("{it}.forEach({});", f.js));
                all.finish("undefined", Ty::Unit)
            }
            "cloned" | "copied" => {
                if element.is_primitive() {
                    all.finish(it, iter(element))
                } else {
                    all.finish(format!("{it}.cloned()"), iter(element))
                }
            }
            "iter" | "into_iter" | "by_ref" => all.finish(it, iter(element)),
            "collect" => {
                let target =
                    turbofish.first().map(|ty| self.module.read(ty)).or_else(|| expect.cloned());
                match target {
                    Some(Ty::Str) => all.finish(format!("{it}.collect().join(\"\")"), Ty::Str),
                    Some(Ty::Vec(inner)) => {
                        let inner = if matches!(*inner, Ty::Opaque(_)) { element } else { *inner };
                        all.finish(format!("{it}.collect()"), Ty::Vec(Box::new(inner)))
                    }
                    Some(Ty::Opt(_) | Ty::Res(..)) => {
                        return self.fail(
                            span,
                            "collecting into an `Option` or `Result`",
                            "collect into a `Vec` and check it",
                        );
                    }
                    Some(other) if !matches!(&other, Ty::Opaque(name) if name == "_") => {
                        return self.fail(
                            span,
                            &format!("collecting into {}", described(&other)),
                            "the browser has a `Vec` and a `String` for it; for each value once, \
                             `sort()` the `Vec` and `dedup()` it",
                        );
                    }
                    _ => {
                        return self.fail(
                            span,
                            "a `collect()` whose type the translator does not see",
                            "write it, as in `collect::<Vec<_>>()`",
                        );
                    }
                }
            }
            "len" => all.finish(format!("{it}.size()"), USIZE),
            "is_empty" => all.finish(format!("({it}.size() === 0)"), Ty::Bool),
            "join" => {
                let (args, _) = arguments_once(self, &mut all, &mut call.args, &[Ty::Str])?;
                all.finish(format!("{it}.collect().join({})", args[0]), Ty::Str)
            }
            _ => {
                return self.fail(
                    span,
                    &format!("`.{method}()` on {}", Ty::Iter(Box::new(element), pulls)),
                    "not in the subset",
                );
            }
        })
    }

    fn node_method(
        &mut self,
        mut all: Seq,
        r: &str,
        method: &str,
        call: &mut syn::ExprMethodCall,
        span: Span,
    ) -> R<V> {
        let (expected, function): (Vec<Ty>, &str) = match method {
            "disabled" => (vec![Ty::Bool], "disabled"),
            "hidden" => (vec![Ty::Bool], "hidden"),
            "masked" => (vec![Ty::Bool], "masked"),
            "with_class" | "with_declarations" => (vec![Ty::Decl], "withClass"),
            "with_accessibility" => (vec![Ty::A11y], "withAccessibility"),
            "with_style" => (vec![Ty::Visual], "withStyle"),
            "with_state_style" => (vec![Ty::ControlState, Ty::Visual], "withStateStyle"),
            "with_opacity" => (vec![Ty::Float(FloatK::F32)], "withOpacity"),
            "with_cursor" => (vec![Ty::Cursor], "withCursor"),
            "with_input" => (vec![Ty::Input], "withInput"),
            "with_item_index" => (vec![USIZE], "withItemIndex"),
            "with_shared_id" => (vec![Ty::Str], "withSharedId"),
            other => {
                return self.fail(
                    span,
                    &format!("`Node::{other}`"),
                    "the subset does not know this modifier",
                );
            }
        };
        // The page has no rule for `Normal`, which is the node's own style.
        if method == "with_state_style"
            && call.args.first().is_none_or(|state| {
                let syn::Expr::Path(path) = bare(state) else { return true };
                path.path.segments.len() < 2
                    || path.path.segments.last().is_none_or(|segment| segment.ident == "Normal")
            })
        {
            return self.fail(
                span,
                "a state style of `ControlState::Normal`, or of a state from a variable",
                "`Normal` is the node's own style: write `.with_style(..)`; name another state \
                 where its style is set",
            );
        }
        let (args, _) = arguments_once(self, &mut all, &mut call.args, &expected)?;
        let mut list = vec![r.to_owned()];
        list.extend(args);
        Ok(all.finish(format!("rn.{function}({})", list.join(", ")), Ty::Node))
    }

    fn builder_method(
        &mut self,
        mut all: Seq,
        r: &str,
        ty: &Ty,
        method: &str,
        call: &mut syn::ExprMethodCall,
        span: Span,
    ) -> R<V> {
        // `$r` is the receiver and `$0` an argument, all put in at once: a
        // variable may be called `info$1` (web review, the small ones).
        let receiver = r;
        let r = "$r";
        let (expected, js): (Vec<Ty>, String) = match (ty, method) {
            (Ty::Layout, "width" | "height") => {
                (vec![Ty::SizeMode], format!("rn.w({r}, \"{method}\", $0)"))
            }
            (Ty::Layout, "margin") => (vec![Ty::Insets], format!("rn.w({r}, \"margin\", $0)")),
            (Ty::Layout, "align_self") => {
                (vec![Ty::Alignment], format!("rn.w({r}, \"align_self\", $0)"))
            }
            (Ty::Layout, "constraints") => {
                (vec![Ty::Constraints], format!("rn.w({r}, \"constraints\", $0)"))
            }
            (Ty::Layout, "grid") => (vec![Ty::Placement], format!("rn.w({r}, \"grid\", $0)")),
            (Ty::Layout, "direction") => {
                (vec![Ty::Direction], format!("rn.w({r}, \"direction\", $0)"))
            }
            (Ty::Container, "padding") => (vec![Ty::Insets], format!("rn.w({r}, \"padding\", $0)")),
            (Ty::Container, "gap") => (vec![Ty::Int(IntK::U32)], format!("rn.w({r}, \"gap\", $0)")),
            (Ty::Container, "align_items") => {
                (vec![Ty::Alignment], format!("rn.w({r}, \"align_items\", $0)"))
            }
            (Ty::Container, "overflow") => {
                (vec![Ty::Overflow], format!("rn.w({r}, \"overflow\", $0)"))
            }
            (Ty::Grid, "rows") => {
                (vec![Ty::Vec(Box::new(Ty::Track))], format!("rn.w({r}, \"rows\", [...$0])"))
            }
            (Ty::Grid, "gap") => (vec![Ty::Int(IntK::U32)], format!("rn.w({r}, \"gap\", $0)")),
            (Ty::Grid, "padding") => (vec![Ty::Insets], format!("rn.w({r}, \"padding\", $0)")),
            (Ty::Placement, "span") => (vec![USIZE, USIZE], format!("rn.span({r}, $0, $1)")),
            (
                Ty::Constraints,
                "with_min_width" | "with_max_width" | "with_min_height" | "with_max_height",
            ) => (
                vec![Ty::Int(IntK::U32)],
                format!(
                    "rn.constrain({r}, \"{}\", $0)",
                    method.strip_prefix("with_").unwrap_or(method)
                ),
            ),
            (Ty::VirtualList, "overscan") => (vec![USIZE], format!("rn.w({r}, \"overscan\", $0)")),
            (Ty::VirtualList, "axis") => (vec![Ty::Axis], format!("rn.w({r}, \"axis\", $0)")),
            (Ty::A11y, "name" | "description" | "automation_id" | "text_value") => {
                let field = match method {
                    "name" => "name",
                    "description" => "desc",
                    "automation_id" => "auto",
                    _ => "value",
                };
                let value =
                    if method == "text_value" { "{ text: String($0) }" } else { "String($0)" };
                (vec![Ty::Str], format!("rn.w({r}, \"{field}\", {value})"))
            }
            (
                Ty::A11y,
                "focusable" | "expanded" | "selected" | "read_only" | "required" | "busy",
            ) => {
                let field = if method == "read_only" { "readonly" } else { method };
                (vec![Ty::Bool], format!("rn.w({r}, \"{field}\", $0)"))
            }
            (Ty::A11y, "checked") => (vec![Ty::Checked], format!("rn.w({r}, \"checked\", $0)")),
            (Ty::A11y, "live") => (vec![Ty::Live], format!("rn.w({r}, \"live\", $0)")),
            (Ty::A11y, "position_in_set") => (
                vec![Ty::Int(IntK::U32), Ty::Int(IntK::U32)],
                format!("rn.w({r}, \"position\", [$0, $1])"),
            ),
            (Ty::A11y, "level") => (vec![Ty::Int(IntK::U32)], format!("rn.w({r}, \"level\", $0)")),
            (Ty::A11y, "labelled_by") => {
                (vec![Ty::Str], format!("rn.w({r}, \"labelledby\", String($0))"))
            }
            (Ty::A11y, "described_by" | "controls") => {
                let field = if method == "controls" { "controls" } else { "describedby" };
                (vec![Ty::Str], format!("rn.push({r}, \"{field}\", String($0))"))
            }
            (Ty::A11y, "range") => {
                (vec![Ty::Float(FloatK::F32); 4], format!("rn.a11yRange({r}, $0, $1, $2)"))
            }
            (Ty::Visual, "foreground" | "background" | "border") => {
                let field = match method {
                    "foreground" => "fg",
                    "background" => "bg",
                    _ => "border",
                };
                (vec![Ty::Color], format!("rn.w({r}, \"{field}\", $0)"))
            }
            (Ty::Visual, "border_radius") => {
                (vec![Ty::Int(IntK::U16)], format!("rn.w({r}, \"radius\", $0)"))
            }
            (Ty::Visual, "padding") => (vec![Ty::Insets], format!("rn.w({r}, \"padding\", $0)")),
            (Ty::Input, "pointer" | "wheel" | "gestures" | "drop_target" | "gamepad") => {
                (vec![], format!("rn.w({r}, \"{method}\", true)"))
            }
            (Ty::Input, "gesture_policy") => {
                (vec![Ty::Policy], format!("rn.w({r}, \"policy\", $0)"))
            }
            (Ty::Visual, "typography") => {
                (vec![Ty::Typography], format!("rn.w({r}, \"font\", $0)"))
            }
            _ => {
                return self.fail(
                    span,
                    &format!("`.{method}()` on {ty}"),
                    "the subset does not know this builder method",
                );
            }
        };
        let (args, _) = arguments_once(self, &mut all, &mut call.args, &expected)?;
        let mut parts = js.split('$');
        let mut filled = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            let (hole, rest) = part.split_at(1);
            let index = hole.parse::<usize>().ok();
            filled.push_str(index.map_or(receiver, |index| args[index].as_str()));
            filled.push_str(rest);
        }
        Ok(all.finish(filled, ty.clone()))
    }

    // ------------------------------------------------------------ macros ----

    pub(crate) fn macro_expr(&mut self, expr: &mut syn::Expr, expect: Option<&Ty>) -> R<V> {
        let syn::Expr::Macro(mac) = expr else { return Err(()) };
        let span = mac.span();
        let name = last_segment(&mac.mac.path);
        match name.as_str() {
            "rsx" => {
                let markup = match rustnative_markup::parse_markup(mac.mac.tokens.clone()) {
                    Ok(markup) => markup,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                if markup.context.is_some() {
                    return self.fail(
                        span,
                        "a component element",
                        "a client component's view is built from built-in elements",
                    );
                }
                let lowered = match rustnative_markup::lower(&markup) {
                    Ok(lowered) => lowered,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let mut lowered: syn::Expr = match syn::parse2(lowered) {
                    Ok(lowered) => lowered,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let value = self.expr(&mut lowered, expect)?;
                // The Rust keeps the expansion, with its arithmetic checked.
                *expr = lowered;
                Ok(value)
            }
            "classes" | "styles" => {
                let Ok(literal) = syn::parse2::<syn::LitStr>(mac.mac.tokens.clone()) else {
                    return self.fail(
                        span,
                        "a computed class string",
                        "a class string is a literal",
                    );
                };
                match crate::style::compile(&literal.value(), name == "styles") {
                    Ok(compiled) => {
                        if let Some(rule) = compiled.rule {
                            self.css.push(rule);
                        }
                        self.tokens.extend(compiled.tokens);
                        Ok(V::new(compiled.descriptor, Ty::Decl))
                    }
                    Err(message) => {
                        self.error(syn::Error::new(literal.span(), message));
                        Err(())
                    }
                }
            }
            "format" => {
                let (value, tokens) = self.format_args(mac.mac.tokens.clone(), span)?;
                mac.mac.tokens = tokens;
                Ok(value)
            }
            "println" | "print" | "eprintln" | "eprint" => {
                let (value, tokens) = self.format_args(mac.mac.tokens.clone(), span)?;
                mac.mac.tokens = tokens;
                let log = if name.starts_with('e') { "console.error" } else { "console.log" };
                let mut all = Seq::new();
                all.add(self, value);
                Ok(all.finish_statement(|a| format!("{log}({});", a[0])))
            }
            "panic" | "unreachable" | "todo" | "unimplemented" => {
                // The message as each macro writes it (L7-F12).
                let fixed = match name.as_str() {
                    "unreachable" => "internal error: entered unreachable code",
                    "todo" => "not yet implemented",
                    "unimplemented" => "not implemented",
                    _ => "explicit panic",
                };
                let (value, tokens) = if mac.mac.tokens.is_empty() {
                    (V::new(string(fixed), Ty::Str), TokenStream::new())
                } else {
                    let (value, tokens) = self.format_args(mac.mac.tokens.clone(), span)?;
                    let value = if name == "panic" {
                        value
                    } else {
                        value.map(|js| format!("{} + {js}", string(&format!("{fixed}: "))))
                    };
                    (value, tokens)
                };
                mac.mac.tokens = tokens;
                let mut all = Seq::new();
                all.add(self, value);
                let statement = format!("rn.panic({});", all.get(0));
                all.statement(statement);
                Ok(all.finish("undefined", expect.cloned().unwrap_or(Ty::Unit)))
            }
            "assert" | "debug_assert" | "assert_eq" | "debug_assert_eq" | "assert_ne"
            | "debug_assert_ne" => {
                let parser =
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
                let mut args = match syn::parse::Parser::parse2(parser, mac.mac.tokens.clone()) {
                    Ok(args) => args.into_iter().collect::<Vec<_>>(),
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let pairwise = name.contains("_eq") || name.contains("_ne");
                let count = if pairwise { 2 } else { 1 };
                if args.len() < count {
                    return Err(());
                }
                // The operands are read once each, in order; the message is
                // formatted only when the assertion fails, as in Rust.
                let written = Written::assertion(&name, &args[..count]);
                let condition = crate::compare::source(quote!(#(#args),*));
                let mut pre = Seq::new();
                let mut types = Vec::new();
                for arg in args.iter_mut().take(count) {
                    let value = self.expr(arg, None)?;
                    types.push(value.ty.clone());
                    pre.add_once(self, value);
                }
                let values = pre.operands().to_vec();
                let test = if pairwise {
                    let ty = self.unify(&types[0], &types[1]);
                    self.compared(span, &written, &ty)?;
                    let equal = if types[0].is_primitive() {
                        format!("{} === {}", values[0], values[1])
                    } else {
                        format!("rn.eq({}, {})", values[0], values[1])
                    };
                    if name.contains("_ne") { format!("!({equal})") } else { equal }
                } else {
                    values[0].clone()
                };
                let custom = if args.len() > count {
                    let rest: TokenStream = {
                        let rest = &args[count..];
                        quote!(#(#rest),*)
                    };
                    let (message, tokens) = self.format_args(rest, span)?;
                    let rewritten = &args[..count];
                    mac.mac.tokens = quote!(#(#rewritten),*, #tokens);
                    Some(self.capture(|cx| {
                        let js = cx.flush(message);
                        cx.w.line(&format!("$message = {js};"), None);
                    }))
                } else {
                    // `assert!` writes the condition as it reads here, which
                    // is no longer as it was written.
                    let message = format!("assertion failed: {condition}");
                    let message = (!pairwise).then(|| quote!(, "{}", #message));
                    let rewritten = &args;
                    mac.mac.tokens = quote!(#(#rewritten),* #message);
                    None
                };
                // Rust's message: the condition's text for `assert!`; for
                // the pairwise ones the operator and both operands' `Debug`.
                let head = if pairwise {
                    let op = if name.contains("_ne") { "!=" } else { "==" };
                    format!("assertion `left {op} right` failed")
                } else {
                    format!("assertion failed: {condition}")
                };
                let mut body = String::new();
                match &custom {
                    Some(format) => {
                        body.push_str("let $message;\n");
                        body.push_str(format);
                        if pairwise {
                            body.push_str(
                                &["$message = ", &string(&head), " + \": \" + $message;\n"]
                                    .concat(),
                            );
                        }
                    }
                    None => {
                        body.push_str(&["const $message = ", &string(&head), ";\n"].concat());
                    }
                }
                if pairwise {
                    let left = self.debug_js(&values[0], &types[0], span)?;
                    let right = self.debug_js(&values[1], &types[1], span)?;
                    body.push_str(
                        &[
                            "rn.panic($message + \"\\n  left: \" + ",
                            &left,
                            " + \"\\n right: \" + ",
                            &right,
                            ");",
                        ]
                        .concat(),
                    );
                } else {
                    body.push_str("rn.panic($message);");
                }
                pre.statement(format!("if (!({test})) {{\n{body}\n}}"));
                Ok(pre.finish("undefined", Ty::Unit))
            }
            "vec" => {
                let tokens = mac.mac.tokens.clone();
                // `vec![x; n]`
                if let Ok(repeat) = syn::parse2::<syn::ExprRepeat>(quote!([#tokens])) {
                    let mut repeat = syn::Expr::Repeat(repeat);
                    let value = self.expr(&mut repeat, expect)?;
                    let value = value.typed_vec();
                    if let syn::Expr::Repeat(repeat) = repeat {
                        let (value_expr, len) = (repeat.expr, repeat.len);
                        mac.mac.tokens = quote!(#value_expr; #len);
                    }
                    return Ok(value);
                }
                let mut array: syn::Expr = match syn::parse2(quote!([#tokens])) {
                    Ok(array) => array,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let value = self.expr(&mut array, expect)?.typed_vec();
                if let syn::Expr::Array(array) = array {
                    let elements = array.elems;
                    mac.mac.tokens = quote!(#elements);
                }
                Ok(value)
            }
            "matches" => {
                let parsed = syn::parse::Parser::parse2(
                    |input: syn::parse::ParseStream<'_>| {
                        let expr: syn::Expr = input.parse()?;
                        input.parse::<syn::Token![,]>()?;
                        let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
                        let guard = if input.peek(syn::Token![if]) {
                            input.parse::<syn::Token![if]>()?;
                            Some(input.parse::<syn::Expr>()?)
                        } else {
                            None
                        };
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "an optional trailing comma: parsing it cannot fail"
                        )]
                        let _ = input.parse::<Option<syn::Token![,]>>();
                        Ok((expr, pat, guard))
                    },
                    mac.mac.tokens.clone(),
                );
                let (mut scrutinee, mut pat, mut guard) = match parsed {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        self.error(error);
                        return Err(());
                    }
                };
                let value = self.expr(&mut scrutinee, None)?;
                let ty = value.ty.clone();
                let target = self.temp();
                let head = self.capture(|cx| {
                    let js = cx.flush(value);
                    cx.w.line(&format!("const {target} = {js};"), None);
                });
                let mut pre = vec![head];
                self.push_scope();
                let (test, bindings) = self.pattern(&pat, &target, &ty)?;
                crate::pat::bind_only(self.module, &mut pat);
                let result = self.temp();
                pre.push(format!("let {result} = false;"));
                let test = test.unwrap_or_else(|| "true".into());
                let mut inner = String::new();
                for (name, value, ty) in bindings {
                    let variable = self.bind(&name, ty);
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "formatting into a `String` cannot fail"
                    )]
                    let _ = writeln!(inner, "const {variable} = {value};");
                }
                match &mut guard {
                    Some(guard) => {
                        let guard_value = self.expr(guard, Some(&Ty::Bool))?;
                        let guard_text = self.capture(|cx| {
                            let js = cx.flush(guard_value);
                            cx.w.line(&format!("{result} = {js};"), None);
                        });
                        inner.push_str(&guard_text);
                    }
                    None => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "formatting into a `String` cannot fail"
                        )]
                        let _ = write!(inner, "{result} = true;");
                    }
                }
                self.pop_scope();
                pre.push(format!("if ({test}) {{\n{inner}\n}}"));
                mac.mac.tokens = match &guard {
                    Some(guard) => quote!(#scrutinee, #pat if #guard),
                    None => quote!(#scrutinee, #pat),
                };
                Ok(seq(pre, result, Ty::Bool))
            }
            other => self.fail(span, &format!("`{other}!`"), "the subset does not know this macro"),
        }
    }

    /// A format string and its arguments: the JavaScript string, and the
    /// arguments' Rust rewritten.
    pub(crate) fn format_args(&mut self, tokens: TokenStream, span: Span) -> R<(V, TokenStream)> {
        let parsed = syn::parse::Parser::parse2(
            |input: syn::parse::ParseStream<'_>| {
                let literal: syn::LitStr = input.parse()?;
                let mut args: Vec<(Option<syn::Ident>, syn::Expr)> = Vec::new();
                while input.parse::<Option<syn::Token![,]>>()?.is_some() {
                    if input.is_empty() {
                        break;
                    }
                    if input.peek(syn::Ident)
                        && input.peek2(syn::Token![=])
                        && !input.peek2(syn::Token![==])
                    {
                        let name: syn::Ident = input.parse()?;
                        input.parse::<syn::Token![=]>()?;
                        args.push((Some(name), input.parse()?));
                    } else {
                        args.push((None, input.parse()?));
                    }
                }
                Ok((literal, args))
            },
            tokens,
        );
        let (literal, mut args) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                self.error(error);
                return Err(());
            }
        };
        let pieces = match parse_format(&literal.value()) {
            Ok(pieces) => pieces,
            Err(message) => return self.fail(literal.span(), "this format string", &message),
        };
        // Each argument is evaluated once, in order, however often and in
        // whatever order the pieces use it.
        let mut pre = Seq::new();
        let mut types = Vec::new();
        for (_, arg) in &mut args {
            let value = self.expr(arg, None)?;
            types.push(value.ty.clone());
            pre.add_once(self, value);
        }
        let values: Vec<V> =
            pre.operands().iter().zip(types).map(|(js, ty)| V::new(js.clone(), ty)).collect();
        let mut parts = Vec::new();
        let mut next = 0;
        for piece in pieces {
            match piece {
                Piece::Text(text) => parts.push(string(&text)),
                Piece::Arg { selector, spec } => {
                    let value = match &selector {
                        Selector::Next => {
                            let value = values.get(next).cloned();
                            next += 1;
                            value
                        }
                        Selector::Index(index) => values.get(*index).cloned(),
                        Selector::Name(name) => {
                            let position = args.iter().position(|(named, _)| {
                                named.as_ref().is_some_and(|named| named == name)
                            });
                            match position {
                                Some(position) => values.get(position).cloned(),
                                None => match self.lookup(name) {
                                    Some(binding) => {
                                        Some(V::new(binding.js.clone(), binding.ty.clone()))
                                    }
                                    None => {
                                        return self.fail(
                                            literal.span(),
                                            &format!("`{{{name}}}`"),
                                            "no such variable",
                                        );
                                    }
                                },
                            }
                        }
                    };
                    let Some(value) = value else {
                        return self.fail(literal.span(), "this placeholder", "no argument for it");
                    };
                    parts.push(self.format_one(&value, &spec, literal.span())?);
                }
            }
        }
        let js = if parts.is_empty() { "\"\"".to_owned() } else { parts.join(" + ") };
        let rewritten = args.iter().map(|(name, expr)| match name {
            Some(name) => quote!(#name = #expr),
            None => quote!(#expr),
        });
        let _ = span;
        Ok((pre.finish(format!("({js})"), Ty::Str), quote!(#literal #(, #rewritten)*)))
    }

    /// `{:?}` of a value already read: an assertion's operands.
    fn debug_js(&mut self, js: &str, ty: &Ty, span: Span) -> R<String> {
        let spec = Spec { kind: "?".into(), ..Spec::default() };
        self.format_one(&V::new(js, ty.clone()), &spec, span)
    }

    fn format_one(&mut self, value: &V, spec: &Spec, span: Span) -> R<String> {
        let js = &value.js;
        let numeric = value.ty.is_numeric();
        self.learned(&value.ty, span)?;
        let plain = spec.width.is_none()
            && spec.precision.is_none()
            && spec.fill.is_none()
            && !spec.sign
            && !spec.zero
            && !spec.alternate;
        // How wide and how exactly, only for what Rust's `Display` (or
        // `Debug`) of it asks that itself.
        let padded = match (spec.kind.as_str(), &value.ty) {
            ("", Ty::Str | Ty::Char | Ty::Bool | Ty::Int(_) | Ty::Float(_) | Ty::ParseError) => {
                true
            }
            ("?", Ty::Int(_) | Ty::Bool) => spec.precision.is_none(),
            ("x" | "X" | "b" | "o", _) => true,
            _ => false,
        };
        if !plain && !padded {
            return self.fail(
                span,
                &format!("a width, a fill, a sign or a precision for {}", described(&value.ty)),
                "the browser pads and cuts text and numbers; give the value its type first, or \
                 `format!` it and pad that text",
            );
        }
        let text = match (spec.kind.as_str(), &value.ty) {
            ("", Ty::Float(kind)) => match spec.precision {
                Some(precision) => format!("rn.fixed({js}, {precision})"),
                None => format!("rn.float({js}, {})", self.float_js(*kind)),
            },
            ("", Ty::Int(_)) => format!("String({js})"),
            ("", Ty::Str | Ty::Char | Ty::NodeId) => match spec.precision {
                Some(precision) => format!("[...{js}].slice(0, {precision}).join(\"\")"),
                None => js.clone(),
            },
            ("", Ty::Bool) => match spec.precision {
                Some(precision) => format!("String({js}).slice(0, {precision})"),
                None => format!("String({js})"),
            },
            ("", Ty::ServerFnError | Ty::ParseError | Ty::CapabilityError) => {
                match spec.precision {
                    Some(precision) => format!("rn.errorText({js}).slice(0, {precision})"),
                    None => format!("rn.errorText({js})"),
                }
            }
            ("", Ty::Date) => format!("rn.dateText({js})"),
            ("", Ty::Opaque(_)) => format!("rn.display({js}, \"any\")"),
            ("?", Ty::Str | Ty::NodeId) => format!("rn.debugString({js}, '\"')"),
            ("?", Ty::Char) => format!("rn.debugString({js}, \"'\")"),
            ("?", Ty::Int(_) | Ty::Bool) => format!("String({js})"),
            ("x" | "X" | "b" | "o", Ty::Int(_)) => js.clone(),
            (kind, ty) => {
                return self.fail(
                    span,
                    &format!("`{{:{kind}}}` of {ty}"),
                    "the subset formats numbers, strings, characters, and booleans",
                );
            }
        };
        let radix = match spec.kind.as_str() {
            "x" | "X" => 16,
            "b" => 2,
            "o" => 8,
            _ => 0,
        };
        let plain =
            spec.width.is_none() && spec.fill.is_none() && !spec.sign && !spec.zero && radix == 0;
        if plain {
            return Ok(text);
        }
        let bits = match &value.ty {
            Ty::Int(kind) => match self.resolve(*kind).name() {
                "i8" | "u8" => 8,
                "i16" | "u16" => 16,
                "i32" | "u32" => 32,
                _ => 64,
            },
            _ => 64,
        };
        let options = format!(
            "{{ fill: {}, align: {}, sign: {}, width: {}, zero: {}, radix: {radix}, upper: {}, alternate: {}, bits: {bits} }}",
            spec.fill.map_or("null".into(), |fill| string(&fill.to_string())),
            spec.align.map_or("null".into(), |align| string(&align.to_string())),
            spec.sign,
            spec.width.unwrap_or(0),
            spec.zero,
            spec.kind == "X",
            spec.alternate,
        );
        Ok(format!("rn.pad({text}, {options}, {numeric})"))
    }
}

/// Methods that read their receiver by reference and give nothing that can
/// be written through: a constant they are called on needs no copy.
const ONLY_READ: &[&str] = &[
    "clone", "contains", "eq", "first", "get", "is_empty", "is_none", "is_some", "iter", "join",
    "last", "len", "ne", "to_vec",
];

/// The type a path names in brackets: `Into::<u32>::into`.
fn named_type(path: &syn::Expr) -> Option<syn::Type> {
    let syn::Expr::Path(path) = path else { return None };
    path.path.segments.iter().find_map(|segment| match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args.args.iter().find_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty.clone()),
            _ => None,
        }),
        _ => None,
    })
}

fn strip_ref(expr: &mut syn::Expr) -> &mut syn::Expr {
    match expr {
        syn::Expr::Reference(reference) => strip_ref(&mut reference.expr),
        other => other,
    }
}

// ------------------------------------------------------ format strings ----

#[derive(Debug, Clone, Default)]
pub struct Spec {
    pub fill: Option<char>,
    pub align: Option<char>,
    pub sign: bool,
    pub alternate: bool,
    pub zero: bool,
    pub width: Option<usize>,
    pub precision: Option<usize>,
    pub kind: String,
}

#[derive(Debug, Clone)]
pub enum Selector {
    Next,
    Index(usize),
    Name(String),
}

#[derive(Debug, Clone)]
pub enum Piece {
    Text(String),
    Arg { selector: Selector, spec: Spec },
}

/// Parses a format string (`std::fmt`'s grammar, without `*` and `name$`
/// widths).
pub(crate) fn parse_format(text: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                literal.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                literal.push('}');
            }
            '{' => {
                let mut inner = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(other) => inner.push(other),
                        None => return Err("an unclosed `{`".into()),
                    }
                }
                if !literal.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut literal)));
                }
                let (argument, spec) = inner.split_once(':').unwrap_or((inner.as_str(), ""));
                let argument = argument.trim();
                let selector = if argument.is_empty() {
                    Selector::Next
                } else if let Ok(index) = argument.parse() {
                    Selector::Index(index)
                } else {
                    Selector::Name(argument.to_owned())
                };
                pieces.push(Piece::Arg { selector, spec: parse_spec(spec)? });
            }
            '}' => return Err("an unmatched `}`".into()),
            other => literal.push(other),
        }
    }
    if !literal.is_empty() {
        pieces.push(Piece::Text(literal));
    }
    Ok(pieces)
}

fn parse_spec(text: &str) -> Result<Spec, String> {
    let mut spec = Spec::default();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    let is_align = |ch: char| matches!(ch, '<' | '>' | '^');
    if chars.len() >= 2 && is_align(chars[1]) {
        spec.fill = Some(chars[0]);
        spec.align = Some(chars[1]);
        index = 2;
    } else if !chars.is_empty() && is_align(chars[0]) {
        spec.align = Some(chars[0]);
        index = 1;
    }
    if chars.get(index) == Some(&'+') {
        spec.sign = true;
        index += 1;
    } else if chars.get(index) == Some(&'-') {
        index += 1;
    }
    if chars.get(index) == Some(&'#') {
        spec.alternate = true;
        index += 1;
    }
    if chars.get(index) == Some(&'0') {
        spec.zero = true;
        index += 1;
    }
    let digits: String = chars[index..].iter().take_while(|ch| ch.is_ascii_digit()).collect();
    if !digits.is_empty() {
        spec.width = digits.parse().ok();
        index += digits.len();
    }
    if chars.get(index) == Some(&'.') {
        index += 1;
        let digits: String = chars[index..].iter().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() {
            return Err("a precision needs digits (`.*` and `.name$` are not in the subset)".into());
        }
        spec.precision = digits.parse().ok();
        index += digits.len();
    }
    let kind: String = chars[index..].iter().collect();
    if chars.get(index) == Some(&'$') || kind.contains('$') {
        return Err("`name$` widths are not in the subset".into());
    }
    if !matches!(kind.as_str(), "" | "?" | "x" | "X" | "b" | "o") {
        return Err(format!("the `{kind}` format is not in the subset"));
    }
    spec.kind = kind;
    Ok(spec)
}

// --------------------------------------------------- framework structs ----

/// A struct literal of a framework type (or, for data from outside the
/// module, an object with the fields as written).
pub(crate) fn framework_struct(
    cx: &mut Cx<'_>,
    literal: &mut syn::ExprStruct,
    owner: &str,
    name: &str,
    expect: Option<&Ty>,
) -> R<V> {
    let span = literal.span();
    let variant = owner.starts_with(char::is_uppercase);
    if variant && !matches!(owner, "Control" | "AccessibilityRole") {
        return cx.fail(
            span,
            &format!("`{owner}::{name} {{ .. }}`"),
            "the client module declares no such variant",
        );
    }
    let (fields, ty, wrap): (Vec<(String, Ty)>, Ty, Option<String>) = match (owner, name) {
        (_, "EdgeInsets" | "Margin" | "Typography" | "KeyModifiers") => {
            let ty = match name {
                "EdgeInsets" => Ty::Insets,
                "Margin" => Ty::Margin,
                "Typography" => Ty::Typography,
                _ => Ty::Modifiers,
            };
            (framework_struct_fields(name).unwrap_or_default(), ty, None)
        }
        (_, "GridPlacement") => (
            vec![
                ("row".into(), USIZE),
                ("column".into(), USIZE),
                ("row_span".into(), USIZE),
                ("column_span".into(), USIZE),
            ],
            Ty::Placement,
            None,
        ),
        ("Control", variant) => {
            let fields: Vec<(String, Ty)> = match variant {
                "Checkbox" => vec![("label".into(), Ty::Str), ("checked".into(), Ty::Bool)],
                "Radio" => vec![("label".into(), Ty::Str), ("selected".into(), Ty::Bool)],
                "Toggle" => vec![("label".into(), Ty::Str), ("on".into(), Ty::Bool)],
                "Slider" | "Spinner" => vec![
                    ("value".into(), Ty::Int(IntK::I64)),
                    ("min".into(), Ty::Int(IntK::I64)),
                    ("max".into(), Ty::Int(IntK::I64)),
                ],
                "Progress" => vec![("percent".into(), Ty::Opt(Box::new(Ty::Int(IntK::U8))))],
                "Select" => vec![
                    ("options".into(), Ty::Vec(Box::new(Ty::Str))),
                    ("selected".into(), Ty::Opt(Box::new(USIZE))),
                ],
                "ListBox" => vec![
                    ("items".into(), Ty::Vec(Box::new(Ty::Str))),
                    ("selected".into(), Ty::Opt(Box::new(USIZE))),
                ],
                "DatePicker" => vec![("date".into(), Ty::Date)],
                "Link" => vec![("text".into(), Ty::Str)],
                "MultilineText" => vec![("value".into(), Ty::Str)],
                other => {
                    return cx.fail(
                        span,
                        &format!("`Control::{other}`"),
                        "images are not in the subset",
                    );
                }
            };
            (fields, Ty::Control, Some(variant.to_owned()))
        }
        ("AccessibilityRole", "Heading") => {
            (vec![("level".into(), Ty::Int(IntK::U8))], Ty::Role, Some("Heading".into()))
        }
        _ => {
            // Data from outside the module, written field by field: an
            // object with the fields as named (serde's default shape).
            let mut pre = Seq::new();
            let mut members = Vec::new();
            for field in &mut literal.fields {
                let syn::Member::Named(member) = &field.member else {
                    return cx.fail(field.span(), "a numbered field", "name the field");
                };
                members.push(unraw(member));
                let value = cx.expr(&mut field.expr, None)?;
                pre.add(cx, value);
            }
            let fields: Vec<String> = members
                .iter()
                .zip(pre.operands())
                .map(|(member, js)| format!("{}: {js}", string(member)))
                .collect();
            if literal.rest.is_some() {
                return cx.fail(
                    span,
                    "`..` on a type from outside the module",
                    "write every field",
                );
            }
            let _ = expect;
            return Ok(
                pre.finish(format!("{{ {} }}", fields.join(", ")), Ty::Opaque(name.to_owned()))
            );
        }
    };
    // Fields in written order, then `..base` (F29), as Rust evaluates them.
    let mut pre = Seq::new();
    let mut members = Vec::new();
    for field in &mut literal.fields {
        let syn::Member::Named(member) = &field.member else {
            return cx.fail(field.span(), "a numbered field", "name the field");
        };
        let member = unraw(member);
        let Some((_, field_ty)) = fields.iter().find(|(name, _)| *name == member) else {
            return cx.fail(
                field.span(),
                &format!("`{member}`"),
                &format!("`{name}` has no such field"),
            );
        };
        let field_ty = field_ty.clone();
        let value = cx.expr(&mut field.expr, Some(&field_ty))?;
        let value = value.map(|js| {
            if field_ty == Ty::Str {
                format!("String({js})")
            } else if matches!(field_ty, Ty::Vec(_)) {
                format!("[...{js}].map(($x) => $x)")
            } else {
                js.to_owned()
            }
        });
        pre.add(cx, value);
        members.push(member);
    }
    pre.settle(cx);
    let values: Vec<String> =
        members.iter().zip(pre.operands()).map(|(member, js)| format!("{member}: {js}")).collect();
    let object = if let Some(rest) = &mut literal.rest {
        let base = if crate::expr::is_default_call(rest) {
            match cx.module.default_js(&ty, span) {
                Ok(js) => js,
                Err(error) => {
                    cx.error(error);
                    return Err(());
                }
            }
        } else {
            let value = cx.expr(rest, Some(&ty))?;
            let index = pre.add(cx, value);
            format!("rn.clone({})", pre.get(index))
        };
        format!("{{ ...{base}, {} }}", values.join(", "))
    } else {
        format!("{{ {} }}", values.join(", "))
    };
    let js = match wrap {
        Some(_) if ty == Ty::Role => {
            let level: String = values
                .first()
                .and_then(|value| value.split_once(": "))
                .map_or("1".into(), |(_, level)| level.to_owned());
            format!("{{ Heading: {level} }}")
        }
        Some(variant) => format!("{{ {}: {object} }}", string(&variant)),
        None => object,
    };
    Ok(pre.finish(js, ty))
}
