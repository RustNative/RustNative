//! Declaration values: numbers are finite and in range or an error
//! (indicator L1.14), every recursive grammar is bounded (L1.15), and a
//! class has one spelling.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_style::value::{parse_shadow, parse_value};
use rustnative_style::{StyleValue, ValueKind, Vocabulary};

fn refused(classes: &str) -> String {
    Vocabulary::defaults().resolve_classes(classes).unwrap_err().remove(0).message
}

// L1-F10
#[test]
fn non_finite_number_text_is_refused() {
    for (kind, text) in [
        (ValueKind::Ratio, "nan"),
        (ValueKind::Ratio, "inf"),
        (ValueKind::Weight, "NaN"),
        (ValueKind::Color, "rgb(nan 0 0)"),
        (ValueKind::Color, "hsl(inf 50% 50%)"),
        (ValueKind::Color, "oklch(0.5 0.1 infinity)"),
        (ValueKind::Length, "calc(1px / 0)"),
    ] {
        assert!(parse_value(kind, text).is_err(), "{text}");
    }
}

// L1-F10
#[test]
fn a_class_has_one_spelling_for_a_number() {
    for class in ["p-1e2", "p-+4", "p-04", "opacity-+5", "opacity-050", "bg-red-500/+50"] {
        assert!(Vocabulary::defaults().resolve_classes(class).is_err(), "{class}");
    }
    assert!(
        Vocabulary::defaults().resolve_classes("p-0.5 p-0 p-13 opacity-5 bg-red-500/50").is_ok()
    );
}

// L1-F11
#[test]
fn out_of_range_fractions_and_percentages_are_refused() {
    for (kind, text) in [
        (ValueKind::Color, "color-mix(in srgb, #f00 150%, #00f)"),
        (ValueKind::Color, "color-mix(in srgb, #f00 -10%, #00f)"),
        (ValueKind::Ratio, "2"),
        (ValueKind::Ratio, "-0.5"),
        (ValueKind::Ratio, "150%"),
        (ValueKind::Color, "rgb(0 0 0 / 2)"),
    ] {
        assert!(parse_value(kind, text).is_err(), "{text}");
    }
    assert_eq!(
        parse_value(ValueKind::Ratio, "50%").unwrap(),
        StyleValue::Number(rustnative_style::Fixed::from_milli(500))
    );
}

// L1-F12: deep nesting is an error, not a stack overflow in the compiler
// or the language server.
#[test]
fn deeply_nested_functions_are_an_error_not_an_overflow() {
    let depth = 20_000;
    let calc = format!("{}1px{}", "calc(".repeat(depth), ")".repeat(depth));
    assert!(parse_value(ValueKind::Length, &calc).is_err());
    let parens = format!("calc({}1px{})", "(".repeat(depth), ")".repeat(depth));
    assert!(parse_value(ValueKind::Length, &parens).is_err());
    let mix = format!("{}#000{}", "color-mix(in srgb, #fff, ".repeat(depth), ")".repeat(depth));
    assert!(parse_value(ValueKind::Color, &mix).is_err());
    let shadow =
        format!("0 1px {}#000{}", "color-mix(in srgb, #fff, ".repeat(depth), ")".repeat(depth));
    assert!(parse_shadow(&shadow).is_err());
    // A few levels are fine.
    assert!(parse_value(ValueKind::Length, "calc(calc((1px + 1px)) * 2)").is_ok());
}

// L1-F18
#[test]
fn arbitrary_font_values_and_underscores_say_what_they_are() {
    assert!(Vocabulary::defaults().resolve_classes("font-[900x]").is_err());
    let lowered: Vec<String> = Vocabulary::defaults()
        .resolve_classes("font-[My\\_Font] font-[Inter_Display]")
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(lowered, ["font-family: \"My_Font\"", "font-family: \"Inter Display\""]);
    let message = refused("mx-auto");
    assert!(message.contains("automatic margin"), "{message}");
}

// L1-F11 (fix round 1): `color-mix` weights are normalised as CSS Color 5
// says — a sum under 100% scales the alpha, a zero sum is invalid, and a
// faded token's percentage is its normalised weight.
#[test]
fn color_mix_weights_follow_css_normalisation() {
    use rustnative_style::Color;
    use rustnative_style::color::{ParsedColor, parse_color};
    assert_eq!(
        parse_color("color-mix(in srgb, #f00 25%, #00f 25%)").unwrap(),
        ParsedColor::Literal(Color::rgba(128, 0, 128, 128))
    );
    assert!(parse_color("color-mix(in srgb, #f00 0%, #00f 0%)").is_err());
    assert_eq!(
        parse_color("color-mix(in oklab, var(--color-blue-500) 80%, transparent 40%)").unwrap(),
        ParsedColor::Faded("color-blue-500".to_owned(), 67)
    );
    assert_eq!(
        parse_color("color-mix(in oklab, var(--color-blue-500) 25%, transparent)").unwrap(),
        ParsedColor::Faded("color-blue-500".to_owned(), 25)
    );
}
