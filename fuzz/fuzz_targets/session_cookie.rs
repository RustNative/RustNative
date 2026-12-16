//! The session cookie: any cookie text, and any bytes sealed as the session
//! middleware seals its cookie, so the fuzzer reaches the session data's
//! own reading past the seal.
#![no_main]
use std::sync::OnceLock;
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use rustnative_server::auth::session::Sessions;
use rustnative_server::config::Secret;
use rustnative_server::fuzzing::{session_opens, session_seal};

fn sessions() -> &'static Sessions {
    static SESSIONS: OnceLock<Sessions> = OnceLock::new();
    SESSIONS.get_or_init(|| Sessions::new(&Secret::new([9; 32]), Duration::from_secs(3600)))
}

fuzz_target!(|data: &[u8]| {
    let _ = session_opens(sessions(), &String::from_utf8_lossy(data));
    let sealed = session_seal(sessions(), data).expect("a nonce");
    let _ = session_opens(sessions(), &sealed);
});
