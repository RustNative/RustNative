//! The theme: what the build checks a class against is what the run time
//! resolves it with (indicator L1.13), and every check also covers the
//! indirect form (L1.19).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_style::Vocabulary;
use rustnative_style::design_tokens::import;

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
