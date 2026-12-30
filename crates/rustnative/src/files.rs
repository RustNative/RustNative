//! Writing files, whole or not at all.
//!
//! Every file `rustnative` leaves for someone — an artifact, a report, a
//! project's own source — goes through here, so a write that is interrupted
//! (Ctrl+C, a full disk, a crash) leaves the old file, or none, at the final
//! path and never half of the new one. A test in this module refuses a
//! plain `std::fs::write` or `std::fs::copy` anywhere else in the crate,
//! and a plain `canonicalize`, for which there is [`canonical`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

// How a command changes the files someone keeps: for real, or, with
// `--dry-run`, by naming each one. A command that replaces such a file takes
// this and writes through it, so it cannot have the option and still write.
// (No doc comment: clap would show it as the command's own description.)
#[derive(Debug, Clone, Copy, Default, clap::Args)]
pub struct Edits {
    /// Name what would be made, replaced, or changed, and change nothing.
    #[arg(long, global = true)]
    pub dry_run: bool,
}

impl Edits {
    /// [`write()`], once [`has_place`] says that it can be; whether the
    /// file was written.
    ///
    /// # Errors
    ///
    /// As [`has_place`] and [`write()`].
    pub fn write(self, path: &Path, bytes: impl AsRef<[u8]>) -> Result<bool> {
        has_place(path, false)?;
        self.write_placed(path, bytes)
    }

    /// [`Edits::write`], making the file's folder if it is not there.
    ///
    /// # Errors
    ///
    /// As [`Edits::write`], or the folder cannot be made.
    pub fn write_in_folder(self, path: &Path, bytes: impl AsRef<[u8]>) -> Result<bool> {
        has_place(path, true)?;
        if !self.dry_run {
            make_folder_of(path)?;
        }
        self.write_placed(path, bytes)
    }

    fn write_placed(self, path: &Path, bytes: impl AsRef<[u8]>) -> Result<bool> {
        if self.dry_run {
            let does = if path.symlink_metadata().is_ok() { "replace" } else { "make" };
            println!("dry run: would {does} {}", path.display());
            return Ok(false);
        }
        write(path, bytes).map(|()| true)
    }

    /// [`write_together`], which refuses the same files in a dry run;
    /// whether they were written.
    ///
    /// # Errors
    ///
    /// As [`write_together`].
    pub fn write_together(
        self,
        new: &[(PathBuf, String)],
        changed: &[(PathBuf, String)],
    ) -> Result<bool> {
        if self.dry_run {
            none_is_there(new)?;
            for (path, text) in new.iter().chain(changed) {
                read_if_there(path)?;
                self.write_in_folder(path, text)?;
            }
            return Ok(false);
        }
        write_together(new, changed).map(|()| true)
    }
}

/// Refuses a `path` that no file can be written to: a folder, or one in a
/// folder that is not there and, with `makes_folder`, cannot be made. What
/// only writing shows is not looked at: permissions, and a full disk.
///
/// # Errors
///
/// [`Error::Usage`] naming what is in the way.
pub fn has_place(path: &Path, makes_folder: bool) -> Result<()> {
    if path.is_dir() {
        return Err(Error::Usage(format!("{} is a folder", path.display())));
    }
    // `x.h` is in the folder ``, the one this command runs in.
    let is_here = |folder: &Path| folder.as_os_str().is_empty() || folder.is_dir();
    let Some(folder) = path.parent() else { return Ok(()) };
    let nearest = folder
        .ancestors()
        .find(|folder| !makes_folder || is_here(folder) || folder.symlink_metadata().is_ok())
        .unwrap_or(folder);
    if is_here(nearest) {
        return Ok(());
    }
    let why = if nearest.exists() { "is not a folder" } else { "is not there" };
    Err(Error::Usage(format!("{} cannot be written: {} {why}", path.display(), nearest.display())))
}

/// Makes the folder `path` is in, if it is not there.
///
/// # Errors
///
/// [`Error::Io`] naming `path`.
pub fn make_folder_of(path: &Path) -> Result<()> {
    path.parent().map_or(Ok(()), std::fs::create_dir_all).map_err(|cause| Error::Io {
        what: format!("create the folder of {}", path.display()),
        cause,
    })
}

/// Refuses a file of `new` that is there already.
fn none_is_there(new: &[(PathBuf, String)]) -> Result<()> {
    match new.iter().find(|(path, _)| path.symlink_metadata().is_ok()) {
        Some((there, _)) => {
            Err(Error::Usage(format!("{} already exists; nothing was written", there.display())))
        }
        None => Ok(()),
    }
}

/// Writes `bytes` to `path`, replacing what is there only once all of them
/// are on disk. The folder must exist.
///
/// # Errors
///
/// [`Error::Io`] naming the file.
pub fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    rustnative_core::fs::write_atomic(path, bytes.as_ref())
        .map_err(|cause| Error::Io { what: format!("write {}", path.display()), cause })
}

/// Copies the file `from` to `to`, with its permissions, replacing `to` only
/// once the copy is complete. The folder must exist.
///
/// # Errors
///
/// [`Error::Io`] naming both files.
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    produce(to, |partial| {
        std::fs::copy(from, partial).map(|_| ()).map_err(|cause| Error::Io {
            what: format!("copy {} to {}", from.display(), to.display()),
            cause,
        })
    })
}

/// Copies the folder `from` into `to`, which is created if it is not there.
/// Anything that cannot be read is an error, never a file quietly missing
/// from what is built or packaged. A symbolic link is refused: following one
/// can leave the folder, or never end.
///
/// # Errors
///
/// [`Error::Io`] naming the file, or [`Error::Usage`] naming the link.
pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)
        .map_err(|cause| Error::Io { what: format!("create {}", to.display()), cause })?;
    let io = |cause| Error::Io { what: format!("read {}", from.display()), cause };
    for entry in std::fs::read_dir(from).map_err(io)? {
        let entry = entry.map_err(io)?;
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(io)?;
        if kind.is_symlink() {
            return Err(Error::Usage(format!(
                "{} is a symbolic link: put the files themselves there",
                path.display()
            )));
        } else if kind.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            copy(&path, &target)?;
        }
    }
    Ok(())
}

/// `path` with its links followed, as other programs take it. On Windows
/// the standard library answers in the verbatim form (`\\?\C:\…`), which
/// Cargo, `cmd.exe` and the batch files it runs (`gradle.bat`) do not read
/// as a path; so nothing else in the crate asks it.
///
/// # Errors
///
/// The path is not there, or cannot be read.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(plain)
}

/// `path` without the verbatim prefix.
fn plain(path: PathBuf) -> PathBuf {
    let shorter = path.to_str().and_then(|text| {
        text.strip_prefix(r"\\?\UNC\")
            .map(|share| format!(r"\\{share}"))
            .or_else(|| text.strip_prefix(r"\\?\").map(str::to_owned))
    });
    shorter.map_or(path, PathBuf::from)
}

/// Every file under `folder` with the extension `extension`, in order,
/// without following symbolic links (a link to a folder above would never
/// end) or entering `target` and hidden folders. A folder that is not there
/// has none.
///
/// # Errors
///
/// [`Error::Io`] naming a folder that is there and cannot be read.
pub fn with_extension(folder: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    collect(folder, extension, &mut found)?;
    found.sort();
    Ok(found)
}

fn collect(folder: &Path, extension: &str, found: &mut Vec<PathBuf>) -> Result<()> {
    let io = |cause| Error::Io { what: format!("read {}", folder.display()), cause };
    let entries = match std::fs::read_dir(folder) {
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries.map_err(io)?,
    };
    for entry in entries {
        let entry = entry.map_err(io)?;
        let (path, kind) = (entry.path(), entry.file_type().map_err(io)?);
        let name = entry.file_name();
        if kind.is_dir() {
            if name != "target" && !name.to_string_lossy().starts_with('.') {
                collect(&path, extension, found)?;
            }
        } else if kind.is_file() && path.extension().is_some_and(|found| found == extension) {
            found.push(path);
        }
    }
    Ok(())
}

/// Reads the text file `path`; `None` only when it is not there. A file
/// that is there and cannot be read (or is not UTF-8) is an error, so
/// nothing is ever written over it as if it had been empty.
///
/// # Errors
///
/// [`Error::Io`] naming the file.
pub fn read_if_there(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(Error::Io { what: format!("read {}", path.display()), cause }),
    }
}

/// Writes every file of `new`, none of which may be there yet, and of
/// `changed`, whose old contents are put back if any write fails: a step
/// that makes several files leaves all of them or none.
///
/// # Errors
///
/// [`Error::Usage`] naming a file of `new` that is there (nothing is
/// written), or [`Error::Io`].
fn write_together(new: &[(PathBuf, String)], changed: &[(PathBuf, String)]) -> Result<()> {
    none_is_there(new)?;
    let mut done: Vec<(&Path, Option<String>)> = Vec::new();
    for (path, text) in new.iter().chain(changed) {
        let written = read_if_there(path).and_then(|before| {
            make_folder_of(path)?;
            write(path, text)?;
            Ok(before)
        });
        match written {
            Ok(before) => done.push((path, before)),
            Err(error) => {
                for (path, before) in done.into_iter().rev() {
                    let undone = match before {
                        Some(text) => write(path, text).is_ok(),
                        None => std::fs::remove_file(path).is_ok(),
                    };
                    if !undone {
                        rustnative_core::log::error(&format!(
                            "warning: {} could not be put back",
                            path.display()
                        ));
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

/// `edit` of `text` with every line ended by `\n`, then given `text`'s own
/// line ends back: an edit never has to think of `\r\n`.
///
/// # Errors
///
/// `edit`'s own.
pub fn keep_line_ends(text: &str, edit: impl FnOnce(&str) -> Result<String>) -> Result<String> {
    if text.contains("\r\n") {
        Ok(edit(&text.replace("\r\n", "\n"))?.replace('\n', "\r\n"))
    } else {
        edit(text)
    }
}

/// Runs `make` on a path beside `path`, and moves what it made to `path`
/// once it succeeds and is on disk: for a tool that writes its own output
/// file. The name keeps `path`'s extension, which such tools read.
///
/// # Errors
///
/// `make`'s own, or [`Error::Io`] when the result cannot be moved.
pub fn produce(path: &Path, make: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let partial = partial_name(path);
    let outcome = make(&partial).and_then(|()| {
        flush(&partial)
            .and_then(|()| rustnative_core::fs::retry_sharing(|| std::fs::rename(&partial, path)))
            .inspect(|()| rustnative_core::fs::note("rename to", path))
            .map_err(|cause| Error::Io { what: format!("write {}", path.display()), cause })
    });
    if outcome.is_err() && std::fs::remove_file(&partial).is_err() && partial.exists() {
        rustnative_core::log::error(&format!(
            "warning: {} is unfinished and could not be removed",
            partial.display()
        ));
    }
    outcome
}

/// Waits until the contents of `path` are on disk: a rename can reach it
/// before them, and a power cut between the two would leave an empty file
/// under the final name.
fn flush(path: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        // Windows flushes only what is open for writing, which a read-only
        // file cannot be.
        if std::fs::metadata(path)?.permissions().readonly() {
            return Ok(());
        }
        std::fs::File::options().write(true).open(path)?.sync_all()?;
    } else {
        std::fs::File::open(path)?.sync_all()?;
    }
    rustnative_core::fs::note("flush", path);
    Ok(())
}

/// `dir/app.msix` → `dir/.partial-<pid>-app.msix`.
fn partial_name(path: &Path) -> PathBuf {
    let mut name = OsString::from(format!(".partial-{}-", std::process::id()));
    name.push(path.file_name().unwrap_or_default());
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("rustnative-files-{name}-{}", std::process::id()));
        crate::error::clear_directory(&folder).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    // Task 9.3: what a failed or interrupted step leaves.
    #[test]
    fn a_step_that_fails_leaves_the_old_file_and_nothing_beside_it() {
        let folder = scratch("fails");
        let target = folder.join("app.msix");
        std::fs::write(&target, b"the last good package").unwrap();
        let failed = produce(&target, |partial| {
            assert_eq!(partial.extension(), target.extension(), "tools read the extension");
            assert_ne!(partial, target);
            std::fs::write(partial, b"half of a pack").unwrap();
            Err(Error::Failed("the tool stopped".to_owned()))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"the last good package");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "the partial file is gone");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // Task 3.9 step 1: no kill of a process shows a flush that is missing.
    #[test]
    fn what_a_tool_made_is_on_disk_before_it_gets_its_name() {
        let folder = scratch("flushed");
        let target = folder.join("app.msix");
        let partial = partial_name(&target).file_name().unwrap().to_string_lossy().into_owned();
        let steps = rustnative_core::fs::recorded(&folder, || {
            produce(&target, |partial| {
                std::fs::write(partial, b"a pack").unwrap();
                Ok(())
            })
            .unwrap();
        });
        assert_eq!(steps, [format!("flush {partial}"), "rename to app.msix".to_owned()]);
        let steps = rustnative_core::fs::recorded(&folder, || write(&target, b"text").unwrap());
        assert_eq!(steps[..3], ["write temporary", "flush temporary", "rename to app.msix"]);
        assert_eq!(steps.len(), 4, "and the rename: {steps:?}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // L10-F18 (2): several files, all or none.
    #[test]
    fn files_written_together_are_all_there_or_none_is() {
        let folder = scratch("together");
        let (one, lib) = (folder.join("one.rs"), folder.join("lib.rs"));
        std::fs::write(&lib, "old").unwrap();
        // A folder is where the last file should go, so its write fails.
        let blocked = folder.join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        let new = [(one.clone(), "1".to_owned())];
        let changed = [(lib.clone(), "new".to_owned()), (blocked, String::new())];
        assert!(write_together(&new, &changed).is_err());
        assert!(!one.exists(), "what was made is gone");
        assert_eq!(std::fs::read_to_string(&lib).unwrap(), "old", "what was changed is back");

        // L10.10: a dry run refuses what the real one would, and writes
        // nothing.
        let dry = Edits { dry_run: true };
        assert!(!dry.write_together(&new, &changed[..1]).unwrap());
        assert!(!one.exists());
        assert_eq!(std::fs::read_to_string(&lib).unwrap(), "old");
        assert!(dry.write_together(&changed[..1], &[]).is_err());

        write_together(&new, &changed[..1]).unwrap();
        assert_eq!(std::fs::read_to_string(&lib).unwrap(), "new");
        assert!(write_together(&new, &[]).is_err(), "a file that is there is not replaced");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_copy_replaces_the_file_and_a_missing_source_leaves_it() {
        let folder = scratch("copy");
        let (from, to) = (folder.join("new"), folder.join("installed"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        assert!(copy(&folder.join("absent"), &to).is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        copy(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // L10-F15: what is copied can be read-only, which is not opened for
    // writing to be flushed.
    #[test]
    fn a_read_only_file_is_copied_with_its_permissions() {
        let folder = scratch("read-only");
        let (from, to) = (folder.join("from"), folder.join("to"));
        std::fs::write(&from, b"kept").unwrap();
        let mut permissions = std::fs::metadata(&from).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&from, permissions).unwrap();
        copy(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"kept");
        assert!(std::fs::metadata(&to).unwrap().permissions().readonly());
        // Windows removes no read-only file.
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "the files are removed on the next lines"
        )]
        for path in [&from, &to] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions).unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // L10-F13: a canonical path goes to Cargo, Gradle's batch file, and
    // `JAVA_HOME`, none of which take the verbatim form.
    #[test]
    fn a_canonical_path_is_one_other_programs_take() {
        for (verbatim, expected) in [
            (r"\\?\C:\Program Files\jdk", r"C:\Program Files\jdk"),
            (r"\\?\UNC\server\share\jdk", r"\\server\share\jdk"),
            ("/usr/lib/jvm/jdk", "/usr/lib/jvm/jdk"),
        ] {
            assert_eq!(plain(PathBuf::from(verbatim)), PathBuf::from(expected));
        }
        let here = canonical(&std::env::current_exe().unwrap()).unwrap();
        assert!(!here.to_string_lossy().starts_with(r"\\?\"), "{}", here.display());
        assert!(here.is_file());
    }

    // L10-F16 (4), L10-F14: a link to the folder above ends both walks.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_above_is_refused_by_a_copy_and_skipped_by_a_walk() {
        let folder = scratch("links");
        let assets = folder.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("a.rs"), b"").unwrap();
        std::os::unix::fs::symlink(&folder, assets.join("up")).unwrap();
        let refused = copy_tree(&assets, &folder.join("out")).unwrap_err();
        assert!(refused.to_string().contains("symbolic link"), "{refused}");
        assert_eq!(with_extension(&folder.join("assets"), "rs").unwrap(), [assets.join("a.rs")]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // U49 W4: a dry run refuses the place the real one could not write to.
    #[test]
    fn a_dry_run_refuses_a_place_no_file_can_have() {
        let folder = scratch("place");
        std::fs::write(folder.join("file"), "").unwrap();
        std::fs::create_dir(folder.join("made")).unwrap();
        for edits in [Edits { dry_run: true }, Edits::default()] {
            for (path, in_place, in_folder) in [
                ("made", false, false),
                ("file/x.h", false, false),
                ("file/inner/x.h", false, false),
                ("missing/x.h", false, true),
                ("made/x.h", true, true),
            ] {
                let path = folder.join(path);
                assert_eq!(edits.write(&path, "").is_ok(), in_place, "{edits:?} {path:?}");
                let made = edits.write_in_folder(&path, "").is_ok();
                assert_eq!(made, in_folder, "{edits:?} {path:?}");
            }
            assert_eq!(folder.join("missing").exists(), !edits.dry_run);
            assert_eq!(folder.join("made/x.h").exists(), !edits.dry_run);
        }
        // A bare name is in the folder the command runs in.
        assert!(Edits { dry_run: true }.write(Path::new("rn-place.h"), "").is_ok());
        // A file `write_together` could not read, to put it back.
        std::fs::write(folder.join("latin1"), b"caf\xe9").unwrap();
        let changed = [(folder.join("latin1"), String::new())];
        assert!(Edits { dry_run: true }.write_together(&[], &changed).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // L10-F11, L10-F23
    #[test]
    fn only_a_file_that_is_not_there_reads_as_none() {
        let folder = scratch("read");
        assert_eq!(read_if_there(&folder.join("absent")).unwrap(), None);
        std::fs::write(folder.join("latin1"), b"/* caf\xe9 */").unwrap();
        assert!(read_if_there(&folder.join("latin1")).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // Task 9.3: Ctrl+C, or a power cut, in the middle of a package. Every
    // artifact is written by `write` or `produce` (the scan below), so what
    // is killed here is a process that does nothing else.
    #[test]
    fn a_killed_writer_leaves_nothing_unfinished_at_the_path() {
        const TARGET: &str = "RUSTNATIVE_TEST_KILLED_WRITER";
        const SIZE: usize = 2 << 20;
        if let Some(folder) = std::env::var_os(TARGET) {
            // The child: it writes until it is killed.
            let folder = PathBuf::from(folder);
            for byte in (0..=u8::MAX).cycle() {
                write(&folder.join("written"), vec![byte; SIZE]).unwrap();
                produce(&folder.join("produced"), |partial| {
                    std::fs::write(partial, vec![byte; SIZE]).unwrap();
                    Ok(())
                })
                .unwrap();
            }
        }
        let folder = scratch("killed");
        let mut seen = 0;
        for round in 0..8 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "files::tests::a_killed_writer_leaves_nothing_unfinished_at_the_path",
                ])
                .env(TARGET, &folder)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // Long enough to start, then somewhere else in a write each time.
            std::thread::sleep(std::time::Duration::from_millis(400 + 37 * round));
            child.kill().unwrap();
            child.wait().unwrap();
            for name in ["written", "produced"] {
                let Ok(found) = std::fs::read(folder.join(name)) else { continue };
                assert_eq!(found.len(), SIZE, "{name} is whole");
                assert!(found.iter().all(|byte| *byte == found[0]), "{name} is one write's");
                seen += 1;
            }
        }
        assert!(seen > 0, "no writer got as far as a file");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Every `.rs` file under `src`, without its test module.
    fn sources() -> Vec<(String, String)> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![src.clone()];
        let mut found = Vec::new();
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                    // Whatever attributes stand between `cfg(test)` and it.
                    let shipped = text
                        .rsplit_once("\nmod tests {")
                        .map_or(text.as_str(), |(before, _)| before);
                    let name =
                        path.strip_prefix(&src).unwrap().display().to_string().replace('\\', "/");
                    found.push((name, shipped.to_owned()));
                }
            }
        }
        assert!(found.len() > 30, "the scan reads the crate: {}", found.len());
        found
    }

    // Task 9.3 and L10-F19 (4)(5): the shape, not the instances. A plain
    // write can be cut off half-way; a second way of finding or running
    // Cargo is how the target folder and the error message diverged.
    #[test]
    fn files_are_written_and_cargo_is_run_in_one_place_each() {
        // The soak run's samples are appended as they are taken, so a run
        // that fails keeps what it measured. `pgo.rs` holds the text of
        // another crate's build script; the last two are only tests.
        let streamed = [
            ("soak.rs", "File::create("),
            ("pgo.rs", "fs::write("),
            ("package/readback.rs", "fs::write("),
            ("package/sign/windows_tests.rs", "fs::copy("),
        ];
        let rules: [(&str, &[&str]); 2] = [
            ("files.rs", &["fs::write(", "fs::copy(", "File::create(", "canonicalize("]),
            (
                "toolchain/cargo.rs",
                &["\"CARGO\"", "Command::new(\"cargo\")", "\"CARGO_TARGET_DIR\")"],
            ),
        ];
        let mut wrong = Vec::new();
        for (file, text) in sources() {
            for (home, patterns) in rules {
                if file == home {
                    continue;
                }
                for pattern in patterns {
                    if text.contains(pattern) && !streamed.contains(&(file.as_str(), *pattern)) {
                        wrong.push(format!("{file}: `{pattern}` belongs in {home}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
