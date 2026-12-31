//! Image loading (`PLAN.md` Milestone 47): fetch, decode, downscale, cache
//! in memory and on disk, and cancel when no component shows the image any
//! more.
//!
//! An image is a query (keyed by its URL and target size), so it inherits
//! the query layer's behaviour: requests for the same image are
//! deduplicated, a decoded image stays in memory for its retention time
//! after the last component showing it goes, and a load nobody waits for
//! any more is cancelled. On top of that, fetched bytes are kept on disk
//! so a later run decodes without fetching.
//!
//! Both caches are bounded in bytes ([`ImageLoader::memory_budget`],
//! [`ImageLoader::disk_budget`]), and no image is decoded larger than
//! [`ImageLoader::MAX_SIDE`] on either side or past [`ImageLoader::MAX_PIXELS`]
//! in all. The limit is in the size each decoder is asked for, and the
//! decoders keep to it before they allocate: they scale or subsample while
//! decoding, or refuse an image that declares more (see [`ImageDecoder`]).
//! A disk entry records the URL it was fetched from and the owner it was
//! fetched for ([`QueryClient::set_owner`]), and is only ever served for both;
//! one that cannot be read or decoded is fetched again. (Entries written
//! before that format are simply fetched again.)
//!
//! # Whose picture it is
//!
//! A picture may be one person's (`/me/avatar.png`), and its URL does not say
//! so. What one owner has fetched is therefore never shown to another, from
//! memory or from the disk, and naming another owner removes what the
//! previous one had in both. That holds for the client the loader was made
//! with: a client that is there for images alone has to be told the owner too.
//! While no owner is named, images belong to nobody in particular, and the
//! first one named does not take them over from the disk: an application with
//! accounts names the owner before it shows a picture that is theirs, and one
//! without accounts never names one and keeps its cache.
//!
//! An answer marked `Cache-Control: no-store` is not written to the disk. It is
//! in memory while it is shown, and for the retention time after that. One
//! marked `private` is kept: the cache is one person's.
//!
//! Decoding is the host's: `rustnative_windows::WicDecoder` decodes PNG,
//! JPEG, GIF, BMP, and TIFF with the Windows Imaging Component and
//! downscales while decoding. [`PortableDecoder`] decodes binary PPM, for
//! tests and headless runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use rustnative_core::services::origin;
use rustnative_core::{AppError, ComponentContext, HttpRequest, HttpService, ImageData};

use crate::http::no_store;
use crate::mutation::Owner;
use crate::query::{Query, QueryClient, QueryError, QueryKey, QueryState};

/// Turns encoded bytes into pixels.
///
/// A decoder keeps to the `fit` it is given before it allocates (L8-F2):
/// it scales while decoding, subsamples to within
/// [`ImageLoader::MAX_PIXELS`] ([`subsample`]), or refuses an image whose
/// declared size is over [`ImageLoader::MAX_PIXELS`] when it can only
/// decode at full size. [`PortableDecoder`] allocates the fitted size only;
/// `rustnative_android::BitmapDecoder` subsamples;
/// `rustnative_linux::PixbufDecoder` refuses formats whose loader is not
/// known to report its size first, and refuses an image it would decode at a
/// huge size: the declared one, or for SVG and JPEG the fitted one (JPEG
/// scales by at most 1/8 while decoding, so it can briefly hold up to
/// 8192 × 8192 (four times `MAX_PIXELS`) whatever size was asked for);
/// `rustnative_windows::WicDecoder` scales while it copies pixels (what a
/// WIC codec buffers inside is WIC's own).
pub trait ImageDecoder: Send + Sync {
    /// Decodes `bytes`, scaled down (never up, keeping the aspect ratio) to
    /// fit `fit` when given.
    ///
    /// # Errors
    ///
    /// The bytes are not an image this decoder reads.
    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError>;

    /// The width and height `bytes` declare, when the decoder can read them
    /// without decoding. The loader then sizes `fit` from the real image;
    /// without them it assumes the worst (a square of
    /// [`ImageLoader::MAX_PIXELS`]).
    fn dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
        None
    }
}

/// The size `width`×`height` scaled down to fit `fit`, keeping its aspect
/// ratio.
#[must_use]
pub fn fitted(width: u32, height: u32, fit: Option<(u32, u32)>) -> (u32, u32) {
    let Some((max_width, max_height)) = fit else { return (width, height) };
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(max_width) / f64::from(width),
        f64::from(max_height) / f64::from(height),
    );
    let scaled = |value: u32| {
        let scaled = (f64::from(value) * scale).round();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "in range: `scale` is below 1 and `value` is a `u32`"
        )]
        let scaled = scaled as u32;
        scaled.max(1)
    };
    (scaled(width), scaled(height))
}

/// The power-of-two subsampling for decoding a `width`×`height` image
/// toward `target` (its fitted size), for a decoder that subsamples while
/// decoding (Android's `inSampleSize`): the largest that keeps both sides
/// at least the target's, raised until the subsampled image (sides rounded
/// up) is within `max_pixels`.
#[must_use]
pub fn subsample(width: u32, height: u32, target: (u32, u32), max_pixels: u64) -> u32 {
    const LARGEST: u32 = 1 << 30;
    let mut sample = 1_u32;
    while sample < LARGEST && width / (sample * 2) >= target.0 && height / (sample * 2) >= target.1
    {
        sample *= 2;
    }
    let pixels =
        |sample: u32| u64::from(width.div_ceil(sample)) * u64::from(height.div_ceil(sample));
    while sample < LARGEST && pixels(sample) > max_pixels {
        sample *= 2;
    }
    sample
}

/// Decodes binary PPM (`P6`, 8-bit), downscaling by nearest neighbour.
#[derive(Debug, Clone, Copy, Default)]
pub struct PortableDecoder;

/// A PPM's width, height, and where its pixels start.
fn ppm_header(bytes: &[u8]) -> Result<(u32, u32, usize), AppError> {
    let mut fields = Vec::new();
    let mut at = 0;
    while fields.len() < 4 {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let start = at;
        while bytes.get(at).is_some_and(|byte| !byte.is_ascii_whitespace()) {
            at += 1;
        }
        if start == at {
            return Err("not a PPM image".into());
        }
        fields.push(String::from_utf8_lossy(&bytes[start..at]).into_owned());
    }
    at += 1; // the single whitespace byte before the pixels
    let number = |field: &str| field.parse::<u32>().map_err(|_| AppError::from("a bad PPM header"));
    if fields[0] != "P6" || number(&fields[3])? != 255 {
        return Err("only 8-bit binary PPM is supported".into());
    }
    Ok((number(&fields[1])?, number(&fields[2])?, at))
}

impl ImageDecoder for PortableDecoder {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        ppm_header(bytes).ok().map(|(width, height, _)| (width, height))
    }

    fn decode(&self, bytes: &[u8], fit: Option<(u32, u32)>) -> Result<ImageData, AppError> {
        let (width, height, at) = ppm_header(bytes)?;
        let pixels = bytes.get(at..).ok_or("a truncated PPM image")?;
        let index = |x: u32, y: u32| {
            usize::try_from(u64::from(y) * u64::from(width) + u64::from(x)).unwrap_or(usize::MAX)
        };
        if pixels.len() < index(0, height).saturating_mul(3) {
            return Err("a truncated PPM image".into());
        }
        let (out_width, out_height) = fitted(width, height, fit);
        let mut rgba = Vec::with_capacity(
            usize::try_from(u64::from(out_width) * u64::from(out_height) * 4).unwrap_or(0),
        );
        for y in 0..out_height {
            let source_y = u32::try_from(u64::from(y) * u64::from(height) / u64::from(out_height))
                .unwrap_or(0);
            for x in 0..out_width {
                let source_x =
                    u32::try_from(u64::from(x) * u64::from(width) / u64::from(out_width))
                        .unwrap_or(0);
                let at = index(source_x, source_y) * 3;
                rgba.extend_from_slice(&pixels[at..at + 3]);
                rgba.push(255);
            }
        }
        Ok(ImageData::rgba(out_width, out_height, rgba, false)?)
    }
}

/// A stable 64-bit FNV-1a hash — the disk cache's file names, which must
/// be the same in every run and every build. Names may collide: an entry
/// also records its URL and owner, and is served for those only (L8-F3).
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `owner` in an entry's name and record: another text for each.
fn owner_text(owner: &Owner) -> String {
    match owner {
        Owner::Unknown => String::new(),
        Owner::SignedOut => "-".to_owned(),
        Owner::Principal(name) => format!("={name}"),
    }
}

/// The disk cache of a loader, which its client can reach too.
#[derive(Debug, Clone)]
pub(crate) struct Disk {
    directory: PathBuf,
    /// How often entries were removed for their owner. One that was being
    /// fetched meanwhile, on another thread, is not left behind.
    removals: Arc<AtomicU64>,
}

impl Disk {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self { directory, removals: Arc::default() }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// Where the image of `url` is kept that `owner` fetched.
    fn entry(&self, owner: &Owner, url: &str) -> Entry {
        let owner = owner_text(owner);
        Entry {
            file: self.directory.join(format!("{:016x}-{:016x}", fnv(&owner), fnv(url))),
            record: format!("{}:{owner}{url}", owner.len()),
            removals: Arc::clone(&self.removals),
            begun: self.removals.load(Ordering::SeqCst),
        }
    }

    /// Removes what `owner` fetched, or everything. With what nobody in
    /// particular fetched go the entries of a version that wrote no owner.
    pub(crate) fn remove(&self, owner: Option<&Owner>) {
        // Before the files are listed: see `Entry::write`.
        self.removals.fetch_add(1, Ordering::SeqCst);
        let whose = owner.map(|owner| format!("{:016x}-", fnv(&owner_text(owner))));
        let Ok(listing) = std::fs::read_dir(&self.directory) else { return };
        for entry in listing.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let theirs = whose.as_ref().is_none_or(|whose| {
                name.starts_with(whose) || (owner == Some(&Owner::Unknown) && !name.contains('-'))
            });
            if theirs && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                remove_entry(&entry.path());
            }
        }
    }
}

fn remove_entry(file: &Path) {
    if let Err(error) = std::fs::remove_file(file) {
        if error.kind() != std::io::ErrorKind::NotFound {
            rustnative_core::log::error(&format!(
                "rustnative-data: a cached image could not be removed: {}: {error}",
                file.display()
            ));
        }
    }
}

/// One image's place in the disk cache, for whoever fetches it now.
struct Entry {
    file: PathBuf,
    /// The owner, with its length before it, and the URL.
    record: String,
    removals: Arc<AtomicU64>,
    /// [`Disk::removals`] as this was made.
    begun: u64,
}

impl Entry {
    fn read(&self) -> Option<Vec<u8>> {
        read_entry(&self.file, &self.record)
    }

    fn write(&self, url: &str, bytes: &[u8], budget: u64) {
        write_entry(&self.file, url, &self.record, bytes, budget);
        // Removed for its owner meanwhile: either that saw this file, or this
        // sees that.
        if self.removals.load(Ordering::SeqCst) != self.begun {
            remove_entry(&self.file);
        }
    }
}

/// The start of a disk-cache entry: this, the record's length (`u32`, little
/// endian), the record ([`Entry`]), then the fetched bytes.
const ENTRY_MAGIC: &[u8] = b"RNIMG2\n";

/// The bytes cached in `file` for `record`, when it holds an entry for exactly
/// that. A hit counts as a use, for least-recently-used eviction.
fn read_entry(file: &Path, record: &str) -> Option<Vec<u8>> {
    let mut bytes = std::fs::read(file).ok()?;
    let rest = bytes.strip_prefix(ENTRY_MAGIC)?;
    let length = usize::try_from(u32::from_le_bytes(rest.get(..4)?.try_into().ok()?)).ok()?;
    if rest.get(4..)?.get(..length)? != record.as_bytes() {
        return None;
    }
    if let Ok(handle) = std::fs::File::options().write(true).open(file) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "touching the entry only refreshes its age for eviction; a stale age evicts it early, which is safe"
        )]
        let _ = handle.set_modified(SystemTime::now());
    }
    let start = ENTRY_MAGIC.len() + 4 + length;
    Some(bytes.split_off(start))
}

/// Writes `bytes` fetched from `url` to `file` as `record` (whole or not at
/// all, L8-F1), readable by its owner alone, then evicts the least recently
/// used entries of its directory until it holds at most `budget` bytes
/// (L8-F2).
fn write_entry(file: &Path, url: &str, record: &str, bytes: &[u8], budget: u64) {
    let Ok(length) = u32::try_from(record.len()) else { return };
    let mut entry = Vec::with_capacity(ENTRY_MAGIC.len() + 4 + record.len() + bytes.len());
    entry.extend_from_slice(ENTRY_MAGIC);
    entry.extend_from_slice(&length.to_le_bytes());
    entry.extend_from_slice(record.as_bytes());
    entry.extend_from_slice(bytes);
    if u64::try_from(entry.len()).map_or(true, |size| size > budget) {
        return; // would evict everything else and still not fit
    }
    let Some(directory) = file.parent() else { return };
    let written = std::fs::create_dir_all(directory)
        .and_then(|()| rustnative_core::fs::write_atomic_private(file, &entry));
    if let Err(error) = written {
        rustnative_core::log::error(&format!(
            "rustnative-data: could not cache {url} in {}: {error}",
            file.display()
        ));
        return;
    }
    // What a killed process left half-written is outside the budget: nothing
    // below counts it (L8-F2). An unlisted directory ends this just below.
    if rustnative_core::fs::sweep_abandoned(directory).is_err() {
        return;
    }
    // ponytail: lists the directory on every write; keep a running index if
    // caches of many thousands of entries make that slow.
    let Ok(listing) = std::fs::read_dir(directory) else { return };
    let mut entries = listing
        .filter_map(Result::ok)
        // Not `write_atomic_private`'s temporary files (dot-prefixed).
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect::<Vec<_>>();
    let mut total = entries.iter().map(|(_, size, _)| size).sum::<u64>();
    entries.sort();
    for (_, size, path) in entries {
        if total <= budget {
            break;
        }
        if path != file && std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

/// The `fit` to decode with: the caller's, within [`ImageLoader::MAX_SIDE`]
/// a side and [`ImageLoader::MAX_PIXELS`] in all, for an image of
/// `dimensions` (the worst case when they are not known).
fn bounded(fit: Option<(u32, u32)>, dimensions: Option<(u32, u32)>) -> (u32, u32) {
    let side = ImageLoader::MAX_SIDE;
    let fit = fit.map_or((side, side), |(w, h)| (w.min(side), h.min(side)));
    let (width, height) = dimensions.map_or(fit, |(w, h)| fitted(w, h, Some(fit)));
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= ImageLoader::MAX_PIXELS {
        return fit;
    }
    #[allow(clippy::cast_precision_loss, reason = "a ratio of pixel counts")]
    let scale = (ImageLoader::MAX_PIXELS as f64 / pixels as f64).sqrt();
    let shrink = |value: u32| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "in range: `scale` is below 1 and `value` is a `u32`"
        )]
        let shrunk = (f64::from(value) * scale).floor() as u32;
        shrunk.max(1)
    };
    (shrink(width), shrink(height))
}

/// What the key of every image's query begins with.
const IMAGE: &str = "image";

/// The decoded images held in memory, for [`ImageLoader::memory_budget`].
#[derive(Default)]
struct Resident {
    clock: u64,
    images: HashMap<QueryKey, (u64, usize)>,
}

/// Loads images for components; see the [module documentation](self).
#[derive(Clone)]
pub struct ImageLoader {
    client: QueryClient,
    http: Arc<dyn HttpService>,
    decoder: Arc<dyn ImageDecoder>,
    disk: Option<Disk>,
    disk_budget: u64,
    memory_budget: usize,
    resident: Rc<RefCell<Resident>>,
    retain: Duration,
}

impl fmt::Debug for ImageLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageLoader").field("disk", &self.directory()).finish_non_exhaustive()
    }
}

impl PartialEq for ImageLoader {
    fn eq(&self, other: &Self) -> bool {
        self.client == other.client && self.directory() == other.directory()
    }
}

impl ImageLoader {
    /// The largest width or height an image is decoded at: a larger one is
    /// scaled down to fit, with or without a `fit` of its own, so a small
    /// file claiming huge dimensions cannot exhaust memory (L8-F2).
    pub const MAX_SIDE: u32 = 8192;

    /// The most pixels an image is decoded at (16 Mi, 64 MiB of RGBA): a
    /// larger one is scaled down to fit. The bound is in the `fit` the
    /// decoder is given, and each decoder keeps to it before it allocates
    /// (see [`ImageDecoder`], L8-F2).
    pub const MAX_PIXELS: u64 = 4096 * 4096;

    /// A loader caching in `client`, fetching with `http`, and decoding with
    /// `decoder`. Decoded images stay in memory for a minute after the last
    /// component showing them goes, within a memory budget of 128 MiB.
    pub fn new(
        client: QueryClient,
        http: Arc<dyn HttpService>,
        decoder: Arc<dyn ImageDecoder>,
    ) -> Self {
        Self {
            client,
            http,
            decoder,
            disk: None,
            disk_budget: 256 << 20,
            memory_budget: 128 << 20,
            resident: Rc::default(),
            retain: Duration::from_secs(60),
        }
    }

    /// Keeps fetched bytes in `directory` too (on Windows, conventionally
    /// `%LOCALAPPDATA%\<app>\cache\images`), within the
    /// [disk budget](Self::disk_budget). The directory is the cache's own:
    /// eviction removes other files in it too.
    ///
    /// Each entry is its owner's ([`QueryClient::set_owner`]): see the
    /// [module documentation](self).
    #[must_use]
    pub fn with_disk_cache(mut self, directory: impl Into<PathBuf>) -> Self {
        self.disk = Some(self.client.image_disk(directory.into()));
        self
    }

    fn directory(&self) -> Option<&Path> {
        self.disk.as_ref().map(Disk::directory)
    }

    /// Forgets every image: what is on the disk, whoever fetched it, and what
    /// this loader's client has in memory. One that is on screen stays there
    /// until it has been fetched again, which begins at once.
    ///
    /// Another person signing in needs no call of this:
    /// [`QueryClient::set_owner`] removes what the previous one had.
    pub fn clear(&self) {
        if let Some(disk) = &self.disk {
            disk.remove(None);
        }
        let images = QueryKey::new([IMAGE]);
        for key in self.client.keys_under(&images) {
            self.client.evict_unobserved(&key);
        }
        self.client.invalidate(images);
    }

    /// How many bytes the disk cache may hold (default 256 MiB); the least
    /// recently used entries are removed past it.
    #[must_use]
    pub fn disk_budget(mut self, bytes: u64) -> Self {
        self.disk_budget = bytes;
        self
    }

    /// How many bytes of decoded pixels may stay in memory (default
    /// 128 MiB). Past it, the least recently shown images that nothing
    /// shows any more are dropped before their retention time; images on
    /// screen are never dropped, so they alone can exceed the budget.
    #[must_use]
    pub fn memory_budget(mut self, bytes: usize) -> Self {
        self.memory_budget = bytes;
        self
    }

    /// How long a decoded image stays in memory once nothing shows it
    /// (within the [memory budget](Self::memory_budget)).
    #[must_use]
    pub fn retain_time(mut self, retain: Duration) -> Self {
        self.retain = retain;
        self
    }

    /// The image at `url`, scaled down to fit `fit`, for the component
    /// rendering with `context`.
    pub fn use_image<M: Send + 'static>(
        &self,
        context: &mut ComponentContext<'_, M>,
        url: &str,
        fit: Option<(u32, u32)>,
    ) -> QueryState<Rc<ImageData>> {
        let size = fit.map_or_else(|| "full".to_owned(), |(w, h)| format!("{w}x{h}"));
        let key = QueryKey::new([IMAGE, url, size.as_str()]);
        let limit = Self::MAX_SIDE;
        let (http, decoder, owned) =
            (Arc::clone(&self.http), Arc::clone(&self.decoder), url.to_owned());
        let disk = self.disk.clone().map(|disk| (disk, self.client.owner()));
        let budget = self.disk_budget;
        let query = Query::new(key.clone(), move || {
            let (http, decoder, url) = (Arc::clone(&http), Arc::clone(&decoder), owned.clone());
            let entry = disk.as_ref().map(|(disk, owner)| disk.entry(owner, &url));
            async move {
                let decode = |bytes: &[u8]| {
                    let image =
                        decoder.decode(bytes, Some(bounded(fit, decoder.dimensions(bytes))))?;
                    let pixels = u64::from(image.width()) * u64::from(image.height());
                    if image.width() > limit || image.height() > limit || pixels > Self::MAX_PIXELS
                    {
                        return Err(AppError::from("the decoder ignored the size it was given"));
                    }
                    Ok(image)
                };
                if let Some(entry) = &entry {
                    if let Some(bytes) = entry.read() {
                        if let Ok(image) = decode(&bytes) {
                            return Ok(image);
                        }
                        // Damaged: fetch it again rather than fail for ever
                        // (L8-F1).
                        #[expect(clippy::let_underscore_must_use, reason = "a damaged entry that stays is refused again on the next read, which fetches the image instead, as here")]
                        let _ = std::fs::remove_file(&entry.file);
                    }
                }
                let response = http.execute(HttpRequest::get(url.clone())).await?;
                if response.status() != 200 {
                    // Not the whole URL, which may be signed: the error is shown.
                    let server = origin(&url).map_or_else(|| "a server".to_owned(), |(_, host, _)| host);
                    let status = response.status();
                    return Err(QueryError::fatal(format!("{server} answered {status} for an image")));
                }
                let bytes = response.body_bytes();
                let image = decode(bytes).map_err(|error| QueryError::fatal(error.to_string()))?;
                if let Some(entry) = entry.filter(|_| !no_store(response.headers())) {
                    entry.write(&url, bytes, budget);
                }
                Ok(image)
            }
        })
        .stale_time(Duration::MAX)
        .retain_time(self.retain);
        let state = self.client.use_query(context, query);
        if let QueryState::Success(image) | QueryState::Refreshing(image) = &state {
            self.hold(&key, image.pixels().len());
        }
        state
    }

    /// Records that the image under `key` (`bytes` of pixels) was just
    /// shown, and drops the least recently shown images nothing shows any
    /// more while the total is over the memory budget.
    fn hold(&self, key: &QueryKey, bytes: usize) {
        let mut resident = self.resident.borrow_mut();
        // Forget images the retention timer already dropped: they hold no
        // memory, so they must not count toward the budget.
        resident.images.retain(|held, _| self.client.contains(held));
        resident.clock += 1;
        let stamp = resident.clock;
        resident.images.insert(key.clone(), (stamp, bytes));
        let mut total = resident.images.values().map(|(_, bytes)| bytes).sum::<usize>();
        if total <= self.memory_budget {
            return;
        }
        let mut oldest = resident
            .images
            .iter()
            .filter(|(held, _)| *held != key)
            .map(|(held, &(stamp, bytes))| (stamp, bytes, held.clone()))
            .collect::<Vec<_>>();
        oldest.sort();
        for (_, bytes, held) in oldest {
            if total <= self.memory_budget {
                break;
            }
            if self.client.evict_unobserved(&held) {
                resident.images.remove(&held);
                total -= bytes;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The fetch runs on another thread: it can end after the person has gone.
    #[test]
    fn an_image_that_arrives_after_its_owner_has_gone_is_not_left_on_the_disk() {
        let directory =
            std::env::temp_dir().join(format!("rustnative-data-late-{}", std::process::id()));
        let disk = Disk::new(directory.clone());
        let ann = Owner::Principal("ann".into());
        let begun = disk.entry(&ann, "https://img/me");
        disk.remove(Some(&ann));
        begun.write("https://img/me", b"late", 1024);
        assert_eq!(disk.entry(&ann, "https://img/me").read(), None);
        disk.entry(&ann, "https://img/me").write("https://img/me", b"new", 1024);
        assert_eq!(disk.entry(&ann, "https://img/me").read().as_deref(), Some(&b"new"[..]));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn no_two_owners_and_urls_have_one_record() {
        let disk = Disk::new(PathBuf::from("images"));
        let owners = [
            Owner::Unknown,
            Owner::SignedOut,
            Owner::Principal(String::new()),
            Owner::Principal("-".into()),
            Owner::Principal("a".into()),
            Owner::Principal("ah".into()),
        ];
        let mut records = std::collections::BTreeSet::new();
        for owner in &owners {
            for url in ["http://a/", "ttp://a/", "=ahttp://a/"] {
                assert!(records.insert(disk.entry(owner, url).record), "{owner:?} {url}");
            }
        }
    }
}
