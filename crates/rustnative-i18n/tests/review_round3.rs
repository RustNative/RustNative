//! The follow-ups U33's second re-review left
//! (`.superpowers/sdd/2026-10-15-layer-solidity/U33-rereview2.md`, D1–D3).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::fmt::Write as _;

use rustnative_i18n::{Arg, Catalogues, parse};

// D1: a chain too deep is blamed on the term it starts from, not only on
// the term where the limit was reached.
#[test]
fn a_depth_error_names_the_root_of_the_chain() {
    let mut source = String::new();
    for k in 0..40 {
        writeln!(source, "-t{k:02} = {{-t{:02}}}", k + 1).unwrap();
    }
    source.push_str("-t40 = end\nm = {-t00}\n");
    let refused = Catalogues::parse("en", &[("en", &source)]).unwrap_err();
    let errors = refused.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].message.contains("`-t00`"), "{errors:?}");
}

// D2: Fluent trims only spaces (U+0020) and line ends at a pattern's
// edges; a no-break space, an ideographic space, or a tab is text.
#[test]
fn only_spaces_are_trimmed_at_a_patterns_edges() {
    let source = "a = \u{a0}km\n\
                  b = km\u{a0}\n\
                  c = \u{3000}x\n\
                  d = { $n ->\n   *[other] \u{a0}x\u{a0}\n}\n\
                  e =\n    one\u{a0}\n    two\n\
                  f = x\t\n\
                  g =\n\tvalue\n";
    let catalogues = Catalogues::parse("en", &[("en", source)]).unwrap();
    let shown = |id: &str| catalogues.format("en", id, &[("n", Arg::Number(1))]);
    assert_eq!(shown("a"), "\u{a0}km");
    assert_eq!(shown("b"), "km\u{a0}");
    assert_eq!(shown("c"), "\u{3000}x");
    assert_eq!(shown("d"), "\u{a0}x\u{a0}");
    assert_eq!(shown("e"), "one\u{a0}\ntwo");
    assert_eq!(shown("f"), "x\t");
    assert_eq!(shown("g"), "value", "a tab still indents a continuation line");
}

// D2: a translator's comment keeps its no-break spaces too.
#[test]
fn a_comment_keeps_its_no_break_spaces() {
    let bundle = parse("# \u{a0}note\u{a0}\nh = x\n").unwrap();
    assert_eq!(bundle.messages["h"].comment.as_deref(), Some("\u{a0}note\u{a0}"));
}

const RU: &str = "n = { $n ->\n    [one] one\n    [few] few\n    [many] many\n   *[other] other\n}\n\
                  max = { $n ->\n    [18446744073709551615] the largest\n    [one] one\n    [few] few\n    [many] many\n   *[other] other\n}\n";

// D3: a whole number too large for `i64` is still a number: it selects
// its plural category and its exact key, and the host writes it.
#[test]
fn a_number_above_i64_max_selects_and_is_written_as_a_number() {
    let catalogues = Catalogues::parse("ru", &[("ru", RU)]).unwrap();
    let max = Arg::from(u64::MAX);
    assert_eq!(catalogues.format("ru", "n", &[("n", max.clone())]), "many", "n % 10 = 5");
    assert_eq!(catalogues.format("ru", "n", &[("n", Arg::from(u64::MAX - 14))]), "one", "…601");
    assert_eq!(catalogues.format("ru", "max", &[("n", max.clone())]), "the largest");
    assert_eq!(Arg::from(usize::MAX), Arg::from(u64::MAX), "usize is as wide as u64 here");
    assert_eq!(max.to_string(), "18446744073709551615");
    let shown = Catalogues::parse("ru", &[("ru", "s = { $n }\n")]).unwrap().format_with(
        "ru",
        "s",
        &[("n", max)],
        &|value, digits| format!("host({value:e}, {digits})"),
    );
    assert_eq!(shown, "host(1.8446744073709552e19, 0)");
}

// D3: text that happens to be digits stays text, and selects only by key.
#[test]
fn digits_given_as_text_stay_text() {
    let catalogues = Catalogues::parse("ru", &[("ru", RU)]).unwrap();
    let digits = Arg::from("18446744073709551615");
    assert_eq!(digits, Arg::Text("18446744073709551615".into()));
    assert_eq!(catalogues.format("ru", "n", &[("n", digits)]), "other");
    assert_eq!(catalogues.format("ru", "n", &[("n", Arg::from("5"))]), "other");
}
