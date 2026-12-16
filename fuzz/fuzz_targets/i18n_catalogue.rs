//! The message catalogue parser (`rustnative_i18n::parse`) on any text,
//! and a two-locale catalogue built from it.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = rustnative_i18n::parse(text);
        let _ = rustnative_i18n::Catalogues::parse("en", &[("en", text), ("ar", text)]);
    }
});
