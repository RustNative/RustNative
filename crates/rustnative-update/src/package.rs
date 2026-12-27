//! The files in an update's package, for a host that unpacks it itself
//! (`rustnative_windows::update`).

use crate::UpdateError;

/// Reads the entries of a stored (uncompressed) ZIP archive — the format
/// `rustnative package` writes — but the folders: each file's name, as the
/// archive has it, and its contents. The entries must run up to the central
/// directory (or the end of the archive): anything else there is refused,
/// rather than read as the end of the entries.
///
/// # Errors
///
/// [`UpdateError::BadPackage`] for any other archive.
pub fn stored_entries(archive: &[u8]) -> Result<Vec<(String, Vec<u8>)>, UpdateError> {
    let bad = |why: &str| UpdateError::BadPackage(why.to_owned());
    let u16_at =
        |at: usize| archive.get(at..at + 2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
    let u32_at = |at: usize| {
        archive
            .get(at..at + 4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let mut entries = Vec::new();
    let mut at = 0usize;
    while u32_at(at) == Some(0x0403_4b50) {
        let flags = u16_at(at + 6).ok_or_else(|| bad("header"))?;
        if flags & 0x8 != 0 {
            // L6-F7: its sizes follow the data, so the header's are zero.
            return Err(bad("an entry with a data descriptor"));
        }
        let method = u16_at(at + 8).ok_or_else(|| bad("header"))?;
        if method != 0 {
            return Err(bad("only stored entries are read"));
        }
        let size = usize::try_from(u32_at(at + 18).ok_or_else(|| bad("size"))?)
            .map_err(|_| bad("size"))?;
        let name_length = usize::from(u16_at(at + 26).ok_or_else(|| bad("name"))?);
        let extra_length = usize::from(u16_at(at + 28).ok_or_else(|| bad("extra"))?);
        let name_start = at + 30;
        let data_start = name_start + name_length + extra_length;
        let name = String::from_utf8(
            archive.get(name_start..name_start + name_length).ok_or_else(|| bad("name"))?.to_vec(),
        )
        .map_err(|_| bad("name"))?;
        let data =
            archive.get(data_start..data_start + size).ok_or_else(|| bad("truncated"))?.to_vec();
        if !name.ends_with('/') {
            entries.push((name, data));
        }
        at = data_start + size;
    }
    match u32_at(at) {
        // The central directory, or the end record of an empty archive.
        Some(0x0201_4b50 | 0x0605_4b50) => Ok(entries),
        None if at == archive.len() => Ok(entries),
        _ => Err(bad("the entries do not end at the central directory")),
    }
}
