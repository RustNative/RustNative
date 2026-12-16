//! The update check: a published envelope as read from the network, and a
//! manifest text signed with the trusted key (so the fuzzer reaches the
//! manifest's own checks past the signature).
#![no_main]
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

use ed25519_dalek::{Signer, SigningKey};
use libfuzzer_sys::fuzz_target;
use rustnative_update::{Installation, TrustedKey, public_key};

const SECRET: [u8; 32] = [7; 32];

fn installation() -> &'static Installation {
    static INSTALLATION: OnceLock<Installation> = OnceLock::new();
    INSTALLATION.get_or_init(|| {
        let root = std::env::temp_dir().join("rustnative-fuzz-update");
        let key = TrustedKey::new(&public_key(&SECRET)).expect("a key");
        Installation::new(root, "app", &[key], "1.0.0").expect("an installation")
    })
}

fuzz_target!(|data: &[u8]| {
    let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let _ = installation().check_at(data, now);
    if let Ok(manifest) = std::str::from_utf8(data) {
        let signature = SigningKey::from_bytes(&SECRET).sign(manifest.as_bytes()).to_bytes();
        let hex: String = signature.iter().map(|byte| format!("{byte:02x}")).collect();
        let envelope = serde_json::json!({ "manifest": manifest, "signature": hex });
        let _ = installation().check_at(envelope.to_string().as_bytes(), now);
    }
});
