//! Serverless shapes (Web milestone K): the same application —
//! [`crate::AppService::handle`], its routes, security, sessions, server
//! functions, and pages — answering one invocation at a time on the
//! invocation's own thread, in two shapes:
//!
//! - [`lambda`]: a native binary speaking a function runtime's API (AWS
//!   Lambda's), taking HTTP events (API Gateway v2, function URLs) and any
//!   other event (an event batch) through a hook;
//! - [`wagi`]: a `wasm32-wasip1` module run per request by an edge host,
//!   the request in CGI variables and standard input, the response on
//!   standard output (WAGI, as Spin and wagi run it).
//!
//! [`run`] picks the shape from the environment. Configuration and secrets
//! are read from the environment per invocation; nothing the application
//! keeps in a process-wide static crosses invocations except what a service
//! holds. What the host allows a request — its deadline, its memory, its
//! response size — is a [`HostLimits`] in the request's values, which pages
//! read through `rustnative_web::request(&context).limits()`.

pub mod path;

use std::future::Future;
use std::time::Duration;

use bytes::Bytes;
pub use rustnative_web::HostLimits;

use crate::body::Streaming;
use crate::{AppService, ServerApp};

/// Runs `future` to completion on this thread, on a single-threaded
/// runtime that is the invocation's own, dropped when it returns: whatever
/// the invocation spawned and left running is cancelled then — no work
/// outlives the response.
///
/// # Panics
///
/// The runtime could not be made (never on a supported target).
pub fn block_on<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

#[allow(clippy::expect_used, reason = "a single-threaded runtime always builds")]
fn runtime() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    #[cfg(feature = "serve")]
    builder.enable_io();
    builder.enable_time().build().expect("the invocation's runtime")
}

/// The client address a serverless host reported for a request (the
/// function runtime's `sourceIp`, WAGI's `REMOTE_ADDR`), carried as a
/// request extension so [`answer`] keys the rate limit by it rather than
/// putting every caller in one bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(pub std::net::SocketAddr);

/// How much of `deadline` a request may take: some is kept to say that it
/// took too long, before the host ends the process and says nothing.
fn working_time(deadline: Duration) -> Duration {
    deadline.saturating_sub((deadline / 4).min(Duration::from_secs(1)))
}

/// Answers one request: what both shapes do with the request they decoded.
/// A streamed page is answered whole — neither shape streams — and a body
/// past the host's [`HostLimits::response_bytes`] is a `500` rather than a
/// reply the host would refuse, collected only up to that size (`L9-F23`).
/// The client is the request's [`Peer`] extension, when the host reported
/// one. A request whose length is stated in two ways is a `400`, and what is
/// about one connection is taken out of the request and of the answer.
/// After-middleware sees every request once; an answer that is replaced here
/// because it is too large, or its stream too slow, was seen as it was.
///
/// A request that is not answered shortly before the host's
/// [`HostLimits::deadline`] is a `503`. Its [`crate::RequestScope`] ends
/// then: the handler is dropped where it waits, what it spawned in the scope
/// is cancelled, a transaction tied to the scope is rolled back, and
/// [`crate::RequestScope::is_cancelled`] says so to work that asks.
/// **Not stopped:** a handler that blocks this thread instead of waiting (a
/// long computation, a blocking read) — nothing else runs until it is done —
/// and work already on another thread (`Db::run`, `Db::write`), which goes on
/// until it ends or the host stops the process, and is not waited for.
#[must_use]
pub fn answer(
    service: &AppService,
    mut request: http::Request<Bytes>,
    limits: HostLimits,
) -> crate::Response {
    let started = std::time::Instant::now();
    let most = limits.response_bytes.and_then(|bytes| usize::try_from(bytes).ok());
    let most = most.unwrap_or(usize::MAX);
    let deadline = limits.deadline;
    let clear = crate::framing::of(request.headers()).is_some();
    let head = request.method() == http::Method::HEAD;
    crate::framing::strip(request.headers_mut());
    // The host decoded the body: the length is the one it has now.
    if request.headers().contains_key(http::header::CONTENT_LENGTH) {
        let length = request.body().len().into();
        request.headers_mut().insert(http::header::CONTENT_LENGTH, length);
    }
    request.extensions_mut().insert(limits);
    let client = request.extensions().get::<Peer>().map(|peer| peer.0);
    let request = request.map(|body| {
        clear.then_some(body).ok_or_else(|| {
            crate::ServerError::bad_request("The request's length is not clear").into()
        })
    });
    let allowed = deadline.map(working_time);
    let too_large = || {
        service
            .refusal(&crate::ServerError::internal("the response is larger than the host allows"))
    };
    let work = async {
        let response = service.handle_within(request, client, allowed).await;
        let stream = response.extensions().get::<Streaming>().and_then(Streaming::take);
        let Some(mut chunks) = stream else {
            return if response.body().len() > most { too_large() } else { response };
        };
        let mut body = Vec::new();
        while let Some(chunk) = chunks.recv().await {
            if body.len() + chunk.len() > most {
                return too_large();
            }
            body.extend_from_slice(&chunk);
        }
        response.map(|_| Bytes::from(body))
    };
    let mut response = if let (Some(deadline), Some(allowed)) = (deadline, allowed) {
        let runtime = runtime();
        // The handler has `allowed`; a little more, and a stream that goes
        // on is cut off here.
        let last = allowed + deadline.saturating_sub(allowed) / 2;
        let answered = runtime.block_on(async { tokio::time::timeout(last, work).await });
        // Not longer than there is: dropping the runtime would wait for the
        // blocking pool however long it takes.
        runtime.shutdown_timeout(last.saturating_sub(started.elapsed()));
        answered.unwrap_or_else(|_| {
            service.refusal(&crate::ServerError::new(
                http::StatusCode::SERVICE_UNAVAILABLE,
                "The request took too long",
            ))
        })
    } else {
        block_on(work)
    };
    crate::framing::strip(response.headers_mut());
    if head {
        crate::app::without_body(&mut response);
    }
    response
}

/// Runs `app` in the serverless shape the environment names: a function
/// runtime (`AWS_LAMBDA_RUNTIME_API`), or one WAGI request
/// (`REQUEST_METHOD`).
#[must_use = "the process ends with this code"]
pub fn run(app: ServerApp) -> std::process::ExitCode {
    let service = app.into_service();
    if std::env::var_os("AWS_LAMBDA_RUNTIME_API").is_some() {
        lambda::run(&service, None);
        return std::process::ExitCode::SUCCESS;
    }
    if std::env::var_os("REQUEST_METHOD").is_some() {
        return wagi::run(&service);
    }
    eprintln!("not in a serverless host: no AWS_LAMBDA_RUNTIME_API and no REQUEST_METHOD");
    std::process::ExitCode::FAILURE
}

/// Reading an HTTP/1.1 answer off a plain socket that closes after it: the
/// function runtime's API and [`outbound`]. An answer that is cut short,
/// malformed, longer than allowed, or late is an error, never a shorter
/// answer (`L9-F23`).
mod wire {
    use std::io::{Error, ErrorKind, Read, Result};
    use std::net::TcpStream;
    use std::time::Instant;

    use crate::framing::{self, Framing};

    /// Headers, names lowercased.
    pub(super) type Headers = Vec<(String, String)>;

    /// Reads the answer to a `method` request: at most `most` bytes, by
    /// `deadline` when there is one.
    pub(super) fn read(
        stream: &mut TcpStream,
        method: &str,
        most: usize,
        deadline: Option<Instant>,
    ) -> Result<(u16, Headers, Vec<u8>)> {
        let mut answer = Vec::new();
        let mut buffer = [0; 8 * 1024];
        loop {
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Error::new(ErrorKind::TimedOut, "the answer took too long"));
                }
                stream.set_read_timeout(Some(left))?;
            }
            let read = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if answer.len() + read > most {
                return Err(Error::other("the answer is too large"));
            }
            answer.extend_from_slice(&buffer[..read]);
        }
        parse(&answer, method).ok_or_else(|| {
            Error::new(ErrorKind::InvalidData, "the answer is malformed or cut short")
        })
    }

    /// A whole answer: its status, headers, and decoded body, past the
    /// interim answers (`1xx`) before it. A head two readers could read two
    /// ways is no answer.
    pub(super) fn parse(mut answer: &[u8], method: &str) -> Option<(u16, Headers, Vec<u8>)> {
        loop {
            let split = answer.windows(4).position(|window| window == b"\r\n\r\n")?;
            let (status, headers) = head(&String::from_utf8_lossy(&answer[..split]))?;
            let body = &answer[split + 4..];
            // RFC 9110 section 15.2: these come before the answer, any
            // number of them. After a 101 what follows is not HTTP.
            if matches!(status, 100 | 102..=199) {
                answer = body;
                continue;
            }
            let values = |name: &'static str| {
                let named = headers.iter().filter(move |(key, _)| key == name);
                named.map(|(_, value)| value.as_bytes())
            };
            let framing = framing::stated(values("content-length"), values("transfer-encoding"))?;
            // RFC 9112 section 6.3, in its order.
            let body = if method == "HEAD" || matches!(status, 101 | 204 | 304) {
                Vec::new()
            } else {
                match framing {
                    Framing::Chunked => unchunk(body)?,
                    Framing::Length(length) => body.get(..length)?.to_vec(),
                    Framing::Unsaid => body.to_vec(),
                }
            };
            return Some((status, headers, body));
        }
    }

    /// The status and the headers of an answer's head.
    fn head(head: &str) -> Option<(u16, Headers)> {
        // RFC 9110 section 5.5: these in a value are dangerous, since
        // another reader may end the line at them.
        if head.split("\r\n").any(|line| line.contains(['\r', '\n', '\0'])) {
            return None;
        }
        let mut lines = head.split("\r\n");
        let status = lines
            .next()?
            .strip_prefix("HTTP/1.")?
            .split(' ')
            .nth(1)
            .filter(|code| code.len() == 3)?
            .parse::<u16>()
            .ok()
            .filter(|status| (100..600).contains(status))?;
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':')?;
                // RFC 9112 section 5.1: no space before the colon, and no
                // line that goes on with the one before.
                let name = http::HeaderName::from_bytes(name.as_bytes()).ok()?;
                Some((name.as_str().to_owned(), value.trim().to_owned()))
            })
            .collect::<Option<_>>()?;
        Some((status, headers))
    }

    /// A chunked body, decoded; `None` when it is malformed or ends before
    /// its last chunk and the empty line after it.
    pub(crate) fn unchunk(mut body: &[u8]) -> Option<Vec<u8>> {
        fn line<'a>(body: &mut &'a [u8]) -> Option<&'a [u8]> {
            let end = body.windows(2).position(|window| window == b"\r\n")?;
            let line = &body[..end];
            *body = &body[end + 2..];
            Some(line)
        }
        let mut out = Vec::new();
        loop {
            let size = std::str::from_utf8(line(&mut body)?).ok()?.split(';').next()?.trim();
            if size.is_empty() || !size.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let size = usize::from_str_radix(size, 16).ok()?;
            if size == 0 {
                // The trailers, which no one here reads.
                while !line(&mut body)?.is_empty() {}
                return Some(out);
            }
            out.extend_from_slice(body.get(..size)?);
            body = body[size..].strip_prefix(b"\r\n")?;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{parse, unchunk};

        // L9-F23: a body cut short was returned as a whole, shorter one.
        #[test]
        fn a_malformed_or_truncated_chunked_body_is_refused() {
            assert_eq!(unchunk(b"3\r\nabc\r\n0\r\n\r\n").as_deref(), Some(&b"abc"[..]));
            assert_eq!(
                unchunk(b"3;x=y\r\nabc\r\n1\r\nd\r\n0\r\nTrailer: 1\r\n\r\n").as_deref(),
                Some(&b"abcd"[..])
            );
            for broken in [
                &b""[..],
                b"3\r\nabc\r\n",
                b"3\r\nabc\r\n0\r\n",
                b"3\r\nab",
                b"3\r\nabcd\r\n0\r\n\r\n",
                b"+3\r\nabc\r\n0\r\n\r\n",
                b"x\r\nabc\r\n0\r\n\r\n",
                b"\r\nabc\r\n0\r\n\r\n",
                b"ffffffffffffffff\r\nabc\r\n0\r\n\r\n",
                b"fffffffffffffffff\r\nabc\r\n0\r\n\r\n",
            ] {
                assert_eq!(unchunk(broken), None, "{}", String::from_utf8_lossy(broken));
            }
        }

        // Re-review R13
        #[test]
        fn a_stray_line_end_or_nul_in_a_head_is_refused() {
            for stray in ['\r', '\n', '\0'] {
                for head in [
                    format!("HTTP/1.1 200 OK\r\nx-a: one{stray}x-b: two\r\n\r\n"),
                    format!("HTTP/1.1 200 O{stray}K\r\nx-a: one\r\n\r\n"),
                    format!("HTTP/1.1 200 OK\r\nx-a: one{stray}\r\n\r\n"),
                ] {
                    assert!(parse(head.as_bytes(), "GET").is_none(), "{head:?}");
                }
            }
        }

        // L9-F23
        #[test]
        fn an_answer_shorter_than_it_says_is_refused() {
            let whole = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc";
            let (status, headers, body) = parse(whole, "GET").unwrap();
            assert_eq!((status, body.as_slice()), (200, &b"abc"[..]));
            assert_eq!(headers, [("content-length".to_owned(), "3".to_owned())]);
            assert!(parse(&whole[..whole.len() - 1], "GET").is_none());
            assert_eq!(parse(&whole[..whole.len() - 3], "HEAD").unwrap().2, b"");
            for broken in [
                &b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n"[..],
                b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\nabc",
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\nabc",
                b"HTTP/1.1 OK\r\n\r\n",
                b"hello\r\n\r\n",
                // Review M15: the first of two was believed.
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 5\r\n\r\nabcde",
                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
                b"HTTP/1.1 200 OK\r\nContent-Length : 3\r\n\r\nabc",
                b"HTTP/1.1 200 OK\r\nX: a\r\n Content-Length: 3\r\n\r\nabc",
                b"HTTP/1.1 100 Continue\r\n\r\n",
            ] {
                assert!(parse(broken, "GET").is_none(), "{}", String::from_utf8_lossy(broken));
            }
        }

        // Review M15: an interim answer was the answer.
        #[test]
        fn the_answer_is_the_one_after_the_interim_ones() {
            let answer =
                b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n\
                HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            let (status, headers, body) = parse(answer, "GET").unwrap();
            assert_eq!((status, body.as_slice(), headers.len()), (200, &b"ok"[..], 1));
            let switched = b"HTTP/1.1 101 Switching Protocols\r\n\r\nraw";
            assert_eq!(parse(switched, "GET").unwrap().0, 101);
        }
    }
}

#[cfg(feature = "fuzzing")]
pub(crate) use wire::unchunk;

/// Whether `bytes` is text a JSON string can carry as it is.
fn is_text(bytes: &[u8], content_type: Option<&str>) -> bool {
    let textual = content_type.is_none_or(|kind| {
        kind.starts_with("text/")
            || kind.contains("json")
            || kind.contains("javascript")
            || kind.contains("xml")
            || kind.contains("x-www-form-urlencoded")
    });
    textual && std::str::from_utf8(bytes).is_ok()
}

/// A function runtime's API (AWS Lambda's): the invocation loop.
pub mod lambda {
    use std::io::Write;
    use std::net::TcpStream;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use base64::Engine;
    use bytes::Bytes;
    use serde_json::{Map, Value, json};

    use super::wire::{self, Headers};
    use super::{HostLimits, answer, is_text};
    use crate::AppService;

    /// Answers events that are not HTTP requests (an event batch): the
    /// event, and the time left; the reply.
    pub type EventHook = Box<dyn Fn(Value, Duration) -> Value>;

    /// The longest event read: the 6 MiB a function may be sent, and room
    /// for its escapes and headers.
    const LONGEST_EVENT: usize = 16 * 1024 * 1024;

    /// One HTTP exchange with the runtime API at `api` (`host:port`),
    /// waiting for its answer until `deadline`; an answer that is not a
    /// success is an error.
    fn exchange(
        api: &str,
        method: &str,
        path: &str,
        body: &[u8],
        deadline: Option<Instant>,
    ) -> std::io::Result<(Headers, Vec<u8>)> {
        let mut stream = TcpStream::connect(api)?;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {api}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        let (status, headers, body) = wire::read(&mut stream, method, LONGEST_EVENT, deadline)?;
        if !(200..300).contains(&status) {
            return Err(std::io::Error::other(format!("the runtime API answered {status}")));
        }
        Ok((headers, body))
    }

    /// Sends the runtime API `body`, which it takes promptly.
    fn post(api: &str, path: &str, body: &str) -> std::io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        exchange(api, "POST", path, body.as_bytes(), Some(deadline)).map(drop)
    }

    /// The longest an invocation may run (15 minutes).
    const LONGEST_MS: u64 = 15 * 60 * 1000;

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
    }

    /// An API Gateway v2 (or function URL) event as a request.
    pub(crate) fn request(event: &Value) -> Option<http::Request<Bytes>> {
        let http = event.pointer("/requestContext/http")?;
        let method = http.get("method")?.as_str()?;
        let path = event.get("rawPath").and_then(Value::as_str).unwrap_or("/");
        let query = event.get("rawQueryString").and_then(Value::as_str).unwrap_or_default();
        let uri = if query.is_empty() { path.to_owned() } else { format!("{path}?{query}") };
        let mut builder = http::Request::builder().method(method).uri(uri);
        if let Some(headers) = event.get("headers").and_then(Value::as_object) {
            for (name, value) in headers {
                if let Some(value) = value.as_str() {
                    builder = builder.header(name.as_str(), value);
                }
            }
        }
        if let Some(cookies) = event.get("cookies").and_then(Value::as_array) {
            let joined: Vec<&str> = cookies.iter().filter_map(Value::as_str).collect();
            if !joined.is_empty() {
                builder = builder.header("cookie", joined.join("; "));
            }
        }
        let body = event.get("body").and_then(Value::as_str).unwrap_or_default();
        let body = if event.get("isBase64Encoded").and_then(Value::as_bool).unwrap_or(false) {
            base64::engine::general_purpose::STANDARD.decode(body).ok()?
        } else {
            body.as_bytes().to_vec()
        };
        let mut request = builder.body(Bytes::from(body)).ok()?;
        if let Some(ip) = http
            .get("sourceIp")
            .and_then(Value::as_str)
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
        {
            request.extensions_mut().insert(super::Peer(std::net::SocketAddr::new(ip, 0)));
        }
        Some(request)
    }

    /// A response as the function runtime returns it.
    fn reply(response: &crate::Response) -> Value {
        let mut headers = Map::new();
        let mut cookies = Vec::new();
        for (name, value) in response.headers() {
            let Ok(value) = value.to_str() else { continue };
            if name == http::header::SET_COOKIE {
                cookies.push(json!(value));
            } else if let Some(Value::String(existing)) = headers.get_mut(name.as_str()) {
                existing.push_str(", ");
                existing.push_str(value);
            } else {
                headers.insert(name.as_str().to_owned(), json!(value));
            }
        }
        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let body = response.body();
        let (body, encoded) = if is_text(body, content_type) {
            (String::from_utf8_lossy(body).into_owned(), false)
        } else {
            (base64::engine::general_purpose::STANDARD.encode(body), true)
        };
        json!({
            "statusCode": response.status().as_u16(),
            "headers": headers,
            "cookies": cookies,
            "body": body,
            "isBase64Encoded": encoded,
        })
    }

    /// `response` as the text the host is sent, which is what its limit is
    /// on: base64 and escapes make it longer than the body was.
    fn reply_text(service: &AppService, response: &crate::Response, limits: &HostLimits) -> String {
        let text = reply(response).to_string();
        if limits.response_bytes.is_none_or(|most| text.len() as u64 <= most) {
            return text;
        }
        let error = crate::ServerError::internal("the reply is larger than the host allows");
        reply(&service.refusal(&error)).to_string()
    }

    /// What this function's host allows each invocation.
    fn limits(remaining: Duration) -> HostLimits {
        let memory = std::env::var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE")
            .ok()
            .and_then(|megabytes| megabytes.parse::<u64>().ok());
        HostLimits {
            deadline: Some(remaining),
            memory: memory.map(|megabytes| megabytes * 1024 * 1024),
            // Only `/tmp`, and only for this instance.
            filesystem: true,
            response_bytes: Some(6 * 1024 * 1024),
            payload_bytes: Some(6 * 1024 * 1024),
        }
    }

    /// Handles invocations from the runtime API in `AWS_LAMBDA_RUNTIME_API`:
    /// HTTP events answered by `service`, anything else by `events`. Returns
    /// once a hundred requests in a row have failed, with a tenth of a second
    /// after each: about ten seconds after the API goes away, or longer where
    /// a refused connection takes its time.
    pub fn run(service: &AppService, events: Option<&EventHook>) {
        let api = std::env::var("AWS_LAMBDA_RUNTIME_API").unwrap_or_default();
        let mut failures = 0;
        while failures < 100 {
            if next(&api, service, events).is_ok() {
                failures = 0;
            } else {
                failures += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Takes the next invocation from the runtime API at `api` and answers
    /// it. An invocation whose deadline has already passed is refused
    /// (reported as an error), not started.
    ///
    /// # Errors
    ///
    /// The runtime API could not be reached, or did not take the reply.
    pub fn next(
        api: &str,
        service: &AppService,
        events: Option<&EventHook>,
    ) -> std::io::Result<()> {
        // No deadline: this waits, frozen by the host, for an event.
        let (headers, body) =
            exchange(api, "GET", "/2018-06-01/runtime/invocation/next", &[], None)?;
        let header = |name: &str| {
            headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
        };
        let Some(id) = header("lambda-runtime-aws-request-id") else {
            return Err(std::io::Error::other("an invocation without an id"));
        };
        // A runtime API that names no deadline gets the longest a function
        // may run, not none (`L9-F23`).
        let deadline = header("lambda-runtime-deadline-ms")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| now_ms().saturating_add(LONGEST_MS));
        // Nor does a wrong clock, here or there, give more than that
        // (`L9-F21`).
        let remaining = deadline.saturating_sub(now_ms()).min(LONGEST_MS);
        let remaining = Duration::from_millis(remaining);
        let fail = |kind: &str, message: &str| {
            let error = json!({ "errorType": kind, "errorMessage": message });
            let path = format!("/2018-06-01/runtime/invocation/{id}/error");
            post(api, &path, &error.to_string())
        };
        if remaining.is_zero() {
            return fail(
                "DeadlineExceeded",
                "the invocation's deadline had passed before it started",
            );
        }
        let Ok(event) = serde_json::from_slice::<Value>(&body) else {
            return fail("InvalidEvent", "the event is not JSON");
        };
        let reply = if let Some(request) = request(&event) {
            let limits = limits(remaining);
            let response = answer(service, request, limits.clone());
            reply_text(service, &response, &limits)
        } else if event.pointer("/requestContext/http").is_some() {
            // An HTTP event that does not decode (a body that is not the
            // base64 it says it is): the client's mistake (`L9-F23`).
            let error = crate::ServerError::bad_request("The request could not be read");
            reply(&service.refusal(&error)).to_string()
        } else if let Some(hook) = events {
            let text = hook(event, remaining).to_string();
            if limits(remaining).response_bytes.is_some_and(|most| text.len() as u64 > most) {
                return fail("ResponseTooLarge", "the reply is larger than the host allows");
            }
            text
        } else {
            return fail("UnknownEvent", "not an HTTP event, and no event handler");
        };
        let path = format!("/2018-06-01/runtime/invocation/{id}/response");
        post(api, &path, &reply)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn an_http_event_becomes_a_request_and_back() {
            let event = json!({
                "version": "2.0",
                "rawPath": "/notes",
                "rawQueryString": "sort=new",
                "headers": { "accept": "text/html" },
                "cookies": ["a=1", "b=2"],
                "requestContext": { "http": { "method": "POST", "sourceIp": "10.0.0.1" } },
                "body": "dGl0bGU9TWlsaw==",
                "isBase64Encoded": true,
            });
            let request = request(&event).unwrap();
            assert_eq!(request.method(), http::Method::POST);
            assert_eq!(request.uri(), "/notes?sort=new");
            assert_eq!(request.headers()["cookie"], "a=1; b=2");
            assert_eq!(request.body().as_ref(), b"title=Milk");

            let mut response = http::Response::new(Bytes::from_static(b"\x89PNG"));
            response.headers_mut().insert("content-type", "image/png".parse().unwrap());
            response.headers_mut().append("set-cookie", "s=1".parse().unwrap());
            let reply = reply(&response);
            assert_eq!(reply["isBase64Encoded"], true);
            assert_eq!(reply["cookies"], json!(["s=1"]));
            assert!(reply["headers"].get("set-cookie").is_none());
        }
    }
}

/// WAGI: one request per module run, in CGI's shape over WASI.
pub mod wagi {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::io::{Read, Write};
    use std::time::Duration;

    use bytes::Bytes;

    use super::{HostLimits, answer};
    use crate::AppService;

    fn var(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }

    /// The request the CGI variables and standard input describe. Every
    /// `HTTP_*` variable is a request header to CGI, so an operator must
    /// not give the module a setting of its own under such a name; the one
    /// that commonly exists, `HTTP_PROXY`, is never read as a header
    /// (`L9-F23`).
    #[must_use]
    pub fn request(body: Vec<u8>) -> Option<http::Request<Bytes>> {
        let vars =
            std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value)));
        request_from(&vars.collect(), super::path::requested(), body)
    }

    /// [`request`], from the variables `vars` and the path they give.
    fn request_from(
        vars: &BTreeMap<String, OsString>,
        path: String,
        body: Vec<u8>,
    ) -> Option<http::Request<Bytes>> {
        let var = |name: &str| vars.get(name)?.to_str().filter(|value| !value.is_empty());
        let method = var("REQUEST_METHOD")?;
        let uri = match var("QUERY_STRING") {
            Some(query) => format!("{path}?{query}"),
            None => path,
        };
        let mut builder = http::Request::builder().method(method).uri(uri);
        for (name, value) in vars {
            // A client's `Proxy:` header and the host's own proxy setting
            // share this name; it is neither's header.
            if name == "HTTP_PROXY" {
                continue;
            }
            if let Some(header) = name.strip_prefix("HTTP_") {
                // As bytes: one cookie that is no text says nothing of those
                // beside it.
                let name = header.replace('_', "-").to_ascii_lowercase();
                builder = builder.header(name, value.as_encoded_bytes());
            }
        }
        if let Some(kind) = var("CONTENT_TYPE") {
            builder = builder.header("content-type", kind);
        }
        let mut request = builder.body(Bytes::from(body)).ok()?;
        if let Some(ip) = var("REMOTE_ADDR").and_then(|ip| ip.parse::<std::net::IpAddr>().ok()) {
            request.extensions_mut().insert(super::Peer(std::net::SocketAddr::new(ip, 0)));
        }
        Some(request)
    }

    /// What the host allows this request, as the emulator (or a host that
    /// follows the same convention) states it.
    #[must_use]
    pub fn limits() -> HostLimits {
        let number = |name: &str| var(name).and_then(|value| value.parse::<u64>().ok());
        HostLimits {
            deadline: number("RUSTNATIVE_LIMIT_DEADLINE_MS").map(Duration::from_millis),
            memory: number("RUSTNATIVE_LIMIT_MEMORY_BYTES"),
            filesystem: false,
            response_bytes: number("RUSTNATIVE_LIMIT_RESPONSE_BYTES"),
            payload_bytes: number("RUSTNATIVE_LIMIT_PAYLOAD_BYTES"),
        }
    }

    /// Answers the one request of this run.
    #[must_use = "the process ends with this code"]
    pub fn run(service: &AppService) -> std::process::ExitCode {
        let mut body = Vec::new();
        // One byte past the limit is enough for `answer` to refuse it.
        let most = u64::try_from(service.body_limit()).unwrap_or(u64::MAX).saturating_add(1);
        let read = std::io::stdin().take(most).read_to_end(&mut body);
        let request = read.ok().and_then(|_| request(body));
        let understood = request.is_some();
        let response = match request {
            Some(request) => answer(service, request, limits()),
            None => {
                service.refusal(&crate::ServerError::bad_request("The request could not be read"))
            }
        };
        let mut out = std::io::stdout().lock();
        let written = (|| -> std::io::Result<()> {
            write!(out, "Status: {}\r\n", response.status())?;
            for (name, value) in response.headers() {
                if let Ok(value) = value.to_str() {
                    write!(out, "{name}: {value}\r\n")?;
                }
            }
            out.write_all(b"\r\n")?;
            out.write_all(response.body())?;
            out.flush()
        })();
        // The CGI host reads stdout; if it is gone, the exit status is the
        // only thing left to tell it with.
        if written.is_err() || !understood {
            return std::process::ExitCode::FAILURE;
        }
        std::process::ExitCode::SUCCESS
    }

    #[cfg(test)]
    mod tests {
        // L9-F23
        #[test]
        fn a_proxy_setting_is_not_a_request_header() {
            let vars = [
                ("REQUEST_METHOD", "GET"),
                ("PATH_INFO", "/notes?"),
                ("QUERY_STRING", "a=1"),
                ("HTTP_ACCEPT_LANGUAGE", "ar"),
                ("HTTP_PROXY", "http://user:secret@proxy.internal"),
                ("REMOTE_ADDR", "192.0.2.7"),
            ];
            let vars: super::BTreeMap<String, super::OsString> =
                vars.map(|(name, value)| (name.to_owned(), value.into())).into();
            let path = crate::serverless::path::sent(|name| vars.get(name).map(Into::into));
            let request = super::request_from(&vars, path, Vec::new()).unwrap();
            assert_eq!(request.uri(), "/notes%3F?a=1", "the path's `?` starts no query");
            assert_eq!(request.headers()["accept-language"], "ar");
            assert_eq!(request.headers().len(), 1, "{:?}", request.headers());
            let peer = request.extensions().get::<crate::serverless::Peer>().unwrap();
            assert_eq!(peer.0.ip().to_string(), "192.0.2.7");
        }

        // Review of csrf-test: one odd cookie took every other with it.
        #[cfg(unix)]
        #[test]
        fn a_header_that_is_no_text_is_passed_on() {
            use std::os::unix::ffi::OsStringExt;
            let vars: super::BTreeMap<String, super::OsString> = [
                ("REQUEST_METHOD".to_owned(), "GET".into()),
                ("HTTP_COOKIE".to_owned(), super::OsString::from_vec(b"a=\xff; b=2".to_vec())),
            ]
            .into();
            let request = super::request_from(&vars, "/".to_owned(), Vec::new()).unwrap();
            assert_eq!(request.headers()["cookie"].as_bytes(), b"a=\xff; b=2");
        }
    }
}

/// Outbound HTTP from either shape: over a socket natively, through the
/// edge host's `rn_http` import on `wasm32-wasip1` (an edge sandbox has no
/// sockets; the host sends for the module, to the hosts it allows). Plain
/// `http://` only natively — a data service beside the function; TLS is
/// the host's in the edge shape.
#[allow(
    unsafe_code,
    reason = "the edge host's `rn_http` imports are foreign functions; only the `wasi` build has them"
)]
pub mod outbound {
    use rustnative_core::{AppError, ServiceError};
    use serde_json::{Value, json};

    /// Why a request was not answered.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum SendError {
        /// Nothing was sent: the method could break the request head.
        Method(ServiceError),
        /// Nothing was sent: the URL could break the request head. It does not
        /// say which, as a URL may carry a token.
        Url,
        /// Nothing was sent: a header could break the request head.
        Header(ServiceError),
        /// Nothing was sent: a header of this name is written by
        /// [`send`] itself.
        Reserved(String),
        /// It could not be sent, or no whole answer came.
        NoAnswer(AppError),
    }

    impl std::fmt::Display for SendError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Method(error) | Self::Header(error) => write!(formatter, "{error}"),
                Self::Url => formatter.write_str("the URL cannot be a request target"),
                Self::Reserved(name) => write!(
                    formatter,
                    "the header {name} is written here, from the URL and the body"
                ),
                Self::NoAnswer(error) => write!(formatter, "{error}"),
            }
        }
    }

    impl std::error::Error for SendError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                Self::Method(error) | Self::Header(error) => Some(error),
                Self::NoAnswer(error) => Some(error.as_error()),
                Self::Url | Self::Reserved(_) => None,
            }
        }
    }

    /// A response: status, headers (names lowercased), and body as text. Its
    /// `Debug` prints neither a header's value nor the body.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Reply {
        /// The status.
        pub status: u16,
        /// The headers.
        pub headers: Vec<(String, String)>,
        /// The body.
        pub body: String,
    }

    impl std::fmt::Debug for Reply {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
            f.debug_struct("Reply")
                .field("status", &self.status)
                .field("headers", &names)
                .field("body", &format_args!("{} bytes", self.body.len()))
                .finish()
        }
    }

    /// Sends `method url` with `headers` and `body`.
    ///
    /// # Errors
    ///
    /// It could not be sent, or no whole answer came: natively, one within
    /// 30 seconds and 16 MiB; or the method, the URL, or
    /// a header could break the request head (a line break, a space, or a
    /// control character: `L9-F23`, `U26`), checked as `HttpRequest` checks
    /// them; or a header is one that says where the request ends or is about
    /// the connection (`content-length`, `transfer-encoding`, `host`,
    /// `connection`, and the like), which are written here.
    pub fn send(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Reply, SendError> {
        rustnative_core::Method::parse(method).map_err(SendError::Method)?;
        if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(SendError::Url);
        }
        for (name, value) in headers {
            rustnative_core::services::check_header(name, value).map_err(SendError::Header)?;
            if crate::framing::is_the_writer_s(name) {
                return Err(SendError::Reserved((*name).to_owned()));
            }
        }
        let request = json!({
            "method": method,
            "url": url,
            "headers": headers.iter().map(|(name, value)| [name, value]).collect::<Vec<_>>(),
            "body": body,
        });
        let reply = transport(&request).map_err(SendError::NoAnswer)?;
        let status =
            reply["status"].as_u64().and_then(|code| u16::try_from(code).ok()).unwrap_or(0);
        let body = reply["body"].as_str().unwrap_or_default().to_owned();
        if status == 0 {
            return Err(SendError::NoAnswer(body.into()));
        }
        let headers = reply["headers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pair| Some((pair[0].as_str()?.to_owned(), pair[1].as_str()?.to_owned())))
            .collect();
        Ok(Reply { status, headers, body })
    }

    #[cfg(target_os = "wasi")]
    #[link(wasm_import_module = "rn_http")]
    unsafe extern "C" {
        #[link_name = "send"]
        fn rn_http_send(request: *const u8, len: usize) -> i64;
        #[link_name = "read"]
        fn rn_http_read(buffer: *mut u8, capacity: usize) -> i64;
    }

    #[cfg(target_os = "wasi")]
    fn transport(request: &Value) -> Result<Value, AppError> {
        let bytes = request.to_string().into_bytes();
        // SAFETY: the host reads `len` bytes at `request`, which this slice
        // owns for the call.
        let length = unsafe { rn_http_send(bytes.as_ptr(), bytes.len()) };
        let length = usize::try_from(length).map_err(|_| "the host refused the request")?;
        let mut buffer = vec![0u8; length];
        // SAFETY: the host writes at most `capacity` bytes into `buffer`,
        // which is that long.
        let read = unsafe { rn_http_read(buffer.as_mut_ptr(), buffer.len()) };
        if read < 0 {
            return Err("the host lost the response".into());
        }
        serde_json::from_slice(&buffer)
            .map_err(|error| rustnative_core::log::json_error(&error).into())
    }

    #[cfg(not(target_os = "wasi"))]
    fn transport(request: &Value) -> Result<Value, AppError> {
        Ok(exchange(request)?)
    }

    /// Where an `http://` URL is: the authority as `Host` names it, that
    /// with its port, and the request target.
    #[cfg(not(target_os = "wasi"))]
    fn target(url: &str) -> Option<(&str, String, String)> {
        let rest = url.strip_prefix("http://")?;
        let rest = rest.split('#').next()?;
        let (authority, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        // A name and a password in a URL are not sent to be read as a host.
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let port = authority.rsplit(']').next()?.split_once(':').map(|(_, port)| port);
        let address = match port {
            None => format!("{authority}:80"),
            Some("") => format!("{authority}80"),
            Some(_) => authority.to_owned(),
        };
        let slash = if target.starts_with('/') { "" } else { "/" };
        Some((authority, address, format!("{slash}{target}")))
    }

    #[cfg(not(target_os = "wasi"))]
    fn exchange(request: &Value) -> std::io::Result<Value> {
        use std::io::{Error, ErrorKind, Write};
        use std::net::{TcpStream, ToSocketAddrs};
        use std::time::{Duration, Instant};
        let url = request["url"].as_str().unwrap_or_default();
        let (authority, address, path) = target(url)
            .ok_or_else(|| Error::other("only http://host here, with no name or password"))?;
        // ponytail: resolving the name is the system resolver's own time.
        let addresses: Vec<_> = address.to_socket_addrs()?.collect();
        let deadline = Instant::now() + Duration::from_secs(30);
        let left = || {
            let left = deadline.saturating_duration_since(Instant::now());
            // A zero timeout is an error of its own to the socket calls.
            if left.is_zero() { Err(Error::from(ErrorKind::TimedOut)) } else { Ok(left) }
        };
        let mut connected = Err(Error::other("the host has no address"));
        for address in &addresses {
            connected = TcpStream::connect_timeout(address, left()?);
            if connected.is_ok() {
                break;
            }
        }
        let mut stream = connected?;
        let method = request["method"].as_str().unwrap_or("GET");
        let body = request["body"].as_str().unwrap_or_default();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\ncontent-length: {}\r\n",
            body.len()
        );
        for pair in request["headers"].as_array().into_iter().flatten() {
            if let (Some(name), Some(value)) = (pair[0].as_str(), pair[1].as_str()) {
                head.push_str(name);
                head.push_str(": ");
                head.push_str(value);
                head.push_str("\r\n");
            }
        }
        head.push_str("\r\n");
        stream.set_write_timeout(Some(left()?))?;
        stream.write_all(head.as_bytes())?;
        stream.write_all(body.as_bytes())?;
        let (status, headers, body) =
            super::wire::read(&mut stream, method, 16 * 1024 * 1024, Some(deadline))?;
        Ok(json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(&body) }))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_refused_request_prints_no_part_of_its_url_and_no_headers_value() {
            let url = "http://127.0.0.1:9/";
            for (url, headers) in [
                ("http://127.0.0.1:9/?token=zq-1 x", [("x-a", "1")]),
                (url, [("authorization", "Bearer zq-2\n")]),
                (url, [("host", "zq-3")]),
            ] {
                let refused = super::send("GET", url, &headers, "zq-4").unwrap_err();
                let printed = format!("{refused} {refused:?}");
                assert!(!printed.contains("zq-"), "{printed}");
            }
        }

        #[test]
        fn a_reply_prints_no_cookie_and_no_body() {
            let reply = super::Reply {
                status: 200,
                headers: vec![("set-cookie".into(), "sid=zq-1".into())],
                body: r#"{"access_token":"zq-2"}"#.into(),
            };
            let printed = format!("{reply:?}");
            assert!(!printed.contains("zq-") && printed.contains("set-cookie"), "{printed}");
        }

        // L9-F23: an answer cut short was returned as the whole of it.
        #[test]
        fn a_truncated_answer_is_an_error() {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                for answer in [
                    "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok",
                    "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nok",
                ] {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut byte = [0];
                        stream.read_exact(&mut byte).unwrap();
                        request.push(byte[0]);
                    }
                    stream.write_all(answer.as_bytes()).unwrap();
                }
            });
            assert_eq!(super::send("GET", &url, &[], "").unwrap().body, "ok");
            assert!(
                super::send("GET", &url, &[], "")
                    .is_err_and(|e| e.to_string().contains("cut short"))
            );
            server.join().unwrap();
        }

        // Review L11: a URL without a port named no address, and one with
        // only a query named it as its host.
        #[test]
        fn a_url_names_its_host_port_and_target() {
            for (url, host, address, path) in [
                ("http://data", "data", "data:80", "/"),
                ("http://data:/x", "data:", "data:80", "/x"),
                ("http://data:81/x?y=1#z", "data:81", "data:81", "/x?y=1"),
                ("http://data?x=1", "data", "data:80", "/?x=1"),
                ("http://[::1]/", "[::1]", "[::1]:80", "/"),
                ("http://[::1]:81/", "[::1]:81", "[::1]:81", "/"),
            ] {
                let expected = Some((host, address.to_owned(), path.to_owned()));
                assert_eq!(super::target(url), expected, "{url}");
            }
            for url in ["https://data/", "http://", "http:///x", "http://ada:pw@data/"] {
                assert_eq!(super::target(url), None, "{url}");
            }
        }

        // Review M16: a second length was written beside the framework's.
        #[test]
        fn a_header_that_frames_the_request_is_refused() {
            for name in ["Content-Length", "transfer-encoding", "Host", "Connection", "TE"] {
                let refused = super::send("POST", "http://127.0.0.1:9/", &[(name, "0")], "x");
                assert!(
                    refused.is_err_and(|error| error.to_string().contains("is written here")),
                    "{name}"
                );
            }
        }

        #[test]
        fn a_request_head_cannot_be_split() {
            // L9-F23: refused before anything is sent (no listener here).
            let url = "http://127.0.0.1:9/";
            assert!(
                super::send("GET", url, &[("x-a", "1\r\nX-Injected: yes")], "")
                    .is_err_and(|e| e.to_string().contains("control"))
            );
            assert!(
                super::send("GET / HTTP/1.1\r\nX:", url, &[], "")
                    .is_err_and(|e| e.to_string().contains("method"))
            );
            assert!(
                super::send("GET", "http://127.0.0.1:9/ HTTP/1.1\r\nX: y", &[], "")
                    .is_err_and(|e| e.to_string().contains("target"))
            );
        }
    }
}

/// The edge host's key-value store (`rn_kv`), as a `wasm32-wasip1` module
/// reaches it: the storage an edge actor keeps its state in. A host answers
/// `-1` where there is nothing and any other negative number when it failed,
/// and here that is an error: nothing there may be written over, and what
/// could not be read may not. In a native build there is no host, so every
/// call fails.
///
/// Migration, 2026-12: each call returns a `Result`; [`get`](kv::get) and
/// [`list`](kv::list) answered a failure as if nothing were there.
#[allow(unsafe_code, reason = "the edge host's `rn_kv` imports are foreign functions")]
pub mod kv {
    #[cfg(target_os = "wasi")]
    mod host {
        #[link(wasm_import_module = "rn_kv")]
        unsafe extern "C" {
            #[link_name = "get"]
            fn rn_kv_get(key: *const u8, key_len: usize, buffer: *mut u8, capacity: usize) -> i64;
            #[link_name = "set"]
            fn rn_kv_set(key: *const u8, key_len: usize, value: *const u8, value_len: usize)
            -> i32;
            #[link_name = "delete"]
            fn rn_kv_delete(key: *const u8, key_len: usize) -> i32;
            #[link_name = "list"]
            fn rn_kv_list(
                prefix: *const u8,
                prefix_len: usize,
                buffer: *mut u8,
                capacity: usize,
            ) -> i64;
        }

        pub(super) fn get(key: &str, buffer: &mut [u8]) -> i64 {
            // SAFETY: the host reads `key` and writes at most `capacity`
            // bytes into `buffer`, both owned for the call.
            unsafe { rn_kv_get(key.as_ptr(), key.len(), buffer.as_mut_ptr(), buffer.len()) }
        }

        pub(super) fn set(key: &str, value: &[u8]) -> i32 {
            // SAFETY: the host reads both slices, owned for the call.
            unsafe { rn_kv_set(key.as_ptr(), key.len(), value.as_ptr(), value.len()) }
        }

        pub(super) fn delete(key: &str) -> i32 {
            // SAFETY: the host reads `key`, owned for the call.
            unsafe { rn_kv_delete(key.as_ptr(), key.len()) }
        }

        pub(super) fn list(prefix: &str, buffer: &mut [u8]) -> i64 {
            // SAFETY: as for `get`.
            unsafe { rn_kv_list(prefix.as_ptr(), prefix.len(), buffer.as_mut_ptr(), buffer.len()) }
        }
    }

    /// No host: it answers what a host that failed does.
    #[cfg(not(target_os = "wasi"))]
    mod host {
        pub(super) const fn get(_: &str, _: &mut [u8]) -> i64 {
            -2
        }

        pub(super) const fn set(_: &str, _: &[u8]) -> i32 {
            -2
        }

        pub(super) const fn delete(_: &str) -> i32 {
            -2
        }

        pub(super) const fn list(_: &str, _: &mut [u8]) -> i64 {
            -2
        }
    }

    /// The host did not do what it was asked.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct KvError(&'static str);

    impl std::fmt::Display for KvError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "the host's key-value store did not {}", self.0)
        }
    }

    impl std::error::Error for KvError {}

    /// What the host has to say, which `fill` writes into the buffer it is
    /// given and answers the whole length of: asked again with room for it
    /// when there was too little. `None` where the host has nothing.
    fn whole(
        room: usize,
        mut fill: impl FnMut(&mut [u8]) -> i64,
    ) -> Result<Option<Vec<u8>>, KvError> {
        let mut buffer = vec![0u8; room];
        loop {
            let length = match fill(&mut buffer) {
                -1 => return Ok(None),
                length => usize::try_from(length).map_err(|_| KvError("answer a read"))?,
            };
            if length <= buffer.len() {
                buffer.truncate(length);
                return Ok(Some(buffer));
            }
            buffer.resize(length, 0);
        }
    }

    const fn done(answer: i32, what: &'static str) -> Result<(), KvError> {
        if answer == 0 { Ok(()) } else { Err(KvError(what)) }
    }

    /// The value at `key`, or `None` if there is none.
    ///
    /// # Errors
    ///
    /// The host could not read it: there may be one.
    pub fn get(key: &str) -> Result<Option<Vec<u8>>, KvError> {
        whole(256, |buffer| host::get(key, buffer))
    }

    /// Stores `value` at `key`.
    ///
    /// # Errors
    ///
    /// The host refused, or failed.
    pub fn set(key: &str, value: &[u8]) -> Result<(), KvError> {
        done(host::set(key, value), "take a write")
    }

    /// Removes `key`.
    ///
    /// # Errors
    ///
    /// The host refused, or failed: it may still be there.
    pub fn delete(key: &str) -> Result<(), KvError> {
        done(host::delete(key), "remove a key")
    }

    /// The keys that start with `prefix`, in order.
    ///
    /// # Errors
    ///
    /// The host could not list them, or not as a list.
    pub fn list(prefix: &str) -> Result<Vec<String>, KvError> {
        let failed = KvError("list its keys");
        let listed = whole(1024, |buffer| host::list(prefix, buffer)).map_err(|_| failed)?;
        serde_json::from_slice(&listed.ok_or(failed)?).map_err(|_| failed)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // L9-F30: every negative answer was "nothing there", so an actor
        // whose state could not be read began empty and wrote over it.
        #[test]
        fn a_host_that_failed_is_not_a_host_with_nothing() {
            assert_eq!(whole(4, |_| -1), Ok(None));
            for failed in [-2, -3, i64::MIN] {
                assert!(whole(4, |_| failed).is_err(), "{failed}");
            }
            // It fails between saying how much there is and handing it over.
            let mut answers = [9, -2].into_iter();
            assert!(whole(4, |_| answers.next().unwrap()).is_err());
            // Nothing written is a value, and one longer than the room is whole.
            assert_eq!(whole(4, |_| 0), Ok(Some(Vec::new())));
            let long = whole(4, |buffer| {
                if let Some(room) = buffer.get_mut(..9) {
                    room.copy_from_slice(b"the state");
                }
                9
            });
            assert_eq!(long, Ok(Some(b"the state".to_vec())));
        }

        // The other calls: what a host that answers -2 did not do is said.
        #[test]
        fn every_call_to_a_host_that_fails_is_an_error() {
            assert!(get("k").is_err());
            assert!(set("k", b"v").is_err());
            assert!(delete("k").is_err());
            assert!(list("k").is_err());
        }
    }
}
