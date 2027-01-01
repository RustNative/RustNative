//! The terminal input decoder: whatever the bytes, decoding them at once
//! and decoding them split at any point give the same events. Each input is
//! split once; the decoder's own tests split fixed inputs at every point.
//! And a Ctrl+C comes out as one, unless it was pasted or is right behind an
//! `ESC`, which makes it Ctrl+Alt+C.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_core::{KeyCode, KeyModifiers};
use rustnative_tui::decode::{Decoder, InputEvent, Key};

fuzz_target!(|input: (Vec<u8>, usize)| {
    let (bytes, split) = input;
    let split = if bytes.is_empty() { 0 } else { split % bytes.len() };
    let mut whole = Decoder::new();
    let mut parts = Decoder::new();
    let mut a = whole.feed(&bytes);
    let mut b = parts.feed(&bytes[..split]);
    b.extend(parts.feed(&bytes[split..]));
    assert_eq!(a, b, "decoding must not depend on how the input was split");

    a.extend(whole.flush());
    // A paste ends with the flush, if nothing else ended it.
    if a.iter().any(|event| matches!(event, InputEvent::Paste(_))) {
        return;
    }
    let sent = (0..bytes.len())
        .filter(|at| bytes[*at] == 0x03 && (*at == 0 || bytes[*at - 1] != 0x1B))
        .count();
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    let ctrl_c = InputEvent::Key(Key::new(KeyCode::Character('c')).with(ctrl));
    let told = a.iter().filter(|event| **event == ctrl_c).count();
    assert!(told >= sent, "{sent} times Ctrl+C, and {told} came out");
});
