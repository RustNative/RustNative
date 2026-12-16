//! The session cookie: any cookie text, and any bytes sealed with the
//! session key, so the fuzzer reaches the session data's own reading past
//! the seal.
#![no_main]
use std::sync::OnceLock;
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use rustnative_server::auth::session::{Sealer, Sessions};
use rustnative_server::config::Secret;

const KEY: Secret<[u8; 32]> = Secret::new([9; 32]);

fn keys() -> &'static (Sessions, Sealer) {
    static KEYS: OnceLock<(Sessions, Sealer)> = OnceLock::new();
    KEYS.get_or_init(|| (Sessions::new(&KEY, Duration::from_secs(3600)), Sealer::new(&KEY)))
}

fuzz_target!(|data: &[u8]| {
    let (sessions, sealer) = keys();
    let _ = rustnative_server::fuzzing::session_opens(sessions, &String::from_utf8_lossy(data));
    let sealed = sealer.seal(b"", data).expect("a nonce");
    let _ = rustnative_server::fuzzing::session_opens(sessions, &sealed);
});
