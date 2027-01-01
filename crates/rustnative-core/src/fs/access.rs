//! Who may read and write a file that is written anew: what the old one
//! says, given to the new one before anybody can open it.

use std::fs::File;
use std::io;
use std::path::Path;

/// What a new file is to allow.
pub(super) struct Access(system::Access);

impl Access {
    /// What the file at `path` in `directory` allows; for one that is not
    /// there, what `std::fs::write` would give it. Owner-only when
    /// `private`.
    ///
    /// It fails where the old file's access cannot be read.
    pub(super) fn for_replacing(path: &Path, directory: &Path, private: bool) -> io::Result<Self> {
        system::Access::for_replacing(path, directory, private)
            .map(Self)
            .map_err(|error| unread(&error))
    }

    /// What `file` allows.
    pub(super) fn of(file: &File) -> io::Result<Self> {
        system::Access::of(file).map(Self).map_err(|error| unread(&error))
    }

    /// Creates the file at `path`, which nobody may open who may not open
    /// the final one.
    pub(super) fn create(&self, path: &Path) -> io::Result<File> {
        self.0.create(path)
    }

    /// [`Self::create`], opened to append.
    pub(super) fn create_log(&self, path: &Path) -> io::Result<File> {
        self.0.create_log(path)
    }

    /// Gives the `file` that [`Self::create`] made its final access.
    pub(super) fn give(&self, file: &File) -> io::Result<()> {
        self.0.give(file)
    }
}

fn unread(error: &io::Error) -> io::Error {
    let why = format!("who may read and write the old file cannot be told, so it stays: {error}");
    io::Error::new(error.kind(), why)
}

/// Unix: the mode, the group, the owner, and on Linux the access list.
#[cfg(unix)]
mod system {
    use std::fs::{File, Metadata, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Path;

    use rustix::fs::{Gid, Uid, fchown};

    use super::list::List;

    pub(super) struct Access {
        /// None for a new file that no list is handed down to: the system
        /// gives it what the umask leaves, as it does for `std::fs::write`.
        mode: Option<u32>,
        list: Option<List>,
        /// The old file's owner and group; none for a new or a private file.
        owner: Option<(u32, u32)>,
    }

    impl Access {
        pub(super) fn for_replacing(
            path: &Path,
            directory: &Path,
            private: bool,
        ) -> io::Result<Self> {
            if private {
                return Ok(Self { mode: Some(0o600), list: None, owner: None });
            }
            match Self::look(|| std::fs::metadata(path), || List::of(path)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // A folder's default list takes the umask's place.
                    let list = List::handed_down_by(directory)?;
                    Ok(Self { mode: list.as_ref().map(List::mode), list, owner: None })
                }
                old => old,
            }
        }

        pub(super) fn of(file: &File) -> io::Result<Self> {
            Self::look(|| file.metadata(), || List::of_open(file))
        }

        /// What the old file allows, by looking at its mode twice and at its
        /// list in between. With a list, the group's bits of the mode are
        /// the most that anybody it names may do: a list that comes or goes
        /// between two looks would give them to the group. So only what both
        /// modes allow counts.
        fn look(
            mode: impl Fn() -> io::Result<Metadata>,
            list: impl FnOnce() -> io::Result<Option<List>>,
        ) -> io::Result<Self> {
            let before = mode()?.mode();
            let list = list()?;
            let old = mode()?;
            let mode = before & old.mode() & 0o7777;
            Ok(Self { mode: Some(mode), list, owner: Some((old.uid(), old.gid())) })
        }

        pub(super) fn create(&self, path: &Path) -> io::Result<File> {
            let mode = if self.mode.is_some() { 0o600 } else { 0o666 };
            OpenOptions::new().write(true).create_new(true).mode(mode).open(path)
        }

        pub(super) fn create_log(&self, path: &Path) -> io::Result<File> {
            let file = OpenOptions::new().append(true).create_new(true).mode(0o600).open(path)?;
            if let Err(error) = self.give(&file) {
                std::fs::remove_file(path)?;
                return Err(error);
            }
            Ok(file)
        }

        /// The group, then who has which rights, and the owner last: who
        /// gives a file away may not be allowed to change it any more.
        pub(super) fn give(&self, file: &File) -> io::Result<()> {
            // Only for the owner and the group they were set for.
            const SET_ID: u32 = 0o6000;
            // The system gave it its mode as it made it.
            let Some(own) = self.mode else { return List::take_from(file) };
            let mut mode = own & !SET_ID;
            let mut list = self.list.clone();
            let new = file.metadata()?;
            let same_group = self.owner.is_none_or(|(_, group)| {
                group == new.gid() || fchown(file, None, Some(Gid::from_raw(group))).is_ok()
            });
            if !same_group {
                match &mut list {
                    Some(list) => {
                        list.for_another_group();
                        mode &= list.mode();
                    }
                    None => mode = for_another_group(mode),
                }
            }
            match &list {
                Some(list) => list.give(file)?,
                None => List::take_from(file)?,
            }
            file.set_permissions(Permissions::from_mode(mode))?;
            let same_owner = self.owner.is_none_or(|(owner, _)| {
                owner == new.uid() || fchown(file, Some(Uid::from_raw(owner)), None).is_ok()
            });
            if same_owner && same_group && own & SET_ID != 0 {
                // Who may give a file away may still not change another
                // person's. Without these bits it allows nobody more.
                file.set_permissions(Permissions::from_mode(own)).ok();
            }
            Ok(())
        }
    }

    /// The `mode` for a file whose group could not be kept. The new group is
    /// allowed what everybody else is, and everybody else, who the old
    /// group's members now are, no more than that group was.
    pub(super) fn for_another_group(mode: u32) -> u32 {
        let both = (mode >> 3) & mode & 0o7;
        (mode & !0o77) | (both << 3) | both
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
    mod tests {
        use super::*;

        #[test]
        fn a_group_that_cannot_be_kept_leaves_what_everybody_else_has() {
            for (old, new) in [
                (0o640, 0o600),
                (0o660, 0o600),
                (0o664, 0o644),
                (0o775, 0o755),
                // The group was refused what everybody else could read.
                (0o604, 0o600),
            ] {
                assert_eq!(for_another_group(old), new, "{old:o}");
            }
        }

        /// A list is taken from the file, or given to it, between the looks.
        #[test]
        fn a_file_that_changes_while_it_is_looked_at_allows_what_it_always_did() {
            let name = format!("rustnative-access-looks-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, "old").unwrap();
            for (before, after) in [(0o660, 0o604), (0o604, 0o660)] {
                let set = |mode| std::fs::set_permissions(&path, Permissions::from_mode(mode));
                set(before).unwrap();
                let look = || std::fs::metadata(&path);
                let access = Access::look(look, || set(after).map(|()| None)).unwrap();
                assert_eq!(access.mode, Some(0o600), "{before:o}, then {after:o}");
            }
            std::fs::remove_file(path).unwrap();
        }

        /// A file of root's, saved by somebody else. (Root itself may keep
        /// all of it.)
        #[test]
        fn another_persons_file_becomes_the_savers_and_no_more_open() {
            let name = format!("rustnative-access-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::remove_file(&path).ok();
            let access = Access { mode: Some(0o6664), list: None, owner: Some((0, 0)) };
            let file = access.create(&path).unwrap();
            assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600, "until it is written");
            access.give(&file).unwrap();
            let new = file.metadata().unwrap();
            std::fs::remove_file(path).unwrap();
            let want = match crate::fs::effective_user_id() {
                0 => (0o6664, 0, 0),
                user => (0o644, user, new.gid()),
            };
            assert_eq!((new.mode() & 0o7777, new.uid(), new.gid()), want);
        }
    }
}

/// A file's POSIX access list, as Linux hands it out: an extended attribute
/// of a version and then entries of eight bytes (`linux/posix_acl_xattr.h`).
#[cfg(any(target_os = "linux", target_os = "android"))]
mod list {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    use rustix::fs::{XattrFlags, fgetxattr, fremovexattr, fsetxattr, getxattr};
    use rustix::io::Errno;

    const OF_THE_FILE: &str = "system.posix_acl_access";
    const HANDED_DOWN: &str = "system.posix_acl_default";
    const VERSION: [u8; 4] = [2, 0, 0, 0];
    /// The most an extended attribute holds (`XATTR_SIZE_MAX`).
    const MOST: usize = 65536;

    // What an entry is about.
    const OWNER: u16 = 0x01;
    const OWNING_GROUP: u16 = 0x04;
    const GROUP: u16 = 0x08;
    /// The most that any group, and any user but the owner, is allowed.
    const MASK: u16 = 0x10;
    const OTHERS: u16 = 0x20;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct List(Vec<Entry>);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Entry {
        about: u16,
        rights: u16,
        id: u32,
    }

    impl List {
        pub(super) fn of(path: &Path) -> io::Result<Option<Self>> {
            Self::read(|bytes| getxattr(path, OF_THE_FILE, bytes))
        }

        pub(super) fn of_open(file: &File) -> io::Result<Option<Self>> {
            Self::read(|bytes| fgetxattr(file, OF_THE_FILE, bytes))
        }

        /// The list a new file in `directory` gets, as from
        /// `std::fs::write`, which asks for a file nobody can run.
        pub(super) fn handed_down_by(directory: &Path) -> io::Result<Option<Self>> {
            let list = match Self::read(|bytes| getxattr(directory, HANDED_DOWN, bytes)) {
                // Making the file says so, and better.
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                list => list?,
            };
            Ok(list.map(|mut list| {
                let group = if list.rights(MASK).is_some() { MASK } else { OWNING_GROUP };
                for entry in &mut list.0 {
                    if [OWNER, group, OTHERS].contains(&entry.about) {
                        entry.rights &= 0o6;
                    }
                }
                list
            }))
        }

        /// None: there is no list, or the file system keeps none.
        fn read(
            get: impl FnOnce(&mut [u8]) -> rustix::io::Result<usize>,
        ) -> io::Result<Option<Self>> {
            // Miri does not know the call, and so no file has a list there.
            if cfg!(miri) {
                return Ok(None);
            }
            let mut bytes = vec![0; MOST];
            match get(&mut bytes) {
                Ok(length) => Self::parse(bytes.get(..length).unwrap_or_default())
                    .map(Some)
                    .ok_or_else(|| io::Error::other("an access list of an unknown form")),
                Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        fn parse(bytes: &[u8]) -> Option<Self> {
            let entries = bytes.strip_prefix(&VERSION)?.chunks(8).map(|entry| {
                Some(Entry {
                    about: u16::from_le_bytes(entry.get(..2)?.try_into().ok()?),
                    rights: u16::from_le_bytes(entry.get(2..4)?.try_into().ok()?),
                    id: u32::from_le_bytes(entry.get(4..)?.try_into().ok()?),
                })
            });
            entries.collect::<Option<_>>().map(Self)
        }

        pub(super) fn give(&self, file: &File) -> io::Result<()> {
            let mut bytes = VERSION.to_vec();
            for Entry { about, rights, id } in &self.0 {
                bytes.extend(about.to_le_bytes());
                bytes.extend(rights.to_le_bytes());
                bytes.extend(id.to_le_bytes());
            }
            Ok(fsetxattr(file, OF_THE_FILE, &bytes, XattrFlags::empty())?)
        }

        /// Takes the list from `file` that its folder handed down. Its
        /// entries would come into force with the file's mode.
        pub(super) fn take_from(file: &File) -> io::Result<()> {
            // Nor does Miri know this one.
            if cfg!(miri) {
                return Ok(());
            }
            match fremovexattr(file, OF_THE_FILE) {
                Ok(()) | Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(()),
                Err(error) => Err(error.into()),
            }
        }

        fn rights(&self, about: u16) -> Option<u16> {
            self.0.iter().find(|entry| entry.about == about).map(|entry| entry.rights)
        }

        /// The mode a file with this list has.
        pub(super) fn mode(&self) -> u32 {
            let of = |about| u32::from(self.rights(about).unwrap_or(0)) & 0o7;
            let group = if self.rights(MASK).is_some() { of(MASK) } else { of(OWNING_GROUP) };
            (of(OWNER) << 6) | (group << 3) | of(OTHERS)
        }

        /// The list for a file whose group could not be kept: as
        /// `super::system::for_another_group`. A member of the new group
        /// who is in a group the list names gets no more than that one has.
        pub(super) fn for_another_group(&mut self) {
            let named = self.0.iter().filter(|entry| entry.about == GROUP);
            let named = named.fold(0o7, |rights, entry| rights & entry.rights);
            let old = self.rights(OWNING_GROUP).unwrap_or(0) & self.rights(MASK).unwrap_or(0o7);
            let others = self.rights(OTHERS).unwrap_or(0) & old;
            for entry in &mut self.0 {
                match entry.about {
                    OWNING_GROUP => entry.rights = others & named,
                    OTHERS => entry.rights = others,
                    _ => {}
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_list_for_another_group_allows_nobody_more() {
            const USER: u16 = 0x02;
            let list = |rights: [u16; 6]| {
                let about = [OWNER, USER, OWNING_GROUP, GROUP, MASK, OTHERS];
                let entry = |(about, rights)| Entry { about, rights, id: 7 };
                List(about.into_iter().zip(rights).map(entry).collect())
            };
            for (old, new, why) in [
                ([6, 4, 6, 4, 6, 4], [6, 4, 4, 4, 6, 4], "what everybody else has"),
                ([6, 4, 6, 0, 6, 4], [6, 4, 0, 0, 6, 4], "a named group was refused"),
                ([6, 4, 6, 6, 2, 4], [6, 4, 0, 6, 2, 0], "the mask kept the old group out"),
            ] {
                let mut made = list(old);
                made.for_another_group();
                assert_eq!(made, list(new), "{why}");
            }
        }
    }
}

/// Other systems keep their lists in ways `rustix` has no safe call for.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
mod list {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    #[derive(Clone)]
    pub(super) enum List {}

    #[allow(clippy::unnecessary_wraps, reason = "one signature for every system")]
    impl List {
        pub(super) fn of(_: &Path) -> io::Result<Option<Self>> {
            Ok(None)
        }
        pub(super) fn of_open(_: &File) -> io::Result<Option<Self>> {
            Ok(None)
        }
        pub(super) fn handed_down_by(_: &Path) -> io::Result<Option<Self>> {
            Ok(None)
        }
        pub(super) fn give(&self, _: &File) -> io::Result<()> {
            match *self {}
        }
        pub(super) fn take_from(_: &File) -> io::Result<()> {
            Ok(())
        }
        pub(super) fn mode(&self) -> u32 {
            match *self {}
        }
        pub(super) fn for_another_group(&mut self) {
            match *self {}
        }
    }
}

/// Windows: the owner, the access list, the label and the attributes, by
/// `rustnative-file-access`.
#[cfg(windows)]
mod system {
    use std::fs::{File, OpenOptions, Permissions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::Path;

    use super::super::retry_sharing;

    #[derive(Default)]
    pub(super) struct Access {
        as_old: rustnative_file_access::Access,
        /// The old file's read-only attribute; a private file does without.
        permissions: Option<Permissions>,
    }

    impl Access {
        pub(super) fn for_replacing(path: &Path, _: &Path, private: bool) -> io::Result<Self> {
            // To look at it alone, so whoever has it open is not in the way.
            const FILE_READ_ATTRIBUTES: u32 = 0x0080;
            const READ_CONTROL: u32 = 0x0002_0000;
            let mut look = OpenOptions::new();
            look.access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL);
            match retry_sharing(|| look.open(path)) {
                Ok(old) => {
                    let mut access = Self::of(&old)?;
                    if private {
                        access.permissions = None;
                    }
                    Ok(access)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
                Err(error) => Err(error),
            }
        }

        pub(super) fn of(file: &File) -> io::Result<Self> {
            Ok(Self {
                as_old: rustnative_file_access::Access::of(file)?,
                permissions: Some(file.metadata()?.permissions()),
            })
        }

        pub(super) fn create(&self, path: &Path) -> io::Result<File> {
            self.as_old.create_new(path)
        }

        pub(super) fn create_log(&self, path: &Path) -> io::Result<File> {
            self.as_old.create_log(path)
        }

        pub(super) fn give(&self, file: &File) -> io::Result<()> {
            // A file made with a list has it from its first moment.
            match &self.permissions {
                Some(permissions) => file.set_permissions(permissions.clone()),
                None => Ok(()),
            }
        }
    }
}

/// Elsewhere (a browser, WASI) there is no access to keep.
#[cfg(not(any(unix, windows)))]
mod system {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::path::Path;

    pub(super) struct Access;

    #[allow(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "one signature for every system"
    )]
    impl Access {
        pub(super) fn for_replacing(_: &Path, _: &Path, _: bool) -> io::Result<Self> {
            Ok(Self)
        }
        pub(super) fn of(_: &File) -> io::Result<Self> {
            Ok(Self)
        }
        pub(super) fn create(&self, path: &Path) -> io::Result<File> {
            OpenOptions::new().write(true).create_new(true).open(path)
        }
        pub(super) fn create_log(&self, path: &Path) -> io::Result<File> {
            OpenOptions::new().append(true).create_new(true).open(path)
        }
        pub(super) fn give(&self, _: &File) -> io::Result<()> {
            Ok(())
        }
    }
}
