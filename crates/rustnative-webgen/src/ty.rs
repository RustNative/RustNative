//! The types the client subset knows, and how a Rust type is read into one.
//!
//! The translator needs static types where the two languages differ: an
//! integer's width decides its overflow check, `/` means truncating
//! division for integers and not for floats, `+` concatenates strings, and
//! `==` compares structure for data and identity for primitives. Anything
//! whose type the translator cannot see is [`Ty::Opaque`], and an operation
//! whose meaning depends on a type it cannot see is refused.

use std::fmt;

use crate::emit::unraw;

/// An integer's kind; `Var` is a literal whose kind later use decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntK {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
    Var(u32),
}

impl IntK {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "isize" => Self::Isize,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "usize" => Self::Usize,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 | Self::Var(_) => "i32",
            Self::I64 => "i64",
            Self::Isize => "isize",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
        }
    }
}

/// A float type; `Var` is a literal's whose type is not known yet, as an
/// integer's is (web review 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatK {
    F32,
    F64,
    Var(u32),
}

impl FloatK {
    /// Its name; a literal nothing decides is an `f64`, as in Rust.
    pub fn name(self) -> &'static str {
        if self == Self::F32 { "f32" } else { "f64" }
    }
}

/// The framework's types (and the standard library's errors) by name: what
/// each is here, and whether it is `Copy`, which
/// `every_framework_type_is_copied_as_rust_copies_it` holds to the types
/// themselves (L7-F12). A type that is not here is [`Ty::Opaque`].
pub static FRAMEWORK: &[(&str, Ty, bool)] = &[
    ("Node", Ty::Node, false),
    ("NodeId", Ty::NodeId, true),
    ("RelationTarget", Ty::Relation, true),
    ("Event", Ty::Event, false),
    ("KeyCode", Ty::KeyCode, true),
    ("KeyModifiers", Ty::Modifiers, true),
    ("CalendarDate", Ty::Date, true),
    ("Lifecycle", Ty::Lifecycle, true),
    ("LayoutStyle", Ty::Layout, true),
    ("SizeMode", Ty::SizeMode, true),
    ("EdgeInsets", Ty::Insets, true),
    ("Margin", Ty::Margin, true),
    ("Constraints", Ty::Constraints, true),
    ("Alignment", Ty::Alignment, true),
    ("Overflow", Ty::Overflow, true),
    ("LayoutDirection", Ty::Direction, true),
    ("GridPlacement", Ty::Placement, true),
    ("ColumnStyle", Ty::Container, true),
    ("RowStyle", Ty::Container, true),
    ("GridStyle", Ty::Grid, false),
    ("Track", Ty::Track, true),
    ("VirtualListStyle", Ty::VirtualList, true),
    ("ItemExtent", Ty::Extent, true),
    ("Axis", Ty::Axis, true),
    ("AccessibilityInfo", Ty::A11y, false),
    ("AccessibilityRole", Ty::Role, true),
    ("AccessibleAction", Ty::Action, false),
    ("CheckedState", Ty::Checked, true),
    ("LiveRegion", Ty::Live, true),
    ("VisualStyle", Ty::Visual, false),
    ("Color", Ty::Color, true),
    ("Typography", Ty::Typography, false),
    ("ControlState", Ty::ControlState, true),
    ("Cursor", Ty::Cursor, true),
    ("InputInterest", Ty::Input, true),
    ("GesturePolicy", Ty::Policy, true),
    ("Control", Ty::Control, false),
    ("DeclarationSet", Ty::Decl, true),
    ("ServerFnError", Ty::ServerFnError, false),
    ("CapabilityError", Ty::CapabilityError, false),
    ("ParseIntError", Ty::ParseError, false),
    ("ParseFloatError", Ty::ParseError, false),
    ("ParseBoolError", Ty::ParseError, false),
    ("PointerEvent", Ty::Pointer, false),
    ("Point", Ty::Point, true),
    ("PointerKind", Ty::PointerKind, true),
    ("PointerButton", Ty::PointerButton, true),
    ("PointerButtons", Ty::PointerButtons, true),
    ("WheelDelta", Ty::Wheel, true),
    ("Composition", Ty::Composition, false),
    ("ClipboardAction", Ty::Clipboard, false),
    ("Position", Ty::Position, true),
    ("PermissionState", Ty::Permission, true),
    ("FileData", Ty::FileData, false),
    ("SocketEvent", Ty::SocketEvent, false),
];

/// A type in the client subset.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Ty {
    Int(IntK),
    Float(FloatK),
    Bool,
    Char,
    Str,
    #[default]
    Unit,
    Vec(Box<Ty>),
    /// A fixed-size array `[T; N]`: a `Vec` in JavaScript, but `Copy` when
    /// its element is (L7-F12).
    Array(Box<Ty>),
    /// `&mut T` where a value crosses a function boundary, sits in an
    /// `Option`, or is an iterator's item: a cell (`{ $v }`) whose `$v`
    /// reads and writes the place it borrows. A `&mut` held in a variable
    /// is that place itself (see `Binding::mut_ref`). Shared references
    /// are read as what they refer to.
    Mut(Box<Ty>),
    Opt(Box<Ty>),
    Res(Box<Ty>, Box<Ty>),
    Tuple(Vec<Ty>),
    /// A struct or enum defined in the client module.
    Adt(String),
    /// An iterator, pulled lazily as Rust pulls one (an `rn.It`), and
    /// whether pulling it runs a `map` closure. Rust's `Zip` of
    /// random-access sides skips the receiver's extra pull, so its closure
    /// runs once fewer than the order every other adapter pulls in; `zip`
    /// refuses such a receiver however it arrives (a binding, a block, an
    /// adapter after the `map`) (L7-F12).
    Iter(Box<Ty>, bool),
    /// A function value (a closure, a variant constructor, a `fn`): its
    /// parameters, where they are known (empty where not), and its result.
    /// An indirect call lowers its arguments against the parameters, so a
    /// `&mut` parameter takes a cell, as a named call does (L7-F12).
    Fn(Vec<Ty>, Box<Ty>),
    // Framework types.
    Node,
    NodeId,
    /// `RelationTarget`, by the text it serializes as.
    Relation,
    Event,
    Effects(Box<Ty>),
    KeyCode,
    Modifiers,
    Date,
    Lifecycle,
    Layout,
    SizeMode,
    Insets,
    Margin,
    Constraints,
    Alignment,
    Overflow,
    Direction,
    Placement,
    Container,
    Grid,
    Track,
    VirtualList,
    Extent,
    Axis,
    A11y,
    Role,
    /// `AccessibleAction`, by its kind's name.
    Action,
    Checked,
    Live,
    Visual,
    Color,
    Typography,
    ControlState,
    Cursor,
    /// `InputInterest`: what input a node wants, and its gesture policy.
    Input,
    /// `GesturePolicy`.
    Policy,
    Control,
    Decl,
    ServerFnError,
    ParseError,
    /// Why an effect did not do what was asked.
    CapabilityError,
    /// `PointerEvent`: read through its accessors.
    Pointer,
    Point,
    PointerKind,
    PointerButton,
    PointerButtons,
    Wheel,
    Composition,
    Clipboard,
    // Capability results (`rustnative_web::capability`).
    Position,
    Permission,
    FileData,
    SocketEvent,
    /// A type the translator cannot see into.
    Opaque(String),
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(kind) => f.write_str(kind.name()),
            Self::Float(kind) => f.write_str(kind.name()),
            Self::Bool => f.write_str("bool"),
            Self::Char => f.write_str("char"),
            Self::Str => f.write_str("String"),
            Self::Unit => f.write_str("()"),
            Self::Vec(inner) => write!(f, "Vec<{inner}>"),
            Self::Array(inner) => write!(f, "[{inner}; _]"),
            Self::Mut(inner) => write!(f, "&mut {inner}"),
            Self::Opt(inner) => write!(f, "Option<{inner}>"),
            Self::Res(ok, err) => write!(f, "Result<{ok}, {err}>"),
            Self::Tuple(items) => {
                let items: Vec<String> = items.iter().map(ToString::to_string).collect();
                write!(f, "({})", items.join(", "))
            }
            Self::Adt(name) | Self::Opaque(name) => f.write_str(name),
            Self::Iter(inner, _) => write!(f, "an iterator over {inner}"),
            Self::Fn(_, output) => write!(f, "a function returning {output}"),
            Self::Effects(message) => write!(f, "Effects<{message}>"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl Ty {
    /// An iterator over `item` whose pulls run no `map` closure.
    pub fn iter_over(item: Ty) -> Self {
        Self::Iter(Box::new(item), false)
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::Int(_) | Self::Float(_))
    }

    /// Whether this is, or holds, an `Option` whose `Some` would be the
    /// same JavaScript value as `None`: `Option<()>`, `Option<Option<T>>`,
    /// or an `Option` of a type `nullable` says can be `null` (L7-F12).
    pub fn collapsing_option(&self, nullable: &dyn Fn(&Ty) -> bool) -> bool {
        match self {
            Self::Opt(inner) => nullable(inner) || inner.collapsing_option(nullable),
            Self::Vec(inner) | Self::Array(inner) | Self::Iter(inner, _) | Self::Mut(inner) => {
                inner.collapsing_option(nullable)
            }
            Self::Fn(params, output) => {
                params.iter().any(|param| param.collapsing_option(nullable))
                    || output.collapsing_option(nullable)
            }
            Self::Res(ok, err) => ok.collapsing_option(nullable) || err.collapsing_option(nullable),
            Self::Tuple(items) => items.iter().any(|item| item.collapsing_option(nullable)),
            _ => false,
        }
    }

    /// The vector an array is in JavaScript; every other type as it is.
    #[must_use]
    pub fn unarray(&self) -> Ty {
        match self {
            Self::Array(inner) => Self::Vec(inner.clone()),
            other => other.clone(),
        }
    }

    /// Whether this is a framework type that is `Copy`.
    pub fn is_framework_copy(&self) -> bool {
        FRAMEWORK.iter().any(|(_, ty, copy)| *copy && ty == self)
    }

    /// Whether values of this type are JavaScript primitives, compared by
    /// `===` and copied by assignment.
    pub fn is_primitive(&self) -> bool {
        matches!(
            self,
            Self::Int(_)
                | Self::Float(_)
                | Self::Bool
                | Self::Char
                | Self::Str
                | Self::Unit
                | Self::NodeId
                | Self::Relation
                | Self::Alignment
                | Self::Overflow
                | Self::Direction
                | Self::Axis
                | Self::Checked
                | Self::Live
                | Self::ControlState
                | Self::Cursor
                | Self::Lifecycle
                | Self::PointerKind
                | Self::PointerButton
                | Self::PointerButtons
                | Self::Permission
        )
    }

    /// Whether this is, or holds, a type that is not known yet.
    pub fn is_unseen(&self) -> bool {
        match self {
            Self::Opaque(name) => name == "_",
            Self::Vec(inner) | Self::Array(inner) | Self::Opt(inner) => inner.is_unseen(),
            Self::Tuple(items) => items.iter().any(Self::is_unseen),
            Self::Res(ok, err) => ok.is_unseen() || err.is_unseen(),
            _ => false,
        }
    }

    /// The element type of an iterable.
    pub fn element(&self) -> Option<Ty> {
        match self {
            Self::Vec(inner) | Self::Array(inner) | Self::Iter(inner, _) => Some((**inner).clone()),
            Self::Opt(inner) => Some((**inner).clone()),
            Self::Str => Some(Self::Char),
            _ => None,
        }
    }

    /// The display kind `rn.display` takes.
    pub fn display_kind(&self) -> &'static str {
        match self {
            Self::Float(kind) => kind.name(),
            Self::Int(_) => "int",
            Self::Str | Self::NodeId => "str",
            Self::Char => "char",
            Self::Bool => "bool",
            _ => "any",
        }
    }
}

/// The last segment of a path, as a string.
pub fn last_segment(path: &syn::Path) -> String {
    path.segments.last().map(|segment| unraw(&segment.ident)).unwrap_or_default()
}

/// A path as it was written, `users::Remove`, without its arguments' spaces
/// and the `r#` of a name.
pub fn written(path: &syn::Path) -> String {
    quote::quote!(#path).to_string().replace(' ', "").replace("r#", "")
}

/// Whether the segment of `path` before its last `after` ones names an item
/// of the client module, if it has one of that name: `Item` and
/// `self::Item` do, `super::Item` and `users::Item` name another (web
/// review 3).
pub fn is_own(path: &syn::Path, after: usize) -> bool {
    let before = path.segments.len().saturating_sub(after + 1);
    path.leading_colon.is_none() && path.segments.iter().take(before).all(|it| it.ident == "self")
}

fn generic_args(segment: &syn::PathSegment) -> Vec<&syn::Type> {
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(arguments) => arguments
            .args
            .iter()
            .filter_map(|argument| match argument {
                syn::GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads a Rust type, given the names of the module's own types.
pub fn read(ty: &syn::Type, local: &dyn Fn(&str) -> bool) -> Ty {
    match ty {
        syn::Type::Reference(reference) if reference.mutability.is_some() => {
            Ty::Mut(Box::new(read(&reference.elem, local)))
        }
        syn::Type::Reference(reference) => read(&reference.elem, local),
        syn::Type::Paren(paren) => read(&paren.elem, local),
        syn::Type::Group(group) => read(&group.elem, local),
        syn::Type::Tuple(tuple) if tuple.elems.is_empty() => Ty::Unit,
        syn::Type::Tuple(tuple) => {
            Ty::Tuple(tuple.elems.iter().map(|ty| read(ty, local)).collect())
        }
        syn::Type::Slice(slice) => Ty::Vec(Box::new(read(&slice.elem, local))),
        syn::Type::Array(array) => Ty::Array(Box::new(read(&array.elem, local))),
        // `fn(&mut i32) -> u8`, `impl Fn(&mut i32)`, `dyn FnMut(&mut i32)`.
        syn::Type::BareFn(function) => Ty::Fn(
            function.inputs.iter().map(|input| read(&input.ty, local)).collect(),
            Box::new(match &function.output {
                syn::ReturnType::Default => Ty::Unit,
                syn::ReturnType::Type(_, ty) => read(ty, local),
            }),
        ),
        syn::Type::ImplTrait(syn::TypeImplTrait { bounds, .. })
        | syn::Type::TraitObject(syn::TypeTraitObject { bounds, .. }) => bounds
            .iter()
            .find_map(|bound| match bound {
                syn::TypeParamBound::Trait(bound) => {
                    let segment = bound.path.segments.last()?;
                    let syn::PathArguments::Parenthesized(args) = &segment.arguments else {
                        return None;
                    };
                    matches!(unraw(&segment.ident).as_str(), "Fn" | "FnMut" | "FnOnce").then(|| {
                        Ty::Fn(
                            args.inputs.iter().map(|ty| read(ty, local)).collect(),
                            Box::new(match &args.output {
                                syn::ReturnType::Default => Ty::Unit,
                                syn::ReturnType::Type(_, ty) => read(ty, local),
                            }),
                        )
                    })
                }
                _ => None,
            })
            .unwrap_or_else(|| Ty::Opaque(quote::quote!(#ty).to_string())),
        syn::Type::Path(path) if path.qself.is_none() => {
            let Some(segment) = path.path.segments.last() else { return Ty::Opaque("?".into()) };
            let name = unraw(&segment.ident);
            let args = generic_args(segment);
            let arg =
                |index: usize| args.get(index).map_or(Ty::Opaque("_".into()), |ty| read(ty, local));
            if let Some(kind) = IntK::from_name(&name) {
                return Ty::Int(kind);
            }
            // A module type shadows a framework type of the same name, as
            // it does in Rust (L7-F12: `Point`, `Color`, `Event` were read
            // as the framework's).
            let own = is_own(&path.path, 0);
            if own && local(&name) {
                return Ty::Adt(name);
            }
            match name.as_str() {
                "f64" => Ty::Float(FloatK::F64),
                "f32" => Ty::Float(FloatK::F32),
                "bool" => Ty::Bool,
                "char" => Ty::Char,
                "String" | "str" => Ty::Str,
                "Vec" | "VecDeque" => Ty::Vec(Box::new(arg(0))),
                "Option" => Ty::Opt(Box::new(arg(0))),
                "Result" => Ty::Res(Box::new(arg(0)), Box::new(arg(1))),
                "Box" | "Rc" | "Arc" | "Cow" => arg(0),
                "Effects" => Ty::Effects(Box::new(arg(0))),
                "Self" => Ty::Opaque("Self".into()),
                // Another item of the same name.
                other if local(other) && !crate::framework::is_root(&path.path) => {
                    Ty::Opaque(written(&path.path))
                }
                other => FRAMEWORK
                    .iter()
                    .find(|(name, ..)| *name == other)
                    .map_or_else(|| Ty::Opaque(other.to_owned()), |(_, ty, _)| ty.clone()),
            }
        }
        _ => Ty::Opaque(quote::quote!(#ty).to_string()),
    }
}
