//! The machine-readable description (`PLAN.md` Milestone 52): the
//! committed `docs/api/framework.json` is what the tool generates, and its
//! event list is the `Event` enum's.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::path::Path;
use std::process::Command;

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).unwrap()
}

#[test]
fn the_committed_description_is_current() {
    let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .args(["describe", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let generated = String::from_utf8(output.stdout).unwrap();
    let path = workspace().join("docs/api/framework.json");
    let committed = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert!(
        committed == generated,
        "docs/api/framework.json is stale: `rustnative describe --json > docs/api/framework.json`"
    );
    let description: serde_json::Value = serde_json::from_str(&generated).unwrap();
    let column = description["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["name"] == "Column")
        .unwrap();
    assert!(
        column["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| attribute["builder"] == "ColumnStyle::gap"),
        "each attribute names the builder method it calls"
    );
    assert!(
        description["utilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|utility| utility["class"] == "p-4"),
        "the utility vocabulary is listed"
    );
}

#[test]
fn the_event_list_is_the_enums() {
    let variants: Vec<String> =
        variants("event.rs", "Event").iter().map(|variant| variant.ident.to_string()).collect();
    assert_eq!(variants, rustnative_core::event::EVENT_NAMES);
}

/// The variants of the enum `name` in `file` of `rustnative-core`.
fn variants(file: &str, name: &str) -> Vec<syn::Variant> {
    let path = workspace().join("crates/rustnative-core/src").join(file);
    let source = std::fs::read_to_string(path).unwrap();
    syn::parse_file(&source)
        .unwrap()
        .items
        .into_iter()
        .find_map(|item| match item {
            syn::Item::Enum(item) if item.ident == name => {
                Some(item.variants.into_iter().collect())
            }
            _ => None,
        })
        .unwrap()
}

// L3-F47: a capability missing from the list was missing from inspection
// and from the description, with nothing to say so.
#[test]
fn the_capability_list_is_the_enums() {
    let mut expected = Vec::new();
    for variant in variants("capability.rs", "Capability") {
        let name = variant.ident.to_string();
        match &variant.fields {
            syn::Fields::Unit => expected.push(name),
            // One capability per kind, so the kinds are listed too.
            fields => {
                let field = fields.iter().next().unwrap();
                let syn::Type::Path(kind) = &field.ty else { panic!("{name}: a kind") };
                let kind = kind.path.segments.last().unwrap().ident.to_string();
                for one in variants("capability.rs", &kind) {
                    expected.push(format!("{name}({})", one.ident));
                }
            }
        }
    }
    let listed: Vec<String> =
        rustnative_core::Capability::ALL.iter().map(|one| format!("{one:?}")).collect();
    assert_eq!(listed, expected);
}
