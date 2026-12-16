//! The canary: under `--cfg fuzzing_canary` it crashes on an input the
//! fuzzer finds in seconds, so the weekly job that runs it proves the
//! pipeline still reports a crash. Without the flag it never crashes.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"RN") && data.get(2) == Some(&b'!') {
        #[cfg(fuzzing_canary)]
        panic!("the canary was found");
    }
});
