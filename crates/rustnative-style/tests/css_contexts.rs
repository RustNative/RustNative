//! CSS output contexts (`U26`): a value from a token file or a style
//! declaration cannot end its declaration or its rule.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::match_same_arms,
    missing_docs,
    reason = "tests"
)]

use rustnative_style::design_tokens::import;
use rustnative_style::model::{StyleProperty, StyleValue};
use rustnative_style::web::value_css;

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
