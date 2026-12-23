//! The cases U33's first re-review found
//! (`.superpowers/sdd/2026-10-15-layer-solidity/U33-rereview1.md`) that a
//! caller can see; the cost cases are counted in `src/cost_tests.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::borrow::Cow;

use rustnative_i18n::{Arg, Catalogues};

// N4: Fluent trims the whitespace written around a pattern, but a string
// literal's blanks are text: `{ " " }` is how a translator keeps them.
#[test]
fn a_string_literals_blanks_are_kept_at_a_patterns_edges() {
    let source = "a = { \"  \" }indented\n\
                  b = trailing{ \" \" }\n\
                  c = { \"\\u000A\" }kept\n\
                  d =\n    { \" \" }block{ \"\\u0009\" }\n\
                  e = { $n ->\n   *[other] { \" \" }x{ \" \" }\n}\n\
                  f =    plain   \n";
    let catalogues = Catalogues::parse("en", &[("en", source)]).unwrap();
    let shown = |id: &str| catalogues.format("en", id, &[("n", Arg::Number(1))]);
    assert_eq!(shown("a"), "  indented");
    assert_eq!(shown("b"), "trailing ");
    assert_eq!(shown("c"), "\nkept");
    assert_eq!(shown("d"), " block\t");
    assert_eq!(shown("e"), " x ");
    assert_eq!(shown("f"), "plain", "the source's own whitespace is still trimmed");
}

// N5: a variable that is only shown takes `impl Into<Arg>`; everything
// `impl Into<String>` took before still converts.
#[test]
fn every_text_a_string_converts_from_is_an_arg() {
    let text = |value: &str| Arg::Text(value.to_owned());
    let name = String::from("Ada");
    let mut owned = String::from("Ada");
    assert_eq!(Arg::from(&name), text("Ada"));
    assert_eq!(Arg::from(owned.as_mut_str()), text("Ada"));
    assert_eq!(Arg::from(Cow::Borrowed("Ada")), text("Ada"));
    assert_eq!(Arg::from(Cow::<str>::Owned(name)), text("Ada"));
    assert_eq!(Arg::from(Box::<str>::from("Ada")), text("Ada"));
    assert_eq!(Arg::from('A'), text("A"));
}

// N5: integers of every width are numbers (one above `i64::MAX` is
// `Arg::Unsigned`), and a float shows its shortest digits.
#[test]
fn numbers_of_every_width_are_args() {
    assert_eq!(Arg::from(5_i8), Arg::Number(5));
    assert_eq!(Arg::from(-5_i16), Arg::Number(-5));
    assert_eq!(Arg::from(5_u8), Arg::Number(5));
    assert_eq!(Arg::from(5_u16), Arg::Number(5));
    assert_eq!(Arg::from(5_u64), Arg::Number(5));
    // Re-review 2's D3: past `i64::MAX` it is still a number.
    assert_eq!(Arg::from(u64::MAX), Arg::Unsigned(u64::MAX));
    assert_eq!(Arg::from(usize::MAX).to_string(), usize::MAX.to_string());
    assert_eq!(Arg::from(1.5_f64), Arg::Decimal(1.5, 1));
    assert_eq!(Arg::from(2.0_f64), Arg::Decimal(2.0, 0));
    assert_eq!(Arg::from(0.1_f64 + 0.2).to_string(), (0.1_f64 + 0.2).to_string());
    assert_eq!(Arg::from(f64::NAN), Arg::Text("NaN".into()));
    assert_eq!(
        Arg::from(f64::MIN_POSITIVE / 1e10).to_string(),
        (f64::MIN_POSITIVE / 1e10).to_string()
    );
}
