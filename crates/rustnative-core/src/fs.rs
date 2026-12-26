//! Writing a file so that a crash, a power loss, or a second writer never
//! leaves it empty, half written, or mixed: the one primitive every file
//! the framework writes goes through.
//!
//! [`write_atomic`] writes the new contents to a temporary file with a
//! unique name in the same directory, flushes it to the disk, and only then
//! renames it over the destination, which replaces it in one step. On Unix
//! the directory is flushed afterwards, so the rename itself survives a
//! power loss. On Windows the rename is `std::fs::rename`, which is
//! `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` and, where that is refused
//! because a reader holds the old file open, a replace with POSIX semantics
//! (`FILE_RENAME_FLAG_POSIX_SEMANTICS`); the new file is then flushed
//! (`FlushFileBuffers`), which commits its metadata, the rename included,
//! to NTFS's journal. A crash at any moment leaves the old file or the new
//! one.
//!
//! The temporary file is created readable by its owner only (`0600` on
//! Unix) and written and flushed so; only then, before the rename makes it
//! visible, is it given its final mode: the old file's, or for a new file
//! what `std::fs::write` gives one (`0666` less the umask). So the new
//! contents are never readable by more people than the final file allows.
//! [`write_atomic_private`] keeps the result owner-only whatever the old
//! file allowed.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The extension of a temporary file [`write_atomic`] has not committed yet.
pub(crate) const TEMPORARY_EXTENSION: &str = "tmp";

/// Replaces the file at `path` with `bytes`, atomically (see the
/// [module documentation](self)).
///
/// The new file keeps the old one's permissions; a file that did not exist
/// gets what `std::fs::write` would give it (`0666` less the umask). A
/// symbolic link at `path` is followed, so the file it names is replaced
/// and the link stays. A crash can leave a temporary file
/// (`.<name>.<process>-<n>.tmp`) beside the destination; nothing reads it.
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
    write(path.as_ref(), bytes, false)
}

/// [`write_atomic`] for a secret (a signing key, a token): the new file is
/// readable and writable by its owner only (`0600` on Unix) even when the
/// old one allowed more. On Windows a file takes its folder's access list,
/// as with [`write_atomic`]; keep secrets under the user's own profile.
///
/// Used for persisted component state, which can hold what the person
/// typed. It is also what a writer of keys or tokens should call (the
/// CLI's `update keygen` is to move to it in its own unit, U49).
///
/// # Errors
///
/// As [`write_atomic`].
pub fn write_atomic_private(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write(path.as_ref(), bytes, true)
}

/// Opens and locks the file at `path`, until it is closed; `None` while
/// another writer has it.
///
/// # Errors
///
/// The file could not be opened, or ([`io::ErrorKind::Unsupported`]) its file
/// system has no locks.
#[cfg(windows)]
pub(crate) fn try_lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
pub(crate) fn try_lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    let Err(error) = flock(&file, FlockOperation::NonBlockingLockExclusive) else {
        return Ok(Some(file));
    };
    let error = io::Error::from(error);
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(None),
        _ => Err(io::Error::new(io::ErrorKind::Unsupported, error)),
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn try_lock(_: &Path) -> io::Result<Option<std::fs::File>> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Writes `bytes` into the temporary `file` while it is owner-only, gives
/// it its final mode only then, before the rename makes it visible, and
/// flushes it. It owns the file, so the file is closed when it returns,
/// before the rename (a `drop` is no call at all where `File` holds
/// nothing, the browser's, and clippy refuses one there).
fn fill(
    mut file: std::fs::File,
    bytes: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> io::Result<()> {
    file.write_all(bytes)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()
}

fn write(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    let path = destination(path)?;
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
        _ => PathBuf::from("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    let (temporary, file) = create_temporary(&directory, name)?;
    let written = fill(file, bytes, final_permissions(&path, private));
    if let Err(error) = written.and_then(|()| retry_sharing(|| std::fs::rename(&temporary, &path)))
    {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write or rename already failed and that error is returned; a temporary file left behind is a stray, not a loss"
        )]
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    sync_rename(&directory, &path)
}

/// The mode the new file gets: the old file's, or for a new file what
/// `std::fs::write` would give it (`0666` less the umask) — owner-only
/// when `private`.
#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "one signature for both platforms; on Windows there can be nothing to set"
)]
fn final_permissions(path: &Path, private: bool) -> Option<std::fs::Permissions> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if private {
        0o600
    } else {
        std::fs::metadata(path)
            .map_or_else(|_| 0o666 & !umask(), |existing| existing.permissions().mode())
    };
    Some(std::fs::Permissions::from_mode(mode))
}

/// Windows: a file takes its folder's access list; only the old file's
/// read-only attribute carries over. `None` leaves the temporary file's.
#[cfg(not(unix))]
fn final_permissions(path: &Path, private: bool) -> Option<std::fs::Permissions> {
    (!private)
        .then(|| std::fs::metadata(path).ok())
        .flatten()
        .map(|existing| existing.permissions())
}

/// The process's umask, read once from the mode a probe file is created
/// with (setting the umask to read it would race other threads).
#[cfg(unix)]
fn umask() -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UMASK.get_or_init(|| {
        let probe = std::env::temp_dir().join(format!(".rustnative-umask-{}", process_id()));
        let mode = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .and_then(|file| file.metadata())
            .map(|metadata| metadata.permissions().mode() & 0o777);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the probe may not have been made; one left behind is an empty file in the temporary folder, not a loss"
        )]
        let _ = std::fs::remove_file(&probe);
        // The usual umask when the probe cannot be made.
        mode.map_or(0o022, |mode| !mode & 0o777)
    })
}

/// `path`, or the file it links to when it is a symbolic link.
fn destination(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path),
        _ => Ok(path.to_owned()),
    }
}

/// A new file `.<name>.<process>-<count>.tmp` in `directory`, owner-only,
/// never one that already exists: two writers of one destination, in one
/// process or two, never share a temporary file.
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
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&temporary) {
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

/// Whether `error` is Windows saying another handle holds the file: access
/// denied (5), a sharing violation (32), or a lock violation (33). std
/// maps only the first to `PermissionDenied`.
fn held_elsewhere(error: &io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(5 | 32 | 33)))
}

/// Runs `operation` again for a moment while Windows reports the file held
/// by another handle (access denied, a sharing violation or a lock
/// violation): a scanner, an indexer, or another writer of the same
/// directory holding it for a few milliseconds. It tries 20 times, 5 ms
/// apart. Elsewhere it runs once.
///
/// For any file operation that must not fail on a brief hold, such as
/// clearing a folder before rebuilding it:
///
/// ```
/// let outcome = rustnative_core::fs::retry_sharing(|| std::fs::remove_dir_all("no-such-folder"));
/// assert_eq!(outcome.unwrap_err().kind(), std::io::ErrorKind::NotFound);
/// ```
///
/// # Errors
///
/// The operation's last error: any error other than a hold at once, and a
/// hold that outlasts the retries.
pub fn retry_sharing<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    // ponytail: a fixed 20 x 5 ms; a host that holds files longer fails
    // the operation, which callers report and retry later.
    let mut attempts = 20;
    loop {
        match operation() {
            Err(error) if held_elsewhere(&error) && attempts > 1 => {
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
        if std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly()) {
            // Cannot be opened to flush (it kept the old file's read-only
            // attribute); the rename has happened.
            return Ok(());
        }
        match retry_sharing(|| std::fs::OpenOptions::new().write(true).open(path)) {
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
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

    #[cfg(unix)]
    #[test]
    fn new_files_follow_the_umask_secrets_are_owner_only_and_others_keep_their_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = scratch("modes");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let new = directory.join("new.txt");
        write_atomic(&new, b"x").unwrap();
        let usual = directory.join("usual.txt");
        std::fs::write(&usual, b"x").unwrap();
        assert_eq!(mode(&new), mode(&usual), "a new file follows the umask, as fs::write does");
        let secret = directory.join("secret.txt");
        write_atomic_private(&secret, b"x").unwrap();
        assert_eq!(mode(&secret), 0o600, "a new secret is owner-only");
        let shared = directory.join("shared.txt");
        std::fs::write(&shared, b"old").unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&shared, b"new").unwrap();
        assert_eq!(mode(&shared), 0o644, "a replaced file keeps its mode");
        write_atomic_private(&shared, b"secret").unwrap();
        assert_eq!(mode(&shared), 0o600, "a secret is owner-only whatever the old file allowed");
    }

    #[cfg(windows)]
    #[test]
    fn a_sharing_or_lock_violation_is_waited_out() {
        let mut attempts = 0;
        let outcome = retry_sharing(|| {
            attempts += 1;
            if attempts < 3 { Err(io::Error::from_raw_os_error(32)) } else { Ok(attempts) }
        });
        assert_eq!(outcome.unwrap(), 3);
        let mut attempts = 0;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test counts attempts; the outcome is not under test here"
        )]
        let _ = retry_sharing(|| {
            attempts += 1;
            Err::<(), _>(io::Error::from_raw_os_error(33))
        });
        assert_eq!(attempts, 20, "a lock violation is retried too, then reported");
    }
}
