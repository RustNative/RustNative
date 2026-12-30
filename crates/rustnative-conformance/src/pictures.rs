//! Pictures whose decoder has to keep all of them before it has the first row
//! (L8-F2), as every backend that decodes with its system's decoder must take
//! them: a small file that declares a huge one is refused by its header.
//!
//! The files are made here, so none is kept in this repository.

use rustnative_core::AppError;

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
