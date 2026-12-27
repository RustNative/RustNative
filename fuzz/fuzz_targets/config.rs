//! A project's `rustnative.toml` (`Config::parse`), of any text.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_cli::config::{Config, FILE_NAME};

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Config::parse(text, FILE_NAME.into());
    }
});
