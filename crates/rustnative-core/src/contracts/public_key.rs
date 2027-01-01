//! The public key inside an X.509 certificate, in the bytes the certificate
//! has it in: what a pin of [`CertificatePins`](super::CertificatePins) names
//! (STANDARDS.md CRY-5).

use super::ServiceError;

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const SEQUENCE: u8 = 0x30;
/// `[0]`, which a certificate of version 2 or 3 begins with.
const VERSION: u8 = 0xA0;

/// The subject public key info (SPKI) of `certificate`, which is DER: the
/// key and its algorithm. A certificate renewed for the same key has the
/// same one.
///
/// This finds the key and vouches for nothing: whether the certificate is to
/// be trusted is the TLS library's to say. It takes DER alone, so there is
/// one reading of the bytes: no indefinite or overlong length, and nothing
/// after the end.
///
/// # Errors
///
/// `certificate` is not the DER of a certificate.
pub fn subject_public_key_info(certificate: &[u8]) -> Result<&[u8], ServiceError> {
    find(certificate).ok_or_else(|| ServiceError::new("not the DER of an X.509 certificate"))
}

fn find(certificate: &[u8]) -> Option<&[u8]> {
    let certificate = only(certificate, SEQUENCE)?;
    let (signed, signature) = element(certificate.contents, SEQUENCE)?;
    let (_algorithm, signature) = element(signature, SEQUENCE)?;
    only(signature, BIT_STRING)?;
    let mut fields = signed.contents;
    if fields.first() == Some(&VERSION) {
        fields = element(fields, VERSION)?.1;
    }
    // The serial number, the signature's algorithm, the issuer, the validity
    // and the subject.
    for tag in [INTEGER, SEQUENCE, SEQUENCE, SEQUENCE, SEQUENCE] {
        fields = element(fields, tag)?.1;
    }
    let (key, _extensions) = element(fields, SEQUENCE)?;
    let (_algorithm, bits) = element(key.contents, SEQUENCE)?;
    only(bits, BIT_STRING)?;
    Some(key.whole)
}

/// One DER element.
struct Element<'a> {
    /// With its tag and its length.
    whole: &'a [u8],
    contents: &'a [u8],
}

/// The element `input` begins with, if its tag is `tag`, and what follows it.
fn element(input: &[u8], tag: u8) -> Option<(Element<'_>, &[u8])> {
    let (_, after_tag) = input.split_first().filter(|(first, _)| **first == tag)?;
    let (&first, after_length) = after_tag.split_first()?;
    let (length, body) = if first < 0x80 {
        (usize::from(first), after_length)
    } else {
        let count = usize::from(first & 0x7F);
        if count > 4 {
            return None;
        }
        let (digits, body) = after_length.split_at_checked(count)?;
        let length = digits.iter().fold(0_u32, |length, digit| length << 8 | u32::from(*digit));
        // DER has the shortest form alone, and no length without digits
        // (0x80, an indefinite one).
        if length < 0x80 || digits.first() == Some(&0) {
            return None;
        }
        (usize::try_from(length).ok()?, body)
    };
    let (contents, rest) = body.split_at_checked(length)?;
    let whole = input.get(..input.len() - rest.len())?;
    Some((Element { whole, contents }, rest))
}

/// The one element `input` is, if its tag is `tag`.
fn only(input: &[u8], tag: u8) -> Option<Element<'_>> {
    element(input, tag).filter(|(_, rest)| rest.is_empty()).map(|(element, _)| element)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{BIT_STRING, INTEGER, SEQUENCE, VERSION, element, subject_public_key_info};

    /// A certificate `openssl req -x509` made for a key that was thrown away.
    /// It is of version 1: it says no version and has no extensions.
    const MADE: &str = "\
        308201203081c802090099bfd5c1e4f7c022300a06082a8648ce3d04030230193117301506035504\
        030c0e70696e6e65642e6578616d706c65301e170d3236313232373230333333325a170d33363132\
        32343230333333325a30193117301506035504030c0e70696e6e65642e6578616d706c6530593013\
        06072a8648ce3d020106082a8648ce3d0301070342000460e65be6b41bc353f84ca6506b8ae9eea4\
        02b180966a4e781b941bda8f49e43e0233ae4144f290f3c6629929170ccf3dd62d4a9c783533e376\
        9102ae3fe58daa300a06082a8648ce3d04030203470030440220186d8819c5b67270da7da819a912\
        bb547e24343c871585bc3c4fedb7ac94855402203733f4fdc56b3418d81502bd1e74919ec3e668af\
        0840d2cfda558803876a2adc";
    /// Where `openssl x509 -pubkey` found its key.
    const KEY: std::ops::Range<usize> = 116..207;

    fn made() -> Vec<u8> {
        let digits = MADE.as_bytes().as_chunks::<2>().0.iter();
        digits
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let contents = parts.concat();
        let length = u16::try_from(contents.len()).unwrap().to_be_bytes();
        let head = match length {
            [0, short @ 0..0x80] => vec![tag, short],
            [0, long] => vec![tag, 0x81, long],
            [high, low] => vec![tag, 0x82, high, low],
        };
        [head, contents].concat()
    }

    /// A certificate of version 3 for `key`, as small as one can be.
    fn certificate(key: &[u8]) -> Vec<u8> {
        let empty = der(SEQUENCE, &[]);
        let version = der(VERSION, &[&der(INTEGER, &[&[2]])]);
        let serial = der(INTEGER, &[&[1]]);
        let extensions = der(0xA3, &[&empty]);
        let signed =
            der(SEQUENCE, &[&version, &serial, &empty, &empty, &empty, &empty, key, &extensions]);
        der(SEQUENCE, &[&signed, &empty, &der(BIT_STRING, &[&[0]])])
    }

    #[test]
    fn the_key_is_the_one_openssl_finds() {
        let made = made();
        let key = subject_public_key_info(&made).unwrap();
        assert_eq!(key, &made[KEY]);
        assert_eq!(subject_public_key_info(&certificate(key)).unwrap(), key, "of version 3");
    }

    #[test]
    fn what_is_cut_off_or_goes_on_is_no_certificate() {
        for whole in [made(), certificate(&made()[KEY])] {
            for end in 0..whole.len() {
                assert!(subject_public_key_info(&whole[..end]).is_err(), "cut off at {end}");
            }
            assert!(subject_public_key_info(&[whole.as_slice(), &[0]].concat()).is_err());
        }
    }

    #[test]
    fn a_length_is_read_one_way_alone() {
        let body = [0; 0x80];
        for length in [
            &[0x80][..],                     // indefinite
            &[0x81, 0x7F],                   // longer than it need be
            &[0x82, 0x00, 0x80],             // with a zero in front
            &[0x81],                         // cut off
            &[0x84, 0xFF, 0xFF, 0xFF, 0xFF], // of what is not there
            &[0x85, 1, 0, 0, 0, 0x80],       // of more than four bytes
            &[0xFF],                         // reserved
        ] {
            let bytes = [&[SEQUENCE][..], length, &body].concat();
            assert!(element(&bytes, SEQUENCE).is_none(), "{length:02X?}");
            // The same length deep inside a certificate.
            assert!(subject_public_key_info(&certificate(&bytes)).is_err(), "{length:02X?}");
        }
        let (whole, rest) = element(&[&[SEQUENCE, 0x81, 0x80][..], &body, &[9]].concat(), SEQUENCE)
            .map(|(element, rest)| (element.whole.len(), rest.to_vec()))
            .unwrap();
        assert_eq!((whole, rest), (0x83, vec![9]));
    }

    #[test]
    fn a_key_that_is_not_an_algorithm_and_its_bits_is_none() {
        let (algorithm, bits) = (der(SEQUENCE, &[]), der(BIT_STRING, &[&[0]]));
        let parts: [&[&[u8]]; 5] =
            [&[], &[&algorithm], &[&bits], &[&bits, &algorithm], &[&algorithm, &bits, &bits]];
        for parts in parts {
            let certificate = certificate(&der(SEQUENCE, parts));
            assert!(subject_public_key_info(&certificate).is_err(), "{parts:02X?}");
        }
        let key = der(SEQUENCE, &[&algorithm, &bits]);
        assert_eq!(subject_public_key_info(&certificate(&key)).unwrap(), key);
    }

    // Every single byte of a certificate changed to every other: whatever it
    // says then, the answer is an error or a part of it.
    #[test]
    fn no_changed_byte_panics_it_or_leads_it_outside() {
        // Under Miri only some others, the ends among them.
        let step = if cfg!(miri) { 51 } else { 1 };
        for whole in [made(), certificate(&made()[KEY])] {
            for at in 0..whole.len() {
                for byte in (0..=u8::MAX).step_by(step) {
                    let mut changed = whole.clone();
                    changed[at] = byte;
                    if let Ok(key) = subject_public_key_info(&changed) {
                        assert!(changed.as_ptr_range().contains(&key.as_ptr()));
                        assert!(only_a_key(key), "{at}: {byte:02X}");
                    }
                }
            }
        }
    }

    fn only_a_key(key: &[u8]) -> bool {
        element(key, SEQUENCE)
            .is_some_and(|(key, rest)| rest.is_empty() && !key.contents.is_empty())
    }

    /// Bytes that are often DER, or nearly.
    fn nearly_der() -> impl Strategy<Value = Vec<u8>> {
        let tag = prop::sample::select(vec![INTEGER, BIT_STRING, SEQUENCE, VERSION, 0xA3, 0x1F]);
        let leaf = prop::collection::vec(any::<u8>(), 0..6);
        leaf.prop_recursive(4, 64, 8, move |inner| {
            let length = prop::option::weighted(0.1, any::<u8>());
            (tag.clone(), length, prop::collection::vec(inner, 0..9)).prop_map(
                |(tag, length, parts)| {
                    let mut bytes = der(tag, &parts.iter().map(Vec::as_slice).collect::<Vec<_>>());
                    if let Some(length) = length {
                        bytes[1] = length;
                    }
                    bytes
                },
            )
        })
    }

    proptest! {
        #[test]
        fn no_bytes_panic_it(bytes in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..400),
            nearly_der(),
            nearly_der().prop_map(|key| certificate(&key)),
        ]) {
            if let Ok(key) = subject_public_key_info(&bytes) {
                prop_assert!(bytes.windows(key.len()).any(|part| part == key) && only_a_key(key));
            }
        }
    }
}
