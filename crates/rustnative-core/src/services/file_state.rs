//! Persisted component state on disk: the crash-safe file store every
//! desktop and mobile backend keeps its state in. A backend chooses the
//! directory (`%LOCALAPPDATA%\<id>\state` on Windows,
//! `$XDG_STATE_HOME/<id>/state` on Linux, the package's files on Android);
//! the format and its guarantees are this module's:
//!
//! - one file per key, `<hash>.state`, named by a 64-bit FNV-1a hash of the
//!   key and holding the key itself, a checksum, and the value; a hash
//!   collision reads as nothing stored;
//! - a value is written with [`crate::fs::write_atomic`] (a temporary file
//!   with a unique name, `fsync`, rename, directory `fsync`), so a crash
//!   leaves the old value or the new one, and two writers never share a
//!   temporary file;
//! - before the rename the committed file is kept as `<hash>.prev`: on a
//!   disk that loses a rename's data (a torn sector, a filesystem that does
//!   not order the rename after the write), a damaged `.state` reads as the
//!   previous value, never as a shorter one or as nothing. The damaged file
//!   is moved to `quarantine/` and the loss is reported
//!   ([`StateStore::load_reporting`]) and written to the error log, both with
//!   the place and nothing of what the file holds;
//! - a damaged file with no previous value to fall back on is moved to
//!   `quarantine/`, and its load fails once, saying so: the failure is
//!   reported, and the bytes are kept for whoever wants to recover them.
//!
//! # Several writers
//!
//! Whoever writes (a save, a removal, an update, moving a damaged file away)
//! holds `store.lock`, an empty file in the store's directory, so the threads
//! and the processes that share a directory write one after the other, and
//! [`StateStore::update`] is one step for all of them. Reads do not wait.
//!
//! - The lock is the operating system's: on Windows the file held open with
//!   no sharing, on Unix `flock`. It ends with the process, however that
//!   ends. The file itself stays; deleting it while a writer holds it would
//!   let a second one in.
//! - A writer waits for it for at most two seconds, then fails, and nothing
//!   was written. A write takes milliseconds, so this happens when a process
//!   is stopped in the middle of one, or when the disk stalls: the writer
//!   waited for can then be another thread of the same process.
//! - **On a file system without locks** (some network and user-space ones
//!   refuse `flock`) `update` is an error, and saves and removals go on
//!   without the lock, as there is no update they could come between. One
//!   that grants a lock it does not share with other machines cannot be told
//!   from one that does: do not share such a directory between machines.
//!
//! # Versions
//!
//! Version 1 (`RNS1`) is [`MAGIC`], the FNV-1a of the rest, then the key's
//! length (little-endian `u32`), the key, and the value. Version 0, written
//! by the Windows store before the checksum, is the same without the first
//! twelve bytes; it is still read. Frozen examples of both are in
//! `tests/fixtures/state/`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::lock::Lock;
use crate::persistence::{WRITER_WAIT, Writing, busy};
use crate::{ServiceError, StateChange, StateStore};

const EXTENSION: &str = "state";
const PREVIOUS: &str = "prev";
const QUARANTINE: &str = "quarantine";
/// The file whoever writes holds locked.
// ponytail: one for the directory; one a key if writers ever wait on it.
const LOCK: &str = "store.lock";
/// How often a writer asks again for a lock another process holds.
const ASK_AGAIN: Duration = Duration::from_millis(2);
/// The marker starting a version 1 file. No version 0 file starts with it:
/// there, the first four bytes are the key's length, and a key is never
/// 827 MB long.
const MAGIC: &[u8; 4] = b"RNS1";

/// A [`StateStore`] that keeps each key in its own crash-safe file.
#[derive(Debug, Clone)]
pub struct FileStateStore {
    directory: PathBuf,
    /// The writers of this process that share this store wait here, in turn,
    /// rather than ask for the file over and over.
    writer: Arc<Lock<()>>,
}

impl FileStateStore {
    /// A store in `directory`, created if it does not exist; a temporary
    /// file a crashed write left there more than an hour ago is deleted.
    ///
    /// # Errors
    ///
    /// The directory could not be created or listed.
    pub fn in_directory(directory: impl Into<PathBuf>) -> Result<Self, ServiceError> {
        let directory = directory.into();
        fs::create_dir_all(&directory)
            .map_err(|error| io_error("create the state directory", error))?;
        crate::fs::sweep_abandoned(&directory)
            .map_err(|error| io_error("list the state directory", error))?;
        Ok(Self { directory, writer: Arc::default() })
    }

    /// The directory this store writes to.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path_for(&self, key: &str, extension: &str) -> PathBuf {
        self.directory.join(format!("{:016x}.{extension}", fnv1a(key.as_bytes())))
    }

    /// Runs `write` while no one else, in any process, writes to this
    /// directory. Where the file system has no locks it fails if the write
    /// `needs_lock`, and runs without one otherwise.
    fn writing<T>(
        &self,
        needs_lock: bool,
        write: impl FnOnce() -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let _writing = Writing::enter()?;
        // Of both waits together. A system with files to lock has a clock.
        let deadline = Instant::now() + WRITER_WAIT;
        let _turn = self.writer.try_lock_for(WRITER_WAIT).ok_or_else(busy)?;
        let path = self.directory.join(LOCK);
        let _locked = loop {
            match crate::fs::try_lock(&path) {
                Ok(Some(lock)) => break Some(lock),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(ASK_AGAIN),
                Ok(None) => return Err(busy()),
                Err(error) if error.kind() == io::ErrorKind::Unsupported && !needs_lock => {
                    break None;
                }
                Err(error) => return Err(io_error("lock the state directory", error)),
            }
        };
        write()
    }

    /// What the file at `path` holds for `key`.
    fn read(path: &Path, key: &str) -> Result<Read, ServiceError> {
        match crate::fs::retry_sharing(|| fs::read(path)) {
            Ok(bytes) => Ok(decode(&bytes, key)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Read::Absent),
            Err(error) => Err(io_error("read a state file", error)),
        }
    }

    /// Moves `path`, if it exists, into `quarantine/` under a name nothing
    /// there has yet.
    fn set_aside(&self, path: &Path) -> Result<Option<PathBuf>, ServiceError> {
        if !path.exists() {
            return Ok(None);
        }
        let folder = self.directory.join(QUARANTINE);
        fs::create_dir_all(&folder)
            .map_err(|error| io_error("create the quarantine directory", error))?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let target = (0..=u32::MAX)
            .map(|count| folder.join(format!("{name}.{count}")))
            .find(|target| !target.exists())
            .unwrap_or_else(|| folder.join(name.as_ref()));
        crate::fs::retry_sharing(|| fs::rename(path, &target))
            .map_err(|error| io_error("move a state file to quarantine", error))?;
        Ok(Some(target))
    }

    /// The value of `key`, moving damaged files away: for a writer. `report`
    /// is told when it is not the value that was saved last.
    fn recover(
        &self,
        key: &str,
        report: &mut dyn FnMut(ServiceError),
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        let current = self.path_for(key, EXTENSION);
        let previous = self.path_for(key, PREVIOUS);
        let damaged = match Self::read(&current, key)? {
            Read::Value(value) => return Ok(Some(value)),
            Read::Other => return Ok(None),
            Read::Absent => false,
            Read::Damaged => true,
        };
        match Self::read(&previous, key)? {
            // A save that stopped before its rename, or a damaged file:
            // the previous value is the last whole one.
            Read::Value(value) => {
                if damaged {
                    // A damaged file left in place is ignored the same way,
                    // and moved at the next load.
                    let kept = match self.set_aside(&current) {
                        Ok(Some(place)) => format!("it was moved to {}", place.display()),
                        Ok(None) => "it is gone".to_owned(),
                        Err(error) => {
                            format!("it is still at {} ({error})", current.display())
                        }
                    };
                    crate::log::error(&format!(
                        "rustnative: a state file was damaged; {kept}, and the value saved \
                         before it is used"
                    ));
                    report(ServiceError::new(format!(
                        "the state file for `{key}` was damaged; {kept}, and the value saved \
                         before it is used"
                    )));
                }
                Ok(Some(value))
            }
            Read::Absent | Read::Other if !damaged => Ok(None),
            _ => {
                let kept = self.set_aside(&current)?;
                let kept = kept.or(self.set_aside(&previous)?).unwrap_or_default();
                Err(ServiceError::new(format!(
                    "the state file for `{key}` was damaged; it was moved to {}",
                    kept.display()
                )))
            }
        }
    }

    fn write(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        let target = self.path_for(key, EXTENSION);
        let previous = self.path_for(key, PREVIOUS);
        match crate::fs::rename(&target, &previous) {
            // A first save, or another writer moved it a moment ago.
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error("keep the previous state file", error));
            }
            _ => {}
        }
        // Owner-only: state can hold what the person typed.
        crate::fs::write_atomic_private(&target, &encode(key, value))
            .map_err(|error| io_error("write a state file", error))
    }

    fn delete(&self, key: &str) -> Result<(), ServiceError> {
        // The previous value first: a crash of the process between the two
        // leaves the current one, never an older one in its place. A power
        // cut can: the folder is not flushed.
        for extension in [PREVIOUS, EXTENSION] {
            match crate::fs::retry_sharing(|| fs::remove_file(self.path_for(key, extension))) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_error("remove a state file", error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn put_aside(&self, key: &str) -> Result<(), ServiceError> {
        self.set_aside(&self.path_for(key, PREVIOUS))?;
        self.set_aside(&self.path_for(key, EXTENSION))?;
        Ok(())
    }
}

/// What one state file holds for a key.
enum Read {
    Value(Vec<u8>),
    /// No file at all.
    Absent,
    /// Another key's file: a hash collision.
    Other,
    /// Torn, bit-flipped, or not a state file.
    Damaged,
}

impl StateStore for FileStateStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.load_reporting(key, &mut |_| {})
    }

    fn load_reporting(
        &self,
        key: &str,
        report: &mut dyn FnMut(ServiceError),
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        match Self::read(&self.path_for(key, EXTENSION), key)? {
            Read::Value(value) => return Ok(Some(value)),
            Read::Other => return Ok(None),
            Read::Absent => match Self::read(&self.path_for(key, PREVIOUS), key)? {
                Read::Value(value) => return Ok(Some(value)),
                Read::Absent | Read::Other => return Ok(None),
                Read::Damaged => {}
            },
            Read::Damaged => {}
        }
        // Read again as a writer, so that what is moved away is the damaged
        // file and not a whole one written since.
        self.writing(false, || self.recover(key, report))
    }

    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.writing(false, || self.write(key, value))
    }

    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.writing(false, || self.delete(key))
    }

    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.writing(true, || match change(self.recover(key, &mut |_| {})?.as_deref()) {
            StateChange::Keep => Ok(()),
            StateChange::Save(value) => self.write(key, &value),
            StateChange::Remove => self.delete(key),
            StateChange::SetAside => self.put_aside(key),
        })
    }

    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        self.writing(false, || self.put_aside(key))
    }
}

fn encode(key: &str, value: &[u8]) -> Vec<u8> {
    let length = u32::try_from(key.len()).unwrap_or(u32::MAX);
    let mut body = Vec::with_capacity(4 + key.len() + value.len());
    body.extend_from_slice(&length.to_le_bytes());
    body.extend_from_slice(key.as_bytes());
    body.extend_from_slice(value);
    let mut bytes = Vec::with_capacity(12 + body.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&fnv1a(&body).to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

fn decode(bytes: &[u8], key: &str) -> Read {
    let body = if let Some(rest) = bytes.strip_prefix(MAGIC) {
        // The checksum covers everything after it, so a file cut short or
        // a flipped bit anywhere is caught.
        let Some(checksum) = rest.get(..8).and_then(|checksum| checksum.try_into().ok()) else {
            return Read::Damaged;
        };
        let body = &rest[8..];
        if fnv1a(body) != u64::from_le_bytes(checksum) {
            return Read::Damaged;
        }
        body
    } else {
        // Version 0.
        bytes
    };
    let length = body
        .get(..4)
        .and_then(|length| length.try_into().ok())
        .and_then(|length| usize::try_from(u32::from_le_bytes(length)).ok());
    match length.and_then(|length| Some((body.get(4..)?.get(..length)?, length))) {
        Some((stored, length)) if stored == key.as_bytes() => {
            Read::Value(body[4 + length..].to_vec())
        }
        Some(_) => Read::Other,
        None => Read::Damaged,
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn io_error(what: &str, error: std::io::Error) -> ServiceError {
    ServiceError::new(format!("could not {what}: {error}")).with_source(error)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir()
            .join(format!("rustnative-core-state-{name}-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    #[test]
    fn a_saved_value_loads_back_and_removing_it_forgets_it() {
        let store = FileStateStore::in_directory(scratch("round-trip")).unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap(), None);
        store.save("app::Root/list#scroll", b"120").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap().as_deref(), Some(&b"120"[..]));
        store.save("app::Root/list#scroll", b"240").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap().as_deref(), Some(&b"240"[..]));
        store.remove("app::Root/list#scroll").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap(), None);
    }

    #[test]
    fn a_torn_file_is_reported_and_kept_and_a_crash_leftover_is_ignored() {
        let directory = scratch("torn");
        let store = FileStateStore::in_directory(&directory).unwrap();
        store.save("key", b"the whole value").unwrap();
        let path = store.path_for("key", EXTENSION);
        let whole = fs::read(&path).unwrap();
        for cut in 0..whole.len() {
            fs::write(&path, &whole[..cut]).unwrap();
            let error = store.load("key").unwrap_err();
            assert!(error.to_string().contains("quarantine"), "cut at {cut}: {error}");
            assert_eq!(store.load("key").unwrap(), None, "reported once, cut at {cut}");
        }
        let kept = fs::read_dir(directory.join(QUARANTINE)).unwrap().count();
        assert_eq!(kept, whole.len(), "every damaged file was kept");
        fs::write(&path, &whole).unwrap();
        let debris = store.path_for("key", crate::fs::TEMPORARY_EXTENSION);
        fs::write(&debris, b"half").unwrap();
        let crashed_long_ago = std::time::SystemTime::now() - 2 * crate::fs::ABANDONED;
        fs::File::options()
            .write(true)
            .open(&debris)
            .unwrap()
            .set_modified(crashed_long_ago)
            .unwrap();
        let reopened = FileStateStore::in_directory(&directory).unwrap();
        assert!(!debris.exists(), "the leftover was cleaned up");
        assert_eq!(reopened.load("key").unwrap().as_deref(), Some(&b"the whole value"[..]));
        fs::write(&path, encode("other", b"not yours")).unwrap();
        assert_eq!(store.load("key").unwrap(), None, "a collision reads as nothing");
    }

    // Task 3.9 step 1: a crash at any byte of a write leaves the old value
    // or the new one, never an error or nothing.
    #[test]
    fn every_cut_of_an_interrupted_write_reads_as_the_old_or_the_new_value() {
        let directory = scratch("cuts");
        let store = FileStateStore::in_directory(&directory).unwrap();
        let new = encode("key", b"the new value, a little longer");
        for cut in 0..=new.len() {
            store.save("key", b"old").unwrap();
            // A crash before the rename: a partial temporary file.
            fs::write(directory.join(format!("crash-{cut}.tmp")), &new[..cut]).unwrap();
            assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"old"[..]), "cut {cut}");
            // A filesystem that renamed a file only partly written.
            store.save("key", b"the new value, a little longer").unwrap();
            fs::write(store.path_for("key", EXTENSION), &new[..cut]).unwrap();
            let loaded = store.load("key").unwrap();
            let expected: &[u8] =
                if cut == new.len() { b"the new value, a little longer" } else { b"old" };
            assert_eq!(loaded.as_deref(), Some(expected), "renamed cut {cut}");
        }
    }

    // Task 3.9 step 1: the new value is on disk before it gets the name, and
    // the name before the save returns.
    #[test]
    fn a_saved_value_is_on_disk_before_the_save_returns() {
        let directory = scratch("flushed");
        let store = FileStateStore::in_directory(&directory).unwrap();
        let name = |extension| {
            store.path_for("key", extension).file_name().unwrap().to_string_lossy().into_owned()
        };
        let whole = crate::fs::in_order(&name(EXTENSION));
        let first = crate::fs::recorded(&directory, || store.save("key", b"first").unwrap());
        assert_eq!(first, whole);
        // The one before it is kept until then, under a name of its own.
        let kept = [format!("rename to {}", name(PREVIOUS))];
        let over = kept.iter().chain(&whole).cloned().collect::<Vec<_>>();
        let saved = crate::fs::recorded(&directory, || store.save("key", b"second").unwrap());
        assert_eq!(saved, over);
        let updated = crate::fs::recorded(&directory, || {
            store.update("key", &mut |_| StateChange::Save(b"third".to_vec())).unwrap();
        });
        assert_eq!(updated, over);
    }

    // Task 3.9 (review): the state a crash between a save's two renames
    // leaves — the committed file already moved to `.prev`, the new one
    // only partly written — reads as the old value at every cut.
    #[test]
    fn a_crash_between_the_two_renames_of_a_save_reads_as_the_old_value() {
        let directory = scratch("between-renames");
        let store = FileStateStore::in_directory(&directory).unwrap();
        let new = encode("key", b"the new value");
        for cut in 0..=new.len() {
            store.save("key", b"old").unwrap();
            fs::rename(store.path_for("key", EXTENSION), store.path_for("key", PREVIOUS)).unwrap();
            fs::write(
                directory.join(format!(".{:016x}.state.1-{cut}.tmp", fnv1a(b"key"))),
                &new[..cut],
            )
            .unwrap();
            assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"old"[..]), "cut {cut}");
        }
    }

    #[test]
    fn a_flipped_bit_reads_as_the_previous_value() {
        let store = FileStateStore::in_directory(scratch("flipped")).unwrap();
        store.save("key", b"first").unwrap();
        store.save("key", b"second").unwrap();
        let path = store.path_for("key", EXTENSION);
        let mut bytes = fs::read(&path).unwrap();
        bytes[14] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"first"[..]));
    }

    // L3-F18: the last save was lost, and nobody was told.
    #[test]
    fn going_back_to_the_previous_value_is_reported_with_the_place_of_the_damaged_file() {
        use crate::persistence::{Persisted, StateCache};
        let directory = scratch("reported");
        let store = FileStateStore::in_directory(&directory).unwrap();
        // What a component is shown, and what the flush after it reports.
        let run = || {
            let cache = StateCache::new(Some(Arc::new(store.clone())));
            let cache = std::rc::Rc::new(std::cell::RefCell::new(cache));
            let value = Persisted::new("key".to_owned(), 0_u32, std::rc::Rc::clone(&cache)).get();
            let reported = cache.borrow_mut().flush();
            (value, reported.err())
        };
        store.save("key", b"1111").unwrap();
        store.save("key", b"2222").unwrap();
        let path = store.path_for("key", EXTENSION);
        let damaged = fs::read(&path).unwrap()[..20].to_vec();
        fs::write(&path, &damaged).unwrap();

        let (value, reported) = run();
        assert_eq!(value, 1111, "the value before it");
        let reported = reported.expect("a save was lost");
        let cause = std::error::Error::source(&reported).expect("what the store said");
        assert!(cause.is::<ServiceError>(), "{cause:?}");
        let (reported, cause) = (reported.to_string(), cause.to_string());
        assert!(reported.ends_with(&format!("lost its last change: {cause}")), "{reported}");
        let kept = fs::read_dir(directory.join(QUARANTINE)).unwrap().next().unwrap().unwrap();
        assert!(reported.contains(&kept.path().display().to_string()), "{reported}");
        assert!(!reported.contains("1111"), "{reported}");
        assert_eq!(fs::read(kept.path()).unwrap(), damaged, "kept as it was");
        assert_eq!(run(), (1111, None), "reported once");

        // A save that stopped before its rename damaged nothing.
        store.save("key", b"3333").unwrap();
        fs::rename(&path, store.path_for("key", PREVIOUS)).unwrap();
        assert_eq!(run(), (3333, None));
    }

    /// Runs `write` until it has had its turn: which of several writers gets
    /// the store next is not said, so one can wait longer than a store does.
    fn in_turn(write: impl Fn() -> Result<(), ServiceError>) {
        let mut outcomes = (0..100).map(|_| write());
        outcomes.find(|outcome| *outcome != Err(busy())).expect("it had its turn").unwrap();
    }

    // L3-RP5
    #[test]
    #[cfg_attr(
        miri,
        ignore = "a thread waits for a `parking_lot` lock, whose system call Miri refuses"
    )]
    fn concurrent_saves_of_one_key_never_fail_or_leave_it_unreadable() {
        let store = FileStateStore::in_directory(scratch("concurrent")).unwrap();
        store.save("key", b"0").unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writers = (0..4)
            .map(|writer| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for round in 0..150 {
                        in_turn(|| store.save("key", format!("{writer}-{round}").as_bytes()));
                    }
                })
            })
            .collect::<Vec<_>>();
        let reader = {
            let store = store.clone();
            let stop = std::sync::Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut missing = 0;
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    if store.load("key").unwrap().is_none() {
                        missing += 1;
                    }
                }
                missing
            })
        };
        for writer in writers {
            writer.join().unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(reader.join().unwrap(), 0, "a read never found nothing stored");
    }

    // L3-RP5: opening a store does not delete another instance's write in
    // progress.
    #[test]
    fn opening_a_store_keeps_a_write_in_progress() {
        let directory = scratch("in-progress");
        let _first = FileStateStore::in_directory(&directory).unwrap();
        let writing = directory.join("0123456789abcdef.state.77-1.tmp");
        fs::write(&writing, b"being written").unwrap();
        let _second = FileStateStore::in_directory(&directory).unwrap();
        assert!(writing.exists(), "a fresh temporary file belongs to a live write");
    }

    /// The number stored under `count`, one higher.
    fn count_up(store: &dyn StateStore) -> Result<(), ServiceError> {
        store.update("count", &mut |stored| {
            let count = stored.map_or(0, |stored| String::from_utf8_lossy(stored).parse().unwrap());
            StateChange::Save((count + 1_u32).to_string().into_bytes())
        })
    }

    /// This test binary again, running only the test `name`, as another
    /// process on `directory`.
    fn child(name: &str, directory: &Path) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("services::file_state::tests::{name}"), "--nocapture"])
            .env("RUSTNATIVE_STATE_CHILD", directory)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Adds 200 to the count, as one of several processes.
    #[test]
    fn counting_child() {
        let Some(directory) = std::env::var_os("RUSTNATIVE_STATE_CHILD") else { return };
        let store = FileStateStore::in_directory(PathBuf::from(directory)).unwrap();
        for _ in 0..200 {
            in_turn(|| count_up(&store));
        }
    }

    // U46 (H2): a load and a save lost what another process saved between.
    #[test]
    #[cfg_attr(miri, ignore = "it starts a process")]
    fn updates_from_threads_and_processes_lose_nothing() {
        let directory = scratch("updates");
        let store = FileStateStore::in_directory(&directory).unwrap();
        let mut children = [(); 2].map(|()| child("counting_child", &directory));
        // Two stores on the one directory, and two threads on each.
        let other = FileStateStore::in_directory(&directory).unwrap();
        let threads = [store.clone(), store.clone(), other.clone(), other].map(|store| {
            std::thread::spawn(move || {
                for _ in 0..100 {
                    in_turn(|| count_up(&store));
                }
            })
        });
        for thread in threads {
            thread.join().unwrap();
        }
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        assert_eq!(store.load("count").unwrap().as_deref(), Some(&b"800"[..]));
    }

    /// Stops in the middle of an update, with the store locked.
    #[test]
    fn stopped_child() {
        let Some(directory) = std::env::var_os("RUSTNATIVE_STATE_CHILD") else { return };
        let directory = PathBuf::from(directory);
        let store = FileStateStore::in_directory(&directory).unwrap();
        store
            .update("key", &mut |_| {
                fs::write(directory.join("locked"), b"").unwrap();
                std::thread::sleep(Duration::from_secs(120));
                StateChange::Save(b"never".to_vec())
            })
            .unwrap();
    }

    // U46 (H2): the wait is bounded, and a process that dies with the lock
    // does not keep it.
    #[test]
    #[cfg_attr(miri, ignore = "it starts a process")]
    fn a_process_killed_while_it_holds_the_lock_gives_it_up() {
        let directory = scratch("killed-with-lock");
        let store = FileStateStore::in_directory(&directory).unwrap();
        store.save("key", b"before").unwrap();
        let mut child = child("stopped_child", &directory);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !directory.join("locked").exists() {
            assert!(Instant::now() < deadline, "the child never started");
            std::thread::sleep(ASK_AGAIN);
        }
        let asked = Instant::now();
        let error = store.update("key", &mut |_| panic!("not called without the lock"));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("another writer"), "{error}");
        assert!(asked.elapsed() >= WRITER_WAIT, "it waited its turn");
        assert!(store.save("key", b"no").is_err(), "nor does a save come between");
        assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"before"[..]), "reads go on");
        child.kill().unwrap();
        child.wait().unwrap();
        store
            .update("key", &mut |stored| {
                assert_eq!(stored, Some(&b"before"[..]), "the child changed nothing");
                StateChange::Save(b"after".to_vec())
            })
            .unwrap();
        assert_eq!(store.load("key").unwrap().as_deref(), Some(&b"after"[..]));
    }

    /// The child side of the kill test: saves ever-longer values until it
    /// is killed.
    #[test]
    fn power_cut_child() {
        let Some(directory) = std::env::var_os("RUSTNATIVE_POWER_CUT_DIR") else { return };
        let store = FileStateStore::in_directory(PathBuf::from(directory)).unwrap();
        for round in 0..u32::MAX {
            let filler = "x".repeat(usize::try_from(round % 4096).unwrap_or(0));
            store.save("key", format!("{round}|{filler}").as_bytes()).unwrap();
        }
    }

    // req: C80-1 — a process killed in the middle of a save leaves a whole
    // value, and the store opens and reads it.
    #[test]
    #[cfg_attr(miri, ignore = "it starts a process")]
    fn a_process_killed_mid_save_leaves_a_whole_value() {
        let directory = scratch("power-cut");
        for attempt in 0..8u64 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "services::file_state::tests::power_cut_child", "--nocapture"])
                .env("RUSTNATIVE_POWER_CUT_DIR", &directory)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(150 + attempt * 37));
            child.kill().unwrap();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "only reaps the child; its exit status is not needed here"
            )]
            let _ = child.wait();
            let store = FileStateStore::in_directory(&directory).unwrap();
            if let Some(value) = store.load("key").unwrap() {
                let text = String::from_utf8(value).unwrap();
                let (round, filler) = text.split_once('|').unwrap();
                let round: u32 = round.parse().unwrap();
                assert_eq!(
                    filler.len(),
                    usize::try_from(round % 4096).unwrap(),
                    "attempt {attempt}"
                );
            }
        }
    }
}
