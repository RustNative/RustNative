//! Model values as the Rust expressions that construct them — what the
//! `classes!`/`styles!` macros and `rustnative_build::compile_styles` write.
//! `krate` is the path the output names the model through, normally
//! `::rustnative_core`, which re-exports it as `style::decl`.

use proc_macro2::TokenStream;
use quote::quote;

use crate::model::{
    Color, Condition, ConditionalDeclaration, Direction, Fixed, Keyword, Length, Pointer, Scheme,
    ShadowLayer, State, StyleProperty, StyleValue,
};
use crate::vocabulary::ProjectTheme;

fn ident(name: &str) -> proc_macro2::Ident {
    proc_macro2::Ident::new(name, proc_macro2::Span::call_site())
}

fn fixed(value: Fixed, path: &TokenStream) -> TokenStream {
    let milli = value.milli();
    quote!(#path::Fixed::from_milli(#milli))
}

fn color(value: Color, path: &TokenStream) -> TokenStream {
    let Color { red, green, blue, alpha } = value;
    quote!(#path::Color::rgba(#red, #green, #blue, #alpha))
}

fn option<T>(value: Option<T>, emit: impl Fn(T) -> TokenStream) -> TokenStream {
    value.map_or_else(
        || quote!(::core::option::Option::None),
        |value| {
            let inner = emit(value);
            quote!(::core::option::Option::Some(#inner))
        },
    )
}

fn condition(value: &Condition, path: &TokenStream) -> TokenStream {
    let state = option(value.state, |state| {
        let variant = ident(match state {
            State::Hover => "Hover",
            State::Focus => "Focus",
            State::FocusVisible => "FocusVisible",
            State::Active => "Active",
            State::Disabled => "Disabled",
        });
        quote!(#path::State::#variant)
    });
    let scheme = option(value.scheme, |scheme| {
        let variant = ident(match scheme {
            Scheme::Light => "Light",
            Scheme::Dark => "Dark",
        });
        quote!(#path::Scheme::#variant)
    });
    let min_width = option(value.min_width, |width| quote!(#width));
    let direction = option(value.direction, |direction| {
        let variant = ident(match direction {
            Direction::Ltr => "Ltr",
            Direction::Rtl => "Rtl",
        });
        quote!(#path::Direction::#variant)
    });
    let reduced_motion = option(value.reduced_motion, |reduced| quote!(#reduced));
    let pointer = option(value.pointer, |pointer| {
        let variant = ident(match pointer {
            Pointer::Fine => "Fine",
            Pointer::Coarse => "Coarse",
        });
        quote!(#path::Pointer::#variant)
    });
    quote!(#path::Condition {
        state: #state,
        scheme: #scheme,
        min_width: #min_width,
        direction: #direction,
        reduced_motion: #reduced_motion,
        pointer: #pointer,
    })
}

fn property(value: StyleProperty, path: &TokenStream) -> TokenStream {
    let variant = ident(&format!("{value:?}"));
    quote!(#path::StyleProperty::#variant)
}

fn shadow(layer: &ShadowLayer, path: &TokenStream) -> TokenStream {
    let (x, y, blur, spread) = (
        fixed(layer.x, path),
        fixed(layer.y, path),
        fixed(layer.blur, path),
        fixed(layer.spread, path),
    );
    let color = color(layer.color, path);
    let inset = layer.inset;
    quote!(#path::ShadowLayer { x: #x, y: #y, blur: #blur, spread: #spread, color: #color, inset: #inset })
}

/// A value's constructor.
#[must_use]
pub fn value(value: &StyleValue, krate: &TokenStream) -> TokenStream {
    let path = quote!(#krate::style::decl);
    let path = &path;
    match value {
        StyleValue::Color(c) => {
            let c = color(*c, path);
            quote!(#path::StyleValue::Color(#c))
        }
        StyleValue::Length(length) | StyleValue::Computed(length) => {
            let (unit, amount) = match length {
                Length::Px(v) => ("Px", v),
                Length::Rem(v) => ("Rem", v),
                Length::Em(v) => ("Em", v),
            };
            let unit = ident(unit);
            let amount = fixed(*amount, path);
            let variant = match value {
                StyleValue::Computed(_) => ident("Computed"),
                _ => ident("Length"),
            };
            quote!(#path::StyleValue::#variant(#path::Length::#unit(#amount)))
        }
        StyleValue::Number(n) => {
            let n = fixed(*n, path);
            quote!(#path::StyleValue::Number(#n))
        }
        StyleValue::Keyword(keyword) => {
            let variant = ident(match keyword {
                Keyword::Auto => "Auto",
                Keyword::Fill => "Fill",
                Keyword::Start => "Start",
                Keyword::Center => "Center",
                Keyword::End => "End",
                Keyword::Stretch => "Stretch",
                Keyword::Visible => "Visible",
                Keyword::Clip => "Clip",
                Keyword::Scroll => "Scroll",
                Keyword::Hidden => "Hidden",
                Keyword::Shown => "Shown",
            });
            quote!(#path::StyleValue::Keyword(#path::Keyword::#variant))
        }
        StyleValue::Family(family) => {
            let family = family.as_ref();
            quote!(#path::StyleValue::Family(::std::borrow::Cow::Borrowed(#family)))
        }
        StyleValue::Shadow(layers) => {
            let layers = layers.iter().map(|layer| shadow(layer, path));
            quote!(#path::StyleValue::Shadow(::std::borrow::Cow::Borrowed(&[#(#layers),*])))
        }
        StyleValue::Token(name) => {
            let name = name.as_ref();
            quote!(#path::StyleValue::Token(::std::borrow::Cow::Borrowed(#name)))
        }
        StyleValue::Scaled(name, factor) => {
            let name = name.as_ref();
            let factor = fixed(*factor, path);
            quote!(#path::StyleValue::Scaled(::std::borrow::Cow::Borrowed(#name), #factor))
        }
        StyleValue::Faded(name, percent) => {
            let name = name.as_ref();
            quote!(#path::StyleValue::Faded(::std::borrow::Cow::Borrowed(#name), #percent))
        }
    }
}

/// A `DeclarationSet` expression over a `static` holding `declarations`,
/// with `prelude` (items or statements) at the start of its block.
/// `sources` names the class or declaration each came from (one per
/// declaration, or empty when unknown); `declared` says the set was
/// written as declarations rather than classes.
///
/// # Panics
///
/// When `sources` is neither empty nor one per declaration.
#[must_use]
pub fn declaration_set(
    declarations: &[ConditionalDeclaration],
    sources: &[String],
    declared: bool,
    krate: &TokenStream,
    prelude: &TokenStream,
) -> TokenStream {
    let path = quote!(#krate::style::decl);
    let count = declarations.len();
    let items = declarations.iter().map(|declaration| {
        let condition = condition(&declaration.condition, &path);
        let property = property(declaration.declaration.property, &path);
        let value = value(&declaration.declaration.value, krate);
        quote!(#path::ConditionalDeclaration {
            condition: #condition,
            declaration: #path::Declaration { property: #property, value: #value },
        })
    });
    // One source per declaration, or none: anything else is a caller's
    // bug, and silently dropping the provenance would hide it (`L1-F15`).
    // In a proc macro this panic is a compile error.
    assert!(
        sources.is_empty() || sources.len() == count,
        "{} sources for {count} declarations",
        sources.len()
    );
    let source_count = sources.len();
    let kind = if declared { quote!(Declarations) } else { quote!(Classes) };
    quote!({
        #prelude
        static DECLARATIONS: [#path::ConditionalDeclaration; #count] = [#(#items),*];
        static SOURCES: [&str; #source_count] = [#(#sources),*];
        #path::DeclarationSet::from_sources(&DECLARATIONS, &SOURCES, #path::SetKind::#kind)
    })
}

/// A `TokenTable` expression: the defaults with a project's changes
/// applied, in [`ProjectTheme::apply`]'s order (cleared namespaces, removed
/// tokens, then set ones), so the run-time theme is the table the build
/// checked against (`L1-F8`).
#[must_use]
pub fn token_table(theme: &ProjectTheme, krate: &TokenStream) -> TokenStream {
    let path = quote!(#krate::style::decl);
    let cleared = &theme.cleared;
    let removed = &theme.removed;
    let set = theme.set.iter().map(|(name, token)| {
        let token = value(token, krate);
        quote!(.with(#name, #token))
    });
    quote!(#path::TokenTable::defaults() #(.without_namespace(#cleared))* #(.without(#removed))* #(#set)*)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vocabulary;

    /// `tokens` with no white space, and without the path of the model.
    fn text(tokens: &TokenStream) -> String {
        let text: String = tokens.to_string().split_whitespace().collect();
        text.replace("k::style::decl::", "").replace("::std::borrow::Cow::Borrowed", "")
    }

    #[test]
    fn a_value_is_written_as_what_constructs_it() {
        for (declaration, written) in [
            ("color: #01020304", "StyleValue::Color(Color::rgba(1u8,2u8,3u8,4u8))"),
            ("width: 1.5px", "StyleValue::Length(Length::Px(Fixed::from_milli(1500i32)))"),
            ("width: 2rem", "StyleValue::Length(Length::Rem(Fixed::from_milli(2000i32)))"),
            ("width: 3em", "StyleValue::Length(Length::Em(Fixed::from_milli(3000i32)))"),
            ("opacity: 0.5", "StyleValue::Number(Fixed::from_milli(500i32))"),
            ("width: auto", "StyleValue::Keyword(Keyword::Auto)"),
            ("width: 100%", "StyleValue::Keyword(Keyword::Fill)"),
            ("align-self: start", "StyleValue::Keyword(Keyword::Start)"),
            ("align-self: center", "StyleValue::Keyword(Keyword::Center)"),
            ("align-self: end", "StyleValue::Keyword(Keyword::End)"),
            ("align-self: stretch", "StyleValue::Keyword(Keyword::Stretch)"),
            ("overflow: visible", "StyleValue::Keyword(Keyword::Visible)"),
            ("overflow: hidden", "StyleValue::Keyword(Keyword::Clip)"),
            ("overflow: scroll", "StyleValue::Keyword(Keyword::Scroll)"),
            ("display: none", "StyleValue::Keyword(Keyword::Hidden)"),
            ("display: flex", "StyleValue::Keyword(Keyword::Shown)"),
            ("font-family: serif", "StyleValue::Family((\"serif\"))"),
            ("color: var(--color-black)", "StyleValue::Token((\"color-black\"))"),
            (
                "gap: calc(var(--spacing) * 2)",
                "StyleValue::Scaled((\"spacing\"),Fixed::from_milli(2000i32))",
            ),
            (
                "color: color-mix(in oklab, var(--color-black) 50%, transparent)",
                "StyleValue::Faded((\"color-black\"),50u8)",
            ),
            (
                "box-shadow: inset 1px 2px 3px 4px #000",
                "StyleValue::Shadow((&[ShadowLayer{x:Fixed::from_milli(1000i32),\
                 y:Fixed::from_milli(2000i32),blur:Fixed::from_milli(3000i32),\
                 spread:Fixed::from_milli(4000i32),color:Color::rgba(0u8,0u8,0u8,255u8),inset:true}]))",
            ),
        ] {
            let lowered = Vocabulary::defaults().resolve_declarations(declaration);
            let lowered = lowered.unwrap_or_else(|errors| panic!("{declaration}: {errors:?}"));
            let tokens = value(&lowered[0].declaration.value, &quote!(k));
            let written: String = written.split_whitespace().collect();
            assert_eq!(text(&tokens), written, "{declaration}");
        }
        let computed = StyleValue::Computed(Length::Px(Fixed::ONE));
        let written = "StyleValue::Computed(Length::Px(Fixed::from_milli(1000i32)))";
        assert_eq!(text(&value(&computed, &quote!(k))), written);
    }

    #[test]
    fn a_set_is_written_with_its_conditions_and_sources() {
        let some =
            |part: &str, value: &str| format!("{part}:::core::option::Option::Some({value})");
        for (variant, part, value) in [
            ("hover", "state", "State::Hover"),
            ("focus", "state", "State::Focus"),
            ("focus-visible", "state", "State::FocusVisible"),
            ("active", "state", "State::Active"),
            ("disabled", "state", "State::Disabled"),
            ("dark", "scheme", "Scheme::Dark"),
            ("light", "scheme", "Scheme::Light"),
            ("md", "min_width", "768u32"),
            ("ltr", "direction", "Direction::Ltr"),
            ("rtl", "direction", "Direction::Rtl"),
            ("motion-safe", "reduced_motion", "false"),
            ("motion-reduce", "reduced_motion", "true"),
            ("pointer-fine", "pointer", "Pointer::Fine"),
            ("pointer-coarse", "pointer", "Pointer::Coarse"),
        ] {
            let light = "@custom-variant light (@media (prefers-color-scheme: light));";
            let lowered = Vocabulary::with_style_file(light)
                .and_then(|vocabulary| vocabulary.resolve_classes(&format!("{variant}:bg-black")))
                .unwrap_or_else(|errors| panic!("{variant}: {errors:?}"));
            let set = |sources: &[String], declared| {
                text(&declaration_set(&lowered, sources, declared, &quote!(k), &quote!(first;)))
            };
            let written = set(&["a b".to_owned()], true);
            assert!(written.starts_with("{first;staticDECLARATIONS:"), "{written}");
            assert!(written.contains(&some(part, value)), "{variant}: {written}");
            assert_eq!(written.matches("Option::None").count(), 5, "{variant}: {written}");
            assert!(written.contains("property:StyleProperty::Background,value:StyleValue::Token"));
            assert!(written.contains("SOURCES:[&str;1usize]=[\"ab\"];"), "{written}");
            assert!(written.contains("SetKind::Declarations"), "{written}");
            let written = set(&[], false);
            assert!(written.contains("SOURCES:[&str;0usize]=[];"), "{written}");
            assert!(written.contains("SetKind::Classes"), "{written}");
        }
    }

    #[test]
    fn a_theme_is_written_as_its_changes() {
        let source = "@theme { --color-*: initial; --shadow-md: initial; --color-ink: #010203; }";
        let vocabulary = Vocabulary::with_style_file(source);
        let vocabulary = vocabulary.unwrap_or_else(|errors| panic!("{errors:?}"));
        assert_eq!(
            text(&token_table(&vocabulary.project_theme(), &quote!(k))),
            "TokenTable::defaults().without_namespace(\"color-\").without(\"shadow-md\")\
             .with(\"color-ink\",StyleValue::Color(Color::rgba(1u8,2u8,3u8,255u8)))"
        );
    }
}
