//! Web fonts (`C42-2`): a font subset to the characters the site's text
//! uses, preloaded, and a fallback face whose metrics are adjusted to the
//! font's, so the page does not shift when the font arrives.
//!
//! ```no_run
//! use rustnative_web::fonts::Font;
//!
//! let font = Font::new("Brand", 400, std::fs::read("Brand.ttf").unwrap()).unwrap();
//! let face = font.face("Hello, world", "/_rn/").unwrap();
//! assert!(face.css.contains("font-family:\"Brand\""));
//! assert!(face.css.contains("size-adjust:"));
//! ```

use std::collections::BTreeSet;
use std::sync::Arc;

use rustnative_core::AppError;
use rustnative_style::web::css_string;
use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider, Tag};

/// A font the site uses.
#[derive(Clone)]
pub struct Font {
    family: String,
    weight: u16,
    bytes: Arc<[u8]>,
}

impl std::fmt::Debug for Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Font")
            .field("family", &self.family)
            .field("weight", &self.weight)
            .finish_non_exhaustive()
    }
}

/// A font face ready for a page: its subset file and the CSS that uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFace {
    /// The subset file's address.
    pub url: String,
    /// The subset font.
    pub bytes: Vec<u8>,
    /// The `@font-face` rules: the font, and its metric-adjusted fallback
    /// (`"{family} fallback"`, over the system's Arial).
    pub css: String,
}

/// The fallback every system has, Arial, and its average width (see
/// [`average_width`]) in ems.
const FALLBACK: (&str, f64, f64) = ("Arial", ARIAL_AVERAGE, 1.0);
const ARIAL_AVERAGE: f64 = 0.481_698_5;

/// A run of characters whose glyphs follow one another as the characters
/// do: the first and last character, and the first's glyph.
type Run = (u32, u32, u16);

/// `characters` (sorted, each once) as runs, those past `limit` left out.
fn runs(characters: &[(char, u16)], limit: u32) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (character, glyph) in characters {
        let code = u32::from(*character);
        if code > limit {
            break;
        }
        match runs.last_mut() {
            Some((first, last, start))
                if *last + 1 == code
                    && u32::from(*start) + (code - *first) == u32::from(*glyph) =>
            {
                *last = code;
            }
            _ => runs.push((code, code, *glyph)),
        }
    }
    runs
}

/// The format 4 subtable of the characters up to U+FFFE, or `None` when it
/// would be longer than its 16-bit length field can say.
fn cmap_basic(characters: &[(char, u16)]) -> Option<Vec<u8>> {
    let mut runs: Vec<(u16, u16, u16)> = Vec::new();
    for (first, last, glyph) in self::runs(characters, 0xFFFE) {
        let first = u16::try_from(first).ok()?;
        runs.push((first, u16::try_from(last).ok()?, glyph.wrapping_sub(first)));
    }
    // The last segment is the one the format ends with.
    runs.push((0xFFFF, 0xFFFF, 1));
    let segments = u16::try_from(runs.len()).ok()?;
    let length = u16::try_from(16 + runs.len() * 8).ok()?;
    let (search, selector) = binary_search_fields(segments);
    let mut words =
        vec![4, length, 0, segments * 2, search * 2, selector, segments * 2 - search * 2];
    words.extend(runs.iter().map(|(_, last, _)| *last));
    words.push(0);
    words.extend(runs.iter().map(|(first, _, _)| *first));
    words.extend(runs.iter().map(|(_, _, delta)| *delta));
    words.extend(runs.iter().map(|_| 0));
    Some(words.into_iter().flat_map(u16::to_be_bytes).collect())
}

/// The format 12 subtable of all of `characters`.
fn cmap_full(characters: &[(char, u16)]) -> Vec<u8> {
    let runs = runs(characters, u32::from(char::MAX));
    let count = u32::try_from(runs.len()).unwrap_or(u32::MAX);
    let mut table = vec![0, 12, 0, 0];
    for value in [16 + count * 12, 0, count] {
        table.extend_from_slice(&value.to_be_bytes());
    }
    for (first, last, glyph) in runs {
        for value in [first, last, u32::from(glyph)] {
            table.extend_from_slice(&value.to_be_bytes());
        }
    }
    table
}

/// A `cmap` table for `characters`, sorted, each with its glyph in the
/// subset: every character in a format 12 subtable, and for a reader of the
/// older one, those of the basic plane in a format 4 subtable where they
/// fit it (`L7-F17`).
fn cmap(characters: &[(char, u16)]) -> Vec<u8> {
    let basic = cmap_basic(characters);
    let full = cmap_full(characters);
    // Windows' encodings: 1 is the basic plane, 10 all of Unicode.
    let mut subtables: Vec<(u16, Vec<u8>)> = basic.map(|table| (1, table)).into_iter().collect();
    subtables.push((10, full));
    let count = if subtables.len() == 2 { 2_u16 } else { 1 };
    let mut out: Vec<u8> = [0, count].into_iter().flat_map(u16::to_be_bytes).collect();
    let mut offset = 4 + u32::from(count) * 8;
    for (encoding, table) in &subtables {
        out.extend([3, *encoding].into_iter().flat_map(u16::to_be_bytes));
        out.extend_from_slice(&offset.to_be_bytes());
        offset += u32::try_from(table.len()).unwrap_or(u32::MAX);
    }
    for (_, table) in subtables {
        out.extend(table);
    }
    out
}

/// The largest power of two not above `count`, and its log: the fields an
/// OpenType binary search header carries.
fn binary_search_fields(count: u16) -> (u16, u16) {
    let (mut search, mut selector) = (1u16, 0u16);
    while search * 2 <= count {
        search *= 2;
        selector += 1;
    }
    (search, selector)
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// `font` with `extra` tables added, its directory, padding, and checksums
/// rewritten.
fn with_tables(font: &[u8], extra: Vec<([u8; 4], Vec<u8>)>) -> Result<Vec<u8>, FontError> {
    let broken = || FontError::MalformedSubset;
    let read16 = |at: usize| {
        font.get(at..at + 2)
            .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
            .ok_or_else(broken)
    };
    let read32 = |at: usize| {
        font.get(at..at + 4)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .ok_or_else(broken)
    };
    let flavor = read32(0)?;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    for index in 0..usize::from(read16(4)?) {
        let record = 12 + index * 16;
        let tag: [u8; 4] =
            font.get(record..record + 4).ok_or_else(broken)?.try_into().map_err(|_| broken())?;
        let offset = usize::try_from(read32(record + 8)?).map_err(|_| broken())?;
        let length = usize::try_from(read32(record + 12)?).map_err(|_| broken())?;
        tables.push((tag, font.get(offset..offset + length).ok_or_else(broken)?.to_vec()));
    }
    for (tag, data) in extra {
        tables.retain(|(existing, _)| *existing != tag);
        tables.push((tag, data));
    }
    tables.sort_by_key(|(tag, _)| *tag);
    let count = u16::try_from(tables.len()).map_err(|_| broken())?;
    let (search, selector) = binary_search_fields(count);
    let mut out = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    for value in [count, search * 16, selector, count * 16 - search * 16] {
        out.extend_from_slice(&value.to_be_bytes());
    }
    let mut offset = 12 + tables.len() * 16;
    let mut head_at = None;
    for (tag, data) in &mut tables {
        if tag == b"head" && data.len() >= 12 {
            data[8..12].copy_from_slice(&[0; 4]);
            head_at = Some(offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&u32::try_from(offset).map_err(|_| broken())?.to_be_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).map_err(|_| broken())?.to_be_bytes());
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    if let Some(head) = head_at {
        let adjustment = 0xB1B0_AFBA_u32.wrapping_sub(checksum(&out));
        out[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    Ok(out)
}

/// The mean advance of the lower-case Latin letters and the space, in ems:
/// what the width of running text follows.
fn average_width(font: &FontRef<'_>) -> f64 {
    let units = f64::from(font.metrics(Size::unscaled(), LocationRef::default()).units_per_em);
    let charmap = font.charmap();
    let glyphs = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    let advances: Vec<f64> = "abcdefghijklmnopqrstuvwxyz "
        .chars()
        .filter_map(|character| charmap.map(character))
        .filter_map(|glyph| glyphs.advance_width(glyph))
        .map(|advance| f64::from(advance) / units)
        .collect();
    // At most 27 advances: the count is exact as a float.
    let count = f64::from(u8::try_from(advances.len()).unwrap_or(u8::MAX));
    if advances.is_empty() { 0.5 } else { advances.iter().sum::<f64>() / count }
}

/// The `@font-face` rules of `family`: its file at `url`, and its fallback
/// with `measures`. The name is any text, written as every other family is
/// (`L7-F2`), so it is also the name a style asks for.
fn face_css(family: &str, weight: u16, url: &str, measures: &str) -> String {
    let (name, fallback) = (css_string(family), css_string(&format!("{family} fallback")));
    format!(
        "@font-face{{font-family:{name};src:url({url}) format(\"truetype\");font-weight:{weight};font-display:swap}}\
         @font-face{{font-family:{fallback};src:local(\"{}\");{measures}}}",
        FALLBACK.0,
    )
}

/// Why a font cannot be served.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FontError {
    /// The bytes are not a TrueType or OpenType font.
    NotAFont(AppError),
    /// It could not be reduced to the glyphs asked for.
    NotSubset(AppError),
    /// What it was reduced to is not a font.
    MalformedSubset,
}

impl FontError {
    fn not_a_font(error: skrifa::raw::ReadError) -> Self {
        Self::NotAFont(error.into())
    }
}

impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAFont(error) | Self::NotSubset(error) => write!(f, "{error}"),
            Self::MalformedSubset => f.write_str("the subset font is malformed"),
        }
    }
}

impl std::error::Error for FontError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotAFont(error) | Self::NotSubset(error) => Some(error.as_error()),
            Self::MalformedSubset => None,
        }
    }
}

impl Font {
    /// `bytes` (TrueType or OpenType) as family `family` at `weight`.
    ///
    /// # Errors
    ///
    /// It is not a font.
    pub fn new(
        family: impl Into<String>,
        weight: u16,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Result<Self, FontError> {
        let bytes = bytes.into();
        FontRef::new(&bytes).map_err(FontError::not_a_font)?;
        Ok(Self { family: family.into(), weight, bytes })
    }

    /// The font reduced to the glyphs `text` needs (and the space and
    /// replacement glyphs).
    ///
    /// # Errors
    ///
    /// The font could not be subset.
    pub fn subset(&self, text: &str) -> Result<Vec<u8>, FontError> {
        let font = FontRef::new(&self.bytes).map_err(FontError::not_a_font)?;
        let charmap = font.charmap();
        let mut remapper = subsetter::GlyphRemapper::new();
        remapper.remap(0);
        // In order, so characters that follow one another get glyphs that do.
        let wanted: BTreeSet<char> = text.chars().chain([' ', '\u{FFFD}']).collect();
        let characters: Vec<(char, u16)> = wanted
            .into_iter()
            .filter_map(|character| {
                let glyph = u16::try_from(charmap.map(character)?.to_u32()).ok()?;
                Some((character, remapper.remap(glyph)))
            })
            .collect();
        let subset = subsetter::subset(&self.bytes, 0, &remapper)
            .map_err(|error| FontError::NotSubset(error.into()))?;
        // The subsetter writes fonts for documents that address glyphs
        // directly; a browser maps characters, and requires OS/2.
        let mut extra = vec![(*b"cmap", cmap(&characters))];
        if let Some(os2) = font.table_data(Tag::new(b"OS/2")) {
            extra.push((*b"OS/2", os2.as_bytes().to_vec()));
        }
        with_tables(&subset, extra)
    }

    /// The face for a site whose text is `text`, its file under `base`.
    ///
    /// # Errors
    ///
    /// The font could not be subset.
    pub fn face(&self, text: &str, base: &str) -> Result<FontFace, FontError> {
        let bytes = self.subset(text)?;
        let url =
            format!("{base}f/{}.ttf", crate::hash::class_name("", &crate::png::base64(&bytes)));
        let font = FontRef::new(&self.bytes).map_err(FontError::not_a_font)?;
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let units = f64::from(metrics.units_per_em);
        let average = average_width(&font);
        let adjust = if FALLBACK.1 > 0.0 { average / FALLBACK.1 * FALLBACK.2 } else { 1.0 };
        let ascent = f64::from(metrics.ascent) / units / adjust * 100.0;
        let descent = f64::from(-metrics.descent) / units / adjust * 100.0;
        let gap = f64::from(metrics.leading) / units / adjust * 100.0;
        let measures = format!(
            "size-adjust:{:.2}%;ascent-override:{ascent:.2}%;descent-override:{descent:.2}%;line-gap-override:{gap:.2}%",
            adjust * 100.0
        );
        let css = face_css(&self.family, self.weight, &url, &measures);
        Ok(FontFace { url, bytes, css })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // ERR-1
    #[test]
    fn bytes_that_are_no_font_are_refused_with_the_readers_own_error() {
        let error = Font::new("Brand", 400, *b"<html>not found</html>").err();
        let Some(FontError::NotAFont(cause)) = error else { panic!("{error:?}") };
        assert!(cause.as_error().is::<skrifa::raw::ReadError>(), "{cause:?}");
    }

    // L7-F17
    #[test]
    fn every_character_finds_its_glyph_through_the_rebuilt_cmap() {
        // More characters apart from each other than format 4 has room for,
        // some past U+FFFF, and a run.
        let scattered = (0x1000..0xD000).step_by(4).chain((0x1_F300..0x1_F400).step_by(3));
        let characters: Vec<(char, u16)> = ('a'..='z')
            .map(u32::from)
            .chain(scattered)
            .filter_map(char::from_u32)
            .zip(1..)
            .collect();
        assert!(characters.len() > 8_189 && cmap_basic(&characters).is_none());
        for characters in [&characters[..], &characters[..4_000]] {
            // A font of no tables but this one.
            let empty = [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let bytes = with_tables(&empty, vec![(*b"cmap", cmap(characters))]).unwrap();
            let font = FontRef::new(&bytes).unwrap();
            for (character, glyph) in characters {
                let found = font.charmap().map(*character).map(skrifa::GlyphId::to_u32);
                assert_eq!(found, Some(u32::from(*glyph)), "{character:?}");
            }
            assert!(font.charmap().map('A').is_none());
        }
    }

    // L7-F2: a line break ended the name, and what followed was CSS.
    #[test]
    fn a_fonts_name_stays_inside_its_font_face_rules() {
        for name in ["x\n}*{color:red}y{", "a\"b\\", "</style>", "x\u{c};src:url(//evil)"] {
            let css = face_css(name, 400, "/f/a.ttf", "size-adjust:100%");
            assert!(!css.contains(|c: char| c.is_control() || c == '<'), "{css}");
            // Outside of its strings, two rules and nothing else.
            let (mut quoted, mut escaped, mut outside) = (false, false, String::new());
            for c in css.chars() {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => quoted = !quoted,
                    _ if !quoted => outside.push(c),
                    _ => {}
                }
            }
            let none = "@font-face{font-family:;src:url(/f/a.ttf) format();font-weight:400;font-display:swap}\
                        @font-face{font-family:;src:local();size-adjust:100%}";
            assert_eq!(outside, none, "{name:?}");
            // A style that asks for the font by its name asks for this one.
            let asked = rustnative_style::family::FontFamily::Named(name.to_owned()).css();
            assert!(css.starts_with(&format!("@font-face{{font-family:{asked};")), "{css}");
        }
    }

    /// A TrueType font of this system, and whether it is Arial, which the
    /// fallback face is.
    fn system_font() -> Option<(Vec<u8>, bool)> {
        if cfg!(any(windows, target_os = "macos")) {
            let arial = if cfg!(windows) {
                "C:/Windows/Fonts/arial.ttf"
            } else {
                "/System/Library/Fonts/Supplemental/Arial.ttf"
            };
            return Some((std::fs::read(arial).unwrap(), true));
        }
        // Linux has no font at a known place: any there that has the letters.
        let mut paths = vec![PathBuf::from("/usr/share/fonts")];
        while let Some(path) = paths.pop() {
            if let Ok(folder) = std::fs::read_dir(&path) {
                paths.extend(folder.flatten().map(|entry| entry.path()));
            } else if path.extension().is_some_and(|kind| kind == "ttf") {
                let bytes = std::fs::read(&path).unwrap_or_default();
                // The subset is to be under a tenth of the font.
                if bytes.len() < 100_000 {
                    continue;
                }
                let has = |font: FontRef<'_>| {
                    let glyphs = font.charmap();
                    "HeloZ".chars().all(|letter| glyphs.map(letter).is_some())
                };
                if FontRef::new(&bytes).is_ok_and(has) {
                    eprintln!("the font is {}", path.display());
                    return Some((bytes, false));
                }
            }
        }
        None
    }

    // L7-F17
    #[test]
    fn a_font_is_subset_to_its_text_with_a_matched_fallback() {
        let Some((bytes, arial)) = system_font() else {
            eprintln!("skipped: no TrueType font in /usr/share/fonts");
            return;
        };
        let font = Font::new("Brand", 400, bytes.clone()).unwrap();
        let face = font.face("Hello", "/_rn/").unwrap();
        assert!(face.bytes.len() * 10 < bytes.len(), "{} of {}", face.bytes.len(), bytes.len());
        let subset = FontRef::new(&face.bytes).unwrap();
        let glyphs = skrifa::raw::TableProvider::maxp(&subset).unwrap().num_glyphs();
        assert!(glyphs < 12, "{glyphs}");
        // Characters still find their glyphs, through the rebuilt cmap.
        let h = subset.charmap().map('H').expect("H is mapped");
        assert!(
            subset
                .glyph_metrics(Size::unscaled(), LocationRef::default())
                .advance_width(h)
                .unwrap()
                > 0.0
        );
        assert!(subset.charmap().map('Z').is_none());
        assert!(subset.table_data(Tag::new(b"OS/2")).is_some());
        // Arial over Arial needs no adjusting.
        assert!(!arial || face.css.contains("size-adjust:100.00%"), "{}", face.css);
        assert!(face.url.starts_with("/_rn/f/") && face.css.contains(&face.url));
    }
}
