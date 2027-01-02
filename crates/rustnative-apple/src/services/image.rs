//! `ImageIoDecoder`: the image loader's decoder on Apple's systems, over
//! Image I/O (`PLAN.md` Milestone 47).

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFIndex, CFNumber, CFRetained, CFString, CFType, CGPoint,
    CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use rustnative_core::{AppError, ImageData};
use rustnative_data::image::{check_whole, declared};
use rustnative_data::{ImageDecoder, ImageLoader, fitted};

/// The parts of Image I/O that are used, for which there is no binding among
/// this crate's dependencies. The names are the framework's.
mod ffi {
    #![allow(non_upper_case_globals, reason = "the framework's own names")]

    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2_core_foundation::{CFData, CFDictionary, CFString};
    use objc2_core_graphics::CGImage;

    /// `CGImageSourceRef`, which is a Core Foundation object.
    pub(super) type Source = c_void;

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        pub(super) static kCGImagePropertyPixelWidth: &'static CFString;
        pub(super) static kCGImagePropertyPixelHeight: &'static CFString;
        pub(super) static kCGImagePropertyOrientation: &'static CFString;
        pub(super) static kCGImageSourceShouldCache: &'static CFString;
        pub(super) static kCGImageSourceCreateThumbnailFromImageAlways: &'static CFString;
        pub(super) static kCGImageSourceCreateThumbnailWithTransform: &'static CFString;
        pub(super) static kCGImageSourceThumbnailMaxPixelSize: &'static CFString;

        /// Answers a source that the caller owns, or null.
        pub(super) fn CGImageSourceCreateWithData(
            data: &CFData,
            options: Option<&CFDictionary>,
        ) -> Option<NonNull<Source>>;
        /// Answers a dictionary that the caller owns, or null.
        pub(super) fn CGImageSourceCopyPropertiesAtIndex(
            source: NonNull<Source>,
            index: usize,
            options: Option<&CFDictionary>,
        ) -> Option<NonNull<CFDictionary>>;
        /// Answers an image that the caller owns, or null.
        pub(super) fn CGImageSourceCreateThumbnailAtIndex(
            source: NonNull<Source>,
            index: usize,
            options: Option<&CFDictionary>,
        ) -> Option<NonNull<CGImage>>;
    }
}

/// Decodes what the system reads (PNG, JPEG, HEIC, GIF, TIFF, WebP, BMP, and
/// more, but no SVG), in sRGB.
///
/// Image I/O scales while it decodes, row by row where the format has rows, so
/// that only the size `fit` leaves is ever kept. An image that is more than
/// [`ImageLoader::MAX_PIXELS`] then is refused, and so is one that has to be
/// kept whole and declares more than [`ImageLoader::MAX_WHOLE_PIXELS`]
/// ([`check_whole`]). A photo is turned as its camera was held.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImageIoDecoder;

/// The first picture in some bytes.
struct Source(CFRetained<CFType>);

/// The size of a picture as it is stored, and the way it is to be turned.
#[derive(Clone, Copy)]
struct Declared {
    size: (u32, u32),
    orientation: u32,
}

impl Declared {
    /// Its size as a person sees it.
    const fn shown(self) -> (u32, u32) {
        let (width, height) = self.size;
        if matches!(self.orientation, 5..=8) { (height, width) } else { (width, height) }
    }
}

impl Source {
    fn new(bytes: &[u8]) -> Option<Self> {
        let data = CFData::from_bytes(bytes);
        // SAFETY: the data is kept by the source, and there are no options.
        let source = unsafe { ffi::CGImageSourceCreateWithData(&data, None) }?;
        // SAFETY: the function answers an object that the caller owns.
        Some(Self(unsafe { CFRetained::from_raw(source.cast()) }))
    }

    fn raw(&self) -> std::ptr::NonNull<ffi::Source> {
        CFRetained::as_ptr(&self.0).cast()
    }

    /// What the picture's header says, of which nothing is decoded.
    fn declared(&self) -> Option<Declared> {
        // SAFETY: a live source, and no options.
        let found = unsafe { ffi::CGImageSourceCopyPropertiesAtIndex(self.raw(), 0, None) }?;
        // SAFETY: the function answers an object that the caller owns, and its
        // names are texts.
        let found = unsafe { CFRetained::from_raw(found.cast::<CFDictionary<CFString, CFType>>()) };
        let number = |name: &CFString| -> Option<u32> {
            let value = found.get(name)?;
            u32::try_from(value.downcast_ref::<CFNumber>()?.as_i64()?).ok()
        };
        // SAFETY: the framework's constants.
        let (width, height, orientation) = unsafe {
            (
                ffi::kCGImagePropertyPixelWidth,
                ffi::kCGImagePropertyPixelHeight,
                ffi::kCGImagePropertyOrientation,
            )
        };
        let size = (number(width)?, number(height)?);
        (size.0 > 0 && size.1 > 0)
            .then(|| Declared { size, orientation: number(orientation).unwrap_or(1) })
    }

    /// The picture, turned, no side of it longer than `side`.
    fn picture(&self, side: u32) -> Option<CFRetained<CGImage>> {
        let (yes, no) = (CFBoolean::new(true), CFBoolean::new(false));
        let side = CFNumber::new_i64(side.into());
        // SAFETY: the framework's constants.
        let names = unsafe {
            [
                ffi::kCGImageSourceCreateThumbnailFromImageAlways,
                ffi::kCGImageSourceCreateThumbnailWithTransform,
                ffi::kCGImageSourceThumbnailMaxPixelSize,
                ffi::kCGImageSourceShouldCache,
            ]
        };
        let values: [&CFType; 4] = [yes, yes, &side, no];
        let options = CFDictionary::from_slices(&names, &values);
        // SAFETY: a live source, and options of the kinds that are asked for.
        let picture = unsafe {
            ffi::CGImageSourceCreateThumbnailAtIndex(self.raw(), 0, Some(options.as_opaque()))
        };
        // SAFETY: the function answers an object that the caller owns.
        picture.map(|picture| unsafe { CFRetained::from_raw(picture) })
    }
}

impl ImageDecoder for ImageIoDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        // Image I/O says of some that are far too large that they are none.
        let told = Source::new(bytes).and_then(|source| source.declared());
        told.map(Declared::shown).or_else(|| declared(bytes))
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let header = declared(bytes);
        if let Some((width, height)) = header {
            check_whole(bytes, width, height)?;
        }
        let source = Source::new(bytes);
        let Some((source, declared)) =
            source.and_then(|source| source.declared().map(|declared| (source, declared)))
        else {
            return Err(header.map_or_else(
                || "not an image that the system reads: use a PNG or a JPEG instead".into(),
                |(width, height)| {
                    format!("the image declares {width}x{height}, and the system does not read it")
                        .into()
                },
            ));
        };
        // Before anything is allocated for it: a header of a few bytes may
        // declare any size (L6-F19).
        let (width, height) = declared.shown();
        let (out_width, out_height) = fitted(width, height, fit);
        if u64::from(out_width) * u64::from(out_height) > ImageLoader::MAX_PIXELS {
            return Err(format!(
                "a {out_width}x{out_height} image is over the limit of {} pixels",
                ImageLoader::MAX_PIXELS
            )
            .into());
        }
        // Nor may the decoder keep more for itself (L8-F2).
        check_whole(bytes, declared.size.0, declared.size.1)?;
        let picture = source
            .picture(out_width.max(out_height))
            .ok_or("the image could not be decoded: it is damaged, or cut off")?;
        let pixels = drawn(&picture, out_width, out_height)?;
        Ok(ImageData::rgba(out_width, out_height, pixels, true)?)
    }
}

/// `picture` at `width`×`height`, as rows of red, green, blue, and alpha, the
/// colors multiplied by the alpha.
fn drawn(picture: &CGImage, width: u32, height: u32) -> Result<Vec<u8>, AppError> {
    let (wide, high) = (usize::try_from(width)?, usize::try_from(height)?);
    let stride = wide.checked_mul(4).ok_or("too wide")?;
    let mut pixels = vec![0_u8; stride.checked_mul(high).ok_or("too large")?];
    // SAFETY: the framework's constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    let layout = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    // SAFETY: the pixels have `stride` bytes for each of `high` rows, and live
    // until the context is gone, at the end of this function.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            wide,
            high,
            8,
            stride,
            space.as_deref(),
            layout,
        )
    };
    let context = context.ok_or("no memory to draw the image in")?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    let size = CGSize { width: f64::from(width), height: f64::from(height) };
    let all = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size };
    CGContext::draw_image(Some(&context), all, Some(picture));
    drop(context);
    Ok(pixels)
}

/// Core Foundation counts with this: a size that is in range here is there.
const _: () = assert!(size_of::<CFIndex>() == size_of::<usize>());

#[cfg(test)]
mod tests {
    use rustnative_conformance::pictures;

    use super::*;

    /// A 4x2 BMP (24-bit, bottom-up), the left half red and the right blue.
    fn bmp() -> Vec<u8> {
        let mut out = b"BM".to_vec();
        out.extend_from_slice(&(54_u32 + 24).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54_u32.to_le_bytes());
        out.extend_from_slice(&40_u32.to_le_bytes());
        out.extend_from_slice(&4_i32.to_le_bytes());
        out.extend_from_slice(&2_i32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&24_u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        for _ in 0..2 {
            out.extend_from_slice(&[0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 0, 0]);
        }
        out
    }

    #[test]
    fn a_picture_is_decoded_and_scaled_down_and_never_up() {
        let whole = ImageIoDecoder.decode(&bmp(), None).expect("decoded");
        assert_eq!((whole.width(), whole.height()), (4, 2));
        assert_eq!(&whole.pixels()[..4], &[255, 0, 0, 255], "red first, top left");
        assert_eq!(&whole.pixels()[12..16], &[0, 0, 255, 255], "blue, top right");
        let small = ImageIoDecoder.decode(&bmp(), Some((2, 2))).expect("decoded");
        assert_eq!((small.width(), small.height()), (2, 1));
        let same = ImageIoDecoder.decode(&bmp(), Some((100, 100))).expect("decoded");
        assert_eq!((same.width(), same.height()), (4, 2));
        for nothing in [&b"not an image"[..], b"", &bmp()[..20]] {
            assert!(ImageIoDecoder.decode(nothing, None).is_err());
            assert_eq!(ImageIoDecoder.dimensions(nothing), None);
        }
    }

    #[test]
    fn a_photo_is_shown_as_it_was_held() {
        pictures::a_photo_is_shown_as_it_was_held(
            |bytes| ImageIoDecoder.dimensions(bytes),
            |bytes, fit| ImageIoDecoder.decode(bytes, fit),
        );
    }

    // L8-F2, L6-F19
    #[test]
    fn a_large_picture_is_refused_before_it_is_kept() {
        pictures::a_large_picture_is_refused_before_it_is_kept(
            |bytes| {
                let image = ImageIoDecoder.decode(bytes, Some((256, 256)))?;
                Ok((image.width(), image.height()))
            },
            peak,
        );
        let huge = pictures::interlaced_png(100_000, 100_000);
        assert_eq!(ImageIoDecoder.dimensions(&huge), Some((100_000, 100_000)));
        for fit in [None, Some((8_192, 8_192))] {
            let error = ImageIoDecoder.decode(&huge, fit).expect_err("too large").to_string();
            assert!(error.contains("100000x100000"), "{fit:?}: {error}");
        }
    }

    /// The most memory this process has had, in bytes.
    fn peak() -> u64 {
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut i64) -> i32;
        }
        // `struct rusage`: two times of two words, and fourteen numbers, the
        // first of which is this.
        let mut usage = [0_i64; 18];
        // SAFETY: room for the whole structure, in words as it has them.
        assert_eq!(unsafe { getrusage(0, usage.as_mut_ptr()) }, 0);
        u64::try_from(usage[4]).expect("no less than none")
    }
}
