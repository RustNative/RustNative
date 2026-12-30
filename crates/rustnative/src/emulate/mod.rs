//! Local emulators for the serverless hosts (`PLAN.md` Web milestone K):
//! `rustnative serve lambda` runs a function binary behind a function
//! runtime's API, and `rustnative serve wagi` runs a `wasm32-wasip1`
//! module per request under an edge host's limits. Both answer HTTP on a
//! local address, so the application can be browsed and tested in the shape
//! it will be deployed in.

pub mod lambda;
pub mod wagi;

use std::fmt::Write as _;
use std::io::{BufReader, Read, Write};

use rustnative_core::pace::PacedStream;

use crate::error::Error;
use crate::net;

/// Wraps an I/O error with what was being done.
pub fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let what = what.into();
    move |cause| Error::Io { what, cause }
}

/// A request as the emulators read it off a socket. Its `Debug` prints
/// neither the query, a header's value nor the body. It prints the path, and
/// with it a token that is a part of one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HttpRequest {
    /// `GET`, `POST`, ….
    pub method: String,
    /// The path and query.
    pub target: String,
    /// The headers, names lowercased, in order.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// The client's address, which a host hands the function (WAGI's
    /// `REMOTE_ADDR`, a function runtime's `sourceIp`).
    pub peer: Option<std::net::SocketAddr>,
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("target", &self.path())
            .field("headers", &names(&self.headers))
            .field("body", &format_args!("{} bytes", self.body.len()))
            .field("peer", &self.peer)
            .finish()
    }
}

impl HttpRequest {
    /// The first header named `name` (lowercase).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// The path, without the query.
    #[must_use]
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("/")
    }

    /// The query, without the `?`.
    #[must_use]
    pub fn query(&self) -> &str {
        self.target.split_once('?').map_or("", |(_, query)| query)
    }
}

/// Headers, names lowercased, in order.
type Headers = Vec<(String, String)>;

/// The names of `pairs`, for a `Debug` that must not print their values.
fn names(pairs: &[(String, String)]) -> Vec<&str> {
    pairs.iter().map(|(name, _)| name.as_str()).collect()
}

/// What a head says of its body's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// `Content-Length`.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// Neither.
    Unsaid,
}

/// The framing `headers` state; `None` where two readers could disagree
/// (RFC 9112 section 6.3): both, either one twice, a length that is not a
/// number, or a coding other than `chunked`. The rule of
/// `rustnative_server`'s own `framing`.
fn framing(headers: &[(String, String)]) -> Option<Framing> {
    let values = |name: &str| -> Vec<&str> {
        headers.iter().filter(|(key, _)| key == name).map(|(_, value)| value.as_str()).collect()
    };
    match (values("content-length").as_slice(), values("transfer-encoding").as_slice()) {
        ([], []) => Some(Framing::Unsaid),
        ([length], []) if length.bytes().all(|byte| byte.is_ascii_digit()) => {
            length.parse().ok().map(Framing::Length)
        }
        ([], [coding]) if coding.eq_ignore_ascii_case("chunked") => Some(Framing::Chunked),
        _ => None,
    }
}

/// Why a body was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadBody {
    /// Larger than allowed.
    TooLarge,
    /// Cut short, late, or not framed as it says.
    Broken,
}

/// The body `framing` describes, all of it or none, and never more than
/// `limit` bytes in memory. One whose length is not stated ends where the
/// connection does (`to_the_end`), or is not there.
fn read_body(
    reader: &mut impl Read,
    framing: Framing,
    limit: u64,
    to_the_end: bool,
) -> Result<Vec<u8>, BadBody> {
    let mut body = Vec::new();
    let mut take = |reader: &mut dyn Read, length: u64| -> Result<u64, BadBody> {
        let before = body.len();
        reader.take(length).read_to_end(&mut body).map_err(|_| BadBody::Broken)?;
        Ok(u64::try_from(body.len() - before).unwrap_or(u64::MAX))
    };
    match framing {
        Framing::Length(length) if length > limit => return Err(BadBody::TooLarge),
        Framing::Length(length) => {
            if take(reader, length)? != length {
                return Err(BadBody::Broken);
            }
        }
        Framing::Unsaid if !to_the_end => {}
        Framing::Unsaid => {
            if take(reader, limit.saturating_add(1))? > limit {
                return Err(BadBody::TooLarge);
            }
        }
        Framing::Chunked => {
            let mut left = limit;
            loop {
                let line = chunk_line(reader)?;
                let size = line.split(';').next().unwrap_or_default().trim_end();
                if size.is_empty() || !size.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(BadBody::Broken);
                }
                let size = u64::from_str_radix(size, 16).map_err(|_| BadBody::TooLarge)?;
                if size == 0 {
                    // The trailers, up to the empty line.
                    while !chunk_line(reader)?.is_empty() {}
                    break;
                }
                left = left.checked_sub(size).ok_or(BadBody::TooLarge)?;
                if take(reader, size)? != size || !chunk_line(reader)?.is_empty() {
                    return Err(BadBody::Broken);
                }
            }
        }
    }
    Ok(body)
}

/// One line of a chunked body, without its end.
fn chunk_line(reader: &mut impl Read) -> Result<String, BadBody> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        if line.len() > 4096 || reader.read_exact(&mut byte).is_err() {
            return Err(BadBody::Broken);
        }
        line.push(byte[0]);
    }
    line.truncate(line.len() - 2);
    String::from_utf8(line).map_err(|_| BadBody::Broken)
}

/// A message's head as its first line and its headers.
fn parse_head(head: &[u8]) -> Option<(String, Headers)> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let first = lines.next()?.to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Some((first, headers))
}

/// Reads one request, with a body of at most `limit` bytes. One that is too
/// large, or that does not say plainly how long it is, is answered here, as
/// the hosts do, and is `None`.
pub fn read_request(stream: &mut PacedStream, limit: u64) -> Option<HttpRequest> {
    read_request_or(stream, limit, |_| {})
}

/// [`read_request`], telling `refused` of a request that was answered here,
/// which has its head and no body.
pub fn read_request_or(
    stream: &mut PacedStream,
    limit: u64,
    refused: impl FnOnce(&HttpRequest),
) -> Option<HttpRequest> {
    let head = net::read_until(stream, b"\r\n\r\n", net::HEAD_LIMIT, net::HEAD_WITHIN)?;
    let (first, headers) = parse_head(&head)?;
    let mut first = first.split_whitespace();
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let body = framing(&headers).ok_or(BadBody::Broken).and_then(|framing| {
        let mut reader = BufReader::new(net::Timed::new(stream, net::BODY_WITHIN));
        read_body(&mut reader, framing, limit, false)
    });
    let mut request =
        HttpRequest { method, target, headers, body: Vec::new(), peer: stream.peer_addr().ok() };
    let (status, why) = match body {
        Ok(body) => {
            request.body = body;
            return Some(request);
        }
        Err(BadBody::TooLarge) => (413, "the request is larger than the host allows"),
        Err(BadBody::Broken) => (400, "the request's body is not what its head says"),
    };
    refused(&request);
    write_error(stream, status, why);
    net::drain(stream);
    None
}

/// Writes a whole response and closes the exchange.
pub fn write_response(
    stream: &mut PacedStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) {
    let reason = http_reason(status);
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        // A line break would start a header, or a body, of its own.
        if [name, value]
            .iter()
            .any(|text| text.contains(|char: char| char.is_control() && char != '\t'))
        {
            rustnative_core::log::error(&format!(
                "warning: the header {name:?} holds a control character, and is not sent"
            ));
            continue;
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
    )]
    let _ = stream.write_all(head.as_bytes());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
    )]
    let _ = stream.write_all(body);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
    )]
    let _ = stream.flush();
}

/// A plain-text error response.
pub fn write_error(stream: &mut PacedStream, status: u16, message: &str) {
    write_response(
        stream,
        status,
        &[("content-type".into(), "text/plain; charset=utf-8".into())],
        message.as_bytes(),
    );
}

const fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lambda::LambdaOptions;

    #[test]
    fn a_functions_options_print_the_names_of_the_secrets_only() {
        let env = vec![("API_KEY".to_owned(), "zq-marker".to_owned())];
        let printed = format!("{:?}", LambdaOptions { env, ..LambdaOptions::default() });
        assert!(!printed.contains("zq-marker") && printed.contains("API_KEY"), "{printed}");
    }

    #[test]
    fn a_request_prints_no_value_that_lets_somebody_in() {
        let request = HttpRequest {
            target: "/callback?code=zq-1".into(),
            headers: vec![("cookie".into(), "sid=zq-2".into())],
            body: b"password=zq-3".to_vec(),
            ..HttpRequest::default()
        };
        let printed = format!("{request:?}");
        // Bytes print as numbers: 122, 113 is `zq`.
        assert!(!printed.contains("zq-") && !printed.contains("122, 113"), "{printed}");
        assert!(printed.contains("/callback") && printed.contains("cookie"), "{printed}");
    }

    fn chunked(mut body: &[u8]) -> Result<Vec<u8>, BadBody> {
        read_body(&mut body, Framing::Chunked, 64, true)
    }

    // L10-F17, and L9's `unchunk`: a body that was cut short, or is not
    // chunked as it says, is never passed on as if it were whole.
    #[test]
    fn a_chunked_body_is_whole_or_refused() {
        assert_eq!(chunked(b"3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
        assert_eq!(chunked(b"1\r\na\r\n0\r\nTrailer: x\r\n\r\n").unwrap(), b"a");
        for broken in [
            &b""[..],
            b"3\r\nab",
            b"3\r\nabc",
            b"3\r\nabc\r\n",
            b"3\r\nabcXY0\r\n\r\n",
            b"3\r\nabc\r\n0\r\n",
            b"\r\nabc\r\n0\r\n\r\n",
            b"+3\r\nabc\r\n0\r\n\r\n",
            b"0x3\r\nabc\r\n0\r\n\r\n",
            b"zz\r\nabc\r\n0\r\n\r\n",
        ] {
            assert_eq!(chunked(broken), Err(BadBody::Broken), "{}", broken.escape_ascii());
        }
        assert_eq!(chunked(b"41\r\n"), Err(BadBody::TooLarge));
        assert_eq!(chunked(b"ffffffffffffffffff\r\n"), Err(BadBody::TooLarge));
    }

    #[test]
    fn a_length_stated_in_two_ways_is_none() {
        let read = |headers: &[(&str, &str)]| {
            let headers: Vec<_> =
                headers.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
            framing(&headers)
        };
        assert_eq!(read(&[]), Some(Framing::Unsaid));
        assert_eq!(read(&[("content-length", "12")]), Some(Framing::Length(12)));
        assert_eq!(read(&[("transfer-encoding", "Chunked")]), Some(Framing::Chunked));
        for headers in [
            &[("content-length", "3"), ("content-length", "3")][..],
            &[("content-length", "+3")],
            &[("content-length", "")],
            &[("content-length", "3"), ("transfer-encoding", "chunked")],
            &[("transfer-encoding", "gzip, chunked")],
        ] {
            assert_eq!(read(headers), None, "{headers:?}");
        }
    }

    // L10-F8: refused by the length it states, before any of it is read or
    // room is made for it.
    #[test]
    fn a_request_larger_than_the_host_allows_is_refused_by_its_head() {
        let (mut client, mut server) = net::tests::pair();
        client.write_all(b"POST / HTTP/1.1\r\nContent-Length: 67108864\r\n\r\n").unwrap();
        assert_eq!(read_request(&mut server, 1024), None);
        drop(server);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    }

    // L10-F8: a client that sends all of its body before it reads gets the
    // answer, not a reset connection.
    #[test]
    fn a_client_still_sending_gets_the_refusal() {
        let (mut client, mut server) = net::tests::pair();
        let refusing = std::thread::spawn(move || read_request(&mut server, 1024));
        let body = vec![b'x'; 8 << 20];
        let head = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", body.len());
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(&body).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        drop(client);
        assert_eq!(refusing.join().unwrap(), None);
    }

    #[test]
    fn a_header_with_a_line_break_is_not_sent() {
        let (mut client, mut server) = net::tests::pair();
        let headers = [("x".to_owned(), "a\r\nset-cookie: b".to_owned()), ("y".into(), "c".into())];
        write_response(&mut server, 200, &headers, b"");
        drop(server);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(!answer.contains("set-cookie") && answer.contains("y: c"), "{answer}");
    }
}
