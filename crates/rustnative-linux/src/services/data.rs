//! Linux answers to the data layer's host contracts (`PLAN.md` Milestone
//! 47): the device's power and network conditions for constrained
//! background work, and image decoding for the image loader.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gdk_pixbuf;
use gtk::gio;
use gtk::prelude::*;
use rustnative_core::{AppError, ImageData};
use rustnative_data::image::declared as header_size;
use rustnative_data::{Conditions, ImageDecoder, ImageLoader, fitted};

/// The device's conditions: the network from GIO's network monitor
/// (NetworkManager's view where it runs), and external power from UPower.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxConditions;

impl Conditions for LinuxConditions {
    fn network(&self) -> bool {
        gio::NetworkMonitor::default().is_network_available()
    }

    fn charging(&self) -> bool {
        // UPower's `OnBattery`; without UPower, what the kernel says of the
        // batteries. A machine with none (a desktop, a container) is on
        // external power, as Windows reports a desktop.
        let reply =
            gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok().and_then(|bus| {
                bus.call_sync(
                    Some("org.freedesktop.UPower"),
                    "/org/freedesktop/UPower",
                    "org.freedesktop.DBus.Properties",
                    "Get",
                    Some(&("org.freedesktop.UPower", "OnBattery").to_variant()),
                    None,
                    gio::DBusCallFlags::NO_AUTO_START,
                    1_000,
                    gio::Cancellable::NONE,
                )
                .ok()
            });
        let on_battery = reply
            .and_then(|reply| reply.child_value(0).as_variant())
            .and_then(|value| value.get::<bool>())
            .unwrap_or_else(|| discharging(std::path::Path::new("/sys/class/power_supply")));
        !on_battery
    }
}

/// Whether a battery that powers the machine is discharging, by the kernel's
/// list of power supplies in `directory`.
fn discharging(directory: &std::path::Path) -> bool {
    let Ok(supplies) = std::fs::read_dir(directory) else { return false };
    supplies.filter_map(Result::ok).any(|supply| {
        let says = |file: &str, what: &str| {
            std::fs::read_to_string(supply.path().join(file)).is_ok_and(|text| text.trim() == what)
        };
        // A mouse's or a headset's battery has the scope `Device`.
        says("type", "Battery") && !says("scope", "Device") && says("status", "Discharging")
    })
}

/// Decodes the formats of gdk-pixbuf's loaders that report their size
/// before they allocate (`SIZE_FIRST`: PNG, JPEG, GIF, BMP, TIFF, ICO,
/// TGA, PNM, XPM, XBM, and SVG), scaling down while decoding where the
/// loader can. Every other loader is refused outright, before it sees the
/// bytes: it might allocate before it says how large the image is. Of the
/// listed loaders, those that cannot scale while decoding (all but JPEG and
/// SVG) decode at the declared size first, whatever `fit` is; the other two
/// decode for the size `fit` leaves, which without one is the declared size:
/// SVG at that size exactly, JPEG at the smallest of 1, 1/2, 1/4 and 1/8 of
/// its own that is not below it. Where the size `fit` leaves (for the others:
/// the declared one) is more than [`ImageLoader::MAX_PIXELS`], the image is
/// refused (L8-F2, L6-F19).
///
/// That is before it allocates where gdk-pixbuf decodes with its own loaders.
/// A newer one leaves the decoding to glycin, in a process of its own (seen
/// with 2.44.5 on Ubuntu), and there every loader decodes the whole image
/// before it says its size, and nothing stops it. So the size of a PNG and a
/// JPEG is read here, and one that is refused reaches no loader. A JPEG may be
/// kept whole before it is scaled, by either, so it may declare no more than
/// [`ImageLoader::MAX_WHOLE_PIXELS`]. An image of the other formats is
/// refused there only once it was decoded, and an SVG for its own size and not
/// for that of a picture in it.
#[derive(Debug, Clone, Copy, Default)]
pub struct PixbufDecoder;

/// The gdk-pixbuf loaders known to report the image's size (size-prepared)
/// before they allocate it: gdk-pixbuf's own incremental loaders, and
/// librsvg's (not glycin's, see [`PixbufDecoder`]). A format not listed is not
/// decoded at all.
const SIZE_FIRST: [&str; 11] =
    ["png", "jpeg", "gif", "bmp", "tiff", "ico", "tga", "pnm", "xpm", "xbm", "svg"];

/// The listed formats whose loader scales while decoding: SVG, and JPEG.
/// JPEG scales by at most 1/8 while decoding, so it can briefly hold up to
/// 8192 × 8192 (four times `MAX_PIXELS`) whatever size was asked for.
const SCALES_WHILE_DECODING: [&str; 2] = ["jpeg", "svg"];

/// What a loader declared: its size, and the size it would have been decoded
/// at when that was refused.
#[derive(Debug, Clone, Copy, Default)]
struct Declared {
    size: Option<(u32, u32)>,
    refused: Option<(u32, u32)>,
}

/// The size that the loader `name` decodes an image of `size` at for `fit`, if
/// that is more than [`ImageLoader::MAX_PIXELS`].
fn too_large(name: &str, size: (u32, u32), fit: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let scales = SCALES_WHILE_DECODING.contains(&name);
    let decoded = if scales { fitted(size.0, size.1, fit) } else { size };
    let huge = u64::from(decoded.0) * u64::from(decoded.1) > ImageLoader::MAX_PIXELS;
    huge.then_some(decoded)
}

/// Feeds `bytes` to a loader that decodes straight to `fit`. With `probe`,
/// it stops at the declared size; otherwise it refuses to decode at more than
/// [`ImageLoader::MAX_PIXELS`]: the size the loader decodes at, which is
/// `fit`'s only where it scales while decoding.
/// Either way it stops by setting a zero size, before the loader allocates,
/// as `gdk_pixbuf_get_file_info` does; glycin does not stop for that, and a PNG
/// or a JPEG is judged before a loader has it.
fn load(
    bytes: &[u8],
    fit: Option<(u32, u32)>,
    probe: bool,
) -> (Result<gdk_pixbuf::Pixbuf, AppError>, Declared) {
    let declared = Rc::new(Cell::new(Declared::default()));
    let seen = Rc::clone(&declared);
    // The loader is chosen from the bytes before it is given any, so one
    // not known to report its size first never sees them.
    let (mime, _) = gio::content_type_guess(None::<&std::path::Path>, bytes);
    let Ok(loader) = gdk_pixbuf::PixbufLoader::with_mime_type(&mime) else {
        return (
            Err(format!("not an image gdk-pixbuf reads ({mime})").into()),
            Declared::default(),
        );
    };
    let name = loader.format().and_then(|format| format.name()).unwrap_or_default();
    let unread = |why: String, declared: Declared| {
        // Closed with nothing written: nothing is decoded.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "closing a loader that was given no bytes; its error only says so"
        )]
        let _ = loader.close();
        (Err(why.into()), declared)
    };
    if !SIZE_FIRST.contains(&name.as_str()) {
        let why = format!(
            "{name} images are not decoded: the loader is not known to report its size before it \
             allocates"
        );
        return unread(why, Declared::default());
    }
    if name == "png" || name == "jpeg" {
        let Some(size) = header_size(bytes) else {
            let why = format!("the header of the {name} image cannot be read");
            return unread(why, Declared::default());
        };
        let refused = too_large(&name, size, fit).filter(|_| !probe);
        if probe || refused.is_some() {
            return unread("not decoded".to_owned(), Declared { size: Some(size), refused });
        }
        let limit = ImageLoader::MAX_WHOLE_PIXELS;
        if name == "jpeg" && u64::from(size.0) * u64::from(size.1) > limit {
            let why = format!(
                "the image declares {}x{}, more than the {limit} pixels of a JPEG image that may \
                 be kept whole while it is decoded",
                size.0, size.1
            );
            return unread(why, Declared { size: Some(size), refused: None });
        }
    }
    // The loader decodes straight to the fitted size.
    loader.connect_size_prepared(crate::gtk::callbacks::callback!(
        "pixbuf size prepared",
        None,
        || (),
        move |loader, width, height| {
            let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
                return;
            };
            let name = loader.format().and_then(|format| format.name()).unwrap_or_default();
            let (out_width, out_height) = fitted(width, height, fit);
            let refused = too_large(&name, (width, height), fit).filter(|_| !probe);
            seen.set(Declared { size: Some((width, height)), refused });
            if probe || refused.is_some() {
                loader.set_size(0, 0);
                return;
            }
            if (out_width, out_height) != (width, height) {
                loader.set_size(
                    i32::try_from(out_width).unwrap_or(1),
                    i32::try_from(out_height).unwrap_or(1),
                );
            }
        }
    ));
    let written = loader.write(bytes);
    let closed = loader.close();
    let pixbuf = written
        .and(closed)
        .map_err(AppError::from)
        .and_then(|()| loader.pixbuf().ok_or_else(|| "gdk-pixbuf decoded no image".into()));
    (pixbuf, declared.get())
}

impl ImageDecoder for PixbufDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        load(bytes, None, true).1.size
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let (pixbuf, declared) = load(bytes, fit, false);
        if let (Some(decoded), Some((width, height))) = (declared.refused, declared.size) {
            // The same size where no smaller one was asked for.
            let why = if decoded == fitted(width, height, fit) {
                ""
            } else {
                ": its loader cannot scale while decoding"
            };
            return Err(format!(
                "the image declares {width}x{height} and would be decoded at {}x{}, more than \
                 {} pixels{why}",
                decoded.0,
                decoded.1,
                ImageLoader::MAX_PIXELS
            )
            .into());
        }
        let pixbuf = pixbuf?;
        let pixbuf = if pixbuf.has_alpha() { pixbuf } else { pixbuf.add_alpha(false, 0, 0, 0)? };
        let width = u32::try_from(pixbuf.width()).map_err(|_| "a negative width")?;
        let height = usize::try_from(pixbuf.height()).map_err(|_| "a negative height")?;
        let stride = usize::try_from(pixbuf.rowstride()).map_err(|_| "a negative stride")?;
        let row = usize::try_from(width).map_err(|_| "too wide")? * 4;
        let raw = pixbuf.read_pixel_bytes();
        let mut pixels = Vec::with_capacity(row * height);
        // The last row is not padded to the stride.
        for line in raw.chunks(stride).take(height) {
            pixels.extend_from_slice(line.get(..row).ok_or("a short row")?);
        }
        let height = u32::try_from(height).map_err(|_| "too tall")?;
        // gdk-pixbuf's RGBA is unpremultiplied.
        Ok(ImageData::rgba(width, height, pixels, false)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 BMP (24-bit, bottom-up), all red.
    fn bmp() -> Vec<u8> {
        let row = 4 * 3;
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
            out.extend_from_slice(&[0, 0, 255]);
        }
        out
    }

    #[test]
    fn pixbuf_decodes_and_downscales() {
        let image = PixbufDecoder.decode(&bmp(), Some((2, 2))).expect("decoded");
        assert_eq!((image.width(), image.height()), (2, 1));
        assert_eq!(&image.pixels()[..4], &[255, 0, 0, 255], "RGBA red");
        let whole = PixbufDecoder.decode(&bmp(), None).expect("decoded");
        assert_eq!((whole.width(), whole.height(), whole.pixels().len()), (4, 2, 32));
        assert!(PixbufDecoder.decode(b"not an image", None).is_err());
    }

    /// A PNG that declares `width`×`height` (RGBA) and holds no pixels: an
    /// empty data chunk (libpng reports the size when it reaches one) and
    /// the end.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let crc = |bytes: &[u8]| {
            let mut crc = 0xffff_ffff_u32;
            for byte in bytes {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            !crc
        };
        let mut chunk = b"IHDR".to_vec();
        chunk.extend_from_slice(&width.to_be_bytes());
        chunk.extend_from_slice(&height.to_be_bytes());
        chunk.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for chunk in [chunk, b"IDAT".to_vec(), b"IEND".to_vec()] {
            out.extend_from_slice(&u32::try_from(chunk.len() - 4).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(&chunk);
            out.extend_from_slice(&crc(&chunk).to_be_bytes());
        }
        out
    }

    #[test]
    fn pixbuf_reads_the_declared_size_without_decoding() {
        // L8-F2: a declared 100 000 × 100 000 is read, never allocated.
        assert_eq!(PixbufDecoder.dimensions(&bmp()), Some((4, 2)));
        assert_eq!(
            PixbufDecoder.dimensions(&png_header(100_000, 100_000)),
            Some((100_000, 100_000))
        );
        assert_eq!(PixbufDecoder.dimensions(b"not an image"), None);
    }

    #[test]
    fn pixbuf_refuses_a_huge_image_its_loader_would_decode_at_full_size() {
        // L8-F2: gdk-pixbuf's PNG loader decodes at the declared size and
        // only then scales, so the size is refused before it allocates.
        let error = PixbufDecoder.decode(&png_header(100_000, 100_000), Some((64, 64)));
        let error = error.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(error.contains("cannot scale while decoding"), "{error}");
    }

    /// A JPEG that declares `width`×`height` (three components) and holds no
    /// picture: libjpeg reports the size when it reaches the scan's header.
    fn jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = b"\xff\xd8\xff\xc0\x00\x11\x08".to_vec();
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(b"\x03\x01\x11\x00\x02\x11\x00\x03\x11\x00");
        out.extend_from_slice(b"\xff\xda\x00\x0c\x03\x01\x00\x02\x00\x03\x00\x00\x3f\x00\xff\xd9");
        out
    }

    // L6-F19: these loaders can scale, so whatever size was declared went
    // through; asked for no smaller size, they allocate the declared one.
    #[test]
    fn pixbuf_refuses_a_scalable_image_it_would_decode_at_a_huge_size() {
        // 20 million pixels: over the limit, and nothing if it is decoded.
        let jpeg = jpeg_header(5_000, 4_000);
        assert_eq!(PixbufDecoder.dimensions(&jpeg), Some((5_000, 4_000)));
        let svg = br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="5000" height="4000"><rect width="5000" height="4000" fill="#f00"/></svg>"##;
        // librsvg's loader is a package of its own; gdk-pixbuf has JPEG's.
        let reads_svg = gdk_pixbuf::Pixbuf::formats()
            .iter()
            .any(|format| format.name().is_some_and(|name| name == "svg"));
        let images = if reads_svg { vec![jpeg, svg.to_vec()] } else { vec![jpeg] };
        for image in images {
            for fit in [None, Some((8_192, 8_192))] {
                let error = PixbufDecoder.decode(&image, fit).err();
                let error = error.map(|error| error.to_string()).unwrap_or_default();
                assert!(error.contains("would be decoded at 5000x4000"), "{fit:?}: {error:?}");
            }
        }
        if reads_svg {
            // Scaled down while decoding, it is small, and still decoded.
            let small = PixbufDecoder.decode(svg, Some((50, 50))).expect("decoded");
            assert_eq!((small.width(), small.height()), (50, 40));
        }
        // So is a JPEG: refused, if at all, for the picture it does not hold.
        let error = PixbufDecoder.decode(&jpeg_header(5_000, 4_000), Some((50, 50)));
        let error = error.err().map(|error| error.to_string()).unwrap_or_default();
        assert!(!error.contains("would be decoded at"), "{error}");
    }

    #[test]
    fn a_large_picture_is_refused_before_pixbuf_keeps_it() {
        // L8-F2: libjpeg keeps all of a progressive JPEG, and glycin of each.
        rustnative_conformance::pictures::a_large_picture_is_refused_before_it_is_kept(
            |bytes| {
                // As the loader does, which glycin would answer with it all.
                PixbufDecoder.dimensions(bytes).ok_or("no size")?;
                let image = PixbufDecoder.decode(bytes, Some((256, 256)))?;
                Ok((image.width(), image.height()))
            },
            || rustnative_conformance::pictures::peak_memory().expect("Linux tells it"),
        );
        // In one scan too, and one whose header does not tell its size.
        let refused = |image: &[u8]| PixbufDecoder.decode(image, Some((50, 50))).unwrap_err();
        let error = refused(&jpeg_header(16_384, 4_097)).to_string();
        assert!(error.contains("16384x4097"), "{error}");
        let error = refused(&jpeg_header(16_384, 0)).to_string();
        assert!(error.contains("the header of the jpeg image cannot be read"), "{error}");
        assert_eq!(PixbufDecoder.dimensions(&jpeg_header(16_384, 0)), None);
    }

    #[test]
    fn pixbuf_refuses_a_format_not_known_to_report_its_size_first() {
        // L8-F2: a loader not on the list may allocate before it reports
        // the size, so its images are refused before any loader sees them.
        // A Windows animated cursor (gdk-pixbuf's `ani` loader).
        let mut ani = b"RIFF".to_vec();
        ani.extend_from_slice(&4_u32.to_le_bytes());
        ani.extend_from_slice(b"ACON");
        let error = PixbufDecoder.decode(&ani, Some((64, 64))).err();
        let error = error.map(|error| error.to_string()).unwrap_or_default();
        // A gdk-pixbuf built without that loader has none to refuse.
        let none =
            gdk_pixbuf::PixbufLoader::with_mime_type("application/x-navi-animation").is_err();
        let refusal =
            if none { "not an image gdk-pixbuf reads" } else { "not known to report its size" };
        assert!(error.contains(refusal), "{error}");
        assert_eq!(PixbufDecoder.dimensions(&ani), None);
    }

    // L6-F32
    #[test]
    fn without_upower_the_kernel_says_whether_a_battery_powers_the_machine() {
        let root = std::env::temp_dir().join(format!("rustnative-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            let directory = root.join(name);
            std::fs::create_dir_all(&directory).expect("a directory");
            for (file, text) in files {
                std::fs::write(directory.join(file), format!("{text}\n")).expect("a file");
            }
        };
        assert!(!discharging(&root), "no batteries at all");
        supply("AC", &[("type", "Mains")]);
        let mouse = [("type", "Battery"), ("scope", "Device"), ("status", "Discharging")];
        supply("hid", &mouse);
        assert!(!discharging(&root), "a mouse does not power the machine");
        supply("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
        assert!(discharging(&root));
        supply("BAT0", &[("status", "Charging")]);
        assert!(!discharging(&root));
        std::fs::remove_dir_all(&root).expect("cleaned up");
    }

    #[test]
    fn conditions_answer_without_failing() {
        let conditions = LinuxConditions;
        let _ = (conditions.network(), conditions.charging());
    }
}
