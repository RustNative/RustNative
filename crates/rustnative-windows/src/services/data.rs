//! Windows answers to the data layer's host contracts (`PLAN.md`
//! Milestone 47): the device's power and network conditions for
//! constrained background work, and image decoding for the image loader.

use std::marker::PhantomData;

use rustnative_core::{AppError, ImageData, ServiceError};
use rustnative_data::image::check_whole;
use rustnative_data::{Conditions, ImageDecoder, ImageLoader, fitted};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapFrameDecode, IWICBitmapSource,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_sys::Win32::Networking::WinInet::InternetGetConnectedState;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::ffi::Apartment;

/// The device's conditions, asked of Windows: external power from
/// `GetSystemPowerStatus`, and the network from `WinINet`'s connected state.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsConditions;

impl Conditions for WindowsConditions {
    fn network(&self) -> Result<bool, ServiceError> {
        let mut flags = 0;
        // SAFETY: WinINet writes the connection flags into `flags`.
        Ok(unsafe { InternetGetConnectedState(&raw mut flags, 0) != 0 })
    }

    fn charging(&self) -> Result<bool, ServiceError> {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: Windows fills the structure given.
        if unsafe { GetSystemPowerStatus(&raw mut status) } == 0 {
            let error = std::io::Error::last_os_error();
            let what = format!("GetSystemPowerStatus: {error}");
            return Err(ServiceError::new(what).with_source(error));
        }
        // A desktop without a battery reports AC line status 1 as well.
        match status.ACLineStatus {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ServiceError::new("Windows does not know whether there is external power")),
        }
    }
}

/// Decodes PNG, JPEG, GIF, BMP, TIFF, and whatever else the Windows
/// Imaging Component has codecs for, scaling down while decoding. An image
/// that would decode to more than [`ImageLoader::MAX_PIXELS`] is refused, and
/// so is one that declares more than [`ImageLoader::MAX_WHOLE_PIXELS`] if its
/// codec may have to keep all of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct WicDecoder;

/// The imaging factory and the first frame of some bytes, with its size.
/// The frame reads from the bytes, so it borrows them: the borrow checker,
/// not a comment, keeps them alive while it is used.
struct FirstFrame<'a> {
    factory: IWICImagingFactory,
    frame: IWICBitmapFrameDecode,
    width: u32,
    height: u32,
    bytes: PhantomData<&'a [u8]>,
    /// Left after the interfaces above are released: fields drop in order.
    _apartment: Apartment,
}

/// `error`, saying what Windows says of it, without its code.
fn said(error: windows::core::Error) -> AppError {
    ServiceError::new(error.message()).with_source(error).into()
}

/// The first frame of `bytes`. WIC reads only the headers to answer this.
fn first_frame(bytes: &[u8]) -> Result<FirstFrame<'_>, AppError> {
    // The decoder runs on an executor thread, and WIC needs COM there: any
    // apartment will do, since its factory is free-threaded.
    let apartment = Apartment::any().map_err(|code| format!("COM is unavailable: 0x{code:08X}"))?;
    // SAFETY: a documented CLSID and interface; no outer object.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(said)?;
    // SAFETY: each call is on a live WIC object; the stream reads `bytes`,
    // which the returned `FirstFrame` borrows for as long as it lives.
    unsafe {
        let stream = factory.CreateStream().map_err(said)?;
        stream.InitializeFromMemory(bytes).map_err(said)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(said)?;
        let frame = decoder.GetFrame(0).map_err(said)?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&raw mut width, &raw mut height).map_err(said)?;
        Ok(FirstFrame { factory, frame, width, height, bytes: PhantomData, _apartment: apartment })
    }
}

impl ImageDecoder for WicDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        first_frame(bytes).ok().map(|first| (first.width, first.height))
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let first = first_frame(bytes)?;
        let (factory, frame, width, height) =
            (&first.factory, &first.frame, first.width, first.height);
        let (out_width, out_height) = fitted(width, height, fit);
        // Before anything is allocated for it: a header of a few bytes may
        // declare any size (L6-F19).
        let pixels = u64::from(out_width) * u64::from(out_height);
        if pixels > ImageLoader::MAX_PIXELS {
            return Err(format!(
                "a {out_width}x{out_height} image is over the limit of {} pixels",
                ImageLoader::MAX_PIXELS
            )
            .into());
        }
        // Nor may the codec keep more for itself (L8-F2).
        check_whole(bytes, width, height)?;
        // SAFETY: each call is on a live WIC object, which `first` keeps
        // alive while it borrows `bytes`.
        unsafe {
            let source: IWICBitmapSource = if (out_width, out_height) == (width, height) {
                frame.clone().into()
            } else {
                let scaler = factory.CreateBitmapScaler().map_err(said)?;
                scaler
                    .Initialize(frame, out_width, out_height, WICBitmapInterpolationModeFant)
                    .map_err(said)?;
                scaler.into()
            };
            let converter = factory.CreateFormatConverter().map_err(said)?;
            converter
                .Initialize(
                    &source,
                    &GUID_WICPixelFormat32bppRGBA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(said)?;
            let stride = out_width.checked_mul(4).ok_or("too wide")?;
            let mut pixels = vec![
                0_u8;
                usize::try_from(u64::from(stride) * u64::from(out_height))
                    .map_err(|_| "too large")?
            ];
            converter.CopyPixels(std::ptr::null(), stride, &mut pixels).map_err(said)?;
            Ok(ImageData::rgba(out_width, out_height, pixels, false)?)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 4x2 BMP (24-bit, bottom-up), which every Windows can decode.
    pub(crate) fn bmp() -> Vec<u8> {
        let row = 4 * 3; // already a multiple of four
        let size = 54 + row * 2;
        let mut out = Vec::new();
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&u32::try_from(size).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54_u32.to_le_bytes());
        out.extend_from_slice(&40_u32.to_le_bytes());
        out.extend_from_slice(&4_i32.to_le_bytes());
        out.extend_from_slice(&2_i32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&24_u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        for _ in 0..8 {
            out.extend_from_slice(&[0, 0, 255]); // BGR: red
        }
        out
    }

    #[test]
    fn wic_decodes_and_downscales() {
        let image =
            WicDecoder.decode(&bmp(), Some((2, 2))).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!((image.width(), image.height()), (2, 1));
        assert_eq!(&image.pixels()[..4], &[255, 0, 0, 255], "RGBA red");
        assert!(WicDecoder.decode(b"not an image", None).is_err());
    }

    /// A PNG of a few bytes whose header declares `side` by `side` pixels.
    fn png_declaring(side: u32) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            let crc = !body.iter().fold(u32::MAX, |crc, byte| {
                (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                    (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 }
                })
            });
            out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut header = [side.to_be_bytes(), side.to_be_bytes()].concat();
        header.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &header);
        chunk(&mut out, b"IDAT", &[0x78, 0x9c, 0x03, 0, 0, 0, 0, 1]); // an empty stream
        chunk(&mut out, b"IEND", &[]);
        out
    }

    // L6-F19
    #[test]
    fn an_image_declaring_a_huge_size_is_refused_before_it_is_allocated() {
        let huge = png_declaring(65_535);
        assert_eq!(WicDecoder.dimensions(&huge), Some((65_535, 65_535)), "WIC reads the header");
        let refused = WicDecoder.decode(&huge, None).unwrap_err().to_string();
        assert!(refused.contains("pixels"), "{refused}");
    }

    /// The most memory this process has had to itself.
    fn peak_memory() -> u64 {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap(),
            ..PROCESS_MEMORY_COUNTERS::default()
        };
        // SAFETY: Windows fills the structure given, whose size is in `cb`.
        let read =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, counters.cb) };
        assert_ne!(read, 0, "K32GetProcessMemoryInfo failed");
        u64::try_from(counters.PeakPagefileUsage).unwrap()
    }

    // L8-F2: half a gigabyte for a file of half a megabyte.
    #[test]
    fn a_large_picture_is_refused_before_wic_keeps_it() {
        rustnative_conformance::pictures::a_large_picture_is_refused_before_it_is_kept(
            |bytes| {
                let image = WicDecoder.decode(bytes, Some((256, 256)))?;
                Ok((image.width(), image.height()))
            },
            peak_memory,
        );
    }

    #[test]
    fn wic_reads_the_declared_size_without_decoding() {
        // L8-F2: the loader sizes `fit` from it, so the pixel limit holds
        // for the real image, not a worst-case square.
        assert_eq!(WicDecoder.dimensions(&bmp()), Some((4, 2)));
        assert_eq!(WicDecoder.dimensions(b"not an image"), None);
    }

    #[test]
    fn conditions_answer_without_failing() {
        let conditions = WindowsConditions;
        let _ = (conditions.network(), conditions.charging());
    }
}
