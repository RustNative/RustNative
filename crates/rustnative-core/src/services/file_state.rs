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
//!   previous value, never as a shorter one or as nothing;
//! - a damaged file with no previous value to fall back on is moved to
//!   `quarantine/`, and its load fails once, saying so: the failure is
//!   reported, and the bytes are kept for whoever wants to recover them.
//!
//! # Versions
//!
//! Version 1 (`RNS1`) is [`MAGIC`], the FNV-1a of the rest, then the key's
//! length (little-endian `u32`), the key, and the value. Version 0, written
//! by the Windows store before the checksum, is the same without the first
//! twelve bytes; it is still read. Frozen examples of both are in
//! `tests/fixtures/state/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{ServiceError, StateStore};

const EXTENSION: &str = "state";
const PREVIOUS: &str = "prev";
const TEMPORARY: &str = crate::fs::TEMPORARY_EXTENSION;
const QUARANTINE: &str = "quarantine";
/// The marker starting a version 1 file. No version 0 file starts with it:
/// there, the first four bytes are the key's length, and a key is never
/// 827 MB long.
const MAGIC: &[u8; 4] = b"RNS1";
/// How old a temporary file must be before opening a store deletes it: a
/// live write takes milliseconds, so anything this old is a crash's
/// leftover, not another instance's write in progress.
const ABANDONED: Duration = Duration::from_secs(60 * 60);

/// A [`StateStore`] that keeps each key in its own crash-safe file.
#[derive(Debug, Clone)]
pub struct FileStateStore {
    directory: PathBuf,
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
            .map_err(|error| io_error("create the state directory", &error))?;
        let entries = fs::read_dir(&directory)
            .map_err(|error| io_error("list the state directory", &error))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let abandoned = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= ABANDONED);
            if abandoned && path.extension().is_some_and(|extension| extension == TEMPORARY) {
                // Best effort: a leftover is ignored by every read anyway.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "every read ignores a leftover temporary, and the next sweep tries again"
                )]
                let _ = fs::remove_file(path);
            }
        }
        Ok(Self { directory })
    }

    /// The directory this store writes to.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path_for(&self, key: &str, extension: &str) -> PathBuf {
        self.directory.join(format!("{:016x}.{extension}", fnv1a(key.as_bytes())))
    }

    /// What the file at `path` holds for `key`.
    fn read(path: &Path, key: &str) -> Result<Read, ServiceError> {
        match crate::fs::retry_sharing(|| fs::read(path)) {
            Ok(bytes) => Ok(decode(&bytes, key)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Read::Absent),
            Err(error) => Err(io_error("read a state file", &error)),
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
            .map_err(|error| io_error("create the quarantine directory", &error))?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let target = (0..=u32::MAX)
            .map(|count| folder.join(format!("{name}.{count}")))
            .find(|target| !target.exists())
            .unwrap_or_else(|| folder.join(name.as_ref()));
        crate::fs::retry_sharing(|| fs::rename(path, &target))
            .map_err(|error| io_error("move a state file to quarantine", &error))?;
        Ok(Some(target))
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
                    // Best effort: a damaged file left in place is ignored
                    // the same way, and moved at the next load.
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "best effort, as the comment above says: a damaged file left in place is moved at the next load"
                    )]
                    let _ = self.set_aside(&current);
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

    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        let target = self.path_for(key, EXTENSION);
        let previous = self.path_for(key, PREVIOUS);
        match crate::fs::retry_sharing(|| fs::rename(&target, &previous)) {
            // A first save, or another writer moved it a moment ago.
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error("keep the previous state file", &error));
            }
            _ => {}
        }
        // Owner-only: state can hold what the person typed.
        crate::fs::write_atomic_private(&target, &encode(key, value))
            .map_err(|error| io_error("write a state file", &error))
    }

    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        // The previous value first: a crash between the two leaves the
        // current one, never an older one in its place.
        for extension in [PREVIOUS, EXTENSION] {
            match crate::fs::retry_sharing(|| fs::remove_file(self.path_for(key, extension))) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_error("remove a state file", &error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        self.set_aside(&self.path_for(key, PREVIOUS))?;
        self.set_aside(&self.path_for(key, EXTENSION))?;
        Ok(())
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

fn io_error(what: &str, error: &std::io::Error) -> ServiceError {
    ServiceError::new(format!("could not {what}: {error}"))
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
        let debris = store.path_for("key", TEMPORARY);
        fs::write(&debris, b"half").unwrap();
        let crashed_long_ago = std::time::SystemTime::now() - 2 * ABANDONED;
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

    // L3-RP5
    #[test]
    fn concurrent_saves_of_one_key_never_fail_or_leave_it_unreadable() {
        let store = FileStateStore::in_directory(scratch("concurrent")).unwrap();
        store.save("key", b"0").unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writers = (0..4)
            .map(|writer| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for round in 0..150 {
                        store.save("key", format!("{writer}-{round}").as_bytes()).unwrap();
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
