//! `rustnative serve wagi <module.wasm>`: an edge host for a
//! `wasm32-wasip1` module, one instance per request, in the WAGI shape —
//! the request in CGI variables and standard input, the response on
//! standard output.
//!
//! What an edge host limits, the emulator limits, so a route over its
//! budget fails here before it fails there:
//!
//! - **CPU**, in fuel (one unit per instruction, roughly): a default budget
//!   and a budget per route prefix. A request out of fuel is `503` with
//!   `x-rn-limit: fuel`. Every response reports what it used in
//!   `x-rn-fuel`, and its linear memory's size in `x-rn-memory`.
//! - **Memory**: a ceiling on the module's linear memory. A request that
//!   grows past it is `503` with `x-rn-limit: memory`.
//! - **Response size**: a body over the cap is `502` with
//!   `x-rn-limit: response`.
//! - **Time**: the deadline is stated to the module
//!   (`RUSTNATIVE_LIMIT_DEADLINE_MS`) and bounds its sleeps.
//!
//! The host provides WASI preview 1 as an edge sandbox does — standard
//! streams, clocks, randomness, environment, sleeping; no file system, no
//! sockets (every other call answers `ENOSYS`) — plus a key-value store,
//! `rn_kv`, the storage an edge actor keeps its state in (see
//! `rustnative_durable::edge`), and outbound HTTP, `rn_http`, to the hosts
//! allowed (`--allow-http`), as an edge host lets a module reach a data
//! service. With an actor prefix, requests for the same
//! actor (the path segment after the prefix) run one at a time, as an edge
//! host routes an actor id to its one instance.
//!
//! A call that takes a length from the module takes no more memory for it
//! than the module has: it works on the module's own memory, or answers
//! `EFAULT`.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustnative_core::pace::{MIN_SEND_RATE, PacedStream};
use rustnative_server::serverless::path::{self, ActorPath};
use wasmi::core::{LimiterError, ResourceLimiter, TrapCode};
use wasmi::{Caller, Config, Engine, Extern, ExternType, Linker, Memory, Module, Store};

use super::{
    BadBody, Framing, HttpRequest, framing, io, parse_head, read_body, read_request, write_response,
};
use crate::error::{Error, Result};
use crate::net;

/// The largest request body, in bytes: a limit of its own, whatever
/// `--response-kb` allows a response.
const REQUEST_BYTES: u64 = 6 * 1024 * 1024;

/// What the host allows each request.
///
/// Its `Debug` names what is in `env` and prints none of the values.
#[derive(Clone)]
pub struct WagiOptions {
    /// The CPU budget, in fuel, for a route with no budget of its own.
    pub fuel: u64,
    /// Budgets by path prefix; the longest matching prefix wins.
    pub route_fuel: Vec<(String, u64)>,
    /// The ceiling on the module's memory, in bytes.
    pub memory_bytes: u64,
    /// The largest response body, in bytes.
    pub response_bytes: u64,
    /// How long a request may take.
    pub deadline: Duration,
    /// Requests whose path starts with this prefix are for the actor named
    /// by the next segment, and run one at a time per actor.
    pub actor_prefix: Option<String>,
    /// Configuration and secrets, as the host's environment gives them.
    pub env: Vec<(String, String)>,
    /// The `host:port`s the module may send HTTP requests to.
    pub allow_http: Vec<String>,
    /// Stop after this many requests (for tests).
    pub requests: Option<usize>,
}

impl std::fmt::Debug for WagiOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WagiOptions")
            .field("fuel", &self.fuel)
            .field("route_fuel", &self.route_fuel)
            .field("memory_bytes", &self.memory_bytes)
            .field("response_bytes", &self.response_bytes)
            .field("deadline", &self.deadline)
            .field("actor_prefix", &self.actor_prefix)
            .field("env", &super::names(&self.env))
            .field("allow_http", &self.allow_http)
            .field("requests", &self.requests)
            .finish()
    }
}

impl Default for WagiOptions {
    fn default() -> Self {
        Self {
            fuel: 2_000_000_000,
            route_fuel: Vec::new(),
            memory_bytes: 128 * 1024 * 1024,
            response_bytes: 6 * 1024 * 1024,
            deadline: Duration::from_secs(30),
            actor_prefix: None,
            env: Vec::new(),
            allow_http: Vec::new(),
            requests: None,
        }
    }
}

impl WagiOptions {
    /// The fuel `path` may use.
    #[must_use]
    pub fn fuel_for(&self, path: &str) -> u64 {
        self.route_fuel
            .iter()
            .filter(|(prefix, _)| path.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or(self.fuel, |(_, fuel)| *fuel)
    }
}

/// The key-value store the host keeps across requests.
pub type Kv = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

/// Denies memory growth past the ceiling, and remembers it did.
struct Ceiling {
    bytes: usize,
    denied: bool,
}

impl ResourceLimiter for Ceiling {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > self.bytes {
            self.denied = true;
            return Ok(false);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        Ok(desired <= 1_000_000)
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        4
    }

    fn memories(&self) -> usize {
        1
    }
}

/// One request's instance state.
struct State {
    stdin: Vec<u8>,
    stdin_at: usize,
    stdout: Vec<u8>,
    stdout_over: bool,
    response_bytes: usize,
    env: Vec<String>,
    args: Vec<String>,
    kv: Kv,
    allow_http: Arc<Vec<String>>,
    /// The last outbound response, until the module reads it.
    fetched: Vec<u8>,
    ceiling: Ceiling,
    started: Instant,
    deadline: Duration,
}

/// The largest outbound response passed to the module.
const OUTBOUND_LIMIT: u64 = 64 * 1024 * 1024;

/// Sends one plain-HTTP request for the module: `{"method", "url",
/// "headers": [[name, value]], "body"}` in, `{"status", "headers", "body"}`
/// out (bodies as text; status 0, with why as the body, when it could not
/// be sent or its response did not all arrive).
fn fetch(request: &[u8], allowed: &[String], timeout: Duration) -> serde_json::Value {
    exchange(request, allowed, timeout).unwrap_or_else(
        |message| serde_json::json!({ "status": 0, "headers": [], "body": message }),
    )
}

/// Whether `text` can be a method or a header's name (RFC 9110's `token`).
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// The bytes of the request the module describes, and the `host:port` it is
/// for. The host writes the headers that say where a message ends; nothing
/// the module names can start another line, or another request.
fn outbound(request: &[u8], allowed: &[String]) -> std::result::Result<(String, Vec<u8>), String> {
    let request: serde_json::Value =
        serde_json::from_slice(request).map_err(|_| "not a request")?;
    let url = request["url"].as_str().unwrap_or_default();
    let rest =
        url.strip_prefix("http://").ok_or_else(|| format!("only http:// is emulated: {url}"))?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !allowed.iter().any(|host| host == authority) {
        return Err(format!("{authority} is not an allowed host"));
    }
    let method = request["method"].as_str().unwrap_or("GET");
    let line_safe = |text: &str| !text.contains(|char: char| char.is_control() || char == ' ');
    if !is_token(method) || !line_safe(path) {
        return Err(format!("{method:?} {url:?} is not a request"));
    }
    let body = request["body"].as_str().unwrap_or_default();
    let mut head = format!(
        "{method} /{path} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for pair in request["headers"].as_array().into_iter().flatten() {
        let (Some(name), Some(value)) = (pair[0].as_str(), pair[1].as_str()) else {
            return Err("a header is not a name and a value".into());
        };
        if !is_token(name) || value.contains(['\r', '\n', '\0']) {
            return Err(format!("the header {name:?} is not one line"));
        }
        let ours = ["host", "connection", "content-length", "transfer-encoding"];
        if !ours.iter().any(|own| name.eq_ignore_ascii_case(own)) {
            for part in [name, ": ", value, "\r\n"] {
                head.push_str(part);
            }
        }
    }
    head.push_str("\r\n");
    head.push_str(body);
    Ok((authority.to_owned(), head.into_bytes()))
}

fn exchange(
    request: &[u8],
    allowed: &[String],
    timeout: Duration,
) -> std::result::Result<serde_json::Value, String> {
    let until = Instant::now() + timeout;
    let left = || until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let (authority, bytes) = outbound(request, allowed)?;
    let unreachable = |error: std::io::Error| format!("could not connect to {authority}: {error}");
    let address = authority
        .to_socket_addrs()
        .map_err(unreachable)?
        .next()
        .ok_or_else(|| format!("{authority} has no address"))?;
    let stream = TcpStream::connect_timeout(&address, left()).map_err(unreachable)?;
    let stream = PacedStream::with_pace(stream, left(), MIN_SEND_RATE).map_err(unreachable)?;
    (&stream).write_all(&bytes).map_err(|error| format!("could not send: {error}"))?;
    let head = net::read_until(&stream, b"\r\n\r\n", net::HEAD_LIMIT, left())
        .ok_or("no response in time")?;
    let (first, headers) = parse_head(&head).ok_or("no response")?;
    let status: u16 = first
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or("not an HTTP response")?;
    // A head alone answers these, whatever length it states.
    let bodiless = bytes.starts_with(b"HEAD ") || matches!(status, 204 | 304);
    let body = if bodiless {
        Vec::new()
    } else {
        let framing = if status < 200 { None } else { framing(&headers) };
        let framing: Framing = framing.ok_or("the response's length is not clear")?;
        let mut reader = std::io::BufReader::new(net::Timed::new(&stream, left()));
        read_body(&mut reader, framing, OUTBOUND_LIMIT, true).map_err(|why| match why {
            BadBody::TooLarge => "the response is too large",
            BadBody::Broken => "the response was cut short",
        })?
    };
    Ok(serde_json::json!({
        "status": status,
        "headers": headers,
        "body": String::from_utf8_lossy(&body),
    }))
}

// WASI preview 1 errno values.
const SUCCESS: i32 = 0;
const EBADF: i32 = 8;
const EFAULT: i32 = 21;
const EINVAL: i32 = 28;
const ENOSYS: i32 = 52;
const ESPIPE: i32 = 70;

type Call<'a> = Caller<'a, State>;

fn memory(caller: &Call<'_>) -> Option<Memory> {
    caller.get_export("memory").and_then(Extern::into_memory)
}

/// Where the module's `len` bytes at `at` are in its memory. Pointers and
/// lengths are unsigned: `i32` is only how WebAssembly passes them.
fn range(at: i32, len: i32) -> std::ops::Range<usize> {
    let unsigned = |value: i32| u32::from_ne_bytes(value.to_ne_bytes()) as usize;
    unsigned(at)..unsigned(at).saturating_add(unsigned(len))
}

/// The module's own bytes: `None` when it does not have them all, however
/// many it says, before room is made for any.
fn read_bytes(caller: &Call<'_>, at: i32, len: i32) -> Option<Vec<u8>> {
    memory(caller)?.data(caller).get(range(at, len)).map(<[u8]>::to_vec)
}

fn write_bytes(caller: &mut Call<'_>, at: i32, bytes: &[u8]) -> bool {
    let Some(memory) = memory(caller) else { return false };
    memory.write(caller, range(at, 0).start, bytes).is_ok()
}

/// The most `iovec`s or subscriptions one call may pass (`IOV_MAX`): the
/// host's time is not metered in fuel.
const MOST: i32 = 1024;

/// The `(buffer, length)` pairs of an `iovec` array.
fn iovecs(caller: &Call<'_>, at: i32, count: i32) -> Option<Vec<(i32, i32)>> {
    if !(0..=MOST).contains(&count) {
        return None;
    }
    (0..count)
        .map(|index| {
            let entry = at.wrapping_add(index * 8);
            let bytes = read_bytes(caller, entry, 8)?;
            let (buffer, len) = bytes.split_at(4);
            Some((
                i32::from_le_bytes(buffer.try_into().ok()?),
                i32::from_le_bytes(len.try_into().ok()?),
            ))
        })
        .collect()
}

/// Writes strings as WASI passes them: pointers at `pointers`, the
/// NUL-terminated bytes at `buffer`.
fn write_strings(caller: &mut Call<'_>, strings: &[String], pointers: i32, buffer: i32) -> i32 {
    let mut at = buffer;
    for (index, string) in strings.iter().enumerate() {
        let Ok(index) = i32::try_from(index) else { return EFAULT };
        let mut bytes = string.as_bytes().to_vec();
        bytes.push(0);
        let pointer = pointers.wrapping_add(index.wrapping_mul(4));
        if !write_bytes(caller, pointer, &at.to_le_bytes()) || !write_bytes(caller, at, &bytes) {
            return EFAULT;
        }
        at = at.wrapping_add(i32::try_from(bytes.len()).unwrap_or(i32::MAX));
    }
    SUCCESS
}

fn write_sizes(caller: &mut Call<'_>, strings: &[String], count: i32, size: i32) -> i32 {
    let total: usize = strings.iter().map(|string| string.len() + 1).sum();
    let count_bytes = u32::try_from(strings.len()).unwrap_or(u32::MAX).to_le_bytes();
    let size_bytes = u32::try_from(total).unwrap_or(u32::MAX).to_le_bytes();
    if write_bytes(caller, count, &count_bytes) && write_bytes(caller, size, &size_bytes) {
        SUCCESS
    } else {
        EFAULT
    }
}

fn now_ns(id: i32, started: Instant) -> u64 {
    if id == 0 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
    } else {
        u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// `poll_oneoff`: clock subscriptions sleep (bounded by the deadline);
/// standard streams are always ready.
fn poll_oneoff(
    caller: &mut Call<'_>,
    subscriptions: i32,
    events: i32,
    count: i32,
    written: i32,
) -> i32 {
    if !(1..=MOST).contains(&count) {
        return EINVAL;
    }
    let started = caller.data().started;
    let mut sleep: Option<Duration> = None;
    let mut ready = Vec::new();
    let mut clocks = Vec::new();
    for index in 0..count {
        let Some(subscription) = read_bytes(caller, subscriptions.wrapping_add(index * 48), 48)
        else {
            return EFAULT;
        };
        let userdata = &subscription[0..8];
        match subscription[8] {
            0 => {
                let id = i32::from_le_bytes(subscription[16..20].try_into().unwrap_or_default());
                let timeout =
                    u64::from_le_bytes(subscription[24..32].try_into().unwrap_or_default());
                let absolute = subscription[40] & 1 == 1;
                let wait =
                    if absolute { timeout.saturating_sub(now_ns(id, started)) } else { timeout };
                let wait = Duration::from_nanos(wait);
                sleep = Some(sleep.map_or(wait, |sleep| sleep.min(wait)));
                clocks.push(userdata.to_vec());
            }
            kind => ready.push((userdata.to_vec(), kind)),
        }
    }
    let mut out = Vec::new();
    if ready.is_empty() {
        let remaining = caller.data().deadline.saturating_sub(started.elapsed());
        std::thread::sleep(sleep.unwrap_or_default().min(remaining));
        for userdata in clocks {
            let mut event = [0u8; 32];
            event[0..8].copy_from_slice(&userdata);
            event[10] = 0;
            out.extend_from_slice(&event);
        }
    } else {
        for (userdata, kind) in ready {
            let mut event = [0u8; 32];
            event[0..8].copy_from_slice(&userdata);
            event[10] = kind;
            event[16..24].copy_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&event);
        }
    }
    let events_count = u32::try_from(out.len() / 32).unwrap_or(0);
    if write_bytes(caller, events, &out)
        && write_bytes(caller, written, &events_count.to_le_bytes())
    {
        SUCCESS
    } else {
        EFAULT
    }
}

#[allow(clippy::too_many_lines, reason = "one registration per host function")]
fn linker(engine: &Engine, module: &Module) -> Result<Linker<State>> {
    const WASI: &str = "wasi_snapshot_preview1";
    let mut linker = Linker::<State>::new(engine);
    let defined = |result: std::result::Result<&mut Linker<State>, wasmi::errors::LinkerError>| {
        result.map(|_| ()).map_err(|error| Error::Io {
            what: "define the host's functions".into(),
            cause: std::io::Error::other(error.to_string()),
        })
    };
    defined(linker.func_wrap(
        WASI,
        "args_sizes_get",
        |mut caller: Call<'_>, count: i32, size: i32| {
            let args = caller.data().args.clone();
            write_sizes(&mut caller, &args, count, size)
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "args_get",
        |mut caller: Call<'_>, pointers: i32, buffer: i32| {
            let args = caller.data().args.clone();
            write_strings(&mut caller, &args, pointers, buffer)
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "environ_sizes_get",
        |mut caller: Call<'_>, count: i32, size: i32| {
            let env = caller.data().env.clone();
            write_sizes(&mut caller, &env, count, size)
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "environ_get",
        |mut caller: Call<'_>, pointers: i32, buffer: i32| {
            let env = caller.data().env.clone();
            write_strings(&mut caller, &env, pointers, buffer)
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "clock_time_get",
        |mut caller: Call<'_>, id: i32, _precision: i64, at: i32| {
            let now = now_ns(id, caller.data().started);
            if write_bytes(&mut caller, at, &now.to_le_bytes()) { SUCCESS } else { EFAULT }
        },
    ))?;
    defined(linker.func_wrap(WASI, "clock_res_get", |mut caller: Call<'_>, _id: i32, at: i32| {
        if write_bytes(&mut caller, at, &1_000u64.to_le_bytes()) { SUCCESS } else { EFAULT }
    }))?;
    defined(linker.func_wrap(WASI, "random_get", |mut caller: Call<'_>, at: i32, len: i32| {
        // Written where it is wanted: the module's own memory.
        let Some(memory) = memory(&caller) else { return EFAULT };
        let Some(bytes) = memory.data_mut(&mut caller).get_mut(range(at, len)) else {
            return EFAULT;
        };
        if getrandom::getrandom(bytes).is_ok() { SUCCESS } else { EINVAL }
    }))?;
    defined(linker.func_wrap(
        WASI,
        "fd_write",
        |mut caller: Call<'_>, fd: i32, iovs: i32, count: i32, written: i32| {
            let Some(iovs) = iovecs(&caller, iovs, count) else { return EFAULT };
            let mut total = 0u32;
            for (buffer, len) in iovs {
                let Some(bytes) = read_bytes(&caller, buffer, len) else { return EFAULT };
                total = total.saturating_add(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
                match fd {
                    1 => {
                        let state = caller.data_mut();
                        if state.stdout.len() + bytes.len() > state.response_bytes {
                            state.stdout_over = true;
                        } else {
                            state.stdout.extend_from_slice(&bytes);
                        }
                    }
                    2 if std::io::stderr().write_all(&bytes).is_ok() => {}
                    _ => return EBADF,
                }
            }
            if write_bytes(&mut caller, written, &total.to_le_bytes()) { SUCCESS } else { EFAULT }
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "fd_read",
        |mut caller: Call<'_>, fd: i32, iovs: i32, count: i32, read: i32| {
            if fd != 0 {
                return EBADF;
            }
            let Some(iovs) = iovecs(&caller, iovs, count) else { return EFAULT };
            let mut total = 0u32;
            for (buffer, len) in iovs {
                let state = caller.data();
                let end = state.stdin_at.saturating_add(range(0, len).end).min(state.stdin.len());
                let bytes = state.stdin[state.stdin_at..end].to_vec();
                caller.data_mut().stdin_at = end;
                if !write_bytes(&mut caller, buffer, &bytes) {
                    return EFAULT;
                }
                total = total.saturating_add(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
                if bytes.is_empty() {
                    break;
                }
            }
            if write_bytes(&mut caller, read, &total.to_le_bytes()) { SUCCESS } else { EFAULT }
        },
    ))?;
    defined(linker.func_wrap(WASI, "fd_fdstat_get", |mut caller: Call<'_>, fd: i32, at: i32| {
        if !(0..=2).contains(&fd) {
            return EBADF;
        }
        let mut stat = [0u8; 24];
        // A character device, with every right.
        stat[0] = 2;
        stat[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        stat[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        if write_bytes(&mut caller, at, &stat) { SUCCESS } else { EFAULT }
    }))?;
    defined(linker.func_wrap(WASI, "fd_fdstat_set_flags", |_: Call<'_>, fd: i32, _flags: i32| {
        if (0..=2).contains(&fd) { SUCCESS } else { EBADF }
    }))?;
    defined(linker.func_wrap(WASI, "fd_prestat_get", |_: Call<'_>, _fd: i32, _at: i32| EBADF))?;
    defined(linker.func_wrap(
        WASI,
        "fd_prestat_dir_name",
        |_: Call<'_>, _: i32, _: i32, _: i32| EBADF,
    ))?;
    defined(linker.func_wrap(WASI, "fd_close", |_: Call<'_>, fd: i32| {
        if (0..=2).contains(&fd) { SUCCESS } else { EBADF }
    }))?;
    defined(
        linker.func_wrap(WASI, "fd_seek", |_: Call<'_>, _: i32, _: i64, _: i32, _: i32| ESPIPE),
    )?;
    defined(linker.func_wrap(WASI, "sched_yield", |_: Call<'_>| SUCCESS))?;
    defined(linker.func_wrap(
        WASI,
        "poll_oneoff",
        |mut caller: Call<'_>, subscriptions: i32, events: i32, count: i32, written: i32| {
            poll_oneoff(&mut caller, subscriptions, events, count, written)
        },
    ))?;
    defined(linker.func_wrap(
        WASI,
        "proc_exit",
        |_: Call<'_>, status: i32| -> std::result::Result<(), wasmi::Error> {
            Err(wasmi::Error::i32_exit(status))
        },
    ))?;

    // The key-value store (`rn_kv`).
    defined(linker.func_wrap(
        "rn_kv",
        "get",
        |mut caller: Call<'_>, key: i32, key_len: i32, buffer: i32, capacity: i32| -> i64 {
            let Some(key) = read_bytes(&caller, key, key_len) else { return -2 };
            let key = String::from_utf8_lossy(&key).into_owned();
            let value =
                caller.data().kv.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
            let Some(value) = value else { return -1 };
            let fits = usize::try_from(capacity).unwrap_or(0) >= value.len();
            if fits && !write_bytes(&mut caller, buffer, &value) {
                return -2;
            }
            i64::try_from(value.len()).unwrap_or(i64::MAX)
        },
    ))?;
    defined(linker.func_wrap(
        "rn_kv",
        "set",
        |caller: Call<'_>, key: i32, key_len: i32, value: i32, value_len: i32| -> i32 {
            let (Some(key), Some(value)) =
                (read_bytes(&caller, key, key_len), read_bytes(&caller, value, value_len))
            else {
                return EFAULT;
            };
            let key = String::from_utf8_lossy(&key).into_owned();
            caller.data().kv.lock().unwrap_or_else(PoisonError::into_inner).insert(key, value);
            SUCCESS
        },
    ))?;
    defined(linker.func_wrap(
        "rn_kv",
        "delete",
        |caller: Call<'_>, key: i32, key_len: i32| -> i32 {
            let Some(key) = read_bytes(&caller, key, key_len) else { return EFAULT };
            let key = String::from_utf8_lossy(&key).into_owned();
            caller.data().kv.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
            SUCCESS
        },
    ))?;
    defined(linker.func_wrap(
        "rn_kv",
        "list",
        |mut caller: Call<'_>, prefix: i32, prefix_len: i32, buffer: i32, capacity: i32| -> i64 {
            let Some(prefix) = read_bytes(&caller, prefix, prefix_len) else { return -2 };
            let prefix = String::from_utf8_lossy(&prefix).into_owned();
            let keys: Vec<String> = caller
                .data()
                .kv
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, _)| key.clone())
                .collect();
            let listed = serde_json::to_vec(&keys).unwrap_or_default();
            let fits = usize::try_from(capacity).unwrap_or(0) >= listed.len();
            if fits && !write_bytes(&mut caller, buffer, &listed) {
                return -2;
            }
            i64::try_from(listed.len()).unwrap_or(i64::MAX)
        },
    ))?;

    // Outbound HTTP (`rn_http`): `send` performs a request and returns the
    // response's length; `read` copies it out.
    defined(linker.func_wrap(
        "rn_http",
        "send",
        |mut caller: Call<'_>, request: i32, len: i32| -> i64 {
            let Some(request) = read_bytes(&caller, request, len) else { return -2 };
            let state = caller.data();
            let remaining = state.deadline.saturating_sub(state.started.elapsed());
            let response = fetch(&request, &state.allow_http, remaining);
            let bytes = serde_json::to_vec(&response).unwrap_or_default();
            let length = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
            caller.data_mut().fetched = bytes;
            length
        },
    ))?;
    defined(linker.func_wrap(
        "rn_http",
        "read",
        |mut caller: Call<'_>, buffer: i32, capacity: i32| -> i64 {
            let fetched = std::mem::take(&mut caller.data_mut().fetched);
            if usize::try_from(capacity).unwrap_or(0) < fetched.len()
                || !write_bytes(&mut caller, buffer, &fetched)
            {
                return -2;
            }
            i64::try_from(fetched.len()).unwrap_or(i64::MAX)
        },
    ))?;

    // Everything else a sandbox does not offer: `ENOSYS`.
    for import in module.imports() {
        if import.module() != WASI {
            continue;
        }
        if let ExternType::Func(ty) = import.ty() {
            let returns_errno = ty.results().len() == 1;
            // Refused (as a duplicate) for the calls defined above.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an import the linker already defines keeps its definition"
            )]
            let _ = linker.func_new(WASI, import.name(), ty.clone(), move |_, _, results| {
                if returns_errno {
                    results[0] = wasmi::Val::I32(ENOSYS);
                }
                Ok(())
            });
        }
    }
    Ok(linker)
}

/// A request's outcome. Its `Debug` prints neither a header's value (a
/// `Set-Cookie`) nor the body.
#[derive(Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The status.
    pub status: u16,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outcome")
            .field("status", &self.status)
            .field("headers", &super::names(&self.headers))
            .field("body", &format_args!("{} bytes", self.body.len()))
            .finish()
    }
}

/// A header's name as its CGI variable; `None` for one that is not passed
/// on. `-` and `_` are both `_` there, so `X-A_B` could pose as the
/// `X-A-B` a gateway sets: a name with anything but letters, digits, and
/// `-` is left out, as nginx and Apache do. `Proxy` would be `HTTP_PROXY`,
/// which programs read as a setting of their own.
fn cgi_name(header: &str) -> Option<String> {
    let plain = !header.is_empty()
        && header.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let ours = ["content-type", "content-length", "proxy"].contains(&header);
    (plain && !ours).then(|| format!("HTTP_{}", header.to_ascii_uppercase().replace('-', "_")))
}

/// The CGI environment for `request` (RFC 3875 section 4.1, and WAGI's own
/// `X_` variables).
fn cgi_env(
    request: &HttpRequest,
    options: &WagiOptions,
    address: Option<SocketAddr>,
) -> Vec<String> {
    let path = request.path();
    let host = request.header("host").unwrap_or("localhost");
    let peer = request.peer.map(|peer| peer.ip().to_string()).unwrap_or_default();
    // The host the client named, without its port; `[::1]` has colons too.
    let server = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => host,
    };
    // The module gets the path read, as the host gives it, and as it was
    // sent in `X_RAW_PATH_INFO`.
    let decoded =
        path::decoded(path).filter(|path| !path.contains('\0')).unwrap_or_else(|| path.to_owned());
    let content_type = request.header("content-type").unwrap_or_default();
    let mut env: BTreeMap<String, String> = [
        ("REQUEST_METHOD", request.method.clone()),
        ("PATH_INFO", decoded.clone()),
        ("PATH_TRANSLATED", decoded),
        ("SCRIPT_NAME", String::new()),
        ("QUERY_STRING", request.query().to_owned()),
        ("CONTENT_LENGTH", request.body.len().to_string()),
        ("CONTENT_TYPE", content_type.to_owned()),
        ("SERVER_PROTOCOL", "HTTP/1.1".to_owned()),
        ("SERVER_SOFTWARE", "rustnative".to_owned()),
        ("GATEWAY_INTERFACE", "CGI/1.1".to_owned()),
        ("SERVER_NAME", server.to_owned()),
        ("SERVER_PORT", address.map_or(0, |address| address.port()).to_string()),
        ("AUTH_TYPE", String::new()),
        ("REMOTE_ADDR", peer.clone()),
        ("REMOTE_HOST", peer),
        ("REMOTE_USER", String::new()),
        ("X_FULL_URL", format!("http://{host}{}", request.target)),
        ("X_MATCHED_ROUTE", "/...".to_owned()),
        ("X_RAW_PATH_INFO", path.to_owned()),
        ("RUSTNATIVE_LIMIT_DEADLINE_MS", options.deadline.as_millis().to_string()),
        ("RUSTNATIVE_LIMIT_MEMORY_BYTES", options.memory_bytes.to_string()),
        ("RUSTNATIVE_LIMIT_PAYLOAD_BYTES", REQUEST_BYTES.to_string()),
        ("RUSTNATIVE_LIMIT_RESPONSE_BYTES", options.response_bytes.to_string()),
        ("RUSTNATIVE_LIMIT_FUEL", options.fuel_for(path).to_string()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    for (name, value) in &request.headers {
        let Some(variable) = cgi_name(name) else { continue };
        // One variable for a header sent more than once (section 4.1.18).
        let joined = if name == "cookie" { "; " } else { ", " };
        env.entry(variable)
            .and_modify(|values| {
                values.push_str(joined);
                values.push_str(value);
            })
            .or_insert_with(|| value.clone());
    }
    env.extend(options.env.iter().cloned());
    // A NUL ends a variable: what follows would be read as another.
    env.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .filter(|variable| !variable.contains('\0'))
        .collect()
}

/// The response a CGI program wrote.
fn parse_cgi(output: &[u8]) -> Outcome {
    let refused =
        |why: &str| Outcome { status: 502, headers: Vec::new(), body: why.as_bytes().to_vec() };
    let split = output
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| output.windows(2).position(|window| window == b"\n\n").map(|at| (at, 2)));
    let Some((at, gap)) = split else {
        return refused("the module wrote no CGI headers");
    };
    let head = String::from_utf8_lossy(&output[..at]);
    let mut status = None;
    let mut headers = Vec::new();
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim().to_owned());
        if name == "status" {
            // Taken for none, it would be a `200`, and hide the mistake.
            let code = value.split_whitespace().next().filter(|code| code.len() == 3);
            let code = code.and_then(|code| code.parse().ok());
            let Some(code) = code.filter(|code| (100..600).contains(code)) else {
                return refused("the module's Status header is no status");
            };
            status = Some(code);
        } else {
            headers.push((name, value));
        }
    }
    let located = headers.iter().any(|(name, _)| name == "location");
    let status = status.unwrap_or(if located { 302 } else { 200 });
    Outcome { status, headers, body: output[at + gap..].to_vec() }
}

fn limit(status: u16, which: &str, message: &str, fuel: u64) -> Outcome {
    Outcome {
        status,
        headers: vec![
            ("content-type".into(), "text/plain; charset=utf-8".into()),
            ("x-rn-limit".into(), which.into()),
            ("x-rn-fuel".into(), fuel.to_string()),
        ],
        body: message.as_bytes().to_vec(),
    }
}

/// A module, compiled once, answering requests.
pub struct Host {
    engine: Engine,
    module: Module,
    linker: Linker<State>,
    options: WagiOptions,
    kv: Kv,
    actors: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Host {
    /// Compiles the module at `path`.
    ///
    /// # Errors
    ///
    /// It could not be read, or is not a module the host can run.
    pub fn new(path: &Path, options: WagiOptions) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(io(format!("read {}", path.display())))?;
        let mut config = Config::default();
        config.consume_fuel(true);
        // Functions compile when first called, as a host that compiles
        // ahead of time pays nothing for the ones a request never reaches.
        config.compilation_mode(wasmi::CompilationMode::Lazy);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, &bytes).map_err(|error| Error::Io {
            what: format!("compile {}", path.display()),
            cause: std::io::Error::other(error.to_string()),
        })?;
        let linker = linker(&engine, &module)?;
        Ok(Self { engine, module, linker, options, kv: Kv::default(), actors: Mutex::default() })
    }

    /// The actor a request is for, when it is for one: as the module reads
    /// it (`rustnative_durable::edge`), so two spellings of one id wait for
    /// each other.
    fn actor(&self, path: &str) -> Option<String> {
        match path::actor(path, self.options.actor_prefix.as_deref()?) {
            ActorPath::Actor { id, .. } => Some(id),
            // The module refuses it, and starts no actor.
            ActorPath::Refused | ActorPath::Elsewhere => None,
        }
    }

    /// Runs `work` when it is the turn of the actor `path` is for. An actor
    /// is remembered while a request for it runs or waits, and no longer:
    /// their names are the client's to choose.
    fn in_turn<T>(&self, path: &str, work: impl FnOnce() -> T) -> T {
        let Some(actor) = self.actor(path) else { return work() };
        let actors = || self.actors.lock().unwrap_or_else(PoisonError::into_inner);
        let lock = Arc::clone(actors().entry(actor.clone()).or_default());
        let done = {
            let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
            work()
        };
        let mut actors = actors();
        // Given up while the map is held: of two requests that end together,
        // the second finds the map's alone. Nobody can start to wait
        // meanwhile.
        drop(lock);
        if actors.get(&actor).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            actors.remove(&actor);
        }
        done
    }

    /// Answers `request` with a fresh instance of the module.
    #[must_use]
    pub fn answer(&self, request: &HttpRequest, address: Option<SocketAddr>) -> Outcome {
        self.in_turn(request.path(), || self.run(request, address))
    }

    fn run(&self, request: &HttpRequest, address: Option<SocketAddr>) -> Outcome {
        let fuel = self.options.fuel_for(request.path());
        let state = State {
            stdin: request.body.clone(),
            stdin_at: 0,
            stdout: Vec::new(),
            stdout_over: false,
            response_bytes: usize::try_from(self.options.response_bytes).unwrap_or(usize::MAX),
            env: cgi_env(request, &self.options, address),
            args: vec!["module.wasm".into()],
            kv: Arc::clone(&self.kv),
            allow_http: Arc::new(self.options.allow_http.clone()),
            fetched: Vec::new(),
            ceiling: Ceiling {
                bytes: usize::try_from(self.options.memory_bytes).unwrap_or(usize::MAX),
                denied: false,
            },
            started: Instant::now(),
            deadline: self.options.deadline,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.ceiling);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fuel metering is enabled on this engine, so setting fuel cannot fail"
        )]
        let _ = store.set_fuel(fuel);
        let mut memory_bytes = 0;
        let run = self
            .linker
            .instantiate(&mut store, &self.module)
            .and_then(|pre| pre.start(&mut store))
            .and_then(|instance| {
                let result =
                    instance.get_typed_func::<(), ()>(&store, "_start")?.call(&mut store, ());
                if let Some(memory) = instance.get_memory(&store, "memory") {
                    memory_bytes = memory.data_size(&store);
                }
                result
            });
        let used = fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let state = store.data();
        if state.ceiling.denied {
            return limit(503, "memory", "the request grew past the host's memory ceiling", used);
        }
        match run {
            Ok(()) => {}
            Err(error) if error.i32_exit_status() == Some(0) => {}
            Err(error) if error.as_trap_code() == Some(TrapCode::OutOfFuel) => {
                return limit(503, "fuel", "the request ran past its route's CPU budget", used);
            }
            Err(error) => {
                // Not the query: it may hold what a person typed, or a token.
                rustnative_core::log::error(&format!(
                    "wagi: {} {}: {error}",
                    request.method,
                    request.path()
                ));
                return limit(500, "trap", "the module failed", used);
            }
        }
        if state.stdout_over {
            return limit(502, "response", "the response is larger than the host allows", used);
        }
        let mut outcome = parse_cgi(&state.stdout);
        outcome.headers.push(("x-rn-fuel".into(), used.to_string()));
        outcome.headers.push(("x-rn-memory".into(), memory_bytes.to_string()));
        outcome
    }
}

/// `rustnative serve wagi`: serves `module` at `address`.
///
/// # Errors
///
/// The module could not be compiled, or the address bound.
pub fn serve(module: &Path, address: SocketAddr, options: WagiOptions) -> Result<()> {
    let listener = TcpListener::bind(address).map_err(io(format!("listen on {address}")))?;
    println!("serve wagi: http://{}", listener.local_addr().unwrap_or(address));
    serve_on(&listener, module, options)
}

/// [`serve`] on an existing listener.
///
/// # Errors
///
/// The module could not be compiled.
pub fn serve_on(listener: &TcpListener, module: &Path, options: WagiOptions) -> Result<()> {
    let requests = options.requests;
    let host = Host::new(module, options)?;
    let address = listener.local_addr().ok();
    net::serve(listener, requests, |mut stream| {
        let Some(request) = read_request(&mut stream, REQUEST_BYTES) else { return };
        let outcome = host.answer(&request, address);
        write_response(&mut stream, outcome.status, &outcome.headers, &outcome.body);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sources of the output here are in
    // `tests/fixtures/serverless/README.md`.
    #[test]
    fn an_outcome_prints_no_cookie_and_no_body() {
        let outcome = parse_cgi(b"Set-Cookie: sid=zq-1\r\n\r\nzq-2");
        let printed = format!("{outcome:?}").to_ascii_lowercase();
        assert!(!printed.contains("zq-") && !printed.contains("122, 113"), "{printed}");
        assert!(printed.contains("set-cookie"), "{printed}");
    }

    #[test]
    fn the_hosts_options_print_the_names_of_the_secrets_only() {
        let env = vec![("API_KEY".to_owned(), "zq-marker".to_owned())];
        let printed = format!("{:?}", WagiOptions { env, ..WagiOptions::default() });
        assert!(!printed.contains("zq-marker") && printed.contains("API_KEY"), "{printed}");
    }

    #[test]
    fn cgi_output_becomes_a_response() {
        let plain = |status| (status, vec![("content-type".to_owned(), "text/plain".to_owned())]);
        for (output, expected, body) in [
            // Wagi's two examples.
            ("Content-Type: text/plain\n\nhello world\n", plain(200), "hello world\n"),
            ("Content-Type: text/plain\nStatus: 404\n\nNot Found\n", plain(404), "Not Found\n"),
            // RFC 3875's status, with its reason, and lines as HTTP ends them.
            ("Status: 404 Not Found\r\ncontent-type: text/plain\r\n\r\nnope", plain(404), "nope"),
            (
                "Location: http://example.com/foo\n\n",
                (302, vec![("location".to_owned(), "http://example.com/foo".to_owned())]),
                "",
            ),
        ] {
            let outcome = parse_cgi(output.as_bytes());
            assert_eq!((outcome.status, outcome.headers), expected, "{output:?}");
            assert_eq!(outcome.body, body.as_bytes(), "{output:?}");
        }
    }

    // L10-F17: a status that cannot be read was a `200`.
    #[test]
    fn cgi_output_that_cannot_be_read_is_refused() {
        for output in [
            "",
            "Content-Type: text/plain",
            "Content-Type: text/plain\nStatus: Not Found\n\n",
            "Content-Type: text/plain\nStatus: 99\n\n",
            "Content-Type: text/plain\nStatus: 70000\n\n",
            "Content-Type: text/plain\nStatus: +40\n\n",
            "Content-Type: text/plain\nStatus:\n\n",
        ] {
            assert_eq!(parse_cgi(output.as_bytes()).status, 502, "{output:?}");
        }
    }

    #[test]
    fn the_longest_route_prefix_sets_the_budget() {
        let options = WagiOptions {
            fuel: 10,
            route_fuel: vec![("/".into(), 20), ("/reports".into(), 30)],
            ..WagiOptions::default()
        };
        assert_eq!(options.fuel_for("/reports/q3"), 30);
        assert_eq!(options.fuel_for("/notes"), 20);
    }

    /// A module of one function, `_start`, that calls the import
    /// `wasi.<name>` with `arguments` and exits with what it answers.
    fn calling(name: &str, arguments: &[i32]) -> Vec<u8> {
        fn uleb(mut value: usize, out: &mut Vec<u8>) {
            loop {
                let byte = u8::try_from(value & 0x7f).unwrap();
                value >>= 7;
                if value == 0 {
                    return out.push(byte);
                }
                out.push(byte | 0x80);
            }
        }
        fn section(id: u8, body: &[u8], out: &mut Vec<u8>) {
            out.push(id);
            uleb(body.len(), out);
            out.extend_from_slice(body);
        }
        fn text(value: &str, out: &mut Vec<u8>) {
            uleb(value.len(), out);
            out.extend_from_slice(value.as_bytes());
        }
        const I32: u8 = 0x7f;
        const WASI: &str = "wasi_snapshot_preview1";
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        // Types: the import's, proc_exit's (i32), and _start's ().
        let mut types = vec![3, 0x60];
        uleb(arguments.len(), &mut types);
        types.extend(arguments.iter().map(|_| I32));
        types.extend([1, I32, 0x60, 1, I32, 0, 0x60, 0, 0]);
        section(1, &types, &mut module);
        let mut imports = vec![2];
        for (import, kind) in [(name, 0), ("proc_exit", 1)] {
            text(WASI, &mut imports);
            text(import, &mut imports);
            imports.extend([0, kind]);
        }
        section(2, &imports, &mut module);
        section(3, &[1, 2], &mut module);
        // One page of memory.
        section(5, &[1, 0, 1], &mut module);
        let mut exports = vec![2];
        text("memory", &mut exports);
        exports.extend([2, 0]);
        text("_start", &mut exports);
        exports.extend([0, 2]);
        section(7, &exports, &mut module);
        let mut code = vec![0];
        for argument in arguments {
            // i32.const, as five bytes of signed LEB128.
            code.push(0x41);
            for shift in [0, 7, 14, 21, 28] {
                let byte = u8::try_from((argument >> shift) & 0x7f).unwrap();
                code.push(if shift == 28 { byte } else { byte | 0x80 });
            }
        }
        code.extend([0x10, 0, 0x10, 1, 0x0b]);
        let mut functions = vec![1];
        uleb(code.len(), &mut functions);
        functions.extend(code);
        section(10, &functions, &mut module);
        module
    }

    /// What the host answers a module's call to `name`.
    fn errno(name: &str, arguments: &[i32]) -> Option<i32> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, calling(name, arguments)).unwrap();
        let linker = linker(&engine, &module).unwrap();
        let mut store = Store::new(
            &engine,
            State {
                stdin: b"in".to_vec(),
                stdin_at: 0,
                stdout: Vec::new(),
                stdout_over: false,
                response_bytes: 1024,
                env: Vec::new(),
                args: Vec::new(),
                kv: Kv::default(),
                allow_http: Arc::default(),
                fetched: Vec::new(),
                ceiling: Ceiling { bytes: 1 << 20, denied: false },
                started: Instant::now(),
                deadline: Duration::from_secs(1),
            },
        );
        store.set_fuel(1_000_000).unwrap();
        let instance = linker.instantiate(&mut store, &module).unwrap().start(&mut store).unwrap();
        let start = instance.get_typed_func::<(), ()>(&store, "_start").unwrap();
        start.call(&mut store, ()).unwrap_err().i32_exit_status()
    }

    // L10-F17: a length is the module's to choose, so it is checked against
    // the module's memory (one page here) and never allocated, and no
    // choice of numbers is a panic in the host.
    #[test]
    fn a_length_the_module_chooses_takes_no_memory_of_the_host_s() {
        assert_eq!(errno("random_get", &[0, 65536]), Some(SUCCESS));
        assert_eq!(errno("random_get", &[1, 65536]), Some(EFAULT));
        assert_eq!(errno("random_get", &[0, -1]), Some(EFAULT));
        assert_eq!(errno("random_get", &[-1, -1]), Some(EFAULT));
        for count in [-1, MOST + 1, i32::MAX] {
            assert_eq!(errno("fd_write", &[1, 0, count, 0]), Some(EFAULT), "{count}");
            assert_eq!(errno("fd_read", &[0, 0, count, 0]), Some(EFAULT), "{count}");
            assert_eq!(errno("poll_oneoff", &[0, 0, count, 0]), Some(EINVAL), "{count}");
        }
        assert_eq!(errno("fd_write", &[1, i32::MAX - 3, 2, 0]), Some(EFAULT));
        assert_eq!(errno("poll_oneoff", &[i32::MAX - 3, 0, 2, 0]), Some(EFAULT));
        assert_eq!(errno("fd_write", &[1, 0, 1, 64]), Some(SUCCESS));
    }

    // L10-F17: a header's value cannot start another header, or another
    // request, and the host alone says how long the message is.
    #[test]
    fn a_module_s_request_is_one_request() {
        let allowed = ["127.0.0.1:1".to_owned()];
        let send = |request: serde_json::Value| outbound(request.to_string().as_bytes(), &allowed);
        let (authority, bytes) = send(serde_json::json!({
            "url": "http://127.0.0.1:1/a?b",
            "headers": [["x", "1"], ["Content-Length", "0"], ["Host", "evil"]],
            "body": "hi",
        }))
        .unwrap();
        assert_eq!(authority, "127.0.0.1:1");
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "GET /a?b HTTP/1.1\r\nhost: 127.0.0.1:1\r\nconnection: close\r\ncontent-length: 2\r\nx: 1\r\n\r\nhi"
        );
        let url = "http://127.0.0.1:1/";
        for request in [
            serde_json::json!({ "url": url, "headers": [["x", "1\r\ny: 2"]] }),
            serde_json::json!({ "url": url, "headers": [["x\r\ny", "1"]] }),
            serde_json::json!({ "url": url, "headers": [["", "1"]] }),
            serde_json::json!({ "url": url, "headers": [["x"]] }),
            serde_json::json!({ "url": url, "method": "GET / HTTP/1.1\r\nx:" }),
            serde_json::json!({ "url": "http://127.0.0.1:1/ HTTP/1.1\r\nx: y" }),
            serde_json::json!({ "url": "http://127.0.0.1:2/" }),
            serde_json::json!({ "url": "https://127.0.0.1:1/" }),
        ] {
            assert!(send(request.clone()).is_err(), "{request}");
        }
    }

    // L10-F17, and L9's `unchunk`: half a response is a failed request.
    #[test]
    fn a_response_that_is_cut_short_did_not_arrive() {
        let answer = |response: &'static [u8]| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap().to_string();
            // Not waited for: a fetch that failed before it connected would
            // leave it waiting too.
            std::thread::spawn(move || {
                let mut stream = PacedStream::new(listener.accept().unwrap().0).unwrap();
                net::read_until(&stream, b"\r\n\r\n", 4096, net::HEAD_WITHIN).unwrap();
                stream.write_all(response).unwrap();
            });
            let request = serde_json::json!({ "url": format!("http://{address}/") }).to_string();
            let reply = fetch(request.as_bytes(), &[address], Duration::from_secs(10));
            (reply["status"].clone(), reply["body"].as_str().unwrap().to_owned())
        };
        let whole =
            answer(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n");
        assert_eq!(whole, (200.into(), "hi".into()));
        assert_eq!(answer(b"HTTP/1.1 200 OK\r\n\r\nto the end").1, "to the end");
        for cut in [
            &b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n"[..],
            b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nhi",
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\ncontent-length: 9\r\n\r\nhi",
        ] {
            assert_eq!(answer(cut).0, 0, "{}", cut.escape_ascii());
        }
    }

    // L10-F17: two names that are one variable are not merged, and one
    // header sent twice is.
    #[test]
    fn a_header_cannot_pose_as_another_in_the_environment() {
        let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let request = HttpRequest {
            method: "GET".into(),
            target: "/a?b=c".into(),
            headers: vec![
                header("x-user", "gateway"),
                header("x_user", "client"),
                header("proxy", "http://evil.example"),
                header("accept", "a"),
                header("accept", "b"),
                header("cookie", "a=1"),
                header("cookie", "b=2"),
                header("x-nul", "a\0ADMIN=1"),
            ],
            ..HttpRequest::default()
        };
        let env = cgi_env(&request, &WagiOptions::default(), None);
        let of = |name: &str| -> Vec<&str> {
            env.iter()
                .filter_map(|variable| variable.split_once('='))
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value)
                .collect()
        };
        assert_eq!(of("HTTP_X_USER"), ["gateway"]);
        assert_eq!(of("HTTP_ACCEPT"), ["a, b"]);
        assert_eq!(of("HTTP_COOKIE"), ["a=1; b=2"]);
        assert!(of("HTTP_PROXY").is_empty() && of("HTTP_X_NUL").is_empty());
    }

    // Task 9.3: the variables the WAGI documentation lists.
    #[test]
    fn the_environment_has_the_documented_variables() {
        let request = HttpRequest {
            method: "GET".into(),
            target: "/caf%C3%A9/a%20b?q=%20".into(),
            headers: vec![
                ("accept".into(), "*/*".into()),
                ("host".into(), "localhost:3000".into()),
                ("user-agent".into(), "curl/7.64.1".into()),
            ],
            peer: Some("127.0.0.1:5".parse().unwrap()),
            ..HttpRequest::default()
        };
        let env = cgi_env(&request, &WagiOptions::default(), None);
        let names: Vec<&str> =
            env.iter().filter_map(|variable| variable.split('=').next()).collect();
        for name in include_str!("../../tests/fixtures/serverless/wagi-environment.txt").lines() {
            assert!(names.contains(&name), "{name}");
        }
        for expected in [
            "X_FULL_URL=http://localhost:3000/caf%C3%A9/a%20b?q=%20",
            "GATEWAY_INTERFACE=CGI/1.1",
            "PATH_INFO=/café/a b",
            "PATH_TRANSLATED=/café/a b",
            "X_RAW_PATH_INFO=/caf%C3%A9/a%20b",
            "QUERY_STRING=q=%20",
            "SERVER_NAME=localhost",
        ] {
            assert!(env.contains(&expected.to_owned()), "{expected}: {env:?}");
        }
    }

    // L10-F17: a small limit on responses is not one on requests.
    #[test]
    fn a_request_has_a_limit_of_its_own() {
        use std::io::{Read as _, Write as _};
        let path = std::env::temp_dir().join(format!("rn-limits-{}.wasm", std::process::id()));
        std::fs::write(&path, calling("sched_yield", &[])).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let options =
            WagiOptions { response_bytes: 16, requests: Some(2), ..WagiOptions::default() };
        // Not in a scope, which would wait for a server that waits for the
        // second client when the first one fails. The listener is the
        // server's: it goes with it, and a client then waits for nothing.
        let module = path.clone();
        let server = std::thread::spawn(move || serve_on(&listener, &module, options));
        let answers = [1024, REQUEST_BYTES + 1].map(|length| {
            let mut client = std::net::TcpStream::connect(address).unwrap();
            let head = format!("POST / HTTP/1.1\r\nHost: x\r\nContent-Length: {length}\r\n\r\n");
            client.write_all(head.as_bytes()).unwrap();
            client.write_all(&[b'x'; 1024]).unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).unwrap();
            answer
        });
        server.join().unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!answers[0].starts_with("HTTP/1.1 413"), "{}", answers[0]);
        assert!(answers[1].starts_with("HTTP/1.1 413"), "{}", answers[1]);
    }

    // U49 W1: the turn is the actor's, whose id the module reads from the
    // variables, on this host or on one without `X_RAW_PATH_INFO`.
    #[test]
    fn a_turn_is_for_the_actor_the_module_reads() {
        let path = std::env::temp_dir().join(format!("rn-turns-{}.wasm", std::process::id()));
        std::fs::write(&path, calling("sched_yield", &[])).unwrap();
        let options =
            WagiOptions { actor_prefix: Some("/actors/".into()), ..WagiOptions::default() };
        let host = Host::new(&path, options).unwrap();
        std::fs::remove_file(&path).unwrap();
        for (target, id) in [
            ("/actors/caf%C3%A9", Some("café")),
            ("/actors/%63af%c3%a9/alarm", Some("café")),
            ("/actors/a@b", Some("a@b")),
            ("/actors/a%40b?q=1", Some("a@b")),
            ("/actors/a%252Fb", Some("a%2Fb")),
            ("/actors/a%2Fb", None),
            ("/actors/", None),
            ("/notes", None),
        ] {
            let request = HttpRequest { target: target.into(), ..HttpRequest::default() };
            assert_eq!(host.actor(request.path()).as_deref(), id, "{target}");
            let env = cgi_env(&request, &host.options, None);
            for raw in [true, false] {
                if !raw && id.is_none() {
                    // Its `%2F` is a `/` there, and names an action.
                    continue;
                }
                let sent = path::sent(|name| {
                    let value = env.iter().find_map(|variable| {
                        variable.strip_prefix(name).and_then(|rest| rest.strip_prefix('='))
                    });
                    value.filter(|_| raw || name != "X_RAW_PATH_INFO").map(Into::into)
                });
                assert_eq!(host.actor(&sent).as_deref(), id, "{target}, raw: {raw}");
            }
        }
    }

    // L10-F17: an actor's name is the client's to choose, so the host
    // remembers only those with a request.
    #[test]
    fn an_actor_is_forgotten_once_nobody_waits_for_it() {
        const ROUNDS: usize = 20_000;
        let path = std::env::temp_dir().join(format!("rn-actors-{}.wasm", std::process::id()));
        std::fs::write(&path, calling("sched_yield", &[])).unwrap();
        let options =
            WagiOptions { actor_prefix: Some("/actors/".into()), ..WagiOptions::default() };
        let host = Host::new(&path, options).unwrap();
        std::fs::remove_file(&path).unwrap();
        let busy = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for request in 0..32 {
                let (host, busy) = (&host, &busy);
                scope.spawn(move || {
                    host.in_turn(&format!("/actors/{}", request % 2), || {
                        busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(busy.into_inner(), 32);
        assert!(host.actors.lock().unwrap().is_empty());

        // L10-F17, reopened: two requests that ended together each took the
        // other for one that still waits, and nobody forgot the actor. A
        // round each, for an actor of its own, that both are waiting for
        // before the first is done.
        let first = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for round in 1..=ROUNDS {
                        let actor = round.to_string();
                        host.in_turn(&format!("/actors/{actor}"), || {
                            // The other one may have begun the next round
                            // already, so not only this one counts.
                            let begun = first.fetch_max(round, std::sync::atomic::Ordering::SeqCst);
                            if begun >= round {
                                return;
                            }
                            let holders =
                                || Arc::strong_count(&host.actors.lock().unwrap()[&actor]);
                            while holders() < 3 {
                                std::thread::yield_now();
                            }
                        });
                    }
                });
            }
        });
        assert_eq!(host.actors.lock().unwrap().len(), 0, "of {ROUNDS} actors, still remembered");
    }
}
