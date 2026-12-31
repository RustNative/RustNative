//! What a key that types something does where no text is: the control that
//! has the keyboard gets it, and an input method only where the application
//! draws a text itself; and Tab, where a text is. With real keys on the private
//! X server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Component, Composition, Event, KeyCode,
    KeyModifiers, LayoutStyle, Node, NodeId, Size, SizeMode, Window, WindowId,
};

use super::guarantees::xdotool;
use super::testing::{Harness, on_gtk, pump_for};

type Log = Rc<RefCell<Vec<Event>>>;

/// The kind of an entry that the application made itself.
const HOSTED: &str = "test.hosted-entry";

/// One of each control that Space does something to, a button and a list the
/// application draws, and an editor it draws, which F2 makes read-only or not;
/// before them a field of several lines between two buttons.
struct Controls {
    log: Log,
    read_only: bool,
}

impl Component for Controls {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, read_only: false }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::KeyDown { key: KeyCode::Function(2), .. }) {
            self.read_only = !self.read_only;
        }
        self.log.borrow_mut().push(event);
    }
    fn view(&self) -> Node {
        let drawn = |key: &str, role| {
            let layout = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(16));
            let info = AccessibilityInfo::new(role).name(key).focusable(true);
            Node::column_with_layout(key, [], layout, rustnative_core::ColumnStyle::new())
                .with_accessibility(info.read_only(key == "editor" && self.read_only))
        };
        Node::column(
            "root",
            vec![
                Node::button("before", "Before"),
                Node::multiline_text("lines", "a"),
                Node::button("button", "Go"),
                Node::link("link", "Read"),
                Node::checkbox("tick", "Tick", false),
                Node::toggle("switch", "Switch", false),
                Node::radio("first", "First", true),
                Node::radio("second", "Second", false),
                Node::tab_bar("tabs", ["One", "Two"], 0, LayoutStyle::new()),
                Node::list_box("list", ["a", "b"], Some(0)),
                Node::select("select", ["a", "b"], Some(0)),
                drawn("drawn", AccessibilityRole::Button),
                drawn("rows", AccessibilityRole::List),
                drawn("editor", AccessibilityRole::TextInput),
                Node::foreign("hosted", HOSTED, LayoutStyle::new()),
            ],
        )
    }
}

/// What in the control `key` a person's Tab and arrows bring the keyboard to.
fn stop(harness: &Harness, key: &str) -> gtk::Widget {
    let widget = harness.expect(key);
    match key {
        "list" => {
            widget.downcast::<gtk::ListBox>().expect("a list").row_at_index(1).unwrap().upcast()
        }
        "switch" => widget.first_child().expect("a switch"),
        "tabs" => widget.last_child().expect("a tab"),
        "lines" => {
            widget.downcast::<gtk::ScrolledWindow>().expect("a frame").child().expect("its text")
        }
        _ => widget,
    }
}

/// Runs `body` with [`Controls`] in a window that gets the X server's keys.
fn with_controls(body: fn(&Harness, &Log)) {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip(
            "real keys are sent through XTest, on a private X server (tools/linux-session.sh xvfb)",
        );
        return;
    }
    on_gtk(move || {
        crate::register_foreign(HOSTED, Size::new(80, 32), || {
            let widget = gtk::Entry::new().upcast();
            Some(crate::ForeignWidget { widget, ownership: crate::Ownership::Owned })
        });
        let log: Log = Rc::default();
        let window = Window::new("Space", Size::new(320, 640));
        let mut application = Application::new(Controls::new(log.clone()), window);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.pump();
        // With no window manager, the keyboard follows the pointer.
        let surface = window.surface().and_downcast::<gdk4_x11::X11Surface>();
        let xid = surface.expect("an X11 surface").xid().to_string();
        xdotool(&["mousemove", "--window", &xid, "1", "1"]);
        body(&harness, &log);
    });
}

/// What the component hears, but for the focus and what `until` does not wait
/// for within two seconds, as `keys` are pressed one after another.
fn hears(harness: &Harness, log: &Log, keys: &[&str], until: &Event) -> Vec<Event> {
    pump_for(Duration::from_millis(100));
    harness.pump();
    log.borrow_mut().clear();
    for key in keys {
        xdotool(&["key", key]);
    }
    let start = Instant::now();
    while !log.borrow().contains(until) && start.elapsed() < Duration::from_secs(2) {
        pump_for(Duration::from_millis(20));
        harness.pump();
    }
    // Nothing comes a second time.
    pump_for(Duration::from_millis(100));
    harness.pump();
    let focus = |event: &Event| {
        matches!(event, Event::FocusGained { .. } | Event::FocusLost { .. } | Event::KeyUp { .. })
    };
    log.borrow().iter().filter(|event| !focus(event)).cloned().collect()
}

fn down(key: &str, code: KeyCode) -> Event {
    let target = Some(NodeId::from_key(key));
    Event::KeyDown { target, key: code, modifiers: KeyModifiers::default() }
}

fn typed(key: &str, text: &str) -> Event {
    Event::TextInput { target: Some(NodeId::from_key(key)), text: text.to_owned() }
}

/// Catches: a person who works with the keyboard alone and can press no
/// button, as the window's input method takes the space bar for text.
#[test]
fn the_space_bar_does_what_the_control_does_with_it() {
    with_controls(|harness, log| {
        let click = |key| Event::Click { target: NodeId::from_key(key) };
        let toggled = |key| Event::Toggled { target: NodeId::from_key(key), on: true };
        let chosen = |key| NodeId::from_key(key);
        let mut deaf = Vec::new();
        for (key, does) in [
            ("button", click("button")),
            ("link", click("link")),
            ("tick", toggled("tick")),
            ("switch", toggled("switch")),
            ("second", toggled("second")),
            ("tabs", Event::TabSelected { target: chosen("tabs"), index: 1 }),
            ("list", Event::SelectionChanged { target: chosen("list"), index: Some(1) }),
            ("drawn", down("drawn", KeyCode::Space)),
        ] {
            stop(harness, key).grab_focus();
            let heard = hears(harness, log, &["space"], &does);
            // The key, what it types, and what the control did, each once.
            let once = |event: &Event| heard.iter().filter(|heard| *heard == event).count() == 1;
            if ![&does, &down(key, KeyCode::Space), &typed(key, " ")].into_iter().all(once) {
                deaf.push((key, heard));
            }
        }
        assert!(deaf.is_empty(), "Space at these, and what was heard: {deaf:#?}");

        let select = harness.expect("select");
        select.grab_focus();
        hears(harness, log, &["space"], &typed("select", " "));
        let list = std::iter::successors(select.first_child(), WidgetExt::next_sibling)
            .find(gtk::prelude::ObjectExt::is::<gtk::Popover>)
            .expect("its list");
        assert!(list.is_visible(), "Space opens the list");
    });
}

/// Catches: a person without a mouse who does not get out of a field of several
/// lines, as Tab is typed into it.
#[test]
fn tab_leaves_a_field_of_several_lines() {
    with_controls(|harness, log| {
        let gained = |key: &str| Event::FocusGained { target: NodeId::from_key(key) };
        let goes = |keys: &str, to: &str| {
            let heard = hears(harness, log, &[keys], &gained(to));
            assert!(log.borrow().contains(&gained(to)), "{keys} to `{to}`: {heard:?}");
            let changed = heard.iter().any(|event| matches!(event, Event::TextChanged { .. }));
            assert!(!changed, "{keys} types nothing: {heard:?}");
        };
        // In from either side, and out on either.
        harness.expect("before").grab_focus();
        goes("Tab", "lines");
        goes("Tab", "button");
        goes("shift+Tab", "lines");
        goes("shift+Tab", "before");
    });
}

/// Catches: a letter that a list searches by and never gets, as an input
/// method keeps it; and one a component is told twice.
#[test]
fn a_letter_is_a_key_and_what_it_types_where_no_text_is_drawn() {
    with_controls(|harness, log| {
        for key in ["rows", "list", "button"] {
            stop(harness, key).grab_focus();
            let heard = hears(harness, log, &["b"], &typed(key, "b"));
            assert_eq!(heard, [down(key, KeyCode::Character('B')), typed(key, "b")], "{key}");
        }
        // With Ctrl it types nothing.
        let modifiers = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        let target = Some(NodeId::from_key("button"));
        let held = Event::KeyDown { target, key: KeyCode::Character('B'), modifiers };
        let heard = hears(harness, log, &["ctrl+b"], &held);
        assert!(heard.contains(&held), "{heard:?}");
        assert!(!heard.iter().any(|event| matches!(event, Event::TextInput { .. })), "{heard:?}");
        // GTK's own text tells the change, and nobody says it again.
        stop(harness, "lines").grab_focus();
        let heard = hears(harness, log, &["b"], &down("lines", KeyCode::Character('B')));
        assert!(heard.iter().any(|event| matches!(event, Event::TextChanged { .. })), "{heard:?}");
        assert!(!heard.contains(&typed("lines", "b")), "{heard:?}");
        // A text in a widget of the application's own is that widget's.
        let hosted = harness.expect("hosted").downcast::<gtk::Entry>().expect("an entry");
        hosted.grab_focus();
        let key = down("hosted", KeyCode::Character('B'));
        assert_eq!(hears(harness, log, &["b"], &key), [key], "a hosted text");
        assert_eq!(hosted.text(), "b");
    });
}

/// Catches: an editor the application draws that no longer composes, or that
/// is told a letter by its input method and by the window.
#[test]
fn a_drawn_editor_keeps_its_input_method_while_it_takes_text() {
    with_controls(|harness, log| {
        let composes = || {
            harness.with_registry(|registry| {
                let input = &registry.windows[&WindowId::PRIMARY].input;
                input
                    .key_controller
                    .as_ref()
                    .and_then(gtk::EventControllerKey::im_context)
                    .is_some()
            })
        };
        harness.expect("editor").grab_focus();
        let heard = hears(harness, log, &["b", "space"], &typed("editor", " "));
        let texts = |heard: &[Event]| -> Vec<Event> {
            heard.iter().filter(|event| matches!(event, Event::TextInput { .. })).cloned().collect()
        };
        assert_eq!(
            texts(&heard),
            [typed("editor", "b"), typed("editor", " ")],
            "of all that was heard: {:?}",
            log.borrow()
        );
        assert!(composes());

        // Two keys are one letter: GTK's own input method composes it. Its
        // first is one that types nothing, so that no other test's keys do.
        let file = gtk::glib::user_runtime_dir().join("rustnative-test-compose-acute");
        std::fs::write(&file, "<Pause> <e> : \"é\"\n").expect("a compose file");
        gtk::IMContextSimple::new().add_compose_file(file.to_str().expect("a path in UTF-8"));
        let heard = hears(harness, log, &["Pause", "e"], &typed("editor", "é"));
        assert_eq!(texts(&heard), [typed("editor", "é")]);
        let target = Some(NodeId::from_key("editor"));
        let started = Event::Composition { target, composition: Composition::Started };
        assert!(heard.contains(&started), "composed, not only typed: {heard:?}");

        // While it is read-only it is no place for text, and Space is a key.
        hears(harness, log, &["F2"], &down("editor", KeyCode::Function(2)));
        assert!(!composes());
        let heard = hears(harness, log, &["space"], &down("editor", KeyCode::Space));
        assert_eq!(heard, [down("editor", KeyCode::Space)]);
        hears(harness, log, &["F2"], &down("editor", KeyCode::Function(2)));
        assert!(composes());
        let heard = hears(harness, log, &["b"], &typed("editor", "b"));
        assert_eq!(texts(&heard), [typed("editor", "b")]);
    });
}
