//! Responsive images (`C42-1`): an image node on a server-rendered page is
//! served as WebP files at the widths a screen needs, chosen by the browser
//! through `srcset` and `sizes`, with its intrinsic size reserved (no layout
//! shift), loaded lazily unless it is the page's first image, which is
//! fetched first instead (it is likely the largest content paint).
//!
//! ```
//! use rustnative_core::ImageData;
//! use rustnative_web::image::{ImageStore, variants};
//!
//! let image = ImageData::rgba(800, 400, vec![200; 800 * 400 * 4], false).unwrap();
//! let widths: Vec<u32> = variants(&image).iter().map(|variant| variant.width).collect();
//! assert_eq!(widths, [200, 400, 800]);
//! let store = ImageStore::new();
//! let file = store.add(&image, "/_rn/").and_then(|files| {
//!     assert!(files.src.ends_with("-800.webp") && files.srcset.contains(" 400w"));
//!     store.get(files.src.strip_prefix("/_rn/")?)
//! });
//! assert!(file.is_some_and(|webp| webp.starts_with(b"RIFF")));
//! ```

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rustnative_core::ImageData;

/// An image this small is inlined as it always was: a request would cost
/// more than its bytes.
pub const INLINE_PIXELS: u32 = 64 * 64;

/// One width of an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// Its width, in pixels.
    pub width: u32,
    /// Its height, in pixels.
    pub height: u32,
    /// The image at that width, as WebP (lossless).
    pub webp: Vec<u8>,
}

/// `image` at its own width and at half and a quarter of it (down to 160
/// pixels), each as WebP.
#[must_use]
pub fn variants(image: &ImageData) -> Vec<Variant> {
    let mut widths = vec![image.width()];
    let mut width = image.width() / 2;
    while width >= 160 {
        widths.push(width);
        width /= 2;
    }
    widths.sort_unstable();
    widths
        .into_iter()
        .filter_map(|width| {
            let resized = resize(image, width)?;
            Some(Variant { width, height: resized.height(), webp: webp(&resized)? })
        })
        .collect()
}

/// `image` scaled to `width` (box filter: each pixel the average of what it
/// covers), keeping its aspect ratio.
#[must_use]
pub fn resize(image: &ImageData, width: u32) -> Option<ImageData> {
    let (source_width, source_height) = (image.width(), image.height());
    if width == 0 || width > source_width {
        return None;
    }
    if width == source_width {
        return Some(image.clone());
    }
    let height = (u64::from(source_height) * u64::from(width) / u64::from(source_width)).max(1);
    let height = u32::try_from(height).ok()?;
    let pixels = image.pixels();
    // The source's pixels that pixel `at` of `to` covers, of `from`: as
    // `u64`, for a product of two sides does not fit a `u32` (`L7-F10`).
    let covered = |at: u32, from: u32, to: u32| {
        let edge = |at: u64| at * u64::from(from) / u64::from(to);
        let start = edge(u64::from(at));
        start..edge(u64::from(at) + 1).max(start + 1).min(u64::from(from))
    };
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for source_y in covered(y, source_height, height) {
                for source_x in covered(x, source_width, width) {
                    let at = (source_y * u64::from(source_width) + source_x) * 4;
                    let at = usize::try_from(at).unwrap_or(usize::MAX - 3);
                    for (channel, total) in sum.iter_mut().enumerate() {
                        *total += u64::from(pixels.get(at + channel).copied().unwrap_or(0));
                    }
                    count += 1;
                }
            }
            for total in sum {
                out.push(u8::try_from(total / count.max(1)).unwrap_or(u8::MAX));
            }
        }
    }
    ImageData::rgba(width, height, out, image.is_premultiplied()).ok()
}

/// `image` as a lossless WebP file (straight alpha).
#[must_use]
pub fn webp(image: &ImageData) -> Option<Vec<u8>> {
    let straight: Vec<u8> = if image.is_premultiplied() {
        image
            .pixels()
            .chunks(4)
            .flat_map(|pixel| {
                let alpha = pixel.get(3).copied().unwrap_or(255);
                let unmultiply = |channel: u8| {
                    if alpha == 0 {
                        0
                    } else {
                        u8::try_from(u16::from(channel) * 255 / u16::from(alpha)).unwrap_or(255)
                    }
                };
                [unmultiply(pixel[0]), unmultiply(pixel[1]), unmultiply(pixel[2]), alpha]
            })
            .collect()
    } else {
        image.pixels().to_vec()
    };
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out)
        .encode(&straight, image.width(), image.height(), image_webp::ColorType::Rgba8)
        .ok()?;
    Some(out)
}

/// The bytes of image files a store keeps unless told otherwise
/// ([`ImageStore::with_limit`]).
pub const STORE_BYTES: usize = 256 * 1024 * 1024;

/// The image files renders made, by address, for the server (or an
/// export) to serve: at most a number of bytes of them, past which the
/// images used longest ago are dropped, until a page renders them again
/// (`L7-F13`). One that something still names ([`ImageFiles`]) is not
/// dropped.
///
/// An image is named by the SHA-256 of its size and pixels, so an address
/// is one image's in every process and for ever, whatever other images a
/// person sends.
///
/// Its lock is never held while an image is encoded: a render waits only for
/// one that is encoding the same image.
///
/// Migration (2026-12): [`Self::add`] takes the address the framework's
/// assets are served under (`PageContext::assets`) and answers
/// [`ImageFiles`], and [`Self::get`] takes a file's name below that address,
/// so an application mounted under a prefix has its images there. The
/// addresses themselves changed, once: one published before is not served
/// any more (`404`), except from the caches that have it, which were told it
/// never changes. A page rendered now names the new ones.
#[derive(Debug)]
pub struct ImageStore {
    limit: usize,
    stored: Mutex<Stored>,
}

/// An image's variants, once they are encoded.
type Files = Arc<OnceLock<Vec<Variant>>>;

/// An image's files in an [`ImageStore`], which keeps them while this
/// lives: whatever names an image it will show again holds this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFiles {
    /// The largest variant's address.
    pub src: String,
    /// Every variant, as `srcset` lists them.
    pub srcset: String,
    /// Its name in the store.
    name: String,
    files: Files,
}

/// The bytes of the images `files` name, each image once: what they keep in
/// an [`ImageStore`].
pub fn bytes_held<'a>(files: impl IntoIterator<Item = &'a ImageFiles>) -> usize {
    let images: BTreeMap<&str, &ImageFiles> =
        files.into_iter().map(|image| (image.name.as_str(), image)).collect();
    images
        .values()
        .filter_map(|image| image.files.get())
        .flatten()
        .map(|variant| variant.webp.len())
        .sum()
}

#[derive(Debug, Default)]
struct Stored {
    /// By name, without the width.
    images: BTreeMap<String, StoredImage>,
    bytes: usize,
    clock: u64,
}

#[derive(Debug, Default)]
struct StoredImage {
    files: Files,
    /// What is counted in [`Stored::bytes`] for it, once it is encoded.
    bytes: usize,
    used: u64,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::with_limit(STORE_BYTES)
    }
}

impl ImageStore {
    /// An empty store of at most [`STORE_BYTES`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store that keeps at most `bytes` of files, and past that
    /// only those something holds: the pages being rendered, and prerendered
    /// shells, of which the server keeps no more than hold `bytes`. A
    /// browser asks for a page's images after the page is sent, so give it a
    /// multiple of what the pages shown at one time show, shells included.
    #[must_use]
    pub fn with_limit(bytes: usize) -> Self {
        Self { limit: bytes, stored: Mutex::default() }
    }

    fn stored(&self) -> MutexGuard<'_, Stored> {
        self.stored.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The most bytes of files it keeps that nothing holds.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// Notes that a page with `files` was sent again, whose browser is about
    /// to ask for them: they are no longer the ones used longest ago.
    pub fn mark_used(&self, files: &[ImageFiles]) {
        let mut stored = self.stored();
        let used = stored.tick();
        for file in files {
            if let Some(image) = stored.images.get_mut(&file.name) {
                image.used = used;
            }
        }
    }

    /// Stores `image`'s variants (once per image: they are named by its
    /// contents' hash), with addresses below `assets` (`/_rn/`). `None` if
    /// it cannot be a file: no size of it fits WebP's 16,384 pixels a side,
    /// or it alone is over the store's limit.
    pub fn add(&self, image: &ImageData, assets: &str) -> Option<ImageFiles> {
        self.add_encoded(image, assets, variants)
    }

    fn add_encoded(
        &self,
        image: &ImageData,
        assets: &str,
        encode: impl FnOnce(&ImageData) -> Vec<Variant>,
    ) -> Option<ImageFiles> {
        let name = crate::hash::sha256(&[
            &image.width().to_le_bytes(),
            &image.height().to_le_bytes(),
            &[u8::from(image.is_premultiplied())],
            image.pixels(),
        ]);
        let files = self.stored().slot(&name);
        let variants = files.get_or_init(|| encode(image));
        if !self.stored().encoded(&name, variants, self.limit) {
            return None;
        }
        let address = |width: u32| format!("{assets}img/{name}-{width}.webp");
        let srcset: Vec<String> = variants
            .iter()
            .map(|variant| format!("{} {}w", address(variant.width), variant.width))
            .collect();
        let (src, srcset) = (address(variants.last()?.width), srcset.join(", "));
        Some(ImageFiles { src, srcset, name, files })
    }

    /// The file at `path`: its address below the `assets` it was added
    /// under (`img/….webp`).
    #[must_use]
    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        let (name, width) = path.strip_prefix("img/")?.strip_suffix(".webp")?.rsplit_once('-')?;
        let width: u32 = width.parse().ok()?;
        let files = {
            let mut stored = self.stored();
            let used = stored.tick();
            let image = stored.images.get_mut(name)?;
            image.used = used;
            Arc::clone(&image.files)
        };
        let variant = files.get()?.iter().find(|variant| variant.width == width)?;
        Some(variant.webp.clone())
    }

    /// Every file, by its address below the `assets` it was added under.
    #[must_use]
    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        self.stored()
            .images
            .iter()
            .flat_map(|(name, image)| {
                image.files.get().into_iter().flatten().map(move |variant| {
                    (format!("img/{name}-{}.webp", variant.width), variant.webp.clone())
                })
            })
            .collect()
    }
}

impl Stored {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The files of the image `name`, to encode if they are not yet.
    fn slot(&mut self, name: &str) -> Files {
        Arc::clone(&self.images.entry(name.to_owned()).or_default().files)
    }

    /// Counts the image `name`, encoded as `variants`, and makes room for
    /// it. Whether `name` is stored: one with no variant, or over the limit
    /// by itself, is not.
    fn encoded(&mut self, name: &str, variants: &[Variant], limit: usize) -> bool {
        let used = self.tick();
        let bytes: usize = variants.iter().map(|variant| variant.webp.len()).sum();
        if bytes == 0 || bytes > limit {
            self.images.remove(name);
            return false;
        }
        let Some(image) = self.images.get_mut(name) else { return false };
        self.bytes = self.bytes - image.bytes + bytes;
        image.bytes = bytes;
        image.used = used;
        self.trim(limit);
        true
    }

    /// Drops the images used longest ago that nothing holds, while there are
    /// more than `limit` bytes.
    fn trim(&mut self, limit: usize) {
        while self.bytes > limit {
            // One still being encoded is held by who encodes it.
            let oldest = self
                .images
                .iter()
                .filter(|(_, image)| Arc::strong_count(&image.files) == 1)
                .min_by_key(|(_, image)| image.used)
                .map(|(name, _)| name.clone());
            let Some(image) = oldest.and_then(|oldest| self.images.remove(&oldest)) else { break };
            self.bytes -= image.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]
    use super::*;

    fn image(width: u32, height: u32, fill: u8) -> ImageData {
        let length = usize::try_from(width).unwrap() * usize::try_from(height).unwrap() * 4;
        ImageData::rgba(width, height, vec![fill; length], false).unwrap()
    }

    // L7-F10
    #[test]
    fn an_image_too_long_for_32_bit_products_is_resized() {
        // 70,000 × 1 halved: `(x + 1) * 70,000` passes 2^32.
        let mut pixels = vec![0; 70_000 * 4];
        for pixel in pixels.chunks_mut(4).skip(69_998) {
            pixel.copy_from_slice(&[9, 9, 9, 255]);
        }
        let wide = ImageData::rgba(70_000, 1, pixels, false).unwrap();
        let halved = resize(&wide, 69_999).unwrap();
        assert_eq!((halved.width(), halved.height()), (69_999, 1));
        assert_eq!(halved.pixels()[69_998 * 4..], [9, 9, 9, 255]);
        assert_eq!(halved.pixels()[..4], [0, 0, 0, 0]);
    }

    // L7-F13
    #[test]
    fn a_store_drops_the_images_used_longest_ago_past_its_limit() {
        let one = ImageStore::new();
        one.add(&image(100, 100, 1), "/_rn/");
        let each: usize = one.files().values().map(Vec::len).sum();
        let store = ImageStore::with_limit(each * 3 + each / 2);
        let path = |address: &str| address.strip_prefix("/app/_rn/").unwrap().to_owned();
        let addresses: Vec<String> = (1..=3)
            .map(|fill| path(&store.add(&image(100, 100, fill), "/app/_rn/").unwrap().src))
            .collect();
        // The first is asked for again, so the second is the oldest.
        assert!(store.get(&addresses[0]).is_some());
        store.add(&image(100, 100, 4), "/app/_rn/");
        assert!(store.get(&addresses[0]).is_some());
        assert!(store.get(&addresses[1]).is_none());
        for fill in 5..60 {
            store.add(&image(100, 100, fill), "/app/_rn/");
        }
        let kept: usize = store.files().values().map(Vec::len).sum();
        assert!(kept <= each * 3 + each / 2, "{kept}");
        // What was dropped is made again when a page shows it.
        assert_eq!(path(&store.add(&image(100, 100, 2), "/app/_rn/").unwrap().src), addresses[1]);
        assert!(store.get(&addresses[1]).is_some());
    }

    // L7-F13
    #[test]
    fn an_image_something_names_is_not_dropped() {
        let one = ImageStore::new();
        one.add(&image(100, 100, 1), "/_rn/");
        let each: usize = one.files().values().map(Vec::len).sum();
        let store = ImageStore::with_limit(each * 2 + each / 2);
        let held = store.add(&image(100, 100, 1), "/_rn/").unwrap();
        let path = held.src.strip_prefix("/_rn/").unwrap().to_owned();
        let fill = || {
            for fill in 2..20 {
                store.add(&image(100, 100, fill), "/_rn/");
            }
        };
        fill();
        assert!(store.get(&path).is_some(), "held");
        drop(held);
        fill();
        assert!(store.get(&path).is_none(), "held by nothing");
        // What is held may pass the bound; an image held twice counts once.
        let more: Vec<_> =
            (1..=3).map(|fill| store.add(&image(100, 100, fill), "/_rn/").unwrap()).collect();
        let again = store.add(&image(100, 100, 1), "/_rn/").unwrap();
        assert_eq!(bytes_held(more.iter().chain([&again])), bytes_held(&more));
        assert!(bytes_held(&more) > store.limit());
        let name = |held: &str| held.strip_prefix("/_rn/").unwrap().to_owned();
        assert!(more.iter().all(|held| store.get(&name(&held.src)).is_some()));
        // One that alone passes it is no file: the page has it inline.
        assert_eq!(ImageStore::with_limit(each - 1).add(&image(100, 100, 1), "/_rn/"), None);
    }

    // L7-F13
    #[test]
    fn an_images_address_is_its_own_whatever_came_before_it() {
        let (first, second) = (ImageStore::new(), ImageStore::new());
        let images = [image(200, 100, 7), image(100, 200, 7), image(200, 100, 8)];
        let address = |store: &ImageStore, image| {
            let files = store.add(image, "/_rn/").unwrap();
            files.src.rsplit_once('-').unwrap().0.to_owned()
        };
        let there: Vec<_> = images.iter().map(|image| address(&first, image)).collect();
        let back: Vec<_> = images.iter().rev().map(|image| address(&second, image)).collect();
        assert!(there.iter().eq(back.iter().rev()));
        assert!(there[0] != there[1] && there[1] != there[2] && there[0] != there[2]);
        // Of its width, its height, whether its alpha is multiplied in, and
        // its pixels.
        let mut bytes = [200_u32.to_le_bytes(), 100_u32.to_le_bytes()].concat();
        bytes.push(0);
        bytes.extend(images[0].pixels());
        assert_eq!(there[0], format!("/_rn/img/{}", crate::hash::sha256(&[&bytes])));
    }

    // L7-F13
    #[test]
    fn an_image_being_encoded_does_not_hold_up_another() {
        let store = ImageStore::new();
        let slow = store.add_encoded(&image(100, 100, 1), "/_rn/", |slow| {
            assert!(store.stored.try_lock().is_ok(), "locked while an image is encoded");
            assert!(store.add(&image(100, 100, 2), "/_rn/").unwrap().srcset.ends_with("100w"));
            variants(slow)
        });
        assert!(slow.is_some());
    }
}
