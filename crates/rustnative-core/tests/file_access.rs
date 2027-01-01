//! A file that is replaced allows who the old one allowed: the mode, the
//! group and the access list on Linux, the access list, the label and the
//! attributes on Windows (`rustnative_core::fs`). Every test changes the
//! access of files in a folder of its own alone.
#![cfg(any(windows, target_os = "linux"))]
#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::fs::File;
use std::path::{Path, PathBuf};

use rustnative_core::fs::{create_log, write_atomic, write_atomic_private};

/// A folder that is removed again, whatever the test closed in it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("rustnative-file-access-{name}-{}", std::process::id());
        let folder = Self(std::env::temp_dir().join(name));
        std::fs::remove_dir_all(&folder.0).ok();
        std::fs::create_dir_all(&folder.0).unwrap();
        folder
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, "old").unwrap();
        path
    }
}

/// Replaces the file at `path` as a log that is full is: moved aside, and a
/// new one in its place.
fn rotate(path: &Path) {
    let full = path.with_extension("1");
    let old = File::options().append(true).open(path).unwrap();
    std::fs::rename(path, &full).unwrap();
    drop(create_log(path, &old).unwrap());
    drop(old);
    std::fs::remove_file(full).unwrap();
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::process::Command;

    const GUESTS: &str = "*S-1-5-32-546";
    /// Whoever owns the file: the test, without its name.
    const OWNER: &str = "*S-1-3-4";
    /// `FILE_SHARE_READ | FILE_SHARE_WRITE`: not to delete or replace.
    const READ_AND_WRITE: u32 = 3;

    impl Drop for Folder {
        fn drop(&mut self) {
            Command::new("icacls").arg(&self.0).args(["/reset", "/T", "/C", "/Q"]).output().ok();
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn icacls(path: &Path, arguments: &[&str]) -> String {
        let output = Command::new("icacls").arg(path).args(arguments).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{arguments:?}: {text}");
        text
    }

    /// What a failure is told with, so that one run elsewhere is enough: the
    /// lists of `path` and its folder, its attributes, and the rights that
    /// go beyond any list.
    fn met(path: &Path) -> String {
        let attributes = std::fs::metadata(path).map(|metadata| metadata.file_attributes());
        let rights = Command::new("whoami").arg("/priv").output().unwrap().stdout;
        format!(
            "{}{}attributes: {attributes:?}\n{}",
            icacls(path, &[]),
            icacls(path.parent().unwrap(), &[]),
            String::from_utf8_lossy(&rights)
        )
    }

    /// Leaves the owner alone on the list of `path`, with `rights`, and
    /// returns the list.
    ///
    /// `/inheritance:r` takes away what is marked as inherited. Under a
    /// folder whose own list lacks the mark of one that hands down, a new
    /// file's entries lack theirs, and all would stay; a reset marks them.
    fn only_the_owner(path: &Path, rights: &str) -> String {
        icacls(path, &["/reset"]);
        icacls(path, &["/inheritance:r", "/grant:r", &format!("{OWNER}:{rights}")]);
        let list = icacls(path, &[]);
        assert_eq!(list.matches(":(").count(), 1, "others are on the list: {}", met(path));
        list
    }

    /// A folder whose files everybody in Guests may read, unless they are
    /// closed.
    fn open_folder(name: &str) -> Folder {
        let folder = Folder::new(name);
        icacls(&folder.0, &["/grant", &format!("{GUESTS}:(OI)(CI)R")]);
        folder
    }

    #[test]
    fn a_replaced_file_keeps_its_access_list() {
        let folder = open_folder("list");
        for (name, change) in [
            ("inherited", &[][..]),
            ("closed", &[][..]),
            ("one-more", &["/grant", "*S-1-5-32-545:W"][..]),
            ("refused", &["/deny", &format!("{GUESTS}:R")][..]),
            ("label", &["/setintegritylevel", "L"][..]),
        ] {
            let path = folder.file(name);
            if name == "closed" {
                only_the_owner(&path, "(F)");
            } else if !change.is_empty() {
                icacls(&path, change);
            }
            let old = icacls(&path, &[]);
            write_atomic(&path, b"new").unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"new", "{name}");
            assert_eq!(icacls(&path, &[]), old, "{name}");
            write_atomic_private(&path, b"secret").unwrap();
            assert_eq!(icacls(&path, &[]), old, "{name}, private");
            rotate(&path);
            assert_eq!(icacls(&path, &[]), old, "{name}, a log");
        }
        // What was inherited still is: the folder's next change arrives.
        let path = folder.0.join("inherited");
        icacls(&folder.0, &["/remove:g", GUESTS]);
        let closed = folder.file("after");
        let list = |path: &Path| icacls(path, &[]).replace(path.to_str().unwrap(), "");
        let words = |text: String| text.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_owned();
        let without = |path: &Path| words(list(path).replace(&name(path), ""));
        assert_eq!(without(&path), without(&closed));
    }

    #[test]
    fn a_replaced_file_keeps_its_attributes() {
        const HIDDEN: u32 = 2;
        let folder = Folder::new("attributes");
        let path = folder.file("hidden");
        assert!(Command::new("attrib").arg("+h").arg(&path).status().unwrap().success());
        for write in [write_atomic, write_atomic_private] {
            write(&path, b"new").unwrap();
            assert_ne!(std::fs::metadata(&path).unwrap().file_attributes() & HIDDEN, 0);
        }
    }

    /// The folder lets the test replace the file, whose own list only lets
    /// it read: the new one cannot be opened to flush it.
    #[test]
    fn a_file_the_writer_may_only_read_is_replaced_and_stays_so() {
        let folder = Folder::new("read-only");
        let path = folder.file("file");
        let old = only_the_owner(&path, "(R,WDAC)");
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(icacls(&path, &[]), old);
        let opened = File::options().write(true).open(&path);
        assert!(opened.is_err(), "opened to write: {}", met(&path));
    }

    /// Neither the folder nor the file lets the test delete it, and the
    /// temporary file has the same list. Whoever has the file open keeps it
    /// from being replaced, by an administrator with the right to restore
    /// files too, whom no list stops.
    #[test]
    fn a_failed_write_leaves_no_temporary_file_that_may_not_be_deleted() {
        let folder = Folder::new("no-delete");
        let path = folder.file("file");
        only_the_owner(&path, "(R,W,WDAC)");
        only_the_owner(&folder.0, "(RX,W,WDAC)");
        let held = File::options().read(true).share_mode(READ_AND_WRITE).open(&path).unwrap();
        let error = write_atomic(&path, b"new").map_err(|error| error.raw_os_error());
        assert!(error.is_err(), "replaced: {}", met(&path));
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let left = std::fs::read_dir(&folder.0).unwrap().count();
        assert_eq!(left, 1, "a temporary file is left after {error:?}: {}", met(&path));
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use rustix::fs::{Gid, XattrFlags, chown, getxattr, setxattr};
    use rustix::io::Errno;

    const OF_THE_FILE: &str = "system.posix_acl_access";
    const HANDED_DOWN: &str = "system.posix_acl_default";
    /// Somebody who has no part in the test.
    const SOMEBODY: u32 = 65533;
    const NOBODY: u32 = u32::MAX;

    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// A list as the system takes it: what each entry is about, its rights,
    /// and whose it is.
    fn list(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut bytes = vec![2, 0, 0, 0];
        for (about, rights, id) in entries {
            bytes.extend(about.to_le_bytes());
            bytes.extend(rights.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    /// `SOMEBODY` is allowed `rights`, everybody else nothing.
    fn for_somebody(rights: u16) -> Vec<u8> {
        list(&[
            (0x01, 6, NOBODY),
            (0x02, rights, SOMEBODY),
            (0x04, 0, NOBODY),
            (0x10, rights, NOBODY),
            (0x20, 0, NOBODY),
        ])
    }

    /// The file's mode and its list.
    fn access(path: &Path) -> (u32, Option<Vec<u8>>) {
        let mut bytes = vec![0; 4096];
        let list = match getxattr(path, OF_THE_FILE, bytes.as_mut_slice()) {
            Ok(length) => Some(bytes[..length].to_vec()),
            Err(Errno::NODATA) => None,
            Err(error) => panic!("the temporary folder's file system keeps no lists: {error}"),
        };
        (std::fs::metadata(path).unwrap().mode() & 0o7777, list)
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "it is about access lists, which Miri does not know")]
    fn a_replaced_file_keeps_its_access_list() {
        let folder = Folder::new("list");
        let path = folder.file("file");
        setxattr(&path, OF_THE_FILE, &for_somebody(4), XattrFlags::empty()).unwrap();
        let old = access(&path);
        assert_eq!(old, (0o640, Some(for_somebody(4))));
        write_atomic(&path, b"new").unwrap();
        assert_eq!((std::fs::read(&path).unwrap(), access(&path)), (b"new".to_vec(), old.clone()));
        rotate(&path);
        assert_eq!(access(&path), old, "a log");
        write_atomic_private(&path, b"secret").unwrap();
        assert_eq!(access(&path), (0o600, None), "owner-only whatever it allowed");
    }

    /// The folder lets `SOMEBODY` read what is made in it, but not this
    /// file, which was made before that or had it taken away.
    #[test]
    #[cfg_attr(miri, ignore = "it is about access lists, which Miri does not know")]
    fn a_folders_default_list_does_not_open_a_replaced_file() {
        let folder = Folder::new("default");
        let path = folder.file("file");
        set_mode(&path, 0o660);
        setxattr(&folder.0, HANDED_DOWN, &for_somebody(6), XattrFlags::empty()).unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(access(&path), (0o660, None));
        rotate(&path);
        assert_eq!(access(&path), (0o660, None), "a log");
        write_atomic_private(&path, b"secret").unwrap();
        assert_eq!(access(&path), (0o600, None));
    }

    /// With and without an entry of somebody's own.
    #[test]
    #[cfg_attr(miri, ignore = "it is about access lists, which Miri does not know")]
    fn a_new_file_gets_what_the_folder_hands_down() {
        let folder = Folder::new("new");
        let closed = list(&[(0x01, 7, NOBODY), (0x04, 0, NOBODY), (0x20, 0, NOBODY)]);
        for (at, handed_down) in [closed, for_somebody(7)].into_iter().enumerate() {
            setxattr(&folder.0, HANDED_DOWN, &handed_down, XattrFlags::empty()).unwrap();
            let usual = folder.file(&format!("usual-{at}"));
            let new = folder.0.join(format!("new-{at}"));
            write_atomic(&new, b"new").unwrap();
            assert_eq!(access(&new), access(&usual));
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri cannot tell a person's groups")]
    fn a_replaced_file_keeps_its_group() {
        let folder = Folder::new("group");
        let path = folder.file("file");
        let own = std::fs::metadata(&path).unwrap().gid();
        let groups = rustix::process::getgroups().unwrap();
        // Only one the test is in can be set without being root.
        let Some(group) = groups.into_iter().map(Gid::as_raw).find(|group| *group != own) else {
            let line =
                "\nskipped a_replaced_file_keeps_its_group: this user is in one group alone\n";
            std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
            return;
        };
        chown(&path, None, Some(Gid::from_raw(group))).unwrap();
        set_mode(&path, 0o2660);
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().gid(), group);
        assert_eq!(access(&path), (0o2660, None));
    }
}
