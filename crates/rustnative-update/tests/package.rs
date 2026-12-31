//! The reader of an update's package (`rustnative_update::package`) against
//! archives that are whole, cut short, and wrong (L11-F1).

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use proptest::prelude::*;
use rustnative_update::UpdateError;
use rustnative_update::package::stored_entries;

/// Counts the bytes each thread asks for.
struct Counting;

thread_local! {
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator unchanged, only counting.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ASKED.with(|asked| asked.set(asked.get().saturating_add(layout.size())));
        // SAFETY: the caller's contract, passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed through.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

type Entries = Vec<(String, Vec<u8>)>;

/// What the reader makes of `archive`, having asked for no more memory than
/// its length justifies: the names and the data once, and a list that
/// doubles as it grows (48 bytes an entry, of 30 at the least in the
/// archive).
fn read(archive: &[u8]) -> Result<Entries, UpdateError> {
    let before = ASKED.with(Cell::get);
    let entries = stored_entries(archive);
    let asked = ASKED.with(Cell::get) - before;
    assert!(asked <= 8 * archive.len() + 1024, "{asked} bytes for {}", archive.len());
    entries
}

/// A stored entry as the ZIP format has it: the header, the name, an extra
/// field, and the data.
fn entry(name: &str, extra: &[u8], data: &[u8]) -> Vec<u8> {
    let size = u32::try_from(data.len()).unwrap().to_le_bytes();
    let mut out = 0x0403_4b50_u32.to_le_bytes().to_vec();
    // The version, the flags, the method, the time, the date and the CRC.
    out.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend(size);
    out.extend(size);
    out.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
    out.extend(u16::try_from(extra.len()).unwrap().to_le_bytes());
    out.extend(name.as_bytes());
    out.extend(extra);
    out.extend(data);
    out
}

/// The end record of an archive.
const END: [u8; 22] = [0x50, 0x4b, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[test]
fn an_archive_the_reader_cannot_follow_is_refused() {
    // L6-F7: an entry with a data descriptor has zero sizes in its
    // header, so it read as empty and the rest of the archive was
    // silently dropped.
    let mut descriptor = Vec::new();
    descriptor.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    descriptor.extend_from_slice(&[20, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
    descriptor.extend_from_slice(&[0; 12]);
    descriptor.extend_from_slice(&5u16.to_le_bytes());
    descriptor.extend_from_slice(&0u16.to_le_bytes());
    descriptor.extend_from_slice(b"a.txt");
    descriptor.extend_from_slice(b"hello");
    assert!(matches!(stored_entries(&descriptor), Err(UpdateError::BadPackage(_))));
    // Compressed (8 is deflate): its bytes are not the file's.
    let mut packed = entry("a.txt", &[], b"hello");
    packed[8] = 8;
    assert!(matches!(stored_entries(&packed), Err(UpdateError::BadPackage(_))));
    let mut trailing = entry("a.txt", &[], b"hello");
    trailing.extend_from_slice(b"junk");
    assert!(matches!(stored_entries(&trailing), Err(UpdateError::BadPackage(_))));
    assert_eq!(
        stored_entries(&[entry("a.txt", &[], b"hello"), END.to_vec()].concat()),
        Ok(vec![("a.txt".to_owned(), b"hello".to_vec())])
    );
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    /// A file, or a folder when its name ends in `/`, with an extra field.
    type Item = (String, Vec<u8>, Vec<u8>);

    fn items() -> impl Strategy<Value = Vec<Item>> {
        let bytes = |most| prop::collection::vec(any::<u8>(), 0..most);
        let item = ("[a-z/\\\\.:é]{0,12}", bytes(8), bytes(64));
        prop::collection::vec(item, 0..6)
    }

    /// Each item as the archive has it.
    fn written(items: &[Item]) -> Vec<Vec<u8>> {
        items.iter().map(|(name, extra, data)| entry(name, extra, data)).collect()
    }

    /// The files of `items`, which is what the reader answers.
    fn files(items: &[Item]) -> Entries {
        let files = items.iter().filter(|(name, ..)| !name.ends_with('/'));
        files.map(|(name, _, data)| (name.clone(), data.clone())).collect()
    }

    /// Where `part` is in `bytes`, at the earliest.
    fn found(bytes: &[u8], part: &[u8]) -> Option<usize> {
        if part.is_empty() {
            return Some(0);
        }
        bytes.windows(part.len()).position(|window| window == part)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn property_every_file_comes_back(items in items()) {
            let archive = [written(&items).concat(), END.to_vec()].concat();
            prop_assert_eq!(read(&archive), Ok(files(&items)));
        }

        // Cut between two entries, it is a shorter archive: what a package
        // holds is its digest's to say. Cut anywhere else, it is refused.
        #[test]
        fn property_a_cut_archive_is_refused(items in items(), at in any::<prop::sample::Index>()) {
            let written = written(&items);
            let archive = written.concat();
            let at = at.index(archive.len() + 1);
            let mut ends = vec![0];
            ends.extend(written.iter().scan(0, |end, entry| {
                *end += entry.len();
                Some(*end)
            }));
            let whole = ends.iter().position(|end| *end == at);
            match (whole, read(&archive[..at])) {
                (Some(whole), answer) => prop_assert_eq!(answer, Ok(files(&items[..whole]))),
                (None, answer) => {
                    prop_assert!(matches!(answer, Err(UpdateError::BadPackage(_))), "{:?}", answer);
                }
            }
        }

        // Lengths, methods and signatures that are wrong, so that an entry
        // may run into the next one or past the end: refused, or read as
        // entries that lie one behind the other in the archive.
        #[test]
        fn property_a_wrong_archive_is_read_in_order_or_refused(
            items in items(),
            edits in prop::collection::vec(
                (any::<prop::sample::Index>(), 0_usize..34, any::<u8>()),
                1..6,
            ),
        ) {
            let written = written(&items);
            let mut archive = [written.concat(), END.to_vec()].concat();
            for (which, place, byte) in edits {
                // A byte of the header of an entry, or of the end record.
                let which = which.index(written.len() + 1);
                let start: usize = written[..which].iter().map(Vec::len).sum();
                if let Some(at) = archive.get_mut(start + place) {
                    *at = byte;
                }
            }
            match read(&archive) {
                Err(error) => prop_assert!(matches!(error, UpdateError::BadPackage(_))),
                Ok(entries) => {
                    let mut rest = &archive[..];
                    for (name, data) in &entries {
                        for part in [name.as_bytes(), data] {
                            let at = found(rest, part);
                            prop_assert!(at.is_some(), "{:?} twice, or not there", part);
                            rest = &rest[at.unwrap_or(0) + part.len()..];
                        }
                    }
                }
            }
        }

        #[test]
        fn property_any_bytes_are_answered(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
            drop(read(&bytes));
            drop(read(&[&b"PK\x03\x04"[..], &bytes].concat()));
        }
    }
}
