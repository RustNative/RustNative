//! Live session frames, both directions: what parses re-serializes to a
//! frame that parses to itself.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_sync::live::{ClientFrame, ServerFrame};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(frame) = serde_json::from_str::<ClientFrame>(text) {
        let again = serde_json::to_string(&frame).expect("a frame serializes");
        assert_eq!(serde_json::from_str::<ClientFrame>(&again).ok(), Some(frame));
    }
    if let Ok(frame) = serde_json::from_str::<ServerFrame>(text) {
        let again = serde_json::to_string(&frame).expect("a frame serializes");
        assert_eq!(serde_json::from_str::<ServerFrame>(&again).ok(), Some(frame));
    }
});
