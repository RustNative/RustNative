//! The style sheet parser (`rustnative_style::sheet::parse`) on any text.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = rustnative_style::sheet::parse(text);
    }
});
