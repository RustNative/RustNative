//! The terminal input decoder: whatever the bytes, decoding them at once
//! and decoding them split at any point give the same events. Each input is
//! split once; the decoder's own tests split fixed inputs at every point.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_tui::decode::Decoder;

fuzz_target!(|input: (Vec<u8>, usize)| {
    let (bytes, split) = input;
    let split = if bytes.is_empty() { 0 } else { split % bytes.len() };
    let mut whole = Decoder::new();
    let mut parts = Decoder::new();
    let a = whole.feed(&bytes);
    let mut b = parts.feed(&bytes[..split]);
    b.extend(parts.feed(&bytes[split..]));
    assert_eq!(a, b, "decoding must not depend on how the input was split");
});
