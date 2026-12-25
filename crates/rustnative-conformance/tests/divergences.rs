//! `docs/conformance/divergences.md` lists exactly the driver gaps the
//! suites honour (`rustnative_conformance::gaps::GAPS`), so the page cannot
//! drift from what the suites let a backend skip (L4-F8, U28).

use std::path::Path;

use rustnative_conformance::gaps::{GAPS, Kind};
use rustnative_conformance::suites;

const BACKENDS: &[&str] = &["android", "headless", "linux", "terminal", "windows"];

fn page() -> Option<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/conformance/divergences.md");
    // A published copy of this crate has no workspace to read.
    std::fs::read_to_string(path).ok()
}

/// The rows of the page's "Driver gaps" table: backend, suite, kind,
/// reason.
fn documented(page: &str) -> Vec<(String, String, String, String)> {
    let section = page.split("## Driver gaps").nth(1).unwrap_or_default();
    let section = section.split("\n## ").next().unwrap_or_default();
    section
        .lines()
        .filter(|line| line.starts_with("| ") && !line.starts_with("| ---"))
        .skip(1)
        .filter_map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split(" | ").map(str::trim).collect();
            match cells.as_slice() {
                [backend, suite, kind, reason] => Some((
                    (*backend).to_owned(),
                    suite.trim_matches('`').to_owned(),
                    (*kind).to_owned(),
                    (*reason).to_owned(),
                )),
                _ => None,
            }
        })
        .collect()
}

#[test]
fn the_page_lists_exactly_the_declared_gaps() {
    let Some(page) = page() else { return };
    let documented = documented(&page);
    let declared: Vec<(String, String, String, String)> = GAPS
        .iter()
        .map(|gap| {
            let kind = match gap.kind {
                Kind::Platform => "platform",
                Kind::Unwritten => "unwritten",
            };
            (gap.backend.to_owned(), gap.suite.to_owned(), kind.to_owned(), gap.reason.to_owned())
        })
        .collect();
    assert_eq!(documented, declared, "docs/conformance/divergences.md and gaps::GAPS differ");
}

#[test]
fn every_gap_names_a_backend_and_a_suite_that_exist() {
    for gap in GAPS {
        assert!(BACKENDS.contains(&gap.backend), "unknown backend `{}`", gap.backend);
        assert!(suites::NAMES.contains(&gap.suite), "unknown suite `{}`", gap.suite);
        assert_ne!(gap.backend, "headless", "the reference backend has no driver gaps");
    }
    let mut keys: Vec<(&str, &str)> = GAPS.iter().map(|gap| (gap.backend, gap.suite)).collect();
    let sorted = {
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted
    };
    assert_eq!(keys, sorted, "gaps are listed by backend, then suite");
    keys.dedup();
    assert_eq!(keys.len(), GAPS.len(), "a gap is listed once");
}

// U38 re-review 1, R2: the whole table is pinned, kinds included, so a new
// gap passes neither by calling itself `Platform` nor by moving a row there.
#[test]
fn the_gaps_are_exactly_these() {
    let declared: Vec<(&str, &str, Kind)> =
        GAPS.iter().map(|gap| (gap.backend, gap.suite, gap.kind)).collect();
    let pinned = [
        ("android", "a_close_request_reaches_the_root", Kind::Platform),
        ("android", "a_drag_reports_its_movement", Kind::Unwritten),
        ("android", "a_lifecycle_change_reaches_the_root", Kind::Unwritten),
        ("android", "a_resize_reaches_the_window_width", Kind::Unwritten),
        ("android", "hovering_enters_the_node", Kind::Unwritten),
        ("linux", "a_composition_commits_into_the_field", Kind::Unwritten),
        ("linux", "a_lifecycle_change_reaches_the_root", Kind::Unwritten),
        ("linux", "a_paste_inserts_into_the_field", Kind::Unwritten),
        ("linux", "a_resize_reaches_the_window_width", Kind::Unwritten),
        ("terminal", "a_composition_commits_into_the_field", Kind::Platform),
        ("terminal", "a_focus_move_commits_what_was_composed", Kind::Platform),
        ("terminal", "an_accessibility_invoke_reaches_the_node", Kind::Platform),
        ("terminal", "animation_frames_render_nothing", Kind::Platform),
        ("terminal", "composed_text_arrives_once", Kind::Platform),
        ("terminal", "reduced_motion_arrives_at_once", Kind::Platform),
        ("terminal", "reduced_motion_ends_what_is_moving", Kind::Platform),
        ("windows", "a_composition_commits_into_the_field", Kind::Unwritten),
        ("windows", "a_paste_inserts_into_the_field", Kind::Unwritten),
        ("windows", "hovering_enters_the_node", Kind::Unwritten),
    ];
    assert_eq!(
        declared, pinned,
        "gaps::GAPS changed: closing a gap removes its row here; a new one (either kind) is \
         added here on purpose, and an unwritten one is owed work, in OWED.md"
    );
}
