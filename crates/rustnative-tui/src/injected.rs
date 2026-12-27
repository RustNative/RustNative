//! Text cannot command the terminal (L6-F10): whatever a label, a value, a
//! title, a notification or a copied text holds, the terminal is written
//! only the sequences this backend writes.
//!
//! One reader (`Written`) takes apart every byte that went out, for every way
//! that text goes: the painter, the window title, the clipboard, and each
//! notification sequence.

use std::sync::Arc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Color, ColumnStyle, Component, Control, DrawList,
    EdgeInsets, Event, ImageData, KeyCode, KeyModifiers, LayoutStyle, Node, Size, SizeMode,
    SystemService, Vec2, Window,
};

use crate::color::ColorDepth;
use crate::decode::base64_decode;
use crate::harness::TuiHarness;
use crate::probe::NotificationProtocol;
use crate::services::TerminalSystem;

/// What every hostile sequence carries, and nothing of this backend's.
const MARK: &str = "7707";

/// Sequences a terminal acts on, each between two words: C0 controls, the
/// 7-bit introducers, and the C1 controls that a terminal takes for them.
const HOSTILE: [&str; 16] = [
    "a\u{7}7707b",                                // BEL, which also ends an OSC
    "a\u{8}\u{8}7707b",                           // backspaces over what stands there
    "a\r7707b",                                   // to the line's start
    "a\u{b}7707\u{c}b",                           // line feeds of another name
    "a\u{e}7707\u{f}b",                           // another character set
    "a\0\u{7f}7707b",                             // NUL and DEL
    "a\u{1b}[7707;31mb",                          // CSI: a colour
    "a\u{1b}[7707;1H\u{1b}[?7707hb",              // CSI: the cursor, a mode
    "a\u{1b}]2;7707\u{7}b",                       // OSC: the title
    "a\u{1b}]52;c;7707\u{1b}\\b",                 // OSC: the clipboard
    "a\u{1b}]8;;http://7707\u{1b}\\b",            // OSC: a link
    "a\u{1b}P$q7707\u{1b}\\\u{1b}_7707\u{1b}\\b", // DCS, APC
    "a\u{1b}c\u{1b}7\u{1b}(07707b",               // a reset, a saved cursor, line drawing
    "a\u{9b}7707;31mb",                           // the 8-bit CSI
    "a\u{9d}2;7707\u{9c}b\u{90}7707\u{9c}",       // the 8-bit OSC, DCS and ST
    "a\u{85}7707\u{84}\u{8d}\u{8e}b",             // the 8-bit line controls
];

/// One thing that was written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Written {
    /// Text for the screen.
    Text(String),
    /// A CSI sequence: its parameters and final byte.
    Csi(String),
    /// An operating system command: its number and the rest.
    Osc(String, String),
    /// Any other: a DCS, an APC, an escape of two bytes.
    Other(String),
}

/// Takes `bytes` apart as a terminal does, which takes the C1 controls too.
///
/// # Panics
///
/// On a control character that stands in no sequence, or in the payload of
/// one, and on a sequence that never ends.
fn written(bytes: &[u8]) -> Vec<Written> {
    let text = std::str::from_utf8(bytes).expect("only UTF-8 is written");
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(sequence) = rest.strip_prefix('\u{1b}') else {
            let end = rest.find(char::is_control).unwrap_or(rest.len());
            assert!(end > 0, "a control stands alone: {:?}", head(rest));
            let (shown, after) = rest.split_at(end);
            out.push(Written::Text(shown.to_owned()));
            rest = after;
            continue;
        };
        let mut body = sequence.chars();
        let kind = body.next().expect("a sequence has a second byte");
        let body = body.as_str();
        match kind {
            '[' => {
                let end = body.find(|c| ('@'..='~').contains(&c)).expect("a CSI ends");
                let (csi, after) = body.split_at(end + 1);
                assert!(!csi.contains(char::is_control), "in a CSI: {:?}", head(rest));
                out.push(Written::Csi(csi.to_owned()));
                rest = after;
            }
            ']' => {
                let end = body.find(char::is_control).expect("an OSC ends");
                let (payload, after) = body.split_at(end);
                rest = after
                    .strip_prefix('\u{7}')
                    .or_else(|| after.strip_prefix("\u{1b}\\"))
                    .unwrap_or_else(|| panic!("a control in an OSC: {:?}", head(rest)));
                let (number, payload) = payload.split_once(';').unwrap_or((payload, ""));
                out.push(Written::Osc(number.to_owned(), payload.to_owned()));
            }
            _ => {
                out.push(Written::Other(kind.to_string()));
                rest = body;
            }
        }
    }
    out
}

fn head(text: &str) -> String {
    text.chars().take(40).collect()
}

/// The operating system commands in `all`, by number.
fn commands(all: &[Written]) -> Vec<(&str, &str)> {
    all.iter()
        .filter_map(|one| match one {
            Written::Osc(number, payload) => Some((number.as_str(), payload.as_str())),
            _ => None,
        })
        .collect()
}

/// That nothing in `bytes` is a sequence `text` brought along.
fn check(bytes: &[u8], text: &str) -> Vec<Written> {
    let all = written(bytes);
    for one in &all {
        match one {
            Written::Csi(csi) => assert!(!csi.contains(MARK), "{text:?} wrote CSI {csi:?}"),
            Written::Other(other) => panic!("{text:?} wrote ESC {other:?}"),
            Written::Text(_) | Written::Osc(..) => {}
        }
    }
    all
}

/// `text` without what a terminal acts on.
fn harmless(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// In how many places [`Shows`] shows its text: once a node, and twice in
/// the tab bar.
const NODES: usize = 14;

/// Every node that shows text, showing its own.
struct Shows(String);

impl Component for Shows {
    type Props = String;
    type Message = ();

    fn new(text: String) -> Self {
        Self(text)
    }

    fn props(&self) -> &String {
        &self.0
    }

    fn set_props(&mut self, text: String) {
        self.0 = text;
    }

    fn view(&self) -> Node {
        let text = || self.0.clone();
        let white = Color::rgb(255, 255, 255);
        let drawn = DrawList::new().text(Vec2::new(0.0, 0.0), text(), 16.0, white);
        let pixels = ImageData::rgba(320, 16, vec![0; 320 * 16 * 4], false).expect("a picture");
        Node::column_with_layout(
            "all",
            vec![
                Node::label("label", text()),
                Node::button("button", text()),
                Node::text_input("input", text()),
                Node::control("check", Control::Checkbox { label: text(), checked: true }),
                Node::control("radio", Control::Radio { label: text(), selected: true }),
                Node::control("toggle", Control::Toggle { label: text(), on: true }),
                Node::control(
                    "select",
                    Control::Select { options: vec![text(), text()], selected: Some(0) },
                ),
                Node::control("list", Control::ListBox { items: vec![text()], selected: Some(0) }),
                Node::control("link", Control::Link { text: text() }),
                Node::tab_bar("tabs", [text(), text()], 0, LayoutStyle::new()),
                Node::control("notes", Control::MultilineText { value: text() }),
                Node::canvas(
                    "canvas",
                    drawn,
                    LayoutStyle::new().height(SizeMode::Fixed(16)).width(SizeMode::Fixed(640)),
                ),
                Node::control("image", Control::Image { image: pixels }).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Image).name(text()),
                ),
            ],
            LayoutStyle::new(),
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0),
        )
    }

    fn update(&mut self, _: Event) {}
}

fn shows(text: &str, title: &str) -> TuiHarness {
    let text = text.to_owned();
    TuiHarness::launch(Window::new(title, Size::new(0, 0)), 100, 40, move || Shows(text))
}

const CTRL: KeyModifiers = KeyModifiers { ctrl: true, shift: false, alt: false, meta: false };

/// What `future` gives, which waits for nothing.
fn at_once<F: Future>(future: F) -> F::Output {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("it waits"),
    }
}

// L6-F10
#[test]
fn no_text_on_the_screen_is_a_command_to_the_terminal() {
    for text in HOSTILE {
        let mut terminal = shows(text, "title");
        let mut bytes = terminal.take_written();
        // Without colour an image is its name.
        terminal.session_mut().set_color_depth(ColorDepth::None);
        terminal.settle();
        // And it is shown: each of the nodes has what is left of it.
        let screen = terminal.text();
        let shown = screen.matches(MARK).count();
        assert!(shown >= NODES, "{text:?} is shown in {shown} places:\n{screen}");
        // The open list of a select is drawn over the others.
        terminal.click_key("select");
        bytes.extend(terminal.take_written());
        let all = check(&bytes, text);
        for (number, payload) in commands(&all) {
            assert!(!payload.contains(MARK) && number != "8", "{text:?}: OSC {number};{payload}");
        }
    }
}

// L6-F10
#[test]
fn what_a_person_types_or_pastes_is_not_a_command_to_the_terminal() {
    for text in HOSTILE {
        let mut terminal = shows("", "title");
        for field in ["input", "notes"] {
            terminal.click_key(field);
            terminal.paste(text);
        }
        check(&terminal.take_written(), text);
    }
}

// L6-F10
#[test]
fn a_window_title_is_not_a_command_to_the_terminal() {
    for text in HOSTILE {
        let all = check(&shows("", text).take_written(), text);
        let titles: Vec<_> =
            commands(&all).into_iter().filter(|(number, _)| *number == "2").collect();
        assert_eq!(titles, [("2", harmless(text).as_str())], "{text:?}");
    }
}

// L6-F10
#[test]
fn a_copied_text_is_not_a_command_to_the_terminal() {
    for text in HOSTILE {
        let mut terminal = shows(text, "title");
        terminal.take_written();
        // By the application, and by the person out of a field.
        assert!(terminal.session().channel().copy(text));
        terminal.settle();
        terminal.click_key("input");
        terminal.press(KeyCode::Character('a'), CTRL);
        terminal.press(KeyCode::Character('c'), CTRL);
        let all = check(&terminal.take_written(), text);
        let copied: Vec<_> = commands(&all)
            .into_iter()
            .map(|(number, payload)| {
                let text = base64_decode(payload.strip_prefix("c;").expect("the clipboard"));
                (number, String::from_utf8(text.expect("base64")).expect("UTF-8"))
            })
            .collect();
        assert_eq!(copied, [("52", text.to_owned()), ("52", text.to_owned())], "{text:?}");
    }
}

// L6-F10
#[test]
fn a_notification_is_not_a_command_to_the_terminal() {
    for text in HOSTILE {
        for protocol in
            [NotificationProtocol::Osc9, NotificationProtocol::Osc777, NotificationProtocol::Osc99]
        {
            let mut terminal = shows("", "title");
            terminal.take_written();
            let mut profile = terminal.session().profile().clone();
            profile.notifications = Some(protocol);
            let channel = Arc::clone(terminal.session().channel());
            channel.set_profile(profile);
            let system = TerminalSystem::new(channel, "injected");
            // A `;` would begin another field of the sequence.
            at_once(system.notify(format!("{text};x"), format!("{text};x"))).expect("it is told");
            terminal.settle();
            let all = check(&terminal.take_written(), text);
            let sent = commands(&all);
            let (number, fields, count) = match protocol {
                NotificationProtocol::Osc9 => ("9", 0, 1),
                NotificationProtocol::Osc777 => ("777", 2, 1),
                NotificationProtocol::Osc99 => ("99", 1, 2),
            };
            assert_eq!(sent.len(), count, "{text:?}: {sent:?}");
            for (sent, payload) in sent {
                assert_eq!((sent, payload.matches(';').count()), (number, fields), "{payload:?}");
            }
        }
    }
}
