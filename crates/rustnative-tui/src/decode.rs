//! Terminal input, decoded (`PLAN.md` Milestone 38: "input that arrives as
//! escape sequences").
//!
//! Every terminal this backend runs on — a Unix terminal through `termios`,
//! the Windows console in virtual-terminal input mode, a terminal over SSH
//! or a serial line — delivers input as one byte stream. The [`Decoder`]
//! turns it into [`InputEvent`]s:
//!
//! | Bytes | Event |
//! |---|---|
//! | UTF-8 text | a [`Key`] per character, with the text it produces |
//! | C0 controls | Enter, Tab, Backspace, Escape, and Ctrl+letter |
//! | `ESC` + a key | that key with Alt |
//! | `CSI … ~`, `CSI 1;m A`, `SS3 P` … | navigation and function keys, with xterm modifiers |
//! | `CSI code;m u` | the kitty keyboard protocol (Escape and Ctrl+I are then unambiguous) |
//! | `CSI 27;m;code ~` | xterm's `modifyOtherKeys` |
//! | `CSI 200~ … CSI 201~` | one [`InputEvent::Paste`] |
//! | `CSI < b;x;y M/m` | SGR mouse: press, release, drag, motion, wheel |
//! | `CSI I`, `CSI O` | focus in, focus out |
//! | `CSI ? … c`, `CSI ? m;s $ y`, `CSI ? f u`, `OSC 52`, `OSC 11` | replies to [`crate::probe`]'s questions |
//!
//! What a terminal cannot tell apart, it cannot report, and that is a
//! capability answer rather than a bug: without the kitty protocol, Ctrl+I
//! is Tab, Ctrl+M is Enter, Ctrl+H is Ctrl+Backspace, Ctrl+[ is Escape,
//! and Ctrl+Shift+letter is Ctrl+letter (`docs/tui.md` records which
//! terminals report what).
//!
//! A lone `ESC` is ambiguous until the next byte arrives or does not: the
//! decoder holds it, and the loop calls [`Decoder::flush`] once
//! [`ESCAPE_TIMEOUT`] passes with nothing after it. A sequence that a slow
//! link cuts there, or after `ESC [`, has been taken for a key by then; what
//! comes of it within [`PASTE_TIMEOUT`] is still read as the sequence it is,
//! and never typed. Cut anywhere later, nobody could have typed it, and it is
//! waited for as long. One rest cannot be told from a key: a single byte (the
//! `A` of `ESC [ A`) with no other sequence behind it.
//!
//! Hidden, and no promise: it is public for the fuzz target and this crate's tests.

use std::time::Duration;

use rustnative_core::{Color, KeyCode, KeyModifiers};

/// How long a lone `ESC` waits for a sequence to follow it before it is the
/// Escape key, and `ESC [` before it is Alt+`[`.
pub const ESCAPE_TIMEOUT: Duration = Duration::from_millis(40);

/// How long an open bracketed paste waits for more bytes before it ends
/// with what has arrived: a dropped `ESC[201~` (a disconnect mid-paste, a
/// multiplexer bug) must not leave the UI deaf to keys (L6-F4). A paste
/// stalled this long is broken; the bytes after it are input again. The
/// trade-off: over a link that stalls longer than this mid-paste (a poor
/// SSH connection), the rest of the paste is read as keystrokes, and a
/// line break in it as Enter. Shorter keeps the UI responsive after a lost
/// marker; longer keeps slow pastes whole.
pub const PASTE_TIMEOUT: Duration = Duration::from_millis(500);

/// The most bytes one [`InputEvent::Paste`] carries: a longer paste arrives
/// as several, in order, so what the decoder holds stays bounded.
pub const MAX_PASTE_CHUNK: usize = 1 << 20;

/// The longest control sequence held while waiting for its final byte; a
/// longer one is dropped, up to and with that byte. Real ones are a few
/// dozen bytes.
pub const MAX_SEQUENCE: usize = 256;

/// The longest string (OSC, DCS, …) held while waiting for its end: a
/// clipboard, in base64. A longer one is dropped, up to and with its end:
/// none of it is ever typed.
const MAX_STRING: usize = 1 << 20;

/// Whether a key event is a press, an auto-repeat, or a release (the last
/// two only from terminals that report them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyKind {
    /// Pressed.
    #[default]
    Press,
    /// Held, repeating.
    Repeat,
    /// Released.
    Release,
}

/// One key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    /// Which key.
    pub code: KeyCode,
    /// The modifiers held.
    pub modifiers: KeyModifiers,
    /// The text it types, if it types any.
    pub text: Option<String>,
    /// Press, repeat, or release.
    pub kind: KeyKind,
}

impl Key {
    /// `code` with no modifiers and no text.
    #[must_use]
    pub fn new(code: KeyCode) -> Self {
        Self { code, modifiers: KeyModifiers::default(), text: None, kind: KeyKind::Press }
    }

    /// With `modifiers`.
    #[must_use]
    pub const fn with(mut self, modifiers: KeyModifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    fn typing(code: KeyCode, text: impl Into<String>) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::default(),
            text: Some(text.into()),
            kind: KeyKind::Press,
        }
    }
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// The primary button.
    Left,
    /// The middle button.
    Middle,
    /// The secondary button.
    Right,
    /// A further button (8–11 in the SGR protocol).
    Other(u8),
}

/// What the mouse did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MouseKind {
    /// A button went down.
    Down(MouseButton),
    /// A button came up (`None` when the terminal does not say which).
    Up(Option<MouseButton>),
    /// The pointer moved with a button held.
    Drag(MouseButton),
    /// The pointer moved with no button held.
    Move,
    /// The wheel turned one notch: (horizontal, vertical), down and right
    /// positive.
    Wheel(i8, i8),
}

/// A mouse event, at a 0-based cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Mouse {
    /// What happened.
    pub kind: MouseKind,
    /// The column.
    pub column: u16,
    /// The row.
    pub row: u16,
    /// The modifiers held.
    pub modifiers: KeyModifiers,
}

/// A terminal's answer to a question the backend asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reply {
    /// Primary device attributes (DA1): the terminal's conformance level
    /// and features (`4` sixel, `22` colour, `52` clipboard …).
    PrimaryAttributes(Vec<u16>),
    /// A DEC private mode's state (DECRQM): 0 not recognized, 1 set, 2
    /// reset, 3 permanently set, 4 permanently reset.
    Mode {
        /// The mode.
        mode: u16,
        /// Its state.
        state: u8,
    },
    /// The kitty keyboard protocol's current flags.
    KittyKeyboard(u16),
    /// The clipboard's text (OSC 52).
    Clipboard(String),
    /// The terminal's default background colour (OSC 11).
    Background(Color),
}

/// One decoded input.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputEvent {
    /// A key.
    Key(Key),
    /// Pasted text, whole (bracketed paste).
    Paste(String),
    /// The mouse.
    Mouse(Mouse),
    /// The terminal gained (`true`) or lost focus.
    Focus(bool),
    /// An answer to a probe.
    Reply(Reply),
}

/// The stateful decoder: feed it bytes as they arrive.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: Vec<u8>,
    paste: Option<Vec<u8>>,
    /// The sequence that grew too long, or the string a key came in the middle
    /// of, whose rest is dropped as it comes.
    dropping: Option<TooLong>,
    /// How far the unfinished string the buffer starts with was searched
    /// for its end.
    searched: usize,
    /// What a flush took for a key though a sequence may begin so, until the
    /// next bytes say.
    begun: Option<Vec<u8>>,
}

const PASTE_END: &[u8] = b"\x1b[201~";

/// A sequence longer than the decoder holds, or a string with a key in it.
#[derive(Debug, Clone, Copy)]
enum TooLong {
    /// OSC, DCS, APC, or PM: up to BEL or ST.
    String,
    /// CSI: up to its final byte.
    Control,
}

impl TooLong {
    /// How many of `bytes` are still part of the sequence, and whether it
    /// ended there: with its own end, or before a byte that cannot be in it
    /// (an `ESC` starts the next one). A key in a string does not end it.
    fn rest(self, bytes: &[u8], flush: bool) -> (usize, bool) {
        let end = bytes.iter().position(|byte| match self {
            Self::String => matches!(byte, 0x07 | 0x1B) || is_key_in_string(*byte),
            Self::Control => !(0x20..=0x3F).contains(byte),
        });
        let Some(end) = end else { return (bytes.len(), flush) };
        match (self, bytes[end], bytes.get(end + 1)) {
            (Self::String, 0x07, _) | (Self::Control, 0x40..=0x7E, _) => (end + 1, true),
            (Self::String, 0x1B, Some(b'\\')) => (end + 2, true),
            (Self::String, key, _) if is_key_in_string(key) => (end, false),
            // Whether the `ESC` starts its end, the next byte says; with none,
            // it is half of an end, not the Escape key.
            (Self::String, 0x1B, None) => (if flush { end + 1 } else { end }, flush),
            _ => (end, true),
        }
    }
}

/// Whether `byte` is a key wherever it comes in a string: a control character
/// that does not end one and is no line break or tab, at which a terminal may
/// break what it sends. A string that lost its end would take Ctrl+C with it.
const fn is_key_in_string(byte: u8) -> bool {
    matches!(byte, 0x00..=0x1F) && !matches!(byte, 0x07 | b'\t' | b'\n' | b'\r' | 0x1B)
}

/// Whether the unfinished string `bytes` starts with can be a terminal's
/// reply, by its third byte: an OSC one starts with its number, a DCS one
/// with a parameter, a private marker, or an intermediate, a graphics one
/// with `G`. Anything else is Alt and a key, and the keys after it.
const fn can_be_reply(bytes: &[u8]) -> bool {
    matches!(
        bytes,
        [0x1B, b']', b'0'..=b'9', ..]
            | [0x1B, b'P', b'0'..=b'9' | b'>' | b'!' | b'$' | b'+', ..]
            | [0x1B, b'_', b'G', ..]
    )
}

/// Whether `bytes`, which are unfinished, are more than a person types while
/// the rest is awaited: a string that can be a reply, a control sequence with
/// a parameter, or part of a character.
fn is_no_key(bytes: &[u8]) -> bool {
    can_be_reply(bytes)
        || matches!(bytes, [0x1B, b'[', 0x20..=0x3F, ..])
        || matches!(bytes, [first, ..] | [0x1B, first, ..] if *first >= 0xC0)
}

/// Whether `rest`, which came after a flush had taken `begun` for a key, is
/// the rest of the sequence that began there. What a person types ahead must
/// not be: it has to have the whole of a sequence known here, or what only a
/// report or an answer has. The shortest, `ESC [ A` and `ESC O P`, are what may
/// be typed as well: such a rest counts alone, after `ESC` by itself, or when
/// another sequence follows it, for what a stall held up comes all at once.
fn is_rest_of(begun: &[u8], rest: &[u8]) -> bool {
    let bytes = [begun, rest].concat();
    let ended = |body: &[u8]| body.iter().any(|byte| matches!(byte, 0x07 | 0x1B));
    let is_apart = |after: &[u8]| after.first().map_or(begun.len() == 1, |next| *next == 0x1B);
    match bytes.as_slice() {
        [0x1B, b'[', b'<' | b'?', b'0'..=b'9', ..] => true,
        [0x1B, b'[', body @ ..] => {
            let end = body.iter().position(|byte| !(0x20..=0x3F).contains(byte));
            let mut decoder = Decoder::new();
            let whole = end.filter(|end| {
                (0x40..=0x7E).contains(&body[*end]) && (*end > 0 || is_apart(&body[1..]))
            });
            whole.is_some_and(|end| {
                body.starts_with(b"200~") || !decoder.feed(&bytes[..=2 + end]).is_empty()
            })
        }
        [0x1B, b'O', last, after @ ..] => {
            matches!(last, b'A'..=b'D' | b'F' | b'H' | b'M' | b'P'..=b'S') && is_apart(after)
        }
        [0x1B, b']', body @ ..] => {
            // The answers [`reply_of`] reads: any other number may be typed.
            body.starts_with(b"11;") || body.starts_with(b"52;")
        }
        [0x1B, b'P' | b'_', body @ ..] => can_be_reply(&bytes) && ended(body),
        _ => false,
    }
}

/// What a string that never got its end was: a reply, dropped, or keys.
fn cut_short(bytes: &[u8]) -> Parsed {
    if can_be_reply(bytes) {
        Parsed::Done(bytes.len(), Vec::new())
    } else {
        Parsed::Done(2, vec![alt(printable(char::from(bytes[1])))])
    }
}

enum Parsed {
    /// Consumed this many bytes, producing these events.
    Done(usize, Vec<InputEvent>),
    /// More bytes are needed.
    Incomplete,
}

fn modifiers_from(param: u16) -> KeyModifiers {
    let bits = param.saturating_sub(1);
    KeyModifiers {
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        ctrl: bits & 4 != 0,
        meta: bits & 8 != 0 || bits & 32 != 0,
    }
}

fn function_tilde(code: u16) -> Option<KeyCode> {
    Some(match code {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::Function(u8::try_from(code - 10).ok()?),
        17..=21 => KeyCode::Function(u8::try_from(code - 11).ok()?),
        23..=26 => KeyCode::Function(u8::try_from(code - 12).ok()?),
        28 | 29 => KeyCode::Function(u8::try_from(code - 13).ok()?),
        31..=34 => KeyCode::Function(u8::try_from(code - 14).ok()?),
        _ => return None,
    })
}

/// A Unicode key code (kitty's and `modifyOtherKeys`'), as a key; `None` for a
/// key that is none here (Caps Lock, a media key, a modifier by itself). The
/// keypad's keys are those they do the work of.
fn unicode_key(code: u32) -> Option<KeyCode> {
    Some(match code {
        9 => KeyCode::Tab,
        13 | 57_414 => KeyCode::Enter,
        27 => KeyCode::Escape,
        32 => KeyCode::Space,
        8 | 127 => KeyCode::Backspace,
        // kitty's functional keys, in the private-use area.
        57_348 | 57_425 => KeyCode::Insert,
        57_349 | 57_426 => KeyCode::Delete,
        57_350 | 57_417 => KeyCode::ArrowLeft,
        57_351 | 57_418 => KeyCode::ArrowRight,
        57_352 | 57_419 => KeyCode::ArrowUp,
        57_353 | 57_420 => KeyCode::ArrowDown,
        57_354 | 57_421 => KeyCode::PageUp,
        57_355 | 57_422 => KeyCode::PageDown,
        57_356 | 57_423 => KeyCode::Home,
        57_357 | 57_424 => KeyCode::End,
        57_364..=57_398 => KeyCode::Function(u8::try_from(code - 57_363).ok()?),
        // The keypad's digits and signs, in the protocol's order.
        57_399..=57_416 => {
            let sign = b"0123456789./*-+\r=,"[usize::try_from(code - 57_399).ok()?];
            KeyCode::Character(char::from(sign))
        }
        // The rest of the area the protocol numbers its keys in.
        57_344..=63_743 => return None,
        _ => KeyCode::Character(char::from_u32(code)?),
    })
}

fn control_key(byte: u8) -> Key {
    let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
    match byte {
        0x00 => Key::new(KeyCode::Space).with(ctrl),
        0x08 => Key::new(KeyCode::Backspace).with(ctrl),
        0x09 => Key::typing(KeyCode::Tab, "\t"),
        0x0A | 0x0D => Key::new(KeyCode::Enter),
        0x1B => Key::new(KeyCode::Escape),
        0x7F => Key::new(KeyCode::Backspace),
        0x01..=0x1A => Key::new(KeyCode::Character(char::from(b'a' + byte - 1))).with(ctrl),
        0x1C => Key::new(KeyCode::Character('\\')).with(ctrl),
        0x1D => Key::new(KeyCode::Character(']')).with(ctrl),
        0x1E => Key::new(KeyCode::Character('^')).with(ctrl),
        _ => Key::new(KeyCode::Character('_')).with(ctrl),
    }
}

fn printable(character: char) -> Key {
    let code = if character == ' ' { KeyCode::Space } else { KeyCode::Character(character) };
    let mut key = Key::typing(code, character.to_string());
    key.modifiers.shift = character.is_uppercase();
    key
}

fn utf8_length(first: u8) -> usize {
    match first {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Splits CSI parameters: `;` between parameters, `:` between their parts.
fn params(raw: &[u8]) -> Vec<Vec<u16>> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(|byte| *byte == b';')
        .map(|param| {
            param
                .split(|byte| *byte == b':')
                .map(|part| {
                    std::str::from_utf8(part).ok().and_then(|text| text.parse().ok()).unwrap_or(0)
                })
                .collect()
        })
        .collect()
}

fn first(params: &[Vec<u16>], index: usize) -> Option<u16> {
    params.get(index).and_then(|param| param.first().copied())
}

/// Decodes standard base64 (padding optional); `None` on any other byte.
#[must_use]
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| -> Option<u32> {
        Some(u32::from(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    };
    let bytes: Vec<u8> = text.bytes().filter(|byte| *byte != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut accumulated = 0_u32;
        for (index, byte) in chunk.iter().enumerate() {
            accumulated |= value(*byte)? << (18 - 6 * index);
        }
        let produced = chunk.len().saturating_sub(1);
        for index in 0..produced {
            out.push(u8::try_from((accumulated >> (16 - 8 * index)) & 0xFF).ok()?);
        }
    }
    Some(out)
}

/// Encodes `bytes` as standard base64 with padding.
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let accumulated = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |acc, (index, byte)| acc | (u32::from(*byte) << (16 - 8 * index)));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[((accumulated >> (18 - 6 * index)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn parse_hex_channel(text: &str) -> Option<u8> {
    let value = u32::from_str_radix(text, 16).ok()?;
    let digits = u32::try_from(text.len()).ok()?;
    if digits == 0 || digits > 4 {
        return None;
    }
    let max = (1_u32 << (4 * digits)) - 1;
    u8::try_from(value * 255 / max).ok()
}

impl Decoder {
    /// A decoder with nothing buffered.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether bytes are held waiting for the rest of a sequence (or for
    /// [`ESCAPE_TIMEOUT`] to make a lone `ESC` the Escape key), or a
    /// bracketed paste is open.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.paste.is_some() || self.dropping.is_some() || !self.buffer.is_empty()
    }

    /// How long after the last bytes arrived [`Decoder::flush`] is due:
    /// [`PASTE_TIMEOUT`] while a paste is open, or what nobody types (a mouse
    /// report, an answer: a clipboard is as long as a paste), and after a flush
    /// that took the beginning of a sequence for a key; [`ESCAPE_TIMEOUT`]
    /// while what is held may be a key; and `None` when nothing is awaited.
    #[must_use]
    pub fn pending_timeout(&self) -> Option<Duration> {
        if self.paste.is_some()
            || self.dropping.is_some()
            || self.begun.is_some()
            || is_no_key(&self.buffer)
        {
            Some(PASTE_TIMEOUT)
        } else if self.buffer.is_empty() {
            None
        } else {
            Some(ESCAPE_TIMEOUT)
        }
    }

    /// Decodes `bytes`, returning every event they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InputEvent> {
        if let Some(begun) = self.begun.take()
            && is_rest_of(&begun, bytes)
        {
            self.buffer = begun;
        }
        self.buffer.extend_from_slice(bytes);
        self.drain(false)
    }

    /// The timeout passed with bytes held: an open paste ends with what has
    /// arrived, a lone `ESC` is the Escape key and `ESC [` is Alt+`[`, and an
    /// unfinished sequence that nobody types is dropped.
    pub fn flush(&mut self) -> Vec<InputEvent> {
        let mut events = Vec::new();
        if let Some(paste) = self.paste.take() {
            events.push(paste_event(&paste));
            // All that is held beside a paste is the beginning of its end.
            self.buffer.clear();
        }
        self.begun =
            matches!(self.buffer.as_slice(), [0x1B] | [0x1B, b'[' | b'O' | b']' | b'P' | b'_'])
                .then(|| self.buffer.clone());
        events.extend(self.drain(true));
        self.dropping = None;
        events
    }

    fn drain(&mut self, flush: bool) -> Vec<InputEvent> {
        let mut events = Vec::new();
        let mut at = 0;
        while at < self.buffer.len() {
            if let Some(sequence) = self.dropping {
                let (length, ended) = sequence.rest(&self.buffer[at..], flush);
                at += length;
                if ended {
                    self.dropping = None;
                    continue;
                }
                let Some(&byte) = self.buffer.get(at).filter(|byte| is_key_in_string(**byte))
                else {
                    break;
                };
                events.push(InputEvent::Key(control_key(byte)));
                at += 1;
                continue;
            }
            if let Some(paste) = &mut self.paste {
                let rest = &self.buffer[at..];
                if let Some(end) = rest.windows(PASTE_END.len()).position(|w| w == PASTE_END) {
                    paste.extend_from_slice(&rest[..end]);
                    events.extend(take_pieces(paste));
                    events.push(paste_event(paste));
                    self.paste = None;
                    at += end + PASTE_END.len();
                    continue;
                }
                // Keep what might be the start of the end marker.
                let keep = (1..PASTE_END.len())
                    .rev()
                    .find(|len| rest.len() >= *len && rest.ends_with(&PASTE_END[..*len]))
                    .unwrap_or(0);
                paste.extend_from_slice(&rest[..rest.len() - keep]);
                events.extend(take_pieces(paste));
                at = self.buffer.len() - keep;
                break;
            }
            match self.parse(at, flush) {
                Parsed::Done(length, produced) => {
                    at += length.max(1);
                    events.extend(produced);
                }
                Parsed::Incomplete => break,
            }
        }
        self.buffer.drain(..at);
        events
    }

    fn parse(&mut self, at: usize, flush: bool) -> Parsed {
        let bytes = &self.buffer[at..];
        let byte = bytes[0];
        match byte {
            0x1B => self.escape(at, flush),
            0x00..=0x1F | 0x7F => Parsed::Done(1, vec![InputEvent::Key(control_key(byte))]),
            _ => {
                let length = utf8_length(byte);
                if bytes.len() < length && !flush {
                    return Parsed::Incomplete;
                }
                let length = length.min(bytes.len());
                match std::str::from_utf8(&bytes[..length]) {
                    Ok(text) => {
                        let events = text.chars().map(|c| InputEvent::Key(printable(c))).collect();
                        Parsed::Done(length, events)
                    }
                    // Not UTF-8 (a terminal in a legacy encoding): one
                    // replacement character, never a crash.
                    Err(_) => Parsed::Done(1, vec![InputEvent::Key(printable('\u{FFFD}'))]),
                }
            }
        }
    }

    fn escape(&mut self, at: usize, flush: bool) -> Parsed {
        let bytes = &self.buffer[at..];
        let Some(&next) = bytes.get(1) else {
            return if flush {
                Parsed::Done(1, vec![InputEvent::Key(Key::new(KeyCode::Escape))])
            } else {
                Parsed::Incomplete
            };
        };
        match next {
            b'[' => self.csi(at, flush),
            b'O' => match bytes.get(2) {
                None if !flush => Parsed::Incomplete,
                None | Some(0x00..=0x1F | 0x7F) => Parsed::Done(2, vec![alt(printable('O'))]),
                Some(&final_byte) => {
                    let code = match final_byte {
                        b'P' => Some(KeyCode::Function(1)),
                        b'Q' => Some(KeyCode::Function(2)),
                        b'R' => Some(KeyCode::Function(3)),
                        b'S' => Some(KeyCode::Function(4)),
                        b'A' => Some(KeyCode::ArrowUp),
                        b'B' => Some(KeyCode::ArrowDown),
                        b'C' => Some(KeyCode::ArrowRight),
                        b'D' => Some(KeyCode::ArrowLeft),
                        b'H' => Some(KeyCode::Home),
                        b'F' => Some(KeyCode::End),
                        b'M' => Some(KeyCode::Enter),
                        _ => None,
                    };
                    let event = code.map_or_else(
                        || InputEvent::Key(Key::new(KeyCode::Unknown(u32::from(final_byte)))),
                        |code| InputEvent::Key(Key::new(code)),
                    );
                    Parsed::Done(3, vec![event])
                }
            },
            b']' | b'P' | b'_' | b'^' => self.string(at, flush),
            0x1B => {
                // ESC ESC: Alt+Escape, unless a sequence follows the second.
                if bytes.len() == 2 && !flush {
                    return Parsed::Incomplete;
                }
                if matches!(bytes.get(2), Some(b'[' | b'O')) {
                    return Parsed::Done(1, vec![InputEvent::Key(Key::new(KeyCode::Escape))]);
                }
                Parsed::Done(2, vec![alt(Key::new(KeyCode::Escape))])
            }
            _ => {
                // Alt + the key that follows.
                match self.parse(at + 1, flush) {
                    Parsed::Done(length, events) => {
                        let events = events
                            .into_iter()
                            .map(|event| match event {
                                InputEvent::Key(key) => alt(key),
                                other => other,
                            })
                            .collect();
                        Parsed::Done(length + 1, events)
                    }
                    Parsed::Incomplete => Parsed::Incomplete,
                }
            }
        }
    }

    /// OSC, DCS, APC, and PM strings, up to BEL or ST. One with a key in it is
    /// no answer: the key counts at once, and the rest is dropped.
    fn string(&mut self, at: usize, flush: bool) -> Parsed {
        let bytes = &self.buffer[at..];
        let mut index = std::mem::take(&mut self.searched).max(2);
        while index < bytes.len() {
            if index > MAX_STRING {
                self.dropping = Some(TooLong::String);
                return Parsed::Done(index, Vec::new());
            }
            if bytes[index] == 0x07 {
                let body = bytes[2..index].to_vec();
                return Parsed::Done(index + 1, reply_of(bytes[1], &body));
            }
            if bytes[index] == 0x1B {
                match bytes.get(index + 1) {
                    Some(b'\\') => {
                        let body = bytes[2..index].to_vec();
                        return Parsed::Done(index + 2, reply_of(bytes[1], &body));
                    }
                    None if !flush => return Parsed::Incomplete,
                    // Half of the end that never came, not the Escape key.
                    None if can_be_reply(bytes) => return cut_short(bytes),
                    _ => return cut_short(&bytes[..index]),
                }
            }
            if is_key_in_string(bytes[index]) {
                if !can_be_reply(bytes) {
                    return cut_short(bytes);
                }
                self.dropping = Some(TooLong::String);
                return Parsed::Done(index, Vec::new());
            }
            index += 1;
        }
        if flush {
            return cut_short(bytes);
        }
        self.searched = index;
        Parsed::Incomplete
    }

    fn csi(&mut self, at: usize, flush: bool) -> Parsed {
        let bytes = &self.buffer[at..];
        let mut index = 2;
        while index < bytes.len() && index <= MAX_SEQUENCE && (0x20..=0x3F).contains(&bytes[index])
        {
            index += 1;
        }
        if index > MAX_SEQUENCE {
            // Never a real sequence: drop it rather than hold it, and the
            // rest of it as it comes.
            self.dropping = Some(TooLong::Control);
            return Parsed::Done(index, Vec::new());
        }
        let Some(&final_byte) = bytes.get(index) else {
            return if flush && index > 2 {
                // Nobody types this: its end was lost on the way.
                Parsed::Done(index, Vec::new())
            } else if flush {
                // ESC [ with nothing after it: Alt+[.
                Parsed::Done(2, vec![alt(printable('['))])
            } else {
                Parsed::Incomplete
            };
        };
        if !(0x40..=0x7E).contains(&final_byte) {
            // Not a sequence after all: drop the introducer.
            return Parsed::Done(2, Vec::new());
        }
        let body = &bytes[2..index];
        let (private, body) = match body.first() {
            Some(marker @ (b'?' | b'<' | b'>' | b'=')) => (Some(*marker), &body[1..]),
            _ => (None, body),
        };
        let intermediates: Vec<u8> =
            body.iter().copied().filter(|b| (0x20..=0x2F).contains(b)).collect();
        let raw: Vec<u8> = body.iter().copied().filter(|b| (0x30..=0x3F).contains(b)).collect();
        let params = params(&raw);
        let length = index + 1;
        if private.is_none() && final_byte == b'~' && first(&params, 0) == Some(200) {
            self.paste = Some(Vec::new());
            return Parsed::Done(length, Vec::new());
        }
        Parsed::Done(length, csi_event(private, &intermediates, &params, final_byte))
    }
}

/// A paste's text, with its line breaks as `\n`.
fn paste_event(bytes: &[u8]) -> InputEvent {
    InputEvent::Paste(String::from_utf8_lossy(bytes).replace("\r\n", "\n").replace('\r', "\n"))
}

/// Takes [`MAX_PASTE_CHUNK`]-sized pieces off the front of an open paste,
/// each cut where it splits neither a character nor a `\r\n`.
fn take_pieces(paste: &mut Vec<u8>) -> Vec<InputEvent> {
    let mut events = Vec::new();
    while paste.len() > MAX_PASTE_CHUNK {
        let mut cut = MAX_PASTE_CHUNK;
        while cut > 0 && ((paste[cut] & 0xC0) == 0x80 || paste[cut - 1] == b'\r') {
            cut -= 1;
        }
        if cut == 0 {
            cut = MAX_PASTE_CHUNK;
        }
        let rest = paste.split_off(cut);
        events.push(paste_event(paste));
        *paste = rest;
    }
    events
}

fn alt(mut key: Key) -> InputEvent {
    key.modifiers.alt = true;
    // Alt+a types nothing; Alt is a command modifier on every host.
    key.text = None;
    InputEvent::Key(key)
}

fn reply_of(kind: u8, body: &[u8]) -> Vec<InputEvent> {
    if kind != b']' {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(body);
    let mut parts = text.splitn(3, ';');
    match parts.next() {
        Some("52") => {
            let _selection = parts.next();
            let data = parts.next().unwrap_or("");
            base64_decode(data)
                .map(|bytes| {
                    vec![InputEvent::Reply(Reply::Clipboard(
                        String::from_utf8_lossy(&bytes).into_owned(),
                    ))]
                })
                .unwrap_or_default()
        }
        Some("11") => {
            let value = parts.next().unwrap_or("");
            let channels: Option<Vec<u8>> = value
                .strip_prefix("rgb:")
                .and_then(|rgb| rgb.split('/').map(parse_hex_channel).collect::<Option<Vec<u8>>>());
            match channels.as_deref() {
                Some([r, g, b]) => {
                    vec![InputEvent::Reply(Reply::Background(Color::rgb(*r, *g, *b)))]
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn mouse_event(params: &[Vec<u16>], released: bool) -> Option<InputEvent> {
    let code = first(params, 0)?;
    let column = first(params, 1)?.saturating_sub(1);
    let row = first(params, 2)?.saturating_sub(1);
    let modifiers = KeyModifiers {
        shift: code & 4 != 0,
        alt: code & 8 != 0,
        ctrl: code & 16 != 0,
        meta: false,
    };
    let motion = code & 32 != 0;
    let button_bits = code & 3;
    let button = if code & 128 != 0 {
        Some(MouseButton::Other(u8::try_from(8 + button_bits).unwrap_or(8)))
    } else {
        match button_bits {
            0 => Some(MouseButton::Left),
            1 => Some(MouseButton::Middle),
            2 => Some(MouseButton::Right),
            _ => None,
        }
    };
    let kind = if code & 64 != 0 {
        match button_bits {
            0 => MouseKind::Wheel(0, -1),
            1 => MouseKind::Wheel(0, 1),
            2 => MouseKind::Wheel(-1, 0),
            _ => MouseKind::Wheel(1, 0),
        }
    } else if released {
        MouseKind::Up(button)
    } else if motion {
        button.map_or(MouseKind::Move, MouseKind::Drag)
    } else {
        MouseKind::Down(button?)
    };
    Some(InputEvent::Mouse(Mouse { kind, column, row, modifiers }))
}

fn csi_event(
    private: Option<u8>,
    intermediates: &[u8],
    params: &[Vec<u16>],
    final_byte: u8,
) -> Vec<InputEvent> {
    let modifiers = first(params, 1).map_or_else(KeyModifiers::default, modifiers_from);
    // kitty: `modifiers:event`, with every key.
    let kind = match params.get(1).and_then(|param| param.get(1)) {
        Some(2) => KeyKind::Repeat,
        Some(3) => KeyKind::Release,
        _ => KeyKind::Press,
    };
    let key = |code| vec![InputEvent::Key(Key { kind, ..Key::new(code).with(modifiers) })];
    match (private, final_byte) {
        (Some(b'<'), b'M') => mouse_event(params, false).into_iter().collect(),
        (Some(b'<'), b'm') => mouse_event(params, true).into_iter().collect(),
        (Some(b'?'), b'c') => {
            vec![InputEvent::Reply(Reply::PrimaryAttributes(
                params.iter().filter_map(|p| p.first().copied()).collect(),
            ))]
        }
        (Some(b'?'), b'y') if intermediates == b"$" => {
            let mode = first(params, 0).unwrap_or(0);
            let state = u8::try_from(first(params, 1).unwrap_or(0)).unwrap_or(0);
            vec![InputEvent::Reply(Reply::Mode { mode, state })]
        }
        (Some(b'?'), b'u') => {
            vec![InputEvent::Reply(Reply::KittyKeyboard(first(params, 0).unwrap_or(0)))]
        }
        (None, b'A') => key(KeyCode::ArrowUp),
        (None, b'B') => key(KeyCode::ArrowDown),
        (None, b'C') => key(KeyCode::ArrowRight),
        (None, b'D') => key(KeyCode::ArrowLeft),
        (None, b'H') => key(KeyCode::Home),
        (None, b'F') => key(KeyCode::End),
        (None, b'P') => key(KeyCode::Function(1)),
        (None, b'Q') => key(KeyCode::Function(2)),
        (None, b'R') => key(KeyCode::Function(3)),
        (None, b'S') => key(KeyCode::Function(4)),
        (None, b'Z') => {
            let mut shifted = modifiers;
            shifted.shift = true;
            vec![InputEvent::Key(Key { kind, ..Key::new(KeyCode::Tab).with(shifted) })]
        }
        (None, b'I') if params.is_empty() => vec![InputEvent::Focus(true)],
        (None, b'O') if params.is_empty() => vec![InputEvent::Focus(false)],
        (None, b'~') => {
            let code = first(params, 0).unwrap_or(0);
            if code == 27 {
                // modifyOtherKeys: CSI 27 ; modifiers ; code ~
                let modifiers = first(params, 1).map_or_else(KeyModifiers::default, modifiers_from);
                return first(params, 2)
                    .and_then(|code| unicode_key(u32::from(code)))
                    .map(|code| {
                        vec![InputEvent::Key(modified_key(code, modifiers, None, KeyKind::Press))]
                    })
                    .unwrap_or_default();
            }
            function_tilde(code).map(key).unwrap_or_default()
        }
        (None, b'u') => {
            // kitty: CSI code[:shifted[:base]] ; modifiers[:event] ; text u
            let part = |index| params.first()?.get(index).copied().map(u32::from);
            let modifiers = first(params, 1).map_or_else(KeyModifiers::default, modifiers_from);
            // `KeyCode::Character`: with a command modifier held, a key that
            // types another script is the Latin letter it has on the
            // keyboard.
            let command = modifiers.ctrl || modifiers.alt || modifiers.meta;
            let latin = |base: &u32| u8::try_from(*base).is_ok_and(|b| b.is_ascii_alphabetic());
            let typed = part(0).unwrap_or(0);
            let code =
                part(2).filter(|base| command && typed > 0x7F && latin(base)).unwrap_or(typed);
            let text: Option<String> = params
                .get(2)
                .map(|codes| codes.iter().filter_map(|c| char::from_u32(u32::from(*c))).collect());
            unicode_key(code)
                .map(|code| vec![InputEvent::Key(modified_key(code, modifiers, text, kind))])
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// A key a protocol reported with explicit modifiers: it types its
/// character only with no command modifier held.
fn modified_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    text: Option<String>,
    kind: KeyKind,
) -> Key {
    let typed = if modifiers.ctrl || modifiers.alt || modifiers.meta {
        None
    } else {
        text.or_else(|| match code {
            KeyCode::Character(c) => {
                Some(if modifiers.shift { c.to_uppercase().collect() } else { c.to_string() })
            }
            KeyCode::Space => Some(" ".to_owned()),
            _ => None,
        })
    };
    let code = match (code, &typed) {
        (KeyCode::Character(_), Some(text)) => text.chars().next().map_or(code, KeyCode::Character),
        _ => code,
    };
    Key { code, modifiers, text: typed, kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<InputEvent> {
        let mut decoder = Decoder::new();
        let mut events = decoder.feed(bytes);
        events.extend(decoder.flush());
        events
    }

    fn key(code: KeyCode, shift: bool, alt: bool, ctrl: bool) -> Key {
        Key::new(code).with(KeyModifiers { shift, alt, ctrl, meta: false })
    }

    fn only_key(bytes: &[u8]) -> Key {
        match keys(bytes).as_slice() {
            [InputEvent::Key(key)] => key.clone(),
            other => panic!("{bytes:?} decoded to {other:?}"),
        }
    }

    #[test]
    fn text_types_itself() {
        let typed: Vec<_> = keys("aÄ日🙂".as_bytes())
            .into_iter()
            .map(|event| match event {
                InputEvent::Key(key) => key.text.unwrap_or_default(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(typed, ["a", "Ä", "日", "🙂"]);
        assert!(only_key(b"A").modifiers.shift);
        assert_eq!(only_key(b" ").code, KeyCode::Space);
    }

    #[test]
    fn utf8_split_across_reads_waits_for_its_end() {
        let mut decoder = Decoder::new();
        let bytes = "日".as_bytes();
        assert_eq!(decoder.feed(&bytes[..1]), Vec::new());
        assert!(decoder.has_pending());
        assert_eq!(decoder.feed(&bytes[1..]).len(), 1);
    }

    #[test]
    fn controls_are_their_keys() {
        assert_eq!(only_key(b"\r").code, KeyCode::Enter);
        assert_eq!(only_key(b"\t").code, KeyCode::Tab);
        assert_eq!(only_key(b"\x7f").code, KeyCode::Backspace);
        assert_eq!(only_key(b"\x08"), key(KeyCode::Backspace, false, false, true));
        assert_eq!(only_key(b"\x01"), key(KeyCode::Character('a'), false, false, true));
        assert_eq!(only_key(b"\x00"), key(KeyCode::Space, false, false, true));
        assert_eq!(only_key(b"\x1b").code, KeyCode::Escape);
    }

    #[test]
    fn a_lone_escape_waits_for_the_timeout() {
        let mut decoder = Decoder::new();
        assert_eq!(decoder.feed(b"\x1b"), Vec::new());
        assert!(decoder.has_pending());
        assert_eq!(decoder.flush(), vec![InputEvent::Key(Key::new(KeyCode::Escape))]);
        assert!(!decoder.has_pending());
    }

    #[test]
    fn alt_is_an_escape_prefix() {
        assert_eq!(only_key(b"\x1bx"), key(KeyCode::Character('x'), false, true, false));
        assert_eq!(only_key(b"\x1b\x1b"), key(KeyCode::Escape, false, true, false));
        assert_eq!(only_key(b"\x1b\x7f"), key(KeyCode::Backspace, false, true, false));
    }

    #[test]
    fn navigation_and_function_keys_with_xterm_modifiers() {
        assert_eq!(only_key(b"\x1b[A").code, KeyCode::ArrowUp);
        assert_eq!(only_key(b"\x1bOB").code, KeyCode::ArrowDown);
        assert_eq!(only_key(b"\x1b[1;5C"), key(KeyCode::ArrowRight, false, false, true));
        assert_eq!(only_key(b"\x1b[1;2D"), key(KeyCode::ArrowLeft, true, false, false));
        assert_eq!(only_key(b"\x1b[1;3H"), key(KeyCode::Home, false, true, false));
        assert_eq!(only_key(b"\x1b[4~").code, KeyCode::End);
        assert_eq!(only_key(b"\x1b[3;5~"), key(KeyCode::Delete, false, false, true));
        assert_eq!(only_key(b"\x1b[5~").code, KeyCode::PageUp);
        assert_eq!(only_key(b"\x1b[6~").code, KeyCode::PageDown);
        assert_eq!(only_key(b"\x1b[2~").code, KeyCode::Insert);
        assert_eq!(only_key(b"\x1bOP").code, KeyCode::Function(1));
        assert_eq!(only_key(b"\x1b[1;2Q"), key(KeyCode::Function(2), true, false, false));
        for (sequence, number) in [
            ("15", 5),
            ("17", 6),
            ("18", 7),
            ("19", 8),
            ("20", 9),
            ("21", 10),
            ("23", 11),
            ("24", 12),
        ] {
            assert_eq!(
                only_key(format!("\x1b[{sequence}~").as_bytes()).code,
                KeyCode::Function(number)
            );
        }
        assert_eq!(only_key(b"\x1b[Z"), key(KeyCode::Tab, true, false, false));
    }

    #[test]
    fn the_kitty_protocol_and_modify_other_keys() {
        assert_eq!(only_key(b"\x1b[27u").code, KeyCode::Escape);
        assert_eq!(only_key(b"\x1b[105;5u"), key(KeyCode::Character('i'), false, false, true));
        assert_eq!(only_key(b"\x1b[13;2u"), key(KeyCode::Enter, true, false, false));
        let typed = only_key(b"\x1b[97;2u");
        assert_eq!(typed.text.as_deref(), Some("A"));
        assert_eq!(typed.code, KeyCode::Character('A'));
        assert_eq!(only_key(b"\x1b[97;1:3u").kind, KeyKind::Release);
        assert_eq!(only_key(b"\x1b[57364u").code, KeyCode::Function(1));
        assert_eq!(only_key(b"\x1b[27;6;65~"), key(KeyCode::Character('A'), true, false, true));
        assert!(keys(b"\x1b[57441u").is_empty(), "a modifier alone is no key");
    }

    // Second pass over the hosts, 7: only a key sent as a code told it.
    #[test]
    fn a_key_held_down_or_released_says_so_however_it_is_sent() {
        for (form, end, code) in [
            ("13", 'u', KeyCode::Enter),
            ("1", 'A', KeyCode::ArrowUp),
            ("1", 'F', KeyCode::End),
            ("1", 'Q', KeyCode::Function(2)),
            ("3", '~', KeyCode::Delete),
        ] {
            for (event, kind) in [(1, KeyKind::Press), (2, KeyKind::Repeat), (3, KeyKind::Release)]
            {
                let sent = only_key(format!("\x1b[{form};5:{event}{end}").as_bytes());
                let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
                assert_eq!(sent, Key { kind, ..Key::new(code).with(ctrl) }, "{form} {end} {event}");
            }
        }
    }

    // L3-F47 (U36 M6): Ctrl+C on a Russian layout; a key alone types what it
    // types, and a Latin layout's own letter stands.
    #[test]
    fn a_key_held_with_a_command_modifier_is_the_latin_letter_of_its_key() {
        let ctrl = |character| key(KeyCode::Character(character), false, false, true);
        assert_eq!(only_key(b"\x1b[1089::99;5u"), ctrl('c'));
        assert_eq!(only_key(b"\x1b[1089::99;1u").code, KeyCode::Character('с'));
        assert_eq!(only_key(b"\x1b[97::113;5u"), ctrl('a'));
    }

    #[test]
    fn bracketed_paste_is_one_event_however_it_arrives() {
        let mut decoder = Decoder::new();
        let mut events = decoder.feed(b"\x1b[200~line one\r\nline");
        events.extend(decoder.feed(b" two\x1b[20"));
        events.extend(decoder.feed(b"1~x"));
        assert_eq!(
            events,
            vec![
                InputEvent::Paste("line one\nline two".to_owned()),
                InputEvent::Key(printable('x'))
            ]
        );
        assert_eq!(
            keys(b"\x1b[200~\x1b[A\x03\x1b[201~"),
            vec![InputEvent::Paste("\x1b[A\x03".to_owned())],
            "keys inside a paste are text"
        );
    }

    // L6-F4: a paste whose end marker never comes ends at its timeout.
    #[test]
    fn an_unterminated_paste_ends_at_its_timeout() {
        let mut decoder = Decoder::new();
        assert_eq!(decoder.feed(b"\x1b[200~lost end"), []);
        assert!(decoder.has_pending(), "an open paste is pending");
        assert_eq!(decoder.pending_timeout(), Some(PASTE_TIMEOUT));
        assert_eq!(decoder.flush(), vec![InputEvent::Paste("lost end".to_owned())]);
        assert!(!decoder.has_pending());
        assert_eq!(decoder.feed(b"x"), vec![InputEvent::Key(printable('x'))]);
        // The start of the end marker is neither text nor a key.
        for end in ["\x1b", "\x1b[", "\x1b[20"] {
            let _ = decoder.feed(format!("\x1b[200~more{end}").as_bytes());
            assert_eq!(decoder.flush(), [InputEvent::Paste("more".to_owned())], "{end:?}");
            assert!(!decoder.has_pending());
            assert_eq!(decoder.pending_timeout(), None);
        }
    }

    // L6-F4: a huge paste arrives in bounded pieces, losing nothing.
    #[test]
    fn a_huge_paste_arrives_in_bounded_pieces() {
        let mut decoder = Decoder::new();
        let text = "aé\r\n".repeat(MAX_PASTE_CHUNK / 2);
        let mut events = decoder.feed(b"\x1b[200~");
        events.extend(decoder.feed(text.as_bytes()));
        assert!(!events.is_empty(), "a piece arrives before the end marker");
        events.extend(decoder.feed(b"\x1b[201~"));
        let mut whole = String::new();
        for event in events {
            let InputEvent::Paste(piece) = event else { panic!("{event:?}") };
            assert!(piece.len() <= MAX_PASTE_CHUNK);
            whole.push_str(&piece);
        }
        assert_eq!(whole, text.replace("\r\n", "\n"));
    }

    // L6-F4: a parameter run with no final byte is not held forever.
    #[test]
    fn an_endless_control_sequence_is_dropped() {
        let mut decoder = Decoder::new();
        let mut run = b"\x1b[".to_vec();
        run.extend(std::iter::repeat_n(b'1', 100_000));
        let _ = decoder.feed(&run);
        assert!(decoder.buffer.len() <= MAX_SEQUENCE, "{} bytes held", decoder.buffer.len());
        let events = decoder.feed(b"\x1b[A");
        assert_eq!(events.last(), Some(&InputEvent::Key(Key::new(KeyCode::ArrowUp))));
    }

    #[test]
    fn sgr_mouse() {
        let event = |bytes: &[u8]| match keys(bytes).as_slice() {
            [InputEvent::Mouse(mouse)] => *mouse,
            other => panic!("{other:?}"),
        };
        let down = event(b"\x1b[<0;10;5M");
        assert_eq!((down.kind, down.column, down.row), (MouseKind::Down(MouseButton::Left), 9, 4));
        assert_eq!(event(b"\x1b[<0;10;5m").kind, MouseKind::Up(Some(MouseButton::Left)));
        assert_eq!(event(b"\x1b[<32;11;5M").kind, MouseKind::Drag(MouseButton::Left));
        assert_eq!(event(b"\x1b[<35;1;1M").kind, MouseKind::Move);
        assert_eq!(event(b"\x1b[<64;1;1M").kind, MouseKind::Wheel(0, -1));
        assert_eq!(event(b"\x1b[<65;1;1M").kind, MouseKind::Wheel(0, 1));
        assert_eq!(event(b"\x1b[<2;1;1M").kind, MouseKind::Down(MouseButton::Right));
        assert!(event(b"\x1b[<16;1;1M").modifiers.ctrl);
    }

    #[test]
    fn focus_and_replies() {
        assert_eq!(keys(b"\x1b[I"), vec![InputEvent::Focus(true)]);
        assert_eq!(keys(b"\x1b[O"), vec![InputEvent::Focus(false)]);
        assert_eq!(
            keys(b"\x1b[?62;22;52c"),
            vec![InputEvent::Reply(Reply::PrimaryAttributes(vec![62, 22, 52]))]
        );
        assert_eq!(
            keys(b"\x1b[?2026;2$y"),
            vec![InputEvent::Reply(Reply::Mode { mode: 2026, state: 2 })]
        );
        assert_eq!(keys(b"\x1b[?1u"), vec![InputEvent::Reply(Reply::KittyKeyboard(1))]);
        assert_eq!(
            keys(b"\x1b]52;c;aGVsbG8=\x07"),
            vec![InputEvent::Reply(Reply::Clipboard("hello".to_owned()))]
        );
        assert_eq!(
            keys(b"\x1b]11;rgb:ffff/0000/8080\x1b\\"),
            vec![InputEvent::Reply(Reply::Background(Color::rgb(255, 0, 128)))]
        );
        assert!(keys(b"\x1bP1$r0m\x1b\\").is_empty(), "an unasked DCS is dropped");
    }

    /// One of everything the decoder reads, some of it cut short or wrong.
    const PIECES: &[&[u8]] = &[
        b"a",
        "\u{e9}\u{65e5}\u{1f642}".as_bytes(),
        b"\xe3\x81",
        b"\xff",
        b"\x00\x08\t\r\x7f",
        b"\x1b",
        b"\x1b\x1b",
        b"\x1bx",
        b"\x1bOP",
        b"\x1bO",
        b"\x1b[A",
        b"\x1b[1;5C",
        b"\x1b[3~",
        b"\x1b[27;5;47~",
        b"\x1b[97:65:113;2:3;65u",
        b"\x1b[<0;12;7M\x1b[<0;12;7m",
        b"\x1b[I\x1b[O",
        b"\x1b[?62;22;52c",
        b"\x1b[?2026;2$y",
        b"\x1b[?1u",
        b"\x1b[",
        b"\x1b[200~pa\x1b[Asted\r\n\x1b[201~",
        b"\x1b[200~",
        b"\x1b[201~",
        b"\x1b]52;c;aGk=\x07",
        b"\x1b]11;rgb:0000/0000/0000\x1b\\",
        b"\x1b]11;",
        b"\x1bP1$r0m\x1b\\",
        b"\x1b\\",
        b"\\",
    ];

    fn decoded(parts: &[&[u8]]) -> Vec<InputEvent> {
        let mut decoder = Decoder::new();
        let mut events: Vec<InputEvent> =
            parts.iter().flat_map(|part| decoder.feed(part)).collect();
        events.extend(decoder.flush());
        events
    }

    // Plan 6.7: the fuzz target's property, over every pair of pieces, split
    // at every point and fed a byte at a time.
    #[test]
    fn input_means_the_same_however_it_was_split() {
        for first in PIECES {
            for second in PIECES {
                let bytes = [*first, *second, b"z"].concat();
                let whole = decoded(&[&bytes]);
                for at in 1..bytes.len() {
                    let (before, after) = bytes.split_at(at);
                    assert_eq!(decoded(&[before, after]), whole, "{bytes:?} split at {at}");
                }
                let each: Vec<&[u8]> = bytes.chunks(1).collect();
                assert_eq!(decoded(&each), whole, "{bytes:?} a byte at a time");
            }
        }
    }

    /// Decodes `bytes` cut at `at` by a pause just longer than the decoder
    /// said to wait.
    fn after_a_pause(bytes: &[u8], at: usize) -> Vec<InputEvent> {
        let mut decoder = Decoder::new();
        let mut events = decoder.feed(&bytes[..at]);
        if decoder.pending_timeout() == Some(ESCAPE_TIMEOUT) {
            events.extend(decoder.flush());
        }
        events.extend(decoder.feed(&bytes[at..]));
        events
    }

    // Android and terminal review, 18: a mouse report that a slow link cut was
    // typed into the field with the focus.
    #[test]
    fn a_sequence_a_slow_link_cuts_anywhere_is_read_and_never_typed() {
        let sequences: [&[u8]; 20] = [
            b"\x1b[<35;40;12M",
            b"\x1b[<0;3;4m",
            b"\x1b[1;5D",
            b"\x1b[3~",
            b"\x1b[15;2~",
            b"\x1b[27;5;105~",
            b"\x1b[97;5u",
            b"\x1b[97:65;2:1;65u",
            b"\x1b[?62;22;52c",
            b"\x1b[?2026;2$y",
            b"\x1b[?5u",
            b"\x1b[A",
            b"\x1b[I",
            b"\x1b[Z",
            b"\x1bOP",
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
            b"\x1b]52;c;aGVsbG8=\x1b\\",
            b"\x1b[200~pasted\x1b[201~",
            "\u{65e5}".as_bytes(),
            "\u{1f600}".as_bytes(),
        ];
        for bytes in sequences {
            let whole = decoded(&[bytes]);
            assert_eq!(whole.len(), 1, "{bytes:?}");
            for at in 1..bytes.len() {
                let events = after_a_pause(bytes, at);
                let begun: &[InputEvent] = match &bytes[..at] {
                    b"\x1b" => &[InputEvent::Key(Key::new(KeyCode::Escape))],
                    b"\x1b[" => &[alt(printable('['))],
                    b"\x1b]" => &[alt(printable(']'))],
                    b"\x1bO" => &[alt(printable('O'))],
                    _ => &[],
                };
                // The one rest that a person may have typed.
                let key = !begun.is_empty() && bytes.len() - at == 1;
                let rest = if key { decoded(&[&bytes[at..]]) } else { whole.clone() };
                assert_eq!(events, [begun, &rest].concat(), "{bytes:?} cut at {at}");
            }
            // Its end is lost: nothing of it is typed, and the next key is read.
            for at in 3..bytes.len() {
                let mut decoder = Decoder::new();
                let mut events = decoder.feed(&bytes[..at]);
                events.extend(decoder.flush());
                events.retain(|event| !matches!(event, InputEvent::Paste(_)));
                assert!(bytes[0] != 0x1B || events.is_empty(), "{bytes:?} to {at}: {events:?}");
                assert_eq!(decoder.feed(b"x"), [InputEvent::Key(printable('x'))]);
            }
        }
    }

    // Its review: what a stall held up comes in one read, and of an arrow that
    // was held down the first `[A` was typed.
    #[test]
    fn what_a_stall_held_up_comes_in_one_read_and_none_of_it_is_typed() {
        let begun = |bytes: &[u8]| match bytes {
            b"\x1b" => vec![InputEvent::Key(Key::new(KeyCode::Escape))],
            _ => vec![alt(printable(char::from(bytes[1])))],
        };
        let sequences: [&[u8]; 9] = [
            b"\x1b[A",
            b"\x1b[I",
            b"\x1b[Z",
            b"\x1bOP",
            b"\x1b[1;5D",
            b"\x1b[3~",
            b"\x1b[<35;40;12M",
            b"\x1b[?5u",
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
        ];
        for first in sequences {
            for second in sequences {
                let bytes = [first, second, second].concat();
                let whole = decoded(&[&bytes]);
                assert_eq!(whole.len(), 3, "{bytes:?}");
                for at in 1..=2 {
                    let expected = [begun(&bytes[..at]), whole.clone()].concat();
                    assert_eq!(after_a_pause(&bytes, at), expected, "{bytes:?} cut at {at}");
                }
            }
        }
    }

    // What the rule above must not take: typing after Escape, or after Alt and
    // the key that begins a sequence, also typed ahead of a slow application.
    #[test]
    fn what_is_typed_after_escape_stays_typed() {
        let typed = |text: &str| -> Vec<_> {
            let key = |key| match key {
                '\r' => Key::new(KeyCode::Enter),
                key => printable(key),
            };
            text.chars().map(|typed| InputEvent::Key(key(typed))).collect()
        };
        for begun in ["\x1b", "\x1b[", "\x1b]", "\x1bP", "\x1bO", "\x1b_"] {
            for text in [
                "[",
                "5",
                "A",
                "[x",
                "Post",
                "OK",
                "12",
                "1;",
                "hello [1] <3",
                "?",
                "<b>",
                "[1\r",
                "[1\u{e9}",
                "[A\r",
                "1\r",
            ] {
                let mut decoder = Decoder::new();
                decoder.feed(begun.as_bytes());
                assert_eq!(decoder.pending_timeout(), Some(ESCAPE_TIMEOUT));
                assert_eq!(decoder.flush().len(), 1, "{begun:?} is a key");
                assert_eq!(decoder.feed(text.as_bytes()), typed(text), "{begun:?}, then {text:?}");
            }
            // Once the time is over a rest is no rest.
            let mut decoder = Decoder::new();
            decoder.feed(begun.as_bytes());
            decoder.flush();
            assert_eq!(decoder.flush(), []);
            assert_eq!(decoder.pending_timeout(), None);
            assert_eq!(decoder.feed(b"[1;5D"), typed("[1;5D"));
        }
    }

    // Android and terminal review, 17: the keypad typed characters nobody sees.
    #[test]
    fn the_keypad_under_the_kitty_protocol_is_the_keys_it_stands_for() {
        let key = |code: u32| only(&format!("\x1b[{code}u"));
        let keypad = [
            (57_417, KeyCode::ArrowLeft),
            (57_418, KeyCode::ArrowRight),
            (57_419, KeyCode::ArrowUp),
            (57_420, KeyCode::ArrowDown),
            (57_421, KeyCode::PageUp),
            (57_422, KeyCode::PageDown),
            (57_423, KeyCode::Home),
            (57_424, KeyCode::End),
            (57_425, KeyCode::Insert),
            (57_426, KeyCode::Delete),
            (57_414, KeyCode::Enter),
        ];
        for (code, is) in keypad {
            let key = key(code).unwrap();
            assert_eq!((key.code, key.text), (is, None), "{code}");
        }
        for (code, sign) in
            (57_399..).zip("0123456789./*-+".chars()).chain([(57_415, '='), (57_416, ',')])
        {
            let key = key(code).unwrap();
            assert_eq!((key.code, key.text), (KeyCode::Character(sign), Some(sign.to_string())));
        }
        // Nothing of the area the protocol numbers its keys in is text.
        for code in 57_344..=63_743 {
            if let Some(key) = key(code) {
                let text = key.text.unwrap_or_default();
                assert!(text.is_empty() || text.is_ascii(), "{code} types {text:?}");
            }
        }
        for code in [57_358, 57_361, 57_363, 57_427, 57_430, 57_441] {
            assert_eq!(key(code), None, "{code} is no key here");
        }
    }

    fn only(bytes: &str) -> Option<Key> {
        match decoded(&[bytes.as_bytes()]).as_slice() {
            [] => None,
            [InputEvent::Key(key)] => Some(key.clone()),
            other => panic!("{bytes:?}: {other:?}"),
        }
    }

    // Plan 6.7; U45 review, R6: what came after the limit of a sequence too
    // long to hold was typed, up to its end.
    #[test]
    fn a_sequence_too_long_to_hold_is_dropped_to_its_end_however_it_was_split() {
        let cases: [(&[u8], usize, &[u8]); 4] = [
            (b"\x1b[", MAX_SEQUENCE, b"A"),
            (b"\x1b]", MAX_STRING, b"\x07"),
            (b"\x1b]", MAX_STRING, b"\x1b\\"),
            (b"\x1bP", MAX_STRING, b"\x1b\\"),
        ];
        for (start, limit, end) in cases {
            for length in [limit - 1, limit, limit + 1, limit + 2, limit * 2 + 40] {
                let mut bytes = start.to_vec();
                bytes.resize(length, b'1');
                bytes.extend_from_slice(end);
                bytes.push(b'z');
                // `CSI 1…1 A` that fits is a key.
                let whole = decoded(&[&bytes]);
                let last = InputEvent::Key(printable('z'));
                assert_eq!(whole.last(), Some(&last), "{length} bytes to {end:?}");
                assert!(whole.len() == 1 || (end == b"A" && length <= limit), "{whole:?}");
                for at in [1, 2, limit / 2, limit, limit + 1, length, length + 1, length + 2] {
                    let (before, after) = bytes.split_at(at.min(bytes.len()));
                    assert_eq!(decoded(&[before, after]), whole, "{length} bytes, split at {at}");
                }
                let chunks: Vec<&[u8]> = bytes.chunks(limit / 3).collect();
                assert_eq!(decoded(&chunks), whole, "{length} bytes, in chunks");
            }
        }
    }

    // U45 re-review 1, N3: Alt+P and a key in one read were held as long as
    // a reply is, and every key typed meanwhile was lost with them.
    #[test]
    fn typing_after_alt_and_a_key_that_starts_a_string_is_not_held_back() {
        for start in ['P', ']', '_', '^'] {
            for with in ["", "x"] {
                let mut decoder = Decoder::new();
                assert_eq!(decoder.feed(format!("\x1b{start}{with}").as_bytes()), []);
                assert_eq!(decoder.pending_timeout(), Some(ESCAPE_TIMEOUT), "{start:?} {with:?}");
                let mut keys = vec![alt(printable(start))];
                keys.extend(with.chars().map(|key| InputEvent::Key(printable(key))));
                assert_eq!(decoder.flush(), keys);
                for key in "hello".chars() {
                    let mut buffer = [0; 4];
                    let typed = decoder.feed(key.encode_utf8(&mut buffer).as_bytes());
                    assert_eq!(typed, [InputEvent::Key(printable(key))], "{start:?} {with:?}");
                }
            }
        }
        let up = InputEvent::Key(Key::new(KeyCode::ArrowUp));
        let typed = [alt(printable('P')), InputEvent::Key(printable('x')), up];
        assert_eq!(Decoder::new().feed(b"\x1bPx\x1b[A"), typed, "another key after them");
        let replies: [&[u8]; 6] =
            [b"\x1b]5", b"\x1bP1", b"\x1bP>", b"\x1bP!", b"\x1bP$", b"\x1b_G"];
        for reply in replies {
            let mut decoder = Decoder::new();
            assert_eq!(decoder.feed(reply), []);
            assert_eq!(decoder.pending_timeout(), Some(PASTE_TIMEOUT), "{reply:?}");
        }
    }

    // U45 review, R6: a sequence being dropped holds nothing, gives way to
    // the next one, and ends when nothing more comes.
    #[test]
    fn a_sequence_being_dropped_does_not_leave_the_keyboard_deaf() {
        for (start, limit) in [(b"\x1b[", MAX_SEQUENCE), (b"\x1b]", MAX_STRING)] {
            let mut bytes = start.to_vec();
            bytes.resize(limit + 40, b'1');
            let mut decoder = Decoder::new();
            assert_eq!(decoder.feed(&bytes), []);
            assert!(decoder.buffer.is_empty(), "{} bytes held", decoder.buffer.len());
            assert_eq!(decoder.pending_timeout(), Some(PASTE_TIMEOUT));
            assert_eq!(decoder.feed(b"\x1b[B"), [InputEvent::Key(Key::new(KeyCode::ArrowDown))]);
            assert_eq!(decoder.pending_timeout(), None);
            assert_eq!(decoder.feed(&bytes), []);
            assert_eq!(decoder.flush(), []);
            assert_eq!(decoder.feed(b"x"), [InputEvent::Key(printable('x'))]);
        }
    }

    const CTRL_C: u8 = 0x03;

    fn ctrl(character: char) -> InputEvent {
        InputEvent::Key(key(KeyCode::Character(character), false, false, true))
    }

    /// How many keys of `events` are Ctrl+C and nothing else.
    fn ctrl_c(events: &[InputEvent]) -> usize {
        events.iter().filter(|event| **event == ctrl('c')).count()
    }

    // Found by reading, as a test's Ctrl+C had gone unheard: in an open string,
    // and right behind `ESC O`, it was taken for a part of that.
    #[test]
    fn ctrl_c_is_told_at_once_whatever_it_comes_in_the_middle_of() {
        // All that a decoder holds: with another state this does not compile,
        // and the state belongs in the table.
        let Decoder { buffer: _, paste: _, dropping: _, searched: _, begun: _ } = Decoder::new();
        let typed = |text: &str| -> Vec<_> {
            text.chars().map(|character| InputEvent::Key(printable(character))).collect()
        };
        let long = |start: &[u8], limit: usize| {
            let mut bytes = start.to_vec();
            bytes.resize(limit + 40, b'1');
            bytes
        };
        let table: [(Vec<u8>, Vec<InputEvent>); 20] = [
            (Vec::new(), Vec::new()),
            (b"a".to_vec(), typed("a")),
            (b"\x1b\x1b".to_vec(), vec![alt(Key::new(KeyCode::Escape))]),
            (b"\x1bO".to_vec(), typed_alt('O')),
            (b"\x1b[".to_vec(), Vec::new()),
            (b"\x1b[?62".to_vec(), typed("?62")),
            (b"\x1b]".to_vec(), typed_alt(']')),
            (b"\x1bP".to_vec(), typed_alt('P')),
            (b"\x1b_".to_vec(), typed_alt('_')),
            (b"\x1b^".to_vec(), typed_alt('^')),
            (b"\x1b]x".to_vec(), [typed_alt(']'), typed("x")].concat()),
            (b"\x1b]1".to_vec(), Vec::new()),
            (b"\x1b]11;rgb:0000/".to_vec(), Vec::new()),
            (b"\x1b]52;c;aGVs".to_vec(), Vec::new()),
            (b"\x1bP1$r".to_vec(), Vec::new()),
            (b"\x1b_Gi=1".to_vec(), Vec::new()),
            (long(b"\x1b]", MAX_STRING), Vec::new()),
            (long(b"\x1b[", MAX_SEQUENCE), Vec::new()),
            (b"\xe6\x97".to_vec(), typed("\u{fffd}\u{fffd}")),
            (b"\x1b]11;\x03".to_vec(), vec![ctrl('c')]),
        ];
        for (held, before) in table {
            let name = held[..held.len().min(12)].escape_ascii();
            let told = [before, vec![ctrl('c')]].concat();
            let bytes = [held.as_slice(), &[CTRL_C]].concat();
            let places: Vec<usize> = if held.len() < 40 {
                (0..=bytes.len()).collect()
            } else {
                vec![1, 2, held.len() / 2, held.len()]
            };
            for at in places {
                let mut decoder = Decoder::new();
                let mut events = decoder.feed(&bytes[..at]);
                events.extend(decoder.feed(&bytes[at..]));
                assert_eq!(events, told, "{name} split at {at}");
            }
            // And once the wait for the rest is over.
            let mut decoder = Decoder::new();
            let _ = decoder.feed(&held);
            let _ = decoder.flush();
            assert_eq!(decoder.feed(&[CTRL_C]), [ctrl('c')], "{name}, and a pause");
        }
        // As terminals send Ctrl+Alt+C; after a pause it is Escape, and Ctrl+C.
        let both = key(KeyCode::Character('c'), false, true, true);
        assert_eq!(decoded(&[b"\x1b", b"\x03"]), [InputEvent::Key(both)]);
        assert_eq!(after_a_pause(b"\x1b\x03", 1).last(), Some(&ctrl('c')));
        // What is pasted is no key.
        for parts in [&[&b"\x1b[200~a\x03b\x1b[201~"[..]][..], &[b"\x1b[200~a", b"\x03b"]] {
            assert_eq!(decoded(parts), [InputEvent::Paste("a\x03b".to_owned())]);
        }
    }

    #[test]
    fn every_control_character_is_its_key_in_an_open_answer_and_behind_escape_o() {
        for byte in (0x00..=0x1F).chain([0x7F]) {
            let key = InputEvent::Key(control_key(byte));
            let both = [alt(printable('O')), key.clone()];
            assert_eq!(decoded(&[b"\x1bO", &[byte]]), both, "ESC O, {byte:#x}");
            assert_eq!(decoded(&[&[0x1B, b'O', byte]]), both, "ESC O {byte:#x} in one read");
            // BEL and ESC can end an answer, and a terminal may break lines
            // in one; no terminal sends Backspace, which is not heard either.
            let told = match byte {
                0x07 | 0x1B => continue,
                b'\t' | b'\n' | b'\r' | 0x7F => Vec::new(),
                _ => vec![key],
            };
            for answer in ["\x1b]52;c;aGVs", "\x1b]11;rgb:00", "\x1bP1$r0", "\x1b_Gi=1;O"] {
                let bytes = [answer.as_bytes(), &[byte], b"bG8="].concat();
                let keys: Vec<InputEvent> = decoded(&[&bytes])
                    .into_iter()
                    .filter(|event| matches!(event, InputEvent::Key(_)))
                    .collect();
                assert_eq!(keys, told, "{answer:?} and {byte:#x}");
            }
        }
    }

    fn typed_alt(character: char) -> Vec<InputEvent> {
        vec![alt(printable(character))]
    }

    // The fuzz target's second property, over every pair of pieces cut anywhere.
    #[test]
    fn ctrl_c_comes_out_wherever_it_goes_in_outside_a_paste_and_not_behind_an_escape() {
        for first in PIECES {
            for second in PIECES {
                let bytes = [*first, *second].concat();
                for at in 0..=bytes.len() {
                    let (before, after) = bytes.split_at(at);
                    if before.last() == Some(&0x1B) {
                        continue;
                    }
                    let parts = [before, &[CTRL_C], after];
                    let events = decoded(&parts);
                    if events.iter().any(|event| matches!(event, InputEvent::Paste(_))) {
                        continue;
                    }
                    assert_eq!(ctrl_c(&events), 1, "{parts:?}: {events:?}");
                    assert_eq!(decoded(&[&parts.concat()]), events, "{parts:?} in one read");
                }
            }
        }
    }

    // What is left of an answer with a key in it goes nowhere: typed, a
    // clipboard would be in the field that has the focus.
    #[test]
    fn the_rest_of_an_answer_with_a_key_in_it_is_neither_typed_nor_an_answer() {
        let text = |text: &str| InputEvent::Reply(Reply::Clipboard(text.to_owned()));
        for end in ["\x07", "\x1b\\"] {
            let whole = format!("\x1b]52;c;aGk={end}");
            for (spoilt, told) in [
                ("\x1b]52;c;aGVs\x03bG8=", vec![ctrl('c')]),
                ("\x1b]52;c;\x03aGVsbG8=", vec![ctrl('c')]),
                ("\x1b]52;c;aGVsbG8=\x03", vec![ctrl('c')]),
                ("\x1b]52;c;a\x03GVs\x18\x03bG8=", vec![ctrl('c'), ctrl('x'), ctrl('c')]),
                // A `\` behind a key is not the end an `ESC \` is.
                ("\x1b]52;c;a\x03\\GVs", vec![ctrl('c')]),
                ("\x1b]52;c;a\x03b\x18\\GVs", vec![ctrl('c'), ctrl('x')]),
                ("\x1b]11;rgb:\x03ffff/0000/8080", vec![ctrl('c')]),
                ("\x1bP1$r\x030m", vec![ctrl('c')]),
                // A terminal may break lines; that is no key, and no change.
                ("\x1bP1$r0\r\n\tm", vec![]),
            ] {
                let bytes = format!("{whole}{spoilt}{end}{whole}z");
                let expected =
                    [vec![text("hi")], told, vec![text("hi"), InputEvent::Key(printable('z'))]]
                        .concat();
                assert_eq!(decoded(&[bytes.as_bytes()]), expected, "{bytes:?}");
                for at in 1..bytes.len() {
                    let (before, after) = bytes.as_bytes().split_at(at);
                    assert_eq!(decoded(&[before, after]), expected, "{bytes:?} split at {at}");
                }
            }
        }
        // Without its end it is over when nothing more comes, half an end too.
        for rest in ["bG8=", "bG8=\x1b"] {
            let mut decoder = Decoder::new();
            assert_eq!(decoder.feed(b"\x1b]52;c;aGVs\x03"), [ctrl('c')]);
            assert_eq!(decoder.feed(rest.as_bytes()), []);
            assert_eq!(decoder.pending_timeout(), Some(PASTE_TIMEOUT));
            assert_eq!(decoder.flush(), [], "{rest:?}");
            assert_eq!(decoder.feed(b"x"), [InputEvent::Key(printable('x'))], "{rest:?}");
        }
    }

    #[test]
    fn garbage_never_panics() {
        let mut decoder = Decoder::new();
        let mut state = 0x1234_5678_u32;
        for _ in 0..20_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let byte = u8::try_from(state & 0xFF).unwrap_or(0);
            let _ = decoder.feed(&[byte]);
        }
        let _ = decoder.flush();
    }

    #[test]
    fn base64_round_trips() {
        for text in ["", "a", "ab", "abc", "hello, terminal ✓"] {
            assert_eq!(
                base64_decode(&base64_encode(text.as_bytes())).as_deref(),
                Some(text.as_bytes())
            );
        }
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_decode("!!"), None);
    }
}
