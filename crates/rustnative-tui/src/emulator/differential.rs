//! The emulator against the crate `vte`, Alacritty's reading of the same
//! bytes. `vte` only parses: what it finds is carried out here by the
//! emulator's own methods, so a difference is one in the reading. Where the two
//! differ on purpose is in `where_the_two_differ_on_purpose`, with its reason,
//! and nowhere else.

use rustnative_core::Color;
use vte::{Params, Parser, Perform};

use super::{Answers, Emulator};
use crate::color::ColorDepth;
use crate::encode::{Encoder, seq, write_diff, write_full};
use crate::grid::{Attrs, CellStyle, Grid};
use crate::width::Width;

/// An emulator that `vte` reads for.
struct ByVte {
    terminal: Emulator,
    /// The text of a run, which is printed by grapheme cluster.
    text: String,
}

impl ByVte {
    fn read(start: &Emulator, bytes: &[u8]) -> Emulator {
        let mut by_vte = Self { terminal: start.clone(), text: String::new() };
        Parser::new().advance(&mut by_vte, bytes);
        by_vte.flush();
        by_vte.terminal
    }

    fn flush(&mut self) -> &mut Emulator {
        self.terminal.print(&std::mem::take(&mut self.text));
        &mut self.terminal
    }
}

impl Perform for ByVte {
    fn print(&mut self, character: char) {
        // What a DEL does is left to the terminal; it draws nothing.
        if character == '\u{7F}' {
            self.flush();
        } else {
            self.text.push(character);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.flush().control(byte);
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, last: char) {
        let terminal = self.flush();
        if ignore {
            return;
        }
        // `vte` counts the private marker among the intermediates.
        let private = usize::from(matches!(intermediates.first(), Some(b'<'..=b'?')));
        let (marker, intermediates) = intermediates.split_at(private);
        let params: Vec<String> = params
            .iter()
            .map(|param| param.iter().map(u16::to_string).collect::<Vec<_>>().join(":"))
            .collect();
        let body = [marker, params.join(";").as_bytes(), intermediates].concat();
        terminal.csi(&body, u8::try_from(last).unwrap());
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell: bool) {
        self.flush().osc(&params.join(&b';'));
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, last: u8) {
        let terminal = self.flush();
        if intermediates.is_empty() {
            terminal.escape(last);
        }
    }

    fn hook(&mut self, _: &Params, _: &[u8], _: bool, _: char) {
        self.flush();
    }
}

/// Whether two terminals show, know and answer the same.
fn alike(a: &Emulator, b: &Emulator) -> bool {
    a.main == b.main
        && a.alternate == b.alternate
        && a.on_alternate == b.on_alternate
        && (a.cursor, a.saved, a.pending_wrap) == (b.cursor, b.saved, b.pending_wrap)
        && a.style == b.style
        && a.modes == b.modes
        && a.title == b.title
        && a.titles == b.titles
        && a.clipboard == b.clipboard
        && a.notifications == b.notifications
        && a.kitty == b.kitty
        && a.replies == b.replies
        && a.cursor_shape == b.cursor_shape
}

/// A terminal with something on it, that knows every protocol.
fn start(columns: u16, rows: u16) -> Emulator {
    let mut terminal =
        Emulator::new(columns, rows, Answers { kitty_keyboard: true, ..Answers::modern() });
    terminal.feed("\x1b]2;before\x07x日y\r\nz".as_bytes());
    terminal
}

/// Reads `bytes` whole and a byte at a time, and as `vte` does.
fn read_alike(start: &Emulator, bytes: &[u8]) {
    let theirs = ByVte::read(start, bytes);
    let mut whole = start.clone();
    whole.feed(bytes);
    let mut cut = start.clone();
    bytes.chunks(1).for_each(|byte| cut.feed(byte));
    for (ours, how) in [(whole, "whole"), (cut, "a byte at a time")] {
        assert!(
            alike(&ours, &theirs),
            "\"{}\" read {how}\n  ours: {ours:?}\n  vte:  {theirs:?}",
            bytes.escape_ascii()
        );
    }
}

/// Every sequence of `encode::seq`, as many as it has.
const WRITTEN: [&str; 24] = [
    seq::ENTER_ALT_SCREEN,
    seq::LEAVE_ALT_SCREEN,
    seq::HIDE_CURSOR,
    seq::SHOW_CURSOR,
    seq::AUTOWRAP_OFF,
    seq::AUTOWRAP_ON,
    seq::PASTE_ON,
    seq::PASTE_OFF,
    seq::FOCUS_ON,
    seq::FOCUS_OFF,
    seq::MOUSE_ON,
    seq::MOUSE_OFF,
    seq::KITTY_KEYS_ON,
    seq::KITTY_KEYS_OFF,
    seq::PUSH_TITLE,
    seq::POP_TITLE,
    seq::RESET_STYLE,
    seq::CLEAR,
    seq::RESET_CURSOR_SHAPE,
    seq::BEGIN_SYNC,
    seq::END_SYNC,
    seq::ASK_ATTRIBUTES,
    seq::ASK_KITTY_KEYS,
    seq::ASK_BACKGROUND,
];

#[test]
fn every_sequence_the_backend_writes_is_read_alike() {
    // `RESTORE` is the one constant that is not a sequence of its own.
    let named = include_str!("../encode.rs").matches("    pub const ").count();
    assert_eq!(named, WRITTEN.len() + 1, "a sequence of `seq` is not here");
    let mut written: Vec<Vec<u8>> = WRITTEN.iter().map(|text| text.as_bytes().to_vec()).collect();
    written.extend(
        [
            seq::RESTORE.to_owned(),
            seq::ask_mode(2004),
            seq::title("Größe; 日本"),
            // The clipboard and the notifications of `services`.
            "\x1b]52;c;aGk=\x07\x1b]52;c;?\x07".to_owned(),
            "\x1b]9;Done: it worked\x07\x1b]777;notify;Done;it worked\x07".to_owned(),
            "\x1b]99;i=1:d=0;Done\x1b\\\x1b]99;i=1:p=body;it worked\x1b\\".to_owned(),
        ]
        .map(String::into_bytes),
    );
    // Each colour form, on each attribute, after each other.
    let mut encoder = Encoder::new();
    let colors = [None, Some(Color::rgb(200, 10, 10)), Some(Color::rgb(255, 255, 255))];
    for depth in [ColorDepth::None, ColorDepth::Ansi16, ColorDepth::Ansi256, ColorDepth::TrueColor]
    {
        for attrs in [
            Attrs::NONE,
            Attrs::BOLD,
            Attrs::DIM,
            Attrs::ITALIC,
            Attrs::UNDERLINE,
            Attrs::REVERSE,
            Attrs::STRIKE,
        ] {
            for fg in colors {
                for bg in colors {
                    encoder.set_style(CellStyle::DEFAULT.attrs(attrs).fg(fg).bg(bg), depth);
                    encoder.text("a", 1);
                    written.push(encoder.take());
                }
            }
        }
    }
    // Each way of moving the cursor, in frames.
    let width = Width::default();
    let mut shown = Grid::new(20, 4);
    shown.print(0, 0, "hello 日本 e\u{301}", CellStyle::DEFAULT, shown.bounds(), width);
    write_full(&mut encoder, &shown, ColorDepth::TrueColor);
    written.push(encoder.take());
    let mut next = shown.clone();
    for (x, y, text) in [(1, 0, "E"), (3, 0, "L"), (12, 0, "!"), (0, 3, "👩‍👩‍👧 日")] {
        next.print(x, y, text, CellStyle::DEFAULT, next.bounds(), width);
    }
    write_diff(&mut encoder, &shown, &next, ColorDepth::TrueColor);
    let frame = encoder.take();

    let terminal = start(20, 4);
    for bytes in &written {
        read_alike(&terminal, bytes);
    }
    read_alike(&terminal, &written.concat());
    // A cluster ends where a feed does, so this one is read whole.
    let mut ours = terminal.clone();
    ours.feed(&frame);
    assert!(alike(&ours, &ByVte::read(&terminal, &frame)));
}

/// One byte of each kind the parser tells apart, and the finals, digits and
/// marks that reach what the emulator does with them.
const KINDS: &[u8] = b"\x1b[]P\\(?1;: $mH7\x07\r\x18\x7fa\xc3\xa9\x9b";

#[test]
fn every_short_input_is_read_alike() {
    let terminal = start(5, 2);
    let mut inputs: Vec<Vec<u8>> = vec![Vec::new()];
    for _ in 0..3 {
        inputs = inputs
            .iter()
            .flat_map(|input| KINDS.iter().map(move |kind| [input, &[*kind][..]].concat()))
            .collect();
        for input in &inputs {
            read_alike(&terminal, input);
            // The same inside each kind of sequence, and what follows it.
            for before in ["\x1b[", "\x1b[3", "\x1b]2;t", "\x1bP", "\x1b_", "\x1b("] {
                read_alike(&terminal, &[before.as_bytes(), input, b"mb"].concat());
            }
        }
    }
}

#[test]
fn longer_inputs_are_read_alike() {
    #[rustfmt::skip]
    const PIECES: &[&str] = &[
        "\x1b", "\x1b[", "\x1b[?", "\x1b[>", "\x1b]", "\x1b]2;", "\x1b]52;c;", "\x1bP", "\x1b_",
        "\x1b\\", "\x1b(", "\x1b7", "\x1b8", "\x1bc", "\x07", "\x18", "\x1a", "\r", "\n", "\x08",
        "\t", "\x7f", "0", "1", "2", "5", "7", "25", "38", "48", "1049", "2004", "99999", ";", ":",
        "?", " ", "$", "m", "H", "A", "B", "C", "D", "G", "J", "K", "X", "c", "d", "h", "l", "n",
        "p", "q", "s", "t", "u", "a", "Z", "é", "日", "\u{301}", "\u{85}", "38;5;196", "38:2::1:2:3",
        "\x1b[?7l",
        "4:0",
    ];
    // Bytes that are no UTF-8, whole characters cut.
    const BROKEN: &[&[u8]] =
        &[b"\xff", b"\xe6\x97", b"\xc3", b"\x80", b"\xf0\x9f\x98", b"\xed\xa0"];
    let terminal = start(7, 3);
    let mut random = 0x2545_F491_4F6C_DD1D_u64;
    let mut below = |end: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random >> 33).unwrap() % end
    };
    for _ in 0..20_000 {
        let mut input = Vec::new();
        for _ in 0..=below(24) {
            let at = below(PIECES.len() + 2);
            input.extend_from_slice(match PIECES.get(at) {
                Some(piece) => piece.as_bytes(),
                None => BROKEN[below(BROKEN.len())],
            });
        }
        read_alike(&terminal, &input);
    }
}

#[test]
fn where_the_two_differ_on_purpose() {
    let terminal = start(20, 4);
    let read = |bytes: &[u8]| {
        let mut ours = terminal.clone();
        ours.feed(bytes);
        (ours, ByVte::read(&terminal, bytes))
    };

    // `vte` takes the byte 0x9C for the end of a DCS. It is the last of `“`
    // too, and a terminal that reads UTF-8 has no controls of one such byte.
    let (ours, theirs) = read("\x1bPq“a\x1b\\".as_bytes());
    assert_eq!(ours.screen().row_text(1), "z");
    assert_eq!(theirs.screen().row_text(1), "za");

    // `vte` has room for 32 parameters and gives up a longer sequence, and for
    // 16 fields of an OSC and drops the rest. We have no such limit; the
    // longest style the backend writes has 17 parameters.
    let (ours, theirs) = read(format!("\x1b[{}1m", "0;".repeat(32)).as_bytes());
    assert_eq!((ours.style.attrs, theirs.style.attrs), (Attrs::BOLD, Attrs::NONE));
    let title = "a;".repeat(20);
    let (ours, theirs) = read(seq::title(&title).as_bytes());
    assert_eq!(ours.title(), title);
    assert!(title.starts_with(theirs.title()) && theirs.title().len() < title.len());
}
