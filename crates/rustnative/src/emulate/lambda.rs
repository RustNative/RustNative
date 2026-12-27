//! `rustnative serve lambda <binary>`: a function runtime's API (AWS
//! Lambda's) in front of a function binary, and an HTTP front that turns
//! each request into an API Gateway v2 event.
//!
//! - The binary runs with `AWS_LAMBDA_RUNTIME_API` pointing at the
//!   emulator, `AWS_LAMBDA_FUNCTION_MEMORY_SIZE`, and
//!   `AWS_LAMBDA_FUNCTION_TIMEOUT`. It takes one invocation at a time, as
//!   an instance does.
//! - An invocation carries its deadline (`lambda-runtime-deadline-ms`). One
//!   not answered by then is `504`, and the instance is replaced (a cold
//!   start), as a host does with a function that timed out. It is not
//!   delivered again.
//! - The runtime API is on a loopback port and asks for no token, as the
//!   host's does not (a runtime client has nowhere to put one). It refuses
//!   what a browser sends on a page's behalf.
//! - `POST /2015-03-31/functions/function/invocations` invokes the function
//!   with a raw event (an event batch) and returns its raw reply, as the
//!   runtime interface emulator does.
//! - The memory size is reported to the function, not enforced: the host
//!   enforces it; the emulator is for behavior, not isolation.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use super::{HttpRequest, io, read_request, read_request_or, write_error, write_response};
use crate::error::Result;
use crate::net;

/// The largest event, and the largest reply (the host's limit for a
/// synchronous invocation).
const PAYLOAD_LIMIT: u64 = 6 * 1024 * 1024;

/// How the emulated function is configured.
#[derive(Debug, Clone)]
pub struct LambdaOptions {
    /// The memory size reported to the function, in megabytes.
    pub memory_mb: u64,
    /// How long an invocation may take.
    pub timeout: Duration,
    /// Stop after this many front requests (for tests).
    pub requests: Option<usize>,
    /// Configuration for the function, beside this process's environment,
    /// which it inherits.
    pub env: Vec<(String, String)>,
}

impl Default for LambdaOptions {
    fn default() -> Self {
        Self { memory_mb: 128, timeout: Duration::from_secs(10), requests: None, env: Vec::new() }
    }
}

/// The function's reply: its body, or the error it reported.
type Reply = std::result::Result<Vec<u8>, Vec<u8>>;

struct Invocation {
    id: String,
    event: Vec<u8>,
    deadline_ms: u64,
    reply: Sender<Reply>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Invocation>,
    running: HashMap<String, Sender<Reply>>,
    next_id: u64,
}

/// The runtime API's shared state.
#[derive(Default)]
struct Runtime {
    queue: Mutex<Queue>,
    ready: Condvar,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// How an invocation ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Replied(Reply),
    /// The function's process ended first.
    Exited,
    TimedOut,
}

/// Whether the other end of `stream` is still there. A function that was
/// killed as it waited must not be given the next one's invocation.
fn is_connected(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let seen = stream.peek(&mut [0]);
    let waiting = match seen {
        Ok(bytes) => bytes > 0,
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    };
    stream.set_nonblocking(false).is_ok() && waiting
}

/// Whether `request` can be the function's: a page can make a browser post
/// here with an `Origin`, or under another host's name; a runtime sends
/// neither.
fn is_from_the_function(request: &HttpRequest) -> bool {
    request.header("origin").is_none() && request.header("host").is_some_and(net::is_loopback_host)
}

impl Runtime {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hands `event` to the function and waits for its reply. However that
    /// ends, nothing of the invocation is left to be delivered later.
    fn invoke(
        &self,
        event: Vec<u8>,
        timeout: Duration,
        mut is_running: impl FnMut() -> bool,
    ) -> Ended {
        let (reply, receiver) = mpsc::channel();
        let mut queue = self.queue();
        queue.next_id += 1;
        let id = format!("rn-{:08}", queue.next_id);
        let deadline_ms = now_ms() + u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX / 2);
        queue.waiting.push_back(Invocation { id: id.clone(), event, deadline_ms, reply });
        drop(queue);
        self.ready.notify_all();
        // A little longer than the function is told it has.
        let until = Instant::now() + timeout + Duration::from_millis(250);
        let ended = loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) => break Ended::Replied(reply),
                Err(RecvTimeoutError::Disconnected) => break Ended::Exited,
                Err(RecvTimeoutError::Timeout) if Instant::now() >= until => break Ended::TimedOut,
                // A reply can arrive as the process ends: the last look is
                // at the channel.
                Err(RecvTimeoutError::Timeout) if !is_running() => {
                    break receiver.try_recv().map_or(Ended::Exited, Ended::Replied);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        let mut queue = self.queue();
        queue.waiting.retain(|invocation| invocation.id != id);
        queue.running.remove(&id);
        ended
    }

    /// The next invocation, for the function waiting on `stream`; `None`
    /// once it is gone.
    fn next(&self, stream: &TcpStream) -> Option<Invocation> {
        let mut queue = self.queue();
        loop {
            if !is_connected(stream) {
                return None;
            }
            if let Some(invocation) = queue.waiting.pop_front() {
                queue.running.insert(invocation.id.clone(), invocation.reply.clone());
                return Some(invocation);
            }
            queue = self
                .ready
                .wait_timeout(queue, Duration::from_secs(1))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whom `request` ends an invocation for, which is then no longer
    /// running, and whether with a response (rather than an error).
    fn replied_to(&self, request: &HttpRequest) -> Option<(Sender<Reply>, bool)> {
        if request.method != "POST" {
            return None;
        }
        let rest = request.path().strip_prefix("/2018-06-01/runtime/invocation/")?;
        let (id, outcome) = rest.split_once('/')?;
        Some((self.queue().running.remove(id)?, outcome == "response"))
    }

    /// A reply that was refused before it was read ends its invocation, as
    /// at the host: nothing else will answer it.
    fn refuse(&self, request: &HttpRequest) {
        if !is_from_the_function(request) {
            return;
        }
        if let Some((sender, _)) = self.replied_to(request) {
            let error = json!({
                "errorType": "Function.ResponseSizeTooLarge",
                "errorMessage": format!(
                    "the reply is over the {PAYLOAD_LIMIT} bytes the host allows, or was cut short"
                ),
            });
            rustnative_core::log::error(&format!("lambda: {error}"));
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = sender.send(Err(error.to_string().into_bytes()));
        }
    }

    /// Answers one exchange from the function.
    fn answer(&self, mut stream: TcpStream) {
        let refused = |request: &HttpRequest| self.refuse(request);
        let Some(request) = read_request_or(&mut stream, PAYLOAD_LIMIT, refused) else { return };
        if !is_from_the_function(&request) {
            return write_error(&mut stream, 403, "the runtime API is for the function only");
        }
        let path = request.path().to_owned();
        if request.method == "GET" && path == "/2018-06-01/runtime/invocation/next" {
            let Some(invocation) = self.next(&stream) else { return };
            write_response(
                &mut stream,
                200,
                &[
                    ("content-type".into(), "application/json".into()),
                    ("lambda-runtime-aws-request-id".into(), invocation.id),
                    ("lambda-runtime-deadline-ms".into(), invocation.deadline_ms.to_string()),
                    (
                        "lambda-runtime-invoked-function-arn".into(),
                        "arn:aws:lambda:local:000000000000:function:rustnative".into(),
                    ),
                ],
                &invocation.event,
            );
            return;
        }
        if let Some((sender, is_response)) = self.replied_to(&request) {
            let reply = if is_response { Ok(request.body) } else { Err(request.body) };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = sender.send(reply);
            write_response(&mut stream, 202, &[], b"");
            return;
        }
        if path == "/2018-06-01/runtime/init/error" {
            eprintln!(
                "lambda: the function failed to start: {}",
                String::from_utf8_lossy(&request.body)
            );
            // What waits for it is told, rather than left to time out.
            for invocation in self.queue().waiting.drain(..) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = invocation.reply.send(Err(request.body.clone()));
            }
            write_response(&mut stream, 202, &[], b"");
            return;
        }
        write_error(&mut stream, 404, "not a runtime API path");
    }
}

/// An HTTP request as an API Gateway v2 event.
#[must_use]
pub fn http_event(request: &HttpRequest, peer: Option<SocketAddr>) -> Value {
    let mut headers = Map::new();
    let mut cookies = Vec::new();
    for (name, value) in &request.headers {
        if name == "cookie" {
            // Any other space is part of a cookie's name.
            let bare = |cookie: &str| json!(cookie.trim_matches([' ', '\t']));
            cookies.extend(value.split(';').map(bare));
        } else if let Some(Value::String(existing)) = headers.get_mut(name) {
            existing.push(',');
            existing.push_str(value);
        } else {
            headers.insert(name.clone(), json!(value));
        }
    }
    let (body, encoded) = match std::str::from_utf8(&request.body) {
        Ok(text) => (text.to_owned(), false),
        Err(_) => (base64(&request.body), true),
    };
    let domain = request.header("host").unwrap_or("localhost");
    let now = now_ms();
    let mut event = json!({
        "version": "2.0",
        "routeKey": "$default",
        "rawPath": request.path(),
        "rawQueryString": request.query(),
        "headers": headers,
        "requestContext": {
            "accountId": "000000000000",
            "apiId": "local",
            "domainName": domain,
            "domainPrefix": domain.split('.').next().unwrap_or_default(),
            "routeKey": "$default",
            "http": {
                "method": request.method,
                "path": request.path(),
                "protocol": "HTTP/1.1",
                "sourceIp": peer.map_or_else(|| "127.0.0.1".to_owned(), |peer| peer.ip().to_string()),
                "userAgent": request.header("user-agent").unwrap_or_default(),
            },
            "requestId": "local",
            "stage": "$default",
            "time": log_time(now / 1000),
            "timeEpoch": now,
        },
        "isBase64Encoded": encoded,
    });
    // The host leaves out what a request does not have.
    if !cookies.is_empty() {
        event["cookies"] = json!(cookies);
    }
    if !request.query().is_empty() {
        event["queryStringParameters"] = json!(query_parameters(request.query()));
    }
    if !request.body.is_empty() {
        event["body"] = json!(body);
    }
    event
}

/// `seconds` since the epoch as an access log writes it, in UTC:
/// `12/Mar/2020:19:03:58 +0000`.
fn log_time(seconds: u64) -> String {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (year, month, day) = crate::package::linux::civil_date(seconds);
    let month = usize::try_from(month - 1).ok().and_then(|at| MONTHS.get(at)).unwrap_or(&"Jan");
    let (hours, minutes) = (seconds / 3600 % 24, seconds / 60 % 60);
    format!("{day:02}/{month}/{year:04}:{hours:02}:{minutes:02}:{:02} +0000", seconds % 60)
}

/// A query's parameters, decoded; the values of a repeated one are joined
/// with commas.
fn query_parameters(query: &str) -> BTreeMap<String, String> {
    let decoded = |text: &str| {
        let text = text.replace('+', " ");
        rustnative_server::serverless::path::decoded(&text).unwrap_or(text)
    };
    let mut parameters = BTreeMap::<String, String>::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        parameters
            .entry(decoded(name))
            .and_modify(|values| {
                values.push(',');
                values.push_str(&decoded(value));
            })
            .or_insert_with(|| decoded(value));
    }
    parameters
}

/// Standard base64 with padding.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(TABLE[(group >> (18 - 6 * index)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let bytes = text.trim_end_matches('=').as_bytes();
    if text.len() % 4 != 0 || text.len() - bytes.len() > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut group = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            group |= u32::from(value(*byte)?) << (18 - 6 * index);
        }
        let group = group.to_be_bytes();
        out.extend_from_slice(&group[1..chunk.len()]);
    }
    Some(out)
}

/// A response: status, headers, body.
type Response = (u16, Vec<(String, String)>, Vec<u8>);

/// A function's reply to an HTTP event as a response. JSON without a
/// `statusCode` is the body of a `200`, as the host has it.
///
/// # Errors
///
/// It is not a reply: not JSON, or a status or a body that cannot be read.
/// What the host makes of those is not documented; an empty `200` would hide
/// the mistake.
pub(crate) fn http_response(reply: &[u8]) -> std::result::Result<Response, String> {
    let json: Value = serde_json::from_slice(reply).map_err(|error| {
        let why = rustnative_core::log::json_error(&error);
        format!("the function's reply is not JSON: {why}")
    })?;
    let Some(status) = json.get("statusCode") else {
        let body = match json {
            Value::String(text) => text.into_bytes(),
            _ => reply.to_vec(),
        };
        return Ok((200, vec![("content-type".into(), "application/json".into())], body));
    };
    let status = status
        .as_u64()
        .or_else(|| status.as_str()?.parse().ok())
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (100..600).contains(code))
        .ok_or_else(|| format!("the function's reply has the status {status}"))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in json.get("headers").and_then(Value::as_object).into_iter().flatten() {
        let value = match value {
            Value::String(text) => text.clone(),
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            _ => return Err(format!("the function's header {name:?} is not text")),
        };
        headers.push((name.clone(), value));
    }
    if let Some(cookies) = json.get("cookies").and_then(Value::as_array) {
        headers.extend(
            cookies
                .iter()
                .filter_map(Value::as_str)
                .map(|cookie| ("set-cookie".to_owned(), cookie.to_owned())),
        );
    }
    let text = match json.get("body") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err("the function's body is not text".into()),
    };
    let body = if json.get("isBase64Encoded").and_then(Value::as_bool).unwrap_or(false) {
        unbase64(text).ok_or("the function's body is not the base64 it says it is")?
    } else {
        text.as_bytes().to_vec()
    };
    Ok((status, headers, body))
}

/// The function's process: started on first use, replaced after a timeout.
struct Instance {
    binary: PathBuf,
    api: SocketAddr,
    options: LambdaOptions,
    child: Option<Child>,
}

impl Instance {
    fn is_running(&mut self) -> bool {
        self.child.as_mut().is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }

    fn ensure(&mut self) -> std::result::Result<(), String> {
        if self.is_running() {
            return Ok(());
        }
        let child = Command::new(&self.binary)
            .env("AWS_LAMBDA_RUNTIME_API", self.api.to_string())
            .env("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", self.options.memory_mb.to_string())
            .env("AWS_LAMBDA_FUNCTION_TIMEOUT", self.options.timeout.as_secs().max(1).to_string())
            .env("AWS_LAMBDA_FUNCTION_NAME", "rustnative")
            .envs(self.options.env.iter().map(|(name, value)| (name, value)))
            .spawn()
            .map_err(|error| format!("could not start {}: {error}", self.binary.display()))?;
        self.child = Some(child);
        Ok(())
    }

    fn replace(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
            let _ = child.kill();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "only reaps the child; its exit status is not needed here"
            )]
            let _ = child.wait();
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.replace();
    }
}

/// `rustnative serve lambda`: serves `binary` as a function behind `address`.
///
/// # Errors
///
/// An address could not be bound.
pub fn serve(binary: &Path, address: SocketAddr, options: LambdaOptions) -> Result<()> {
    let front = TcpListener::bind(address).map_err(io(format!("listen on {address}")))?;
    println!("serve lambda: http://{}", front.local_addr().unwrap_or(address));
    serve_on(&front, binary, options)
}

/// [`serve`] on an existing listener.
///
/// # Errors
///
/// The runtime API's address could not be bound.
pub fn serve_on(front: &TcpListener, binary: &Path, options: LambdaOptions) -> Result<()> {
    let api_listener = TcpListener::bind("127.0.0.1:0").map_err(io("bind the runtime API"))?;
    let api = api_listener.local_addr().map_err(io("read the runtime API's address"))?;
    let runtime = std::sync::Arc::new(Runtime::default());
    let serving = std::sync::Arc::clone(&runtime);
    std::thread::spawn(move || {
        net::serve(&api_listener, None, |stream| serving.answer(stream));
    });
    let requests = options.requests;
    let instance = Mutex::new(Instance { binary: binary.to_owned(), api, options, child: None });
    net::serve(front, requests, |stream| front_request(stream, &runtime, &instance));
    Ok(())
}

fn front_request(mut stream: TcpStream, runtime: &Runtime, instance: &Mutex<Instance>) {
    let peer = stream.peer_addr().ok();
    let Some(request) = read_request(&mut stream, PAYLOAD_LIMIT) else { return };
    let raw =
        request.method == "POST" && request.path() == "/2015-03-31/functions/function/invocations";
    let event = if raw {
        request.body.clone()
    } else {
        http_event(&request, peer).to_string().into_bytes()
    };
    // One invocation at a time, as an instance takes them: the next waits
    // here, and its time starts when its turn does.
    let ended = {
        let mut instance = instance.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = instance.ensure() {
            rustnative_core::log::error(&format!("lambda: {error}"));
            return write_error(&mut stream, 502, &error);
        }
        let timeout = instance.options.timeout;
        let ended = runtime.invoke(event, timeout, || instance.is_running());
        if ended == Ended::TimedOut {
            // The instance is replaced, as the host does.
            instance.replace();
        }
        ended
    };
    let json = [("content-type".to_owned(), "application/json".to_owned())];
    match ended {
        Ended::Replied(Ok(body)) if raw => write_response(&mut stream, 200, &json, &body),
        Ended::Replied(Ok(body)) => match http_response(&body) {
            Ok((status, headers, body)) => write_response(&mut stream, status, &headers, &body),
            Err(error) => {
                rustnative_core::log::error(&format!("lambda: {error}"));
                write_error(&mut stream, 502, &error);
            }
        },
        Ended::Replied(Err(error)) => write_response(&mut stream, 502, &json, &error),
        Ended::Exited => write_error(&mut stream, 502, "the function exited without a reply"),
        Ended::TimedOut => {
            write_error(&mut stream, 504, "the function did not answer before its timeout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for text in [&b""[..], b"M", b"Ma", b"Man", b"\x00\xff\x10binary"] {
            assert_eq!(unbase64(&base64(text)).unwrap(), text);
        }
        assert_eq!(base64(b"Ma"), "TWE=");
        for broken in ["TWE", "T", "T===", "TW=E", "TW E", "TWE=\n", "=", "===="] {
            assert_eq!(unbase64(broken), None, "{broken:?}");
        }
    }

    // The sources of the replies here are in
    // `tests/fixtures/serverless/README.md`.
    #[test]
    fn a_reply_becomes_a_response() {
        for (encoded, body) in [(false, "Hello from Lambda!"), (true, "SGVsbG8gZnJvbSBMYW1iZGEh")] {
            let reply = json!({
                "cookies": ["cookie1", "cookie2"],
                "isBase64Encoded": encoded,
                "statusCode": 303,
                "headers": { "headername": "headervalue" },
                "body": body,
            });
            let (status, headers, body) = http_response(reply.to_string().as_bytes()).unwrap();
            assert_eq!((status, body.as_slice()), (303, &b"Hello from Lambda!"[..]));
            let expected = [
                ("headername", "headervalue"),
                ("set-cookie", "cookie1"),
                ("set-cookie", "cookie2"),
            ];
            assert_eq!(headers, expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
        }
    }

    // Task 9.3: a reply without a status is read as the provider documents.
    #[test]
    fn a_reply_without_a_status_is_read_as_documented() {
        let documented: Vec<Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/serverless/api-gateway-v2-inferred.json"
        ))
        .unwrap();
        assert_eq!(documented.len(), 2);
        for example in documented {
            let output = example["output"].as_str().unwrap();
            let (status, headers, body) = http_response(output.as_bytes()).unwrap();
            let interpretation = &example["interpretation"];
            assert_eq!(json!(status), interpretation["statusCode"], "{output}");
            assert_eq!(json!(String::from_utf8(body).unwrap()), interpretation["body"], "{output}");
            let headers: serde_json::Map<_, _> =
                headers.into_iter().map(|(name, value)| (name, json!(value))).collect();
            assert_eq!(Value::Object(headers), interpretation["headers"], "{output}");
        }
    }

    // L10-F17: a mistake in a reply is an error here, not an empty page. No
    // source says what the host makes of these.
    #[test]
    fn a_reply_the_host_would_refuse_is_refused() {
        for reply in [
            &b""[..],
            b"<p>hi</p>",
            br#"{"statusCode":200,"body":"a","isBase64Encoded":true}"#,
            br#"{"statusCode":"ok"}"#,
            br#"{"statusCode":70000}"#,
            br#"{"statusCode":200,"body":{"a":1}}"#,
        ] {
            assert!(http_response(reply).is_err(), "{}", reply.escape_ascii());
        }
    }

    /// `documented` has nothing that `ours` lacks, but for `absent`.
    fn covers(ours: &Value, documented: &Value, absent: &[&str], at: &str) {
        for (key, value) in documented.as_object().into_iter().flatten() {
            if absent.contains(&key.as_str()) {
                continue;
            }
            let here = format!("{at}.{key}");
            let found = ours.get(key).unwrap_or_else(|| panic!("the event has no {here}"));
            assert_eq!(
                std::mem::discriminant(found),
                std::mem::discriminant(value),
                "{here} is {found}"
            );
            if key != "headers" && key != "queryStringParameters" {
                covers(found, value, absent, &here);
            }
        }
    }

    // Task 9.3: the event has the shape the provider documents.
    #[test]
    fn an_http_event_has_the_documented_shape() {
        let documented: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/serverless/api-gateway-v2-event.json"
        ))
        .unwrap();
        let request = HttpRequest {
            method: "POST".into(),
            target: "/notes/7?tag=red&tag=blue&page=2".into(),
            headers: vec![
                ("cookie".into(), "session=a; theme=dark".into()),
                ("x-once".into(), "one".into()),
                ("x-twice".into(), "one".into()),
                ("x-twice".into(), "two".into()),
                ("user-agent".into(), "test".into()),
            ],
            body: b"text=milk".to_vec(),
            peer: None,
        };
        let event = http_event(&request, Some("192.0.2.1:1".parse().unwrap()));
        // Of a route, a stage, or an authorizer the emulator does not have.
        let absent = ["authentication", "authorizer", "pathParameters", "stageVariables"];
        covers(&event, &documented, &absent, "event");
        for key in ["rawPath", "rawQueryString", "cookies", "queryStringParameters", "body"] {
            assert_eq!(event[key], documented[key], "{key}");
        }
        assert_eq!(event["requestContext"]["http"], documented["requestContext"]["http"]);
        assert_eq!(event["headers"]["x-twice"], documented["headers"]["x-twice"]);
        let context = &documented["requestContext"];
        let seconds = context["timeEpoch"].as_u64().unwrap() / 1000;
        assert_eq!(context["time"], json!(log_time(seconds)));
        let bare = http_event(&HttpRequest { target: "/".into(), ..HttpRequest::default() }, None);
        for key in ["cookies", "queryStringParameters", "body"] {
            assert!(bare.get(key).is_none(), "{key} is left out");
        }
        // Review of csrf-test: without its space it would be the site's own.
        let odd = vec![("cookie".into(), "a=b;\t\u{a0}__Host-csrf=c".into())];
        let odd = HttpRequest { target: "/".into(), headers: odd, ..HttpRequest::default() };
        assert_eq!(http_event(&odd, None)["cookies"], json!(["a=b", "\u{a0}__Host-csrf=c"]));
    }

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (client, listener.accept().unwrap().0)
    }

    // L10-F17: a function killed while it waited is not given the next
    // one's invocation, and one that timed out is not delivered again.
    #[test]
    fn an_invocation_goes_to_a_living_function_once() {
        let runtime = Runtime::default();
        let short = Duration::from_millis(1);
        assert_eq!(runtime.invoke(b"late".to_vec(), short, || true), Ended::TimedOut);
        assert_eq!(
            runtime.invoke(b"gone".to_vec(), Duration::from_secs(9), || false),
            Ended::Exited
        );
        assert!(runtime.queue().waiting.is_empty(), "neither is left to be delivered");

        let (killed, its_wait) = pair();
        let (living, wait) = pair();
        drop(killed);
        // The end arrives a moment after the close: this waits for it.
        assert_eq!(its_wait.peek(&mut [0]).unwrap_or(0), 0);
        let (ended, passed_over) = std::thread::scope(|scope| {
            let dead = scope.spawn(|| runtime.next(&its_wait).is_none());
            scope.spawn(|| {
                let Some(invocation) = runtime.next(&wait) else { return };
                let reply = runtime.queue().running.remove(&invocation.id).unwrap();
                reply.send(Ok(invocation.event)).unwrap();
            });
            let ended = runtime.invoke(b"now".to_vec(), Duration::from_secs(30), || true);
            // The scope waits for its threads: this ends one that still
            // waits, so that a failure is told and does not hang.
            drop(living);
            (ended, dead.join().unwrap())
        });
        assert_eq!(ended, Ended::Replied(Ok(b"now".to_vec())));
        assert!(passed_over, "the dead one was given an invocation");
    }

    // L10-F17: the host fails an invocation whose reply is too large; the
    // caller does not wait for a timeout.
    #[test]
    fn a_reply_over_the_limit_fails_its_invocation_at_once() {
        let runtime = Runtime::default();
        let reply_to = |id: &str, origin: &str| {
            let (mut client, server) = pair();
            let request = format!(
                "POST /2018-06-01/runtime/invocation/{id}/response HTTP/1.1\r\n\
                 Host: 127.0.0.1:9\r\n{origin}Content-Length: {}\r\n\r\n",
                PAYLOAD_LIMIT + 1
            );
            std::io::Write::write_all(&mut client, request.as_bytes()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            runtime.answer(server);
            let mut answer = String::new();
            std::io::Read::read_to_string(&mut client, &mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        };
        let (function, wait) = pair();
        let ended = std::thread::scope(|scope| {
            scope.spawn(|| {
                let Some(invocation) = runtime.next(&wait) else { return };
                // A browser's page cannot end it that way.
                reply_to(&invocation.id, "Origin: http://evil.example\r\n");
                assert!(runtime.queue().running.contains_key(&invocation.id));
                reply_to(&invocation.id, "");
            });
            let ended = runtime.invoke(b"{}".to_vec(), Duration::from_secs(30), || true);
            // Ends a wait that was given nothing, which the scope would
            // wait for.
            drop(function);
            ended
        });
        let Ended::Replied(Err(error)) = ended else { panic!("{ended:?}") };
        assert!(String::from_utf8_lossy(&error).contains("ResponseSizeTooLarge"));
    }

    #[test]
    fn the_runtime_api_refuses_a_browser() {
        let runtime = Runtime::default();
        for head in ["Host: evil.example", "Host: 127.0.0.1:9\r\nOrigin: http://evil.example"] {
            let (mut client, server) = pair();
            let request =
                format!("GET /2018-06-01/runtime/invocation/next HTTP/1.1\r\n{head}\r\n\r\n");
            std::io::Write::write_all(&mut client, request.as_bytes()).unwrap();
            runtime.answer(server);
            let mut answer = String::new();
            std::io::Read::read_to_string(&mut client, &mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        }
    }
}
