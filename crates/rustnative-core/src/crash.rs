//! Crash capture (`PLAN.md` Milestone 51), portable: a panic produces a JSON
//! report — the message, the backtrace, the application and operating-system
//! versions, and the UI tree as it stood — in the application's crash
//! directory. `rustnative crash list` and `rustnative crash show <id>` read
//! them.
//!
//! Every backend shares this; a backend adds only what its host has beyond a
//! panic — the Windows backend writes a minidump beside each report
//! ([`set_dump_writer`]) and reports unhandled exceptions through
//! [`write_report`]. The tree at the moment of failure is the last one this
//! thread viewed ([`Application::view_for`](crate::Application::view_for)
//! keeps it while capture is on), as its structure alone: no text a
//! person typed or was shown ([`record_view`]).
//!
//! A view is kept as it is, which costs nothing per node, and turned into
//! data only when a report is written. Views belong to their thread, so
//! nothing is waited for: a report has no tree when the thread that failed
//! had viewed none, or when it failed while the tree's keys were being
//! changed. The report is on disk before its tree is read, so a tree that
//! cannot be read costs the tree and not the report. The host's dump comes
//! last, for the same reason.
//!
//! Reports are private and bounded: the directory is the user's own (never
//! the shared temporary directory; owner-only on Unix), an application id
//! must be a plain name, a contained panic is a marked, rate-limited
//! diagnostic rather than a crash, and the directory keeps the newest
//! [`KEPT_REPORTS`].
//!
//! # Migrating
//!
//! [`directory`] and [`directory_in`] return `Option<PathBuf>` (`None`
//! when there is no private directory, or the id is not a plain name);
//! [`install`] and [`install_in`] return why capture is not on, if it is
//! not; [`CrashReport`] has a
//! `contained` field (absent in older reports, which read as `false`).
//!
//! What [`set_dump_writer`] and [`write_report`] are given to write a dump
//! runs after the report is on disk, and its path is a temporary one: the
//! dump has another name once it is whole, which the report says.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::lock::Lock;

/// A crash report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashReport {
    /// Its id (also the dump's file name).
    pub id: String,
    /// When, seconds since the Unix epoch.
    pub time: u64,
    /// What happened: the panic message, or the host's exception code.
    pub message: String,
    /// The backtrace, symbolicated where symbols were available.
    pub backtrace: String,
    /// The application's version.
    pub app_version: String,
    /// The operating system and architecture.
    pub os: String,
    /// The UI tree when it failed (wire JSON), or `None` when it is
    /// missing: the thread that failed had viewed none, or it could not be
    /// read safely. An application's tree is written as its structure alone
    /// — every text is replaced ([`record_view`]).
    pub tree: Option<String>,
    /// The host's dump beside the report, when one was written.
    pub dump: Option<String>,
    /// Whether the panic was contained ([`crate::panic::catch`]) and the
    /// application kept running: a diagnostic, not a crash. Contained
    /// panics are reported at most once per [`CONTAINED_REPORT_INTERVAL`],
    /// without a dump.
    #[serde(default)]
    pub contained: bool,
}

/// How many reports a crash directory keeps; writing another removes the
/// oldest (and its dump).
pub const KEPT_REPORTS: usize = 32;

/// The shortest time between two reports of contained panics.
pub const CONTAINED_REPORT_INTERVAL: Duration = Duration::from_secs(60);

/// Where reports go, and when a contained one last did.
struct Capture {
    directory: PathBuf,
    version: String,
    sequence: AtomicU32,
    last_contained: Lock<Option<Instant>>,
}

static SETTINGS: OnceLock<Capture> = OnceLock::new();
static DUMP_WRITER: OnceLock<fn(&Path) -> bool> = OnceLock::new();

/// A report the hook prepared for a panic whose receiver decides whether
/// it was contained ([`crate::panic::catch_deferred`]): written by
/// [`settle_deferred`], once.
struct Deferred {
    /// The payload's message, which the receiver names it by.
    payload: String,
    message: String,
    backtrace: String,
}

/// The most deferred reports kept waiting; a panic whose receiver never
/// settles it (a cancelled task's) is dropped oldest first.
const DEFERRED_KEPT: usize = 16;

static DEFERRED: Lock<std::collections::VecDeque<Deferred>> =
    Lock::new(std::collections::VecDeque::new());

/// What this thread showed last.
#[allow(
    clippy::large_enum_variant,
    reason = "there is one for each thread, and a box would be allocated at every render"
)]
enum Shown {
    /// A tree given as data ([`record_tree`]).
    Tree(String),
    /// A view, sharing its nodes with the application's tree.
    View(crate::Node),
}

thread_local! {
    static LAST_SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

/// Keeps `shown` for a report. What it replaces is dropped after the
/// borrow, and at the thread's end nothing is kept.
fn keep(shown: Shown) {
    drop(LAST_SHOWN.try_with(|last| last.replace(Some(shown))));
}

/// What this thread showed last, as wire JSON. Runs in the panic hook,
/// where a second panic ends the process and a wait may never end: `None`
/// when it is being replaced, or its keys changed, at this very moment.
fn last_tree() -> Option<String> {
    LAST_SHOWN
        .try_with(|last| match last.try_borrow().ok()?.as_ref()? {
            Shown::Tree(tree) => Some(tree.clone()),
            Shown::View(view) => crate::identity::readable().then(|| structure(view))?,
        })
        .ok()?
}

/// The folder reports go to for application `id` on a desktop host: under
/// `%LOCALAPPDATA%` where it is set (Windows), else `$XDG_STATE_HOME` or
/// `~/.local/state` (Linux and other Unix desktops). `None` — capture
/// stays off — when none of those names an absolute directory: a shared
/// folder such as the temporary directory is never used (L6-F6); and when
/// `id` cannot name a folder ([`directory_in`]). A host without these
/// (Android) passes its own directory to [`install_in`].
#[must_use]
pub fn directory(id: &str) -> Option<PathBuf> {
    directory_in(&base_from(&crate::env::platform_os)?, id)
}

fn base_from(var: &dyn Fn(&'static str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |value: OsString| Some(PathBuf::from(value)).filter(|path| path.is_absolute());
    var("LOCALAPPDATA")
        .and_then(absolute)
        .or_else(|| var("XDG_STATE_HOME").and_then(absolute))
        .or_else(|| var("HOME").and_then(absolute).map(|home| home.join(".local").join("state")))
}

/// The folder reports go to for application `id` under `base`, or `None`
/// when `id` is not a plain name — empty, starting with a dot, containing
/// `..`, a separator, anything but ASCII letters, digits, `.`, `-` and
/// `_`, or a Windows device name such as `con` — so an id can never point
/// outside `base` (L6-F6).
#[must_use]
pub fn directory_in(base: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty()
        && !id.starts_with('.')
        && !id.contains("..")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !is_device_name(id);
    plain.then(|| base.join(id).join("crashes"))
}

/// Whether `name` is one Windows reads as a device (`con`, `nul`,
/// `com1`, …), with or without an extension: no file can have it there.
#[must_use]
pub fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_lowercase();
    let port = stem.strip_prefix("com").or_else(|| stem.strip_prefix("lpt"));
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        // Windows reads the superscript digits of Latin-1 as digits too.
        || port.is_some_and(|n| {
            matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
}

/// Turns crash capture on for application `id` at `version`, reporting to
/// [`directory`]`(id)`.
///
/// # Errors
///
/// As [`install_in`], and ([`std::io::ErrorKind::NotFound`]) there is no
/// such directory for `id`.
pub fn install(id: &str, version: &str) -> std::io::Result<()> {
    if installed() {
        return Ok(());
    }
    let directory = directory(id).ok_or_else(|| {
        let why = format!("no private crash directory for {id:?}");
        std::io::Error::new(std::io::ErrorKind::NotFound, why)
    })?;
    install_in(directory, version)
}

/// Turns crash capture on, reporting to `directory`. The first call wins;
/// the panic hook it installs chains to the one before it.
///
/// A panic is reported from the hook, before anything unwinds, so a build
/// with `panic = "abort"` is reported too. A contained panic
/// ([`crate::panic::is_contained`]) is reported as such, at most once per
/// [`CONTAINED_REPORT_INTERVAL`] and without a dump; the directory keeps
/// the newest [`KEPT_REPORTS`].
///
/// The directory is made here, readable by its owner alone. It is checked
/// again for each report: if it is no longer private then, no report is
/// written, and the error log says so. What a process left half-written there
/// (`*.tmp`) is removed here once it is an hour old.
///
/// # Errors
///
/// Capture is off: the directory cannot be made, or it is there and another
/// user owns it or can reach it ([`crate::fs::private_directory`]). The
/// rights of a directory that is there are left as they are. Never an error
/// once capture is on.
pub fn install_in(directory: PathBuf, version: &str) -> std::io::Result<()> {
    if installed() {
        return Ok(());
    }
    crate::fs::private_directory(&directory)?;
    // What a process that ended in the middle of a report left: half a dump,
    // or a report its tree was being put in.
    crate::fs::sweep_abandoned(&directory).unwrap_or_default();
    if SETTINGS.set(Capture::new(directory, version)).is_err() {
        return Ok(());
    }
    crate::panic::settle_with(settle_deferred);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let contained = crate::panic::is_contained();
        let payload = crate::scheduler::panic_message(info.payload());
        let location = info
            .location()
            .map(|location| format!(" at {}:{}", location.file(), location.line()))
            .unwrap_or_default();
        if crate::panic::is_deferred() {
            let deferred = Deferred {
                message: format!("panicked in a task: {payload}{location}"),
                payload,
                backtrace: std::backtrace::Backtrace::force_capture().to_string(),
            };
            let mut waiting = DEFERRED.lock();
            if waiting.len() == DEFERRED_KEPT {
                waiting.pop_front();
            }
            waiting.push_back(deferred);
        } else if let Some(capture) = SETTINGS.get() {
            let dump = DUMP_WRITER.get().copied().filter(|_| !contained);
            let message = match crate::panic::entry() {
                Some(entry) => format!("panicked in {entry}: {payload}{location}"),
                None => format!("panicked: {payload}{location}"),
            };
            let _ = capture.write(&message, contained, dump, None, last_tree);
        }
        previous(info);
    }));
    Ok(())
}

/// Whether crash capture is on.
#[must_use]
pub fn installed() -> bool {
    SETTINGS.get().is_some()
}

/// Gives every report of a panic that ends the application a host dump:
/// `writer` writes one at the path it is handed and says whether it did.
/// The report is on disk by then, and names the dump once that is whole;
/// what `writer` leaves at the path when it did not write one is removed.
/// It runs where the report is written, and that thread waits for it: the one
/// that panicked, in the panic hook, or for a task's panic the one that hears
/// of it. The first call wins.
pub fn set_dump_writer(writer: fn(&Path) -> bool) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the first call wins, as documented; a later writer is dropped"
    )]
    let _ = DUMP_WRITER.set(writer);
}

/// Keeps `tree` (wire JSON) as the tree to report if this thread crashes,
/// computing it only while capture is on, but then at once. It is written
/// as given; an application's view goes through [`record_view`].
pub fn record_tree(tree: impl FnOnce() -> String) {
    if installed() {
        keep(Shown::Tree(tree()));
    }
}

/// Keeps `view` as the tree to report if this thread crashes, while
/// capture is on: a clone, which shares every node, so what it costs does
/// not grow with the tree (L3-F30). It is held until this thread views
/// another, images and all.
///
/// The report gets it with every text in it replaced (L3-F5) — a text
/// input's value, a label, an accessible name — and every key hashed,
/// since applications key rows by their data (`contact-{email}`). What
/// stays is the structure: each node's kind and role, its key as a stable
/// hash (with the owning component's number, so siblings and owners still
/// line up), and the numbers of its layout. Every string is replaced
/// except the kind and role, rather than the known text fields, so a node
/// kind added later is private without anyone remembering to make it so.
pub fn record_view(view: &crate::Node) {
    if installed() {
        keep(Shown::View(view.clone()));
    }
}

/// `view`'s structure as wire JSON ([`record_view`]). One node at a time
/// and without recursion: the stack may be nearly used up where a panic is
/// reported.
fn structure(view: &crate::Node) -> Option<String> {
    let mut json = String::new();
    let mut open = Vec::new();
    let mut next = Some(view);
    while let Some(node) = next {
        let mut data = serde_json::to_value(crate::wire::WireNode::without_children(node)).ok()?;
        let container = data.as_object_mut()?.remove("children").is_some();
        redact(&mut data);
        let data = data.to_string();
        if container {
            json.push_str(data.strip_suffix('}')?);
            json.push_str(",\"children\":[");
            open.push(node.child_nodes().iter());
        } else {
            json.push_str(&data);
        }
        next = None;
        while let Some(children) = open.last_mut() {
            next = children.next();
            if next.is_some() {
                // Only a list just opened ends so; a node ends in `}`.
                if !json.ends_with('[') {
                    json.push(',');
                }
                break;
            }
            open.pop();
            json.push_str("]}");
        }
    }
    Some(json)
}

fn redact(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                match (name.as_str(), field) {
                    ("kind" | "role", serde_json::Value::String(_)) => {}
                    ("key", serde_json::Value::String(key)) => *key = hashed_key(key),
                    (_, field) => redact(field),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact),
        serde_json::Value::String(text) => "<redacted>".clone_into(text),
        _ => {}
    }
}

/// A wire key (`owner~local`, or `local`) with its local part replaced by
/// a stable hash (FNV-1a): equal keys stay equal, and nothing of the text
/// is left.
fn hashed_key(key: &str) -> String {
    let (owner, local) = key.split_once('~').unwrap_or(("", key));
    let hash = local.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    if owner.is_empty() { format!("#{hash:016x}") } else { format!("{owner}~#{hash:016x}") }
}

/// Writes a report of `message` now, as a failure that ends the
/// application, with a dump from `dump` when given, returning the report's
/// path — for a host's own failure path (an unhandled exception). `None`
/// when capture is off or the report cannot be written.
pub fn write_report(message: &str, dump: Option<impl FnOnce(&Path) -> bool>) -> Option<PathBuf> {
    SETTINGS.get()?.write(message, false, dump, None, last_tree)
}

/// [`write_report`] for a thread whose stack is used up: without what needs
/// one, the backtrace and the tree. It would fail again there, and leave
/// neither report nor dump.
#[doc(hidden)]
pub fn write_report_without_stack(
    message: &str,
    dump: Option<impl FnOnce(&Path) -> bool>,
) -> Option<PathBuf> {
    let none = "none: the stack was used up. A dump beside this report has the stack.";
    SETTINGS.get()?.write(message, false, dump, Some(none.to_owned()), || None)
}

/// Writes the report the hook prepared for a deferred panic whose payload
/// says `payload` — a task's, delivered to its component — now that its
/// receiver knows whether it is `contained`: a boundary or the backend's
/// panic policy kept the application running, or nothing did and it ends
/// the run (with the host's dump). One report per panic, either way
/// (L3-F6). Nothing when no report is waiting under that message.
///
/// Reports are matched by the payload's text, oldest first: two waiting
/// panics with the same message (every non-string payload reads alike) may
/// each be written with the other's backtrace.
pub(crate) fn settle_deferred(payload: &str, contained: bool) {
    let deferred = {
        let mut waiting = DEFERRED.lock();
        let found = waiting.iter().position(|deferred| deferred.payload == payload);
        found.and_then(|index| waiting.remove(index))
    };
    if let (Some(deferred), Some(capture)) = (deferred, SETTINGS.get()) {
        let dump = DUMP_WRITER.get().copied().filter(|_| !contained);
        let _ =
            capture.write(&deferred.message, contained, dump, Some(deferred.backtrace), last_tree);
    }
}

impl Capture {
    fn new(directory: PathBuf, version: &str) -> Self {
        Self {
            directory,
            version: version.to_owned(),
            sequence: AtomicU32::new(0),
            last_contained: Lock::new(None),
        }
    }

    /// Writes a report, then reads `tree` and puts it in, then the same with
    /// `dump`: whatever goes wrong while an application's tree is read or a
    /// dump is written, the report is there.
    fn write(
        &self,
        message: &str,
        contained: bool,
        dump: Option<impl FnOnce(&Path) -> bool>,
        backtrace: Option<String>,
        tree: impl FnOnce() -> Option<String>,
    ) -> Option<PathBuf> {
        if contained {
            let mut last = self.last_contained.lock();
            let now = Instant::now();
            if last.is_some_and(|last| now.duration_since(last) < CONTAINED_REPORT_INTERVAL) {
                return None;
            }
            *last = Some(now);
        }
        // One another user can reach would show them the report, and one they
        // own could plant what is written.
        if let Err(error) = crate::fs::private_directory(&self.directory) {
            crate::log::error(&format!("rustnative: a crash report was not written: {error}"));
            return None;
        }
        // A report that cannot be removed is logged by `prune` and kept
        // outside the limit.
        prune(&self.directory, KEPT_REPORTS - 1);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        // Unique within the process, so two reports in one second do not
        // overwrite each other; the time first and padded, so names sort
        // by age.
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let id = format!("{time:010}-{}-{sequence:010}", std::process::id());
        let mut report = CrashReport {
            id: id.clone(),
            time,
            message: message.to_owned(),
            backtrace: backtrace
                .unwrap_or_else(|| std::backtrace::Backtrace::force_capture().to_string()),
            app_version: self.version.clone(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            tree: None,
            dump: None,
            contained,
        };
        let path = self.directory.join(format!("{id}.json"));
        if let Err(error) = write_new(&path, &report) {
            crate::log::error(&format!("rustnative: a crash report was not written: {error}"));
            return None;
        }
        report.tree = tree();
        if report.tree.is_some()
            && let Err(error) = replace(&path, &report)
        {
            crate::log::error(&format!(
                "rustnative: a crash report has no tree, which was not written: {error}"
            ));
        }
        if let Some(write) = dump {
            // Half a dump never has a dump's name.
            let unfinished = path.with_extension(UNFINISHED_DUMP);
            if write(&unfinished) {
                let whole = path.with_extension("dmp");
                report.dump = Some(whole.display().to_string());
                let named =
                    crate::fs::rename(&unfinished, &whole).and_then(|()| replace(&path, &report));
                if let Err(error) = named {
                    remove_if_present(&whole).unwrap_or_default();
                    crate::log::error(&format!(
                        "rustnative: a crash report has no dump, which was not kept: {error}"
                    ));
                }
            }
            remove_if_present(&unfinished).unwrap_or_default();
        }
        Some(path)
    }
}

/// The extensions of a report and a dump while they are written: temporary
/// files to [`crate::fs::sweep_abandoned`].
const UNFINISHED_REPORT: &str = "json.tmp";
const UNFINISHED_DUMP: &str = "dmp.tmp";

/// Writes `report` beside the one at `path` and then puts it in its place, so
/// that one of the two is always whole.
fn replace(path: &Path, report: &CrashReport) -> std::io::Result<()> {
    let whole = path.with_extension(UNFINISHED_REPORT);
    let placed = write_new(&whole, report).and_then(|()| crate::fs::rename(&whole, path));
    if placed.is_err() {
        remove_if_present(&whole).unwrap_or_default();
    }
    placed
}

/// Writes `report` to `path`, a file of its owner alone that is not there yet.
fn write_new(path: &Path, report: &CrashReport) -> std::io::Result<()> {
    let contents = serde_json::to_string_pretty(report)?;
    crate::fs::create_private_file(path)?.write_all(contents.as_bytes())
}

/// Removes the oldest reports, and their dumps, until at most `keep`
/// remain besides any that cannot be removed. A report that cannot be
/// removed (locked, or not a file) is logged and left out of the count, so
/// the newest `keep` others are still all that is kept; returns how many
/// were left so.
fn prune(directory: &Path, keep: usize) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else { return 0 };
    let mut reports = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect::<Vec<_>>();
    // By the time the name starts with, as a number: names from before
    // the time was padded (`{time}-{pid}`) sort among the newer ones.
    reports.sort_by_cached_key(|path| {
        let name = path.file_stem().map(|stem| stem.to_string_lossy().into_owned());
        let name = name.unwrap_or_default();
        let time = name.split('-').next().and_then(|time| time.parse::<u64>().ok());
        (time.unwrap_or(0), name)
    });
    let (mut left, mut stuck) = (reports.len(), 0);
    for report in &reports {
        if left - stuck <= keep {
            break;
        }
        match remove_if_present(report) {
            Ok(()) => {
                left -= 1;
                // Left by a process that ended in the middle of a report;
                // `part` by one of an older version.
                for unfinished in [UNFINISHED_REPORT, UNFINISHED_DUMP, "part"] {
                    remove_if_present(&report.with_extension(unfinished)).unwrap_or_default();
                }
                if let Err(error) = remove_if_present(&report.with_extension("dmp")) {
                    crate::log::error(&format!(
                        "rustnative: the crash dump beside {} was not removed: {error}",
                        report.display()
                    ));
                }
            }
            Err(error) => {
                stuck += 1;
                crate::log::error(&format!(
                    "rustnative: the crash report {} cannot be removed ({error}); it is kept, outside the limit of {keep}",
                    report.display()
                ));
            }
        }
    }
    stuck
}

/// Removes `path`; one already gone is not an error.
fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The reports in `directory`, newest first.
#[must_use]
pub fn reports(directory: &Path) -> Vec<CrashReport> {
    let mut reports: Vec<CrashReport> = std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.path().extension().is_some_and(|extension| extension == "json")
                })
                .filter_map(|entry| {
                    serde_json::from_str(&std::fs::read_to_string(entry.path()).ok()?).ok()
                })
                .collect()
        })
        .unwrap_or_default();
    reports.sort_by_key(|report| std::cmp::Reverse(report.time));
    reports
}

#[cfg(test)]
mod tests {
    use super::*;

    // U22 review item 4: a report that cannot be removed does not hold the
    // others past the limit.
    #[test]
    fn a_report_that_cannot_be_removed_is_left_out_of_the_limit() {
        let directory =
            std::env::temp_dir().join(format!("rustnative-prune-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        // The oldest "report" is a directory, which `remove_file` refuses on
        // every platform.
        std::fs::create_dir_all(directory.join("0000000001-1-0.json")).expect("a stuck report");
        for time in 2..=5 {
            std::fs::write(directory.join(format!("{time:010}-1-0.json")), "{}").expect("a report");
            std::fs::write(directory.join(format!("{time:010}-1-0.dmp")), "").expect("a dump");
        }
        assert_eq!(prune(&directory, 2), 1, "one report could not be removed");
        let mut left = std::fs::read_dir(&directory)
            .expect("the directory")
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(
            left,
            [
                "0000000001-1-0.json",
                "0000000004-1-0.dmp",
                "0000000004-1-0.json",
                "0000000005-1-0.dmp",
                "0000000005-1-0.json"
            ],
            "the newest two kept, the stuck one beside them"
        );
        // Run again with a newer report: still two besides the stuck one.
        std::fs::write(directory.join("0000000006-1-0.json"), "{}").expect("a report");
        assert_eq!(prune(&directory, 2), 1);
        assert!(!directory.join("0000000004-1-0.json").exists());
        assert!(!directory.join("0000000004-1-0.dmp").exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup of the test's scratch directory: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_desktop_directory_is_per_application() {
        let base = Path::new("base");
        assert_eq!(
            directory_in(base, "dev.example"),
            Some(base.join("dev.example").join("crashes"))
        );
    }

    // L6-F6
    #[test]
    fn an_id_that_could_leave_its_base_is_refused() {
        let base = Path::new("base");
        for id in
            ["", ".", "..", "../escape", "a/b", r"a\b", "dev..example", ".hidden", "C:x", "x y"]
                .into_iter()
                .chain(["con", "NUL", "aux.app", "com1", "LPT9"])
        {
            assert_eq!(directory_in(base, id), None, "{id:?}");
        }
        assert!(directory_in(base, "dev.example-app_2").is_some());
        assert!(directory_in(base, "com0").is_some() && directory_in(base, "console").is_some());
        for name in ["NUL.txt", "con .a", "LPT\u{b9}", "CONIN$"] {
            assert!(is_device_name(name), "{name:?}");
        }
        assert!(!is_device_name("com10") && !is_device_name("nul-1") && !is_device_name(""));
    }

    // L6-F6
    #[test]
    fn with_no_home_there_is_no_crash_directory() {
        assert_eq!(base_from(&|_| None), None, "never the shared temporary directory");
        let relative = |name: &str| (name == "XDG_STATE_HOME").then(|| OsString::from("state"));
        assert_eq!(base_from(&relative), None, "a relative directory is not used either");
        let home = std::env::temp_dir();
        let only_home = |name: &str| (name == "HOME").then(|| home.clone().into_os_string());
        assert_eq!(base_from(&only_home), Some(home.join(".local").join("state")));
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!("rustnative-crash-{name}-{}", std::process::id()))
            .join("crashes");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    fn no_dump() -> Option<fn(&Path) -> bool> {
        None
    }

    fn no_tree() -> Option<String> {
        None
    }

    // L3-F30: reading the tree is the one part of a report that can fail in
    // a way nothing survives, so the report is there before it.
    #[test]
    fn a_report_is_on_disk_before_its_tree_is_read() {
        let folder = scratch("tree-last");
        let capture = Capture::new(folder.clone(), "1");
        let seen = std::cell::Cell::new(false);
        let path = capture
            .write("fatal", false, no_dump(), None, || {
                let written = reports(&folder);
                seen.set(written.len() == 1 && written[0].message == "fatal");
                assert_eq!(written[0].tree, None, "it says the tree is missing");
                Some("{}".to_owned())
            })
            .unwrap();
        assert!(seen.get(), "no report while the tree was read");
        let written = reports(&folder);
        assert_eq!(written.len(), 1, "one report, not two: {written:#?}");
        assert_eq!(written[0].tree.as_deref(), Some("{}"));
        assert!(path.exists() && !path.with_extension(UNFINISHED_REPORT).exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());
    }

    /// The names of the files in `folder`, by their extensions.
    fn extensions(folder: &Path) -> Vec<String> {
        let mut extensions = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                name.split_once('.').unwrap().1.to_owned()
            })
            .collect::<Vec<_>>();
        extensions.sort();
        extensions
    }

    // A dump that never came back left no report at all (Windows).
    #[test]
    fn a_report_is_on_disk_before_its_dump_and_names_only_a_whole_one() {
        let folder = scratch("dump-last");
        let capture = Capture::new(folder.clone(), "1");
        let written = capture.write(
            "fatal",
            false,
            Some(|unfinished: &Path| {
                let written = reports(&folder);
                assert_eq!(written.len(), 1, "no report while the dump is written");
                assert_eq!(written[0].tree.as_deref(), Some("{}"), "it is whole");
                assert_eq!(written[0].dump, None, "and has no dump yet");
                std::fs::write(unfinished, "a dump").unwrap();
                assert_eq!(extensions(&folder), ["dmp.tmp", "json"]);
                true
            }),
            None,
            || Some("{}".to_owned()),
        );
        let report = reports(&folder).remove(0);
        assert_eq!(std::fs::read(report.dump.unwrap()).unwrap(), b"a dump");
        assert_eq!(report.tree.as_deref(), Some("{}"));
        assert_eq!(extensions(&folder), ["dmp", "json"], "nothing half-written stays");

        // One that could not be finished is not beside the report.
        std::fs::remove_file(written.unwrap()).unwrap();
        let half = |unfinished: &Path| std::fs::write(unfinished, "half").is_err();
        capture.write("fatal", false, Some(half), None, no_tree).unwrap();
        assert_eq!(reports(&folder)[0].dump, None);
        assert_eq!(extensions(&folder), ["dmp", "json"], "the first one's, and the report");
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    // Windows renames no file that somebody has open and does not share the
    // deletion of: the whole dump was given up.
    #[cfg(windows)]
    #[test]
    fn a_scanner_that_opens_a_finished_dump_does_not_cost_it() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let folder = scratch("scanned");
        let capture = Capture::new(folder.clone(), "1");
        let scanned = |unfinished: &Path| {
            std::fs::write(unfinished, "a dump").unwrap();
            let scan = |path: &Path| {
                std::fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
            };
            let open =
                [scan(unfinished), scan(&unfinished.with_extension("").with_extension("json"))];
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                drop(open);
            });
            true
        };
        capture.write("fatal", false, Some(scanned), None, no_tree).unwrap();
        let dump = reports(&folder).remove(0).dump.expect("the dump is kept");
        assert_eq!(std::fs::read(dump).unwrap(), b"a dump");
        assert_eq!(extensions(&folder), ["dmp", "json"]);
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    // What a process leaves that ends while it writes a dump.
    #[test]
    fn half_a_dump_goes_with_its_report() {
        let folder = scratch("half");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["1-1-0.json", "1-1-0.dmp.tmp", "1-1-0.part", "2-1-0.json"] {
            std::fs::write(folder.join(name), "{}").unwrap();
        }
        assert_eq!(prune(&folder, 1), 0);
        assert_eq!(extensions(&folder), ["json"], "the newest report");
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    // L3-F30: a borrow that fails in a panic hook would end the process.
    #[test]
    fn a_view_that_cannot_be_read_now_is_missing() {
        keep(Shown::View(crate::Node::label("title", "Notes")));
        assert!(last_tree().is_some_and(|tree| tree.contains("label")));
        assert_eq!(crate::identity::while_changing(last_tree), None, "its keys were changing");
        LAST_SHOWN.with(|last| {
            let _replacing = last.borrow_mut();
            assert_eq!(last_tree(), None, "it was being replaced");
        });
        assert!(last_tree().is_some(), "and it is there again");
        assert_eq!(std::thread::spawn(last_tree).join().unwrap(), None, "another thread's");
    }

    // L3-F30: written without recursion, and as `WireNode` has it.
    #[test]
    fn the_structure_is_the_whole_tree_on_little_stack() {
        let mixed = crate::Node::column(
            "all",
            [
                crate::Node::row("empty", []),
                crate::Node::label("one", "1"),
                crate::Node::row(
                    "two",
                    [crate::Node::button("a", "A"), crate::Node::label("b", "B")],
                ),
            ],
        );
        let mut whole = serde_json::to_value(crate::wire::WireNode::from_node(&mixed)).unwrap();
        redact(&mut whole);
        let written = structure(&mixed).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&written).unwrap(), whole);

        let levels = if cfg!(miri) { 40 } else { crate::Node::MAX_DEPTH * 100 };
        let deep = move || {
            let leaf = crate::Node::label("leaf", "x");
            let view = (1..levels).fold(leaf, |child, _| crate::Node::column("level", [child]));
            structure(&view).map(|tree| tree.matches("\"kind\"").count())
        };
        let thread = std::thread::Builder::new().stack_size(256 * 1024).spawn(deep).unwrap();
        assert_eq!(thread.join().unwrap(), Some(levels));
    }

    // L3-F6
    #[test]
    fn contained_panics_are_rate_limited_and_the_directory_is_bounded() {
        let folder = scratch("bounded");
        let capture = Capture::new(folder.clone(), "1");
        assert!(capture.write("contained", true, no_dump(), None, no_tree).is_some());
        assert!(
            capture.write("contained again", true, no_dump(), None, no_tree).is_none(),
            "within the interval"
        );
        let mut ids = std::collections::HashSet::new();
        for _ in 0..KEPT_REPORTS + if cfg!(miri) { 1 } else { 8 } {
            let path = capture.write("fatal", false, Some(|_: &Path| true), None, no_tree).unwrap();
            assert!(ids.insert(path.clone()), "two reports in one second keep their own names");
        }
        let kept = reports(&folder);
        assert_eq!(kept.len(), KEPT_REPORTS);
        assert!(kept.iter().all(|report| !report.contained), "the oldest went first");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());
    }

    // Task 1.11 (U51c): the directory is checked as every private one is.
    #[cfg(unix)]
    #[test]
    fn a_report_is_not_written_where_another_user_can_reach() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = scratch("open");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let capture = Capture::new(folder.clone(), "1");
        assert!(capture.write("fatal", false, no_dump(), None, no_tree).is_none());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "nothing was left there");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            capture.write("fatal", false, no_dump(), None, no_tree).is_some(),
            "made private, it is"
        );
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    // U51c review 5: capture said it was on, and refused every report.
    #[cfg(unix)]
    #[test]
    fn capture_is_not_installed_where_another_user_can_reach() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = scratch("install-open");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = install_in(folder.clone(), "1").expect_err("others can read it");
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(refused.to_string().contains(&*folder.to_string_lossy()), "{refused}");
        // Any other error is named as what it is.
        let file = folder.join("file");
        std::fs::write(&file, "").unwrap();
        let blocked = install_in(file.join("crashes"), "1").expect_err("no directory fits there");
        assert_ne!(blocked.kind(), std::io::ErrorKind::PermissionDenied, "{blocked}");
        assert!(!installed(), "capture is off");
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "the rights of the application's directory are its own");
        std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    }

    // U51c review 5
    #[test]
    fn an_id_without_a_directory_is_named_in_the_error() {
        let refused = install("../escape", "1").expect_err("it is no plain name");
        assert_eq!(refused.kind(), std::io::ErrorKind::NotFound);
        assert!(refused.to_string().contains("../escape"), "{refused}");
    }

    // L3-F6 review: reports from before the padded ids do not make every
    // new report the "oldest".
    #[test]
    fn pruning_keeps_new_reports_beside_older_named_ones() {
        let folder = scratch("old-names");
        crate::fs::private_directory(&folder).unwrap();
        for time in 0..KEPT_REPORTS as u64 {
            // The old `{time}-{pid}` name, unpadded and from 2025.
            std::fs::write(folder.join(format!("{}-77.json", 1_740_000_000 + time)), "{}").unwrap();
        }
        let capture = Capture::new(folder.clone(), "1");
        let written = (0..3)
            .map(|_| capture.write("fatal", false, no_dump(), None, no_tree).unwrap())
            .collect::<Vec<_>>();
        assert!(written.iter().all(|path| path.exists()), "the new reports were kept");
        let names = std::fs::read_dir(&folder).unwrap().count();
        assert_eq!(names, KEPT_REPORTS, "and the oldest old ones went");
        assert!(!folder.join("1740000000-77.json").exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());
    }

    // L3-F5
    #[test]
    fn a_recorded_view_keeps_its_structure_and_none_of_its_text() {
        let view = crate::Node::column(
            "form",
            [
                crate::Node::label("prompt", "Your password, Alice"),
                crate::Node::text_input("password", "hunter2-marker"),
                // Rows keyed by their data, as applications do.
                crate::Node::label("contact-alice@example.com", "Alice"),
            ],
        );
        let text = structure(&view).unwrap();
        assert!(!text.contains("hunter2") && !text.contains("Alice"), "{text}");
        assert!(!text.contains("alice@example.com") && !text.contains("password"), "{text}");
        assert!(text.contains("text_input") && text.contains("label"), "{text}");
        assert_eq!(hashed_key("3~password"), format!("3~{}", hashed_key("password")));
    }

    #[test]
    fn reports_are_read_newest_first_and_others_skipped() {
        let folder =
            std::env::temp_dir().join(format!("rustnative-crash-read-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for time in [10, 30, 20] {
            let report = CrashReport {
                id: time.to_string(),
                time,
                message: "m".into(),
                backtrace: String::new(),
                app_version: "1".into(),
                os: "test".into(),
                tree: None,
                dump: None,
                contained: false,
            };
            std::fs::write(
                folder.join(format!("{time}.json")),
                serde_json::to_string(&report).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(folder.join("note.txt"), "not a report").unwrap();
        let times: Vec<u64> = reports(&folder).iter().map(|report| report.time).collect();
        assert_eq!(times, [30, 20, 10]);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&folder);
    }
}
