//! What an ELF executable says it needs (`DT_NEEDED`), so a package's
//! dependencies are read from the binary it installs. A list written by hand
//! beside it is right only until the application links something else: a
//! terminal application built from the project template links GTK too.
//!
//! Only what that takes is read: the program headers, the dynamic section,
//! and its string table, of a little-endian file (every architecture
//! `rustnative` packages for). Every offset comes from the file, so every
//! read is checked.

/// What the dynamic loader must find before the executable starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needs {
    /// The libraries, by their sonames (`libgtk-4.so.1`), in link order;
    /// none in a static executable.
    pub libraries: Vec<String>,
    /// Whether it is a 64-bit executable, whose libraries are 64-bit too.
    pub is_64: bool,
}

const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;

/// The file, and the width of its addresses.
struct Reader<'a> {
    file: &'a [u8],
    is_64: bool,
}

impl Reader<'_> {
    /// The `size`-byte number at `at`.
    fn number(&self, at: u64, size: u64) -> Option<u64> {
        let start = usize::try_from(at).ok()?;
        let end = usize::try_from(at.checked_add(size)?).ok()?;
        let bytes = self.file.get(start..end)?;
        Some(bytes.iter().rev().fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }

    /// The address-sized number at `at`.
    fn address(&self, at: u64) -> Option<u64> {
        self.number(at, self.width())
    }

    const fn width(&self) -> u64 {
        if self.is_64 { 8 } else { 4 }
    }

    /// The NUL-terminated text at `at`.
    fn text(&self, at: u64) -> Option<String> {
        let rest = self.file.get(usize::try_from(at).ok()?..)?;
        let end = rest.iter().position(|byte| *byte == 0)?;
        std::str::from_utf8(rest.get(..end)?).ok().map(str::to_owned)
    }
}

/// What `file` needs, or `None` when it is not a (whole, little-endian) ELF
/// file.
#[must_use]
pub fn needs(file: &[u8]) -> Option<Needs> {
    if file.get(..4)? != b"\x7fELF" || *file.get(5)? != 1 {
        return None;
    }
    let is_64 = match file.get(4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    let reader = Reader { file, is_64 };
    // `Elf64_Ehdr` or `Elf32_Ehdr`: `e_phoff`, `e_phentsize`, `e_phnum`.
    let (table, size_at) = if is_64 { (0x20, 0x36) } else { (0x1c, 0x2a) };
    let table = reader.address(table)?;
    let size = reader.number(size_at, 2)?;
    let count = reader.number(size_at + 2, 2)?;
    // `p_offset`, `p_vaddr`, and `p_filesz`, after `p_type`.
    let fields: [u64; 3] = if is_64 { [8, 16, 32] } else { [4, 8, 16] };
    let mut loaded = Vec::new();
    let mut dynamic = None;
    for index in 0..count {
        let header = table.checked_add(index * size)?;
        let kind = reader.number(header, 4)?;
        if kind == PT_LOAD || kind == PT_DYNAMIC {
            let [offset, address, length] =
                fields.map(|field| header.checked_add(field).and_then(|at| reader.address(at)));
            let segment = (offset?, address?, length?);
            if kind == PT_LOAD {
                loaded.push(segment);
            } else {
                dynamic = Some(segment);
            }
        }
    }
    let Some((start, _, length)) = dynamic else {
        return Some(Needs { libraries: Vec::new(), is_64 });
    };
    let (mut names, mut strings) = (Vec::new(), None);
    for index in 0..length / (2 * reader.width()) {
        let entry = start.checked_add(index * 2 * reader.width())?;
        let value = reader.address(entry.checked_add(reader.width())?)?;
        match reader.address(entry)? {
            0 => break,
            DT_NEEDED => names.push(value),
            DT_STRTAB => strings = Some(value),
            _ => {}
        }
    }
    if names.is_empty() {
        return Some(Needs { libraries: Vec::new(), is_64 });
    }
    // The table is named by its address in memory; the segment holding that
    // address says where it is in the file.
    let address = strings?;
    let strings = loaded.iter().find_map(|(offset, base, length)| {
        let within = address.checked_sub(*base)?;
        (within < *length).then(|| offset.checked_add(within)).flatten()
    })?;
    let libraries = names
        .into_iter()
        .map(|name| reader.text(strings.checked_add(name)?))
        .collect::<Option<Vec<_>>>()?;
    Some(Needs { libraries, is_64 })
}

/// A 64-bit ELF file that needs `libraries` and holds nothing else, for the
/// tests that package one.
#[cfg(test)]
pub(crate) fn sample(libraries: &[&str]) -> Vec<u8> {
    let mut strings = vec![0_u8];
    let mut entries: Vec<(u64, u64)> = Vec::new();
    for library in libraries {
        entries.push((DT_NEEDED, strings.len() as u64));
        strings.extend_from_slice(library.as_bytes());
        strings.push(0);
    }
    let dynamic_at = 64 + 2 * 56_u64;
    let dynamic_size = (entries.len() as u64 + 2) * 16;
    let strings_at = dynamic_at + dynamic_size;
    // Loaded one page up, so an address is not mistaken for an offset.
    let base = 0x1000_u64;
    entries.push((DT_STRTAB, base + strings_at));
    entries.push((0, 0));
    let mut file = vec![0_u8; 64];
    file[..6].copy_from_slice(b"\x7fELF\x02\x01");
    file[0x20..0x28].copy_from_slice(&64_u64.to_le_bytes());
    file[0x36..0x38].copy_from_slice(&56_u16.to_le_bytes());
    file[0x38..0x3a].copy_from_slice(&2_u16.to_le_bytes());
    let whole = strings_at + strings.len() as u64;
    for (kind, offset, size) in [(PT_LOAD, 0, whole), (PT_DYNAMIC, dynamic_at, dynamic_size)] {
        // `p_type` and `p_flags` share the first eight bytes.
        for field in [kind, offset, base + offset, base + offset, size, size, 0x1000] {
            file.extend_from_slice(&field.to_le_bytes());
        }
    }
    for (tag, value) in entries {
        file.extend_from_slice(&tag.to_le_bytes());
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&strings);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    // L10-F20
    #[test]
    fn the_libraries_are_read_from_the_dynamic_section() {
        let needed = ["libgtk-4.so.1", "libc.so.6"];
        let found = needs(&sample(&needed)).unwrap();
        assert_eq!(found.libraries, needed);
        assert!(found.is_64);
        assert_eq!(needs(&sample(&[])).unwrap().libraries, Vec::<String>::new());
        assert_eq!(needs(b"MZ\x90\0\x03\0\0\0"), None, "a Windows executable is not ELF");
    }

    #[test]
    fn a_damaged_file_is_refused_or_read_without_a_panic() {
        let whole = sample(&["libgtk-4.so.1", "libc.so.6"]);
        for end in 0..whole.len() {
            let cut = needs(&whole[..end]);
            assert!(cut.is_none(), "cut at {end}: {cut:?}");
        }
        for at in 0..whole.len() {
            for value in [0, 0x7f, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                // Any answer will do; reading out of bounds would panic.
                drop(needs(&damaged));
            }
        }
    }

    // L10.13: against `readelf`, on a real executable: this one.
    #[cfg(target_os = "linux")]
    #[test]
    fn readelf_names_the_same_libraries() {
        let Some(tool) = super::super::linux::tool_or_skip("readelf") else { return };
        let this = std::env::current_exe().unwrap();
        let output = std::process::Command::new(tool).arg("-dW").arg(&this).output().unwrap();
        let listed = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains("(NEEDED)"))
            .filter_map(|line| Some(line.split_once('[')?.1.split_once(']')?.0.to_owned()))
            .collect::<Vec<_>>();
        assert!(!listed.is_empty(), "this test links the C library");
        assert_eq!(needs(&std::fs::read(this).unwrap()).unwrap().libraries, listed);
    }
}
