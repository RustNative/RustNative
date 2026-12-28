//! The calls to Windows: all of this crate's `unsafe` code.

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::Path;

use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, LABEL_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, DELETE, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, FILE_DISPOSITION_INFO, FILE_GENERIC_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, FileDispositionInfo,
    GetVolumeInformationByHandleW, READ_CONTROL, SetFileInformationByHandle,
};

use crate::list::no_more_open;

/// `FILE_PERSISTENT_ACLS`: the file system keeps access lists.
const KEEPS_LISTS: u32 = 0x0000_0008;

/// A self-relative security descriptor, on the four-byte boundary one needs.
#[derive(Clone)]
struct Descriptor(Vec<u32>);

impl Descriptor {
    fn bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|word| word.to_ne_bytes()).collect()
    }

    /// Without its owner: the system then takes whoever creates the file.
    fn without_owner(mut self) -> Self {
        if let Some(offset) = self.0.get_mut(1) {
            *offset = 0;
        }
        self
    }

    /// Without its label too (`SE_SACL_PRESENT` and the list's offset).
    fn without_label(mut self) -> Self {
        if let [first, _, _, label, ..] = self.0.as_mut_slice() {
            *first &= !(0x0010 << 16);
            *label = 0;
        }
        self
    }
}

/// Who may do what with a file, and its attributes that say how it is kept.
/// The default is a file like any other: what its folder hands down.
#[derive(Clone, Default)]
pub struct Access {
    /// None where the file system keeps no lists.
    descriptor: Option<Descriptor>,
    attributes: u32,
}

impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Access").field("attributes", &self.attributes).finish_non_exhaustive()
    }
}

impl Access {
    /// What `file` has. It must be opened with `READ_CONTROL` and
    /// `FILE_READ_ATTRIBUTES`, which every way to read or write it includes.
    ///
    /// # Errors
    ///
    /// Its access list or its attributes cannot be read.
    pub fn of(file: &File) -> io::Result<Self> {
        let kept = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ENCRYPTED;
        let attributes = file.metadata()?.file_attributes() & kept;
        // A system that cannot say is asked for the list all the same.
        let descriptor =
            if keeps_lists(file).unwrap_or(true) { Some(descriptor(file)?) } else { None };
        Ok(Self { descriptor, attributes })
    }

    /// Creates the file at `path` with this access, opened to write, and to
    /// delete it again with [`remove`]. Until the file is closed, others can
    /// open it only if they let it be deleted meanwhile.
    ///
    /// # Errors
    ///
    /// The file exists, cannot be created, or would allow somebody more than
    /// this access does, or would not be encrypted where this one is
    /// ([`io::ErrorKind::PermissionDenied`]); it is then removed, and where
    /// that fails too the error says that an empty file was left.
    pub fn create_new(&self, path: &Path) -> io::Result<File> {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let file = self.create(path, GENERIC_WRITE | READ_CONTROL | DELETE, share)?;
        match self.check(&file) {
            Ok(()) => Ok(file),
            Err(error) => Err(not_made(error, remove(&file))),
        }
    }

    /// Creates the log at `path` with this access, opened to append. Others
    /// may read, rename and delete it, but not write to it.
    ///
    /// # Errors
    ///
    /// As [`Self::create_new`]. The file is then removed by its name, once it
    /// is closed: whoever puts another there in that moment loses it.
    pub fn create_log(&self, path: &Path) -> io::Result<File> {
        // Not `DELETE`: who then reads it would have to allow that.
        let append = FILE_GENERIC_WRITE & !FILE_WRITE_DATA;
        let file = self.create(path, append, FILE_SHARE_READ | FILE_SHARE_DELETE)?;
        match self.check(&file) {
            Ok(()) => Ok(file),
            Err(error) => {
                drop(file);
                Err(not_made(error, std::fs::remove_file(path)))
            }
        }
    }

    /// Creates the file with as much of this access as the system takes from
    /// this process: another person as its owner, or a label above the
    /// process's own, it refuses. What came of it, [`Self::check`] says.
    fn create(&self, path: &Path, rights: u32, share: u32) -> io::Result<File> {
        let Some(whole) = &self.descriptor else {
            return create(path, rights, share, self.attributes, None);
        };
        let without_owner = whole.clone().without_owner();
        let without_label = without_owner.clone().without_label();
        for descriptor in [whole, &without_owner, &without_label] {
            match create(path, rights, share, self.attributes, Some(descriptor)) {
                // Not for what the descriptor asks.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
                Err(_) => {}
                created => return created,
            }
        }
        create(path, rights, share, self.attributes, None)
    }

    /// Whether the new `file` allows nobody more than this access does.
    fn check(&self, file: &File) -> io::Result<()> {
        let refused = |why: &str| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        if self.attributes & FILE_ATTRIBUTE_ENCRYPTED != 0
            && file.metadata()?.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED == 0
        {
            return refused("the file is encrypted, and a new one in its place would not be");
        }
        match &self.descriptor {
            Some(old) if !no_more_open(&old.bytes(), &descriptor(file)?.bytes()) => refused(
                "a new file in the place of this one would allow more people to read or write it",
            ),
            _ => Ok(()),
        }
    }
}

/// Why a file was not made, with what became of it.
fn not_made(why: io::Error, removed: io::Result<()>) -> io::Error {
    match removed {
        Ok(()) => why,
        Err(error) => {
            io::Error::new(why.kind(), format!("{why}; the empty file was left there: {error}"))
        }
    }
}

/// Removes a file that [`Access::create_new`] made, whatever its access list
/// says, a read-only one too, and wherever it was renamed to. It is gone once
/// `file` is closed and nobody else has it open.
///
/// # Errors
///
/// The system's.
pub fn remove(file: &File) -> io::Result<()> {
    let mut permissions = file.metadata()?.permissions();
    if permissions.readonly() {
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "on Windows it is one attribute, and a file that has it cannot be removed"
        )]
        permissions.set_readonly(false);
        file.set_permissions(permissions)?;
    }
    #[allow(clippy::useless_conversion, reason = "a number in windows-sys 0.59, a `bool` in 0.61")]
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
    let size = u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).map_err(io::Error::other)?;
    // SAFETY: the handle is open while `file` lives; the pointer and the size
    // are those of `disposition`, which is of the kind the class names, and
    // which the call only reads.
    let done = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size,
        )
    };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// `path` for a call, ended by a zero; a long one in the form that has no
/// limit (`\\?\`), as `std` passes it; one that begins with `\\.\` stays.
fn name_of(path: &Path) -> io::Result<Vec<u16>> {
    // `MAX_PATH` less the twelve that the name of a new folder may need.
    const LIMIT: usize = 248;
    let wide = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
    let mut name: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a path with a zero in it"));
    }
    let raw = [r"\\?\", r"\\.\"].iter().any(|raw| name.starts_with(&wide(raw)));
    if name.len() >= LIMIT && !raw {
        let share = wide(r"\\");
        name = match name.strip_prefix(share.as_slice()) {
            Some(rest) => [wide(r"\\?\UNC\"), rest.to_vec()].concat(),
            None => [wide(r"\\?\"), name].concat(),
        };
    }
    name.push(0);
    Ok(name)
}

fn create(
    path: &Path,
    rights: u32,
    share: u32,
    attributes: u32,
    descriptor: Option<&Descriptor>,
) -> io::Result<File> {
    let name = name_of(path)?;
    let security = descriptor
        .map(|Descriptor(words)| {
            let length = u32::try_from(size_of::<SECURITY_ATTRIBUTES>());
            length.map_err(io::Error::other).map(|length| SECURITY_ATTRIBUTES {
                nLength: length,
                lpSecurityDescriptor: words.as_ptr().cast_mut().cast(),
                bInheritHandle: 0,
            })
        })
        .transpose()?;
    let attributes = if attributes == 0 { FILE_ATTRIBUTE_NORMAL } else { attributes };
    // SAFETY: `name` ends with a zero. `security` is null or points to a
    // structure of the size it says, whose descriptor is one the system wrote
    // (`descriptor`), whole, aligned, and changed only where a part of it is
    // taken out; the call reads all of them and keeps none.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            rights,
            share,
            security.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            CREATE_NEW,
            attributes,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call has just opened it, and nothing else has it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Whether the file system of `file` keeps access lists.
fn keeps_lists(file: &File) -> io::Result<bool> {
    let mut flags = 0;
    // SAFETY: the handle is open while `file` lives; `flags` is written to
    // during the call alone, and what is null the call leaves out.
    let done = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(flags & KEEPS_LISTS != 0) }
}

/// The owner, the access list and the label of `file`.
fn descriptor(file: &File) -> io::Result<Descriptor> {
    let parts = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut words = vec![0_u32; 64];
    // Once more if it did not fit, and again if it has grown since.
    for _ in 0..4 {
        let size = u32::try_from(words.len() * 4).map_err(io::Error::other)?;
        let mut needed = 0;
        // SAFETY: the handle is open while `file` lives; the call writes at
        // most `size` bytes, which is what `words` holds, and `needed`.
        let done = unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                parts,
                words.as_mut_ptr().cast(),
                size,
                &raw mut needed,
            )
        };
        if done != 0 {
            return Ok(Descriptor(words));
        }
        let error = io::Error::last_os_error();
        if needed <= size {
            return Err(error);
        }
        words = vec![0; usize::try_from(needed).map_err(io::Error::other)?.div_ceil(4)];
    }
    Err(io::Error::other("the file's access list keeps growing"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]
mod tests {
    use super::*;
    use crate::list::tests::{ALLOW, descriptor as bytes, entry, sid};

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("rn-access-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// An access that only the operating system itself has, and a label.
    fn system_only(label: u32) -> Access {
        let list = [entry(ALLOW, 0, 0x001f_01ff, &sid(5, &[18]))];
        let label = entry(0x11, 0, 1, &sid(16, &[label]));
        let bytes = bytes(Some(&list), Some(label));
        let words = bytes.chunks_exact(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap()));
        Access { descriptor: Some(Descriptor(words.collect())), attributes: 0 }
    }

    /// The system refuses this process a label above its own; the file it
    /// makes without one could be written to by more programs.
    #[test]
    fn a_file_that_would_allow_more_is_not_made() {
        let folder = scratch("more");
        let path = folder.join("file");
        let access = system_only(0x4000);
        for made in [access.create_new(&path), access.create_log(&path)] {
            assert_eq!(made.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert!(!path.exists(), "it is removed again");
        }
        // What cannot be read at all, the system does not take either.
        let damaged = Access { descriptor: Some(Descriptor(vec![0; 5])), attributes: 0 };
        assert!(damaged.create_new(&path).is_err());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Nobody but the system may delete it; who made it still can.
    #[test]
    fn a_file_can_be_removed_whatever_its_list_says() {
        let folder = scratch("remove");
        let path = folder.join("file");
        let file = system_only(0x2000).create_new(&path).unwrap();
        assert!(File::open(&path).is_err(), "its list is in force");
        let mut permissions = file.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions).unwrap();
        remove(&file).unwrap();
        drop(file);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_long_path_is_no_different() {
        let folder = scratch("long");
        let deep = folder.join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let path = deep.join("file");
        assert!(path.as_os_str().len() > 260);
        drop(Access::default().create_new(&path).unwrap());
        let again = Access::default().create_new(&path);
        assert_eq!(again.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_dir_all(folder).unwrap();
        let text = |path: &str| String::from_utf16(&name_of(Path::new(path)).unwrap()).unwrap();
        let long = "x".repeat(250);
        assert_eq!(
            text(&format!(r"\\server\share\{long}")),
            format!("\\\\?\\UNC\\server\\share\\{long}\0")
        );
        assert_eq!(text(r"\\server\share\x"), "\\\\server\\share\\x\0");
        assert_eq!(text(&format!(r"\\.\C:\{long}")), format!("\\\\.\\C:\\{long}\0"));
    }

    #[test]
    fn a_file_that_was_left_there_is_told_of_beside_the_reason() {
        let why = || io::Error::new(io::ErrorKind::PermissionDenied, "too open");
        assert_eq!(not_made(why(), Ok(())).to_string(), "too open");
        let left = not_made(why(), Err(io::Error::other("held")));
        assert_eq!(left.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(left.to_string(), "too open; the empty file was left there: held");
    }

    /// Whoever reads the log need not let it be deleted; nobody else writes.
    #[test]
    fn a_log_is_read_by_others_and_written_by_one() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let folder = scratch("log");
        let path = folder.join("log");
        let log = Access::default().create_log(&path).unwrap();
        let reader =
            File::options().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path);
        assert!(reader.is_ok());
        assert!(File::options().append(true).open(&path).is_err());
        drop((log, reader));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
