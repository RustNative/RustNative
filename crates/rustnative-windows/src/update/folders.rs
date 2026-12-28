//! The folders beside an installation's versions: one being filled with a
//! new version, an old one moved aside for it, and one to be removed.
//!
//! Each has a name of its own, `.<version>~<process>-<count>.new`, `.old` or
//! `.gone`, so what an interrupted update left is in no other's way, whether or not it
//! can be removed. Who fills or moves one has its `.held` file open for as
//! long, shared with no one; Windows deletes that file when it is closed, also
//! by the end of the process. That is what tells [`clear`] a folder in use
//! from one left behind.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rustnative_core::fs::retry_sharing;
use rustnative_update::Version;

use crate::ffi::{has_directory_attribute, open_until_closed};

/// Being filled with a new version.
const NEW: &str = "new";
/// A version moved aside for another of its name.
const OLD: &str = "old";
/// A version nobody needs any more, moved aside to be removed.
const GONE: &str = "gone";

/// A folder no other process has, for as long as this is kept.
#[derive(Debug)]
pub(super) struct Folder {
    pub(super) path: PathBuf,
    _held: File,
}

impl Folder {
    /// An empty folder of its own in `versions`, for `version`.
    pub(super) fn create(versions: &Path, version: &Version) -> io::Result<Self> {
        let folder = Self::named(versions, version, NEW)?;
        std::fs::create_dir(&folder.path)?;
        Ok(folder)
    }

    /// A name in `versions` that nothing has, held; the folder is not made.
    fn named(versions: &Path, version: &Version, kind: &str) -> io::Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(versions)?;
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let path = versions.join(format!(".{version}~{}-{count}.{kind}", std::process::id()));
            // Taken already by a process of this id that has ended.
            if path.symlink_metadata().is_err() {
                return Ok(Self { _held: hold(&path)?, path });
            }
        }
    }

    /// Makes this folder `version` in `versions`. What had that name is moved
    /// aside first, and back when the new one cannot take its place, so a
    /// version is never gone, and never half of each.
    pub(super) fn publish(&self, versions: &Path, version: &Version) -> io::Result<PathBuf> {
        let target = versions.join(version.as_str());
        let aside = Self::named(versions, version, OLD)?;
        let had_one = match retry_sharing(|| std::fs::rename(&target, &aside.path)) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if let Err(error) = retry_sharing(|| std::fs::rename(&self.path, &target)) {
            if had_one {
                // Should this fail too, `clear` does it later.
                said(&aside.path, retry_sharing(|| std::fs::rename(&aside.path, &target)));
            }
            return Err(error);
        }
        Ok(target)
    }
}

/// Opens the file that says `folder` is in use; refused while another has it.
fn hold(folder: &Path) -> io::Result<File> {
    let mut file = folder.as_os_str().to_owned();
    file.push(".held");
    open_until_closed(Path::new(&file))
}

/// Removes what earlier updates left in `versions`, except what is in use.
/// Best effort: what cannot be removed is said, and tried again next time.
pub(super) fn clear(versions: &Path) {
    let entries = match std::fs::read_dir(versions) {
        Ok(entries) => entries,
        Err(error) => return said(versions, Err(error)),
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        // Also a `.held` file whose folder is gone, which a power loss leaves.
        let name = name.strip_suffix(".held").unwrap_or(name);
        let path = versions.join(name);
        if let Some((version, kind)) = parts(name) {
            let Ok(_held) = hold(&path) else { continue };
            let target = versions.join(version.as_str());
            if kind == OLD && !target.exists() && path.exists() {
                // Interrupted between the two renames of `publish`.
                said(&path, retry_sharing(|| std::fs::rename(&path, &target)));
            } else {
                said(&path, remove(&path));
            }
        } else if is_abandoned_staging(&path, name) {
            said(&path, remove(&path));
        }
    }
}

/// Removes the versions in `versions` that are older than `than`, except
/// `kept`. Each is moved aside whole first, which Windows refuses while a
/// program runs from it or has a file of it open: such a one stays whole.
/// Best effort, as [`clear`].
pub(super) fn remove_older(versions: &Path, than: &Version, kept: &[Version]) {
    let entries = match std::fs::read_dir(versions) {
        Ok(entries) => entries,
        Err(error) => return said(versions, Err(error)),
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(Ok(version)) = name.to_str().map(str::parse::<Version>) else { continue };
        if version.precedence(than).is_lt() && !kept.contains(&version) {
            let path = entry.path();
            let moved = Folder::named(versions, &version, GONE).and_then(|gone| {
                retry_sharing(|| std::fs::rename(&path, &gone.path))?;
                remove(&gone.path)
            });
            said(&path, moved);
        }
    }
}

/// The version and the kind a name of [`Folder::named`]'s says.
fn parts(name: &str) -> Option<(Version, &str)> {
    let (version, rest) = name.strip_prefix('.')?.split_once('~')?;
    let (_, kind) = rest.split_once('.')?;
    [NEW, OLD, GONE].contains(&kind).then_some(())?;
    Some((version.parse().ok()?, kind))
}

/// Whether `path` is the `<version>.staging` of a release before these names,
/// which nothing holds: only one that has not changed for a day, as that
/// release may be filling it now. `1.0.0-rc.staging` is a version, and stays.
fn is_abandoned_staging(path: &Path, name: &str) -> bool {
    const LONG: Duration = Duration::from_secs(24 * 60 * 60);
    name.strip_suffix(".staging").is_some_and(|version| version.parse::<Version>().is_ok())
        && name.parse::<Version>().is_err()
        && path
            .symlink_metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|changed| changed.elapsed().is_ok_and(|age| age > LONG))
}

/// Removes `path` and all in it, going on past what cannot be; the first
/// error is returned, and one already gone is none. A link or junction is
/// removed itself, and never followed.
///
/// Not `std::fs::remove_dir_all`: that opens each folder a second time, which
/// some machines refuse below `%LOCALAPPDATA%\Programs`, where installations
/// are (os error 32, whatever is in it).
fn remove(path: &Path) -> io::Result<()> {
    let metadata = match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        metadata => metadata?,
    };
    if !has_directory_attribute(&metadata) {
        return retry_sharing(|| std::fs::remove_file(path));
    }
    let mut outcome = Ok(());
    // Not so for a link or a junction, which has the attribute all the same.
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let removed = entry.and_then(|entry| remove(&entry.path()));
            outcome = outcome.and(removed);
        }
    }
    outcome?;
    retry_sharing(|| std::fs::remove_dir(path))
}

/// Says a failure that stops nothing in the error log.
fn said(path: &Path, outcome: io::Result<()>) {
    if let Err(error) = outcome {
        rustnative_core::log::error(&format!(
            "rustnative: a folder of an earlier update stays for now: {}: {error}",
            path.display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `versions` folder of the test's own, removed when it ends.
    struct Versions(PathBuf);

    impl Versions {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("rustnative-{name}-{}", std::process::id()));
            remove(&path).unwrap();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// Writes `text` to the file `name`, and its folders.
        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Versions {
        fn drop(&mut self) {
            said(&self.0, remove(&self.0));
        }
    }

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    #[test]
    fn a_version_that_cannot_be_replaced_comes_back() {
        let versions = Versions::new("publish");
        versions.write("2.0.0/a.txt", "old");
        let new = Folder::create(&versions.0, &version("2.0.0")).unwrap();
        std::fs::write(new.path.join("a.txt"), "new").unwrap();
        // Windows renames no folder with an open file in it.
        let open = File::open(new.path.join("a.txt")).unwrap();
        new.publish(&versions.0, &version("2.0.0")).unwrap_err();
        let read = || std::fs::read_to_string(versions.0.join("2.0.0/a.txt")).unwrap();
        assert_eq!(read(), "old");
        drop(open);
        new.publish(&versions.0, &version("2.0.0")).unwrap();
        assert_eq!(read(), "new");
        drop(new);
        clear(&versions.0);
        assert_eq!(versions.names(), ["2.0.0"]);
    }

    #[test]
    fn a_version_moved_aside_by_an_update_that_ended_there_comes_back() {
        let versions = Versions::new("interrupted");
        versions.write(".2.0.0~1-0.old/a.txt", "old");
        versions.write(".2.0.0~1-1.new/a.txt", "half");
        versions.write(".3.0.0~1-2.new.held", "");
        clear(&versions.0);
        assert_eq!(versions.names(), ["2.0.0"]);
        assert_eq!(std::fs::read_to_string(versions.0.join("2.0.0/a.txt")).unwrap(), "old");
    }

    #[test]
    fn a_folder_another_update_is_filling_is_left_alone() {
        let versions = Versions::new("in-use");
        let filling = Folder::create(&versions.0, &version("2.0.0")).unwrap();
        std::fs::write(filling.path.join("a.txt"), "half").unwrap();
        // One of an earlier release, which nothing holds, begun just now.
        versions.write("3.0.0.staging/a.txt", "half");
        versions.write("4.0.0-rc.staging/a.txt", "a version of that name");
        clear(&versions.0);
        assert!(filling.path.join("a.txt").exists());
        assert!(versions.0.join("3.0.0.staging/a.txt").exists());
        assert!(!is_abandoned_staging(&versions.0.join("4.0.0-rc.staging"), "4.0.0-rc.staging"));
        let path = filling.path.clone();
        drop(filling);
        clear(&versions.0);
        assert!(!path.exists(), "left behind now");
    }

    #[test]
    fn a_junction_in_a_leftover_goes_without_what_it_leads_to() {
        let versions = Versions::new("junction");
        let kept = Versions::new("junction-target");
        let file = kept.write("deep/kept.txt", "kept");
        versions.write(".2.0.0~1-0.new/a.txt", "half");
        let junction = versions.0.join(".2.0.0~1-0.new").join("link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&junction, &kept.0])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(junction.join("deep/kept.txt").exists(), "it leads there");
        clear(&versions.0);
        assert_eq!(versions.names(), [""; 0]);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "kept");
    }

    // Branch review U3: each update left one more whole program on the disk.
    #[test]
    fn older_versions_go_whole_or_not_at_all() {
        let versions = Versions::new("older");
        for name in ["0.8.0", "0.9.0", "1.0.0", "1.1.0-rc.1", "1.1.0", "1.2.0"] {
            versions.write(&format!("{name}/a.txt"), name);
            versions.write(&format!("{name}/b.txt"), name);
        }
        versions.write("current", "1.1.0");
        versions.write("notes/a.txt", "no version");
        let in_use = File::open(versions.0.join("0.8.0/b.txt")).unwrap();
        let older = || remove_older(&versions.0, &version("1.1.0"), &[version("1.0.0")]);
        older();
        let left = ["1.0.0", "1.1.0", "1.2.0", "current", "notes"];
        assert_eq!(versions.names(), [&["0.8.0"], &left[..]].concat());
        assert!(versions.0.join("0.8.0/a.txt").exists(), "one in use stays whole");
        drop(in_use);
        older();
        assert_eq!(versions.names(), left);
    }

    #[test]
    fn a_removal_that_was_interrupted_is_finished_and_brings_nothing_back() {
        let versions = Versions::new("gone");
        versions.write(".1.0.0~1-0.gone/a.txt", "half");
        clear(&versions.0);
        assert_eq!(versions.names(), [""; 0]);
    }
}
