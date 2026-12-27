//! Making an `.ico` out of what an application actually has.
//!
//! An application's icon is usually a PNG. Windows wants an `.ico`, which
//! since Windows Vista may hold PNG-compressed images directly — so an
//! `.ico` can be built by writing a six-byte header, a sixteen-byte
//! directory entry, and the PNG bytes unchanged. No image decoding, no
//! resizing, and therefore no image-processing dependency in a build
//! script.
//!
//! A file that is already an `.ico` is used as it is.

/// Why an icon could not be prepared.
#[derive(Debug)]
#[non_exhaustive]
pub enum IconError {
    /// The file could not be read.
    Unreadable(std::io::Error),
    /// The file is neither a PNG nor an ICO.
    UnknownFormat,
    /// The PNG's header does not say what size it is: it ends early, or
    /// its first chunk is not a 13-byte `IHDR`.
    Truncated,
    /// The ICO's directory names no image, or images beyond its end.
    BadDirectory,
    /// The PNG is larger than an icon directory can describe.
    TooLarge {
        /// Its width in pixels.
        width: u32,
        /// Its height in pixels.
        height: u32,
    },
}

impl std::fmt::Display for IconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "could not read the icon: {error}"),
            Self::UnknownFormat => f.write_str("an icon must be a .png or a .ico file"),
            Self::Truncated => {
                f.write_str("the PNG does not start with its header (a 13-byte IHDR chunk)")
            }
            Self::BadDirectory => f.write_str("the ICO's directory does not describe its images"),
            Self::TooLarge { width, height } => {
                write!(f, "a {width}x{height} PNG is too large for an icon (256 is the maximum)")
            }
        }
    }
}

impl std::error::Error for IconError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable(error) => Some(error),
            Self::UnknownFormat | Self::Truncated | Self::BadDirectory | Self::TooLarge { .. } => {
                None
            }
        }
    }
}

/// The eight bytes every PNG starts with.
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// The `.ico` form of `bytes`, which may already be one.
///
/// # Errors
///
/// [`IconError`] if `bytes` are not a PNG or ICO, or are malformed.
pub fn ico_from_bytes(bytes: &[u8]) -> Result<Vec<u8>, IconError> {
    // An ICO starts with a zero reserved word and image type 1.
    if bytes.starts_with(&[0, 0, 1, 0]) {
        check_ico(bytes)?;
        return Ok(bytes.to_vec());
    }
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err(IconError::UnknownFormat);
    }
    let (width, height) = png_size(bytes)?;
    if width > 256 || height > 256 {
        return Err(IconError::TooLarge { width, height });
    }

    let mut ico = Vec::with_capacity(22 + bytes.len());
    // ICONDIR: reserved, type 1 (icon), one image.
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    // ICONDIRENTRY: 0 means 256 for both dimensions.
    ico.push(u8::try_from(width % 256).unwrap_or(0));
    ico.push(u8::try_from(height % 256).unwrap_or(0));
    // No colour palette, no reserved bits, one plane, 32 bits per pixel.
    ico.extend_from_slice(&[0, 0, 1, 0, 32, 0]);
    ico.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
    // The image follows the header and this single entry.
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(bytes);
    Ok(ico)
}

/// A PNG's dimensions, from the `IHDR` chunk that must come first: its
/// length (13) and type are checked, so the bytes after the signature are
/// not taken for a size whatever they are (L2-F20).
fn png_size(bytes: &[u8]) -> Result<(u32, u32), IconError> {
    let chunk = bytes.get(8..24).ok_or(IconError::Truncated)?;
    let read = |at: usize| -> u32 {
        u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]])
    };
    if read(0) != 13 || chunk.get(4..8) != Some(b"IHDR".as_slice()) || bytes.len() < 33 {
        return Err(IconError::Truncated);
    }
    Ok((read(8), read(12)))
}

/// Checks an ICO's directory: at least one image, and every image's bytes
/// inside the file.
fn check_ico(bytes: &[u8]) -> Result<(), IconError> {
    let count =
        bytes.get(4..6).map_or(0, |count| usize::from(u16::from_le_bytes([count[0], count[1]])));
    if count == 0 {
        return Err(IconError::BadDirectory);
    }
    for index in 0..count {
        let entry =
            bytes.get(6 + 16 * index..6 + 16 * (index + 1)).ok_or(IconError::BadDirectory)?;
        let read = |at: usize| -> usize {
            usize::try_from(u32::from_le_bytes([
                entry[at],
                entry[at + 1],
                entry[at + 2],
                entry[at + 3],
            ]))
            .unwrap_or(usize::MAX)
        };
        let (size, offset) = (read(8), read(12));
        if size == 0 || offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
            return Err(IconError::BadDirectory);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16x16 PNG header followed by nothing in particular: enough for an
    /// icon directory, which never looks at the pixels.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        // The chunk's CRC, then nothing in particular.
        bytes.extend_from_slice(&[0; 16]);
        bytes
    }

    #[test]
    fn a_png_becomes_a_single_entry_ico_that_points_at_it() {
        let source = png(32, 32);
        let ico = ico_from_bytes(&source).expect("a valid PNG");
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0], "one icon image");
        assert_eq!((ico[6], ico[7]), (32, 32), "its size is in the directory entry");
        let size = u32::from_le_bytes([ico[14], ico[15], ico[16], ico[17]]) as usize;
        let offset = u32::from_le_bytes([ico[18], ico[19], ico[20], ico[21]]) as usize;
        assert_eq!(offset, 22, "the image starts right after the directory");
        assert_eq!(&ico[offset..offset + size], source.as_slice(), "the PNG is embedded as it is");
    }

    #[test]
    fn a_256_pixel_icon_is_written_as_zero_which_is_how_ico_says_256() {
        let ico = ico_from_bytes(&png(256, 256)).expect("valid");
        assert_eq!((ico[6], ico[7]), (0, 0));
    }

    #[test]
    fn an_ico_is_passed_through_unchanged() {
        let source = ico_from_bytes(&png(16, 16)).expect("an ICO");
        assert_eq!(ico_from_bytes(&source).expect("an ICO"), source);
    }

    #[test]
    fn bytes_after_the_signature_must_be_a_png_header() {
        // L2-F20: any eight bytes after the signature were read as a size.
        let mut not_ihdr = png(32, 32);
        not_ihdr[12..16].copy_from_slice(b"tEXt");
        assert!(matches!(ico_from_bytes(&not_ihdr), Err(IconError::Truncated)));
        let mut wrong_length = png(32, 32);
        wrong_length[8..12].copy_from_slice(&7u32.to_be_bytes());
        assert!(matches!(ico_from_bytes(&wrong_length), Err(IconError::Truncated)));
    }

    #[test]
    fn an_ico_whose_directory_lies_is_refused() {
        // L2-F20: a header alone, and an image past the end of the file.
        assert!(matches!(ico_from_bytes(&[0, 0, 1, 0, 0, 0]), Err(IconError::BadDirectory)));
        let mut ico = ico_from_bytes(&png(16, 16)).expect("an ICO");
        ico[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(ico_from_bytes(&ico), Err(IconError::BadDirectory)));
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(matches!(ico_from_bytes(b"GIF89a"), Err(IconError::UnknownFormat)));
        assert!(matches!(ico_from_bytes(&PNG_SIGNATURE), Err(IconError::Truncated)));
        assert!(matches!(
            ico_from_bytes(&png(512, 512)),
            Err(IconError::TooLarge { width: 512, height: 512 })
        ));
    }
}
