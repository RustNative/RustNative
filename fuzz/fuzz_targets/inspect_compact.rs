//! The compact inspection record decoder, with the trace's format table.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_core::inspect::compact;

fuzz_target!(|data: &[u8]| {
    let _ = compact::decode(data, &compact::TRACE);
});
