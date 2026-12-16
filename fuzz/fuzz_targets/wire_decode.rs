//! The tree on the wire: any JSON a server sends becomes a node, and that
//! node goes back on the wire unchanged.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_core::wire::WireNode;

fuzz_target!(|data: &[u8]| {
    let Ok(wire) = serde_json::from_slice::<WireNode>(data) else { return };
    let node = wire.into_node();
    let again = WireNode::from_node(&node).into_node();
    assert_eq!(again, node, "a node read from the wire must survive another trip");
});
