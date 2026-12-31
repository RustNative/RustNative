//! No performance claim without a number behind it (`PLAN.md` Milestone
//! 42): wherever the project's documentation — `README.md` and `docs/` —
//! calls something fast, light, small, or quick, the same paragraph points at
//! the budget file that holds the number (`budgets/`).
//!
//! The surveys of other frameworks (`docs/ecosystem-analysis`) and the
//! working plans (`docs/superpowers`) describe other projects and intentions,
//! and the archived reviews (`docs/history`) a past state; none is this one's
//! performance, and they are not held to it. A phrase that names
//! a mechanism rather than making a claim (the "transient fast path") is
//! not one either.

use std::path::{Path, PathBuf};

/// Words that claim performance.
const CLAIMS: [&str; 14] = [
    "faster",
    "fastest",
    "blazing",
    "lightweight",
    "light-weight",
    "snappy",
    "tiny footprint",
    "small footprint",
    "low latency",
    "low-latency",
    "instant startup",
    "starts instantly",
    "efficient",
    "high-performance",
];

/// Phrases that contain a claim word but name a mechanism.
const MECHANISMS: [&str; 1] = ["fast path"];

/// The workspace; `None` in a published copy of this crate, which has none to
/// read.
fn workspace() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("STANDARDS.md").is_file().then_some(root)
}

/// Every Markdown file under `directory` that is held to this; fails when one
/// of its folders cannot be read.
fn markdown_under(directory: &Path, into: &mut Vec<PathBuf>) {
    let entries: std::io::Result<Vec<_>> = std::fs::read_dir(directory).and_then(Iterator::collect);
    for entry in entries.unwrap_or_else(|error| panic!("{}: {error}", directory.display())) {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "ecosystem-analysis" && name != "superpowers" && name != "history" {
                markdown_under(&path, into);
            }
        } else if path.extension().is_some_and(|extension| extension == "md") {
            into.push(path);
        }
    }
}

/// The paragraphs of `text` that make a claim without citing a budget.
fn unsupported_claims(text: &str) -> Vec<String> {
    text.split("\n\n")
        .filter(|paragraph| {
            let lower = paragraph.to_lowercase();
            let mut claimed = lower.clone();
            for mechanism in MECHANISMS {
                claimed = claimed.replace(mechanism, "");
            }
            CLAIMS.iter().any(|claim| claimed.contains(claim)) && !lower.contains("budgets/")
        })
        .map(|paragraph| paragraph.lines().next().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn every_performance_claim_cites_a_budget() {
    let Some(root) = workspace() else { return };
    let mut documents = vec![root.join("README.md")];
    markdown_under(&root.join("docs"), &mut documents);
    for known in ["docs/tui.md", "docs/performance/core-costs.md"] {
        assert!(documents.contains(&root.join(known)), "{known} is not among what is read");
    }
    let mut problems = Vec::new();
    for document in documents {
        let text = std::fs::read_to_string(&document)
            .unwrap_or_else(|error| panic!("{}: {error}", document.display()));
        for claim in unsupported_claims(&text) {
            problems.push(format!("  {}: {claim}", document.display()));
        }
    }
    assert!(
        problems.is_empty(),
        "performance claims with no budget behind them (cite `budgets/<target>.toml`, or say it \
         with the number):\n{}",
        problems.join("\n")
    );
}

// Finding 14 of the hosts' second pass (its P4): what could not be read was
// passed over, as if it made no claim.
#[test]
#[should_panic(expected = "nowhere")]
fn a_folder_that_is_not_there_is_no_folder_without_a_claim() {
    markdown_under(Path::new("nowhere"), &mut Vec::new());
}

#[test]
fn the_check_finds_a_claim_and_accepts_a_cited_one() {
    assert_eq!(unsupported_claims("Intro.\n\nIt is blazing fast.\n"), ["It is blazing fast."]);
    assert_eq!(
        unsupported_claims("Cold start is faster: `budgets/windows.toml`."),
        [] as [&str; 0]
    );
    assert_eq!(unsupported_claims("The transient fast path renders nothing."), [] as [&str; 0]);
}
