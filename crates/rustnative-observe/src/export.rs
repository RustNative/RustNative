//! Exporters: where spans and logs go.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rustnative_core::fs::FileLock;
use serde_json::{Value, json};

pub use crate::otlp::{Flushed, OtlpExporter, otlp_logs, otlp_traces};
use crate::otlp::{log_bytes, span_bytes};
use crate::trace::{Consent, Level, LogRecord, SpanRecord, now_ns};

/// A destination for telemetry. A [`crate::Tracer`] calls it only while the
/// person consents.
///
/// `service` is a literal of the program, as a tracer's is: it is written
/// into every record, and [`OtlpExporter`] counts losses under it.
///
/// `consent` is the one the record was made under. One that keeps records
/// for later keeps a clone of it with each, and drops the record once
/// [`Consent::is_current`] says no: what was recorded under one consent is
/// not covered by the next.
///
/// It is called on the thread that ends the span, so it does not wait for a
/// disk or a network.
pub trait Exporter: Send + Sync {
    /// A finished span.
    fn span(&self, service: &'static str, consent: &Consent, span: &SpanRecord);
    /// A log record.
    fn log(&self, service: &'static str, consent: &Consent, log: &LogRecord);
}

/// A shared exporter: keep an `Arc` to ask a [`FileExporter`] the tracer
/// writes to what it lost.
impl<E: Exporter + ?Sized> Exporter for Arc<E> {
    fn span(&self, service: &'static str, consent: &Consent, span: &SpanRecord) {
        (**self).span(service, consent, span);
    }
    fn log(&self, service: &'static str, consent: &Consent, log: &LogRecord) {
        (**self).log(service, consent, log);
    }
}

/// `value` as one line of JSON, with its line break. JSON itself leaves some
/// control characters as they are (one of them begins a terminal's orders),
/// and two separators that some readers break a line at: they are escaped too,
/// which a reader of the JSON does not notice.
fn json_line(value: &Value) -> String {
    let mut line = String::new();
    for character in value.to_string().chars() {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            line.extend([format!("\\u{:04x}", u32::from(character))]);
        } else {
            line.push(character);
        }
    }
    line.push('\n');
    line
}

/// The record that says `count` records were lost before it.
pub(crate) fn lost_record(count: u64) -> LogRecord {
    LogRecord {
        time_ns: now_ns(),
        level: Level::Warn,
        body: "telemetry was lost".to_owned(),
        attributes: BTreeMap::from([(crate::conventions::LOST.to_owned(), count.into())]),
        trace_id: None,
        span_id: None,
    }
}

/// How many records are held while the file or the pipe they go to is slow,
/// and how many bytes of them, by [`span_bytes`]'s estimate.
const HELD_RECORDS: usize = 4096;
const HELD_BYTES: usize = 4 << 20;

/// How long dropping an exporter waits for what it holds to be written.
const DROP_WAIT: Duration = Duration::from_secs(5);

enum Record {
    Span(SpanRecord),
    Log(LogRecord),
}

struct Held {
    service: &'static str,
    consent: Consent,
    bytes: usize,
    /// How many found no room since the one before.
    missed: u64,
    record: Record,
}

#[derive(Default)]
struct Waiting {
    records: VecDeque<Held>,
    bytes: usize,
    missed: u64,
    lost: u64,
    /// How many were taken in, and how many of those are done with.
    came: u64,
    done: u64,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    waiting: Mutex<Waiting>,
    /// There is a record, or there will be none.
    came: Condvar,
    done: Condvar,
}

thread_local! {
    /// The writers this thread has flushed, and how many losses of each it
    /// was told of. One count for all would tell the first to ask, and answer
    /// the next that everything was written.
    static TOLD: RefCell<Vec<(Weak<Shared>, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Where lines go, on the thread of a [`Writer`].
trait Sink: Send + 'static {
    /// What was written to it.
    fn lines(&mut self) -> &mut Lines;
    fn record(&mut self, service: &str, line: &Value);
}

/// The thread that writes an exporter's lines, so that a span does not wait
/// for a disk. Dropped, it writes what it holds first, for so long.
struct Writer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Hangs up when the thread is done, also if it panics.
    ended: Mutex<mpsc::Receiver<()>>,
    drop_wait: Duration,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, mut sink: impl Sink) {
        let mut waiting = self.waiting();
        loop {
            let Some(held) = waiting.records.pop_front() else {
                if waiting.closed {
                    return;
                }
                waiting = self.came.wait(waiting).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            waiting.bytes -= held.bytes;
            drop(waiting);
            let before = sink.lines().lost;
            // Withdrawing consent drops what was not written.
            if held.consent.is_current() {
                sink.lines().unreported += held.missed;
                let service = held.service;
                let line = match held.record {
                    Record::Span(span) => json!({ "service": service, "span": span }),
                    Record::Log(log) => json!({ "service": service, "log": log }),
                };
                sink.record(service, &line);
            }
            let failed = sink.lines().lost - before;
            waiting = self.waiting();
            waiting.lost += failed;
            waiting.done += 1;
            self.done.notify_all();
        }
    }
}

impl Writer {
    fn start(sink: impl Sink) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let run = Arc::clone(&shared);
        let (running, ended) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new().name("rustnative-telemetry".to_owned()).spawn(
            move || {
                let _running = running;
                run.run(sink);
            },
        )?;
        let ended = Mutex::new(ended);
        Ok(Self { shared, thread: Some(thread), ended, drop_wait: DROP_WAIT })
    }

    fn hold(&self, service: &'static str, consent: &Consent, bytes: usize, record: Record) {
        let mut waiting = self.shared.waiting();
        if !consent.is_current() {
            return;
        }
        if waiting.records.len() >= HELD_RECORDS || waiting.bytes.saturating_add(bytes) > HELD_BYTES
        {
            waiting.lost += 1;
            waiting.missed += 1;
            return;
        }
        waiting.bytes += bytes;
        waiting.came += 1;
        let missed = std::mem::take(&mut waiting.missed);
        let consent = consent.clone();
        waiting.records.push_back(Held { service, consent, bytes, missed, record });
        drop(waiting);
        self.shared.came.notify_one();
    }

    fn lost(&self) -> u64 {
        self.shared.waiting().lost
    }

    fn flush(&self, limit: Duration) -> bool {
        let waiting = self.shared.waiting();
        let came = waiting.came;
        let (waiting, _) = self
            .shared
            .done
            .wait_timeout_while(waiting, limit, |waiting| waiting.done < came)
            .unwrap_or_else(PoisonError::into_inner);
        let (written, lost) = (waiting.done >= came, waiting.lost);
        drop(waiting);
        // One that timed out says so, and leaves the losses to the next.
        written && self.told(lost) == lost
    }

    /// How many losses this thread was told of before; `lost`, from now on.
    fn told(&self, lost: u64) -> u64 {
        let told = TOLD.try_with(|told| {
            let mut told = told.borrow_mut();
            told.retain(|(writer, _)| writer.strong_count() > 0);
            let this = Arc::as_ptr(&self.shared);
            let of_this =
                |(writer, _): &&mut (Weak<Shared>, u64)| std::ptr::eq(writer.as_ptr(), this);
            if let Some((_, before)) = told.iter_mut().find(of_this) {
                return std::mem::replace(before, lost);
            }
            told.push((Arc::downgrade(&self.shared), lost));
            0
        });
        // The thread is ending: told of them all, rather than of none.
        told.unwrap_or(0)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.shared.waiting().closed = true;
        self.shared.came.notify_one();
        let ended = self.ended.get_mut().unwrap_or_else(PoisonError::into_inner);
        if ended.recv_timeout(self.drop_wait) == Err(mpsc::RecvTimeoutError::Timeout) {
            // The disk is stuck. The thread goes on without us, for as long
            // as the process lives.
            let held = {
                let waiting = self.shared.waiting();
                waiting.came - waiting.done
            };
            rustnative_core::log::error(&format!(
                "{held} telemetry records were not written before their exporter was dropped"
            ));
        } else if let Some(thread) = self.thread.take() {
            // Were it to panic, there is no one here to tell.
            drop(thread.join());
        }
    }
}

/// One JSON object per line on standard output, written by a thread of its
/// own, as [`FileExporter`]'s lines are. A line that cannot be written (a
/// closed pipe) is lost, and told of once one can be. Losses after the last
/// record that is written are in no line: only `flush` and `lost()` tell of
/// them, so ask before you drop the exporter.
pub struct StdoutExporter {
    writer: Writer,
}

#[derive(Default)]
struct Stdout {
    lines: Lines,
}

impl Sink for Stdout {
    fn lines(&mut self) -> &mut Lines {
        &mut self.lines
    }
    fn record(&mut self, service: &str, line: &Value) {
        let report = self.lines.report(service);
        // Not `println!`, which panics when standard output is closed: an
        // exporter must not fail the instrumented code.
        self.lines.record(&mut io::stdout(), report.as_deref(), &json_line(line));
    }
}

impl StdoutExporter {
    /// Writes to standard output. A record whose consent was withdrawn when
    /// its turn comes is dropped.
    ///
    /// # Errors
    ///
    /// The system gave no thread.
    pub fn new() -> io::Result<Self> {
        Ok(Self { writer: Writer::start(Stdout::default())? })
    }

    /// How many records could not be written, or found no room.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.writer.lost()
    }

    /// Waits until what was recorded before this call is written, for `limit`
    /// at most, and says whether all of it was: not when a record was lost
    /// since the flush before on this thread, or at its first since the
    /// exporter was made ([`Self::lost`]). So each thread is told of a loss,
    /// once; a call whose time was up does not count, and the next one tells.
    /// What was dropped because consent was withdrawn is not lost. It blocks
    /// the thread. Dropping the exporter waits too, five seconds at most.
    #[must_use = "it says whether anything was left behind"]
    pub fn flush(&self, limit: Duration) -> bool {
        self.writer.flush(limit)
    }
}

impl Exporter for StdoutExporter {
    fn span(&self, service: &'static str, consent: &Consent, span: &SpanRecord) {
        self.writer.hold(service, consent, span_bytes(span), Record::Span(span.clone()));
    }
    fn log(&self, service: &'static str, consent: &Consent, log: &LogRecord) {
        self.writer.hold(service, consent, log_bytes(log), Record::Log(log.clone()));
    }
}

/// One JSON object per line, appended to a file that is replaced when it is
/// full: the lines before are kept in one other file, named with `.1` after
/// it, so the two together stay under twice the size given.
///
/// - **A thread of its own writes them**, so a slow disk holds up no span. It
///   holds 4096 records at most, and four mebibytes; one that finds no room
///   is lost. A process that is killed, or that calls `exit` with the
///   exporter alive, loses what was held: call [`Self::flush`] first.
///   Dropping the exporter waits for the rest, five seconds at most.
///   Withdrawing consent drops it.
/// - **Lines that could not be written** are counted, and a record of how
///   many comes before the next line that can be. A line cut short (a full
///   disk) stays, and the next begins on a line of its own, also when an
///   earlier process left it: a reader skips one that is not JSON. Losses
///   after the last record that is written are in no line: only `flush` and
///   `lost()` tell of them, so ask before you drop the exporter.
/// - **Only a regular file is replaced.** A link, a device or a pipe
///   (`/dev/stdout`) is written to without a limit.
/// - **The new file allows who the old one allowed** to read and write it,
///   from its first moment ([`rustnative_core::fs::create_log`]). Where that
///   cannot be kept, there is no new file, and lines are lost. So does one
///   that [`Self::open`] makes where only the file beside it is there.
/// - **When the file beside it cannot be replaced**, a full file takes no
///   more lines, and they are lost: the limit holds.
/// - **One exporter to a file**: a second one is refused while the first
///   lives, in this process and in any other, for they would replace it
///   under each other. It is known by a lock on an empty file beside it,
///   named with `.lock` after it, which stays behind: removed, it could be
///   the one another process has just locked. Processes that write at the
///   same time each need a file of their own. On a disk without locks (some
///   network disks) only this process's are refused. An exporter dropped
///   while its disk is stuck keeps the file after those five seconds, and a
///   new one is refused until the disk answers.
pub struct FileExporter {
    writer: Writer,
}

/// The files that this process's exporters write to.
static CLAIMED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// One of them, for as long as this lives.
struct Claim(PathBuf);

impl Claim {
    fn new(path: PathBuf) -> io::Result<Self> {
        if CLAIMED.lock().unwrap_or_else(PoisonError::into_inner).insert(path.clone()) {
            Ok(Self(path))
        } else {
            Err(busy("another exporter of this process writes to this file"))
        }
    }
}

fn busy(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, message)
}

/// Tells every other process that `path` is written to, for as long as the
/// lock it gives lives; none where there are no locks.
fn lock_beside(path: &Path) -> io::Result<Option<FileLock>> {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".lock");
    let beside = PathBuf::from(beside);
    match rustnative_core::fs::try_lock(&beside) {
        Ok(Some(lock)) => Ok(Some(lock)),
        Ok(None) => Err(busy("another process writes to this file")),
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(None),
        // This directory takes no other file, so nobody replaces the log. A
        // full disk or a name too long says nothing of the kind.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) && beside.symlink_metadata().is_err() =>
        {
            Ok(None)
        }
        Err(error) => {
            let advice = if error.kind() == io::ErrorKind::PermissionDenied {
                "; another user left it: remove it when no process writes to the log"
            } else {
                ""
            };
            let message = format!("the log's lock {}: {error}{advice}", beside.display());
            Err(io::Error::new(error.kind(), message))
        }
    }
}

/// Where the file at `path` is, or would be made: through links, those too
/// that name no file yet.
fn place(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    loop {
        match path.canonicalize() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => return found,
        }
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty());
        let parent = parent.unwrap_or_else(|| Path::new(".")).canonicalize()?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let there = parent.join(name);
        // A link that goes in a circle is no `NotFound` above.
        let Ok(target) = there.read_link() else { return Ok(there) };
        path = parent.join(target);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
    }
}

/// How a log is opened: to append, and on Windows with no other writer.
fn appending() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Others may read it, and rename or delete it: this one does.
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_DELETE: u32 = 4;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    }
    options
}

/// The file beside the log at `path` that holds the lines before.
fn beside(path: &Path) -> PathBuf {
    let mut full = path.to_path_buf().into_os_string();
    full.push(".1");
    full.into()
}

/// Opens the log at `path`, or makes it. A process may have moved the full one
/// away and stopped before it made the next: the full one says then who may
/// read and write the new one.
fn open_log(path: &Path) -> io::Result<File> {
    let full = beside(path);
    let is = |path: &Path| std::fs::symlink_metadata(path).map(|entry| entry.file_type().is_file());
    let missing = is(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    if missing && is(&full).unwrap_or(false) {
        match rustnative_core::fs::create_log(path, &appending().open(full)?) {
            // Made by another process meanwhile.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made,
        }
    }
    appending().create(true).open(path)
}

struct LogFile {
    file: File,
    /// None for what is not a regular file: a terminal has many writers.
    _claim: Option<(Option<FileLock>, Claim)>,
    path: PathBuf,
    max_bytes: u64,
    lines: Lines,
}

/// What was written to the file, and what could not be.
#[derive(Default)]
struct Lines {
    written: u64,
    /// The last write stopped inside a line.
    torn: bool,
    lost: u64,
    /// How many of those no line in the file tells of yet.
    unreported: u64,
}

impl Lines {
    fn lose(&mut self) {
        self.lost += 1;
        self.unreported += 1;
    }

    /// The line that tells of what is lost, if anything is.
    fn report(&self, service: &str) -> Option<String> {
        (self.unreported > 0)
            .then(|| json_line(&json!({ "service": service, "log": lost_record(self.unreported) })))
    }

    /// Writes one line, which ends in a line break.
    fn append(&mut self, file: &mut impl Write, line: &str) -> io::Result<()> {
        if self.torn {
            self.write(file, b"\n")?;
            self.torn = false;
        }
        self.write(file, line.as_bytes())
    }

    /// `write_all`, but it keeps count when it stops part of the way.
    fn write(&mut self, file: &mut impl Write, mut bytes: &[u8]) -> io::Result<()> {
        let whole = bytes.len();
        while !bytes.is_empty() {
            let result: io::Result<usize> = match file.write(bytes) {
                Ok(0) => Err(io::ErrorKind::WriteZero.into()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result,
            };
            match result {
                Ok(count) => {
                    bytes = bytes.get(count..).unwrap_or_default();
                    self.written =
                        self.written.saturating_add(count.try_into().unwrap_or(u64::MAX));
                }
                Err(error) => {
                    self.torn |= bytes.len() < whole;
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Writes `line`, after `report` of what was lost before it. The losses
    /// stay to be reported until that line is written whole.
    fn record(&mut self, file: &mut impl Write, report: Option<&str>, line: &str) {
        let reported = report.is_none_or(|report| {
            let written = self.append(file, report).is_ok();
            if written {
                self.unreported = 0;
            }
            written
        });
        if !reported || self.append(file, line).is_err() {
            self.lose();
        }
    }
}

impl LogFile {
    /// Puts an empty file in the place of the full one, when `length` more
    /// bytes do not fit.
    fn make_room(&mut self, length: usize) -> io::Result<()> {
        let length = u64::try_from(length).unwrap_or(u64::MAX);
        if self.lines.written == 0 || self.lines.written.saturating_add(length) <= self.max_bytes {
            return Ok(());
        }
        // Of the name, not of what a link names.
        match std::fs::symlink_metadata(&self.path) {
            Ok(entry) if !entry.file_type().is_file() => return Ok(()),
            Ok(_) => {
                std::fs::rename(&self.path, beside(&self.path))?;
            }
            // Already moved, by a call that then could not make the new file.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // A new file or none: nothing put there meanwhile is followed. Where
        // it fails, there is none, so that the next line tries once more,
        // and does not move an empty file over the full one.
        self.file = rustnative_core::fs::create_log(&self.path, &self.file)?;
        self.lines.written = 0;
        self.lines.torn = false;
        Ok(())
    }
}

impl Sink for LogFile {
    fn lines(&mut self) -> &mut Lines {
        &mut self.lines
    }

    fn record(&mut self, service: &str, line: &Value) {
        let line = json_line(line);
        let report = self.lines.report(service);
        let length = line.len() + report.as_ref().map_or(0, String::len);
        if self.make_room(length).is_ok() {
            self.lines.record(&mut self.file, report.as_deref(), &line);
        } else {
            self.lines.lose();
        }
    }
}

/// Whether the last byte at `path` is a line break.
fn ends_a_line(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    file.seek(io::SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last == *b"\n")
}

impl FileExporter {
    /// Appends to `path`, up to `max_bytes` before the file is replaced. A
    /// single line longer than that is still written, alone. A record whose
    /// consent was withdrawn when its turn comes is dropped.
    ///
    /// # Errors
    ///
    /// The file cannot be opened, or not be made as open as the full one beside
    /// it, another exporter has it, or the system gave no thread.
    pub fn open(path: impl AsRef<Path>, max_bytes: u64) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        // Claimed before it is opened, which makes it: another process may be
        // about to put an empty file here in the place of a full one, and an
        // empty one of ours would be moved over that.
        let claim = if std::fs::metadata(&path).is_ok_and(|entry| !entry.is_file()) {
            None
        } else {
            let place = place(&path)?;
            let claim = Claim::new(place.clone())?;
            Some((lock_beside(&place)?, claim))
        };
        let file = open_log(&path)?;
        let entry = file.metadata()?;
        let written = entry.len();
        // An earlier process may have stopped inside a line.
        let torn = entry.is_file() && written > 0 && !ends_a_line(path.as_path()).unwrap_or(false);
        let lines = Lines { written, torn, ..Lines::default() };
        let log = LogFile { file, _claim: claim, path, max_bytes, lines };
        Ok(Self { writer: Writer::start(log)? })
    }

    /// How many records could not be written (a full disk, a file another
    /// program holds), or found no room while it was slow.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.writer.lost()
    }

    /// Waits until what was recorded before this call is written, for `limit`
    /// at most, and says whether all of it was: not when a record was lost
    /// since the flush before on this thread, or at its first since the
    /// exporter was made ([`Self::lost`]). So each thread is told of a loss,
    /// once; a call whose time was up does not count, and the next one tells.
    /// What was dropped because consent was withdrawn is not lost. It blocks
    /// the thread. Dropping the exporter waits too, five seconds at most.
    #[must_use = "it says whether anything was left behind"]
    pub fn flush(&self, limit: Duration) -> bool {
        self.writer.flush(limit)
    }
}

impl Exporter for FileExporter {
    fn span(&self, service: &'static str, consent: &Consent, span: &SpanRecord) {
        self.writer.hold(service, consent, span_bytes(span), Record::Span(span.clone()));
    }
    fn log(&self, service: &'static str, consent: &Consent, log: &LogRecord) {
        self.writer.hold(service, consent, log_bytes(log), Record::Log(log.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::Telemetry;

    /// A disk that says when it is given a line, and takes none until `go`
    /// is dropped.
    struct Stuck {
        lines: Lines,
        given: mpsc::Sender<()>,
        go: mpsc::Receiver<()>,
        text: Arc<Mutex<Vec<u8>>>,
    }

    impl Sink for Stuck {
        fn lines(&mut self) -> &mut Lines {
            &mut self.lines
        }
        fn record(&mut self, service: &str, line: &Value) {
            self.given.send(()).ok();
            self.go.recv().ok();
            let report = self.lines.report(service);
            let mut text = self.text.lock().unwrap();
            self.lines.record(&mut *text, report.as_deref(), &json_line(line));
        }
    }

    /// A writer whose disk is stuck on the line "first"; what lets it go on;
    /// and what is on the disk.
    fn stuck(telemetry: &Telemetry) -> (Writer, mpsc::Sender<()>, Arc<Mutex<Vec<u8>>>) {
        let ((given, was_given), (go, wait)) = (mpsc::channel(), mpsc::channel());
        let text = Arc::default();
        let disk = Stuck { lines: Lines::default(), given, go: wait, text: Arc::clone(&text) };
        let writer = Writer::start(disk).unwrap();
        log(&writer, telemetry, "first");
        was_given.recv().unwrap();
        (writer, go, text)
    }

    fn log(writer: &Writer, telemetry: &Telemetry, body: &str) {
        let record = LogRecord { body: body.to_owned(), ..lost_record(0) };
        let bytes = log_bytes(&record);
        writer.hold("app", &telemetry.given().unwrap(), bytes, Record::Log(record));
    }

    /// The message of each line, and the losses a report tells of.
    fn written(text: &Mutex<Vec<u8>>) -> Vec<(String, u64)> {
        let text = String::from_utf8(text.lock().unwrap().clone()).unwrap();
        let line = |line| {
            let line: Value = serde_json::from_str(line).unwrap();
            let lost = &line["log"]["attributes"][crate::conventions::LOST];
            (line["log"]["body"].as_str().unwrap().to_owned(), lost.as_u64().unwrap())
        };
        text.lines().map(line).collect()
    }

    // OBS-6: the thread that ended a span wrote its line.
    #[test]
    fn a_stuck_disk_holds_up_no_record_and_costs_a_bounded_queue() {
        let telemetry = Telemetry::granted();
        let (writer, go, text) = stuck(&telemetry);
        // Returns, though nothing is being written.
        for _ in 0..HELD_RECORDS + 10 {
            log(&writer, &telemetry, "held");
        }
        assert_eq!(writer.lost(), 10, "a bounded number is held");
        assert!(!writer.flush(Duration::ZERO));
        drop(go);
        let again = writer.flush(Duration::from_secs(60));
        assert!(!again, "the one that timed out used up the news of ten losses");
        assert!(writer.flush(Duration::from_secs(60)));
        log(&writer, &telemetry, "last");
        drop(writer);
        let lines = written(&text);
        assert_eq!(lines.len(), 1 + HELD_RECORDS + 2, "what was held is written at the end");
        let last = [("telemetry was lost".to_owned(), 10), ("last".to_owned(), 0)];
        assert_eq!(lines[1 + HELD_RECORDS..], last, "and tells of the rest, where it is missing");
    }

    // OBS-6, L9-F55: held lines are held under a consent.
    #[test]
    fn withdrawing_consent_drops_the_lines_not_yet_written() {
        let telemetry = Telemetry::granted();
        let (writer, go, text) = stuck(&telemetry);
        log(&writer, &telemetry, "dropped");
        telemetry.set_consent(false);
        telemetry.set_consent(true);
        log(&writer, &telemetry, "kept");
        drop(go);
        assert!(writer.flush(Duration::from_secs(60)));
        assert_eq!(written(&text), [("first".to_owned(), 0), ("kept".to_owned(), 0)]);
        assert_eq!(writer.lost(), 0, "that is no loss");
    }

    // U51 O3: an exporter went by the Telemetry it was given, not by the one
    // of the tracer that made the record.
    #[test]
    fn a_line_is_dropped_by_the_consent_it_was_recorded_under() {
        let (hers, theirs) = (Telemetry::granted(), Telemetry::granted());
        let (writer, go, text) = stuck(&theirs);
        log(&writer, &hers, "hers");
        log(&writer, &theirs, "theirs");
        hers.set_consent(false);
        drop(go);
        assert!(writer.flush(Duration::from_secs(60)));
        assert_eq!(written(&text), [("first".to_owned(), 0), ("theirs".to_owned(), 0)]);
    }

    // U51 O2
    #[test]
    fn dropping_an_exporter_whose_disk_is_stuck_ends() {
        let telemetry = Telemetry::granted();
        let (mut writer, go, text) = stuck(&telemetry);
        log(&writer, &telemetry, "held");
        writer.drop_wait = Duration::ZERO;
        drop(writer);
        assert!(text.lock().unwrap().is_empty(), "nothing could be written meanwhile");
        drop(go);
    }

    /// A full disk.
    struct Full(Lines);

    impl Sink for Full {
        fn lines(&mut self) -> &mut Lines {
            &mut self.0
        }
        fn record(&mut self, _: &str, line: &Value) {
            let mut disk = Disk { text: Vec::new(), room: 0 };
            self.0.record(&mut disk, None, &line.to_string());
        }
    }

    // U51 O1: it said that all was written when nothing was.
    #[test]
    fn a_flush_says_that_a_record_was_lost() {
        let telemetry = Telemetry::granted();
        let writer = Writer::start(Full(Lines::default())).unwrap();
        assert!(writer.flush(Duration::from_secs(60)), "there was nothing to lose");
        log(&writer, &telemetry, "lost");
        assert!(!writer.flush(Duration::from_secs(60)));
        assert_eq!(writer.lost(), 1);
        assert!(writer.flush(Duration::from_secs(60)), "it was told of");
    }

    // U51: the first thread to flush was told of a loss, and the next heard
    // that everything was written.
    #[test]
    fn every_thread_that_flushes_is_told_of_a_loss_once() {
        let telemetry = Telemetry::granted();
        let (writer, go, _) = stuck(&telemetry);
        for _ in 0..=HELD_RECORDS {
            log(&writer, &telemetry, "held");
        }
        let flush = || writer.flush(Duration::from_secs(60));
        let first = std::thread::scope(|threads| {
            let first = threads.spawn(flush);
            drop(go);
            first.join().unwrap()
        });
        assert!(!first);
        assert!(!flush(), "another thread was told, not this one");
        assert!(flush(), "it was told of");
        log(&writer, &telemetry, "written");
        assert!(flush(), "nothing was lost since");
    }

    /// A disk with room for so many bytes more.
    struct Disk {
        text: Vec<u8>,
        room: usize,
    }

    impl Write for Disk {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(self.room);
            if count == 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.text.extend_from_slice(&bytes[..count]);
            self.room -= count;
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // Group 5: DEL and the C1 controls reached the terminal that shows a log.
    #[test]
    fn a_line_has_no_control_character_and_reads_back_as_it_was() {
        let value = json!({ "error": "é\n{}\u{1b}[2J\u{9b}2J\u{7f}\u{85}\u{2028}\u{2029}\\" });
        let line = json_line(&value);
        let text = line.strip_suffix('\n').unwrap();
        let bare = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        assert!(!text.contains(bare), "{text:?}");
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), value);
    }

    // L9-F33 (U48 review M9): wherever the disk fills up, later lines are
    // whole, and the losses are told once a report fits.
    #[test]
    fn a_line_cut_short_spoils_neither_the_next_line_nor_the_report() {
        let (line, report) = ("{\"line\":1}\n", "{\"lost\":1}\n");
        for room in 0..line.len() + report.len() {
            let mut disk = Disk { text: Vec::new(), room };
            let mut lines = Lines::default();
            let mut write = |disk: &mut Disk| {
                let report = (lines.unreported > 0).then_some(report);
                lines.record(disk, report, line);
                (lines.written, lines.lost, lines.unreported)
            };
            write(&mut disk);
            write(&mut disk);
            write(&mut disk);
            disk.room = usize::MAX;
            let (written, lost, unreported) = write(&mut disk);
            let text = String::from_utf8(disk.text).unwrap();
            assert_eq!(written, text.len() as u64, "{room}: {text}");
            assert!(lost > 0 && unreported == 0, "{room}: {text}");
            assert!(text.ends_with(&format!("\n{report}{line}")) || room == 0, "{room}: {text}");
            let whole = |text: &&str| serde_json::from_str::<Value>(text).is_ok();
            assert!(text.lines().filter(whole).count() >= 2, "{room}: {text}");
        }
    }
}
