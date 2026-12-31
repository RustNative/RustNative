//! Certificate pins ([`CertificatePins`]) as every backend that enforces them
//! must read them (STANDARDS.md CRY-5): a pin names the public key, so a
//! renewed certificate passes, and the backup key's does.
//!
//! [`certificate`] makes the certificates, for a server of a test's own too:
//! no private key is kept in this repository.

use rustnative_core::{CertificatePins, HostPins};

/// A certificate of version 3 for `host` (a name, not an address) and for
/// `key`, a subject public key info in DER, valid from 2020 to 2049. `sign`
/// is given what the authority signs and answers its ECDSA signature with
/// SHA-256, in DER. Another `serial` makes a renewed certificate.
///
/// # Panics
///
/// `host` or `key` is longer than a certificate holds here (64 KiB).
#[must_use]
pub fn certificate(
    host: &str,
    serial: u8,
    key: &[u8],
    sign: impl FnOnce(&[u8]) -> Vec<u8>,
) -> Vec<u8> {
    const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
    const ALTERNATIVE_NAME: &[u8] = &[0x55, 0x1D, 0x11];
    const ECDSA_WITH_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    let algorithm = der(0x30, &[&der(0x06, &[ECDSA_WITH_SHA256])]);
    let common = der(0x30, &[&der(0x06, &[COMMON_NAME]), &der(0x0C, &[host.as_bytes()])]);
    let name = der(0x30, &[&der(0x31, &[&common])]);
    let validity = der(0x30, &[&der(0x17, &[b"200101000000Z"]), &der(0x17, &[b"491231235959Z"])]);
    let names = der(0x30, &[&der(0x82, &[host.as_bytes()])]);
    let alternative = der(0x30, &[&der(0x06, &[ALTERNATIVE_NAME]), &der(0x04, &[&names])]);
    let signed = der(
        0x30,
        &[
            &der(0xA0, &[&der(0x02, &[&[2]])]),
            // Below 0x80: a serial number is not negative.
            &der(0x02, &[&[serial & 0x7F]]),
            &algorithm,
            &name,
            &validity,
            &name,
            key,
            &der(0xA3, &[&der(0x30, &[&alternative])]),
        ],
    );
    let signature = sign(&signed);
    der(0x30, &[&signed, &algorithm, &der(0x03, &[&[0], &signature])])
}

/// One DER element.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let contents = parts.concat();
    assert!(contents.len() <= 0xFFFF, "too long to encode");
    let mut element = match contents.len().to_be_bytes() {
        [.., 0, short @ 0..0x80] => vec![tag, short],
        [.., 0, long] => vec![tag, 0x81, long],
        [.., high, low] => vec![tag, 0x82, high, low],
    };
    element.extend(contents);
    element
}

/// What a backend makes of a certificate it was shown: `digest_of_key` is its
/// own path from the certificate's DER to the digest it looks for among the
/// pins, or `None` where there is none and the request is refused.
///
/// The digest is the one `openssl` prints for the certificate's key; a
/// certificate renewed for the same key, and one for the backup key, are let
/// through, and one for another key is not; and what is no certificate has no
/// digest.
///
/// # Panics
///
/// A promise is broken.
pub fn key_pins(digest_of_key: impl Fn(&[u8]) -> Option<[u8; 32]>) {
    let made = bytes(MADE);
    assert_eq!(
        digest_of_key(&made).as_ref().map(<[u8; 32]>::as_slice),
        Some(bytes(DIGEST).as_slice()),
        "the pin of a key is the SHA-256 of its subject public key info"
    );

    // Nobody signs these: a pin is asked about once the TLS library has
    // judged the certificate.
    let of =
        |serial, key: u8| certificate("pinned.example", serial, &key_info(key), |_| vec![0; 70]);
    let (current, backup) = (of(1, 1), of(1, 2));
    let (first, second) = (digest_of_key(&current), digest_of_key(&backup));
    assert!(first.is_some() && second.is_some(), "a certificate without a digest");
    let pins = CertificatePins::new().pin(
        "pinned.example",
        first.unwrap_or_default(),
        second.unwrap_or_default(),
    );
    assert!(pins.is_ok(), "two keys have one digest");
    let pins = pins.unwrap_or_default();
    let passes =
        |certificate: &[u8]| match (pins.lookup("pinned.example"), digest_of_key(certificate)) {
            (HostPins::Pinned(digests), Some(digest)) => digests.contains(&digest),
            _ => false,
        };
    assert!(passes(&current), "the certificate that was pinned is refused");
    let renewed = of(2, 1);
    assert_ne!(renewed, current);
    assert!(passes(&renewed), "a certificate renewed for the same key is refused");
    assert!(passes(&backup), "the backup key's certificate is refused");
    assert!(!passes(&of(1, 3)), "a certificate for another key passes");

    for end in 0..current.len() {
        assert_eq!(digest_of_key(&current[..end]), None, "a certificate cut off at {end}");
    }
    assert_eq!(digest_of_key(&[current.as_slice(), &[0]].concat()), None, "more than one");
}

/// The subject public key info of a P-256 key whose point is all `byte`: no
/// key of anybody's.
fn key_info(byte: u8) -> Vec<u8> {
    const EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    const P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    let algorithm = der(0x30, &[&der(0x06, &[EC_PUBLIC_KEY]), &der(0x06, &[P256])]);
    der(0x30, &[&algorithm, &der(0x03, &[&[0, 4], &[byte; 64]])])
}

fn bytes(hexadecimal: &str) -> Vec<u8> {
    let digit = |byte: u8| char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok());
    let pairs = hexadecimal.as_bytes().as_chunks::<2>().0.iter();
    pairs.filter_map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?)).collect()
}

/// What `openssl x509 -pubkey | openssl pkey -pubin -outform der | openssl
/// dgst -sha256` prints for [`MADE`].
const DIGEST: &str = "259df62e0c991dc54c7022fdc2d3a63ec3f5bdfbc63c70b6a15644381a476a0d";

/// A certificate `openssl req -x509` made for an RSA key that was thrown away.
const MADE: &str = "\
    308202ae30820196020900f7f03cf74ed93437300d06092a864886f70d01010b050030193117301506035504\
    030c0e70696e6e65642e6578616d706c65301e170d3236313232373230333333325a170d3336313232343230\
    333333325a30193117301506035504030c0e70696e6e65642e6578616d706c6530820122300d06092a864886\
    f70d01010105000382010f003082010a0282010100ac46e3f79ad6545bfd183b82a6609e7a30d1b4aa23ed0a\
    0a2b69c89a828d0ef50fa5f37cdec62ea6f063dbc9672d5b622a5fe5c6c6f1cc97e66f9387d1bc7ba36ed9d7\
    35a913560275b420aba12fcd60f293460dd9616f04310d9a2cd3f7f91d328fe828a895aa7d231c274b072aba\
    8f7a02975c1d94da4506880dfa77487a4a022b8dc6a536f906a8b8f15598ddacc2abba32faa941cf36b8b200\
    d7569de6439b3daa6237e3cc848034c3d8bd88e8124a5af9a954444c4f3de0bbb53fd407685147bc15b51e33\
    2a0a1854325a2eaaf5ff33553db93c98762391aac5c74962d49136548faab603d19ddcbb59bb0f26cf32df75\
    acc65b09bded95fb39c89a4ad50203010001300d06092a864886f70d01010b050003820101004c968bd77eed\
    e77561951b09af6444c924f853d45cb990b202ce0d3054d17944b238b0f6672ef5896d4e09a141f0b0d1a105\
    e5f906fea6631159966a5e265c0c66a74e20b1f22240daf244a1e6e8e85c697c34c8a46f9b583348d3944485\
    262e89589af26ed197d9743de213c675be601dd3c820ac8e1142a795c06b6e3337f18153d0ba4ab2468aeb5a\
    9696bd05d7b2bbd30f48d9efea51fcc9fc1cba51202a4bac2d4d4fe3f8843c39ecb58061457c452b030ce438\
    b2f5d880413329b4f2030511cceb86e51983c0b91cbdbdd3f58f1460569a674a666aec88b5edaee6c62dcc71\
    6518114cf910398ebae3312c9e1dff229a922802028f749dc7f73f1e938e";
