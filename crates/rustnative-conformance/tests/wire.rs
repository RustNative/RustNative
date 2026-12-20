//! The tree on the wire (`rustnative_core::wire`): every syntax-equivalence
//! case survives the trip to JSON and back, except what the wire format
//! documents it does not carry — compiled style, transitions, and a
//! canvas's drawing. Host content (a foreign kind) arrives only where the
//! receiver allows it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_conformance::builder_cases;
use rustnative_core::wire::{WireNode, accept_commands};

/// Cases whose point is something the wire does not carry.
const NOT_CARRIED: &[&str] =
    &["canvas", "class", "style", "style_declarations", "transition", "spread"];

#[test]
fn every_case_round_trips() {
    // A receiver binds a node only to a command it knows (`L3-RP3`).
    accept_commands(&[rustnative_conformance::syntax::SAVE]);
    let mut checked = 0;
    for (name, node) in builder_cases::cases() {
        if NOT_CARRIED.contains(&name) {
            continue;
        }
        let json = serde_json::to_string(&WireNode::from_node(&node)).unwrap();
        let wire = serde_json::from_str::<WireNode>(&json).unwrap();
        let back = wire.clone().into_node_allowing(&["month-calendar"]);
        assert_eq!(back, node, "`{name}` changed on the wire: {json}");
        if node.foreign_kind().is_some() {
            assert_eq!(wire.into_node().foreign_kind(), None, "`{name}`: host content unasked");
        }
        checked += 1;
    }
    assert!(checked > 30, "the suite covers the grammar ({checked} cases)");
}
