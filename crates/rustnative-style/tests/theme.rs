//! The theme: what the build checks a class against is what the run time
//! resolves it with (indicator L1.13), and every check also covers the
//! indirect form (L1.19).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_style::Vocabulary;
use rustnative_style::design_tokens::{HOST_ROLES, host_roles, import};

fn refused(source: &str, classes: &str) -> bool {
    match Vocabulary::with_style_file(source) {
        Err(_) => true,
        Ok(vocabulary) => vocabulary.resolve_classes(classes).is_err(),
    }
}

// L1-F21
#[test]
fn a_token_that_refers_to_another_is_checked_as_its_value_would_be() {
    // The wrong kind at the end of the chain, a reference to nothing, and
    // a cycle: each is refused, as writing the value directly is.
    assert!(refused("@theme {\n  --color-brand: var(--spacing);\n}\n", "bg-brand"));
    assert!(refused("@theme {\n  --color-brand: var(--color-nope);\n}\n", "bg-brand"));
    assert!(refused(
        "@theme {\n  --color-a: var(--color-b);\n  --color-b: var(--color-a);\n}\n",
        "bg-a"
    ));
    assert!(refused("@theme {\n  --color-brand: 4px;\n}\n", "bg-brand"));
    // A reference to a token of the right kind, even one defined later, is
    // fine.
    assert!(!refused(
        "@theme {\n  --color-brand: var(--color-base);\n  --color-base: #123456;\n}\n",
        "bg-brand"
    ));
}

// L1-F22
#[test]
fn an_import_never_silently_merges_two_tokens_into_one_name() {
    let tokens = r##"{
      "color": {
        "$type": "color",
        "Primary": { "$value": "#000000" },
        "primary": { "$value": "#ffffff" },
        "日本": { "$value": "#123456" }
      }
    }"##;
    let imported = import(tokens).unwrap();
    assert_eq!(imported.css.matches("--color-primary:").count(), 1, "{}", imported.css);
    assert!(!imported.css.contains("--color-:"), "{}", imported.css);
    assert_eq!(imported.warnings.len(), 2, "{:?}", imported.warnings);
}

#[test]
fn an_import_names_each_token_by_its_kind_and_group() {
    let imported = import(
        r##"{
          "color": { "$type": "color", "$value": "#000001" },
          "colors": { "ink": { "$type": "color", "$value": "#000002" } },
          "brand": { "blue": { "$type": "color", "$value": "#000003" } },
          "spacing": { "md": { "$type": "dimension", "$value": "12px" } },
          "space": { "lg": { "$type": "dimension", "$value": { "value": 1.5, "unit": "rem" } } },
          "radius": { "sm": { "$type": "dimension", "$value": { "value": 4, "unit": "px" } } },
          "text": { "xl": { "$type": "dimension", "$value": "20px" } },
          "font": { "body": { "$type": "fontFamily", "$value": ["A, B", "serif"] } },
          "font-weight": { "loud": { "$type": "fontWeight", "$value": 700 } },
          "size": { "icon": { "$type": "dimension", "$value": "1px" } },
          "z": { "odd": { "$type": "color", "$value": { "value": 1, "unit": "p;x" } } }
        }"##,
    )
    .unwrap();
    let mut lines: Vec<&str> =
        imported.css.lines().filter_map(|line| line.trim().strip_prefix("--")).collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "color-brand-blue: #000003;",
            "color-color: #000001;",
            "color-ink: #000002;",
            "font-body: \"A, B\", serif;",
            "font-weight-loud: 700;",
            "radius-sm: 4px;",
            "spacing-lg: 1.5rem;",
            "spacing-md: 12px;",
            "text-xl: 20px;",
        ]
    );
    let mut warnings = imported.warnings;
    warnings.sort_unstable();
    assert_eq!(
        warnings,
        [
            "color-z-odd: an object value that is not a dimension; skipped",
            "size-icon: `dimension` tokens have no theme namespace; skipped",
        ]
    );
}

#[test]
fn an_alias_names_the_earlier_token_and_a_role_is_one_of_the_hosts() {
    let imported = import(
        r##"{
          "font": { "a": { "$type": "fontFamily", "$value": "serif" } },
          "font-a": { "$type": "color", "$value": "#000001",
                      "$extensions": { "rustnative.host": "no-role" } },
          "font-b": { "$type": "fontFamily", "$value": "{font.a}" },
          "ink": { "$type": "color", "$value": "#000002",
                   "$extensions": { "rustnative.host": "on-surface" } }
        }"##,
    )
    .unwrap();
    assert!(imported.css.contains("--font-font-b: var(--font-a);"), "{}", imported.css);
    assert!(imported.css.contains("--color-font-a: #000001;\n"), "{}", imported.css);
    assert_eq!(imported.warnings.len(), 2, "{:?}", imported.warnings);
    let roles = [("color-ink".to_owned(), "on-surface".to_owned())];
    assert_eq!(imported.host_roles, roles);
    assert_eq!(host_roles(&imported.css), roles);
    assert!(HOST_ROLES.contains(&"on-surface"));
    let error = import("{").unwrap_err().to_string();
    assert!(error.starts_with("not a token file: "), "{error}");
}
