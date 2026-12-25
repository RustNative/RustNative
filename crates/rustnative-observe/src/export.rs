//! Exporters: where spans and logs go.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

pub use crate::otlp::{Flushed, OtlpExporter, otlp_logs, otlp_traces};
use crate::trace::{Level, LogRecord, SpanRecord, now_ns};

/// A destination for telemetry. A [`crate::Tracer`] calls it only while the
/// person consents.
///
/// `service` is a literal of the program, as a tracer's is: it is written
/// into every record, and [`OtlpExporter`] counts losses under it.
pub trait Exporter: Send + Sync {
    /// A finished span.
    fn span(&self, service: &'static str, span: &SpanRecord);
    /// A log record.
    fn log(&self, service: &'static str, log: &LogRecord);
}

/// A shared exporter: keep an `Arc` to ask a [`FileExporter`] the tracer
/// writes to what it lost.
impl<E: Exporter + ?Sized> Exporter for Arc<E> {
    fn span(&self, service: &'static str, span: &SpanRecord) {
        (**self).span(service, span);
    }
    fn log(&self, service: &'static str, log: &LogRecord) {
        (**self).log(service, log);
    }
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

/// One JSON object per line on standard output. A line that cannot be
/// written (a closed pipe) is lost.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdoutExporter;

impl StdoutExporter {
    fn write(value: &Value) {
        // Not `println!`, which panics when standard output is closed: an
        // exporter must not fail the instrumented code.
        writeln!(io::stdout(), "{value}").ok();
    }
}

impl Exporter for StdoutExporter {
    fn span(&self, service: &'static str, span: &SpanRecord) {
        Self::write(&json!({ "service": service, "span": span }));
    }
    fn log(&self, service: &'static str, log: &LogRecord) {
        Self::write(&json!({ "service": service, "log": log }));
    }
}

/// One JSON object per line, appended to a file that is replaced when it is
/// full: the lines before are kept in one other file, named with `.1` after
/// it, so the two together stay under twice the size given.
///
/// - **Lines that could not be written** are counted, and a record of how
///   many comes before the next line that can be. A line cut short (a full
///   disk) stays, and the next begins on a line of its own, also when an
///   earlier process left it: a reader skips one that is not JSON.
/// - **Only a regular file is replaced.** A link, a device or a pipe
///   (`/dev/stdout`) is written to without a limit.
/// - **The new file has the old one's permissions**, not its owner or an
///   access list set on the file itself.
/// - **When the file beside it cannot be replaced**, a full file takes no
///   more lines, and they are lost: the limit holds.
/// - **One exporter to a file.** Two that write to the same one replace it
///   under each other, and lose lines without counting them.
pub struct FileExporter {
    log: Mutex<LogFile>,
}

struct LogFile {
    file: File,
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
                let mut full = self.path.clone().into_os_string();
                full.push(".1");
                std::fs::rename(&self.path, full)?;
            }
            // Already moved, by a call that then could not make the new file.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let permissions = self.file.metadata()?.permissions();
        // A new file or none: nothing put there meanwhile is followed.
        let file = OpenOptions::new().append(true).create_new(true).open(&self.path)?;
        if let Err(error) = file.set_permissions(permissions) {
            // Gone again, so that the next line tries once more, and does
            // not move an empty file over the full one.
            std::fs::remove_file(&self.path).ok();
            return Err(error);
        }
        self.file = file;
        self.lines.written = 0;
        self.lines.torn = false;
        Ok(())
    }

    fn record(&mut self, service: &str, line: &Value) {
        let line = format!("{line}\n");
        let report = (self.lines.unreported > 0).then(|| {
            let report = lost_record(self.lines.unreported);
            format!("{}\n", json!({ "service": service, "log": report }))
        });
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
    /// single line longer than that is still written, alone.
    ///
    /// # Errors
    ///
    /// The file cannot be opened.
    pub fn open(path: impl AsRef<Path>, max_bytes: u64) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let entry = file.metadata()?;
        let written = entry.len();
        // An earlier process may have stopped inside a line.
        let torn = entry.is_file() && written > 0 && !ends_a_line(path.as_path()).unwrap_or(false);
        let lines = Lines { written, torn, ..Lines::default() };
        Ok(Self { log: Mutex::new(LogFile { file, path, max_bytes, lines }) })
    }

    /// How many records could not be written (a full disk, a file another
    /// program holds).
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).lines.lost
    }

    fn write(&self, service: &str, line: &Value) {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).record(service, line);
    }
}

impl Exporter for FileExporter {
    fn span(&self, service: &'static str, span: &SpanRecord) {
        self.write(service, &json!({ "service": service, "span": span }));
    }
    fn log(&self, service: &'static str, log: &LogRecord) {
        self.write(service, &json!({ "service": service, "log": log }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
