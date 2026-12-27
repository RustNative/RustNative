//! CSS output contexts (`U26`): a value from a token file or a style
//! declaration cannot end its declaration or its rule.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::match_same_arms,
    missing_docs,
    reason = "tests"
)]

use rustnative_style::design_tokens::{BEGIN, END, host_roles, import, replace_block};
use rustnative_style::model::{Fixed, StyleProperty, StyleValue};
use rustnative_style::web::{custom_property, value_css};

/// Whether `css` holds a `;`, `{`, `}`, comment, or line break outside a
/// quoted string: anything that could end a declaration or open a rule.
fn breaks_out(css: &str) -> bool {
    let mut quote = None;
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\\') => {
                chars.next();
            }
            (Some(open), c) if c == open => quote = None,
            (Some(_), '\n') => return true,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, ';' | '{' | '}' | '\n' | '<') => return true,
            (None, '/') if chars.peek() == Some(&'*') => return true,
            (None, _) => {}
        }
    }
    false
}

#[test]
fn a_font_family_value_stays_one_value() {
    // L1-F17: `font-[…]` and theme families reach `value_css`.
    for hostile in ["a;}body{color:red", "Inter\"; } x {", "a, b; } * {", "x\n}y{", "a</style>"] {
        let css =
            value_css(StyleProperty::FontFamily, &StyleValue::Family(hostile.to_owned().into()));
        assert!(!breaks_out(&css), "{hostile:?} became {css}");
    }
    let css = value_css(StyleProperty::FontFamily, &StyleValue::Family("Inter, sans-serif".into()));
    assert_eq!(css, "\"Inter\",sans-serif");
}

#[test]
fn no_kind_of_value_ends_where_its_text_says() {
    // L7-F2: whatever is a `StyleValue` is written by its `Display`.
    for hostile in [
        "x;}body{color:red",
        "x);}body{color:red}y{z:var(--a",
        "a\"; } x {",
        "a\\",
        "a /* b",
        "a\n} b {",
        "</style><script>",
        "a\u{2028}b c",
        "\u{0}&",
        "",
    ] {
        let name = || std::borrow::Cow::from(hostile.to_owned());
        for value in [
            StyleValue::Family(name()),
            StyleValue::Token(name()),
            StyleValue::Scaled(name(), Fixed::from_int(2)),
            StyleValue::Faded(name(), 50),
        ] {
            // The other kinds hold numbers and keywords. A new one is asked
            // for here.
            match &value {
                StyleValue::Family(_)
                | StyleValue::Token(_)
                | StyleValue::Scaled(..)
                | StyleValue::Faded(..)
                | StyleValue::Color(_)
                | StyleValue::Length(_)
                | StyleValue::Computed(_)
                | StyleValue::Number(_)
                | StyleValue::Keyword(_)
                | StyleValue::Shadow(_) => {}
            }
            let css = value.to_string();
            assert!(!breaks_out(&css), "{value:?} became {css}");
            let own = |c: char| css.matches(c).count();
            if matches!(value, StyleValue::Family(_)) {
                assert!(css.starts_with('"') && css.ends_with('"'), "{value:?} became {css}");
            } else {
                assert_eq!(own('('), own(')'), "{value:?} became {css}");
                assert!(!css.contains('"'), "{value:?} became {css}");
            }
        }
        assert!(!breaks_out(&custom_property(hostile)), "{hostile:?}");
    }
    assert_eq!(StyleValue::Token("color-blue-500".into()).to_string(), "var(--color-blue-500)");
    assert_eq!(StyleValue::Family("Inter, serif".into()).to_string(), "\"Inter\",serif");
}

#[test]
fn a_token_value_cannot_inject_into_the_style_file() {
    // L1-F16
    let tokens = r##"{
      "color": { "$type": "color",
        "evil": { "$value": "red; } body { background: url(//evil) } :root { --x: 1" },
        "comment": { "$value": "red /* host: accent */" },
        "line": { "$value": "red\n--color-accent: blue" },
        "ok": { "$value": "#0f6cbd" }
      },
      "font": { "$type": "fontFamily",
        "body": { "$value": ["Inter\"; } * { x:\"", "sans-serif"] }
      },
      "spacing": { "$type": "dimension",
        "md": { "$value": { "value": 4, "unit": "px;}x{" } }
      }
    }"##;
    let imported = import(tokens).unwrap();
    let body: String = imported
        .css
        .lines()
        .filter(|line| line.trim_start().starts_with("--"))
        .map(|line| line.split_once(':').unwrap().1.trim().trim_end_matches(';').to_owned() + "\n")
        .collect();
    for line in body.lines() {
        assert!(!breaks_out(line), "a value broke out: {line}\n{}", imported.css);
    }
    assert!(imported.css.contains("--color-ok: #0f6cbd;"), "{}", imported.css);
    assert!(imported.host_roles.is_empty(), "{:?}", imported.host_roles);
    assert!(
        imported.warnings.iter().filter(|warning| warning.contains("skipped")).count() >= 4,
        "{:?}",
        imported.warnings
    );
}

#[test]
fn a_quoted_name_is_no_host_note_and_no_end_of_the_token_block() {
    // L1-F16, second half: both were looked for in the text, quotes or not.
    let family = |name: &str| {
        let tokens = serde_json::json!({
            "font": { "$type": "fontFamily", "body": { "$value": [name, "serif"] } },
        });
        import(&tokens.to_string()).unwrap().css
    };
    let forged = family("x /* host: accent */");
    assert!(forged.contains("/* host: accent */"), "the name is kept: {forged}");
    assert_eq!(host_roles(&forged), []);

    // Nor is what a string or a comment goes on with on its next line.
    for text in [
        "--font-a: \"x\\\n--color-accent: red\"; /* host: accent */",
        "/*\n--color-accent: red; /* host: accent */",
        "--color-accent: red; /* see /* host: accent */",
    ] {
        assert!(!host_roles(text).iter().any(|(name, _)| name == "color-accent"), "{text}");
    }
    let noted = "@theme {\r\n  --color-a: \"/*\"; /* mine */ /* host: accent */\r\n  --color-b: red /* host: muted */;\n}";
    let role = |name: &str, role: &str| (name.to_owned(), role.to_owned());
    assert_eq!(host_roles(noted), [role("color-a", "accent"), role("color-b", "muted")]);

    let (first, second) = (family(&format!("x {END} y {BEGIN}")), family("Inter"));
    let own = "@utility headline { @apply font-bold; }\n";
    let style = replace_block(own, &first);
    assert_eq!(replace_block(&style, &second), replace_block(own, &second), "nothing is left over");
}
