//! The certificate pin suite ([`rustnative_conformance::certificates`])
//! against a client that does as every backend must, and against ones that do
//! not: it must find each of them out (L6-F33).

use std::panic::{AssertUnwindSafe, catch_unwind};

use rustnative_conformance::certificates::{certificate, key_pins};
use rustnative_core::subject_public_key_info;
use sha2::{Digest as _, Sha256};

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn key_digest(certificate: &[u8]) -> Option<[u8; 32]> {
    subject_public_key_info(certificate).ok().map(sha256)
}

#[test]
fn a_client_that_pins_the_key_passes() {
    key_pins(key_digest);
}

/// Why the suite failed the client `digest_of_key`: nothing if it passed it.
fn fault(digest_of_key: impl Fn(&[u8]) -> Option<[u8; 32]>) -> String {
    let Err(reason) = catch_unwind(AssertUnwindSafe(|| key_pins(digest_of_key))) else {
        return String::new();
    };
    let plain = reason.downcast_ref::<&str>().map(ToString::to_string);
    plain.or_else(|| reason.downcast_ref::<String>().cloned()).unwrap_or_default()
}

#[test]
fn a_client_that_reads_a_certificate_another_way_is_found_out() {
    // The whole certificate, as pins were.
    assert!(
        fault(|certificate| Some(sha256(certificate)))
            .contains("SHA-256 of its subject public key info")
    );
    // The key's bits without its algorithm.
    let bits = |certificate: &[u8]| subject_public_key_info(certificate).ok()?.get(2..).map(sha256);
    assert!(fault(bits).contains("SHA-256 of its subject public key info"));
    // An answer where there is no certificate: zeros can be pinned.
    let lenient = |certificate: &[u8]| Some(key_digest(certificate).unwrap_or_default());
    assert!(fault(lenient).contains("cut off at 0"));
    // Right for what openssl made, and wrong for a certificate of version 3.
    let first = |certificate: &[u8]| {
        let key = subject_public_key_info(certificate).ok()?;
        Some(sha256(if key.len() > 100 { key } else { certificate }))
    };
    assert!(fault(first).contains("renewed for the same key is refused"));
}

#[test]
fn a_certificate_is_signed_over_all_that_it_says() {
    let key = [0x30, 0x04, 0x30, 0x00, 0x03, 0x00];
    let mut signed = Vec::new();
    let made = certificate("localhost", 5, &key, |bytes| {
        signed = bytes.to_vec();
        vec![0xAB; 3]
    });
    assert_eq!(subject_public_key_info(&made).ok(), Some(&key[..]));
    assert!(made.windows(signed.len()).any(|part| part == signed) && made.ends_with(&[0xAB; 3]));
    assert!(signed.windows(9).any(|part| part == b"localhost"));
}
