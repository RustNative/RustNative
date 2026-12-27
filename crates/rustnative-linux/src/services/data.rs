//! Linux answers to the data layer's host contracts (`PLAN.md` Milestone
//! 47): the device's power and network conditions for constrained
//! background work, and image decoding for the image loader.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gdk_pixbuf;
use gtk::gio;
use gtk::prelude::*;
use rustnative_core::ImageData;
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
/// SVG) decode at the declared size first, so an image declaring more than
/// [`ImageLoader::MAX_PIXELS`] is refused before it allocates (L8-F2).
/// JPEG scales by at most 1/8 while decoding, so it can briefly hold up to
/// 8192 × 8192 (four times `MAX_PIXELS`) whatever size was asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct PixbufDecoder;

/// The gdk-pixbuf loaders known to report the image's size (size-prepared)
/// before they allocate it: gdk-pixbuf's own incremental loaders, and
/// librsvg's. A format not listed is not decoded at all.
const SIZE_FIRST: [&str; 11] =
    ["png", "jpeg", "gif", "bmp", "tiff", "ico", "tga", "pnm", "xpm", "xbm", "svg"];

/// The listed formats whose loader scales while decoding: SVG, and JPEG.
/// JPEG scales by at most 1/8 while decoding, so it can briefly hold up to
/// 8192 × 8192 (four times `MAX_PIXELS`) whatever size was asked for.
const SCALES_WHILE_DECODING: [&str; 2] = ["jpeg", "svg"];

/// What a loader declared: its size, and whether decoding was refused.
#[derive(Debug, Clone, Copy, Default)]
struct Declared {
    size: Option<(u32, u32)>,
    refused: bool,
}

/// Feeds `bytes` to a loader that decodes straight to `fit`. With `probe`,
/// it stops at the declared size; otherwise it refuses a declared size over
/// [`ImageLoader::MAX_PIXELS`] that its loader cannot scale while decoding.
/// Either way it stops by setting a zero size, before the loader allocates,
/// as `gdk_pixbuf_get_file_info` does.
fn load(
    bytes: &[u8],
    fit: Option<(u32, u32)>,
    probe: bool,
) -> (Result<gdk_pixbuf::Pixbuf, String>, Declared) {
    let declared = Rc::new(Cell::new(Declared::default()));
    let seen = Rc::clone(&declared);
    // The loader is chosen from the bytes before it is given any, so one
    // not known to report its size first never sees them.
    let (mime, _) = gio::content_type_guess(None::<&std::path::Path>, bytes);
    let Ok(loader) = gdk_pixbuf::PixbufLoader::with_mime_type(&mime) else {
        return (Err(format!("not an image gdk-pixbuf reads ({mime})")), Declared::default());
    };
    let name = loader.format().and_then(|format| format.name()).unwrap_or_default();
    if !SIZE_FIRST.contains(&name.as_str()) {
        // Closed with nothing written: nothing is decoded.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "closing a loader that was given no bytes; its error only says so"
        )]
        let _ = loader.close();
        return (
            Err(format!(
                "{name} images are not decoded: the loader is not known to report its size \
                 before it allocates"
            )),
            Declared::default(),
        );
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
            let scales = loader
                .format()
                .and_then(|format| format.name())
                .is_some_and(|name| SCALES_WHILE_DECODING.contains(&name.as_str()));
            let huge = u64::from(width) * u64::from(height) > ImageLoader::MAX_PIXELS;
            let refused = !probe && huge && !scales;
            seen.set(Declared { size: Some((width, height)), refused });
            if probe || refused {
                loader.set_size(0, 0);
                return;
            }
            let (out_width, out_height) = fitted(width, height, fit);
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
        .map_err(|error| error.to_string())
        .and_then(|()| loader.pixbuf().ok_or_else(|| "gdk-pixbuf decoded no image".to_owned()));
    (pixbuf, declared.get())
}

impl ImageDecoder for PixbufDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        load(bytes, None, true).1.size
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, String> {
        let (pixbuf, declared) = load(bytes, fit, false);
        if let (true, Some((width, height))) = (declared.refused, declared.size) {
            return Err(format!(
                "the image declares {width}x{height}, more than {} pixels, and its loader \
                 cannot scale while decoding",
                ImageLoader::MAX_PIXELS
            ));
        }
        let pixbuf = pixbuf?;
        let pixbuf = if pixbuf.has_alpha() {
            pixbuf
        } else {
            pixbuf.add_alpha(false, 0, 0, 0).map_err(|error| error.to_string())?
        };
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
        ImageData::rgba(width, height, pixels, false).map_err(|error| error.to_string())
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
        let error = error.err().unwrap_or_default();
        assert!(error.contains("cannot scale while decoding"), "{error}");
    }

    #[test]
    fn pixbuf_refuses_a_format_not_known_to_report_its_size_first() {
        // L8-F2: a loader not on the list may allocate before it reports
        // the size, so its images are refused before any loader sees them.
        // A Windows animated cursor (gdk-pixbuf's `ani` loader).
        let mut ani = b"RIFF".to_vec();
        ani.extend_from_slice(&4_u32.to_le_bytes());
        ani.extend_from_slice(b"ACON");
        let error = PixbufDecoder.decode(&ani, Some((64, 64))).err().unwrap_or_default();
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
