//! How long a message is, and which of its fields are about the connection
//! it came on: the one reading of both for everything here that passes a
//! message on or reads one off a socket (the traffic splitter, the
//! serverless shapes, [`crate::serverless::outbound`]). Two readings of one
//! message are how a second message is hidden inside the first.

use http::HeaderMap;
use http::header::{CONNECTION, CONTENT_LENGTH, HeaderName, TRANSFER_ENCODING};

/// The fields that are about one connection, lowercase (RFC 9110 section
/// 7.6.1, and the older ones that were never named in `Connection`).
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// What a head says of its body's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    /// `Content-Length`.
    Length(usize),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// Neither.
    Unsaid,
}

/// The framing that a head with these `Content-Length` and
/// `Transfer-Encoding` fields states; `None` where two readers could
/// disagree (RFC 9112 section 6.3): both, either one twice, a length that is
/// not a number, or a coding other than `chunked`.
pub(crate) fn stated<'a>(
    lengths: impl IntoIterator<Item = &'a [u8]>,
    codings: impl IntoIterator<Item = &'a [u8]>,
) -> Option<Framing> {
    let (mut lengths, mut codings) = (lengths.into_iter(), codings.into_iter());
    match ((lengths.next(), lengths.next()), (codings.next(), codings.next())) {
        ((None, _), (None, _)) => Some(Framing::Unsaid),
        ((Some(length), None), (None, _)) if length.iter().all(u8::is_ascii_digit) => {
            std::str::from_utf8(length).ok()?.parse().ok().map(Framing::Length)
        }
        ((None, _), (Some(coding), None)) if coding.eq_ignore_ascii_case(b"chunked") => {
            Some(Framing::Chunked)
        }
        _ => None,
    }
}

/// [`stated`], of `headers`.
pub(crate) fn of(headers: &HeaderMap) -> Option<Framing> {
    let values = |name: &HeaderName| headers.get_all(name).iter().map(http::HeaderValue::as_bytes);
    stated(values(&CONTENT_LENGTH), values(&TRANSFER_ENCODING))
}

/// Takes the fields about one connection out of `headers`: the known ones,
/// and those `Connection` names.
pub(crate) fn strip(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

/// Whether the field `name` is written by whoever writes the message to the
/// connection, never by the application.
pub(crate) fn is_the_writer_s(name: &str) -> bool {
    ["content-length", "host"].iter().chain(&HOP_BY_HOP).any(|one| one.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_stated_in_two_ways_is_none() {
        let read = |lengths: &[&'static str], codings: &[&'static str]| {
            let mut headers = HeaderMap::new();
            for (name, values) in [(CONTENT_LENGTH, lengths), (TRANSFER_ENCODING, codings)] {
                for value in values {
                    headers.append(&name, http::HeaderValue::from_static(value));
                }
            }
            of(&headers)
        };
        assert_eq!(read(&[], &[]), Some(Framing::Unsaid));
        assert_eq!(read(&["12"], &[]), Some(Framing::Length(12)));
        assert_eq!(read(&[], &["Chunked"]), Some(Framing::Chunked));
        for (lengths, codings) in [
            (&["3", "5"][..], &[][..]),
            (&["3", "3"], &[]),
            (&["3, 3"], &[]),
            (&["+3"], &[]),
            (&[""], &[]),
            (&["99999999999999999999999"], &[]),
            (&["3"], &["chunked"]),
            (&[], &["chunked", "chunked"]),
            (&[], &["gzip, chunked"]),
            (&[], &["identity"]),
        ] {
            assert_eq!(read(lengths, codings), None, "{lengths:?} {codings:?}");
        }
    }

    #[test]
    fn what_is_about_the_connection_goes_with_what_it_names() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("connection", "close, X-Internal"),
            ("connection", "x-other ,, bad name"),
            ("x-internal", "1"),
            ("x-other", "1"),
            ("te", "trailers"),
            ("keep-alive", "timeout=5"),
            ("upgrade", "h2c"),
            ("accept", "text/html"),
        ] {
            headers.append(HeaderName::from_static(name), http::HeaderValue::from_static(value));
        }
        strip(&mut headers);
        assert_eq!(headers.keys().map(HeaderName::as_str).collect::<Vec<_>>(), ["accept"]);
    }
}
