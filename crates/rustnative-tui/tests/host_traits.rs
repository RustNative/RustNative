//! The environment keys the terminal feeds, each read by a component in a
//! real session on a real pseudo-terminal (plan Task 3.6 step 2).
//!
//! The child (this binary again, on a pty) writes down every key of
//! `keys::ALL` as a component reads it. The parent, the terminal, answers
//! what it is asked and is given a size, and the child's environment names
//! a locale and asks for less motion, so that each key the terminal feeds
//! arrives with a value that is not its default.
//!
//! Unix only: `tests/pty` gives a child variables of its own on a Unix pty
//! alone (`OWED.md`).
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod pty;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rustnative_core::environment::{EnvKey, EnvValue};
use rustnative_core::{
    Application, ColorScheme, Component, ComponentContext, Event, LayoutDirection, Locale,
    MotionPreference, Node, Platform, Size, SizeClasses, Window, keys,
};
use rustnative_tui::TuiPlatform;
use rustnative_tui::color::DetectInput;
use rustnative_tui::decode::Reply;
use rustnative_tui::probe::TerminalProfile;

/// The variable that names the file the child writes what it reads to.
const SEEN: &str = "RUSTNATIVE_TEST_SEEN";

/// What the child's environment says that the terminal feeds a key from.
const VARIABLES: [(&str, &str); 3] =
    [("TERM", "foot"), ("LC_ALL", "ar_EG.UTF-8"), ("RUSTNATIVE_REDUCED_MOTION", "1")];

/// The keys the terminal feeds, and the value each arrives with on the
/// terminal the parent is, `columns` × `rows`.
fn fed(columns: u32, rows: u32) -> Vec<(&'static str, String)> {
    let (width, height) = (columns * 8, rows * 16);
    let mut input = DetectInput::from_process(false);
    input.vars.retain(|(name, _)| VARIABLES.iter().all(|(set, _)| set != name));
    input.vars.extend(VARIABLES.map(|(name, value)| (name.to_owned(), value.to_owned())));
    let mut profile = TerminalProfile::from_environment(&input, String::new());
    profile.accept(&Reply::PrimaryAttributes(vec![62, 22, 52]));
    for mode in [1003, 1006] {
        profile.accept(&Reply::Mode { mode, state: 2 });
    }
    let capabilities = rustnative_tui::session::capabilities_for(&profile);
    vec![
        (keys::LOCALE.name(), format!("{:?}", Locale::new("ar-EG"))),
        (keys::LAYOUT_DIRECTION.name(), format!("{:?}", LayoutDirection::Rtl)),
        (keys::SIZE_CLASS.name(), format!("{:?}", SizeClasses::of(width, height))),
        (keys::COLOR_SCHEME.name(), format!("{:?}", ColorScheme::Dark)),
        (keys::REDUCED_MOTION.name(), format!("{:?}", MotionPreference::Reduced)),
        (keys::WINDOW_WIDTH.name(), format!("{width:?}")),
        (keys::CAPABILITIES.name(), format!("{capabilities:?}")),
    ]
}

/// The keys the terminal does not feed, and why: a terminal says nothing of
/// them, so each reads as its default.
const NOT_FED: [(&str, &str); 8] = [
    (keys::TEXT_SCALE.name(), "the text's size is the terminal's own setting"),
    (keys::CONTRAST.name(), "no sequence asks for a contrast setting"),
    (keys::POSTURE.name(), "a terminal does not fold"),
    (keys::SAFE_AREA.name(), "every cell can be seen"),
    (keys::WINDOW_MODE.name(), "a terminal does not say what it shares its display with"),
    (keys::POINTER.name(), "mouse reports do not say what points"),
    (keys::KEY_NAMES.name(), "a terminal does not say what its keyboard calls them"),
    (keys::IDIOMS.name(), "a terminal does not say which system it is on"),
];

// ----------------------------------------------------------------------
// The child
// ----------------------------------------------------------------------

/// Writes down every key as its render reads it.
struct Reader {
    file: std::path::PathBuf,
}

/// `key` as this component reads it, and as it is where nothing feeds it.
fn read<T: EnvValue>(context: &mut ComponentContext<'_, ()>, key: &EnvKey<T>) -> String {
    format!("{}\t{:?}\t{:?}\n", key.name(), context.env(key), key.default_value())
}

impl Component for Reader {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { file: std::env::var_os(SEEN).expect("a file to write").into() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("reader", "reads its environment")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let seen = [
            read(context, &keys::LOCALE),
            read(context, &keys::LAYOUT_DIRECTION),
            read(context, &keys::TEXT_SCALE),
            read(context, &keys::SIZE_CLASS),
            read(context, &keys::COLOR_SCHEME),
            read(context, &keys::REDUCED_MOTION),
            read(context, &keys::CONTRAST),
            read(context, &keys::POSTURE),
            read(context, &keys::SAFE_AREA),
            read(context, &keys::WINDOW_MODE),
            read(context, &keys::WINDOW_WIDTH),
            read(context, &keys::POINTER),
            read(context, &keys::CAPABILITIES),
            read(context, &keys::KEY_NAMES),
            read(context, &keys::IDIOMS),
        ];
        // In one step, so the parent never reads half of it.
        let unfinished = self.file.with_extension("unfinished");
        std::fs::write(&unfinished, seen.concat()).expect("the keys");
        std::fs::rename(unfinished, &self.file).expect("the keys");
        self.view()
    }
    fn update(&mut self, _event: Event) {}
}

#[test]
fn child() {
    if pty::scenario().is_none() {
        return;
    }
    let mut application = Application::new(Reader::new(()), Window::new("Reader", Size::new(0, 0)));
    TuiPlatform::new().run(&mut application).expect("the run");
}

// ----------------------------------------------------------------------
// The parent
// ----------------------------------------------------------------------

/// What the child read last: each key's value, and its default.
fn seen(file: &Path) -> BTreeMap<String, (String, String)> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let line = |line: &str| {
        let mut parts = line.split('\t').map(str::to_owned);
        Some((parts.next()?, (parts.next()?, parts.next()?)))
    };
    text.lines().filter_map(line).collect()
}

/// Pumps until every key of `fed` was read with its value, and says which
/// were not.
fn arrive(terminal: &mut pty::Pty, file: &Path, fed: &[(&str, String)]) {
    let mut missing = Vec::new();
    for _ in 0..1_000 {
        let seen = seen(file);
        missing = fed
            .iter()
            .filter(|(key, value)| seen.get(*key).is_none_or(|(seen, _)| seen != value))
            .map(|(key, value)| format!("{key}: {value}, read as {:?}", seen.get(*key)))
            .collect();
        if missing.is_empty() {
            return;
        }
        terminal.pump(Duration::from_millis(20));
    }
    panic!("never arrived: {missing:#?}\n{}", terminal.screen.text());
}

// Task 3.6 step 2.
#[test]
fn every_key_the_terminal_feeds_reaches_a_component() {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("host-traits-seen");
    if file.exists() {
        std::fs::remove_file(&file).expect("the last run's file");
    }
    let mut set = VARIABLES.to_vec();
    set.push((SEEN, file.to_str().expect("UTF-8")));
    let mut terminal = pty::Pty::spawn_with("reader", 120, 60, &set);
    arrive(&mut terminal, &file, &fed(120, 60));

    let seen = seen(&file);
    let mut listed: Vec<&str> = fed(120, 60).iter().map(|(key, _)| *key).collect();
    for key in &listed {
        let (value, default) = &seen[*key];
        assert_ne!(value, default, "{key}: its default would arrive without the terminal");
    }
    for (key, why) in NOT_FED {
        let (value, default) = &seen[key];
        assert_eq!(value, default, "{key} is fed, though {why}: list it with what is fed");
        listed.push(key);
    }
    listed.sort_unstable();
    let mut all = keys::ALL;
    all.sort_unstable();
    assert_eq!(listed, all, "each key is fed or not, and says so once");

    // What the window's size decides follows it.
    terminal.resize(72, 20);
    arrive(&mut terminal, &file, &fed(72, 20));
    terminal.send(&[0x03]);
    assert!(terminal.wait_exit(Duration::from_secs(20)).is_some_and(|status| status.success()));
}
