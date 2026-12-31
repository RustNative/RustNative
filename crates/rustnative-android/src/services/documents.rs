//! Writing another application's document so that nothing the person wrote
//! is lost on the way (L3-F37).
//!
//! A provider empties a document and then takes the new bytes; it has no
//! rename that would replace it in one step. So before the document is
//! touched, both versions are in the application's private files and on the
//! disk: `<name>.new`, `<name>.old`, and `<name>.json`, which says whose they
//! are. They go once the provider took the new bytes, or the old ones again.
//! What a crash cut off is settled at the next start, or when the document
//! is next read or written. What cannot be, or is somebody else's by now, is
//! set aside: copied to `aside-<time>-<n>-<name>`, out of the way of the next
//! write. Android lets no application make a hard link, so for that moment
//! both versions take their room twice.
//!
//! They are a person's text: they are in a directory no backup and no
//! transfer to another device takes along, and neither they nor a document's
//! address is written to the log.
//!
//! `<name>` is a digest of the document's URI, and `<name>.lock` is locked
//! while one of the application's threads or processes is at it: a lock ends
//! with its process, so what is not locked was left behind.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rustnative_core::ServiceError;
use rustnative_core::fs::{create_private_file, note, write_atomic_private};

#[cfg(target_os = "android")]
use crate::looper::lock_file;

/// How many writes that could not be settled are kept; one more drops the
/// oldest.
pub(crate) const KEPT: usize = 16;

/// How a document could not be read.
#[derive(Debug)]
pub(crate) enum Unread {
    /// It was not opened: there is no grant to read it, or no document.
    Closed(String),
    /// It was, and then the provider, or the copy, failed.
    Broken(String),
}

/// Who has the documents.
pub(crate) trait Provider {
    /// Copies the document at `uri` into the file `to`, and flushes it.
    fn copy_out(&self, uri: &str, to: &Path) -> Result<(), Unread>;

    /// Replaces the document at `uri` with the file `from`.
    fn copy_in(&self, uri: &str, from: &Path) -> Result<(), ServiceError>;
}

/// The documents of `provider`, with what is kept of them in `directory`.
#[derive(Debug, Clone)]
pub(crate) struct Documents<P> {
    directory: PathBuf,
    provider: P,
}

/// A write that was cut off or failed, and that could neither be finished
/// nor taken back: its document's provider refuses, the document is gone, or
/// somebody has changed it since. It is kept until it is discarded, or until
/// 16 newer ones are.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnsettledDocument {
    /// The document's `content://` URI.
    pub uri: String,
    /// The file with the bytes that were to be written.
    pub new: PathBuf,
    /// The file with the bytes the document had, if it could be read.
    pub old: Option<PathBuf>,
}

impl UnsettledDocument {
    /// Deletes both files. The document stays as it is.
    ///
    /// # Errors
    ///
    /// A file could not be deleted.
    pub fn discard(self) -> Result<(), ServiceError> {
        Entry::of(&self.new.with_extension("")).remove().map_err(kept_failed)
    }
}

fn kept_failed(error: std::io::Error) -> ServiceError {
    ServiceError::new(format!("the application's own copy of the document: {error}"))
        .with_source(error)
}

/// The files of one write.
struct Entry {
    new: PathBuf,
    old: PathBuf,
    /// What the document holds, read to be compared.
    now: PathBuf,
    record: PathBuf,
}

/// Whose files they are.
struct Record {
    uri: String,
    /// Whether the old bytes are there.
    old: bool,
    /// Whether the document is to have its old bytes again: the application
    /// was told that the write failed.
    back: bool,
    /// Seconds since 1970.
    time: u64,
}

impl Entry {
    fn of(stem: &Path) -> Self {
        let file = |extension| stem.with_extension(extension);
        Self { new: file("new"), old: file("old"), now: file("now"), record: file("json") }
    }

    fn remove(&self) -> std::io::Result<()> {
        // The record first: without it the others are nobody's.
        for file in [&self.record, &self.new, &self.old, &self.now] {
            remove(file)?;
        }
        Ok(())
    }

    fn read(&self) -> Option<Record> {
        let text = std::fs::read(&self.record).ok()?;
        let record: serde_json::Value = serde_json::from_slice(&text).ok()?;
        Some(Record {
            uri: record["uri"].as_str()?.to_owned(),
            old: record["old"].as_bool()?,
            back: record["back"].as_bool()?,
            time: record["time"].as_u64()?,
        })
    }

    fn write(&self, record: &Record) -> std::io::Result<()> {
        let Record { uri, old, back, time } = record;
        let text = serde_json::json!({ "uri": uri, "old": old, "back": back, "time": time });
        write_atomic_private(&self.record, text.to_string().as_bytes())
    }
}

/// Removes `path`; one that is not there is not an error.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => removed.inspect(|()| note("remove", path)),
    }
}

/// A stable name for `uri` (FNV-1a).
fn name(uri: &str) -> String {
    let hash = uri.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

impl<P: Provider> Documents<P> {
    pub(crate) fn new(directory: PathBuf, provider: P) -> Self {
        Self { directory, provider }
    }

    fn entry(&self, uri: &str) -> Entry {
        Entry::of(&self.directory.join(name(uri)))
    }

    /// Replaces the document at `uri` with `bytes`. After an error it has
    /// its old bytes, or what was kept says which it should have.
    pub(crate) fn write(&self, uri: &str, bytes: &[u8]) -> Result<(), ServiceError> {
        std::fs::create_dir_all(&self.directory).map_err(kept_failed)?;
        let _lock = Lock::wait(&self.directory, &name(uri)).map_err(kept_failed)?;
        let entry = self.entry(uri);
        if entry.record.exists() {
            drop(self.settle(&entry));
            if entry.record.exists() {
                // This write is what the document is to hold now; what an
                // earlier one kept is out of its way.
                self.set_aside(&entry).map_err(kept_failed)?;
            }
        }
        let record = match self.keep(&entry, uri, bytes) {
            Ok(record) => record,
            Err(error) => {
                // Nothing is lost: the document was not opened for writing.
                log_failure(entry.remove());
                return Err(error);
            }
        };
        let Err(error) = self.provider.copy_in(uri, &entry.new) else {
            log_failure(entry.remove());
            return Ok(());
        };
        let back = Record { back: record.old, ..record };
        log_failure(entry.write(&back));
        if back.old && self.provider.copy_in(uri, &entry.old).is_ok() {
            log_failure(entry.remove());
            let said = format!("{error}; the document has its old contents");
            return Err(ServiceError::new(said).with_source(error));
        }
        self.bound();
        Err(ServiceError::new(format!(
            "{error}; the document may hold a part of what was written, and what it should hold \
             is kept (`unsettled_documents`)"
        ))
        .with_source(error))
    }

    /// Both versions on the disk, and the record of them last.
    fn keep(&self, entry: &Entry, uri: &str, bytes: &[u8]) -> Result<Record, ServiceError> {
        write_atomic_private(&entry.new, bytes).map_err(kept_failed)?;
        let old = match self.provider.copy_out(uri, &entry.old) {
            Ok(()) => true,
            // A grant to write alone, or a document that is only now made.
            Err(Unread::Closed(_)) => {
                remove(&entry.old).map_err(kept_failed)?;
                false
            }
            Err(Unread::Broken(error)) => {
                return Err(ServiceError::new(format!(
                    "{uri} was not written, as no copy of it could be made first: {error}"
                )));
            }
        };
        let record = Record { uri: uri.to_owned(), old, back: false, time: seconds() };
        entry.write(&record).map_err(kept_failed)?;
        Ok(record)
    }

    /// Settles what an earlier write of the document at `uri` left, before
    /// it is read.
    pub(crate) fn before_reading(&self, uri: &str) -> Result<(), ServiceError> {
        let entry = self.entry(uri);
        if !entry.record.exists() {
            return Ok(());
        }
        let _lock = Lock::wait(&self.directory, &name(uri)).map_err(kept_failed)?;
        if entry.record.exists() { self.settle(&entry) } else { Ok(()) }
    }

    /// Settles everything a process left that is gone, and removes copies
    /// that no record names: they were never used, or are cut off themselves.
    pub(crate) fn settle_all(&self) {
        let mut stems: Vec<String> = files(&self.directory)
            .iter()
            .filter_map(|file| {
                // A temporary file is `.<name>.new.<process>-<n>.tmp`.
                Some(document_of(stem_of(file)?).to_owned())
            })
            .collect();
        stems.sort();
        stems.dedup();
        for stem in stems {
            let Ok(Some(_lock)) = Lock::try_now(&self.directory, &stem) else { continue };
            let entry = Entry::of(&self.directory.join(&stem));
            if entry.record.exists() && self.settle(&entry).is_err() {
                rustnative_core::log::error(
                    "rustnative: a write to a document was cut off and could not be settled; it \
                     is kept (`unsettled_documents`)",
                );
            }
            for file in files(&self.directory) {
                let nobodys = stem_of(&file).is_some_and(|its| {
                    document_of(its) == stem
                        && !Entry::of(&self.directory.join(its)).record.exists()
                        && file.extension().is_none_or(|extension| extension != "lock")
                });
                if nobodys {
                    log_failure(remove(&file));
                }
            }
        }
        self.bound();
    }

    /// Finishes the write `entry` is the record of, or takes it back. An
    /// error: neither could be done, and it is kept.
    fn settle(&self, entry: &Entry) -> Result<(), ServiceError> {
        let Some(record) = entry.read() else {
            // Not a record: no write of ours came to touching a document.
            return entry.remove().map_err(kept_failed);
        };
        let uri = &record.uri;
        let read = self.provider.copy_out(uri, &entry.now);
        let settled = match read {
            Err(Unread::Closed(error) | Unread::Broken(error)) => {
                Err(ServiceError::new(format!("{uri} cannot be read: {error}")))
            }
            Ok(()) => self.finish(entry, record),
        };
        log_failure(remove(&entry.now));
        settled
    }

    fn finish(&self, entry: &Entry, mut record: Record) -> Result<(), ServiceError> {
        let ours = if record.old {
            // The old bytes may have been on their way back.
            cut_off(&entry.now, &entry.new, Some(&entry.old))
                .and_then(|new| Ok(new || cut_off(&entry.now, &entry.old, Some(&entry.new))?))
        } else {
            cut_off(&entry.now, &entry.new, None)
        };
        if !ours.map_err(kept_failed)? {
            // Somebody has written it since. It is theirs, and whole: where
            // there is no room to set the copies aside, they stay where they
            // are, and the document can be read all the same.
            log_failure(self.set_aside(entry));
            rustnative_core::log::error(
                "rustnative: a document has changed since a write to it was cut off; it stays as \
                 it is, and both earlier versions are kept (`unsettled_documents`)",
            );
            return Ok(());
        }
        let to = if record.back { &entry.old } else { &entry.new };
        let mut written = if same(&entry.now, to).unwrap_or(false) {
            Ok(())
        } else {
            self.provider.copy_in(&record.uri, to)
        };
        if written.is_err() && !record.back && record.old {
            record.back = true;
            log_failure(entry.write(&record));
            written = self.provider.copy_in(&record.uri, &entry.old);
        }
        written.and_then(|()| entry.remove().map_err(kept_failed))
    }

    /// Keeps `entry` under a name that no write uses or settles again. Until
    /// its record has that name, on the disk, everything is where it was; a
    /// copy without a record counts for nothing. After an error it is the one
    /// or the other.
    fn set_aside(&self, entry: &Entry) -> std::io::Result<()> {
        let stem = entry.record.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let aside = (0..u32::MAX)
            .map(|n| self.directory.join(format!("{ASIDE}{:010}-{n}-{stem}", seconds())))
            .find(|aside| !aside.with_extension("json").exists());
        let Some(aside) = aside.as_deref().map(Entry::of) else { return Ok(()) };
        // What the document holds takes room too, and is no longer needed.
        remove(&entry.now)?;
        let moved = copy(&entry.new, &aside.new)
            .and_then(|()| copy(&entry.old, &aside.old))
            .and_then(|()| flush_names(&self.directory))
            .and_then(|()| std::fs::rename(&entry.record, &aside.record));
        if let Err(error) = moved {
            // Most likely there is no room, and half a copy takes some.
            log_failure(remove(&aside.new));
            log_failure(remove(&aside.old));
            return Err(error);
        }
        note("rename to", &aside.record);
        flush_names(&self.directory)?;
        entry.remove()?;
        self.bound();
        Ok(())
    }

    /// The writes that are kept and that nobody is at, oldest first.
    fn kept(&self) -> Vec<(u64, Entry, Record)> {
        let mut kept: Vec<_> = files(&self.directory)
            .into_iter()
            .filter(|file| file.extension().is_some_and(|extension| extension == "json"))
            .filter_map(|file| {
                let entry = Entry::of(&file.with_extension(""));
                let record = entry.read()?;
                Some((record.time, entry, record))
            })
            .collect();
        kept.sort_by(|a, b| (a.0, &a.1.record).cmp(&(b.0, &b.1.record)));
        kept
    }

    fn bound(&self) {
        let kept = self.kept();
        let over = kept.len().saturating_sub(KEPT);
        for (_, entry, _) in kept.into_iter().take(over) {
            rustnative_core::log::error(&format!(
                "rustnative: more than {KEPT} writes to documents could not be settled; the \
                 oldest is dropped"
            ));
            log_failure(entry.remove());
        }
    }

    /// What could be neither finished nor taken back, oldest first.
    pub(crate) fn unsettled(&self) -> Vec<UnsettledDocument> {
        let at_rest = |entry: &Entry| {
            let stem = entry.record.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            stem.starts_with(ASIDE) || matches!(Lock::try_now(&self.directory, &stem), Ok(Some(_)))
        };
        self.kept()
            .into_iter()
            .filter(|(_, entry, _)| at_rest(entry))
            .map(|(_, entry, record)| UnsettledDocument {
                uri: record.uri,
                new: entry.new,
                old: record.old.then_some(entry.old),
            })
            .collect()
    }
}

/// What the name of an entry that is set aside starts with.
const ASIDE: &str = "aside-";

/// The entry `file` is of: a temporary one is `.<name>.new.<process>-<n>.tmp`.
fn stem_of(file: &Path) -> Option<&str> {
    file.file_name()?.to_str()?.trim_start_matches('.').split('.').next()
}

/// The document's `<name>`, by which it is locked, of an entry's stem.
fn document_of(stem: &str) -> &str {
    let aside = stem.strip_prefix(ASIDE).and_then(|rest| rest.rsplit('-').next());
    aside.unwrap_or(stem)
}

/// Copies `from` to `to`, over what a process that died may have left there,
/// and flushes it. One that is not there has no copy.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut from = match std::fs::File::open(from) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        opened => opened?,
    };
    remove(to)?;
    let mut copy = create_private_file(to)?;
    std::io::copy(&mut from, &mut copy)?;
    copy.sync_all()?;
    note("flush", to);
    Ok(())
}

/// Flushes which names `directory` has.
fn flush_names(directory: &Path) -> std::io::Result<()> {
    // Windows opens no directory as a file, and only this module's tests run
    // there.
    if cfg!(unix) {
        std::fs::File::open(directory)?.sync_all()?;
    }
    note("flush", directory);
    Ok(())
}

fn files(directory: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(directory)
        .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

fn log_failure(done: std::io::Result<()>) {
    if let Err(error) = done {
        // Only what kind of failure it was: the message could name the file.
        rustnative_core::log::error(&format!(
            "rustnative: the application's copy of a document: {:?}",
            error.kind()
        ));
    }
}

fn same(a: &Path, b: &Path) -> std::io::Result<bool> {
    Ok(std::fs::metadata(a)?.len() == std::fs::metadata(b)?.len()
        && common(a, b)? == std::fs::metadata(a)?.len())
}

/// How many bytes `a` and `b` have in common from their beginning.
fn common(a: &Path, b: &Path) -> std::io::Result<u64> {
    let mut a = BufReader::new(std::fs::File::open(a)?).bytes();
    let mut b = BufReader::new(std::fs::File::open(b)?).bytes();
    let mut common = 0;
    while let (Some(one), Some(other)) = (a.next().transpose()?, b.next().transpose()?) {
        if one != other {
            break;
        }
        common += 1;
    }
    Ok(common)
}

/// Whether `now` is what a write of `new` over `old` may leave when it is cut
/// off: a beginning of `new`, all or none of it included, and behind it
/// nothing, or what `old` has there when its provider did not empty it. An
/// empty document is a beginning too. The record of a write is made just
/// before the document is opened, and goes with the first attempt that
/// succeeds, so one the person emptied since is filled once at the most.
fn cut_off(now: &Path, new: &Path, old: Option<&Path>) -> std::io::Result<bool> {
    let length = std::fs::metadata(now)?.len();
    let begun = common(now, new)?;
    if begun == length {
        return Ok(true);
    }
    let Some(old) = old else { return Ok(false) };
    if std::fs::metadata(old)?.len() != length {
        return Ok(false);
    }
    let tail = |path: &Path| -> std::io::Result<Vec<u8>> {
        use std::io::Seek;
        let mut file = std::fs::File::open(path)?;
        file.seek(std::io::SeekFrom::Start(begun))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(tail)
    };
    Ok(tail(now)? == tail(old)?)
}

/// Held while a document is written or settled.
struct Lock {
    path: PathBuf,
    _file: std::fs::File,
}

impl Lock {
    fn wait(directory: &Path, name: &str) -> std::io::Result<Self> {
        loop {
            if let Some(lock) = Self::take(directory, name, true)? {
                return Ok(lock);
            }
        }
    }

    /// `None` while somebody has it.
    fn try_now(directory: &Path, name: &str) -> std::io::Result<Option<Self>> {
        Self::take(directory, name, false)
    }

    fn take(directory: &Path, name: &str, wait: bool) -> std::io::Result<Option<Self>> {
        let path = directory.join(name).with_extension("lock");
        let file =
            std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&path)?;
        // Who had it removed the file as it let go: what is locked then has
        // no name, and the next to come would lock another.
        Ok((lock_file(&file, wait)? && is_at(&file, &path)).then_some(Self { path, _file: file }))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Before the file closes, which is what lets go.
        log_failure(remove(&self.path));
    }
}

#[cfg(unix)]
fn is_at(file: &std::fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(file), Ok(path)) = (file.metadata(), std::fs::metadata(path)) else { return false };
    (file.dev(), file.ino()) == (path.dev(), path.ino())
}

#[cfg(not(unix))]
fn is_at(_: &std::fs::File, _: &Path) -> bool {
    true
}

/// Elsewhere only this module's tests write, one at a time: a file that is
/// there is theirs.
#[cfg(not(target_os = "android"))]
fn lock_file(file: &std::fs::File, _: bool) -> std::io::Result<bool> {
    file.metadata().map(|_| true)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;

    use rustnative_core::ServiceError;

    use super::{ASIDE, Documents, KEPT, Provider, Unread};

    const URI: &str = "content://notes/1";
    const OLD: &[u8] = b"what the person wrote";
    const NEW: &[u8] = b"what the person wrote, and more of it";

    /// What the next write to a document comes to.
    #[derive(Clone, Copy)]
    enum Fate {
        /// It is refused before anything is touched.
        Refused,
        /// The document has this many of the bytes, and the provider fails.
        Cut(usize),
        /// The same, and the process ends there.
        Died(usize),
    }

    /// How the document cannot be read.
    type Why = fn(String) -> Unread;

    /// One document, and what happens to it.
    #[derive(Default)]
    struct Fake {
        document: RefCell<Option<Vec<u8>>>,
        fates: RefCell<Vec<Fate>>,
        unreadable: RefCell<Option<Why>>,
    }

    impl Provider for &Fake {
        fn copy_out(&self, _: &str, to: &Path) -> Result<(), Unread> {
            if let Some(why) = *self.unreadable.borrow() {
                return Err(why("no".into()));
            }
            let document = self.document.borrow();
            let document = document.as_ref().ok_or_else(|| Unread::Closed("gone".into()))?;
            std::fs::write(to, document).map_err(|error| Unread::Broken(error.to_string()))
        }

        fn copy_in(&self, _: &str, from: &Path) -> Result<(), ServiceError> {
            let bytes = std::fs::read(from).expect("the copy is there");
            let fate = self.fates.borrow_mut().pop();
            let (length, died) = match fate {
                None => (bytes.len(), false),
                Some(Fate::Refused) => return Err(ServiceError::new("refused")),
                Some(Fate::Cut(length)) => (length, false),
                Some(Fate::Died(length)) => (length, true),
            };
            *self.document.borrow_mut() = Some(bytes[..length].to_vec());
            assert!(!died, "the process ends here");
            fate.map_or(Ok(()), |_| Err(ServiceError::new("the provider failed")))
        }
    }

    impl Fake {
        fn holding(bytes: &[u8]) -> Self {
            Self { document: RefCell::new(Some(bytes.to_vec())), ..Self::default() }
        }

        fn holds(&self, bytes: &[u8]) -> bool {
            self.document.borrow().as_deref() == Some(bytes)
        }
    }

    /// A directory of the test's own, gone with it.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("rustnative-documents-{name}-{}", std::process::id()));
            drop(std::fs::remove_dir_all(&path));
            Self(path)
        }

        fn files(&self) -> usize {
            super::files(&self.0).len()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    /// Writes [`NEW`] in a process that dies in the middle.
    fn die(documents: &Documents<&Fake>, after: usize) {
        documents.provider.fates.borrow_mut().push(Fate::Died(after));
        let write = std::panic::AssertUnwindSafe(|| documents.write(URI, NEW));
        std::panic::catch_unwind(write).expect_err("the process ends");
    }

    #[test]
    fn a_write_that_fails_half_way_puts_the_old_document_back() {
        let scratch = Scratch::new("half-way");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        documents.write(URI, NEW).expect("written");
        assert!(fake.holds(NEW));
        assert_eq!(scratch.files(), 0, "and nothing is kept");
        fake.fates.borrow_mut().push(Fate::Cut(5));
        let error = documents.write(URI, b"something else").expect_err("half way");
        assert!(error.to_string().contains("has its old contents"), "{error}");
        assert!(fake.holds(NEW));
        assert_eq!(scratch.files(), 0, "and nothing is kept");
    }

    #[test]
    fn what_a_dead_process_cut_off_is_finished() {
        let scratch = Scratch::new("dead");
        for after in [0, 5, OLD.len(), NEW.len()] {
            let fake = Fake::holding(OLD);
            let documents = Documents::new(scratch.0.clone(), &fake);
            die(&documents, after);
            documents.settle_all();
            assert!(fake.holds(NEW), "cut off after {after}, at the next start");
            assert_eq!(scratch.files(), 0, "cut off after {after}: nothing is kept");
            *fake.document.borrow_mut() = Some(OLD.to_vec());
            die(&documents, after);
            documents.before_reading(URI).expect("settled");
            assert!(fake.holds(NEW), "cut off after {after}, when it is read");
        }
    }

    #[test]
    fn a_failure_the_application_was_told_of_is_not_finished_later() {
        let scratch = Scratch::new("told");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        // The new bytes fail, and so do the old ones after them.
        *fake.fates.borrow_mut() = vec![Fate::Cut(3), Fate::Cut(5)];
        let error = documents.write(URI, NEW).expect_err("both fail");
        assert!(error.to_string().contains("unsettled_documents"), "{error}");
        let kept = documents.unsettled();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0].new).expect("kept"), NEW);
        assert_eq!(std::fs::read(kept[0].old.as_ref().expect("kept")).expect("kept"), OLD);
        documents.settle_all();
        assert!(fake.holds(OLD), "the old document, as the application was told");
        assert_eq!(scratch.files(), 0);
    }

    #[test]
    fn a_document_somebody_changed_since_is_theirs() {
        let scratch = Scratch::new("theirs");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        *fake.document.borrow_mut() = Some(b"what the other application wrote".to_vec());
        documents.settle_all();
        assert!(fake.holds(b"what the other application wrote"));
        let kept = documents.unsettled();
        assert_eq!(kept.len(), 1, "both earlier versions are kept");
        assert_eq!(std::fs::read(&kept[0].new).expect("kept"), NEW);
        documents.write(URI, b"next").expect("the next write goes on");
        assert!(fake.holds(b"next"));
        for document in documents.unsettled() {
            document.discard().expect("discarded");
        }
        assert_eq!(scratch.files(), 0);
    }

    /// Puts `make` where the next minute's copies of [`URI`]'s go.
    fn in_the_way(scratch: &Scratch, kind: &str, make: impl Fn(&Path)) {
        for second in 0..60 {
            let time = super::seconds() + second;
            let stem = format!("{ASIDE}{time:010}-0-{}", super::name(URI));
            make(&scratch.0.join(stem).with_extension(kind));
        }
    }

    // A process that dies shows no order: what a power cut leaves does.
    #[test]
    fn what_is_set_aside_is_on_the_disk_before_the_first_copies_go() {
        let scratch = Scratch::new("order");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        *fake.document.borrow_mut() = Some(b"theirs".to_vec());
        let steps = rustnative_core::fs::recorded(&scratch.0, || {
            documents.before_reading(URI).expect("theirs");
        });
        let name = super::name(URI);
        let steps: Vec<String> = steps
            .iter()
            .map(|step| match step.split_once(ASIDE) {
                Some((what, aside)) => {
                    format!("{what}aside{}", aside.split_once(&name).expect("the document's").1)
                }
                None => step.replace(&name, "first"),
            })
            .collect();
        assert_eq!(
            steps,
            [
                "remove first.now",
                "flush aside.new",
                "flush aside.old",
                "flush the folder",
                "rename to aside.json",
                "flush the folder",
                "remove first.new",
                "remove first.old",
                "remove first.lock",
            ]
        );
    }

    #[test]
    fn a_copy_cut_off_half_way_counts_for_nothing() {
        let scratch = Scratch::new("half-copy");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        in_the_way(&scratch, "new", |half| std::fs::write(half, b"wh").expect("half a copy"));
        assert_eq!(documents.unsettled().len(), 1, "a copy without a record is none");
        *fake.document.borrow_mut() = Some(b"theirs".to_vec());
        documents.before_reading(URI).expect("theirs");
        let kept = documents.unsettled();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0].new).expect("kept"), NEW, "whole, over the half");
        assert_eq!(std::fs::read(kept[0].old.as_ref().expect("kept")).expect("kept"), OLD);
        documents.settle_all();
        assert_eq!(scratch.files(), 3, "the next start removes the others, and only them");
        assert_eq!(documents.unsettled(), kept);
    }

    #[test]
    fn without_room_to_set_it_aside_a_document_is_read_and_nothing_is_lost() {
        let scratch = Scratch::new("no-room");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        // The second copy fails, after the first is made.
        in_the_way(&scratch, "old", |full| std::fs::create_dir(full).expect("in the way"));
        *fake.document.borrow_mut() = Some(b"theirs".to_vec());
        documents.before_reading(URI).expect("theirs, and whole");
        documents.write(URI, b"next").expect_err("no room for its copies either");
        assert!(fake.holds(b"theirs"), "the document was not touched");
        assert_eq!(scratch.files(), 60 + 3, "no half of a copy is left");
        let kept = documents.unsettled();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0].new).expect("kept"), NEW);
        assert_eq!(std::fs::read(kept[0].old.as_ref().expect("kept")).expect("kept"), OLD);
        for full in super::files(&scratch.0).iter().filter(|file| file.is_dir()) {
            std::fs::remove_dir(full).expect("room again");
        }
        documents.write(URI, b"next").expect("written");
        assert!(fake.holds(b"next"));
        assert_eq!(documents.unsettled().len(), 1, "and what was kept still is");
    }

    #[test]
    fn a_document_emptied_on_purpose_is_filled_once_at_the_most() {
        let scratch = Scratch::new("emptied");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        *fake.document.borrow_mut() = Some(Vec::new());
        documents.settle_all();
        assert!(fake.holds(NEW));
        *fake.document.borrow_mut() = Some(Vec::new());
        documents.settle_all();
        documents.before_reading(URI).expect("nothing to settle");
        assert!(fake.holds(b""), "the write is settled, and stays so");
    }

    #[test]
    fn a_grant_that_is_gone_keeps_both_versions_and_says_so() {
        let scratch = Scratch::new("grant");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        die(&documents, 5);
        *fake.unreadable.borrow_mut() = Some(Unread::Closed);
        documents.settle_all();
        assert_eq!(documents.unsettled().len(), 1);
        documents.before_reading(URI).expect_err("a part of a document is not read as one");
        *fake.unreadable.borrow_mut() = None;
        documents.settle_all();
        assert!(fake.holds(NEW), "once it is there again");
        assert_eq!(scratch.files(), 0);
    }

    #[test]
    fn a_document_no_copy_can_be_made_of_is_not_touched() {
        let scratch = Scratch::new("no-copy");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        *fake.unreadable.borrow_mut() = Some(Unread::Broken);
        let error = documents.write(URI, NEW).expect_err("no copy");
        assert!(error.to_string().contains("was not written"), "{error}");
        assert!(fake.holds(OLD));
        assert_eq!(scratch.files(), 0);
        // One that was never readable, or is only now made, is written.
        *fake.unreadable.borrow_mut() = Some(Unread::Closed);
        documents.write(URI, NEW).expect("written");
        assert!(fake.holds(NEW));
    }

    #[test]
    fn no_more_than_so_many_are_kept() {
        let scratch = Scratch::new("bound");
        let fake = Fake::holding(OLD);
        let documents = Documents::new(scratch.0.clone(), &fake);
        for n in 0..KEPT + 3 {
            *fake.fates.borrow_mut() = vec![Fate::Refused, Fate::Cut(1)];
            documents.write(&format!("content://notes/{n}"), NEW).expect_err("both fail");
        }
        assert_eq!(documents.unsettled().len(), KEPT);
        assert_eq!(scratch.files(), 3 * KEPT, "a record and two versions of each");
    }
}
