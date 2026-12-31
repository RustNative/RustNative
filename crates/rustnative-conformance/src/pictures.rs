//! Pictures whose decoder has to keep all of them before it has the first row
//! (L8-F2), as every backend that decodes with its system's decoder must take
//! them: a small file that declares a huge one is refused by its header. And
//! photos taken with the camera on its side, which every backend shows upright.
//!
//! The files are made here, so none is kept in this repository.

use rustnative_core::{AppError, ImageData};

/// A gray progressive JPEG of one color, `width`×`height`: whole, though it
/// has one bit for each block of 64 pixels.
#[must_use]
pub fn progressive_jpeg(width: u16, height: u16) -> Vec<u8> {
    let blocks = usize::from(width).div_ceil(8) * usize::from(height).div_ceil(8);
    let mut jpeg = b"\xff\xd8\xff\xdb\x00\x43\x00".to_vec();
    jpeg.extend_from_slice(&[16; 64]);
    jpeg.extend_from_slice(b"\xff\xc2\x00\x0b\x08");
    jpeg.extend_from_slice(&height.to_be_bytes());
    jpeg.extend_from_slice(&width.to_be_bytes());
    jpeg.extend_from_slice(b"\x01\x01\x11\x00");
    // One code, a zero bit: this block is as light as the one before.
    jpeg.extend_from_slice(b"\xff\xc4\x00\x14\x00\x01");
    jpeg.extend_from_slice(&[0; 16]);
    jpeg.extend_from_slice(b"\xff\xda\x00\x08\x01\x01\x00\x00\x00\x00");
    jpeg.resize(jpeg.len() + blocks.div_ceil(8), 0);
    jpeg.extend_from_slice(b"\xff\xd9");
    jpeg
}

/// An interlaced PNG that declares `width`×`height` and has no row of it.
#[must_use]
pub fn interlaced_png(width: u32, height: u32) -> Vec<u8> {
    let mut header = b"IHDR".to_vec();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 1]);
    let data = b"IDAT\x78\x9c\x03\x00\x00\x00\x00\x01"; // an empty stream
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for chunk in [header.as_slice(), data, b"IEND"] {
        let crc = !chunk.iter().fold(u32::MAX, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 }
            })
        });
        png.extend_from_slice(&u32::try_from(chunk.len() - 4).unwrap_or(0).to_be_bytes());
        png.extend_from_slice(chunk);
        png.extend_from_slice(&crc.to_be_bytes());
    }
    png
}

/// The most memory this process has had, in bytes, where the system tells it
/// in `/proc` (Linux and Android). What a decoder takes in a process of its own,
/// as glycin does for gdk-pixbuf, is not in it; the whole image that it hands
/// back is.
#[must_use]
pub fn peak_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"))?;
    Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}

/// Whether `decode`, which answers the size it decoded to fit 256×256, takes a
/// picture of 8192×8192 pixels that has to be kept whole, and refuses a larger
/// one before it keeps any of it. `peak` is the most memory the process has
/// had, in bytes ([`peak_memory`]).
///
/// # Panics
///
/// `decode` does not, or keeps the picture it refuses.
pub fn a_large_picture_is_refused_before_it_is_kept(
    decode: impl Fn(&[u8]) -> Result<(u32, u32), AppError>,
    peak: impl Fn() -> u64,
) {
    const SIDE: u16 = 8_192;
    let before = peak();
    assert_eq!(decode(&progressive_jpeg(SIDE, SIDE)), Ok((256, 256)), "at the limit");
    for (width, height) in [(2 * SIDE, 2 * SIDE), (SIDE, SIDE + 1)] {
        let png = interlaced_png(width.into(), height.into());
        for (kind, picture) in [("JPEG", progressive_jpeg(width, height)), ("PNG", png)] {
            let answer = decode(&picture);
            let more = peak().saturating_sub(before) >> 20;
            let size = format!("{width}x{height}");
            let refused = answer.as_ref().is_err_and(|error| error.to_string().contains(&size));
            // The one at the limit takes 128 MiB on Windows, and about 250 where
            // glycin hands it back; the largest would take 386 at least. Other
            // tests may run beside this one.
            assert!(refused && more < 320, "a {kind} of {size}: {answer:?}, {more} MiB more");
        }
    }
}

/// The blocks of [`photo`] as the camera stored them, in rows of two: each
/// one's lightness. A longer photo goes on with the first again.
const STORED: [[u8; 2]; 5] = [[108, 132], [156, 180], [204, 228], [204, 180], [156, 132]];

/// A gray JPEG of 16×24 pixels in six blocks of one lightness each, with the
/// `orientation` that a camera writes (Exif's tag 274, from 1 to 8).
#[must_use]
pub fn photo(orientation: u16) -> Vec<u8> {
    long_photo(orientation, 3)
}

/// [`photo`], with `rows` rows of blocks.
fn long_photo(orientation: u16, rows: u8) -> Vec<u8> {
    let mut jpeg = b"\xff\xd8\xff\xe1\x00\x22Exif\0\0".to_vec();
    // One directory of one entry: the tag, a short, one of them, its value.
    jpeg.extend_from_slice(b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01");
    jpeg.extend_from_slice(&orientation.to_be_bytes());
    jpeg.extend_from_slice(&[0; 6]);
    jpeg.extend_from_slice(b"\xff\xdb\x00\x43\x00");
    jpeg.extend_from_slice(&[1; 64]);
    jpeg.extend_from_slice(b"\xff\xc0\x00\x0b\x08");
    jpeg.extend_from_slice(&(u16::from(rows) * 8).to_be_bytes());
    jpeg.extend_from_slice(b"\x00\x10\x01\x01\x11\x00");
    // A code for each of the two tables, a zero bit: a difference of 8 bits,
    // and the end of a block.
    for (table, value) in [(0x00, 8), (0x10, 0)] {
        jpeg.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, table, 1]);
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.push(value);
    }
    jpeg.extend_from_slice(b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00");
    // A block's lightness is its difference from the one before, by eight.
    let mut bits = Vec::new();
    let mut before = 128;
    for light in STORED.iter().cycle().take(rows.into()).flatten().map(|light| i32::from(*light)) {
        let difference = (light - before) * 8;
        let coded = 2 * if difference < 0 { difference + 255 } else { difference };
        bits.extend((0..10).rev().map(|bit| coded >> bit & 1 == 1));
        before = light;
    }
    // Filled up with ones to whole bytes. One of 0xff has a zero after it.
    for bits in bits.chunks(8) {
        let byte = (0..8).fold(0, |byte, at| byte << 1 | u8::from(*bits.get(at).unwrap_or(&true)));
        jpeg.push(byte);
        jpeg.extend_from_slice(if byte == 0xff { &[0] } else { &[] });
    }
    jpeg.extend_from_slice(b"\xff\xd9");
    jpeg
}

/// The rows of [`long_photo`] as a person sees them who held the camera so.
fn upright(orientation: u16, rows: u8) -> Vec<Vec<u8>> {
    let mut stored: Vec<[u8; 2]> = STORED.iter().copied().cycle().take(rows.into()).collect();
    // What was above is below, and what was left is right.
    if matches!(orientation, 3 | 4 | 6 | 7) {
        stored.reverse();
    }
    if matches!(orientation, 2 | 3 | 7 | 8) {
        for row in &mut stored {
            row.reverse();
        }
    }
    if orientation < 5 {
        return stored.iter().map(|row| row.to_vec()).collect();
    }
    // On its side: what stood in a column is a row.
    (0..2).map(|column| stored.iter().map(|row| row[column]).collect()).collect()
}

/// Whether `decode` turns a photo as it was held, for each of the eight ways,
/// whole and scaled down, a short one and one of more rows than a backend may
/// turn at a time, and `dimensions` tells the size it has then.
///
/// # Panics
///
/// One of the photos lies on its side, is mirrored, or has another size.
pub fn a_photo_is_shown_as_it_was_held(
    dimensions: impl Fn(&[u8]) -> Option<(u32, u32)>,
    decode: impl Fn(&[u8], Option<(u32, u32)>) -> Result<ImageData, AppError>,
) {
    for (orientation, rows) in (1..=8).flat_map(|held| [(held, 3), (held, 17)]) {
        let (bytes, shown) = (long_photo(orientation, rows), upright(orientation, rows));
        let half = u32::from(rows) * 4;
        let blocks = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
        let (across, down) = (blocks(shown[0].len()), blocks(shown.len()));
        let size = (across * 8, down * 8);
        assert_eq!(dimensions(&bytes), Some(size), "orientation {orientation}: its size");
        for (fit, block) in [(None, 8), (Some((half, half)), 4)] {
            let decoded = decode(&bytes, fit).map_err(|error| error.to_string());
            assert_eq!(decoded.as_ref().err(), None, "orientation {orientation}, to fit {fit:?}");
            let Ok(image) = decoded else { continue };
            let seen = (image.width(), image.height());
            assert_eq!(seen, (across * block, down * block), "orientation {orientation}: {fit:?}");
            // The middle of each block. A decoder may round, and a scaler mix
            // neighbours a little.
            let at = |column: u32, row: u32| {
                let (x, y) = (column * block + block / 2, row * block + block / 2);
                let at = usize::try_from((y * seen.0 + x) * 4).unwrap_or(usize::MAX);
                image.pixels().get(at).copied().unwrap_or(0)
            };
            let middles: Vec<Vec<u8>> =
                (0..down).map(|row| (0..across).map(|column| at(column, row)).collect()).collect();
            let near = middles.iter().flatten().zip(shown.iter().flatten());
            assert!(
                near.clone().all(|(seen, light)| seen.abs_diff(*light) < 10),
                "orientation {orientation}, to fit {fit:?}: {middles:?}, not {shown:?}"
            );
        }
    }
}
