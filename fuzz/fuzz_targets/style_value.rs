//! `rustnative_style::value::parse_value` for each kind of value: the first
//! byte picks the kind, the rest is the text.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_style::model::ValueKind;

const KINDS: [ValueKind; 11] = [
    ValueKind::Color,
    ValueKind::Length,
    ValueKind::Size,
    ValueKind::Weight,
    ValueKind::Ratio,
    ValueKind::Family,
    ValueKind::Shadow,
    ValueKind::Alignment,
    ValueKind::SelfAlignment,
    ValueKind::Overflow,
    ValueKind::Display,
];

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else { return };
    if let Ok(text) = std::str::from_utf8(rest) {
        let _ = rustnative_style::value::parse_value(KINDS[usize::from(pick) % KINDS.len()], text);
    }
});
