//! A font-family list is read once, as CSS reads it (U31 fix round 4,
//! re-review 3): findings 2 and 3 (a quoted escape kept its backslash; the
//! Web writer split a quoted name at its commas and quoted a quoted name
//! again) and finding 4 (a `\` before CR LF in a string is a line
//! continuation, as before LF). It uses only API that master already had,
//! so the same file is the red run against master's sources.

#![allow(
    clippy::unwrap_used,
    clippy::string_slice,
    reason = "a failed expectation in an integration test is the test failing; slices are at ranges the parser reported"
)]

use rustnative_style::design_tokens::import;
use rustnative_style::family::{FontFamily, first_family};
use rustnative_style::value::type_token;
use rustnative_style::web::{font_families, value_css};
use rustnative_style::{StyleProperty, StyleValue, Vocabulary};

/// The CSS the Web backend writes for a declared family.
fn web(declaration: &str) -> String {
    let lowered = Vocabulary::defaults().resolve_declarations(declaration).unwrap();
    let [only] = lowered.as_slice() else { panic!("{declaration}: {lowered:?}") };
    assert_eq!(only.declaration.property, StyleProperty::FontFamily);
    value_css(StyleProperty::FontFamily, &only.declaration.value)
}

// Finding 3: a quoted name is one name, written once.
#[test]
fn the_web_writer_keeps_a_quoted_name_whole_and_quotes_it_once() {
    assert_eq!(font_families(r#""Inter", serif"#), r#""Inter",serif"#);
    assert_eq!(font_families(r#""A, B""#), r#""A, B""#);
    assert_eq!(web(r#"font-family: "Inter", serif"#), r#""Inter",serif"#);
    assert_eq!(web(r#"font-family: "A, B", sans-serif"#), r#""A, B",sans-serif"#);
    // A quoted generic name is a font of that name; an unquoted one is the
    // generic family.
    assert_eq!(web(r#"font-family: "serif", serif"#), r#""serif",serif"#);
}

// Finding 2: an escape reaches no consumer with its backslash, in a string,
// in a class's arbitrary value, or unquoted (which is valid CSS, and so
// accepted now that it is decoded).
#[test]
fn an_escape_is_decoded_wherever_a_family_is_written() {
    assert_eq!(web(r#"font-family: "It\'s", serif"#), r#""It's",serif"#);
    assert_eq!(web(r"font-family: It\'s, serif"), r#""It's",serif"#);
    assert_eq!(web(r"font-family: Foo\ Bar"), r#""Foo Bar""#);
    assert_eq!(web(r"font-family: \46 oo"), r#""Foo""#);
    let lowered = Vocabulary::defaults().resolve_classes(r#"font-["a\"b"]"#).unwrap();
    let css = value_css(StyleProperty::FontFamily, &lowered[0].declaration.value);
    assert_eq!(css, r#""a\"b""#);
    // What is still refused: text an escape does not make a name.
    for refused in [r"font-family: A\; color: #f00", "font-family: A\\", "font-family: inherit"] {
        assert!(Vocabulary::defaults().resolve_declarations(refused).is_err(), "{refused}");
    }
}

// `@theme` families (W3C Design Tokens arrays: one name per entry) are
// written by the same writer and read back by the same parser.
#[test]
fn theme_families_read_back_as_the_names_the_tokens_hold() {
    let imported = import(
        r#"{ "font": { "$type": "fontFamily",
              "body": { "$value": ["A, B", "It's", "serif"] } } }"#,
    )
    .unwrap();
    let value = imported
        .css
        .lines()
        .find_map(|line| line.trim().strip_prefix("--font-body:"))
        .unwrap()
        .trim()
        .trim_end_matches(';');
    let family = type_token("font-body", value);
    assert!(matches!(family, Some(StyleValue::Family(_))), "{value}: {}", imported.css);
    assert_eq!(
        value_css(StyleProperty::FontFamily, &family.unwrap()),
        r#""A, B","It's",serif"#,
        "{}",
        imported.css
    );
}

// A family string token is a CSS family list, read by the same parser; one
// that is not a family list is skipped with a warning, not written as is.
#[test]
fn a_family_string_token_is_read_as_a_family_list() {
    let imported = import(
        r#"{ "font": { "$type": "fontFamily",
              "body": { "$value": "\"A, B\", It\\'s, serif" },
              "bad": { "$value": "A: B" } } }"#,
    )
    .unwrap();
    let value = imported
        .css
        .lines()
        .find_map(|line| line.trim().strip_prefix("--font-body:"))
        .unwrap()
        .trim()
        .trim_end_matches(';');
    let family = type_token("font-body", value);
    assert!(matches!(family, Some(StyleValue::Family(_))), "{value}: {}", imported.css);
    assert_eq!(
        value_css(StyleProperty::FontFamily, &family.unwrap()),
        r#""A, B","It's",serif"#,
        "{}",
        imported.css
    );
    assert!(!imported.css.contains("font-bad"), "{}", imported.css);
    assert!(imported.warnings.iter().any(|w| w.contains("font-bad")), "{:?}", imported.warnings);
}

// Finding 4: `\` CR LF continues a string, as `\` LF does, at every entry
// point; the declaration after it is still its own.
#[test]
fn a_backslash_before_cr_lf_continues_a_string() {
    for newline in ["\n", "\r\n", "\r", "\x0c"] {
        let text = format!("font-family: \"A\\{newline}B\", serif; padding-top: 4px");
        let lowered = Vocabulary::defaults().resolve_declarations_sourced(&text).unwrap();
        let sources: Vec<&str> = lowered.iter().map(|(_, range)| &text[range.clone()]).collect();
        assert_eq!(sources.len(), 2, "{text:?}: {sources:?}");
        assert_eq!(
            value_css(StyleProperty::FontFamily, &lowered[0].0.declaration.value),
            r#""AB",serif"#,
            "{text:?}"
        );
        let file = format!("@utility probe {{ {text}; }}\n@utility other {{ color: #00f; }}\n");
        assert!(Vocabulary::with_style_file(&file).is_ok(), "{file:?}");
    }
}

#[test]
fn a_font_is_looked_up_by_the_first_family_of_its_list() {
    let named = |name: &str| Some(FontFamily::Named(name.to_owned()));
    assert_eq!(first_family("\"A, B\", serif"), named("A, B"));
    assert_eq!(first_family("ui-monospace, Inter"), Some(FontFamily::Generic("ui-monospace")));
    // No family list, as only a hand can write it: one name.
    assert_eq!(first_family(" It's Font "), named("It's Font"));
    assert_eq!(first_family(" "), None);
    assert_eq!(FontFamily::Named("A, B".to_owned()).to_string(), "\"A, B\"");
    assert_eq!(FontFamily::Generic("serif").to_string(), "serif");
}
