//! The cases the review of U33 found still reachable
//! (`.superpowers/sdd/2026-10-15-layer-solidity/U33-review.md`): each test
//! is one finding's shape.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::cell::Cell;
use std::fmt::Write as _;

use rustnative_i18n::{Arg, Catalogues, Element, parse};

fn isolated(text: &str) -> String {
    format!("\u{2068}{text}\u{2069}")
}

/// `-t13` is 64 KiB of text, built by doubling in 14 short lines.
fn doubling_terms() -> String {
    let mut source = String::from("-t0 = xxxxxxxx\n");
    for k in 1..=13 {
        let line = format!("-t{k} = {{-t{}}}{{-t{}}}\n", k - 1, k - 1);
        source.push_str(&line);
    }
    source
}

#[test]
fn messages_whose_terms_add_up_past_the_catalogue_budget_are_refused() {
    // I1 (L2-F30): every message under the per-message cap, together far
    // over any reasonable total.
    let mut source = doubling_terms();
    for k in 0..4000 {
        writeln!(source, "m{k} = {{-t13}}").unwrap();
    }
    let refused = Catalogues::parse("en", &[("en", &source)]).unwrap_err();
    let errors = refused.errors();
    assert_eq!(errors.len(), 1, "one error for the catalogue, not one per message: {errors:?}");
    assert!(errors[0].locale == "en" && errors[0].message.contains("in all"), "{errors:?}");
}

#[test]
fn a_term_is_written_where_it_is_used() {
    // I1: terms are written while formatting, through the fallback chain.
    let catalogues = Catalogues::parse(
        "en",
        &[("en", "-brand = Rust{ -suffix }\n-suffix = Native\nabout = About { -brand }!\n")],
    )
    .unwrap();
    assert_eq!(catalogues.format("en", "about", &[]), "About RustNative!");
    let source = doubling_terms() + "big = { -t13 }\n";
    let catalogues = Catalogues::parse("en", &[("en", &source)]).unwrap();
    assert_eq!(catalogues.format("en", "big", &[]).len(), 64 * 1024);
}

#[test]
fn a_select_placeable_among_text_is_isolated_as_a_whole() {
    // I2 (L2-F15): fluent-rs isolates the select placeable, as it does a
    // variable.
    let source = "x = Total: { $name ->\n    [x] X\n   *[other] { $name }\n}\n";
    let catalogues = Catalogues::parse("en", &[("en", source)]).unwrap();
    assert_eq!(
        catalogues.format("en", "x", &[("name", Arg::from("Ada"))]),
        format!("Total: {}", isolated("Ada"))
    );
    assert_eq!(
        catalogues.format("en", "x", &[("name", Arg::from("x"))]),
        "Total: \u{2068}X\u{2069}"
    );
    let alone = "y = { $name ->\n    [x] X\n   *[other] { $name }!\n}\n";
    let catalogues = Catalogues::parse("en", &[("en", alone)]).unwrap();
    assert_eq!(
        catalogues.format("en", "y", &[("name", Arg::from("Ada"))]),
        format!("{}!", isolated("Ada")),
        "a select that is the whole pattern is not isolated"
    );
}

#[test]
fn a_decimal_keeps_every_fraction_digit_it_shows() {
    // M1: `ak` has `one` for n = 0..1; 0.5 is `other` with any number of
    // fraction digits.
    let ak = "x = { $n ->\n    [one] ONE\n   *[other] OTHER\n}\n";
    let catalogues = Catalogues::parse("ak", &[("ak", ak)]).unwrap();
    for digits in [1, 18, 19, 40] {
        assert_eq!(
            catalogues.format("ak", "x", &[("n", Arg::Decimal(0.5, digits))]),
            "OTHER",
            "0.5 with {digits} fraction digits"
        );
    }
    assert_eq!(catalogues.format("ak", "x", &[("n", Arg::Decimal(1.0, 19))]), "ONE");
}

#[test]
fn fallback_reads_scripts_from_cldr() {
    // M2: a four-digit variant is not a script; a script tag falls back to
    // the bare language when it is the language's likely script.
    let catalogues = Catalogues::parse(
        "en",
        &[
            ("en", "h = Hello\n"),
            ("de", "h = Hallo\n"),
            ("ha", "h = Sannu\n"),
            ("sr", "h = Здраво\n"),
            ("zh", "h = 你好\n"),
        ],
    )
    .unwrap();
    let hello = |locale: &str| catalogues.format(locale, "h", &[]);
    assert_eq!(hello("de-1996"), "Hallo");
    assert_eq!(hello("ha-Latn-NG"), "Sannu");
    assert_eq!(hello("en-Latn-US"), "Hello");
    assert_eq!(hello("sr-Cyrl-RS"), "Здраво");
    assert_eq!(hello("sr-Latn"), "Hello", "Serbian's likely script is Cyrillic");
    assert_eq!(hello("zh-TW"), "Hello", "Taiwan writes Traditional characters");
    assert_eq!(hello("zh-SG"), "你好", "Singapore writes Simplified characters");
}

#[test]
fn only_categories_and_numbers_make_a_selector_plural() {
    // M3: `*[other]` alone, `[inf]`, and `[nan]` select on text.
    for source in [
        "x = { $v ->\n   *[other] { $v } joined\n}\n",
        "x = { $v ->\n    [inf] Infinite\n   *[other] Finite\n}\n",
        "x = { $v ->\n    [nan] Not a number\n   *[other] A number\n}\n",
        "x = { $v ->\n    [1e3] Thousand\n   *[other] Other\n}\n",
    ] {
        let bundle = parse(source).unwrap();
        assert!(!bundle.messages["x"].variables()["v"], "{source}");
    }
    for source in [
        "x = { $v ->\n    [one] One\n   *[other] Other\n}\n",
        "x = { $v ->\n    [-1.5] Minus\n   *[other] Other\n}\n",
    ] {
        let bundle = parse(source).unwrap();
        assert!(bundle.messages["x"].variables()["v"], "{source}");
    }
}

#[test]
fn continuation_lines_lose_only_their_common_indentation() {
    // M4: Fluent's dedent.
    let bundle = parse("a =\n    one\n        two\nb = first\n      second\n    third\n").unwrap();
    assert_eq!(bundle.messages["a"].pattern, [Element::Text("one\n    two".into())]);
    assert_eq!(bundle.messages["b"].pattern, [Element::Text("first\n  second\nthird".into())]);
    let bundle =
        parse("x = { $n ->\n    [one] One\n        more\n   *[other] Other\n}\nafter = After\n")
            .unwrap();
    let catalogues = Catalogues::from_bundles("en", [("en".to_owned(), bundle)]).unwrap();
    assert_eq!(catalogues.format("en", "x", &[("n", Arg::Number(1))]), "One\nmore");
    assert_eq!(catalogues.format("en", "after", &[]), "After");
}

#[test]
fn a_blank_line_inside_a_message_continues_it() {
    // M4: Fluent reads a blank line followed by an indented one as part
    // of the pattern, between variants and in text.
    let bundle =
        parse("x = { $n ->\n    [one] one\n\n   *[other] many\n}\ny = One\n\n    two\n").unwrap();
    let catalogues = Catalogues::from_bundles("en", [("en".to_owned(), bundle)]).unwrap();
    assert_eq!(catalogues.format("en", "x", &[("n", Arg::Number(1))]), "one");
    assert_eq!(catalogues.format("en", "x", &[("n", Arg::Number(2))]), "many");
    assert_eq!(catalogues.format("en", "y", &[]), "One\n\ntwo");
}

#[test]
fn an_error_names_its_own_line() {
    // M5: the line of the error, not of the message's first line.
    let source = "a = A\nb = { $n ->\n    [one] x\n    [two] { NUMBER($n) }\n   *[other] y\n}\n";
    let errors = parse(source).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].line, 4, "{errors:?}");
    let errors = parse("a =\n    fine\n    { $ }\n").unwrap_err();
    assert_eq!(errors[0].line, 3, "{errors:?}");
}

#[test]
fn only_a_single_hash_comment_is_a_translators_context() {
    // M6: `##` (group) and `###` (resource) comments describe the file.
    let bundle = parse(
        "### Resource comment\nhello = Hello\n## Group comment\nbye = Bye\n## Group\n# Own comment\nok = Ok\n",
    )
    .unwrap();
    assert_eq!(bundle.messages["hello"].comment, None);
    assert_eq!(bundle.messages["bye"].comment, None);
    assert_eq!(bundle.messages["ok"].comment.as_deref(), Some("Own comment"));
}

#[test]
fn the_host_is_given_the_digits_the_plural_was_chosen_by() {
    // M7: 0.15 rounds to 0.1 (its binary value is just below 0.15); the
    // host must show 0.1, which is what `lv` selected `one` for.
    let lv = "x = { $n ->\n    [zero] Z { $n }\n    [one] O { $n }\n   *[other] X { $n }\n}\n";
    let catalogues = Catalogues::parse("lv", &[("lv", lv)]).unwrap();
    let given = Cell::new(f64::NAN);
    let host = |value: f64, digits: u8| {
        given.set(value);
        format!("{value:.*}", usize::from(digits))
    };
    let out = catalogues.format_with("lv", "x", &[("n", Arg::Decimal(0.15, 1))], &host);
    assert_eq!(out, format!("O {}", isolated("0.1")));
    assert_eq!(given.get().to_bits(), 0.1_f64.to_bits(), "the host gets the rounded value");
}
