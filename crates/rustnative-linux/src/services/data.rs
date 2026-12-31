//! Linux answers to the data layer's host contracts (`PLAN.md` Milestone
//! 47): the device's power and network conditions for constrained
//! background work, and image decoding for the image loader.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gdk_pixbuf;
use gtk::gio;
use gtk::prelude::*;
use rustnative_core::{AppError, ImageData, ServiceError};
use rustnative_data::{Conditions, ImageDecoder, ImageLoader, fitted};

use crate::desktop::picture::{Header, embedded, header, orientation, pixels};

/// The device's conditions: the network from GIO's network monitor
/// (NetworkManager's view where it runs), and external power from UPower.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxConditions;

impl Conditions for LinuxConditions {
    fn network(&self) -> Result<bool, ServiceError> {
        Ok(gio::NetworkMonitor::default().is_network_available())
    }

    fn charging(&self) -> Result<bool, ServiceError> {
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
            .and_then(|value| value.get::<bool>());
        let on_battery = match on_battery {
            Some(on_battery) => on_battery,
            None => discharging(std::path::Path::new("/sys/class/power_supply"))?,
        };
        Ok(!on_battery)
    }
}

/// Whether a battery that powers the machine is discharging, by the kernel's
/// list of power supplies in `directory`: a machine without the list has none.
fn discharging(directory: &std::path::Path) -> Result<bool, ServiceError> {
    let supplies = match std::fs::read_dir(directory) {
        Ok(supplies) => supplies,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            let what = format!("list {}: {error}", directory.display());
            return Err(ServiceError::new(what).with_source(error));
        }
    };
    Ok(supplies.filter_map(Result::ok).any(|supply| {
        let says = |file: &str, what: &str| {
            std::fs::read_to_string(supply.path().join(file)).is_ok_and(|text| text.trim() == what)
        };
        // A mouse's or a headset's battery has the scope `Device`.
        says("type", "Battery") && !says("scope", "Device") && says("status", "Discharging")
    }))
}

/// Decodes PNG, JPEG, GIF, BMP, TIFF, ICO and SVG images with gdk-pixbuf's
/// loaders, scaling down while decoding where the loader can. An image of any
/// other format is refused, and so is one whose header cannot be read for sure
/// (a TIFF of more than 64 bits for a pixel counts as one, and an SVG in which
/// a picture is of none of these formats).
///
/// How large an image is, is read here, before any loader has it (L8-F2). A
/// newer gdk-pixbuf leaves the decoding to glycin, in a process of its own
/// (seen with 2.44.5 on Ubuntu), and there every loader decodes the whole image
/// before it says its size, and nothing stops it.
///
/// - A loader that cannot scale while decoding (all but JPEG's and SVG's)
///   decodes at the declared size, whatever `fit` is; of a GIF each frame at
///   its own. The other two decode for the size `fit` leaves, which without one
///   is the declared size: SVG at that size exactly, JPEG at the smallest of 1,
///   1/2, 1/4 and 1/8 of its own that is not below it. Where that is more than
///   [`ImageLoader::MAX_PIXELS`], the image is refused (L6-F19).
/// - A JPEG may be kept whole before it is scaled, so it may declare no more
///   than [`ImageLoader::MAX_WHOLE_PIXELS`].
/// - A photo is turned as its camera was held, in memory of its own for as long
///   as that takes: no more than the picture itself has.
/// - A picture in an SVG (a `data:` address in `image` or `feImage`) is decoded
///   at its own size, so all of them together may declare no more than that
///   either. Nothing outside an SVG is loaded.
#[derive(Debug, Clone, Copy, Default)]
pub struct PixbufDecoder;

/// The formats that are decoded, by gdk-pixbuf's names: those whose size is read
/// before a loader has the image.
const DECODED: [&str; 7] = ["png", "jpeg", "gif", "bmp", "tiff", "ico", "svg"];

/// The formats whose loader scales while decoding: SVG, and JPEG.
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
    (pixels(decoded) > ImageLoader::MAX_PIXELS).then_some(decoded)
}

/// Feeds `bytes` to a loader that decodes straight to `fit`. With `probe`,
/// it stops at the declared size; otherwise it refuses to decode at more than
/// [`ImageLoader::MAX_PIXELS`]: the size the loader decodes at, which is
/// `fit`'s only where it scales while decoding.
/// All but an SVG are judged by their header, before a loader has them. An SVG
/// is by the size its loader tells before it draws.
fn load(
    bytes: &[u8],
    fit: Option<(u32, u32)>,
    probe: bool,
) -> (Result<gdk_pixbuf::Pixbuf, AppError>, Declared) {
    let declared = Rc::new(Cell::new(Declared::default()));
    let seen = Rc::clone(&declared);
    // The loader is chosen from the bytes before it is given any.
    let (mime, _) = gio::content_type_guess(None::<&std::path::Path>, bytes);
    let Ok(loader) = gdk_pixbuf::PixbufLoader::with_mime_type(&mime) else {
        return (
            Err(format!("not an image gdk-pixbuf reads ({mime}): use a PNG or a JPEG instead")
                .into()),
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
    if !DECODED.contains(&name.as_str()) {
        let why = format!("{name} images are not decoded on Linux: use a PNG or a JPEG instead");
        return unread(why, Declared::default());
    }
    let limit = ImageLoader::MAX_WHOLE_PIXELS;
    if name == "svg" {
        let why = match embedded(bytes) {
            None => "the svg image cannot be read, or a picture in it".to_owned(),
            // librsvg decodes each at its own size, whatever is shown of it.
            Some(sum) if sum > limit => format!(
                "the pictures in the svg image have {sum} pixels together, more than the {limit} \
                 that may be kept while it is decoded"
            ),
            Some(_) => String::new(),
        };
        if !why.is_empty() {
            return unread(why, Declared::default());
        }
    } else {
        let Some(Header { size, held }) = header(&name, bytes) else {
            let why = format!("the header of the {name} image cannot be read");
            return unread(why, Declared::default());
        };
        let refused = too_large(&name, held, fit).filter(|_| !probe);
        if probe || refused.is_some() {
            return unread("not decoded".to_owned(), Declared { size: Some(size), refused });
        }
        if name == "jpeg" && pixels(size) > limit {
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
                // Not 0, by which gdk-pixbuf's own loaders stop: glycin draws
                // it whole for that, and took 2.7 GiB for 20000 x 20000.
                loader.set_size(1, 1);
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

/// `(width, height)` of a photo that is stored so once it is turned by
/// `orientation`, and the other way round.
fn turned((width, height): (u32, u32), orientation: u16) -> (u32, u32) {
    if orientation < 5 { (width, height) } else { (height, width) }
}

impl ImageDecoder for PixbufDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        load(bytes, None, true).1.size.map(|size| turned(size, orientation(bytes)))
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let orientation = orientation(bytes);
        // The loader has it as it is stored.
        let fit = fit.map(|fit| turned(fit, orientation));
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
        let mut pixbuf = pixbuf?;
        if orientation != 1 {
            pixbuf = pixbuf.apply_embedded_orientation().ok_or("no memory to turn the photo")?;
        }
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
    use std::fmt::Write as _;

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
    fn pixbuf_shows_a_photo_as_it_was_held() {
        rustnative_conformance::pictures::a_photo_is_shown_as_it_was_held(
            |bytes| PixbufDecoder.dimensions(bytes),
            |bytes, fit| PixbufDecoder.decode(bytes, fit),
        );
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
        // L8-F2: glycin has all of an image before it reports a size, so one
        // whose size is not read here is refused before any loader sees it.
        // A Windows animated cursor (gdk-pixbuf's `ani` loader).
        let mut ani = b"RIFF".to_vec();
        ani.extend_from_slice(&4_u32.to_le_bytes());
        ani.extend_from_slice(b"ACON");
        let error = PixbufDecoder.decode(&ani, Some((64, 64))).err();
        let error = error.map(|error| error.to_string()).unwrap_or_default();
        // A gdk-pixbuf built without that loader has none to refuse.
        let none =
            gdk_pixbuf::PixbufLoader::with_mime_type("application/x-navi-animation").is_err();
        let refusal = if none {
            "not an image gdk-pixbuf reads"
        } else {
            "images are not decoded on Linux: use a PNG"
        };
        assert!(error.contains(refusal), "{error}");
        assert_eq!(PixbufDecoder.dimensions(&ani), None);
    }

    // L8-F2: glycin took 326 MiB for such a GIF, and 724 for such an SVG.
    #[test]
    fn a_large_picture_in_a_small_one_is_refused_before_a_loader_has_it() {
        let refused = |image: &[u8]| {
            let error = PixbufDecoder.decode(image, Some((50, 50))).err();
            error.map(|error| error.to_string()).unwrap_or_default()
        };
        let refused_whole = |image: &[u8]| {
            PixbufDecoder
                .decode(image, None)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
        };
        // One frame of 8192 x 8192, which holds one pixel, on a screen of 16.
        let gif = b"GIF89a\x10\0\x10\0\x80\0\0\0\0\0\xff\xff\xff\
            \x2c\0\0\0\0\0\x20\0\x20\0\x02\x02\x44\x01\0\x3b";
        let error = refused(gif);
        assert!(error.contains("16x16 and would be decoded at 8192x8192"), "{error}");
        assert_eq!(PixbufDecoder.dimensions(gif), Some((16, 16)));

        let image = |width, height| {
            let mut image = r#"<image width="9" height="9" href="data:image/jpeg,"#.to_owned();
            for byte in jpeg_header(width, height) {
                write!(image, "%{byte:02x}").expect("written");
            }
            image + r#""/>"#
        };
        let svg = |images: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9">{images}</svg>"#
            )
        };
        // librsvg's loader is a package of its own.
        let reads_svg = gdk_pixbuf::Pixbuf::formats()
            .iter()
            .any(|format| format.name().is_some_and(|name| name == "svg"));
        if reads_svg {
            let error = refused(svg(&image(8_192, 4_097).repeat(2)).as_bytes());
            assert!(error.contains("67125248 pixels together"), "{error}");
            let error = refused(svg(r#"<image href="data:image/png,%89PNG"/>"#).as_bytes());
            assert!(error.contains("cannot be read, or a picture in it"), "{error}");
            let small = PixbufDecoder.decode(svg("<rect/>").as_bytes(), None).expect("decoded");
            assert_eq!((small.width(), small.height()), (9, 9));
            // Only asked for its size, it is not drawn: that took 2.7 GiB.
            let huge = svg("<rect/>").replace("\"9\"", "\"20000\"");
            assert_eq!(PixbufDecoder.dimensions(huge.as_bytes()), Some((20_000, 20_000)));
            assert!(refused_whole(huge.as_bytes()).contains("20000x20000"));
        }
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
        assert!(!discharging(&root).expect("listed"), "no batteries at all");
        supply("AC", &[("type", "Mains")]);
        let mouse = [("type", "Battery"), ("scope", "Device"), ("status", "Discharging")];
        supply("hid", &mouse);
        assert!(!discharging(&root).expect("listed"), "a mouse does not power the machine");
        supply("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
        assert!(discharging(&root).expect("listed"));
        supply("BAT0", &[("status", "Charging")]);
        assert!(!discharging(&root).expect("listed"));
        std::fs::remove_dir_all(&root).expect("cleaned up");
    }

    #[test]
    fn conditions_answer_without_failing() {
        let conditions = LinuxConditions;
        let _ = (conditions.network(), conditions.charging());
    }
}
