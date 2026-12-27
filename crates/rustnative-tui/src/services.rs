//! The terminal's services (`PLAN.md` Milestone 38: "`Clipboard` only where
//! OSC 52 is available, `Notifications` only where the terminal implements
//! them").
//!
//! A terminal application's services are the terminal's, plus what the
//! operating system provides without a GUI toolkit:
//!
//! | Service | Realized by |
//! |---|---|
//! | clipboard | OSC 52 (write; read where the terminal answers), and always a copy kept in the process so copying and pasting inside the application works anywhere |
//! | notifications | OSC 9, 99, or 777 — whichever the terminal implements — and nothing elsewhere |
//! | URLs | the operating system's opener, in a local session only (over SSH it would open on the far machine) |
//! | persisted state | crash-safe files (`rustnative_core::services::FileStateStore`) under `$XDG_STATE_HOME/<id>/state` or `%LOCALAPPDATA%\<id>\state` |
//! | documents | files (`FileDocuments`) |
//!
//! Every write to the terminal goes through the loop ([`Channel`]): a
//! service queues its bytes and wakes the loop, which writes them between
//! frames, so nothing interleaves with a frame being written.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, Waker as TaskWaker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rustnative_core::{ClipboardService, ServiceError, Services, SystemService, UrlPolicy};

use crate::decode::base64_encode;
use crate::probe::{ClipboardSupport, NotificationProtocol, TerminalProfile};
use crate::term::Waker;
#[cfg(windows)]
use crate::term::shell_execute;

/// How long a clipboard read waits for the terminal to answer by default.
pub const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a clipboard read waits: `RUSTNATIVE_TUI_CLIPBOARD_MS`, or
/// [`CLIPBOARD_READ_TIMEOUT`].
fn clipboard_read_timeout() -> Duration {
    std::env::var("RUSTNATIVE_TUI_CLIPBOARD_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(CLIPBOARD_READ_TIMEOUT, Duration::from_millis)
}

#[derive(Debug, Default)]
#[allow(
    clippy::option_option,
    reason = "outer: whether the read has ended; inner: what the clipboard held"
)]
struct ReadSlot {
    result: Option<Option<String>>,
    waker: Option<TaskWaker>,
    deadline: Option<Instant>,
}

/// What the loop and the services share.
#[derive(Default)]
pub struct Channel {
    outbox: Mutex<Vec<u8>>,
    profile: Mutex<Option<TerminalProfile>>,
    waker: Mutex<Option<Waker>>,
    local: Mutex<Option<String>>,
    reads: Mutex<Vec<Arc<Mutex<ReadSlot>>>>,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel").field("queued", &self.outbox.lock().len()).finish_non_exhaustive()
    }
}

impl Channel {
    /// A channel with no terminal yet.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        *self.waker.lock() = Some(waker);
    }

    pub(crate) fn set_profile(&self, profile: TerminalProfile) {
        *self.profile.lock() = Some(profile);
    }

    fn profile(&self) -> Option<TerminalProfile> {
        self.profile.lock().clone()
    }

    fn send(&self, bytes: &[u8]) {
        self.outbox.lock().extend_from_slice(bytes);
        let waker = self.waker.lock().clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    /// Takes the bytes the services queued.
    pub(crate) fn take_outbox(&self) -> Vec<u8> {
        std::mem::take(&mut *self.outbox.lock())
    }

    /// The text copied last, inside the process.
    #[must_use]
    pub fn local_clipboard(&self) -> Option<String> {
        self.local.lock().clone()
    }

    pub(crate) fn set_local_clipboard(&self, text: &str) {
        *self.local.lock() = Some(text.to_owned());
    }

    /// Copies `text`: kept in the process, and sent with OSC 52 where the
    /// terminal takes it. Returns whether it reached the terminal.
    pub fn copy(&self, text: &str) -> bool {
        self.set_local_clipboard(text);
        let supported =
            self.profile().is_some_and(|profile| profile.clipboard != ClipboardSupport::None);
        if supported {
            self.send(format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes())).as_bytes());
        }
        supported
    }

    /// A clipboard reply arrived: every waiting read gets it. One that comes
    /// when nothing waits (after a read's deadline, and no field is
    /// `pasting`) is dropped: what was copied since is newer.
    pub(crate) fn clipboard_reply(&self, text: &str, pasting: bool) {
        let mut reads = self.reads.lock();
        if reads.is_empty() && !pasting {
            return;
        }
        self.set_local_clipboard(text);
        for slot in reads.drain(..) {
            let mut slot = slot.lock();
            slot.result = Some(Some(text.to_owned()));
            if let Some(waker) = slot.waker.take() {
                waker.wake();
            }
        }
    }

    /// Ends waiting reads whose deadline passed, with the in-process copy.
    pub(crate) fn expire_reads(&self, now: Instant) {
        let local = self.local_clipboard();
        self.reads.lock().retain(|slot| {
            let mut slot = slot.lock();
            if slot.deadline.is_some_and(|deadline| now >= deadline) {
                slot.result = Some(local.clone());
                if let Some(waker) = slot.waker.take() {
                    waker.wake();
                }
                false
            } else {
                true
            }
        });
    }

    /// Whether a clipboard read is waiting (the loop then wakes at its
    /// deadline).
    pub(crate) fn next_read_deadline(&self) -> Option<Instant> {
        self.reads.lock().iter().filter_map(|slot| slot.lock().deadline).min()
    }
}

struct ClipboardRead(Arc<Mutex<ReadSlot>>);

impl Future for ClipboardRead {
    type Output = Option<String>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock();
        if let Some(result) = slot.result.take() {
            Poll::Ready(result)
        } else {
            slot.waker = Some(context.waker().clone());
            Poll::Pending
        }
    }
}

/// The clipboard through OSC 52.
#[derive(Debug, Clone)]
pub struct Osc52Clipboard {
    channel: Arc<Channel>,
}

impl Osc52Clipboard {
    /// A clipboard over `channel`.
    #[must_use]
    pub const fn new(channel: Arc<Channel>) -> Self {
        Self { channel }
    }
}

#[async_trait::async_trait]
impl ClipboardService for Osc52Clipboard {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        let support =
            self.channel.profile().map_or(ClipboardSupport::None, |profile| profile.clipboard);
        if support == ClipboardSupport::None {
            return Ok(self.channel.local_clipboard());
        }
        let slot = Arc::new(Mutex::new(ReadSlot {
            deadline: Some(Instant::now() + clipboard_read_timeout()),
            ..ReadSlot::default()
        }));
        self.channel.reads.lock().push(Arc::clone(&slot));
        self.channel.send(b"\x1b]52;c;?\x07");
        Ok(ClipboardRead(slot).await)
    }

    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        if self.channel.copy(&value) {
            Ok(())
        } else {
            Err(ServiceError::new(
                "this terminal is not known to take OSC 52, so the text was kept only inside the application",
            ))
        }
    }
}

/// Notifications and URL launch for a terminal application.
#[derive(Debug, Clone)]
pub struct TerminalSystem {
    channel: Arc<Channel>,
    name: String,
    url_policy: UrlPolicy,
}

impl TerminalSystem {
    /// The system service over `channel`, posting notifications as `name`
    /// and opening the URLs [`UrlPolicy::default`] allows.
    #[must_use]
    pub fn new(channel: Arc<Channel>, name: impl Into<String>) -> Self {
        Self { channel, name: name.into(), url_policy: UrlPolicy::default() }
    }

    /// This service, opening the URLs `policy` allows.
    #[must_use]
    pub fn with_url_policy(mut self, policy: UrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }
}

/// `text` for a sequence that carries one line between `;`s (OSC 9 and 777):
/// line breaks and other control characters become spaces, and `;` a comma,
/// so what stood on either side of one stays two words.
fn one_line(text: &str) -> String {
    let lines: Vec<&str> =
        text.split(char::is_control).map(str::trim).filter(|line| !line.is_empty()).collect();
    lines.join(" ").replace(';', ",")
}

/// The most of a text one OSC 99 sequence carries, before it is encoded
/// (kitty's desktop notification protocol).
const OSC99_CHUNK: usize = 2_048;

/// `text` in pieces of at most [`OSC99_CHUNK`] bytes, none ending inside a
/// character.
fn osc99_chunks(mut text: &str) -> Vec<&str> {
    let mut chunks = Vec::new();
    while !text.is_empty() {
        let mut end = text.len().min(OSC99_CHUNK);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, rest) = text.split_at(end);
        chunks.push(chunk);
        text = rest;
    }
    chunks
}

/// OSC 99, title and body exactly as given: in base64, since a text sent
/// plain may hold no control character, a line break included. Each
/// notification has an identifier of its own, because the terminal shows a
/// second one under the same identifier in place of the first.
fn osc99(id: &str, title: &str, body: &str) -> String {
    let title = osc99_chunks(title).into_iter().map(|chunk| ("title", chunk));
    let body = osc99_chunks(body).into_iter().map(|chunk| ("body", chunk));
    let mut parts = title.chain(body).peekable();
    let mut out = String::new();
    while let Some((part, chunk)) = parts.next() {
        let done = if parts.peek().is_none() { "1" } else { "0" };
        let encoded = base64_encode(chunk.as_bytes());
        out.extend(["\x1b]99;i=", id, ":d=", done, ":e=1:p=", part, ";", &encoded, "\x1b\\"]);
    }
    out
}

/// An identifier no other notification has, from this process or another
/// one writing to the same terminal.
fn notification_id() -> String {
    static POSTED: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{:x}-{:x}", now.as_nanos(), POSTED.fetch_add(1, Ordering::Relaxed))
}

/// How URLs are opened from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlOpener {
    /// `ShellExecuteW` (Windows): the URL's registered handler, with no
    /// command interpreter in between.
    ShellExecute,
    /// A program given the URL as its one argument (`open`, `xdg-open`).
    Program(&'static str),
}

/// Whether URLs can be opened from here, and how. Never over SSH (it would
/// open on the far machine), and on Linux only with a desktop session.
#[must_use]
pub fn url_opener(remote: bool) -> Option<UrlOpener> {
    if remote {
        return None;
    }
    if cfg!(windows) {
        Some(UrlOpener::ShellExecute)
    } else if cfg!(target_os = "macos") {
        Some(UrlOpener::Program("open"))
    } else if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    {
        Some(UrlOpener::Program("xdg-open"))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn shell_execute(_url: &str) -> Result<(), ServiceError> {
    Err(ServiceError::new("ShellExecute is a Windows facility"))
}

fn launch(opener: UrlOpener, url: &str) -> Result<(), ServiceError> {
    match opener {
        UrlOpener::ShellExecute => shell_execute(url),
        UrlOpener::Program(program) => start(program, url, |wait| {
            std::thread::Builder::new().name("rustnative-opener".to_owned()).spawn(wait).map(drop)
        }),
    }
}

/// Starts `program` with `url`, and waits for it on a thread that `aside`
/// starts: a program nobody waits for stays in the process table as long as
/// this process runs, and an opener may be the browser itself.
///
/// Without that thread the URL is opened all the same, so it is no error of
/// the caller's, who would open it once more.
fn start(
    program: &str,
    url: &str,
    aside: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<(), ServiceError> {
    let mut child = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| ServiceError::new(format!("{program} could not be started: {error}")))?;
    let waiting = aside(Box::new(move || {
        if let Err(error) = child.wait() {
            rustnative_core::log::error(&format!("rustnative-tui: the URL opener: {error}"));
        }
    }));
    if let Err(error) = waiting {
        rustnative_core::log::error(&format!(
            "rustnative-tui: nothing waits for the URL opener, which was started: {error}"
        ));
    }
    Ok(())
}

impl TerminalSystem {
    /// Opens `url` with what `opener` finds (told whether the session is
    /// remote), through `launch`: a test launches no browser.
    fn open_with(
        &self,
        url: &str,
        opener: impl FnOnce(bool) -> Option<UrlOpener>,
        launch: impl FnOnce(UrlOpener, &str) -> Result<(), ServiceError>,
    ) -> Result<(), ServiceError> {
        let url = self.url_policy.check(url)?;
        let remote = self.channel.profile().is_some_and(|profile| profile.remote);
        let Some(opener) = opener(remote) else {
            return Err(ServiceError::new(if remote {
                "the session runs over SSH: a URL opened here would open on the far machine"
            } else {
                "there is no desktop session to open a URL in"
            }));
        };
        launch(opener, url)
    }
}

#[async_trait::async_trait]
impl SystemService for TerminalSystem {
    async fn open_url(&self, url: String) -> Result<(), ServiceError> {
        self.open_with(&url, url_opener, launch)
    }

    async fn notify(&self, title: String, body: String) -> Result<(), ServiceError> {
        let protocol = self.channel.profile().and_then(|profile| profile.notifications);
        let sequence = match protocol {
            Some(NotificationProtocol::Osc9) => {
                format!("\x1b]9;{}: {}\x07", one_line(&title), one_line(&body))
            }
            Some(NotificationProtocol::Osc777) => {
                format!("\x1b]777;notify;{};{}\x07", one_line(&title), one_line(&body))
            }
            Some(NotificationProtocol::Osc99) => osc99(&notification_id(), &title, &body),
            None => {
                return Err(ServiceError::new(format!(
                    "this terminal implements no notification sequence, so `{}` cannot notify here",
                    self.name
                )));
            }
        };
        self.channel.send(sequence.as_bytes());
        Ok(())
    }
}

/// Where application `app_id` keeps its state: `$XDG_STATE_HOME/<id>/state`
/// (`~/.local/state/<id>/state`) on Unix, `%LOCALAPPDATA%\<id>\state` on
/// Windows — the same folders the desktop backends use, so a binary that is
/// both a GUI and a terminal application keeps one state.
///
/// # Errors
///
/// `app_id` is not a reverse domain name
/// ([`rustnative_core::app_id::check`]), or no base folder is known.
pub fn state_directory(app_id: &str) -> Result<PathBuf, ServiceError> {
    let app_id = rustnative_core::app_id::checked(app_id)
        .map_err(|error| ServiceError::new(error.to_string()))?;
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
    };
    base.map(|base| base.join(app_id).join("state")).ok_or_else(|| {
        ServiceError::new("no folder for state: neither the state home nor the home folder is set")
    })
}

/// Every service a terminal application has, for `app_id`, over `channel`
/// (pass the same channel to `TuiPlatform::with_channel`).
///
/// # Errors
///
/// The state folder could not be created.
pub fn services(
    app_id: &str,
    display_name: &str,
    channel: &Arc<Channel>,
) -> Result<Services, ServiceError> {
    let store = rustnative_core::services::FileStateStore::in_directory(state_directory(app_id)?)?;
    Ok(without_store(display_name, channel).with_state_store(Arc::new(store)))
}

/// The services that need no folder.
fn without_store(display_name: &str, channel: &Arc<Channel>) -> Services {
    Services::default()
        .with_clipboard(Arc::new(Osc52Clipboard::new(Arc::clone(channel))))
        .with_system(Arc::new(TerminalSystem::new(Arc::clone(channel), display_name)))
        .with_documents(Arc::new(rustnative_core::services::FileDocuments))
        .with_locale_service(Arc::new(rustnative_core::i18n::CldrLocale::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::DetectInput;

    fn channel(
        clipboard: ClipboardSupport,
        notifications: Option<NotificationProtocol>,
    ) -> Arc<Channel> {
        let channel = Channel::new();
        let mut profile = TerminalProfile::from_environment(&DetectInput::default(), "test".into());
        profile.clipboard = clipboard;
        profile.notifications = notifications;
        channel.set_profile(profile);
        channel
    }

    #[test]
    fn copying_sends_osc_52_only_where_it_is_taken() {
        let supported = channel(ClipboardSupport::Write, None);
        assert!(supported.copy("hi"));
        assert_eq!(supported.take_outbox(), b"\x1b]52;c;aGk=\x07");
        let unsupported = channel(ClipboardSupport::None, None);
        assert!(!unsupported.copy("hi"));
        assert_eq!(unsupported.take_outbox(), b"");
        assert_eq!(unsupported.local_clipboard().as_deref(), Some("hi"), "still pasteable inside");
    }

    // L2-F15: a terminal application wrote `1,234.5` in every language.
    #[test]
    fn numbers_are_written_as_the_locale_does() {
        let services = without_store("App", &channel(ClipboardSupport::None, None));
        let german = rustnative_core::Locale::new("de");
        assert_eq!(services.locale_service().format_number(&german, 1234.5, 1), "1.234,5");
    }

    #[test]
    fn notifications_use_the_terminal_s_own_sequence() {
        let kitty = channel(ClipboardSupport::None, Some(NotificationProtocol::Osc777));
        let system = TerminalSystem::new(Arc::clone(&kitty), "App");
        let posted = futures_lite_block_on(system.notify("Done".into(), "it; worked".into()));
        assert!(posted.is_ok());
        assert_eq!(kitty.take_outbox(), b"\x1b]777;notify;Done;it, worked\x07");
        let none = channel(ClipboardSupport::None, None);
        assert!(
            futures_lite_block_on(TerminalSystem::new(none, "App").notify("a".into(), "b".into()))
                .is_err()
        );
    }

    #[test]
    fn a_long_notification_is_sent_in_pieces_a_terminal_takes() {
        let body = "✓".repeat(OSC99_CHUNK);
        let sent = osc99("a", "t", &body);
        let mut parts: Vec<&str> = sent.split_terminator("\x1b\\").collect();
        assert!(parts.len() > 3, "{}", parts.len());
        assert_eq!(parts.remove(0), "\x1b]99;i=a:d=0:e=1:p=title;dA==");
        let last = parts.len() - 1;
        let mut arrived = String::new();
        for (index, part) in parts.iter().enumerate() {
            let done = u8::from(index == last);
            let encoded = part.strip_prefix(&format!("\x1b]99;i=a:d={done}:e=1:p=body;")).unwrap();
            let piece = crate::decode::base64_decode(encoded).unwrap();
            assert!(piece.len() <= OSC99_CHUNK);
            arrived.push_str(std::str::from_utf8(&piece).expect("whole characters"));
        }
        assert_eq!(arrived, body);
    }

    #[test]
    fn a_read_ends_with_the_reply_or_the_local_copy() {
        let terminal = channel(ClipboardSupport::Write, None);
        terminal.set_local_clipboard("local");
        let clipboard = Osc52Clipboard::new(Arc::clone(&terminal));
        let mut read = Box::pin(clipboard.read_text());
        assert!(poll_once(read.as_mut()).is_none());
        assert_eq!(terminal.take_outbox(), b"\x1b]52;c;?\x07");
        terminal.clipboard_reply("from the terminal", false);
        assert_eq!(poll_once(read.as_mut()), Some(Ok(Some("from the terminal".to_owned()))));
        let mut read = Box::pin(clipboard.read_text());
        assert!(poll_once(read.as_mut()).is_none());
        terminal.expire_reads(Instant::now() + CLIPBOARD_READ_TIMEOUT * 2);
        assert_eq!(poll_once(read.as_mut()), Some(Ok(Some("from the terminal".to_owned()))));
        // The answer to that read, late: nothing waits for it, and what was
        // copied since is kept.
        terminal.set_local_clipboard("copied since");
        terminal.clipboard_reply("late", false);
        assert_eq!(terminal.local_clipboard().as_deref(), Some("copied since"));
        terminal.clipboard_reply("pasted", true);
        assert_eq!(terminal.local_clipboard().as_deref(), Some("pasted"), "a field waits");
    }

    #[test]
    fn a_url_the_policy_refuses_never_reaches_an_opener() {
        // Over SSH nothing is ever launched, so the error says which check
        // answered: the policy's, or the opener's.
        let remote = channel(ClipboardSupport::None, None);
        let mut profile = remote.profile().unwrap();
        profile.remote = true;
        remote.set_profile(profile);
        for refused in ["file:///etc/passwd", r"\\host\share\x", "mailt€x", "http😀"] {
            let system = TerminalSystem::new(Arc::clone(&remote), "App");
            let error = futures_lite_block_on(system.open_url(refused.into())).unwrap_err();
            assert!(!error.to_string().contains("SSH"), "{refused:?}: {error}");
        }
        let system = TerminalSystem::new(remote, "App")
            .with_url_policy(UrlPolicy::default().allow_scheme("notes").unwrap());
        let error = futures_lite_block_on(system.open_url("notes://items/7".into())).unwrap_err();
        assert!(error.to_string().contains("SSH"), "{error}");
    }

    // U45 review R14: only a refusal was tested, so an opener that was never
    // called would have passed.
    #[test]
    fn a_url_the_policy_allows_reaches_the_opener() {
        let system = TerminalSystem::new(channel(ClipboardSupport::None, None), "App");
        for (url, reaches) in [
            ("https://example.com/a?b=c&d", true),
            ("mailto:someone@example.com", true),
            ("file:///etc/passwd", false),
        ] {
            for opener in [UrlOpener::ShellExecute, UrlOpener::Program("xdg-open")] {
                let mut opened = Vec::new();
                let answer = system.open_with(
                    url,
                    |_| Some(opener),
                    |opener, url| {
                        opened.push((opener, url.to_owned()));
                        Ok(())
                    },
                );
                assert_eq!(answer.is_ok(), reaches, "{url}");
                let expected = reaches.then(|| (opener, url.to_owned()));
                assert_eq!(opened, Vec::from_iter(expected), "{url}");
            }
        }
        let failed = system.open_with(
            "https://example.com/",
            |_| Some(UrlOpener::ShellExecute),
            |_, _| Err(ServiceError::new("no handler")),
        );
        assert_eq!(failed, Err(ServiceError::new("no handler")), "its failure is the caller's");
    }

    // U51k review: nobody waited for the opener, so each URL left a dead
    // process behind for as long as the application ran.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_opener_that_ended_is_waited_for() {
        let mine = std::process::id().to_string();
        // Its parent and its command, of a process in `/proc`.
        let openers = || {
            std::fs::read_dir("/proc")
                .unwrap()
                .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path().join("stat")).ok())
                .filter(|stat| {
                    let Some((head, rest)) = stat.rsplit_once(") ") else { return false };
                    head.ends_with("(true") && rest.split(' ').nth(1) == Some(mine.as_str())
                })
                .count()
        };
        launch(UrlOpener::Program("true"), "https://example.com/").unwrap();
        let started = Instant::now();
        while openers() > 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "it was left behind");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // U51k: the URL was open and the caller was told it was not.
    #[test]
    fn an_opener_nothing_can_wait_for_was_started_all_the_same() {
        let no_thread = |_| Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        // A program there is on every host, and one there is on none.
        let this = std::env::current_exe().unwrap();
        let started = start(this.to_str().unwrap(), "--list", no_thread);
        assert!(started.is_ok(), "{started:?}");
        let mut asked = false;
        let missing = start("rustnative-no-such-opener", "--list", |_| {
            asked = true;
            Ok(())
        });
        assert!(missing.is_err() && !asked, "{missing:?}");
    }

    #[test]
    fn state_lives_where_the_desktop_backends_keep_it() {
        let path = state_directory("com.example.tui").unwrap();
        assert!(path.ends_with(std::path::Path::new("com.example.tui").join("state")));
        // L5-F1: what the host refuses, a direct call refuses too.
        for id in ["../escape", "notes", "con.example"] {
            assert!(state_directory(id).is_err(), "{id:?} must be refused");
        }
    }

    fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Option<F::Output> {
        let waker = TaskWaker::noop();
        match future.poll(&mut Context::from_waker(waker)) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    fn futures_lite_block_on<F: Future>(future: F) -> F::Output {
        let mut future = Box::pin(future);
        loop {
            if let Some(value) = poll_once(future.as_mut()) {
                return value;
            }
        }
    }
}
