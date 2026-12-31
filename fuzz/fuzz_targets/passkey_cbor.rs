//! The passkey reader: the CBOR subset on any bytes, and a registration
//! whose client data and relying party check out, so the fuzzer's bytes
//! reach the attestation object and the COSE key inside it.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_server::auth::passkey::Passkeys;
use rustnative_server::auth::session::Session;
use sha2::{Digest, Sha256};

/// CBOR for a byte or text string's head: `major` and `length`.
fn head(out: &mut Vec<u8>, major: u8, length: usize) {
    let major = major << 5;
    match length {
        0..=23 => out.push(major | length as u8),
        24..=0xff => out.extend([major | 24, length as u8]),
        _ => {
            out.push(major | 25);
            out.extend((length as u16).to_be_bytes());
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if let Some(used) = rustnative_server::fuzzing::cbor(data) {
        assert!(used <= data.len(), "read past the end");
    }
    if data.len() > 0xffff - 32 {
        return;
    }
    let passkeys = Passkeys::new("example.com", "https://example.com");
    let session = Session::default();
    let challenge = passkeys.start_registration(&session, b"ada").expect("it is kept in memory");
    let client = serde_json::json!({
        "type": "webauthn.create",
        "challenge": challenge,
        "origin": "https://example.com",
    })
    .to_string();
    // { "authData": rpIdHash ‖ data }
    let mut auth = Sha256::digest(b"example.com").to_vec();
    auth.extend_from_slice(data);
    let mut object = vec![0xa1];
    head(&mut object, 3, 8);
    object.extend_from_slice(b"authData");
    head(&mut object, 2, auth.len());
    object.extend_from_slice(&auth);
    let _ = passkeys.register(&session, b"ada", client.as_bytes(), &object);
});
