//! Output is deterministic (plan Task 2.2, indicator L1.8): the largest
//! style input — the vendored theme with a project file over it, and every
//! class the vocabulary suggests — parsed and rendered twice gives
//! byte-identical CSS and resolved values. Two parses build their maps
//! afresh, so a `HashMap` (whose iteration order is seeded per instance)
//! anywhere on the path would show here. This test is the enforcement:
//! clippy cannot forbid a type in one crate's modules only.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::fmt::Write as _;

use rustnative_style::web::{declaration_rules, set_descriptor};
use rustnative_style::{DeclarationSet, Vocabulary};

const PROJECT: &str = "@theme {
  --color-*: initial;
  --color-brand: oklch(0.62 0.19 259);
  --color-ink: var(--color-brand);
  --color-paper: #fafafa;
  --spacing: 0.3rem;
  --breakpoint-tablet: 50rem;
}
@theme inline {
  --color-accent: color-mix(in oklab, #ff0000 40%, #0000ff);
}
@utility card {
  @apply p-4 rounded-lg bg-paper md:p-8 dark:bg-ink;
}
@utility headline {
  @apply card text-lg font-semibold;
}
@custom-variant touch (@media (pointer: coarse));
";

/// Everything the build and the Web derive from one parse, as text.
fn render() -> String {
    let vocabulary = Vocabulary::with_style_file(PROJECT).unwrap();
    let mut out = format!("{:?}\n{:?}\n", vocabulary.token_table(), vocabulary.project_theme());
    let mut classes = vocabulary.class_names();
    for variant in vocabulary.variant_names() {
        classes.push(format!("{variant}:p-2"));
    }
    for class in classes {
        let Ok(declarations) = vocabulary.resolve_classes(&class) else { continue };
        let set = DeclarationSet::from_static(Box::leak(declarations.into_boxed_slice()));
        writeln!(out, "{class} {set} {:?} {}", declaration_rules(set), set_descriptor(set))
            .unwrap();
    }
    out
}

#[test]
fn the_largest_sheet_renders_byte_identically_twice() {
    let first = render();
    let second = render();
    assert!(first.len() > 10_000, "the render covers the vocabulary: {} bytes", first.len());
    assert!(first == second, "two parses of the same sheet rendered differently");
}
