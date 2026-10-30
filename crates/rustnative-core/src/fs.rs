//! Writing a file so that a crash, a power loss, or a second writer never
//! leaves it empty, half written, or mixed: the one primitive every file
//! the framework writes goes through.
//!
//! [`write_atomic`] writes the new contents to a temporary file with a
//! unique name in the same directory, flushes it to the disk, and only then
//! renames it over the destination, which replaces it in one step. On Unix
//! the directory is flushed afterwards, so the rename itself survives a
//! power loss. On Windows the rename is `std::fs::rename`, which replaces
//! the file with POSIX semantics (`FILE_RENAME_FLAG_POSIX_SEMANTICS`, where
//! the system has it, else `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`), so a
//! reader holding the old file open does not make the write fail; the new
//! file is then flushed, which commits the rename. A crash at any moment
//! leaves the old file or the new one.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The extension of a temporary file [`write_atomic`] has not committed yet.
pub const TEMPORARY_EXTENSION: &str = "tmp";

/// Replaces the file at `path` with `bytes`, atomically (see the
/// [module documentation](self)).
///
/// The new file keeps the old one's permissions. A symbolic link at `path`
/// is followed, so the file it names is replaced and the link stays.
///
/// # Errors
///
/// The temporary file could not be created, written, flushed, or renamed
/// (the destination is then untouched), or the rename could not be
/// flushed (the new contents are in place but may not survive a power
/// loss).
///
/// # Example
///
/// ```
/// let path = std::env::temp_dir().join("rustnative-fs-example.txt");
/// rustnative_core::fs::write_atomic(&path, b"notes")?;
/// assert_eq!(std::fs::read(&path)?, b"notes");
/// # std::fs::remove_file(path)?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn write_atomic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = destination(path.as_ref())?;
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
        _ => PathBuf::from("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    let (temporary, mut file) = create_temporary(&directory, name)?;
    let written = file.write_all(bytes).and_then(|()| {
        if let Ok(existing) = std::fs::metadata(&path) {
            file.set_permissions(existing.permissions())?;
        }
        file.sync_all()
    });
    drop(file);
    if let Err(error) = written.and_then(|()| retry_sharing(|| std::fs::rename(&temporary, &path)))
    {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    sync_rename(&directory, &path)
}

/// `path`, or the file it links to when it is a symbolic link.
fn destination(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path),
        _ => Ok(path.to_owned()),
    }
}

/// A new file `.<name>.<process>-<count>.tmp` in `directory`, never one
/// that already exists: two writers of one destination, in one process or
/// two, never share a temporary file.
fn create_temporary(
    directory: &Path,
    name: &std::ffi::OsStr,
) -> io::Result<(PathBuf, std::fs::File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let process = process_id();
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let mut file_name = std::ffi::OsString::from(".");
        file_name.push(name);
        file_name.push(format!(".{process}-{count}.{TEMPORARY_EXTENSION}"));
        let temporary = directory.join(file_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            // A leftover of a crashed run with the same process id.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn process_id() -> u32 {
    std::process::id()
}

/// A browser has no processes (and no files: every write fails anyway).
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
const fn process_id() -> u32 {
    0
}

/// Runs `operation` again for a moment while Windows reports a sharing
/// violation as `PermissionDenied`: a scanner, an indexer, or another
/// writer of the same directory holding the file for a few milliseconds.
/// Elsewhere it runs once.
///
/// # Errors
///
/// The last attempt's.
pub fn retry_sharing<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    // ponytail: a fixed 20 x 5 ms; a host that holds files longer fails
    // the operation, which callers report and retry later.
    let mut attempts = if cfg!(windows) { 20 } else { 1 };
    loop {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && attempts > 1 => {
                attempts -= 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            outcome => return outcome,
        }
    }
}

/// Makes the rename durable. On Unix a rename is in the directory, which
/// is flushed itself. Windows cannot open a directory to flush it; there
/// the replaced file is flushed (`FlushFileBuffers`), which commits its
/// metadata, the rename included, to NTFS's journal.
fn sync_rename(directory: &Path, path: &Path) -> io::Result<()> {
    if cfg!(unix) {
        std::fs::File::open(directory)?.sync_all()
    } else if cfg!(windows) {
        match std::fs::OpenOptions::new().write(true).open(path) {
            Ok(file) => file.sync_all(),
            // Already replaced or moved by another writer, whose own flush
            // commits what follows.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rustnative-fs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn a_write_replaces_the_file_and_leaves_nothing_behind() {
        let directory = scratch("replace");
        let path = directory.join("document.txt");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let names = std::fs::read_dir(&directory).unwrap().count();
        assert_eq!(names, 1, "no temporary file is left");
    }

    #[test]
    fn a_failed_write_leaves_the_old_file() {
        let directory = scratch("failed");
        let path = directory.join("document.txt");
        write_atomic(&path, b"kept").unwrap();
        // A directory where the file should be cannot be replaced by one.
        let blocked = directory.join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("inside"), b"x").unwrap();
        assert!(write_atomic(&blocked, b"no").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"kept");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2, "no temporary file");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions_and_its_link() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = scratch("permissions");
        let path = directory.join("private.txt");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = directory.join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
