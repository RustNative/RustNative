//! The files the framework keeps: written whole, and private where they
//! must be. This is the one module of the core that branches on the host.
//!
//! # Atomic writes
//!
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
//! # Who may read and write it
//!
//! A file that replaces another allows who the old one allowed; a new file
//! gets what `std::fs::write` gives one. The new contents are at no moment
//! open to more people than that, and where the old file's access cannot be
//! read or kept, the write fails and the old file stays. What is kept:
//!
//! - **On Unix**, the temporary file is owner-only (`0600`) until it is
//!   written. Then it gets the old file's mode, its group, and its owner
//!   where the process may set them. A file of another person becomes the
//!   writer's, and loses its set-user-id and set-group-id bits. A group
//!   that cannot be set leaves its rights cut down to those everybody else
//!   has.
//! - **On Linux**, the POSIX access list too. The default list of the
//!   folder counts for a new file alone.
//! - **On Windows**, the temporary file is created with the old file's
//!   access list, integrity label and attributes, and with its owner where
//!   the process may set it. Where the system makes another list of it (a
//!   share, another file system), the write goes on only if that allows
//!   nobody more. An encrypted file is replaced by an encrypted one or not
//!   at all.
//! - **Not kept**: access lists of macOS and of NFS version 4, and other
//!   extended attributes. An entry of such a list that refuses somebody is
//!   lost with it. On a Windows domain's file server, a central access
//!   policy and the resource attributes a condition may name are not looked
//!   at: the new file has those its folder hands down.
//!
//! The old file is looked at once, before the new one is written. Whoever
//! changes its access in between has to do it again.
//!
//! [`write_atomic_private`] keeps the result owner-only on Unix whatever
//! the old file allowed.
//!
//! # Private files
//!
//! A token, an executable about to be run, or a crash report does not belong
//! in the shared temporary directory, where another local user can read a
//! file left at its default mode, pre-create the directory, or plant a
//! symbolic link at the name about to be written. [`user_directory`] names a
//! per-user location instead, [`private_directory`] creates it readable by
//! its owner alone (and refuses one that another user owns or can reach),
//! and [`create_private_file`] creates a file in it that did not exist
//! before, without following a link.
//!
//! | Platform | Base directory |
//! |---|---|
//! | Linux and other Unix | `$XDG_RUNTIME_DIR` when it is usable, else `$XDG_CACHE_HOME`, else `$HOME/.cache` |
//! | macOS | `$TMPDIR` (the per-user `/var/folders/…` directory) |
//! | Windows | `%LOCALAPPDATA%` |
//!
//! Where none of these is set, the shared temporary directory is used with
//! the user's id in the name, and [`private_directory`]'s checks are what
//! keep another user out.
//!
//! `$XDG_RUNTIME_DIR` is usable when it is a directory this user owns that
//! no other user can reach, as the XDG Base Directory specification
//! requires of it. One that is set but missing, or open to others (a
//! non-login shell under WSL sets it to a directory that does not exist),
//! is passed over for the next base with a warning in the framework's log, as
//! the specification asks of an application whose runtime directory is
//! unusable.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use access::Access;

use crate::lock::Lock;

mod access;

/// The extension of a temporary file [`write_atomic`] has not committed yet.
pub(crate) const TEMPORARY_EXTENSION: &str = "tmp";

/// How old a temporary file must be before [`sweep_abandoned`] removes it.
pub(crate) const ABANDONED: Duration = Duration::from_hours(1);

/// The recordings running now, each of one folder, and what it has so far.
static RECORDINGS: Lock<Vec<(PathBuf, Vec<String>)>> = Lock::new(Vec::new());
/// How many there are, so that a write that nobody records takes no lock.
static RECORDING: AtomicUsize = AtomicUsize::new(0);

/// What `run` writes, flushes and renames in `folder` through this module, in
/// order. A flush that is missing, or comes too late, shows only when the
/// power goes: a test sees it here.
///
/// A temporary file is `temporary`, whatever its name. One recording of a
/// folder at a time.
#[doc(hidden)]
pub fn recorded(folder: &Path, run: impl FnOnce()) -> Vec<String> {
    /// Ends the recording, also when `run` panics.
    struct Recording<'a>(&'a Path);

    impl Recording<'_> {
        fn take(&self) -> Option<Vec<String>> {
            let mut recordings = RECORDINGS.lock();
            let ours = recordings.iter().position(|(of, _)| of == self.0)?;
            RECORDING.fetch_sub(1, Ordering::SeqCst);
            Some(recordings.swap_remove(ours).1)
        }
    }

    impl Drop for Recording<'_> {
        fn drop(&mut self) {
            drop(self.take());
        }
    }

    RECORDINGS.lock().push((folder.to_owned(), Vec::new()));
    RECORDING.fetch_add(1, Ordering::SeqCst);
    let recording = Recording(folder);
    run();
    recording.take().unwrap_or_default()
}

/// Tells the recording of its folder that `what` was done to `path`.
#[doc(hidden)]
pub fn note(what: &str, path: &Path) {
    if RECORDING.load(Ordering::SeqCst) == 0 {
        return;
    }
    for (folder, steps) in &mut *RECORDINGS.lock() {
        if path == folder {
            steps.push(format!("{what} the folder"));
        } else if path.parent() == Some(folder) {
            let is_temporary = path.extension().is_some_and(|kind| kind == TEMPORARY_EXTENSION);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            steps.push(format!("{what} {}", if is_temporary { "temporary" } else { &name }));
        }
    }
}

/// Renames `from`, over what is at `to`, waiting out a brief hold
/// ([`retry_sharing`]).
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    retry_sharing(|| std::fs::rename(from, to))?;
    note("rename to", to);
    Ok(())
}

/// Replaces the file at `path` with `bytes`, atomically (see the
/// [module documentation](self)).
///
/// The new file allows who the old one allowed to read and write it, as the
/// module documentation says; a file that did not exist gets what
/// `std::fs::write` would give it. A symbolic link at `path` is followed, so
/// the file it names is replaced and the link stays. A crash can leave a
/// temporary file (`.<name>.<process>-<n>.tmp`) beside the destination;
/// nothing reads it, and [`sweep_abandoned`] removes it.
///
/// # Errors
///
/// Who may read and write the old file could not be told, or not be kept
/// ([`io::ErrorKind::PermissionDenied`]), or the temporary file could not be
/// created, written, flushed, or renamed (the destination is then
/// untouched, unless a share renamed it and its answer was lost), or the
/// rename could not be flushed (the new contents are in place but may not
/// survive a power loss).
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
    write(path.as_ref(), bytes, false).map(drop)
}

/// [`write_atomic`], and when the new file was last changed: what
/// [`std::fs::Metadata::modified`] says of it until someone else writes it.
/// Asked of the path after the write, that can be the time of a file another
/// program has put there since. `None` where the file system has no such time.
///
/// # Errors
///
/// As [`write_atomic`].
pub fn write_atomic_timed(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<Option<SystemTime>> {
    write(path.as_ref(), bytes, false)
}

/// [`write_atomic`] for a secret (a signing key, a token): the new file is
/// readable and writable by its owner only (`0600` on Unix) even when the
/// old one allowed more. On Windows it allows who the old file allowed, and
/// a new one takes its folder's access list, as with [`write_atomic`]; keep
/// secrets under the user's own profile.
///
/// Used for persisted component state, which can hold what the person
/// typed. It is also what a writer of keys or tokens should call that may
/// replace the old one; [`create_private_file`] makes a file that must not
/// exist yet.
///
/// # Errors
///
/// As [`write_atomic`].
pub fn write_atomic_private(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write(path.as_ref(), bytes, true).map(drop)
}

/// Removes from `directory` the temporary files that writes stopped half-way
/// left there, by a crash or a killed process. A live write takes
/// milliseconds, so a file is taken for a leftover when it is an hour old. For
/// whoever owns a folder of files written with [`write_atomic`]: it removes
/// every file there with the extension `tmp`.
///
/// One that cannot be removed stays, and the next sweep tries again.
///
/// # Errors
///
/// The directory could not be listed.
pub fn sweep_abandoned(directory: impl AsRef<Path>) -> io::Result<()> {
    for entry in std::fs::read_dir(directory)?.flatten() {
        let path = entry.path();
        // The name first: the time costs a call for each file.
        if path.extension().is_none_or(|extension| extension != TEMPORARY_EXTENSION) {
            continue;
        }
        let abandoned = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= ABANDONED);
        if abandoned {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "every read ignores a leftover temporary, and the next sweep tries again"
            )]
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

/// A file [`try_lock`] has locked, for as long as this lives.
///
/// Closing the file is not enough on Unix: its `flock` belongs to every copy
/// of the descriptor, and a process that another thread starts has one until
/// it runs its program. So the lock is given back by name, which counts for
/// all of them. On Windows the standard library opens no file that a process
/// it starts inherits, and the close is the end of it.
#[doc(hidden)]
#[derive(Debug)]
#[must_use = "the file is locked for as long as this lives"]
pub struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        unlock(&self.0);
    }
}

#[cfg(unix)]
fn unlock(file: &File) {
    use rustix::fs::{FlockOperation, flock};
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the close that follows gives it back too, if a moment later"
    )]
    let _ = flock(file, FlockOperation::Unlock);
}

/// The close is the end of it.
#[cfg(not(unix))]
fn unlock(_: &File) {}

/// Opens and locks the file at `path`, until the lock is dropped; `None` while
/// another writer has it, in this process or another. The file is made when
/// there is none, and stays: it holds nothing, and nobody may delete it, or
/// two could hold a file of that name each. For the framework's own crates.
///
/// The standard library's `File::try_lock` (Rust 1.89) would take the place of
/// one line of it, and of none of what it is for: it opens the file itself, and
/// so through no link and readable by its owner alone, and it says apart that
/// a disk has no locks.
///
/// # Errors
///
/// The file could not be opened, or ([`io::ErrorKind::Unsupported`]) its file
/// system has no locks.
#[doc(hidden)]
pub fn try_lock(path: &Path) -> io::Result<Option<FileLock>> {
    Ok(locked(path)?.map(FileLock))
}

#[cfg(windows)]
fn locked(path: &Path) -> io::Result<Option<File>> {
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
fn locked(path: &Path) -> io::Result<Option<File>> {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(no_follow()?)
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
fn locked(_: &Path) -> io::Result<Option<File>> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Creates the empty log file at `path`, opened to append, for the one at
/// `old` that is full and was moved away: it allows who that one allows, as
/// [`write_atomic`]'s new file does, from its first moment. On Windows
/// others may read, rename and delete it while it is open, but not write to
/// it.
///
/// # Errors
///
/// There is a file at `path`, it cannot be created, or who may read and
/// write `old` could not be told or not be kept.
///
/// # Example
///
/// ```
/// let folder = std::env::temp_dir();
/// let (path, full) = (folder.join("rustnative-log-example"), folder.join("rustnative-log-example.1"));
/// let old = std::fs::File::options().append(true).create(true).open(&full)?;
/// let new = rustnative_core::fs::create_log(&path, &old)?;
/// assert_eq!(new.metadata()?.len(), 0);
/// # drop((old, new));
/// # std::fs::remove_file(path)?;
/// # std::fs::remove_file(full)?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn create_log(path: impl AsRef<Path>, old: &std::fs::File) -> io::Result<std::fs::File> {
    Access::of(old)?.create_log(path.as_ref())
}

/// Writes `bytes` into the temporary `file`, gives it its final access only
/// then, before the rename makes it visible, and flushes it.
fn fill(
    file: &mut std::fs::File,
    temporary: &Path,
    bytes: &[u8],
    access: &Access,
) -> io::Result<()> {
    file.write_all(bytes)?;
    note("write", temporary);
    access.give(file)?;
    if cfg!(windows) {
        // Windows promises the time of the last write only once the file is
        // closed, which comes after the write has told it. A time that was
        // set stays. Without one, the next save may ask about a change that
        // was its own.
        let modified = file.metadata().and_then(|metadata| metadata.modified());
        modified.and_then(|modified| file.set_modified(modified)).ok();
    }
    file.sync_all()?;
    note("flush", temporary);
    Ok(())
}

/// Writes the file, and returns when it was last changed.
fn write(path: &Path, bytes: &[u8], private: bool) -> io::Result<Option<SystemTime>> {
    let path = destination(path)?;
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
        _ => PathBuf::from("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    let access = Access::for_replacing(&path, &directory, private)?;
    let (temporary, mut file) = create_temporary(&directory, name, &access)?;
    let written = fill(&mut file, &temporary, bytes, &access);
    // Of the file itself, written and flushed: whoever puts another there
    // meanwhile does not change it, and the rename keeps it.
    let modified = file.metadata().and_then(|metadata| metadata.modified()).ok();
    if let Err(error) = written.and_then(|()| rename(&temporary, &path)) {
        discard(&file, &temporary);
        return Err(error);
    }
    sync_rename(file, &directory, &path).map(|()| modified)
}

/// Removes the temporary file of a write that failed. Its access list may
/// not let this process delete it, but the handle that made it does.
///
/// The handle follows the file through a rename. One that took place, and of
/// which only the answer was lost (a share), has made it the document, and
/// the old one is gone: so it is removed only while its own name is there.
#[cfg(windows)]
fn discard(file: &std::fs::File, temporary: &Path) {
    if std::fs::symlink_metadata(temporary).is_ok() {
        // The write has failed and says so; a temporary file left behind is
        // a stray, not a loss.
        rustnative_file_access::remove(file).ok();
    }
}

#[cfg(not(windows))]
fn discard(_: &std::fs::File, temporary: &Path) {
    // As above.
    std::fs::remove_file(temporary).ok();
}

/// `path`, or the file it links to when it is a symbolic link.
fn destination(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path),
        _ => Ok(path.to_owned()),
    }
}

/// A new file `.<name>.<process>-<count>.tmp` in `directory`, open to nobody
/// whom `access` does not allow, never one that already exists: two writers
/// of one destination, in one process or two, never share a temporary file.
fn create_temporary(
    directory: &Path,
    name: &std::ffi::OsStr,
    access: &Access,
) -> io::Result<(PathBuf, std::fs::File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let process = process_id();
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let mut file_name = std::ffi::OsString::from(".");
        file_name.push(name);
        file_name.push(format!(".{process}-{count}.{TEMPORARY_EXTENSION}"));
        let temporary = directory.join(file_name);
        match access.create(&temporary) {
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

/// Makes the rename durable: a rename is in the directory, which is flushed
/// itself.
#[cfg(not(windows))]
fn sync_rename(_file: std::fs::File, directory: &Path, _: &Path) -> io::Result<()> {
    if cfg!(unix) {
        let opened = std::fs::File::open(directory)?;
        // Miri knows this call for files alone. The note says where it is.
        if !cfg!(miri) {
            opened.sync_all()?;
        }
        note("flush", directory);
    }
    Ok(())
}

/// Makes the rename durable. Windows cannot open a directory to flush it;
/// there the replaced file is flushed (`FlushFileBuffers`), which commits
/// its metadata, the rename included, to NTFS's journal.
#[cfg(windows)]
fn sync_rename(file: std::fs::File, _: &Path, path: &Path) -> io::Result<()> {
    // `file` may be deleted by its handle, which keeps out whoever opens it
    // now and does not allow that. So it is closed before the flush, which
    // can take a while.
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(again) => {
            drop(file);
            again.sync_all()?;
        }
        // This process may not write to it (a read-only file, or by its
        // access list), somebody holds it, or another writer has replaced it
        // since: `file` is the one that was renamed.
        Err(_) => file.sync_all()?,
    }
    note("flush", path);
    Ok(())
}

/// The per-user directory `name` lives in (see the module's table). It is
/// only a location: [`private_directory`] creates and checks it.
#[must_use]
pub fn user_directory(name: &str) -> PathBuf {
    match user_base(&crate::env::platform_os) {
        Some(base) => base.join(name),
        None => shared_fallback(name),
    }
}

/// Reads a platform directory variable (see [`crate::env`]).
type Lookup<'a> = &'a dyn Fn(&'static str) -> Option<std::ffi::OsString>;

/// An absolute directory from the environment variable `variable`; a
/// relative one is ignored, as the XDG specification requires.
#[cfg_attr(
    not(any(unix, windows)),
    allow(
        dead_code,
        reason = "only the Unix and Windows lookups read a directory from the environment"
    )
)]
fn variable_directory(lookup: Lookup<'_>, variable: &'static str) -> Option<PathBuf> {
    lookup(variable).map(PathBuf::from).filter(|path| path.is_absolute())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn user_base(lookup: Lookup<'_>) -> Option<PathBuf> {
    let runtime = variable_directory(lookup, "XDG_RUNTIME_DIR").filter(|runtime| {
        let usable = check_private_directory(runtime);
        if let Err(error) = &usable {
            warn_once(&format!(
                "XDG_RUNTIME_DIR is not usable ({error}); using a private directory under the cache directory instead"
            ));
        }
        usable.is_ok()
    });
    runtime
        .or_else(|| variable_directory(lookup, "XDG_CACHE_HOME"))
        .or_else(|| variable_directory(lookup, "HOME").map(|home| home.join(".cache")))
}

/// Says `message` in the framework's log, the first time only.
#[cfg(all(unix, not(target_os = "macos")))]
fn warn_once(message: &str) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        crate::log::error(&format!("rustnative: {message}"));
    }
}

#[cfg(target_os = "macos")]
fn user_base(lookup: Lookup<'_>) -> Option<PathBuf> {
    variable_directory(lookup, "TMPDIR")
}

#[cfg(windows)]
fn user_base(lookup: Lookup<'_>) -> Option<PathBuf> {
    variable_directory(lookup, "LOCALAPPDATA")
}

#[cfg(not(any(unix, windows)))]
fn user_base(_lookup: Lookup<'_>) -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn shared_fallback(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{name}-{}", effective_user_id()))
}

#[cfg(not(unix))]
fn shared_fallback(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

#[cfg(unix)]
fn effective_user_id() -> u32 {
    // Miri answers 1000 to everybody, but says truly whose a file is: on a
    // machine where the user is another, every private folder was refused.
    #[cfg(miri)]
    if let Ok(process) = std::fs::metadata("/proc/self") {
        return std::os::unix::fs::MetadataExt::uid(&process);
    }
    rustix::process::geteuid().as_raw()
}

/// Creates `path` (and any missing parents) readable by its owner alone —
/// mode `0700` on Unix — or, when it exists, checks it is still that:
/// see [`check_private_directory`].
///
/// # Errors
///
/// The directory cannot be created, or the one there is not private.
pub fn private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path)?;
    check_private_directory(path)
}

/// Checks `path` is a directory itself — not a symbolic link to one — and,
/// on Unix, that it belongs to this process's user and that no other user
/// has any access to it. A reader calls this before trusting what it finds
/// there.
///
/// # Errors
///
/// `path` cannot be read (`NotFound` when it does not exist), or it fails
/// a check (`PermissionDenied`, naming which).
pub fn check_private_directory(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    let refuse = |why: String| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} {why}; remove it and try again", path.display()),
        ))
    };
    if !metadata.file_type().is_dir() {
        return refuse("is not a directory (or is a symbolic link)".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let user = effective_user_id();
        if metadata.uid() != user {
            return refuse(format!("belongs to user {}, not {user}", metadata.uid()));
        }
        let mode = metadata.mode() & 0o777;
        if mode & 0o077 != 0 {
            return refuse(format!("is open to other users (mode {mode:03o}, not 700)"));
        }
    }
    Ok(())
}

/// Creates `path` for writing, readable and writable by its owner alone
/// (mode `0600` on Unix). It must not exist: nothing already there — a
/// file, or a symbolic link planted at the name — is opened or followed.
///
/// # Errors
///
/// Something is already at `path` (`AlreadyExists`), or it cannot be
/// created.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    create_new(path, 0o600)
}

/// [`create_private_file`] for an executable: mode `0700` on Unix, so its
/// owner can run it and nobody else can read, write, or run it.
///
/// # Errors
///
/// As [`create_private_file`].
pub fn create_private_executable(path: &Path) -> io::Result<File> {
    create_new(path, 0o700)
}

/// The open flag that refuses a link where the file should be.
#[cfg(unix)]
fn no_follow() -> io::Result<i32> {
    i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(io::Error::other)
}

#[cfg(unix)]
fn create_new(path: &Path, mode: u32) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // `create_new` is `O_CREAT | O_EXCL`, which already refuses a link at
    // the final component; `O_NOFOLLOW` says so explicitly. (std adds
    // `O_CLOEXEC` itself.)
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(no_follow()?)
        .open(path)
}

#[cfg(not(unix))]
fn create_new(path: &Path, _mode: u32) -> io::Result<File> {
    // `CREATE_NEW` on Windows: fails on anything already at the name,
    // links included. The file inherits the per-user directory's ACL.
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

/// What a write of the file `name` that survives a power cut does, in order.
#[cfg(test)]
pub(crate) fn in_order(name: &str) -> [String; 4] {
    // Windows cannot flush a folder: it flushes the renamed file.
    let last = if cfg!(windows) { format!("flush {name}") } else { "flush the folder".to_owned() };
    ["write temporary".to_owned(), "flush temporary".to_owned(), format!("rename to {name}"), last]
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

    /// [`scratch`]'s path, with nothing there.
    fn unmade(name: &str) -> PathBuf {
        let directory = scratch(name);
        std::fs::remove_dir(&directory).unwrap();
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

    // Task 3.9 step 1: without a flush before the rename, a power cut leaves
    // the new name on a file whose contents never reached the disk; without
    // one after it, the old file. No kill of a process shows either.
    #[test]
    fn a_write_is_on_disk_before_its_rename_and_the_rename_before_it_returns() {
        let directory = scratch("flushed");
        let path = directory.join("document.txt");
        for contents in [b"first", b"again"] {
            let steps = recorded(&directory, || write_atomic(&path, contents).unwrap());
            assert_eq!(steps, in_order("document.txt"));
            let steps = recorded(&directory, || write_atomic_private(&path, contents).unwrap());
            assert_eq!(steps, in_order("document.txt"));
        }
        let steps = recorded(&directory, || {
            use crate::services::{DocumentService as _, FileDocuments};
            let location = path.display().to_string();
            let writing = FileDocuments.write(location, b"by a dialog".to_vec());
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(writing)
                .unwrap();
        });
        assert_eq!(steps, in_order("document.txt"), "another thread's writes are recorded too");
        assert_eq!(std::fs::read(&path).unwrap(), b"by a dialog");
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

    // U51c review 5: opened through a link, the lock was a file of someone
    // else's choosing, made where it was not there.
    #[cfg(unix)]
    #[test]
    fn a_link_where_the_lock_should_be_is_refused() {
        let directory = scratch("lock-link");
        let (elsewhere, lock) = (directory.join("elsewhere"), directory.join("store.lock"));
        std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
        assert!(try_lock(&lock).is_err());
        assert!(!elsewhere.exists(), "nothing was made through the link");
        std::fs::remove_file(&lock).unwrap();
        assert!(try_lock(&lock).unwrap().is_some(), "a file of its own is locked");
    }

    // A process that another thread starts has a copy of every descriptor
    // until it runs its program: the next writer was told that another
    // process has the file.
    #[cfg(unix)]
    #[test]
    fn a_lock_ends_with_its_holder_though_a_copy_of_its_file_is_open() {
        let path = scratch("lock-copy").join("store.lock");
        let lock = try_lock(&path).unwrap().unwrap();
        let copy = lock.0.try_clone().unwrap();
        assert!(try_lock(&path).unwrap().is_none(), "it is held");
        drop(lock);
        let next = try_lock(&path).unwrap();
        assert!(next.is_some(), "it is given back, not only closed");
        drop(copy);
        assert!(try_lock(&path).unwrap().is_none(), "the old copy ends nobody else's");
    }

    // Taken while the file is still open to be written: what the system
    // does when it is closed must not change it, or the next save of a
    // document finds a file that somebody else seems to have written.
    #[test]
    fn a_saved_file_keeps_the_time_the_save_told() {
        let path = scratch("timed").join("document.txt");
        for text in ["", "new", "a longer one"] {
            for _ in 0..20 {
                let told = write_atomic_timed(&path, text.as_bytes()).unwrap();
                let kept = std::fs::metadata(&path).unwrap().modified().unwrap();
                assert_eq!(told, Some(kept), "{text:?}");
            }
        }
    }

    // A share or a stick may set the time as the file is closed, as writing
    // does here.
    #[cfg(windows)]
    #[test]
    fn nothing_moves_the_time_of_a_written_file_but_another_writer() {
        let directory = scratch("time-set");
        let path = directory.join("document.txt");
        let access = Access::for_replacing(&path, &directory, false).unwrap();
        let (temporary, mut file) =
            create_temporary(&directory, "document.txt".as_ref(), &access).unwrap();
        fill(&mut file, &temporary, b"new", &access).unwrap();
        let told = file.metadata().unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        file.write_all(b", and more").unwrap();
        file.sync_all().unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), told);
    }

    // A share can rename the file and lose the answer; the clean-up then has
    // the document in its hand, and the old one is gone already.
    #[test]
    fn a_rename_that_took_place_is_not_cleaned_up() {
        let directory = scratch("renamed");
        let path = directory.join("document.txt");
        std::fs::write(&path, b"old").unwrap();
        let access = Access::for_replacing(&path, &directory, false).unwrap();
        let make = || create_temporary(&directory, "document.txt".as_ref(), &access).unwrap();
        let (temporary, mut file) = make();
        fill(&mut file, &temporary, b"new", &access).unwrap();
        std::fs::rename(&temporary, &path).unwrap();
        discard(&file, &temporary);
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        let (temporary, file) = make();
        discard(&file, &temporary);
        drop(file);
        assert!(!temporary.exists(), "one that was not renamed is removed");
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

    // The umask was read from a file in the shared temporary folder whose name
    // anybody could guess. With one there already it was taken for `022`.
    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "it starts a process")]
    fn a_new_file_follows_a_strict_umask_whatever_the_temporary_folder_has() {
        use std::os::unix::fs::PermissionsExt as _;
        const NEW: &str = "RUSTNATIVE_TEST_UMASK_FILE";
        if let Some(new) = std::env::var_os(NEW) {
            write_atomic(new, b"x").unwrap();
            return;
        }
        let directory = scratch("umask");
        let temporary = directory.join("tmp");
        std::fs::create_dir(&temporary).unwrap();
        let new = directory.join("new.txt");
        // `exec` keeps the process id.
        let script = "umask 077; : > \"$TMPDIR/.rustnative-umask-$$\"; exec \"$0\" \"$@\"";
        let name = "a_new_file_follows_a_strict_umask_whatever_the_temporary_folder_has";
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .arg(std::env::current_exe().unwrap())
            .arg(name)
            .env("TMPDIR", &temporary)
            .env(NEW, &new)
            .output()
            .unwrap();
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stdout));
        let mode = std::fs::metadata(&new).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 1, "nothing is put there");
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

    #[test]
    fn a_private_file_is_new_and_never_followed() {
        let directory = unmade("file");
        private_directory(&directory).unwrap();
        let path = directory.join("endpoint.json");
        drop(create_private_file(&path).unwrap());
        assert_eq!(
            create_private_file(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists,
            "an existing file is not reused"
        );
        #[cfg(unix)]
        {
            let target = directory.join("target");
            let link = directory.join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(create_private_file(&link).is_err(), "a planted link is not followed");
            assert!(!target.exists());
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn modes_are_owner_only_and_an_open_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let directory = unmade("private-modes");
        private_directory(&directory).unwrap();
        assert_eq!(mode(&directory), 0o700);
        let file = directory.join("file");
        drop(create_private_file(&file).unwrap());
        assert_eq!(mode(&file), 0o600);
        let executable = directory.join("executable");
        drop(create_private_executable(&executable).unwrap());
        assert_eq!(mode(&executable), 0o700);

        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = private_directory(&directory).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");

        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = unmade("private-modes-link");
        std::os::unix::fs::symlink(&directory, &link).unwrap();
        assert!(private_directory(&link).is_err(), "a link to a directory is not one");

        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
    }

    // U37 (from U20b round 3): a runtime directory that is set but missing.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn an_unusable_runtime_directory_falls_back_to_the_cache_directory() {
        let cache = unmade("cache");
        let open = unmade("open-runtime");
        std::fs::create_dir_all(&open).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let missing = unmade("missing-runtime");
        for runtime in [&missing, &open] {
            let lookup = |name: &'static str| match name {
                "XDG_RUNTIME_DIR" => Some(runtime.clone().into_os_string()),
                "XDG_CACHE_HOME" => Some(cache.clone().into_os_string()),
                _ => None,
            };
            assert_eq!(user_base(&lookup), Some(cache.clone()), "{}", runtime.display());
        }
        let usable = unmade("usable-runtime");
        private_directory(&usable).unwrap();
        let lookup = |name: &'static str| match name {
            "XDG_RUNTIME_DIR" => Some(usable.clone().into_os_string()),
            "XDG_CACHE_HOME" => Some(cache.clone().into_os_string()),
            _ => None,
        };
        assert_eq!(user_base(&lookup), Some(usable.clone()), "a usable one is used");
        std::fs::remove_dir_all(&open).unwrap();
        std::fs::remove_dir_all(&usable).unwrap();
    }
}
