//! What a person can do with a read-only control in a terminal, beyond the
//! shared suites (`rustnative_conformance::suites::read_only`), which try one
//! key, press and paste for each kind of control: every other key that edits,
//! the lists, and a control that becomes read-only in the middle of it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

mod common;

use std::rc::Rc;
use std::time::Duration;

use rustnative_conformance::suites::Probe;
use rustnative_conformance::suites::read_only::{Kind, Twins};
use rustnative_core::{
    Component, ComponentContext, Control, Event, KeyCode, KeyModifiers, Node, NodeId,
};
use rustnative_tui::TuiHarness;

const PLAIN: KeyModifiers = KeyModifiers { ctrl: false, shift: false, alt: false, meta: false };
const CTRL: KeyModifiers = KeyModifiers { ctrl: true, ..PLAIN };
const ALT: KeyModifiers = KeyModifiers { alt: true, ..PLAIN };
const SHIFT: KeyModifiers = KeyModifiers { shift: true, ..PLAIN };

/// The two controls of `kind`: `open`, and the read-only `held`, which has
/// the focus.
fn launch(kind: Kind) -> (Probe, TuiHarness) {
    let probe = Probe::default();
    let root = probe.clone();
    let mut terminal = TuiHarness::launch(common::window("read-only"), 60, 40, move || {
        Twins::new((root.clone(), kind))
    });
    focus(&mut terminal, "held");
    (probe, terminal)
}

fn focus(terminal: &mut TuiHarness, key: &str) {
    for _ in 0..8 {
        if terminal.focused_key().as_deref() == Some(key) {
            return;
        }
        terminal.press_tab();
    }
    panic!("Tab does not reach `{key}`");
}

fn control(terminal: &TuiHarness, key: &str) -> Control {
    terminal.node(key).unwrap().control.unwrap()
}

/// The text field `held` keeps its value and its caret, and the application
/// hears nothing, whatever key would edit an editable one; the text it holds
/// does not leave it by a cut, and nothing is asked of the clipboard.
#[test]
fn no_key_edits_a_read_only_field() {
    let id = NodeId::from_key("held");
    for kind in [Kind::Text, Kind::Masked, Kind::Multiline] {
        let (probe, mut terminal) = launch(kind);
        terminal.terminal().with_emulator(|terminal| terminal.set_clipboard("clip"));
        // The caret after `a`, then with `a` selected.
        terminal.press(KeyCode::Home, PLAIN);
        for select in [PLAIN, SHIFT] {
            terminal.press(KeyCode::Home, PLAIN);
            terminal.press(KeyCode::ArrowRight, select);
            let before = terminal.model().widget(id).edit;
            assert_eq!(before.caret, 1, "{kind:?}: the caret moves");
            assert_eq!(before.selection().is_empty(), select == PLAIN, "{kind:?}: it selects");
            terminal.take_written();
            for (key, modifiers) in [
                (KeyCode::Backspace, PLAIN),
                (KeyCode::Backspace, CTRL),
                (KeyCode::Delete, PLAIN),
                (KeyCode::Delete, CTRL),
                (KeyCode::Character('x'), CTRL),
                (KeyCode::Character('v'), CTRL),
                (KeyCode::Character('z'), PLAIN),
                (KeyCode::Space, PLAIN),
                (KeyCode::Enter, PLAIN),
            ] {
                terminal.press(key, modifiers);
                assert_eq!(terminal.model().value(id), "ab", "{kind:?}: {key:?} {modifiers:?}");
                let now = terminal.model().widget(id).edit;
                assert_eq!(now, before, "{kind:?}: {key:?} {modifiers:?} moved the caret");
            }
            terminal.paste("pasted");
            assert_eq!(terminal.model().value(id), "ab", "{kind:?}: a paste");
            let written = String::from_utf8_lossy(&terminal.take_written()).into_owned();
            assert!(!written.contains("]52;"), "{kind:?}: the clipboard was used: {written:?}");
        }
        assert_eq!(probe.events(), Vec::<String>::new(), "{kind:?}");
    }
}

#[test]
fn a_read_only_select_opens_no_list() {
    let (probe, mut terminal) = launch(Kind::Select);
    let is_open = |terminal: &TuiHarness| terminal.text().contains('┌');
    for (key, modifiers) in
        [(KeyCode::Enter, PLAIN), (KeyCode::Space, PLAIN), (KeyCode::ArrowDown, ALT)]
    {
        terminal.press(key, modifiers);
        assert!(!is_open(&terminal), "{key:?}: {}", terminal.text());
    }
    terminal.click_key("held");
    assert!(!is_open(&terminal), "a click: {}", terminal.text());
    for key in [KeyCode::Home, KeyCode::End, KeyCode::ArrowUp] {
        terminal.press(key, PLAIN);
    }
    assert_eq!(probe.events(), Vec::<String>::new());
}

/// What the application makes of a select once a second has passed.
#[derive(Debug, Clone, Copy)]
enum Turn {
    ReadOnly,
    Disabled,
    InADisabledColumn,
    Hidden,
    InAHiddenColumn,
}

struct Turning {
    log: common::Log,
    to: Turn,
    turned: bool,
}

impl Component for Turning {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { log: common::Log::default(), to: Turn::ReadOnly, turned: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let choice = Node::select("choice", ["Red", "Green"], Some(0));
        let info = choice.accessibility().clone();
        let column = |choice| common::dense("column", [choice]);
        let column = match self.to {
            _ if !self.turned => column(choice),
            Turn::ReadOnly => column(choice.with_accessibility(info.read_only(true))),
            Turn::Disabled => column(choice.disabled(true)),
            Turn::InADisabledColumn => column(choice).disabled(true),
            Turn::Hidden => column(choice.hidden(true)),
            Turn::InAHiddenColumn => column(choice).hidden(true),
        };
        common::dense("root", [column])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.turned {
            context.spawn_local(context.sleep(Duration::from_secs(1)));
        }
        self.view()
    }
    fn message(&mut self, (): ()) {
        self.turned = true;
    }
    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(event);
    }
}

/// Keys that arrive together are handled before the next picture: the one
/// after the Enter goes to the application, and not to a list that a
/// read-only select does not have.
#[test]
fn a_key_right_after_enter_on_a_read_only_select_reaches_the_application() {
    let log = common::Log::default();
    let root = Rc::clone(&log);
    let mut terminal = TuiHarness::launch(common::window("turning"), 60, 40, move || Turning {
        log: Rc::clone(&root),
        to: Turn::ReadOnly,
        turned: true,
    });
    focus(&mut terminal, "choice");
    log.borrow_mut().clear();
    terminal.send(b"\rz");
    let keys: Vec<KeyCode> = log
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::KeyDown { key, .. } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(keys, [KeyCode::Enter, KeyCode::Character('z')]);
}

/// The open list of a select closes when the application takes the choice
/// away: the next keys choose nothing, and it is not open when the select
/// comes back.
#[test]
fn a_select_nobody_can_choose_from_any_more_closes_its_list() {
    for to in [
        Turn::ReadOnly,
        Turn::Disabled,
        Turn::InADisabledColumn,
        Turn::Hidden,
        Turn::InAHiddenColumn,
    ] {
        let log = common::Log::default();
        let root = Rc::clone(&log);
        let mut terminal = TuiHarness::launch(common::window("turning"), 60, 40, move || Turning {
            log: Rc::clone(&root),
            to,
            turned: false,
        });
        focus(&mut terminal, "choice");
        terminal.press(KeyCode::Enter, PLAIN);
        assert!(terminal.text().contains('┌'), "its list is open: {}", terminal.text());
        terminal.advance(Duration::from_secs(1));
        assert!(!terminal.text().contains('┌'), "{to:?}: its list closed: {}", terminal.text());
        assert!(!terminal.model().widget(NodeId::from_key("choice")).open, "{to:?}: it is open");
        terminal.press(KeyCode::ArrowDown, PLAIN);
        terminal.press(KeyCode::Enter, PLAIN);
        let chosen =
            log.borrow().iter().any(|event| matches!(event, Event::SelectionChanged { .. }));
        assert!(!chosen, "{to:?}: {:?}", log.borrow());
    }
}

/// A read-only list is still read: its cursor goes through the items, and the
/// choice stays.
#[test]
fn the_cursor_of_a_read_only_list_moves_and_its_choice_stays() {
    let (probe, mut terminal) = launch(Kind::ListBox);
    let before = control(&terminal, "held");
    let id = NodeId::from_key("held");
    for (key, cursor) in [
        (KeyCode::Home, 0),
        (KeyCode::ArrowDown, 1),
        (KeyCode::End, 2),
        (KeyCode::Enter, 2),
        (KeyCode::PageUp, 0),
        (KeyCode::Space, 0),
    ] {
        terminal.press(key, PLAIN);
        assert_eq!(terminal.model().widget(id).cursor, Some(cursor), "{key:?}");
        assert_eq!(control(&terminal, "held"), before, "{key:?}");
    }
    assert_eq!(probe.events(), Vec::<String>::new());
}

#[test]
fn no_key_and_no_drag_changes_a_read_only_number_or_date() {
    for kind in [Kind::Slider, Kind::Number, Kind::Date] {
        let (probe, mut terminal) = launch(kind);
        let before = control(&terminal, "held");
        for key in [
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::ArrowUp,
            KeyCode::ArrowDown,
            KeyCode::ArrowRight,
            KeyCode::ArrowUp,
        ] {
            terminal.press(key, PLAIN);
        }
        let cells = terminal.node("held").unwrap().visible_cells;
        let (x, y) = (u16::try_from(cells.x).unwrap(), u16::try_from(cells.y).unwrap());
        terminal.drag((x, y), (x + 8, y));
        assert_eq!(control(&terminal, "held"), before, "{kind:?}");
        assert_eq!(probe.events(), Vec::<String>::new(), "{kind:?}");
    }
}
