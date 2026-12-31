//! `docs/conformance/divergences.md` lists exactly the driver gaps the
//! suites honour (`rustnative_conformance::gaps::GAPS`), so the page cannot
//! drift from what the suites let a backend skip (L4-F8, U28).

use std::path::Path;

use rustnative_conformance::gaps::{DIFFERENCES, GAPS, Kind, MEANS, lacks};
use rustnative_conformance::host::Means;
use rustnative_conformance::suites;
use rustnative_conformance::suites::read_only;

const BACKENDS: &[&str] = &["android", "headless", "linux", "terminal", "windows"];

fn page() -> Option<String> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // A published copy of this crate has no workspace to read.
    let page = workspace.join("docs/conformance/divergences.md");
    let read = || std::fs::read_to_string(page).unwrap_or_else(|error| panic!("{error}"));
    workspace.join("STANDARDS.md").is_file().then(read)
}

/// The rows of the page's table of four columns under `heading`, the second
/// without its code marks.
fn documented(page: &str, heading: &str) -> Vec<(String, String, String, String)> {
    let section = page.split(&format!("\n## {heading}\n")).nth(1).unwrap_or_default();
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
    let documented = documented(&page, "Driver gaps");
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

// What a driver of the read-only suites cannot do is on the page as well.
#[test]
fn the_page_lists_exactly_the_missing_means() {
    let Some(page) = page() else { return };
    let section = page.split("## Means a read-only suite lacks").nth(1).unwrap_or_default();
    let section = section.split("\n## ").next().unwrap_or_default();
    let rows: Vec<&str> = section
        .lines()
        .filter(|line| line.starts_with("| ") && !line.starts_with("| ---"))
        .skip(1)
        .collect();
    let declared: Vec<String> = MEANS
        .iter()
        .map(|gap| {
            let controls: Vec<String> =
                gap.controls.iter().map(|control| format!("{control:?}")).collect();
            let kind = if gap.kind == Kind::Platform { "platform" } else { "unwritten" };
            let (controls, means) = (controls.join(", "), gap.means);
            format!("| {} | {means:?} | {controls} | {kind} | {} |", gap.backend, gap.reason)
        })
        .collect();
    assert_eq!(rows, declared, "docs/conformance/divergences.md and gaps::MEANS differ");
}

#[test]
fn a_missing_means_is_of_a_backend_and_a_control_that_need_it() {
    for gap in MEANS {
        assert!(BACKENDS.contains(&gap.backend), "unknown backend `{}`", gap.backend);
        assert_ne!(gap.backend, "headless", "the reference backend has no driver gaps");
        for control in gap.controls {
            let needed = gap.means == Means::Assistive || control.means().contains(&gap.means);
            assert!(needed, "no suite asks {:?} of {control:?}", gap.means);
        }
    }
    assert!(lacks("terminal", read_only::Kind::Text, Means::InputMethod));
    assert!(!lacks("terminal", read_only::Kind::Text, Means::Keyboard));
    assert!(!lacks("windows", read_only::Kind::Text, Means::InputMethod));
}

// U38 re-review 1, R2: the whole table is pinned, kinds included, so a new
// gap passes neither by calling itself `Platform` nor by moving a row there.
#[test]
fn the_gaps_are_exactly_these() {
    let declared: Vec<(&str, &str, Kind)> =
        GAPS.iter().map(|gap| (gap.backend, gap.suite, gap.kind)).collect();
    let pinned = [
        ("android", "a_composition_commits_into_the_field", Kind::Platform),
        ("android", "a_held_enter_or_space_acts_once", Kind::Unwritten),
        ("android", "a_key_that_is_held_down_says_so", Kind::Unwritten),
        ("android", "an_arrow_key_follows_what_its_component_did", Kind::Platform),
        ("android", "arrows_choose_among_radio_buttons", Kind::Platform),
        ("android", "arrows_go_along_tabs_and_tools", Kind::Platform),
        ("android", "arrows_stay_among_the_rows_in_view", Kind::Platform),
        ("linux", "a_held_enter_or_space_acts_once", Kind::Unwritten),
        ("linux", "a_key_that_is_held_down_says_so", Kind::Unwritten),
        ("terminal", "a_composition_commits_into_the_field", Kind::Platform),
        ("terminal", "a_disabled_or_hidden_node_takes_no_accessibility_action", Kind::Platform),
        ("terminal", "a_focus_move_commits_what_was_composed", Kind::Platform),
        ("terminal", "an_accessibility_invoke_reaches_the_node", Kind::Platform),
        ("terminal", "animation_frames_render_nothing", Kind::Platform),
        ("terminal", "assistive_technology_is_told_what_is_read_only", Kind::Platform),
        ("terminal", "composed_text_arrives_once", Kind::Platform),
        ("terminal", "reduced_motion_arrives_at_once", Kind::Platform),
        ("terminal", "reduced_motion_ends_what_is_moving", Kind::Platform),
        ("windows", "a_held_enter_or_space_acts_once", Kind::Unwritten),
        ("windows", "a_key_that_is_held_down_says_so", Kind::Unwritten),
    ];
    assert_eq!(
        declared, pinned,
        "gaps::GAPS changed: closing a gap removes its row here; a new one (either kind) is \
         added here on purpose, and an unwritten one is owed work, in OWED.md"
    );
}

// L4.1.
#[test]
fn the_page_lists_exactly_the_declared_differences() {
    let Some(page) = page() else { return };
    let declared: Vec<(String, String, String, String)> = DIFFERENCES
        .iter()
        .map(|row| {
            let heard = match row.heard {
                [] => "nothing".to_owned(),
                lines => {
                    lines.iter().map(|line| format!("`{line}`")).collect::<Vec<_>>().join(", ")
                }
            };
            let heard = format!("{heard}; renders: {}", row.renders);
            (row.backend.to_owned(), row.step.to_owned(), heard, row.reason.to_owned())
        })
        .collect();
    assert_eq!(
        documented(&page, "Differences in the reference session"),
        declared,
        "docs/conformance/divergences.md and gaps::DIFFERENCES differ"
    );
}

// A table that grows by itself declares the hosts equal by exempting them.
#[test]
fn the_differences_are_exactly_these() {
    let declared: Vec<(&str, &str)> =
        DIFFERENCES.iter().map(|row| (row.backend, row.step)).collect();
    let pinned = [
        ("android", "cancel"),
        ("android", "save"),
        ("linux", "tab to the name"),
        ("linux", "type the name"),
        ("terminal", "type the name"),
        ("terminal", "type the address"),
        ("terminal", "close"),
    ];
    assert_eq!(
        declared, pinned,
        "gaps::DIFFERENCES changed: a new row is a step that people see differ, added here on \
         purpose, with its reason; a plain fault is mended or owed, not declared"
    );
    for row in DIFFERENCES {
        assert!(BACKENDS.contains(&row.backend) && row.backend != "headless", "{row:?}");
    }
}
