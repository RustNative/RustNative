//! Browser tests for the Web backend (`PLAN.md` §9: "browser tests for the
//! Web backend"; Web milestone J: browser test execution and accessibility
//! testing).
//!
//! [`Browser::launch`] starts a headless Chromium-family browser — the one
//! `RUSTNATIVE_BROWSER` names, else Microsoft Edge or Google Chrome where
//! they install by default — and drives it over the `DevTools` protocol:
//! navigation, script evaluation, real input events dispatched through the
//! browser's own input pipeline, network and CPU emulation, and the
//! browser's accessibility tree, which is what assistive technology reads.
//! Its pages have a mouse, whatever the machine has
//! ([`Browser::launch_with`]).
//!
//! A machine with no such browser gets `Ok(None)`, and a test prints that
//! it was skipped rather than failing — unless `RUSTNATIVE_BROWSER_REQUIRED`
//! is set (CI sets it), when a missing browser fails. A browser that starts
//! reports its version on standard error, and runs under a hard time limit
//! (`RUSTNATIVE_BROWSER_TIMEOUT` seconds, ten minutes by default): past it,
//! the browser is killed and every further step fails, so a hang is a
//! failure rather than a slow pass. A single protocol call waits at most
//! [`Browser::set_call_timeout`] (30 seconds by default).
//!
//! When `RUSTNATIVE_BROWSER` names `geckodriver` or `safaridriver`, the
//! browser is Firefox or Safari, driven over WebDriver: its pages, their
//! navigation, scripts, mouse and keyboard. A step that needs the
//! `DevTools` protocol (events, emulation, the accessibility tree) fails;
//! a test that needs one names it ([`browser_with_or_skip`]) and is skipped
//! there, so that a failure in such a browser is one of the page's. The
//! console is the exception: [`Page::console`] is empty there, and does not
//! say so.
//!
//! [`StaticServer`] serves fixed responses on a loopback port, for pages a
//! test builds itself.
//!
//! # Migration (layer-solidity U38)
//!
//! - A browser runs under a hard limit, ten minutes unless
//!   `RUSTNATIVE_BROWSER_TIMEOUT` (whole seconds) says otherwise; a test
//!   that ran a browser longer sets the variable or calls
//!   [`Browser::set_hard_limit`]. A setting that is not a number, or too
//!   large to be a point in time, fails [`Browser::launch`] before any
//!   browser starts.
//! - One protocol call waits at most 30 seconds
//!   ([`Browser::set_call_timeout`]) and then fails with [`Error::Timeout`].
//! - [`Page::console`] also returns what the browser reported about the
//!   page (Content Security Policy violations, failed loads), and a line
//!   counting dropped events when the bounded queue overflowed; a test that
//!   expected only the page's own messages filters them.
//! - [`StaticServer`] refuses a malformed or oversized request (400, 413,
//!   431) instead of reading it to the end.
//!
//! # Migration (2026-12, typed errors)
//!
//! [`Error::Io`] answers `source()` with the system's error.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

mod link;
mod webdriver;

use link::Link;

/// What a browser answers for a script whose page went while it ran.
const NAVIGATED: &str = "Inspected target navigated or closed";

/// Why a browser step failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Starting or talking to the browser failed.
    Io(std::io::Error),
    /// The protocol connection failed.
    Socket(String),
    /// The browser answered a command with an error.
    Protocol(String),
    /// Script threw.
    Script(String),
    /// Something did not happen in time.
    Timeout(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "browser I/O: {error}"),
            Self::Socket(error) => write!(f, "DevTools connection: {error}"),
            Self::Protocol(error) => write!(f, "DevTools answered: {error}"),
            Self::Script(error) => write!(f, "script threw: {error}"),
            Self::Timeout(what) => write!(f, "timed out waiting for {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Socket(_) | Self::Protocol(_) | Self::Script(_) | Self::Timeout(_) => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a browser step returns.
pub type Result<T> = std::result::Result<T, Error>;

/// Where a Chromium-family browser is installed, if one is.
#[must_use]
pub fn find_browser() -> Option<PathBuf> {
    browser_in(std::env::var_os("RUSTNATIVE_BROWSER"), BROWSERS, false)
}

/// Where the usual Chromium-family browsers install themselves.
const BROWSERS: &[&str] = &[
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/microsoft-edge",
];

fn browser_in(
    explicit: Option<std::ffi::OsString>,
    candidates: &[&str],
    required: bool,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(PathBuf::from(path));
    }
    let found = candidates.iter().map(PathBuf::from).find(|path| path.is_file());
    assert!(
        found.is_some() || !required,
        "a browser is required (RUSTNATIVE_BROWSER_REQUIRED) but no Chromium-family browser is installed (set RUSTNATIVE_BROWSER)"
    );
    found
}

/// Where Node.js is, if it is installed: the generated-JavaScript unit
/// tests run their programs in it. If it is not, this says ([`skipped`]) that
/// the calling test is skipped.
///
/// # Panics
///
/// `RUSTNATIVE_NODE_REQUIRED` is set (CI sets it where Node is installed)
/// and no Node is found: a required instrument that is missing fails the
/// test instead of skipping it.
#[must_use]
pub fn find_node() -> Option<PathBuf> {
    let found = node_in(
        std::env::var_os("RUSTNATIVE_NODE"),
        std::env::var_os("PATH"),
        std::env::var_os("RUSTNATIVE_NODE_REQUIRED").is_some(),
    );
    if found.is_none() {
        let thread = std::thread::current();
        skipped(thread.name().unwrap_or("a test"), "no Node.js (set RUSTNATIVE_NODE)");
    }
    found
}

fn node_in(
    explicit: Option<std::ffi::OsString>,
    search: Option<std::ffi::OsString>,
    required: bool,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(PathBuf::from(path));
    }
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let found = search
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|directory| directory.join(name))
        .find(|path| path.is_file());
    assert!(
        found.is_some() || !required,
        "Node.js is required (RUSTNATIVE_NODE_REQUIRED) but none is on PATH (set RUSTNATIVE_NODE)"
    );
    found
}

/// How many unclaimed events a connection keeps; older ones are dropped,
/// and counted ([`Page::console`] reports the count).
const MAX_EVENTS: usize = 10_000;

/// How long a single protocol call waits by default.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a test waits for what a page is about to show
/// ([`Page::wait_until`]). A wait ends as soon as it is there, so this is
/// only how late a computer with other work to do may be: pages came after
/// more than ten seconds where two dozen browsers started at once beside
/// builds. Not for a wait whose good end is that nothing comes.
pub const WAIT: Duration = Duration::from_secs(60);

/// How long a browser may run by default before it is killed.
const HARD_LIMIT: Duration = Duration::from_secs(600);

/// Queues `event`, dropping (and counting) the oldest beyond `max`.
fn push_bounded(events: &mut VecDeque<Value>, dropped: &mut u64, event: Value, max: usize) {
    if events.len() >= max {
        events.pop_front();
        *dropped += 1;
    }
    events.push_back(event);
}

/// `DevTools` knows no session of the number a command named.
const SESSION_GONE: i64 = -32001;

/// What a service worker the browser just attached to is told: to find no
/// network if it is to be `offline`, and to go on.
fn to_attached(offline: bool) -> VecDeque<Order> {
    let mut commands = VecDeque::new();
    if offline {
        commands.push_back(("Network.enable", json!({})));
        commands.push_back(("Network.emulateNetworkConditions", network(true)));
    }
    commands.push_back(("Runtime.runIfWaitingForDebugger", json!({})));
    commands
}

/// A method and its parameters.
type Order = (&'static str, Value);

/// What a service worker has been told and not answered, with what it is told
/// after that. One command at a time: of three sent together to a worker that
/// is starting, Edge 159 answers each and forgets that there is no network.
struct Told {
    session: String,
    /// Which worker it is, for a message.
    whom: String,
    /// Whether it is taken offline, which is waited for. The browser has
    /// workers of its own, and nothing depends on what those answer, or when.
    offline: bool,
    /// Whether it stopped before it answered: its answer then comes when it
    /// starts again, which may be never.
    stopped: bool,
    /// What it was told last.
    method: &'static str,
    then: VecDeque<Order>,
}

/// `kind` with the address it is at, as a message has it: the start of a long
/// one, for a page can be a `data:` address.
fn named(kind: &str, url: &str) -> String {
    let start: String = url.chars().take(200).collect();
    format!("{kind} {start}{}", if start.len() < url.len() { "…" } else { "" })
}

/// A network without limits, or none.
fn network(offline: bool) -> Value {
    json!({ "offline": offline, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1 })
}

/// How the browser is spoken to.
enum Transport {
    DevTools(Box<WebSocket<Link>>),
    WebDriver(webdriver::Driver),
}

struct Connection {
    transport: Transport,
    next: u64,
    events: VecDeque<Value>,
    /// Events dropped because nobody claimed them (L4-F14).
    dropped: u64,
    call_timeout: Duration,
    /// Set when the watchdog killed the browser at its hard limit.
    expired: Arc<AtomicBool>,
    /// The pages whose service workers have no network, by session, and the
    /// origin of each (`http://host/`).
    offline: BTreeMap<String, String>,
    /// The service workers that are being told [`to_attached`], by the number
    /// of the command that is not answered yet.
    told: BTreeMap<u64, Told>,
    /// The address each page is at, by session, for a message.
    pages: BTreeMap<String, String>,
}

impl Connection {
    const fn new(transport: Transport, expired: Arc<AtomicBool>) -> Self {
        Self {
            transport,
            next: 0,
            events: VecDeque::new(),
            dropped: 0,
            call_timeout: CALL_TIMEOUT,
            expired,
            offline: BTreeMap::new(),
            told: BTreeMap::new(),
            pages: BTreeMap::new(),
        }
    }

    fn push_event(&mut self, event: Value) {
        push_bounded(&mut self.events, &mut self.dropped, event, MAX_EVENTS);
    }

    fn expired(&self, what: &str) -> Result<()> {
        if self.expired.load(Ordering::Acquire) {
            return Err(Error::Timeout(format!(
                "{what}: the browser ran past its hard time limit and was killed"
            )));
        }
        Ok(())
    }

    /// Who is spoken to over `session`, for a message.
    fn whom(&self, session: Option<&str>) -> String {
        let Some(session) = session else { return "the browser".to_owned() };
        self.pages.get(session).map_or_else(|| "a page".to_owned(), |url| named("the page", url))
    }

    /// `what` did not come in time.
    fn late(&self, what: &str) -> Error {
        self.expired(what).err().unwrap_or_else(|| Error::Timeout(what.to_owned()))
    }

    /// The next message, for a wait for `what`.
    fn next_message(&mut self, deadline: Instant, what: &str) -> Result<Value> {
        match self.read(deadline) {
            Ok(Some(message)) => Ok(message),
            Ok(None) => Err(self.late(what)),
            Err(error) => {
                self.expired(what)?;
                Err(error)
            }
        }
    }

    /// Keeps an event that came in a wait for `what`, which ends at `deadline`
    /// also where one event follows the other: [`Self::read`] looks at the
    /// time only when nothing comes.
    fn keep(&mut self, event: Value, deadline: Instant, what: &str) -> Result<()> {
        self.push_event(event);
        if Instant::now() >= deadline { Err(self.late(what)) } else { Ok(()) }
    }

    /// Sends a service worker the next of what it is told.
    fn tell(&mut self, mut told: Told) -> Result<()> {
        let Some((method, params)) = told.then.pop_front() else { return Ok(()) };
        let Transport::DevTools(socket) = &mut self.transport else { return Ok(()) };
        self.next += 1;
        told.method = method;
        let command = json!({
            "id": self.next, "sessionId": told.session, "method": method, "params": params,
        });
        self.told.insert(self.next, told);
        socket
            .send(Message::Text(command.to_string()))
            .map_err(|error| Error::Socket(error.to_string()))
    }

    fn read(&mut self, deadline: Instant) -> Result<Option<Value>> {
        loop {
            let Transport::DevTools(socket) = &mut self.transport else {
                return Ok(None); // WebDriver raises no events
            };
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let message: Value = serde_json::from_str(&text)
                        .map_err(|error| Error::Socket(error.to_string()))?;
                    if let Some(told) = message["id"].as_u64().and_then(|id| self.told.remove(&id))
                    {
                        match message.get("error") {
                            None => self.tell(told)?,
                            // The worker is gone, and its session with it; or it
                            // is one that nothing here depends on.
                            Some(error) if error["code"] == SESSION_GONE || !told.offline => {}
                            Some(error) => {
                                let Told { method, whom, .. } = told;
                                return Err(Error::Protocol(format!(
                                    "{method} to {whom}: {error}"
                                )));
                            }
                        }
                        continue;
                    }
                    if message["method"] == "Target.attachedToTarget"
                        && message["params"]["targetInfo"]["type"] == "service_worker"
                    {
                        let session = message["params"]["sessionId"].as_str().unwrap_or_default();
                        let url = message["params"]["targetInfo"]["url"].as_str();
                        let url = url.unwrap_or_default();
                        let offline = self.offline.values().any(|origin| url.starts_with(origin));
                        let whom = named("the service worker", url);
                        self.tell(Told {
                            session: session.to_owned(),
                            whom,
                            offline,
                            stopped: false,
                            method: "",
                            then: to_attached(offline),
                        })?;
                        continue;
                    }
                    if message["method"] == "Page.frameNavigated"
                        && message["params"]["frame"]["parentId"].is_null()
                        && let (Some(session), Some(url)) = (
                            message["sessionId"].as_str(),
                            message["params"]["frame"]["url"].as_str(),
                        )
                    {
                        self.pages.insert(session.to_owned(), url.to_owned());
                    }
                    if message["method"] == "Inspector.targetCrashed" {
                        // What a service worker's session is told of its stop.
                        for told in self.told.values_mut() {
                            told.stopped |= message["sessionId"] == told.session.as_str();
                        }
                    }
                    if message["method"] == "Target.detachedFromTarget" {
                        // What it was told last is not answered any more.
                        let gone = message["params"]["sessionId"].as_str();
                        self.told.retain(|_, told| Some(told.session.as_str()) != gone);
                    }
                    return Ok(Some(message));
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
                Err(error) => return Err(Error::Socket(error.to_string())),
            }
        }
    }

    fn call(&mut self, session: Option<&str>, method: &str, params: &Value) -> Result<Value> {
        self.expired(method)?;
        let whom = self.whom(session);
        let socket = match &mut self.transport {
            Transport::DevTools(socket) => socket,
            Transport::WebDriver(driver) => {
                let answer = driver.call(session, method, params, self.call_timeout)?;
                if let ("Page.navigate", Some(session), Some(url)) =
                    (method, session, params["url"].as_str())
                {
                    self.pages.insert(session.to_owned(), url.to_owned());
                }
                if method == "Page.navigate" || method == "Page.reload" {
                    // It answered because the page has loaded.
                    let loaded = json!({ "method": "Page.loadEventFired", "sessionId": session });
                    self.push_event(loaded);
                }
                return Ok(answer);
            }
        };
        self.next += 1;
        let id = self.next;
        let mut command = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        socket
            .send(Message::Text(command.to_string()))
            .map_err(|error| Error::Socket(error.to_string()))?;
        let what = format!("an answer to {method} from {whom}");
        let deadline = Instant::now() + self.call_timeout;
        loop {
            let message = self.next_message(deadline, &what)?;
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(Error::Protocol(format!("{method} to {whom}: {error}")));
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
            self.keep(message, deadline, &what)?;
        }
    }

    fn wait_event(&mut self, session: &str, method: &str, timeout: Duration) -> Result<Value> {
        self.expired(method)?;
        let awaited = |event: &Value| {
            event.get("method").and_then(Value::as_str) == Some(method)
                && event.get("sessionId").and_then(Value::as_str) == Some(session)
        };
        if let Some(index) = self.events.iter().position(awaited) {
            return Ok(self.events.remove(index).unwrap_or(Value::Null));
        }
        let deadline = Instant::now() + timeout;
        loop {
            // Named anew each time: the page may be at another address by now.
            let what = format!("{method} from {}", self.whom(Some(session)));
            let message = self.next_message(deadline, &what)?;
            if awaited(&message) {
                return Ok(message);
            }
            self.keep(message, deadline, &what)?;
        }
    }

    /// Has every service worker of the pages in `offline` find no network, and
    /// every other find it again: the browser attaches to each that runs now
    /// and to each that starts later, before it runs, and [`Self::read`]
    /// takes it offline. What was emulated ends with the attachment, also for
    /// a worker that is stopped at that moment.
    ///
    /// One that runs now is not held, so its answers are waited for: the page's
    /// next request could reach it before the commands do.
    fn attach_to_workers(&mut self) -> Result<()> {
        self.attach()?;
        let deadline = Instant::now() + self.call_timeout;
        while let Some(told) = self.told.values().find(|told| told.offline) {
            let what = format!("an answer to {} from {}", told.method, told.whom);
            if Instant::now() >= deadline {
                return Err(self.late(&what));
            }
            if told.stopped {
                // Attached to anew, it is held at its next start and told then.
                self.attach()?;
                continue;
            }
            // Only what is there: nothing more may come after the last answer,
            // and a read until the deadline would wait for it.
            match self.read(Instant::now()) {
                Ok(Some(message)) => self.push_event(message),
                Ok(None) => {}
                Err(error) => {
                    self.expired(&what)?;
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Lets go of the service workers and, while an origin is offline, has the
    /// browser attach to those that run and to each that starts.
    fn attach(&mut self) -> Result<()> {
        let method = "Target.setAutoAttach";
        let off = json!({ "autoAttach": false, "waitForDebuggerOnStart": false, "flatten": true });
        self.call(None, method, &off)?;
        if !self.offline.is_empty() {
            let on = json!({
                "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
                "filter": [{ "type": "service_worker" }],
            });
            self.call(None, method, &on)?;
        }
        Ok(())
    }

    /// Takes in what has come; for as long as one call waits at most, where
    /// one event follows the other.
    fn drain(&mut self) {
        let end = Instant::now() + self.call_timeout;
        while let Ok(Some(message)) = self.read(Instant::now()) {
            self.push_event(message);
            if Instant::now() >= end {
                return;
            }
        }
    }
}

/// A running headless browser.
pub struct Browser {
    child: Reaper,
    profile: PathBuf,
    connection: Arc<Mutex<Connection>>,
    version: String,
    /// When the watchdog kills the browser; moved by
    /// [`Browser::set_hard_limit`].
    deadline: Arc<Mutex<Instant>>,
    /// Dropped to stop the watchdog.
    stop: Option<mpsc::Sender<()>>,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Browser")
            .field("profile", &self.profile)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// The hard limit `RUSTNATIVE_BROWSER_TIMEOUT` sets, in seconds.
fn hard_limit(setting: Option<std::ffi::OsString>) -> Result<Duration> {
    match setting {
        None => Ok(HARD_LIMIT),
        Some(value) => value
            .to_str()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .map(Duration::from_secs)
            .ok_or_else(|| {
                invalid(format!(
                    "RUSTNATIVE_BROWSER_TIMEOUT is not a number of seconds: \"{}\"",
                    value.display()
                ))
            }),
    }
}

/// When a browser started now must be killed, `limit` from now.
fn deadline_after(limit: Duration) -> Result<Instant> {
    Instant::now()
        .checked_add(limit)
        .ok_or_else(|| invalid(format!("a hard limit of {limit:?} is past the end of time")))
}

fn invalid(message: String) -> Error {
    Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, message))
}

/// Owns the browser process from the moment it is spawned: dropping it, on
/// any path, kills and reaps the process, so no later step can leak it.
struct Reaper(Arc<Mutex<Child>>);

impl Drop for Reaper {
    fn drop(&mut self) {
        let mut child = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        best_effort(child.kill());
        best_effort(child.wait());
    }
}

/// Kills `child` once `deadline` passes, unless `stop` is dropped first.
fn watch(
    child: &Mutex<Child>,
    deadline: &Mutex<Instant>,
    expired: &AtomicBool,
    stop: &mpsc::Receiver<()>,
) {
    loop {
        let due = *deadline.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if now >= due {
            expired.store(true, Ordering::Release);
            eprintln!("the browser ran past its hard time limit: killing it");
            best_effort(child.lock().unwrap_or_else(PoisonError::into_inner).kill());
            return;
        }
        match stop.recv_timeout((due - now).min(Duration::from_millis(100))) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Opens the `DevTools` endpoint `path` of the browser at `port`.
fn devtools(port: u16, path: &str) -> Result<WebSocket<Link>> {
    let stream = TcpStream::connect(("127.0.0.1", port))?;
    let url = format!("ws://127.0.0.1:{port}{path}");
    let (mut socket, _) = tungstenite::client(url.as_str(), Link::new(stream)?)
        .map_err(|error| Error::Socket(error.to_string()))?;
    socket.get_mut().patience = Some(Duration::from_millis(50));
    Ok(socket)
}

static PROFILES: AtomicU64 = AtomicU64::new(0);

impl Browser {
    /// Starts a headless browser, or answers `None` when this machine has
    /// none ([`find_browser`]).
    ///
    /// # Errors
    ///
    /// The browser was found but did not start or did not open its
    /// `DevTools` endpoint.
    ///
    /// # Panics
    ///
    /// `RUSTNATIVE_BROWSER_REQUIRED` is set (CI and `rustnative test
    /// --browser` set it) and no browser is found: a required instrument
    /// that is missing fails the test instead of skipping it.
    pub fn launch() -> Result<Option<Self>> {
        let required = std::env::var_os("RUSTNATIVE_BROWSER_REQUIRED").is_some();
        let found = browser_in(std::env::var_os("RUSTNATIVE_BROWSER"), BROWSERS, required);
        let Some(executable) = found else { return Ok(None) };
        if !executable.is_file() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("RUSTNATIVE_BROWSER names {}, which is not a file", executable.display()),
            )));
        }
        Self::launch_with(&executable, &[]).map(Some)
    }

    /// Starts `executable` headless with `extra` arguments.
    ///
    /// In a Chromium browser a page has a mouse (`pointer: fine`, `hover`),
    /// whatever the machine has. For a touch screen, call
    /// `Emulation.setTouchEmulationEnabled` on the page. A `--blink-settings`
    /// in `extra` takes the place of the driver's own, the mouse's included.
    /// Firefox and Safari have what the machine has.
    ///
    /// # Errors
    ///
    /// It did not start or did not open its `DevTools` endpoint, or it is a
    /// WebDriver server, which takes no `extra`.
    pub fn launch_with(executable: &Path, extra: &[&str]) -> Result<Self> {
        Self::launch_with_limit(executable, extra, std::env::var_os("RUSTNATIVE_BROWSER_TIMEOUT"))
    }

    /// [`Browser::launch_with`], with the hard-limit setting passed in.
    fn launch_with_limit(
        executable: &Path,
        extra: &[&str],
        limit: Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let driven = webdriver::browser_of(executable);
        if let (Some(browser), [_, ..]) = (driven, extra) {
            return Err(Error::Protocol(format!("{browser} takes none of {extra:?}")));
        }
        // Read and checked before anything starts, so a bad setting leaves
        // nothing running (L4-F14, U38 fix round 1).
        let limit = hard_limit(limit)?;
        match Self::start(executable, extra, driven, limit) {
            // Safari's driver takes one session after another, and now and then
            // it does not start or ends before it has given one. No page was
            // asked for anything yet, so a second start hides nothing of it.
            Err(error) if driven == Some("safari") => {
                // Past the test harness, which keeps what a test that passes says.
                let told = format!("\nbrowser: Safari is started once more: {error}\n");
                best_effort(std::io::stderr().write_all(told.as_bytes()));
                Self::start(executable, extra, driven, limit)
            }
            started => started,
        }
    }

    /// One start of `executable`, a WebDriver server if it drives `driven`.
    fn start(
        executable: &Path,
        extra: &[&str],
        driven: Option<&str>,
        limit: Duration,
    ) -> Result<Self> {
        let deadline = deadline_after(limit)?;
        let profile = std::env::temp_dir().join(format!(
            "rustnative-browser-{}-{}",
            std::process::id(),
            PROFILES.fetch_add(1, Ordering::SeqCst)
        ));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the profile name is this process\'s and this launch\'s; a leftover from a recycled process id only carries a stale browser cache"
        )]
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile)?;
        let (mut command, port) = match driven {
            Some(_) => webdriver::command(executable, &profile)?,
            None => (Command::new(executable), 0),
        };
        if driven.is_none() {
            command
                .arg("--headless=new")
                .arg("--remote-debugging-port=0")
                .arg(format!("--user-data-dir={}", profile.display()))
                .args([
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-extensions",
                    "--disable-background-networking",
                    "--disable-sync",
                    "--disable-component-update",
                    "--mute-audio",
                    "--window-size=1024,768",
                    // A mouse, which a virtual machine may not have: a page
                    // there matches neither `pointer: fine` nor `hover`.
                    "--blink-settings=primaryPointerType=4,availablePointerTypes=4,primaryHoverType=2,availableHoverTypes=2",
                ])
                .args(extra)
                .arg("about:blank")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
        }
        // What a WebDriver server says, for one that does not start.
        let said = profile.join("driver.log");
        if driven.is_some() {
            let log = std::fs::File::create(&said)?;
            command.stdout(log.try_clone()?).stderr(log);
        }
        let child = Reaper(Arc::new(Mutex::new(command.spawn()?)));
        // From here on, the watchdog kills the browser at its hard limit
        // whatever happens to this launch (L4.5), and any early return or
        // panic drops `child`, which kills it.
        let expired = Arc::new(AtomicBool::new(false));
        let deadline = Arc::new(Mutex::new(deadline));
        let (stop, stopped) = mpsc::channel();
        {
            let (child, deadline, expired) =
                (Arc::clone(&child.0), Arc::clone(&deadline), Arc::clone(&expired));
            std::thread::spawn(move || watch(&child, &deadline, &expired, &stopped));
        }
        let connected = match driven {
            Some(browser) => {
                let ended = || {
                    let mut child = child.0.lock().unwrap_or_else(PoisonError::into_inner);
                    matches!(child.try_wait(), Ok(Some(_)))
                };
                webdriver::Driver::connect(port, &said, browser, &expired, ended)
                    .map(Transport::WebDriver)
            }
            None => Self::connect(&expired, &profile.join("DevToolsActivePort"))
                .map(|socket| Transport::DevTools(Box::new(socket))),
        };
        let transport = match connected {
            Ok(transport) => transport,
            Err(error) => {
                // A browser that never answered is not left running.
                drop(stop);
                let ended = child.0.lock().unwrap_or_else(PoisonError::into_inner).try_wait();
                let state = match ended {
                    // It is killed there, so how it ended says nothing of it.
                    _ if expired.load(Ordering::Acquire) => {
                        "was still running at its hard time limit".to_owned()
                    }
                    Ok(Some(how)) => format!("had ended ({how})"),
                    _ => "was still running".to_owned(),
                };
                drop(child);
                let error = match driven {
                    Some(_) => webdriver::with_what_it_said(error, &state, &said),
                    None => error,
                };
                let remove = || std::fs::remove_dir_all(&profile);
                best_effort(gone(Duration::from_secs(5), STAYS_AWAY, remove));
                return Err(error);
            }
        };
        let mut browser = Self {
            child,
            profile,
            connection: Arc::new(Mutex::new(Connection::new(transport, expired))),
            version: String::new(),
            deadline,
            stop: Some(stop),
        };
        let version = browser.call_browser("Browser.getVersion")?;
        browser.version = format!(
            "{} (protocol {})",
            version["product"].as_str().unwrap_or("an unknown browser"),
            version["protocolVersion"].as_str().unwrap_or("unknown"),
        );
        eprintln!("browser: {} at {}", browser.version, executable.display());
        Ok(browser)
    }

    /// Waits for the browser's `DevTools` endpoint and connects to it.
    fn connect(expired: &AtomicBool, port_file: &Path) -> Result<WebSocket<Link>> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let (port, path) = loop {
            if expired.load(Ordering::Acquire) {
                return Err(Error::Timeout("the browser's DevTools endpoint (hard limit)".into()));
            }
            if let Ok(text) = std::fs::read_to_string(port_file) {
                let mut lines = text.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next())
                    && let Ok(port) = port.trim().parse::<u16>()
                {
                    break (port, path.trim().to_owned());
                }
            }
            if Instant::now() > deadline {
                return Err(Error::Timeout("the browser's DevTools endpoint".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        devtools(port, &path)
    }

    fn call_browser(&self, method: &str) -> Result<Value> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner).call(
            None,
            method,
            &json!({}),
        )
    }

    /// What browser this is: its product name and version, and the
    /// protocol version it speaks — as reported at launch.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Kills the browser `limit` from now, unless it is dropped first; every
    /// step after that fails with [`Error::Timeout`].
    ///
    /// # Errors
    ///
    /// `limit` is too large to be a point in time; the limit is unchanged.
    pub fn set_hard_limit(&self, limit: Duration) -> Result<()> {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) = deadline_after(limit)?;
        Ok(())
    }

    /// How long one protocol call waits for its answer.
    pub fn set_call_timeout(&self, timeout: Duration) {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner).call_timeout = timeout;
    }

    /// Opens a new page (a tab) at `about:blank`.
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn page(&self) -> Result<Page> {
        let mut connection = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        let target =
            connection.call(None, "Target.createTarget", &json!({ "url": "about:blank" }))?;
        let target_id = target["targetId"].as_str().unwrap_or_default().to_owned();
        let attached = connection.call(
            None,
            "Target.attachToTarget",
            &json!({ "targetId": target_id, "flatten": true }),
        )?;
        let session = attached["sessionId"].as_str().unwrap_or_default().to_owned();
        // `Log` carries what the browser itself reports — a Content Security
        // Policy violation among it — which `Runtime` does not (L4-F19).
        for domain in ["Page.enable", "Runtime.enable", "Network.enable", "Log.enable"] {
            connection.call(Some(&session), domain, &json!({}))?;
        }
        connection.pages.insert(session.clone(), "about:blank".to_owned());
        drop(connection);
        Ok(Page { connection: Arc::clone(&self.connection), session, target: target_id })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        drop(self.stop.take());
        // A WebDriver server outlives the browser it closes.
        let mut leaves = true;
        let mut closed = false;
        if let Ok(mut connection) = self.connection.lock() {
            leaves = matches!(connection.transport, Transport::DevTools(_));
            connection.call_timeout = Duration::from_secs(5);
            // Best effort: the process is killed below anyway.
            closed = connection.call(None, "Browser.close", &json!({})).is_ok();
        }
        let mut child = self.child.0.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = Instant::now() + Duration::from_secs(5);
        while leaves && Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                // By itself, though its answer may not have come through.
                closed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        #[expect(clippy::let_underscore_must_use, reason = "the child may already have exited")]
        let _ = child.kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only reaps the child; its exit status is not needed here"
        )]
        let _ = child.wait();
        drop(child);
        // `Drop` has no caller to tell; a profile left in the temporary folder
        // is a stray, not a loss.
        let away = if closed { Duration::ZERO } else { STAYS_AWAY };
        best_effort(gone(Duration::from_secs(5), away, || std::fs::remove_dir_all(&self.profile)));
    }
}

/// One node of the browser's accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxNode {
    /// Its role, as the browser computes it (`button`, `heading`, …).
    pub role: String,
    /// Its accessible name.
    pub name: String,
    /// Whether the browser leaves it out of what assistive technology sees.
    pub ignored: bool,
    /// Its properties (`checked`, `level`, `disabled`, …) as text.
    pub properties: Vec<(String, String)>,
}

/// One page of a [`Browser`].
pub struct Page {
    connection: Arc<Mutex<Connection>>,
    session: String,
    target: String,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page").field("target", &self.target).finish_non_exhaustive()
    }
}

fn key_code(key: &str) -> (i64, &str) {
    match key {
        "Tab" => (9, "Tab"),
        "Enter" => (13, "Enter"),
        "Escape" => (27, "Escape"),
        "Backspace" => (8, "Backspace"),
        "Space" | " " => (32, "Space"),
        "ArrowLeft" => (37, "ArrowLeft"),
        "ArrowUp" => (38, "ArrowUp"),
        "ArrowRight" => (39, "ArrowRight"),
        "ArrowDown" => (40, "ArrowDown"),
        "Delete" => (46, "Delete"),
        "Home" => (36, "Home"),
        "End" => (35, "End"),
        _ => (0, ""),
    }
}

impl Page {
    /// Runs a `DevTools` command on this page.
    ///
    /// # Errors
    ///
    /// The browser refused it.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "call sites read as `call(method, json!({ .. }))`, the protocol's own shape"
    )]
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner).call(
            Some(&self.session),
            method,
            &params,
        )
    }

    /// Waits for the next `method` event on this page.
    ///
    /// # Errors
    ///
    /// It did not arrive within `timeout`.
    pub fn wait_event(&self, method: &str, timeout: Duration) -> Result<Value> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner).wait_event(
            &self.session,
            method,
            timeout,
        )
    }

    /// Every event the page raised so far that nobody waited for, taken.
    #[must_use]
    pub fn take_events(&self, method: &str) -> Vec<Value> {
        let mut connection = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        connection.drain();
        let session = self.session.clone();
        let mut taken = Vec::new();
        connection.events.retain(|event| {
            let matches = event.get("method").and_then(Value::as_str) == Some(method)
                && event.get("sessionId").and_then(Value::as_str) == Some(session.as_str());
            if matches {
                taken.push(event.clone());
            }
            !matches
        });
        taken
    }

    /// Navigates to `url` and waits for its `load` event.
    ///
    /// # Errors
    ///
    /// The navigation failed or did not load within 30 seconds.
    pub fn goto(&self, url: &str) -> Result<()> {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only drains stale load events before navigating"
        )]
        let _ = self.take_events("Page.loadEventFired");
        let result = self.call("Page.navigate", json!({ "url": url }))?;
        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
            return Err(Error::Protocol(format!("navigating to {url}: {error}")));
        }
        self.wait_event("Page.loadEventFired", Duration::from_secs(30))?;
        Ok(())
    }

    /// Evaluates `expression` (awaiting it if it is a promise) and returns
    /// its value as JSON. One expression: a list of statements needs the
    /// page's own `eval` in Firefox and Safari, which a page's policy refuses.
    ///
    /// In Firefox each call asks the page's `eval` first, whatever it is given.
    /// Where the page's policy refuses it, that is a violation of its own: the
    /// page hears a `securitypolicyviolation` whose `blockedURI` is `eval`, and
    /// where the policy names an address for reports, one goes there. Those are
    /// the driver's and not the page's: a test that counts either leaves them
    /// out. The policy itself is never loosened. An `import()` is refused there,
    /// as it would be given another copy of the module than the page has.
    ///
    /// # Errors
    ///
    /// The script threw.
    pub fn eval(&self, expression: &str) -> Result<Value> {
        let result = self.call(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
        )?;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| details.get("text").and_then(Value::as_str))
                .unwrap_or("an exception");
            return Err(Error::Script(text.to_owned()));
        }
        Ok(result.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    /// Goes back in the page's history, as its own script does. The page may
    /// be gone before it has answered, which is what was asked for: wait next
    /// for something that only the page gone back to has.
    ///
    /// # Errors
    ///
    /// The browser did not take the step.
    pub fn back(&self) -> Result<()> {
        self.leave("history.back()")
    }

    /// As [`Page::back`], forward.
    ///
    /// # Errors
    ///
    /// The browser did not take the step.
    pub fn forward(&self) -> Result<()> {
        self.leave("history.forward()")
    }

    /// Evaluates `expression`, which the page may be left by.
    /// Safari's driver does not say whether it had run by then: one it never ran
    /// passes here too, so wait afterwards for what only the other page has.
    fn leave(&self, expression: &str) -> Result<()> {
        match self.eval(expression) {
            Err(Error::Protocol(error)) if error.contains(NAVIGATED) => Ok(()),
            answer => answer.map(drop),
        }
    }

    /// Waits until `expression` is truthy. The page may load another one
    /// meanwhile: what was being evaluated in the page that went is asked
    /// again in the one that came. While that one has no root element yet,
    /// `expression` is not evaluated, so it may ask `document.documentElement`.
    ///
    /// # Errors
    ///
    /// It was not within `timeout`, or it threw.
    pub fn wait_until(&self, expression: &str, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        // Still one expression, as a WebDriver server wants it.
        let asked = format!("document.documentElement && ({expression}\n)");
        loop {
            let value = match self.eval(&asked) {
                Err(Error::Protocol(error)) if error.contains(NAVIGATED) => Value::Null,
                answer => answer?,
            };
            let truthy = match &value {
                Value::Null => false,
                Value::Bool(value) => *value,
                Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
                Value::String(text) => !text.is_empty(),
                _ => true,
            };
            if truthy {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(Error::Timeout(expression.to_owned()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The outer HTML of the first element matching `selector`.
    ///
    /// # Errors
    ///
    /// No element matches.
    pub fn html(&self, selector: &str) -> Result<String> {
        let value = self.eval(&format!(
            "(() => {{ const e = document.querySelector({}); return e ? e.outerHTML : null; }})()",
            json!(selector)
        ))?;
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Script(format!("no element matches {selector}")))
    }

    /// The center of the first element matching `selector`, scrolled into
    /// view, in viewport coordinates.
    ///
    /// # Errors
    ///
    /// No element matches.
    pub fn center(&self, selector: &str) -> Result<(f64, f64)> {
        let value = self.eval(&format!(
            "(() => {{ const e = document.querySelector({}); if (!e) return null; e.scrollIntoView({{block: 'center'}}); \
             const r = e.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }})()",
            json!(selector)
        ))?;
        match (value.get(0).and_then(Value::as_f64), value.get(1).and_then(Value::as_f64)) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(Error::Script(format!("no element matches {selector}"))),
        }
    }

    /// Clicks the center of the first element matching `selector` with the
    /// primary mouse button, through the browser's input pipeline.
    ///
    /// # Errors
    ///
    /// No element matches, or the browser refused the input.
    pub fn click(&self, selector: &str) -> Result<()> {
        let (x, y) = self.center(selector)?;
        self.mouse("mouseMoved", x, y, 0)?;
        self.mouse("mousePressed", x, y, 1)?;
        self.mouse("mouseReleased", x, y, 1)?;
        Ok(())
    }

    /// Dispatches one mouse event at `(x, y)`.
    ///
    /// # Errors
    ///
    /// The browser refused it.
    pub fn mouse(&self, kind: &str, x: f64, y: f64, clicks: u8) -> Result<()> {
        let button = if kind == "mouseMoved" && clicks == 0 { "none" } else { "left" };
        self.call(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": u8::from(kind == "mousePressed"), "clickCount": clicks }),
        )?;
        Ok(())
    }

    /// Focuses the first element matching `selector`.
    ///
    /// # Errors
    ///
    /// No element matches.
    pub fn focus(&self, selector: &str) -> Result<()> {
        let found = self.eval(&format!(
            "(() => {{ const e = document.querySelector({}); if (!e) return false; e.focus(); return true; }})()",
            json!(selector)
        ))?;
        if found == Value::Bool(true) {
            Ok(())
        } else {
            Err(Error::Script(format!("no element matches {selector}")))
        }
    }

    /// Types `text` into the focused element as the browser's own text
    /// input would.
    ///
    /// # Errors
    ///
    /// The browser refused it.
    pub fn type_text(&self, text: &str) -> Result<()> {
        for character in text.chars() {
            self.call("Input.insertText", json!({ "text": character.to_string() }))?;
        }
        Ok(())
    }

    /// Presses and releases `key` (`"Tab"`, `"Enter"`, `"ArrowDown"`, or a
    /// character).
    ///
    /// # Errors
    ///
    /// The browser refused it.
    pub fn press(&self, key: &str) -> Result<()> {
        self.press_with(key, 0)
    }

    /// Presses `key` with modifiers (1 Alt, 2 Control, 4 Meta, 8 Shift).
    ///
    /// # Errors
    ///
    /// The browser refused it.
    pub fn press_with(&self, key: &str, modifiers: u8) -> Result<()> {
        let (code, name) = key_code(key);
        let (key_name, text) = if code == 0 {
            (key.to_owned(), key.to_owned())
        } else {
            (name.to_owned(), String::new())
        };
        let text = if key == "Enter" { "\r".to_owned() } else { text };
        let mut down = json!({ "type": "keyDown", "key": key_name, "code": name, "windowsVirtualKeyCode": code, "modifiers": modifiers });
        if !text.is_empty() {
            down["text"] = json!(text);
        }
        self.call("Input.dispatchKeyEvent", down)?;
        self.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key_name, "code": name, "windowsVirtualKeyCode": code, "modifiers": modifiers }),
        )?;
        Ok(())
    }

    /// The browser's accessibility tree for the page, in document order.
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn accessibility_tree(&self) -> Result<Vec<AxNode>> {
        self.call("Accessibility.enable", json!({}))?;
        let tree = self.call("Accessibility.getFullAXTree", json!({}))?;
        let text = |value: Option<&Value>| {
            value.and_then(|value| value.get("value")).map_or_else(String::new, |value| match value
            {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
        };
        Ok(tree["nodes"]
            .as_array()
            .map(|nodes| {
                nodes
                    .iter()
                    .map(|node| AxNode {
                        role: text(node.get("role")),
                        name: text(node.get("name")),
                        ignored: node.get("ignored").and_then(Value::as_bool).unwrap_or(false),
                        properties: node
                            .get("properties")
                            .and_then(Value::as_array)
                            .map(|properties| {
                                properties
                                    .iter()
                                    .map(|property| {
                                        (
                                            property["name"]
                                                .as_str()
                                                .unwrap_or_default()
                                                .to_owned(),
                                            text(property.get("value")),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// The first unignored accessibility node with `role` and `name`.
    ///
    /// # Errors
    ///
    /// None matches; the error lists what the tree has.
    pub fn find_accessible(&self, role: &str, name: &str) -> Result<AxNode> {
        let tree = self.accessibility_tree()?;
        tree.iter()
            .find(|node| !node.ignored && node.role == role && node.name == name)
            .cloned()
            .ok_or_else(|| {
                let seen: Vec<String> = tree
                    .iter()
                    .filter(|node| !node.ignored && !node.name.is_empty())
                    .map(|node| format!("{} {:?}", node.role, node.name))
                    .collect();
                Error::Script(format!(
                    "no {role} named {name:?}; the tree has: {}",
                    seen.join(", ")
                ))
            })
    }

    /// Messages the page logged to its console, exceptions it threw, and
    /// what the browser itself reported about the page (a blocked script or
    /// style under the page's Content Security Policy, a failed load), since
    /// the last call — and, if any unread event was dropped to keep the
    /// queue bounded, a line saying how many.
    ///
    /// Always empty where the browser is driven over WebDriver, which tells
    /// of no event: that a line is missing there proves nothing.
    #[must_use]
    pub fn console(&self) -> Vec<String> {
        let mut messages: Vec<String> = self
            .take_events("Runtime.consoleAPICalled")
            .iter()
            .map(|event| {
                let kind = event.pointer("/params/type").and_then(Value::as_str).unwrap_or("log");
                let args: Vec<String> = event
                    .pointer("/params/args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .map(|arg| {
                                arg.get("value").map_or_else(
                                    || {
                                        arg.get("description")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .to_owned()
                                    },
                                    |value| {
                                        value
                                            .as_str()
                                            .map_or_else(|| value.to_string(), str::to_owned)
                                    },
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                format!("{kind}: {}", args.join(" "))
            })
            .collect();
        messages.extend(self.take_events("Runtime.exceptionThrown").iter().map(|event| {
            let text = event
                .pointer("/params/exceptionDetails/exception/description")
                .or_else(|| event.pointer("/params/exceptionDetails/text"))
                .and_then(Value::as_str)
                .unwrap_or("an exception");
            format!("exception: {text}")
        }));
        messages.extend(self.take_events("Log.entryAdded").iter().map(|event| {
            let level = event.pointer("/params/entry/level").and_then(Value::as_str);
            let text = event.pointer("/params/entry/text").and_then(Value::as_str);
            // What did not load, which the text leaves out.
            let of = event.pointer("/params/entry/url").and_then(Value::as_str);
            let of = of.map(|url| format!(" ({url})")).unwrap_or_default();
            format!("{}: {}{of}", level.unwrap_or("log"), text.unwrap_or_default())
        }));
        let dropped = std::mem::take(
            &mut self.connection.lock().unwrap_or_else(PoisonError::into_inner).dropped,
        );
        if dropped > 0 {
            messages.push(format!("dropped: {dropped} DevTools events nobody read"));
        }
        messages
    }

    /// Emulates the network as offline (or not).
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn set_offline(&self, offline: bool) -> Result<()> {
        self.call("Network.emulateNetworkConditions", network(offline))?;
        Ok(())
    }

    /// Emulates the network as offline (or not) for this page and for the
    /// service workers of its origin — whose requests a page's own
    /// emulation does not reach: those that run now, and any that starts
    /// before the next call. Going online, the workers go first, so the
    /// page's `online` event finds them able to reach the network.
    ///
    /// The browser's own workers (an extension's, which it starts and stops
    /// as it likes) are left alone.
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn set_offline_everywhere(&self, offline: bool) -> Result<()> {
        if offline {
            self.set_offline(true)?;
            let origin = self.eval("location.origin")?;
            let origin = format!("{}/", origin.as_str().unwrap_or_default());
            self.set_workers_offline(Some(origin))
        } else {
            self.set_workers_offline(None)?;
            self.set_offline(false)
        }
    }

    /// Takes the network from the service workers of `origin`, or gives it
    /// back to those this page took it from.
    fn set_workers_offline(&self, origin: Option<String>) -> Result<()> {
        let mut connection = self.connection.lock().unwrap_or_else(PoisonError::into_inner);
        match origin {
            Some(origin) => connection.offline.insert(self.session.clone(), origin),
            None => connection.offline.remove(&self.session),
        };
        connection.attach_to_workers()
    }

    /// Slows the CPU by `rate` (4 is the conventional low-end profile) and
    /// the network to `latency_ms` and `kbps` (`None`: unthrottled).
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn throttle(&self, rate: f64, network: Option<(u32, u32)>) -> Result<()> {
        self.call("Emulation.setCPUThrottlingRate", json!({ "rate": rate }))?;
        if let Some((latency, kbps)) = network {
            let bytes = f64::from(kbps) * 1024.0 / 8.0;
            self.call(
                "Network.emulateNetworkConditions",
                json!({ "offline": false, "latency": latency, "downloadThroughput": bytes, "uploadThroughput": bytes }),
            )?;
        }
        Ok(())
    }

    /// Turns script execution off (or back on) for this page: what a
    /// progressive-enhancement test browses with.
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn set_script_enabled(&self, enabled: bool) -> Result<()> {
        self.call("Emulation.setScriptExecutionDisabled", json!({ "value": !enabled }))?;
        Ok(())
    }

    /// Emulates `prefers-color-scheme` (`"dark"`, `"light"`) and a viewport
    /// width.
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn emulate(&self, scheme: Option<&str>, width: Option<u32>) -> Result<()> {
        if let Some(scheme) = scheme {
            self.call(
                "Emulation.setEmulatedMedia",
                json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] }),
            )?;
        }
        if let Some(width) = width {
            self.call(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": width, "height": 800, "deviceScaleFactor": 1, "mobile": false }),
            )?;
        }
        Ok(())
    }

    /// Grants the page's origin `permissions` (`"clipboardReadWrite"`, …).
    ///
    /// # Errors
    ///
    /// The browser refused.
    pub fn grant(&self, origin: &str, permissions: &[&str]) -> Result<()> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner).call(
            None,
            "Browser.grantPermissions",
            &json!({ "origin": origin, "permissions": permissions }),
        )?;
        Ok(())
    }
}

/// A fixed response a [`StaticServer`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status.
    pub status: u16,
    /// Its headers.
    pub headers: Vec<(String, String)>,
    /// Its body.
    pub body: Vec<u8>,
}

impl Response {
    /// `200` with `content_type` and `body`.
    #[must_use]
    pub fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        }
    }

    /// With another header.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

type Routes = Arc<Mutex<HashMap<String, Answer>>>;

/// What a [`StaticServer`] sends for a path.
#[derive(Debug, Clone)]
enum Answer {
    Response(Response),
    Raw(Vec<u8>),
}

/// Serves fixed responses on a loopback port until dropped.
#[derive(Debug)]
pub struct StaticServer {
    port: u16,
    routes: Routes,
}

impl StaticServer {
    /// Starts serving (nothing yet: every path is `404`).
    ///
    /// # Errors
    ///
    /// No loopback port could be bound.
    pub fn start() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let routes: Routes = Arc::default();
        let served = Arc::clone(&routes);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let routes = Arc::clone(&served);
                std::thread::spawn(move || serve(stream, &routes));
            }
        });
        Ok(Self { port, routes })
    }

    /// Answers `path` (with or without a query) with `response`.
    pub fn set(&self, path: &str, response: Response) {
        self.answer(path, Answer::Response(response));
    }

    /// Answers `path` with `answer`, head and body as they are, and closes
    /// the connection: also what no server should send.
    pub fn set_raw(&self, path: &str, answer: impl Into<Vec<u8>>) {
        self.answer(path, Answer::Raw(answer.into()));
    }

    fn answer(&self, path: &str, answer: Answer) {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_owned(), answer);
    }

    /// `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The URL of `path`.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin())
    }
}

/// The longest request line or header line [`StaticServer`] reads.
const MAX_LINE: u64 = 8 * 1024;
/// The most header lines it reads in one request.
const MAX_HEADERS: usize = 100;
/// The largest request body it reads.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// One line of at most [`MAX_LINE`] bytes, without its line break; `None`
/// at the end of the stream, `Err` for a line that is too long (L4-F14).
fn bounded_line(reader: &mut impl BufRead) -> std::result::Result<Option<String>, ()> {
    let mut line = String::new();
    match reader.take(MAX_LINE + 1).read_line(&mut line) {
        Ok(0) | Err(_) => Ok(None),
        Ok(_) if !line.ends_with('\n') => Err(()),
        Ok(_) => Ok(Some(line.trim_end().to_owned())),
    }
}

/// What a request's head says about its body: its length, or the status to
/// refuse it with.
fn body_length(headers: &[String]) -> std::result::Result<usize, u16> {
    let mut length = 0;
    for line in headers {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().map_err(|_| 400_u16)?;
        }
    }
    if length > MAX_BODY {
        return Err(413);
    }
    Ok(length)
}

/// Discards the outcome of a step whose failure changes nothing: killing a
/// child that may have exited, reaping it, removing a stray profile, or
/// answering a connection that is closed either way.
fn best_effort<T>(_outcome: std::io::Result<T>) {}

/// How long the profile of a browser that did not say that it closes has to
/// stay away: its WebDriver server is killed over it, and as it goes it makes
/// the folder anew for its last reports.
const STAYS_AWAY: Duration = Duration::from_secs(2);

/// Removes a profile with `remove`, again until it has been gone for `away` or
/// `limit` is over: a browser whose WebDriver server was killed goes a moment
/// later, and a file it writes meanwhile leaves the folder in place.
fn gone(
    limit: Duration,
    away: Duration,
    mut remove: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let deadline = Instant::now() + limit;
    let mut since = None;
    loop {
        let removed = match remove() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                since = since.or_else(|| Some(Instant::now()));
                Ok(())
            }
            Ok(()) => {
                since = Some(Instant::now());
                Ok(())
            }
            Err(error) => {
                since = None;
                Err(error)
            }
        };
        if since.is_some_and(|since| since.elapsed() >= away) || Instant::now() >= deadline {
            return removed;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Answers `status` and ends the connection. What the client is still
/// sending is read away first, up to a limit: Windows resets a connection
/// closed with some of it unread, and the client may lose the answer.
fn refuse(stream: &mut TcpStream, status: u16) {
    const UNREAD: u64 = 1024 * 1024;
    best_effort(write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    ));
    best_effort(stream.shutdown(Shutdown::Write));
    best_effort(stream.set_read_timeout(Some(Duration::from_secs(1))));
    best_effort(std::io::copy(&mut stream.take(UNREAD), &mut std::io::sink()));
}

fn serve(stream: TcpStream, routes: &Routes) {
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);
    let mut writer = stream;
    loop {
        let request_line = match bounded_line(&mut reader) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(()) => return refuse(&mut writer, 414),
        };
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let target = parts.next().unwrap_or("/").to_owned();
        let mut headers = Vec::new();
        loop {
            let line = match bounded_line(&mut reader) {
                Ok(Some(line)) => line,
                Ok(None) => return,
                Err(()) => return refuse(&mut writer, 431),
            };
            if line.is_empty() {
                break;
            }
            if headers.len() == MAX_HEADERS {
                return refuse(&mut writer, 431);
            }
            headers.push(line);
        }
        let length = match body_length(&headers) {
            Ok(length) => length,
            Err(status) => return refuse(&mut writer, status),
        };
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let path = target.split('?').next().unwrap_or("/");
        let answer = {
            let routes = routes.lock().unwrap_or_else(PoisonError::into_inner);
            routes.get(&target).or_else(|| routes.get(path)).cloned()
        }
        .unwrap_or_else(|| {
            Answer::Response(Response { status: 404, ..Response::ok("text/plain", "not found") })
        });
        let response = match answer {
            Answer::Response(response) => response,
            Answer::Raw(bytes) => return best_effort(writer.write_all(&bytes)),
        };
        let mut head = format!(
            "HTTP/1.1 {} X\r\ncontent-length: {}\r\n",
            response.status,
            response.body.len()
        );
        for (name, value) in &response.headers {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(head, "{name}: {value}\r\n");
        }
        head.push_str("\r\n");
        if writer.write_all(head.as_bytes()).is_err() {
            return;
        }
        if method != "HEAD" && writer.write_all(&response.body).is_err() {
            return;
        }
    }
}

/// The cargo that runs this test, [`for_another_target`].
#[must_use]
pub fn cargo_for_another_target() -> std::process::Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cargo = std::process::Command::new(cargo);
    for_another_target(&mut cargo);
    cargo
}

/// Has `command` build for a target other than this machine's. A sanitizer
/// and the coverage of the run are for this machine's code: `wasm32-*` has
/// neither, and nothing would build there with them.
pub fn for_another_target(command: &mut std::process::Command) {
    let run = |name: &str| std::env::var_os(name);
    for name in not_for_another_target(run("RUSTFLAGS").as_deref(), run("CARGO_LLVM_COV").is_some())
    {
        command.env_remove(name);
    }
}

/// The variables that hold a sanitizer's or the coverage's flags, where the
/// run has either.
fn not_for_another_target(
    flags: Option<&std::ffi::OsStr>,
    coverage: bool,
) -> &'static [&'static str] {
    let sanitized = flags.is_some_and(|flags| flags.to_string_lossy().contains("sanitizer"));
    if sanitized || coverage {
        &["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"]
    } else {
        &[]
    }
}

/// Whether the toolchain builds for `wasm32-unknown-unknown`, which `test`
/// needs beside a browser. Where it does not, says that `test` is skipped.
/// Ask before the build, whose every failure is then the test's.
///
/// # Panics
///
/// The target is missing and `RUSTNATIVE_BROWSER_REQUIRED` is set, or there
/// is no `rustc`.
#[must_use]
pub fn wasm_target_or_skip(test: &str) -> bool {
    let output = std::process::Command::new("rustc")
        .args(["--print", "target-libdir", "--target", WASM_TARGET])
        .output();
    let named = output.as_ref().is_ok_and(|output| output.status.success());
    assert!(named, "{test}: rustc does not say where {WASM_TARGET} is: {output:?}");
    let folder = output.map(|output| output.stdout).unwrap_or_default();
    let installed = Path::new(String::from_utf8_lossy(&folder).trim()).is_dir();
    if wasm_may_skip(test, installed, std::env::var_os("RUSTNATIVE_BROWSER_REQUIRED").is_some()) {
        let add = format!("rustup target add {WASM_TARGET}");
        skipped(test, &format!("the target {WASM_TARGET} is not installed ({add})"));
        return false;
    }
    true
}

const WASM_TARGET: &str = "wasm32-unknown-unknown";

/// Whether `test` may be skipped. It says nothing itself: the gate takes
/// each line of a skip for a test that did not run.
fn wasm_may_skip(test: &str, installed: bool, required: bool) -> bool {
    assert!(
        installed || !required,
        "{test}: a browser is required (RUSTNATIVE_BROWSER_REQUIRED), and so is the target {WASM_TARGET}"
    );
    !installed
}

/// Launches a browser for a test, or prints why the test is skipped and
/// returns `None`.
///
/// # Panics
///
/// A browser was found but would not start: a broken installation is a
/// failure, not a skip. Also as [`Browser::launch`]: a required browser
/// that is missing.
#[must_use]
#[allow(clippy::panic, reason = "a test helper: a browser that will not start fails the test")]
pub fn browser_or_skip(test: &str) -> Option<Browser> {
    match Browser::launch() {
        Ok(Some(browser)) => Some(browser),
        Ok(None) => {
            // `launch` already failed if the browser tests are required.
            skipped(test, "no Chromium-family browser (set RUSTNATIVE_BROWSER)");
            None
        }
        Err(error) => panic!("{test}: the browser did not start: {error}"),
    }
}

/// [`browser_or_skip`] for a test that also needs `needs`: `DevTools`
/// commands and events, or switches (`--…`) it starts Chromium with. Where
/// Firefox or Safari is driven over WebDriver and lacks one, the test is
/// skipped by name; what fails there for any other reason still fails.
///
/// # Panics
///
/// As [`browser_or_skip`].
#[must_use]
pub fn browser_with_or_skip(test: &str, needs: &[&str]) -> Option<Browser> {
    let driven = find_browser().and_then(|executable| webdriver::browser_of(&executable));
    if let Some((browser, lacking)) = lacks(driven, needs) {
        skipped(test, &format!("{browser}'s driver has no {lacking}"));
        return None;
    }
    browser_or_skip(test)
}

/// In Safari, runs the test `name` of this program again as `rustnative dev`
/// runs an application, and says that it did: Safari keeps no `__Host-`
/// cookie over `http://localhost`, so a page had no forgery token and its
/// calls were refused, and nobody was signed in. In a development run the two
/// cookies are called something else. The other browsers go on with the names
/// a visitor's has.
///
/// # Panics
///
/// The test failed there, or there is none of that name.
#[must_use]
pub fn ran_as_a_development_run_in_safari(name: &str) -> bool {
    const DEV: &str = "RUSTNATIVE_DEV";
    let driven = find_browser().and_then(|executable| webdriver::browser_of(&executable));
    if driven != Some("safari") || std::env::var_os(DEV).is_some() {
        return false;
    }
    let again = std::env::current_exe().and_then(|program| {
        Command::new(program).args([name, "--exact", "--nocapture"]).env(DEV, "1").output()
    });
    let (passed, said) = match again {
        Ok(output) => {
            let said = [output.stdout, output.stderr].concat();
            (output.status.success(), String::from_utf8_lossy(&said).into_owned())
        }
        Err(error) => (false, error.to_string()),
    };
    assert!(passed, "in a development run: {said}");
    assert!(said.contains("1 passed"), "no such test: {said}");
    true
}

/// What of `needs` the WebDriver server of `driven` does not give.
fn lacks<'a>(driven: Option<&'a str>, needs: &[&str]) -> Option<(&'a str, String)> {
    let browser = driven?;
    let lacking: Vec<_> = needs.iter().copied().filter(|need| !webdriver::serves(need)).collect();
    (!lacking.is_empty()).then(|| (browser, lacking.join(", ")))
}

/// Says that `test` was skipped, also in a run that shows no output of the
/// tests that pass, as `cargo test` does: once, however often it is called.
pub fn skipped(test: &str, reason: &str) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    // At once: the test harness writes between the pieces of a `writeln!`, and
    // the gate finds only a whole line.
    let line = format!("\nskipped {test}: {reason}\n");
    if SAID.lock().unwrap_or_else(PoisonError::into_inner).insert(line.clone()) {
        best_effort(std::io::stderr().write_all(line.as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{Read as _, Write as _};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tungstenite::Message;

    use super::{
        Browser, Connection, Error, Reaper, StaticServer, Transport, best_effort, browser_in,
        deadline_after, devtools, gone, hard_limit, lacks, named, node_in, not_for_another_target,
        push_bounded, wasm_may_skip,
    };

    const WORKER: &str = "the service worker http://host/sw.js";

    #[test]
    fn a_profile_still_written_to_is_removed_once_the_browser_has_gone() {
        let still = || std::io::Error::from(std::io::ErrorKind::DirectoryNotEmpty);
        let at_once = Duration::ZERO;
        let mut writes = 2;
        let removed = gone(Duration::from_secs(60), at_once, || {
            if writes == 0 {
                return Ok(());
            }
            writes -= 1;
            Err(still())
        });
        removed.unwrap();
        assert_eq!(writes, 0);
        // Gone already is gone, and one that stays is not waited for for ever.
        let none = || Err(std::io::ErrorKind::NotFound.into());
        gone(Duration::from_secs(60), at_once, none).unwrap();
        let stays = gone(Duration::ZERO, at_once, || Err(still())).unwrap_err();
        assert_eq!(stays.kind(), std::io::ErrorKind::DirectoryNotEmpty);

        // One that the browser makes anew as it goes is removed again.
        let mut there = [true, false, true].into_iter();
        let mut removed = 0;
        gone(Duration::from_secs(60), Duration::from_secs(1), || {
            if there.next().unwrap_or(false) {
                removed += 1;
                return Ok(());
            }
            none()
        })
        .unwrap();
        assert_eq!(removed, 2);
        // And one that was away when the time was over is gone.
        gone(Duration::ZERO, Duration::from_secs(60), none).unwrap();
    }

    /// A connection to a pretended browser that says `answers` to each command
    /// and, where it `chats`, an event every 5 ms from the first command on,
    /// for a minute at most. Its one page is at `http://host/page`.
    fn pretended(chats: bool, answers: fn(&Value) -> Vec<Value>) -> Connection {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let Ok(mut socket) = tungstenite::accept(stream) else { return };
            while let Ok(Message::Text(command)) = socket.read() {
                for answer in answers(&serde_json::from_str(&command).unwrap()) {
                    socket.send(Message::Text(answer.to_string())).unwrap();
                }
                let end = Instant::now() + Duration::from_secs(60);
                while chats && Instant::now() < end {
                    let event = json!({ "method": "Page.chat", "sessionId": "page" });
                    if socket.send(Message::Text(event.to_string())).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        let socket = devtools(port, "/").unwrap();
        let mut connection = Connection::new(
            Transport::DevTools(Box::new(socket)),
            Arc::new(AtomicBool::new(false)),
        );
        connection.pages.insert("page".to_owned(), "http://host/page".to_owned());
        connection
    }

    /// Answers as Edge does where a service worker of the page's runs, and two
    /// of its own: it tells of them, then answers. The page's does not answer
    /// `Network.emulateNetworkConditions`; of Edge's, one refuses everything
    /// and one answers nothing.
    fn with_a_worker(command: &Value) -> Vec<Value> {
        let answer = json!({ "id": command["id"], "result": {} });
        if command["params"]["autoAttach"] == true {
            let attached = |session: &str, url: &str| {
                let info = json!({ "type": "service_worker", "url": url });
                json!({
                    "method": "Target.attachedToTarget",
                    "params": { "sessionId": session, "targetInfo": info },
                })
            };
            let own = attached("own", "chrome-extension://own/sw.js");
            let refusing = attached("refusing", "chrome-extension://refusing/sw.js");
            return vec![attached("worker", "http://host/sw.js"), refusing, own, answer];
        }
        if command["sessionId"] == "refusing" {
            return vec![json!({ "id": command["id"], "error": { "code": -32000 } })];
        }
        let silent = command["method"] == "Network.emulateNetworkConditions";
        if silent || command["sessionId"] == "own" { vec![] } else { vec![answer] }
    }

    // The limit was looked at only when nothing came for 50 ms, so beside a
    // page that talks on a wait lasted until the browser was killed.
    #[test]
    fn a_wait_ends_at_its_limit_while_events_keep_coming() {
        let mut connection = pretended(true, |_| vec![]);
        connection.call_timeout = Duration::from_secs(2);
        let page = "from the page http://host/page";
        match connection.call(Some("page"), "Runtime.evaluate", &json!({})) {
            Err(Error::Timeout(what)) => {
                assert_eq!(what, format!("an answer to Runtime.evaluate {page}"));
            }
            other => panic!("{other:?}"),
        }
        match connection.wait_event("page", "Page.loadEventFired", Duration::from_millis(300)) {
            Err(Error::Timeout(what)) => assert_eq!(what, format!("Page.loadEventFired {page}")),
            other => panic!("{other:?}"),
        }
        connection.drain();
        // It ended while the page still talked.
        assert!(connection.next_message(Instant::now() + super::CALL_TIMEOUT, "more").is_ok());
        assert!(connection.wait_event("page", "Page.chat", Duration::ZERO).is_ok());
    }

    // After a worker's last answer the wait went on until something else came,
    // and it was also for workers that no page took offline.
    #[test]
    fn the_last_answer_of_a_pages_service_worker_ends_the_wait() {
        let mut connection = pretended(false, |command| {
            if command["sessionId"] == "worker" {
                return vec![json!({ "id": command["id"], "result": {} })];
            }
            with_a_worker(command)
        });
        connection.offline.insert("page".to_owned(), "http://host/".to_owned());
        let begun = Instant::now();
        connection.attach_to_workers().unwrap();
        assert!(begun.elapsed() < super::CALL_TIMEOUT / 2, "it waited on");
        let left: Vec<_> = connection.told.values().map(|told| told.whom.as_str()).collect();
        assert_eq!(left, ["the service worker chrome-extension://own/sw.js"]);
    }

    // Edge answers a worker's session nothing more once the worker has stopped,
    // until it starts again: one the test had just stopped held the wait for
    // 30 seconds, about once in 30 runs on a busy machine.
    #[test]
    fn a_service_worker_that_stops_before_it_answers_is_attached_to_anew() {
        static ATTACHED: AtomicU64 = AtomicU64::new(0);
        let mut connection = pretended(false, |command| {
            let on = command["params"]["autoAttach"] == true;
            if on && ATTACHED.fetch_add(1, Ordering::Relaxed) > 0 {
                // It is attached to when it starts.
                return vec![json!({ "id": command["id"], "result": {} })];
            }
            if command["params"]["autoAttach"] == false {
                let gone = json!({ "sessionId": "worker" });
                let detached = json!({ "method": "Target.detachedFromTarget", "params": gone });
                return vec![detached, json!({ "id": command["id"], "result": {} })];
            }
            if command["method"] == "Network.emulateNetworkConditions" {
                return vec![json!({ "method": "Inspector.targetCrashed", "sessionId": "worker" })];
            }
            with_a_worker(command)
        });
        connection.call_timeout = Duration::from_secs(2);
        connection.offline.insert("page".to_owned(), "http://host/".to_owned());
        connection.attach_to_workers().unwrap();
        assert_eq!(ATTACHED.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_failed_step_names_its_command_and_who_it_was_for() {
        let mut connection = pretended(false, with_a_worker);
        connection.call_timeout = Duration::from_secs(2);
        connection.offline.insert("page".to_owned(), "http://host/".to_owned());
        match connection.attach_to_workers() {
            Err(Error::Timeout(what)) => assert_eq!(
                what,
                format!("an answer to Network.emulateNetworkConditions from {WORKER}")
            ),
            other => panic!("{other:?}"),
        }

        let denying = |command: &Value| {
            if command["sessionId"].is_null() {
                return with_a_worker(command);
            }
            vec![json!({ "id": command["id"], "error": { "code": -32000 } })]
        };
        let mut connection = pretended(false, denying);
        connection.offline.insert("page".to_owned(), "http://host/".to_owned());
        let refused = connection.attach_to_workers().unwrap_err().to_string();
        let error = "{\"code\":-32000}";
        assert_eq!(refused, format!("DevTools answered: Network.enable to {WORKER}: {error}"));
        let mut connection = pretended(false, denying);
        let refused = connection.call(Some("page"), "Page.enable", &json!({})).unwrap_err();
        let page = "Page.enable to the page http://host/page";
        assert_eq!(refused.to_string(), format!("DevTools answered: {page}: {error}"));

        // The page is at another address once the browser says so.
        let mut connection = pretended(false, |command| {
            let to = |frame: Value| {
                json!({
                    "method": "Page.frameNavigated", "sessionId": "page",
                    "params": { "frame": frame },
                })
            };
            vec![
                to(json!({ "url": "http://host/next" })),
                to(json!({ "url": "http://other/", "parentId": "outer" })),
                json!({ "id": command["id"], "result": {} }),
            ]
        });
        connection.call(Some("page"), "Page.navigate", &json!({})).unwrap();
        assert_eq!(connection.whom(Some("page")), "the page http://host/next");
        assert_eq!(connection.whom(None), "the browser");
        assert_eq!(named("the page", &"é".repeat(201)), format!("the page {}…", "é".repeat(200)));
    }

    #[test]
    #[should_panic(expected = "so is the target")]
    fn a_missing_target_fails_where_a_browser_is_required() {
        wasm_may_skip("a test", false, true);
    }

    #[test]
    fn a_missing_target_is_a_skip_where_none_is_required() {
        assert!(wasm_may_skip("a test", false, false));
        assert!(!wasm_may_skip("a test", true, true));
    }

    #[test]
    fn another_target_is_built_without_the_instruments_of_the_run() {
        let kept = not_for_another_target(Some("-D warnings".as_ref()), false);
        assert!(kept.is_empty(), "{kept:?}");
        let sanitized = not_for_another_target(Some("-Zsanitizer=thread".as_ref()), false);
        assert!(sanitized.contains(&"RUSTFLAGS"));
        assert!(not_for_another_target(None, true).contains(&"RUSTC_WRAPPER"));
    }

    #[test]
    fn a_test_is_skipped_only_for_what_a_webdriver_server_lacks() {
        let media = "Emulation.setEmulatedMedia";
        assert_eq!(lacks(None, &[media, "--switch"]), None, "Chromium has them all");
        assert_eq!(lacks(Some("safari"), &["Page.reload", "Runtime.evaluate"]), None);
        assert_eq!(
            lacks(Some("safari"), &["Page.reload", media, "--switch"]),
            Some(("safari", "Emulation.setEmulatedMedia, --switch".to_owned()))
        );
    }

    #[test]
    fn a_webdriver_server_is_started_with_no_switch() {
        let started = Browser::launch_with(Path::new("/nowhere/safaridriver"), &["--switch"]);
        assert!(started.err().unwrap().to_string().contains("--switch"));
    }

    // Firefox's first run in CI (31 December 2026): one test's browser did not
    // start, "connection reset by peer", and nothing said why.
    #[cfg(unix)]
    #[test]
    fn a_webdriver_server_that_does_not_start_is_quoted() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = std::env::temp_dir().join(format!("rustnative-driver-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let server = folder.join("geckodriver");
        let script = "#!/bin/sh\necho 'on its output'\necho 'no display' >&2\n";
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Browser::launch_with_limit(&server, &[], Some("60".into()));
        let said = started.err().unwrap().to_string();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(said.contains("timed out waiting for the WebDriver server"), "{said}");
        assert!(said.ends_with("the WebDriver server said:\non its output\nno display"), "{said}");
    }

    // Safari in CI (31 December 2026): in 2 of 77 tests its driver did not
    // start, or ended without an answer, and nothing said which.
    #[cfg(unix)]
    #[test]
    fn safari_is_started_once_more_and_its_driver_s_end_is_told() {
        use std::os::unix::fs::PermissionsExt as _;
        // In a program of its own, whose test passes and is heard all the same.
        const INSIDE: &str = "RUSTNATIVE_TEST_SAFARI_STARTS";
        if std::env::var_os(INSIDE).is_none() {
            let name = "tests::safari_is_started_once_more_and_its_driver_s_end_is_told";
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            let ran = again.args([name, "--exact"]).env(INSIDE, "1").output().unwrap();
            let said = String::from_utf8_lossy(&ran.stderr);
            let told = "\nbrowser: Safari is started once more: timed out waiting for the \
                        WebDriver server; it had ended (exit status: 3) and said nothing\n";
            assert_eq!(said.matches(told).count(), 1, "{said}");
            assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stdout));
            return;
        }
        let folder = std::env::temp_dir().join(format!("rustnative-safari-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (name, end, state, times) in [
            ("safaridriver", "exit 3", "it had ended (exit status: 3)", 2),
            ("geckodriver", "exec sleep 60", "it was still running at its hard time limit", 1),
        ] {
            let (server, starts) = (folder.join(name), folder.join(format!("{name}.starts")));
            let script = format!("#!/bin/sh\necho start >> '{}'\n{end}\n", starts.display());
            std::fs::write(&server, script).unwrap();
            std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
            let started = Browser::launch_with_limit(&server, &[], Some("5".into()));
            let said = started.err().unwrap().to_string();
            assert!(said.contains(state), "{name}: {said}");
            assert_eq!(
                std::fs::read_to_string(&starts).unwrap(),
                "start\n".repeat(times),
                "{name}"
            );
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Dropping the guard that owns a spawned browser kills the process and
    /// reaps it, on whatever path the launch left by (U38 re-review 1).
    #[test]
    fn dropping_the_reaper_kills_and_reaps_its_process() {
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("ping");
            command.args(["-n", "60", "127.0.0.1"]);
            command
        } else {
            let mut command = std::process::Command::new("sleep");
            command.arg("60");
            command
        };
        let child = command
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("a long-running process to own");
        let held = std::sync::Arc::new(std::sync::Mutex::new(child));
        let watched = std::sync::Arc::clone(&held);
        let started = std::time::Instant::now();
        drop(Reaper(held));
        let status = watched.lock().expect("the child").try_wait().expect("the child's status");
        assert!(status.is_some(), "the dropped guard left the process running");
        assert!(started.elapsed() < Duration::from_secs(30), "the guard waited for it to end");
    }

    /// What the server answers to `request`, up to its status line.
    fn status_for(request: &[u8]) -> String {
        let server = StaticServer::start().expect("a loopback port");
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port)).expect("connect");
        stream.set_read_timeout(Some(Duration::from_secs(10))).expect("a read timeout");
        // The server may close before it has read everything sent.
        best_effort(stream.write_all(request));
        let mut answer = String::new();
        best_effort(stream.read_to_string(&mut answer));
        answer.lines().next().unwrap_or_default().to_owned()
    }

    // L4-F14: a body length that is not a number was read as an empty body,
    // and the rest of the request as the next one.
    #[test]
    fn a_content_length_that_is_not_a_number_is_refused() {
        let status = status_for(b"POST /x HTTP/1.1\r\nContent-Length: ten\r\n\r\n0123456789");
        assert!(status.starts_with("HTTP/1.1 400"), "{status}");
    }

    // L4-F14: a header line with no end was read for as long as it came.
    #[test]
    fn an_endless_header_line_is_refused() {
        let mut request = b"GET /x HTTP/1.1\r\nX-Long: ".to_vec();
        request.extend(std::iter::repeat_n(b'a', 64 * 1024));
        assert!(status_for(&request).starts_with("HTTP/1.1 431"), "{}", status_for(&request));
    }

    #[test]
    fn a_well_formed_request_is_still_served() {
        assert!(status_for(b"GET /x HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
    }

    // L4-F14: unclaimed events grew without bound for a whole test.
    #[test]
    fn unread_events_are_bounded_and_counted() {
        let (mut events, mut dropped) = (VecDeque::new(), 0);
        for index in 0..5 {
            push_bounded(&mut events, &mut dropped, serde_json::json!(index), 3);
        }
        assert_eq!(events, [serde_json::json!(2), serde_json::json!(3), serde_json::json!(4)]);
        assert_eq!(dropped, 2);
    }

    #[test]
    fn the_hard_limit_is_read_in_seconds() {
        assert_eq!(hard_limit(None).ok(), Some(Duration::from_secs(600)));
        assert_eq!(hard_limit(Some("5".into())).ok(), Some(Duration::from_secs(5)));
    }

    #[test]
    fn a_hard_limit_that_is_not_a_number_fails() {
        let error = hard_limit(Some("soon".into())).err().map(|error| error.to_string());
        assert!(error.is_some_and(|error| error.contains("RUSTNATIVE_BROWSER_TIMEOUT")));
    }

    // U38 fix round 1 (review M2): the limit is checked before the browser
    // is spawned. On master, `launch_with` spawned first, so a missing
    // executable failed on spawning and a bad or huge limit then panicked
    // with a live browser; here the limit fails first, with nothing started.
    #[test]
    fn a_hard_limit_past_the_end_of_time_fails_before_anything_starts() {
        assert!(deadline_after(Duration::MAX).is_err());
        let launched = Browser::launch_with_limit(
            Path::new("no-such-browser.exe"),
            &[],
            Some(u64::MAX.to_string().into()),
        );
        let error = launched.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(error.contains("past the end of time"), "{error}");
    }

    // L11-F2/L4-F13: CI sets `RUSTNATIVE_BROWSER_REQUIRED` where a browser is
    // installed; every launch, not only `browser_or_skip`'s, then fails
    // instead of skipping when none is found.
    #[test]
    #[should_panic(expected = "a browser is required")]
    fn a_required_browser_that_is_missing_fails_instead_of_skipping() {
        let _ = browser_in(None, &[], true);
    }

    #[test]
    fn a_missing_browser_skips_when_not_required() {
        assert_eq!(browser_in(None, &[], false), None);
        let explicit = Some(std::ffi::OsString::from("browser-here"));
        assert_eq!(browser_in(explicit, &[], true), Some("browser-here".into()));
    }

    // L11-F2: CI sets `RUSTNATIVE_NODE_REQUIRED` so a runner image without
    // Node fails the translator's differential tests instead of skipping them.
    #[test]
    #[should_panic(expected = "Node.js is required")]
    fn a_required_node_that_is_missing_fails_instead_of_skipping() {
        let _ = node_in(None, Some(std::ffi::OsString::new()), true);
    }

    #[test]
    fn a_missing_node_skips_when_not_required() {
        assert_eq!(node_in(None, Some(std::ffi::OsString::new()), false), None);
        let explicit = Some(std::ffi::OsString::from("node-here"));
        assert_eq!(node_in(explicit, None, true), Some("node-here".into()));
    }
}
