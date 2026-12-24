//! What the wire loses, and only that (L4-F15): `tests/wire.rs` skips the
//! syntax-equivalence cases whose point is something the wire format does
//! not carry. Each of them is checked here instead — putting back what the
//! case is about, on what arrived, gives the original node, so the trip
//! loses nothing else (a child, a key, text, layout, accessibility).
//!
//! A case the wire carries whole passes too (putting a field back that is
//! already there changes nothing), so a format that starts carrying one of
//! them needs no change here.
//!
//! The cases here are exactly the ones `tests/wire.rs` skips: its
//! `NOT_CARRIED` is read from its source and compared with this file's
//! (U38 fix round 1, review M6), so a case skipped there and checked
//! nowhere fails.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_conformance::{builder_cases, syntax};
use rustnative_core::Node;
use rustnative_core::graphics::DrawList;
use rustnative_core::wire::WireNode;

/// How to put back on a node what the wire did not carry.
type Restore = fn(Node) -> Node;

/// Each case whose point the wire may not carry, with how to put that
/// point back on what arrived.
/// The canvas case is checked on its own, by
/// `a_canvas_loses_only_its_drawing`: a drawing cannot be put back on an
/// arrived canvas.
const LOSSY: &[(&str, Restore)] = &[
    ("class", |node| {
        node.with_class(rustnative_core::classes!("p-2 bg-blue-500 hover:bg-blue-600"))
    }),
    ("style", |node| node.with_style(syntax::visual())),
    ("style_declarations", |node| {
        node.with_declarations(rustnative_core::styles!("padding: 4px; color: #123456"))
    }),
    ("transition", |node| {
        let (property, transition) = syntax::slide();
        node.with_transition(property, transition)
    }),
    ("spread", syntax::emphasized),
];

#[test]
fn a_lossy_case_loses_only_what_the_wire_does_not_carry() {
    for (name, restore) in LOSSY {
        let node = case(name);
        let (back, json) = trip(&node);
        assert_eq!(restore(back), node, "`{name}` lost more than its point on the wire: {json}");
    }
}

fn case(name: &str) -> Node {
    builder_cases::cases()
        .into_iter()
        .find(|(case, _)| *case == name)
        .unwrap_or_else(|| panic!("no syntax-equivalence case `{name}`"))
        .1
}

fn trip(node: &Node) -> (Node, String) {
    let json = serde_json::to_string(&WireNode::from_node(node)).unwrap();
    (serde_json::from_str::<WireNode>(&json).unwrap().into_node(), json)
}

// The arrived canvas is compared whole with the case less its drawing, so
// losing its key, its layout or its kind on the wire fails.
#[test]
fn a_canvas_loses_only_its_drawing() {
    let canvas = case("canvas");
    let key = canvas.id().local_key().expect("the canvas case has a key");
    let rebuild = |drawing: DrawList| Node::canvas(&key, drawing, canvas.layout());
    assert_eq!(
        rebuild(syntax::drawing()),
        canvas,
        "the canvas case is its key, its drawing and its layout, so less its drawing is exact"
    );
    let (back, json) = trip(&canvas);
    assert_eq!(back, rebuild(DrawList::default()), "the canvas lost more than its drawing: {json}");
}

/// The case names in `tests/wire.rs`'s `NOT_CARRIED`, read from its source.
fn not_carried() -> Vec<String> {
    let source = include_str!("wire.rs");
    let list = source
        .split("const NOT_CARRIED: &[&str] =")
        .nth(1)
        .and_then(|rest| rest.split("];").next())
        .expect("tests/wire.rs declares NOT_CARRIED");
    list.split('"').skip(1).step_by(2).map(str::to_owned).collect()
}

#[test]
fn every_case_the_wire_test_skips_is_checked_here() {
    let mut skipped = not_carried();
    skipped.sort_unstable();
    let mut checked: Vec<String> = LOSSY.iter().map(|(name, _)| (*name).to_owned()).collect();
    checked.push("canvas".to_owned());
    checked.sort_unstable();
    assert_eq!(skipped, checked, "tests/wire.rs's NOT_CARRIED and the cases checked here differ");
}
