//! What the wire loses, and only that (L4-F15): `tests/wire.rs` skips the
//! syntax-equivalence cases whose point is something the wire format does
//! not carry. Each of them is checked here instead — putting back what the
//! case is about, on what arrived, gives the original node, so the trip
//! loses nothing else (a child, a key, text, layout, accessibility).
//!
//! A case the wire carries whole passes too (putting a field back that is
//! already there changes nothing), so a format that starts carrying one of
//! them needs no change here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_conformance::{builder_cases, syntax};
use rustnative_core::wire::WireNode;
use rustnative_core::{LayoutStyle, Node};

/// How to put back on a node what the wire did not carry.
type Restore = fn(Node) -> Node;

/// Each case whose point the wire may not carry, with how to put that
/// point back on what arrived.
const LOSSY: &[(&str, Restore)] = &[
    // A canvas's drawing is the whole node.
    ("canvas", |_| Node::canvas("swatch", syntax::drawing(), LayoutStyle::default())),
    ("class", |node| {
        node.with_class(rustnative_core::classes!("p-2 bg-blue-500 hover:bg-blue-600"))
    }),
    ("style", |node| node.with_style(syntax::visual())),
    ("style_declarations", |node| {
        node.with_declarations(rustnative_core::styles!("padding: 4px; color: #123456"))
    }),
    ("input", |node| node.with_input(syntax::interest())),
    ("transition", |node| {
        let (property, transition) = syntax::slide();
        node.with_transition(property, transition)
    }),
    ("spread", syntax::emphasized),
];

#[test]
fn a_lossy_case_loses_only_what_the_wire_does_not_carry() {
    let cases = builder_cases::cases();
    for (name, restore) in LOSSY {
        let (_, node) = cases
            .iter()
            .find(|(case, _)| case == name)
            .unwrap_or_else(|| panic!("no syntax-equivalence case `{name}`"));
        let json = serde_json::to_string(&WireNode::from_node(node)).unwrap();
        let back = serde_json::from_str::<WireNode>(&json).unwrap().into_node();
        assert_eq!(&restore(back), node, "`{name}` lost more than its point on the wire: {json}");
    }
}
