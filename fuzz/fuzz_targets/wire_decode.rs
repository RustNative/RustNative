//! The tree on the wire: any JSON a server sends becomes a node, and that
//! node goes back on the wire unchanged; whatever it holds, it opens no
//! host content unasked, and every node it holds is addressable by its
//! key and nothing else is (`L3-F33`, `L3-F34`).
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_core::wire::{WireKeys, WireNode, key_of};

fuzz_target!(|data: &[u8]| {
    let Ok(wire) = serde_json::from_slice::<WireNode>(data) else { return };
    let node = wire.into_node();
    let again = WireNode::from_node(&node).into_node();
    assert_eq!(again, node, "a node read from the wire must survive another trip");
    let keys = WireKeys::of(&node);
    node.visit(&mut |child, _, _| {
        assert!(child.foreign_kind().is_none(), "host content from a wire nobody allowed");
        let key = key_of(child.id());
        let named = keys.node(&key).expect("a node sent is addressable");
        assert_eq!(key_of(named), key, "and its key names a node with that key");
    });
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = keys.node(text);
    }
});
