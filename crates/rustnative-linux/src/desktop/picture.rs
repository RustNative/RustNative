//! What a picture's own header says of its size, read before any decoder has
//! the picture (L8-F2). glycin, which decodes for a newer gdk-pixbuf, tells a
//! size only with the whole picture decoded, so nothing could be refused
//! before it was in memory.
//!
//! Nothing here allocates by a number from the file, and what cannot be read
//! for sure is `None`.

use quick_xml::events::{BytesStart, Event};
use rustnative_data::image::declared;

/// How deep an SVG may lie in an SVG.
const DEPTH: u32 = 4;

/// How many JPEGs a TIFF may be made of, and how much of each is looked at.
/// Each may be the same one again, so that without this a small file could keep
/// a thread for an hour.
const PARTS: u32 = 4_096;
const PART: usize = 64 << 10;

/// The sizes in a picture's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    /// The picture's own size.
    pub(crate) size: (u32, u32),
    /// The largest that a decoder makes of it: a frame of a GIF may be larger
    /// than the picture, and a tile of a TIFF.
    pub(crate) held: (u32, u32),
}

impl Header {
    /// A picture that is decoded at its own size, if it has one.
    fn plain(size: (u32, u32)) -> Option<Self> {
        (size.0 > 0 && size.1 > 0).then_some(Self { size, held: size })
    }

    /// With `other` in it as well, which has a size of its own.
    fn holding(self, other: (u32, u32)) -> Self {
        Self { held: larger(self.held, other), ..self }
    }
}

/// How many pixels `size` has.
pub(crate) fn pixels(size: (u32, u32)) -> u64 {
    u64::from(size.0) * u64::from(size.1)
}

fn larger(one: (u32, u32), other: (u32, u32)) -> (u32, u32) {
    if pixels(other) > pixels(one) { other } else { one }
}

/// The header of the picture in `bytes`, of the format gdk-pixbuf calls
/// `name`; not of an SVG, which has none (see [`embedded`]). `None` too where
/// the bytes are of another format than that.
pub(crate) fn header(name: &str, bytes: &[u8]) -> Option<Header> {
    match name {
        "png" if bytes.starts_with(b"\x89PNG") => Header::plain(declared(bytes)?),
        "jpeg" if bytes.starts_with(b"\xff\xd8") => Header::plain(declared(bytes)?),
        "gif" => gif(bytes),
        "bmp" => Header::plain(bitmap(bytes.strip_prefix(b"BM")?.get(12..)?)?),
        "tiff" => tiff(bytes),
        "ico" => ico(bytes),
        _ => None,
    }
}

/// How a camera was held that took the JPEG in `bytes`, from 1 to 8 (Exif's
/// tag 274); 1, upright, where nothing says it.
pub(crate) fn orientation(bytes: &[u8]) -> u16 {
    let told = exif(bytes).and_then(|exif| {
        let little = match exif.first_chunk()? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let short =
            |at: usize| le16(exif, at).map(|value| if little { value } else { value.swap_bytes() });
        let first = le32(exif, 4).map(|at| if little { at } else { at.swap_bytes() })?;
        let first = usize::try_from(first).ok()?;
        let entries = (0..usize::from(short(first)?)).map(|entry| first + 2 + 12 * entry);
        // One short number stands in the entry itself.
        let entry = entries.into_iter().find(|at| short(*at) == Some(274))?;
        short(entry + 2).filter(|kind| *kind == 3).and_then(|_| short(entry + 8))
    });
    told.filter(|told| (1..=8).contains(told)).unwrap_or(1)
}

/// What the camera wrote into the JPEG in `bytes`: a TIFF without a picture.
fn exif(bytes: &[u8]) -> Option<&[u8]> {
    let mut rest = bytes.strip_prefix(b"\xff\xd8")?;
    loop {
        // More of these may stand before each.
        while rest.starts_with(b"\xff\xff") {
            rest = rest.get(1..)?;
        }
        let [0xff, marker, high, low, ..] = *rest else { return None };
        // A segment before the picture's data, with the two bytes of its length.
        let (0xc0..=0xfe, end) = (marker, 2 + usize::from(u16::from_be_bytes([high, low]))) else {
            return None;
        };
        if marker == 0xda {
            return None;
        }
        let exif = rest.get(4..end)?.strip_prefix(b"Exif\0\0");
        if marker == 0xe1 && exif.is_some() {
            return exif;
        }
        rest = rest.get(end..)?;
    }
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

/// A GIF: its screen, and each of its frames, which has a size of its own.
fn gif(bytes: &[u8]) -> Option<Header> {
    // The bytes of a table of colors, by the flags that say whether there is one.
    let table = |flags: u8| if flags & 0x80 == 0 { 0 } else { 3 << ((flags & 7) + 1) };
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let mut header = Header::plain((le16(bytes, 6)?.into(), le16(bytes, 8)?.into()))?;
    let mut at = 13 + table(*bytes.get(10)?);
    // A file that is cut off has the frames that came before.
    while let Some(block) = bytes.get(at) {
        at = match block {
            0x3b => break,
            // Some programs leave one between two blocks.
            0 => at + 1,
            0x21 => after_blocks(bytes, at + 2),
            0x2c => {
                let frame = (le16(bytes, at + 5)?.into(), le16(bytes, at + 7)?.into());
                header = header.holding(frame);
                after_blocks(bytes, at + 11 + table(*bytes.get(at + 9)?))
            }
            _ => return None,
        };
    }
    Some(header)
}

/// The place after the blocks at `at`: each begins with its length, and the
/// last one has none.
fn after_blocks(bytes: &[u8], mut at: usize) -> usize {
    while let Some(&length) = bytes.get(at) {
        at += 1 + usize::from(length);
        if length == 0 {
            break;
        }
    }
    at
}

/// The size in a bitmap's header, after what says in a file that it is one.
fn bitmap(header: &[u8]) -> Option<(u32, u32)> {
    match le32(header, 0)? {
        12 => Some((le16(header, 4)?.into(), le16(header, 6)?.into())),
        // The height is negative where the rows go down.
        16 | 40..=124 => {
            let signed = |at| Some(i32::from_le_bytes(*header.get(at..)?.first_chunk()?));
            Some((signed(4)?.try_into().ok()?, signed(8)?.unsigned_abs()))
        }
        _ => None,
    }
}

/// An icon: the largest of its pictures, each by its own header. What the
/// icon's list says of their sizes nobody holds it to.
fn ico(bytes: &[u8]) -> Option<Header> {
    if !matches!((le16(bytes, 0)?, le16(bytes, 2)?), (0, 1 | 2)) {
        return None;
    }
    let mut size = (0, 0);
    for entry in 0..usize::from(le16(bytes, 4)?) {
        let image = bytes.get(usize::try_from(le32(bytes, 6 + 16 * entry + 12)?).ok()?..)?;
        size = larger(
            size,
            if image.starts_with(b"\x89PNG") {
                declared(image)?
            } else {
                // Twice as high, for the mask below the picture.
                let (width, height) = bitmap(image)?;
                (width, height.div_ceil(2))
            },
        );
    }
    Header::plain(size)
}

/// The first page of a TIFF, which is the one that is decoded, and each JPEG
/// that it is made of.
fn tiff(bytes: &[u8]) -> Option<Header> {
    let little = match bytes.first_chunk()? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short =
        |at: usize| le16(bytes, at).map(|value| if little { value } else { value.swap_bytes() });
    let long =
        |at: usize| le32(bytes, at).map(|value| if little { value } else { value.swap_bytes() });
    let at = usize::try_from(long(4)?).ok()?;
    let (mut width, mut height) = (None, None);
    let (mut tile_width, mut tile_height) = (None, None);
    let (mut samples, mut bits) = (None, None);
    let (mut compression, mut parts) = (None, None);
    for entry in 0..usize::from(short(at)?) {
        let entry = at.checked_add(2 + 12 * entry)?;
        let (tag, kind, count) = (short(entry)?, short(entry + 2)?, long(entry + 4)?);
        // One value stands in the entry itself, and two short ones do.
        let value = || match kind {
            3 => short(entry + 8).map(u32::from),
            4 => long(entry + 8),
            _ => None,
        };
        let field = match tag {
            256 => &mut width,
            257 => &mut height,
            322 => &mut tile_width,
            323 => &mut tile_height,
            277 => &mut samples,
            259 => &mut compression,
            // Where its strips or its tiles are: one stands in the entry.
            273 | 324 => {
                let within = if kind == 3 && count <= 2 || kind == 4 && count == 1 {
                    entry + 8
                } else {
                    usize::try_from(long(entry + 8)?).ok()?
                };
                if parts.replace((kind, count, within)).is_some() {
                    return None;
                }
                continue;
            }
            258 => {
                let list = usize::try_from(long(entry + 8)?).ok()?;
                let most = match count {
                    1 | 2 => (0..usize::try_from(count).ok()?)
                        .map(|index| short(entry + 8 + 2 * index))
                        .try_fold(0, |most, value| Some(most.max(value?)))?,
                    3..=8 => (0..usize::try_from(count).ok()?)
                        .map(|index| short(list.checked_add(2 * index)?))
                        .try_fold(0, |most, value| Some(most.max(value?)))?,
                    _ => return None,
                };
                if kind != 3 || bits.replace(u32::from(most)).is_some() {
                    return None;
                }
                continue;
            }
            _ => continue,
        };
        // Said twice: who knows which one a decoder takes.
        if count != 1 || field.replace(value()?).is_some() {
            return None;
        }
    }
    // A pixel may take twice what is shown of it, and no more.
    if samples.unwrap_or(1).checked_mul(bits.unwrap_or(1))? > 64 {
        return None;
    }
    let mut header = Header::plain((width?, height?))?;
    header = header.holding((tile_width.unwrap_or(0), tile_height.unwrap_or(0)));
    match compression {
        // Packed without a picture of its own inside: not at all, for fax, by
        // LZW, by Deflate (two numbers), and by PackBits.
        None | Some(1..=5 | 8 | 32_773 | 32_946) => {}
        Some(7) => {
            let (kind, count, at) = parts.filter(|(_, count, _)| *count <= PARTS)?;
            for index in 0..usize::try_from(count).ok()? {
                let part = match kind {
                    3 => u32::from(short(at.checked_add(index.checked_mul(2)?)?)?),
                    4 => long(at.checked_add(index.checked_mul(4)?)?)?,
                    _ => return None,
                };
                let part = bytes.get(usize::try_from(part).ok()?..)?;
                header = header.holding(declared(&part[..part.len().min(PART)])?);
            }
        }
        // JPEG as it was put in a TIFF at first, in pieces (6), and what a
        // decoder may know beside these, as WebP.
        _ => return None,
    }
    Some(header)
}

/// How many pixels the pictures in an SVG have together, each by its own
/// header; `None` where one of them cannot be read, or the text itself. What
/// lies outside the SVG is not loaded, so it is not counted.
///
/// librsvg loads a picture from the address of an `image` and a `feImage`. From
/// any other place it loads an SVG or a style sheet, with the pictures in it: a
/// `use`, a fill, a rule of a style. So a `data:` address elsewhere is refused,
/// unless it holds a font.
pub(crate) fn embedded(svg: &[u8]) -> Option<u64> {
    embedded_within(svg, DEPTH)
}

/// How the names of encodings begin that write each sign of ASCII as ASCII does,
/// and no other sign with a byte of ASCII, as those for Chinese do.
const LIKE_ASCII: [&[u8]; 12] = [
    b"utf-8",
    b"utf8",
    b"ascii",
    b"us-ascii",
    b"ansi_x3.4-1968",
    b"iso-8859-",
    b"iso8859-",
    b"iso_8859-",
    b"iso-latin-1",
    b"latin1",
    b"windows-125",
    b"cp125",
];

fn embedded_within(svg: &[u8], depth: u32) -> Option<u64> {
    // Text of another alphabet has the same tags; UTF-16 has not.
    let text = String::from_utf8_lossy(svg);
    if text.contains('\0') {
        return None;
    }
    let mut reader = quick_xml::Reader::from_str(&text);
    reader.config_mut().check_comments = true;
    let (mut sum, mut root) = (0_u64, false);
    // The text of a style, which may come in pieces, while it is in one.
    let (mut style, mut styled) = (String::new(), false);
    loop {
        let event = reader.read_event().ok()?;
        match &event {
            Event::Decl(declaration) => {
                if let Some(encoding) = declaration.encoding() {
                    let encoding = encoding.ok()?.to_ascii_lowercase();
                    if !LIKE_ASCII.iter().any(|name| encoding.starts_with(name)) {
                        return None;
                    }
                }
            }
            Event::DocType(doctype) if !harmless(&doctype.decode().ok()?) => return None,
            // It may name a style sheet.
            Event::PI(instruction) => {
                let instruction = String::from_utf8_lossy(instruction);
                if instruction.starts_with("xml-stylesheet")
                    && (instruction.contains('&') || loads(&instruction))
                {
                    return None;
                }
            }
            Event::GeneralRef(entity) => {
                let known = matches!(&**entity, b"lt" | b"gt" | b"amp" | b"quot" | b"apos");
                let character = if known { Some(' ') } else { entity.resolve_char_ref().ok()? };
                style.push(character?);
            }
            Event::Text(text) if styled => style.push_str(&String::from_utf8_lossy(text)),
            Event::CData(text) if styled => style.push_str(&String::from_utf8_lossy(text)),
            Event::Start(element) | Event::Empty(element) => {
                let name = element.local_name();
                // It puts another file in its place.
                if name.as_ref() == b"include" {
                    return None;
                }
                root |= name.as_ref() == b"svg";
                // An element in a style: its text is not the style's, to librsvg.
                if styled {
                    return None;
                }
                styled = matches!(event, Event::Start(_)) && name.as_ref() == b"style";
                sum = sum.checked_add(pictures_of(element, depth)?)?;
            }
            Event::End(element) if element.local_name().as_ref() == b"style" => {
                styled = false;
                if loads(&style) {
                    return None;
                }
            }
            Event::Eof => return root.then_some(sum),
            _ => {}
        }
        if !styled {
            style.clear();
        }
    }
}

/// Whether a DOCTYPE brings nothing into the text that is not seen in it. An
/// entity may be named, as programs do that write their names of namespaces so,
/// and an attribute that is there without being written.
fn harmless(doctype: &str) -> bool {
    let within = doctype.split_once('[').map_or("", |(_, within)| within);
    let close: String = doctype.split_ascii_whitespace().collect();
    !within.contains(['&', '%', '\\']) && !close.to_ascii_lowercase().contains("data:")
}

/// How many pixels the pictures have that `element` shows; `None` too where
/// something else in it is loaded.
fn pictures_of(element: &BytesStart<'_>, depth: u32) -> Option<u64> {
    let shows = matches!(element.local_name().as_ref(), b"image" | b"feImage");
    let mut sum = 0_u64;
    for attribute in element.attributes() {
        let attribute = attribute.ok()?;
        let address = attribute.key.local_name().as_ref() == b"href";
        let Ok(value) = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0) else {
            // An entity. One that is all of the value says nothing that is not
            // in the DOCTYPE ([`harmless`]); a part of it could be a part of an
            // address.
            let raw = attribute.value.strip_prefix(b"&")?.strip_suffix(b";")?;
            if address || raw.contains(&b'&') || raw.contains(&b';') {
                return None;
            }
            continue;
        };
        match data_address(&value) {
            Some(picture) if shows && address => {
                sum = sum.checked_add(picture_within(&content(&picture)?, depth)?)?;
            }
            _ if loads(&value) => return None,
            _ => {}
        }
    }
    Some(sum)
}

/// Whether there is a `data:` address in `text`, a style or an attribute, that
/// is not a font's.
fn loads(text: &str) -> bool {
    let escaped = text.contains('\\');
    let read = if escaped { unescaped(text) } else { text.to_owned() };
    // Who reads an address leaves these out of it.
    let read: Vec<u8> =
        read.bytes().filter(|byte| !matches!(byte, b'\t' | b'\n' | b'\r')).collect();
    // Where signs are escaped, one of them may end an address or not: then it
    // is no font for sure.
    (0..read.len())
        .filter(|at| read[*at..].get(..5).is_some_and(|name| name.eq_ignore_ascii_case(b"data:")))
        .any(|at| escaped || !font(&read[at + 5..]))
}

/// `text` as a style is read: `\64 ` is a `d`.
fn unescaped(text: &str) -> String {
    let mut read = String::with_capacity(text.len());
    let mut rest = text.chars().peekable();
    while let Some(character) = rest.next() {
        if character != '\\' {
            read.push(character);
            continue;
        }
        let (mut value, mut digits) = (0, 0);
        while let Some(digit) = rest.peek().and_then(|next| next.to_digit(16)) {
            if digits == 6 {
                break;
            }
            (value, digits) = (value * 16 + digit, digits + 1);
            rest.next();
        }
        if digits == 0 {
            // The sign itself; a line's end is left out by who asks.
            read.extend(rest.next());
        } else {
            read.push(char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER));
            if rest.peek().is_some_and(char::is_ascii_whitespace) {
                rest.next();
            }
        }
    }
    read
}

/// Whether the address that goes on with `rest` after `data:` holds a font.
fn font(rest: &[u8]) -> bool {
    let kind = rest
        .iter()
        .take(100)
        .take_while(|byte| byte.is_ascii_alphanumeric() || b" /;=+-.".contains(byte))
        .count();
    let start = rest.get(kind + 1..kind + 9).filter(|_| rest[kind] == b',');
    let start = start.filter(|_| in_base64(&rest[..kind])).and_then(base64).unwrap_or_default();
    [&b"wOFF"[..], b"wOF2", b"OTTO", b"\0\x01\0\0"].iter().any(|name| start.starts_with(name))
}

/// How many pixels a picture in an SVG has, by what its first bytes say it is.
fn picture_within(bytes: &[u8], depth: u32) -> Option<u64> {
    let text = bytes.trim_ascii_start();
    if text.starts_with(b"<") || text.starts_with(b"\xef\xbb\xbf<") {
        return embedded_within(bytes, depth.checked_sub(1)?);
    }
    let name = match bytes {
        [0x89, b'P', ..] => "png",
        [0xff, 0xd8, ..] => "jpeg",
        [b'G', b'I', ..] => "gif",
        [b'B', b'M', ..] => "bmp",
        [b'I', b'I', ..] | [b'M', b'M', ..] => "tiff",
        [0, 0, ..] => "ico",
        _ => return None,
    };
    header(name, bytes).map(|header| pixels(header.held))
}

/// What follows `data:` in such an address; `None` for one of another kind.
fn data_address(address: &str) -> Option<Vec<u8>> {
    // Who reads an address leaves these out of it.
    let address: Vec<u8> =
        address.bytes().filter(|byte| !matches!(byte, b'\t' | b'\n' | b'\r')).collect();
    let start = address.iter().take_while(|byte| **byte <= b' ').count();
    let (name, rest) = address[start..].split_at_checked(5)?;
    name.eq_ignore_ascii_case(b"data:").then(|| rest.to_vec())
}

/// What a `data:` address holds that goes on with `rest`.
fn content(rest: &[u8]) -> Option<Vec<u8>> {
    // Another sign is another number of bytes in each alphabet.
    if !rest.is_ascii() {
        return None;
    }
    let comma = rest.iter().position(|byte| *byte == b',')?;
    let (kind, content) = (&rest[..comma], &rest[comma + 1..]);
    let plain = unquoted(content.split(|byte| *byte == b'#').next()?)?;
    if in_base64(kind) { base64(&plain) } else { Some(plain) }
}

/// Whether the kind of a `data:` address says that base64 follows.
fn in_base64(kind: &[u8]) -> bool {
    let kind = kind.trim_ascii_end();
    kind.split_last_chunk::<6>().is_some_and(|(before, name)| {
        name.eq_ignore_ascii_case(b"base64") && before.trim_ascii_end().ends_with(b";")
    })
}

/// `text` with each `%41` as the byte it stands for.
fn unquoted(text: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((byte, after)) = rest.split_first() {
        rest = after;
        if *byte == b'%' {
            // Not `+f`, which is a number too.
            let digits = rest.get(..2).filter(|two| two.iter().all(u8::is_ascii_hexdigit))?;
            let digits = std::str::from_utf8(digits).ok()?;
            plain.push(u8::from_str_radix(digits, 16).ok()?);
            rest = &rest[2..];
        } else {
            plain.push(*byte);
        }
    }
    Some(plain)
}

fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut bits, mut held) = (0_u32, 0_u32);
    let text: Vec<u8> = text.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect();
    for byte in text.trim_ascii_end().split(|byte| *byte == b'=').next()? {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6 | u32::from(value)) & 0xffff;
        held += 6;
        if held >= 8 {
            held -= 8;
            plain.push(u8::try_from(bits >> held & 0xff).ok()?);
        }
    }
    Some(plain)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Catches: only one order of the bytes read, a photo turned by a number
    /// that is no orientation, and a place outside the file followed.
    #[test]
    fn the_way_a_camera_was_held_is_read_from_a_jpeg_alone() {
        let photo = rustnative_conformance::pictures::photo;
        assert_eq!([1, 6, 8].map(|told| orientation(&photo(told))), [1, 6, 8]);
        assert_eq!([0, 9, 600].map(|told| orientation(&photo(told))), [1; 3], "none of them");
        // The same with the low bytes first, after another segment.
        let exif: &[u8] = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let length = u8::try_from(exif.len() + 2).expect("a short one");
        let start = b"\xff\xd8\xff\xe0\0\x04ab\xff\xff\xe1\0";
        let little = [&start[..], &[length], exif].concat();
        assert_eq!(orientation(&little), 6);
        // Whatever is missing or wrong, it is upright.
        for end in 0..little.len() - 2 {
            assert_eq!(orientation(&little[..end]), 1, "cut off after {end}");
        }
        for far in [4_u8, 5, 6, 7] {
            let mut wrong = little.clone();
            wrong[start.len() + 1 + 6 + usize::from(far)] = 0xff;
            assert_eq!(orientation(&wrong), 1, "its list is somewhere else");
        }
        assert_eq!(orientation(b"\x89PNG\r\n\x1a\n"), 1);
    }

    /// A GIF of a screen and frames of these sizes, with no picture in them.
    fn gif_of(screen: (u16, u16), frames: &[(u16, u16)]) -> Vec<u8> {
        let mut gif = b"GIF89a".to_vec();
        let size =
            |(width, height): (u16, u16)| [width.to_le_bytes(), height.to_le_bytes()].concat();
        gif.extend(size(screen));
        gif.extend(*b"\x80\0\0\0\0\0\xff\xff\xff");
        for frame in frames {
            gif.extend(*b"\x21\xf9\x04\0\0\0\0\0\x2c\0\0\0\0");
            gif.extend(size(*frame));
            gif.extend(*b"\x81\0\0\0\0\0\0\0\0\0\0\0\0\x02\x02\x4c\x01\0");
        }
        gif.push(0x3b);
        gif
    }

    /// A bitmap's header, as in an icon.
    fn dib(width: i32, height: i32) -> Vec<u8> {
        let mut dib = 40_u32.to_le_bytes().to_vec();
        dib.extend(width.to_le_bytes());
        dib.extend(height.to_le_bytes());
        dib.resize(40, 0);
        dib
    }

    fn bmp_of(width: i32, height: i32) -> Vec<u8> {
        [b"BM\0\0\0\0\0\0\0\0\x36\0\0\0".to_vec(), dib(width, height)].concat()
    }

    /// A PNG up to the end of its header.
    fn png_of(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(width.to_be_bytes());
        png.extend(height.to_be_bytes());
        png.extend(*b"\x08\x06\0\0\0\0\0\0\0");
        png
    }

    /// A progressive JPEG up to its first scan.
    fn jpeg_of(width: u16, height: u16) -> Vec<u8> {
        let mut jpeg = b"\xff\xd8\xff\xc2\0\x0b\x08".to_vec();
        jpeg.extend(height.to_be_bytes());
        jpeg.extend(width.to_be_bytes());
        jpeg.extend(*b"\x01\x01\x11\0\xff\xda\0\x08\x01\x01\0\0\0\0");
        jpeg
    }

    /// An icon of these pictures; the list says 16 x 16 of each.
    fn ico_of(images: &[Vec<u8>]) -> Vec<u8> {
        let mut ico = vec![0, 0, 1, 0, u8::try_from(images.len()).unwrap(), 0];
        let mut at = 6 + 16 * images.len();
        for image in images {
            ico.extend(*b"\x10\x10\0\0\x01\0\x20\0");
            ico.extend(u32::try_from(image.len()).unwrap().to_le_bytes());
            ico.extend(u32::try_from(at).unwrap().to_le_bytes());
            at += image.len();
        }
        ico.extend(images.concat());
        ico
    }

    /// A TIFF of one page with these entries: a tag, short or not, a value.
    fn tiff_of(little: bool, entries: &[(u16, bool, u32)]) -> Vec<u8> {
        let short = |value: u16| if little { value.to_le_bytes() } else { value.to_be_bytes() };
        let long = |value: u32| if little { value.to_le_bytes() } else { value.to_be_bytes() };
        let mut tiff = if little { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
        tiff.extend(long(8));
        tiff.extend(short(u16::try_from(entries.len()).unwrap()));
        for (tag, is_short, value) in entries {
            tiff.extend(short(*tag));
            tiff.extend(short(if *is_short { 3 } else { 4 }));
            tiff.extend(long(1));
            if *is_short {
                tiff.extend(short(u16::try_from(*value).unwrap()));
                tiff.extend([0, 0]);
            } else {
                tiff.extend(long(*value));
            }
        }
        tiff.extend(long(0));
        tiff
    }

    fn sizes(name: &str, bytes: &[u8]) -> Option<((u32, u32), (u32, u32))> {
        header(name, bytes).map(|header| (header.size, header.held))
    }

    fn alike(size: (u32, u32)) -> ((u32, u32), (u32, u32)) {
        (size, size)
    }

    // L8-F2: what glycin had to decode before it told a size.
    #[test]
    fn each_format_says_its_size_in_its_header() {
        assert_eq!(sizes("png", &png_of(300, 200)), Some(alike((300, 200))));
        assert_eq!(sizes("jpeg", &jpeg_of(300, 200)), Some(alike((300, 200))));
        assert_eq!(sizes("gif", &gif_of((300, 200), &[(300, 200)])), Some(alike((300, 200))));
        assert_eq!(sizes("bmp", &bmp_of(300, 200)), Some(alike((300, 200))));
        assert_eq!(sizes("bmp", &bmp_of(300, -200)), Some(alike((300, 200))), "from the top down");
        assert_eq!(sizes("bmp", &bmp_of(300, i32::MIN)), Some(alike((300, 1 << 31))));
        assert_eq!(sizes("bmp", &bmp_of(-300, 200)), None);
        let old = b"BM\0\0\0\0\0\0\0\0\x1a\0\0\0\x0c\0\0\0\x2c\x01\xc8\0\x01\0\x18\0";
        assert_eq!(sizes("bmp", old), Some(alike((300, 200))), "of the first kind");
        for little in [true, false] {
            for short in [true, false] {
                let page = [(256, short, 300), (257, short, 200)];
                assert_eq!(sizes("tiff", &tiff_of(little, &page)), Some(alike((300, 200))));
            }
        }
        let icon = ico_of(&[dib(32, 64), png_of(256, 256), dib(48, 96)]);
        assert_eq!(sizes("ico", &icon), Some(alike((256, 256))), "the largest");
        assert_eq!(
            sizes("ico", &ico_of(&[dib(48, 96)])),
            Some(alike((48, 48))),
            "without its mask"
        );
    }

    // A small picture held a large one: 326 MiB for a GIF of 16 x 16.
    #[test]
    fn what_is_larger_than_the_picture_is_told_too() {
        let screen = (16, 16);
        let gif = gif_of(screen, &[(8, 8), (8192, 8192), (16, 16)]);
        assert_eq!(sizes("gif", &gif), Some(((16, 16), (8192, 8192))));
        let page = [(256, false, 100), (257, false, 100), (322, false, 8192), (323, false, 4096)];
        assert_eq!(sizes("tiff", &tiff_of(true, &page)), Some(((100, 100), (8192, 4096))));
        assert_eq!(sizes("ico", &ico_of(&[png_of(9000, 9000)])), Some(alike((9000, 9000))));
    }

    #[test]
    fn each_jpeg_in_a_tiff_is_looked_at() {
        let page = |compression, parts, list| {
            let mut page = tiff_of(
                true,
                &[(256, true, 100), (257, true, 100), (259, true, compression), (273, false, list)],
            );
            // How many parts there are: the entry's second field but one.
            let count = 8 + 2 + 3 * 12 + 4;
            page[count] = parts;
            page
        };
        let end = u32::try_from(page(7, 1, 0).len()).unwrap();
        let one = |size: (u16, u16)| [page(7, 1, end), jpeg_of(size.0, size.1)].concat();
        assert_eq!(sizes("tiff", &one((100, 100))), Some(alike((100, 100))));
        assert_eq!(sizes("tiff", &one((9000, 8000))), Some(((100, 100), (9000, 8000))));
        let (small, large) = (jpeg_of(100, 50), jpeg_of(9000, 8000));
        let first = end + 8;
        let second = first + u32::try_from(small.len()).unwrap();
        let list = [first.to_le_bytes(), second.to_le_bytes()].concat();
        let two = [page(7, 2, end), list, small, large].concat();
        assert_eq!(sizes("tiff", &two), Some(((100, 100), (9000, 8000))));
        assert_eq!(sizes("tiff", &page(7, 1, end)), None, "there is no JPEG");
        assert_eq!(sizes("tiff", &page(6, 1, end)), None, "one in pieces");
        assert_eq!(sizes("tiff", &page(8, 1, end)), Some(alike((100, 100))), "of no picture");
        assert_eq!(sizes("tiff", &page(50_001, 1, end)), None, "WebP");
        // The same one again and again, and one behind a comment without end.
        let mut many = page(7, 1, end);
        many[8 + 2 + 3 * 12 + 4..][..4].copy_from_slice(&(PARTS + 1).to_le_bytes());
        let behind = (end + 4 * (PARTS + 1)).to_le_bytes();
        many.extend((0..=PARTS).flat_map(|_| behind));
        many.extend(jpeg_of(100, 100));
        assert_eq!(sizes("tiff", &many), None, "too many");
        let long = [b"\xff\xd8".to_vec(), b"\xff\xfe\0\x02".repeat(PART / 4)].concat();
        let long = [page(7, 1, end), long, jpeg_of(100, 100)[2..].to_vec()].concat();
        assert_eq!(sizes("tiff", &long), None, "too long");
    }

    #[test]
    fn a_header_that_can_be_read_in_two_ways_is_not_read() {
        let page = [(256, false, 100), (257, false, 100)];
        for more in [(256, false, 9000), (257, true, 100), (258, false, 8)] {
            assert_eq!(sizes("tiff", &tiff_of(true, &[page[0], page[1], more])), None, "{more:?}");
        }
        assert_eq!(sizes("tiff", &tiff_of(true, &page[..1])), None, "no height");
        let deep = |bits| [page[0], page[1], (258, true, bits), (277, true, 4)];
        assert_eq!(sizes("tiff", &tiff_of(true, &deep(16))), Some(alike((100, 100))));
        assert_eq!(sizes("tiff", &tiff_of(true, &deep(32))), None, "16 bytes for a pixel");
        let mut stray = gif_of((16, 16), &[(16, 16)]);
        *stray.last_mut().unwrap() = 0x2a;
        assert_eq!(sizes("gif", &stray), None);
        // gdk-pixbuf goes by a guess, and that may be wrong.
        for name in ["png", "jpeg", "bmp", "tiff", "ico", "svg", "webp"] {
            assert_eq!(sizes(name, &gif_of((16, 16), &[(16, 16)])), None, "{name}");
        }
    }

    /// The first bytes of one, `wOF2`.
    const FONT: &str = "data:font/woff2;charset=utf-8;base64,d09GMgABAAAA";

    const HEAD: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="64" height="64">"#;

    fn svg_of(before: &str, body: &str) -> Vec<u8> {
        format!("<?xml version=\"1.0\"?>{before}{HEAD}{body}</svg>").into_bytes()
    }

    fn quoted(bytes: &[u8]) -> String {
        let mut text = String::new();
        for byte in bytes {
            write!(text, "%{byte:02x}").unwrap();
        }
        text
    }

    fn as_base64(bytes: &[u8]) -> String {
        let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for three in bytes.chunks(3) {
            let bits = three.iter().fold(0_u32, |bits, byte| bits << 8 | u32::from(*byte));
            let bits = bits << (8 * (3 - three.len()));
            for index in 0..4 {
                let digit = usize::try_from(bits >> (18 - 6 * index) & 63).unwrap();
                text.push(if index > three.len() { '=' } else { digits[digit].into() });
            }
        }
        text
    }

    // An SVG of 64 x 64 took 724 MiB, for the JPEG in it.
    #[test]
    fn the_pictures_in_an_svg_are_counted_together() {
        let jpeg = format!("data:image/jpeg;base64,{}", as_base64(&jpeg_of(300, 200)));
        let png = format!("data:image/png,{}", quoted(&png_of(10, 10)));
        let show = |address: &str| format!(r#"<image xlink:href="{address}"/>"#);
        let count = |body: &str| embedded(&svg_of("", body));
        assert_eq!(count("<rect/>"), Some(0));
        assert_eq!(count(&show(&jpeg)), Some(60_000));
        assert_eq!(count(&format!("<g>{}{}</g>", show(&jpeg), show(&png))), Some(60_100));
        assert_eq!(count(&format!(r#"<image href="{jpeg}"></image>"#)), Some(60_000));
        assert_eq!(count(&format!(r#"<feImage href="{jpeg}"/>"#)), Some(60_000));
        assert_eq!(count(&format!(r#"<s:image xmlns:s="x" href="{jpeg}"/>"#)), Some(60_000));
        // Each of these is the same address to who reads it.
        for (was, is) in [
            ("data:", "DATA:"),
            ("data:", " da&#10;ta:"),
            ("data:", "&#100;&#x61;ta:"),
            (";base64,", "; Base64 ,"),
            ("base64,/9j", "base64,/ 9\n&#9;j"),
            ("base64,/9j", "base64,%2f9j"),
        ] {
            assert!(jpeg.contains(was));
            assert_eq!(count(&show(&jpeg.replacen(was, is, 1))), Some(60_000), "{is}");
        }
        let inner = svg_of("", &show(&jpeg));
        let within = format!("data:image/svg+xml;base64,{}", as_base64(&inner));
        assert_eq!(count(&show(&within)), Some(60_000), "an SVG in an SVG");
    }

    #[test]
    fn what_an_svg_does_not_load_as_a_picture_is_not_counted() {
        let jpeg = format!("data:image/jpeg;base64,{}", as_base64(&jpeg_of(300, 200)));
        for body in [
            r#"<image href="https://example.org/a.png"/>"#.to_owned(),
            r#"<image href="file:///a.png"/><image href="a.png"/><image href=""/><image/>"#.into(),
            format!("<text>{jpeg}</text>"),
            r#"<style>.a { fill: url(#b); content: "\\201C" } @import "a.css";</style>"#.into(),
            format!("<!-- <image href='{jpeg}'/> -->"),
            format!("<style>@font-face {{ src: url({FONT}) }}</style>"),
            format!(r#"<style>a {{ src: url("{FONT}"), url('{FONT}') }}</style>"#),
            format!("<style></style><text>{jpeg}</text>"),
        ] {
            assert_eq!(embedded(&svg_of("", &body)), Some(0), "{body}");
        }
    }

    #[test]
    fn an_svg_that_cannot_be_read_for_sure_is_not_read() {
        let jpeg = format!("data:image/jpeg;base64,{}", as_base64(&jpeg_of(300, 200)));
        let entity = format!(r#"<!DOCTYPE svg [<!ENTITY pic "{jpeg}">]>"#);
        let default = format!(r#"<!DOCTYPE svg [<!ATTLIST image href CDATA "{jpeg}">]>"#);
        let built = r#"<!DOCTYPE svg [<!ENTITY % a "<!ENTITY b 'c'>"> %a;]>"#;
        let latin = jpeg.replace("base64", "a=\u{e9};base64");
        let latin = format!(r#"<image href="{latin}"/>"#);
        // A comment of one byte, which three signs are to a decoder.
        let signed = quoted(&jpeg_of(300, 200)[2..]);
        let signed = format!(r#"<image href="data:image/jpeg,%ff%d8%ff%fe%00%03%+f{signed}"/>"#);
        for (before, body) in [
            ("", latin.as_str()),
            ("", signed.as_str()),
            (entity.as_str(), r#"<image href="&pic;"/>"#),
            (entity.as_str(), "&pic;"),
            (default.as_str(), "<image/>"),
            (built, "<image/>"),
            ("", r#"<image href="data:image/webp;base64,UklGRg=="/>"#),
            ("", r#"<image href="data:image/png;base64,!"/>"#),
            ("", r#"<image href="data:image/png"/>"#),
            ("", r#"<image href="a" href="b"/>"#),
            ("", r#"<g id="a"#),
        ] {
            assert_eq!(embedded(&svg_of(before, body)), None, "{before} {body}");
        }
        let text = String::from_utf8(svg_of("", "")).unwrap();
        let utf_16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(embedded(&utf_16), None);
        let named = |name: &str| text.replace("?>", &format!(" encoding=\"{name}\"?>"));
        for name in ["UTF-7", "UTF-16", "GBK", "Shift_JIS", "LATIN-GREEK-1"] {
            assert_eq!(embedded(named(name).as_bytes()), None, "{name}");
        }
        // The files of libwacom say ASCII.
        for name in [
            "UTF-8",
            "UTF8",
            "ASCII",
            "US-ASCII",
            "ANSI_X3.4-1968",
            "ISO-8859-1",
            "ISO8859-15",
            "ISO_8859-1",
            "ISO-LATIN-1",
            "latin1",
            "windows-1252",
            "CP1252",
        ] {
            for name in [name.to_owned(), name.to_ascii_lowercase()] {
                assert_eq!(embedded(named(&name).as_bytes()), Some(0), "{name}");
            }
        }
        assert_eq!(embedded(b"<html/>"), None);
        assert_eq!(embedded(b"\x1f\x8b\x08"), None, "a packed one");
        // As drawing programs write them.
        let honest = r#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [<!ENTITY ns_ai "http://ns.adobe.com/AdobeIllustrator/10.0/"> <!ATTLIST svg xmlns:a CDATA #IMPLIED>]>"#;
        let body = r#"<g xmlns:x="&ns_ai;"><foreignObject requiredExtensions="&ns_ai;"/>a &amp; b&#169;</g>"#;
        assert_eq!(embedded(&svg_of(honest, body)), Some(0));
        // One in another, and so on without an end.
        let mut deep = svg_of("", "");
        for _ in 0..DEPTH {
            deep = svg_of("", &format!(r#"<image href="data:,{}"/>"#, quoted(&deep)));
        }
        assert_eq!(embedded(&deep), Some(0));
        let deep = svg_of("", &format!(r#"<image href="data:,{}"/>"#, quoted(&deep)));
        assert_eq!(embedded(&deep), None);
    }

    // Seen on Ubuntu: glycin took more than 720 MiB for the JPEG in each.
    #[test]
    fn an_svg_that_loads_another_from_elsewhere_is_not_read() {
        let inner = as_base64(&svg_of("", ""));
        let data = format!("data:image/svg+xml;base64,{inner}");
        let both = format!("{FONT}) url({data}");
        let ways = [
            format!(r#"<use href="{data}#a"/>"#),
            format!(r#"<rect fill="url({data}#a)"/>"#),
            format!(r#"<rect style="fill: url('{data}#a')"/>"#),
            format!(r#"<image path="{data}"/>"#),
            format!(r#"<image href="a {data}"/>"#),
            format!("<style>rect {{ fill: url({data}#a) }}</style>"),
            format!("<style><![CDATA[@import '{data}';]]></style>"),
            format!("<s:style xmlns:s='http://www.w3.org/2000/svg'>@import '{data}';</s:style>"),
            format!("<style>@import url({both});</style>"),
            format!("<style>@import '{}';</style>", data.replace("data", "da<!-- -->t&#97;")),
            format!("<style>@import '{}';</style>", data.replace("data", "\\64 ata")),
            format!("<style>@import '{}';</style>", data.replace("data", "\\000064\nat\\\na")),
            format!("<style>@import '{}';</style>", data.replace("data", "da\\ta")),
            format!("<style>@import '{}';</style>", data.replace("data", "da<g>x</g>ta")),
            format!("<style><style/><style></style>@import '{data}';</style>"),
            format!(r#"<x:include href="{}" parse="xml"/>"#, "a.svg"),
            "<style>@import 'data:font/woff2;base64,PHN2ZyB4'</style>".into(),
            "<style>@import 'data:font/woff2,d09GMgABAAAA'</style>".into(),
        ];
        for body in ways {
            assert_eq!(embedded(&svg_of("", &body)), None, "{body}");
        }
        for (before, body) in [
            (format!("<!DOCTYPE svg [<!ENTITY e 'url({data}#a)'>]>"), r#"<rect fill="&e;"/>"#),
            ("<!DOCTYPE svg [<!ENTITY e 'dat'>]>".into(), r#"<rect fill="url(&e;a:,b)"/>"#),
            ("<!DOCTYPE svg [<!ENTITY e 'a'>]>".into(), r#"<rect fill="&e;&e;"/>"#),
            ("<!DOCTYPE svg [<!ENTITY e 'a'>]>".into(), r#"<image href="&e;"/>"#),
            ("<!DOCTYPE svg [<!ENTITY e 'a'>]>".into(), "<style>&e;</style>"),
            ("<!DOCTYPE svg [<!ENTITY e 'da&#116;a:,b'>]>".into(), r#"<rect fill="&e;"/>"#),
            (format!("<!DOCTYPE svg [<!ATTLIST rect fill CDATA 'url({data})'>]>"), "<rect/>"),
            ("<!DOCTYPE svg SYSTEM ' DATA:,b'>".into(), "<rect/>"),
            (format!("<?xml-stylesheet href='{data}'?>"), "<rect/>"),
        ] {
            assert_eq!(embedded(&svg_of(&before, body)), None, "{before} {body}");
        }
    }

    // Any bytes at all may come from the network: nothing may panic, or go on
    // for ever.
    #[test]
    fn every_header_cut_off_or_changed_in_a_byte_is_read_to_an_end() {
        let jpeg = jpeg_of(300, 200);
        let svg = svg_of(
            r#"<!DOCTYPE svg [<!ENTITY a "b">]>"#,
            &format!(r#"<image href="data:image/jpeg;base64,{}"/>"#, as_base64(&jpeg)),
        );
        let page = [(256, false, 300), (257, true, 200), (258, true, 8), (277, true, 3)];
        let strip = [page[0], page[1], (259, true, 7), (273, false, 8 + 2 + 4 * 12 + 4)];
        let good = [
            ("png", png_of(300, 200)),
            ("jpeg", jpeg),
            ("gif", gif_of((300, 200), &[(300, 200), (30, 20)])),
            ("bmp", bmp_of(300, 200)),
            ("tiff", tiff_of(true, &page)),
            ("tiff", [tiff_of(true, &strip), jpeg_of(300, 200)].concat()),
            ("ico", ico_of(&[dib(48, 96), png_of(256, 256)])),
            ("svg", svg),
        ];
        for (name, whole) in good {
            let read = |bytes: &[u8]| {
                if name == "svg" {
                    embedded(bytes).is_some()
                } else {
                    header(name, bytes).is_some()
                }
            };
            assert!(read(&whole), "{name}");
            for end in 0..whole.len() {
                read(&whole[..end]);
            }
            for at in 0..whole.len() {
                for byte in [0, 1, 0x7f, 0x80, 0xff, whole[at] ^ 1, whole[at] ^ 0x80] {
                    let mut changed = whole.clone();
                    changed[at] = byte;
                    read(&changed);
                }
            }
        }
    }
}
