//! Input on real GTK windows (Phase 3): shortcuts, keys to the focused
//! node, focus, pointer and wheel routing, gestures, hover, cursors, drops,
//! the clipboard, and input-method composition.
//!
//! Samples enter where GDK's own events enter the backend — the window's
//! controllers' handlers, as `Raw` samples and `Work` items — because no
//! compositor lets a test inject input into a Wayland client. Under X11,
//! `real_x11_input_reaches_the_component` additionally drives the XTest
//! extension, which is real input from the X server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib::translate::IntoGlib as _;
use gtk::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, Application, ClipboardAction, Command,
    CommandId, Component, ComponentContext, Composition, Cursor, DragData, DropEffect, Event,
    InputInterest, InputRequests, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, PointerButton,
    PointerButtons, PointerKind, PointerPhase, Rect, RowStyle, Shortcut, Size, SizeMode,
    WheelDelta, Window, WindowId,
};
use unicode_segmentation::UnicodeSegmentation as _;

use super::backend::{Work, post};
use super::input::Stroke;
use super::input::pointer::{Raw, Scrolled};
use super::testing::{Harness, on_gtk, pump_until, pump_until_or};

const SAVE: CommandId = CommandId::new("test.save");

type Log = Rc<RefCell<Vec<Event>>>;

struct Surface {
    log: Log,
    input: Option<InputRequests>,
}

impl Component for Surface {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, input: None }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::DragEnter { .. } | Event::DragOver { .. })
            && let Some(input) = &self.input
        {
            input.set_drop_effect(DropEffect::Copy);
        }
        if matches!(event, Event::KeyDown { key: KeyCode::Function(2), .. })
            && let Some(input) = &self.input
        {
            input.set_caret_area("custom", Rect::new(7, 9, 1, 16));
        }
        self.log.borrow_mut().push(event);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        context
            .command(Command::new(SAVE, "Save").shortcut(Shortcut::ctrl(KeyCode::Character('s'))));
        let pad = LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(80));
        Node::column(
            "root",
            [
                Node::text_input("field", ""),
                Node::column_with_layout("pad", [], pad, rustnative_core::ColumnStyle::new())
                    .with_input(InputInterest::new().pointer().wheel().gestures().drop_target())
                    .with_cursor(Cursor::Pointer),
                Node::column("custom", []).with_accessibility(
                    rustnative_core::AccessibilityInfo::new(
                        rustnative_core::AccessibilityRole::TextInput,
                    )
                    .name("Custom")
                    .focusable(true),
                ),
            ],
        )
    }
}

fn launch(log: &Log) -> (Application, Log) {
    (
        Application::new(Surface::new(log.clone()), Window::new("Input", Size::new(320, 240))),
        log.clone(),
    )
}

fn events(log: &Log, matching: impl Fn(&Event) -> bool) -> Vec<Event> {
    log.borrow().iter().filter(|event| matching(event)).cloned().collect()
}

/// The pad's origin in the window root's coordinates.
fn pad_origin(harness: &Harness) -> (f64, f64) {
    let pad = harness.expect("pad");
    let root = harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].root.clone());
    let point = pad.compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0)).expect("same tree");
    (f64::from(point.x()), f64::from(point.y()))
}

fn sample(
    phase: PointerPhase,
    x: f64,
    y: f64,
    button: Option<PointerButton>,
    buttons: PointerButtons,
) -> Raw {
    Raw::Sample {
        phase,
        pointer: super::input::pointer::MOUSE,
        sequence: None,
        kind: PointerKind::Mouse,
        x,
        y,
        button,
        buttons,
        modifiers: KeyModifiers::default(),
        pressure: None,
        tilt: None,
        rotation: None,
    }
}

#[test]
fn a_shortcut_reaches_its_command_before_the_focused_field() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.expect("field").grab_focus();
        harness.pump();
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        let taken = super::backend::answer(WindowId::PRIMARY, |registry| {
            registry.shortcut(WindowId::PRIMARY, KeyCode::Character('S'), ctrl, false)
        });
        assert_eq!(taken, Some(true), "Ctrl+S is the command's");
        assert_eq!(
            events(&log, |event| matches!(event, Event::Command { .. })),
            vec![Event::Command { id: SAVE }]
        );
        let other = super::backend::answer(WindowId::PRIMARY, |registry| {
            registry.shortcut(WindowId::PRIMARY, KeyCode::Character('Q'), ctrl, false)
        });
        assert_eq!(other, Some(false), "Ctrl+Q is nobody's");
    });
}

#[test]
fn focus_and_keys_go_to_the_focused_node() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.expect("field").grab_focus();
        pump_until("focus on the field", Duration::from_secs(2), || {
            harness.pump();
            !events(&log, |event| matches!(event, Event::FocusGained { .. })).is_empty()
        });
        let field = NodeId::from_key("field");
        assert_eq!(
            events(&log, |event| matches!(event, Event::FocusGained { .. })),
            vec![Event::FocusGained { target: field }]
        );
        post(Work::Key {
            window: WindowId::PRIMARY,
            key: KeyCode::Enter,
            modifiers: KeyModifiers::default(),
            stroke: Stroke::Pressed,
        });
        harness.pump();
        assert!(log.borrow().contains(&Event::key_down(
            Some(field),
            KeyCode::Enter,
            KeyModifiers::default()
        )));

        // A text the application draws takes focus, loses it the field's way,
        // and gets an input method: committed text and compositions reach it.
        let custom = NodeId::from_key("custom");
        let custom_widget = harness.expect("custom");
        assert!(custom_widget.is_focusable(), "a focusable container is a GTK focus stop");
        custom_widget.grab_focus();
        pump_until("focus on the container", Duration::from_secs(2), || {
            harness.pump();
            log.borrow().contains(&Event::FocusGained { target: custom })
        });
        assert!(log.borrow().contains(&Event::FocusLost { target: field }));
        let say = |node, composition| {
            post(Work::Composition { window: WindowId::PRIMARY, target: Some(node), composition });
        };
        let commit = |text: &str| Composition::Committed { text: text.into() };
        say(custom, Composition::Started);
        say(custom, Composition::Updated { text: "ni".into(), cursor: 2 });
        say(custom, commit("你"));
        say(custom, commit("a"));
        // What an input method says late names the node it was for (H4).
        say(field, commit("late"));
        harness.pump();
        let compositions: Vec<Event> = events(&log, |event| {
            matches!(event, Event::Composition { .. } | Event::TextInput { .. })
        });
        assert_eq!(
            compositions,
            vec![
                Event::Composition { target: Some(custom), composition: Composition::Started },
                Event::Composition {
                    target: Some(custom),
                    composition: Composition::Updated { text: "ni".into(), cursor: 2 }
                },
                Event::Composition {
                    target: Some(custom),
                    composition: Composition::Committed { text: "你".into() }
                },
                Event::TextInput { target: Some(custom), text: "你".into() },
                Event::TextInput { target: Some(custom), text: "a".into() },
            ]
        );

        // What is being composed when focus leaves stays in its node, and
        // the input method goes on in no other (H3, H4).
        log.borrow_mut().clear();
        say(custom, Composition::Updated { text: "한".into(), cursor: 1 });
        harness.pump();
        harness.expect("field").grab_focus();
        pump_until("focus back on the field", Duration::from_secs(2), || {
            harness.pump();
            log.borrow().contains(&Event::FocusGained { target: field })
        });
        say(custom, commit("한"));
        harness.pump();
        let text = events(&log, |event| matches!(event, Event::TextInput { .. }));
        assert_eq!(text, [Event::TextInput { target: Some(custom), text: "한".into() }]);
    });
}

#[test]
fn pointer_samples_reach_the_interested_node_in_its_coordinates() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let (x, y) = pad_origin(&harness);
        let pad = NodeId::from_key("pad");
        let primary = PointerButtons::none().with(PointerButton::Primary);
        let route = |raw: Raw| {
            super::backend::answer(WindowId::PRIMARY, |registry| {
                registry.pointer(WindowId::PRIMARY, raw)
            })
        };
        route(sample(PointerPhase::Move, x + 10.0, y + 10.0, None, PointerButtons::none()));
        route(sample(
            PointerPhase::Down,
            x + 10.0,
            y + 10.0,
            Some(PointerButton::Primary),
            primary,
        ));
        route(sample(
            PointerPhase::Up,
            x + 11.0,
            y + 10.0,
            Some(PointerButton::Primary),
            PointerButtons::none(),
        ));
        harness.pump();
        assert!(log.borrow().contains(&Event::PointerEnter { target: pad }), "hover began");
        let down = events(&log, |event| matches!(event, Event::PointerDown { .. }));
        let [Event::PointerDown { target, pointer }] = down.as_slice() else {
            panic!("one press: {down:?}")
        };
        assert_eq!(*target, pad);
        assert_eq!((pointer.position().x, pointer.position().y), (10, 10), "local coordinates");
        assert_eq!(events(&log, |event| matches!(event, Event::PointerUp { .. })).len(), 1);
        // A press-and-release in place is a tap.
        assert!(
            events(&log, |event| matches!(event, Event::Gesture { .. })).iter().any(|event| {
                matches!(
                    event,
                    Event::Gesture { gesture: rustnative_core::Gesture::Tap { .. }, .. }
                )
            }),
            "a tap was recognized"
        );

        // A wheel over the pad is the pad's, and GTK does not also scroll.
        let scroll = |by| route(Raw::Scroll { x: x + 5.0, y: y + 5.0, by });
        assert_eq!(scroll(Scrolled::Lines(0.0, 120.0)), Some(gtk::glib::Propagation::Stop));
        // A touchpad's small movements add up: none is lost, and none is told
        // as nothing.
        for _ in 0..5 {
            assert_eq!(scroll(Scrolled::Pixels(0.0, 0.4)), Some(gtk::glib::Propagation::Stop));
        }
        let wheel = |delta| Event::Wheel { target: pad, delta };
        let pixel = wheel(WheelDelta::Pixels { x: 0, y: 1 });
        assert_eq!(
            events(&log, |event| matches!(event, Event::Wheel { .. })),
            [wheel(WheelDelta::Lines { x: 0, y: 120 }), pixel.clone(), pixel]
        );

        route(Raw::Left);
        harness.pump();
        assert!(log.borrow().contains(&Event::PointerLeave { target: pad }), "hover ended");
        assert_eq!(
            harness.expect("pad").cursor().and_then(|cursor| cursor.name()).as_deref(),
            Some("pointer"),
            "the declared cursor"
        );
    });
}

#[test]
fn a_finger_and_a_pen_reach_the_component_as_what_they_are() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let (x, y) = pad_origin(&harness);
        for (kind, id) in [(PointerKind::Touch, 11), (PointerKind::Pen, 12)] {
            for (phase, buttons) in [
                (PointerPhase::Down, PointerButtons::none().with(PointerButton::Primary)),
                (PointerPhase::Up, PointerButtons::none()),
            ] {
                let raw = Raw::Sample {
                    phase,
                    pointer: id,
                    sequence: (kind == PointerKind::Touch).then_some(1),
                    kind,
                    x: x + 10.0,
                    y: y + 10.0,
                    button: Some(PointerButton::Primary),
                    buttons,
                    modifiers: KeyModifiers::default(),
                    pressure: (kind == PointerKind::Pen).then_some(0.5),
                    tilt: (kind == PointerKind::Pen).then_some((10.0, -20.0)),
                    rotation: None,
                };
                super::backend::answer(WindowId::PRIMARY, |registry| {
                    registry.pointer(WindowId::PRIMARY, raw)
                });
            }
        }
        harness.pump();
        let downs: Vec<(PointerKind, Option<f32>, bool)> = log
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::PointerDown { pointer, .. } => {
                    Some((pointer.kind(), pointer.pressure(), pointer.tilt().is_some()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(downs, [(PointerKind::Touch, None, false), (PointerKind::Pen, Some(0.5), true)]);
    });
}

// L6-F41
#[test]
fn a_back_button_is_held_until_its_own_release() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let (x, y) = pad_origin(&harness);
        // What GDK says: it has no modifier for this button.
        let none = PointerButtons::none();
        for (phase, button) in [
            (PointerPhase::Down, Some(PointerButton::Back)),
            (PointerPhase::Move, None),
            (PointerPhase::Up, Some(PointerButton::Back)),
            (PointerPhase::Move, None),
        ] {
            super::backend::answer(WindowId::PRIMARY, |registry| {
                registry.pointer(WindowId::PRIMARY, sample(phase, x + 10.0, y + 10.0, button, none))
            });
        }
        harness.pump();
        let held: Vec<bool> = log
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::PointerDown { pointer, .. }
                | Event::PointerMove { pointer, .. }
                | Event::PointerUp { pointer, .. } => {
                    Some(pointer.buttons().contains(PointerButton::Back))
                }
                _ => None,
            })
            .collect();
        assert_eq!(held, [true, true, false, false]);
    });
}

mod heard_im {
    //! An input method that writes down where it is told the caret is, and
    //! composes what a test says.

    use std::cell::{Cell, RefCell};

    use gtk::glib;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct HeardIm {
        pub(super) caret: Cell<Option<(i32, i32, i32, i32)>>,
        pub(super) composed: RefCell<&'static str>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HeardIm {
        const NAME: &'static str = "RnTestHeardIm";
        type Type = super::HeardIm;
        type ParentType = gtk::IMContext;
    }

    impl ObjectImpl for HeardIm {}

    impl IMContextImpl for HeardIm {
        fn set_cursor_location(&self, area: &gtk::gdk::Rectangle) {
            crate::gtk::backend::guarded(
                "HeardIm::set_cursor_location",
                None,
                || (),
                || self.caret.set(Some((area.x(), area.y(), area.width(), area.height()))),
            );
        }

        fn preedit_string(&self) -> (glib::GString, gtk::pango::AttrList, i32) {
            crate::gtk::backend::guarded(
                "HeardIm::preedit_string",
                None,
                || (glib::GString::new(), gtk::pango::AttrList::new(), 0),
                || ((*self.composed.borrow()).into(), gtk::pango::AttrList::new(), 1),
            )
        }
    }
}

gtk::glib::wrapper! {
    pub struct HeardIm(ObjectSubclass<heard_im::HeardIm>) @extends gtk::IMContext;
}

// L6-F66, and U43 review T2: what the input method itself was told.
#[test]
fn the_input_method_is_told_where_the_caret_is() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, _log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        let custom = harness.expect("custom");
        custom.grab_focus();
        harness.pump();
        // A context that comes once the caret was told to another one.
        let im: HeardIm = gtk::glib::Object::new();
        harness.with_registry(|registry| {
            let input = &mut registry.windows.get_mut(&WindowId::PRIMARY).expect("open").input;
            input.im = Some(im.clone().upcast());
            registry.after_change(WindowId::PRIMARY).expect("applied");
        });
        let told = || {
            harness.pump();
            gtk::subclass::prelude::ObjectSubclassIsExt::imp(&im).caret.get()
        };
        let corner = || {
            let origin = gtk::graphene::Point::new(0.0, 0.0);
            let point = custom.compute_point(&window, &origin).expect("same tree");
            #[allow(clippy::cast_possible_truncation, reason = "a pixel coordinate")]
            (point.x().round() as i32, point.y().round() as i32)
        };
        pump_until("the corner, before the node says more", Duration::from_secs(2), || {
            let (x, y) = corner();
            told() == Some((x, y, 0, 0))
        });
        post(Work::Key {
            window: WindowId::PRIMARY,
            key: KeyCode::Function(2),
            modifiers: KeyModifiers::default(),
            stroke: Stroke::Pressed,
        });
        pump_until("the caret the node drew", Duration::from_secs(2), || {
            let (x, y) = corner();
            told() == Some((x + 7, y + 9, 1, 16))
        });
    });
}

/// An editor that keeps its text itself and shows what is being composed:
/// it takes no digits, Enter sends it, and F2 makes it read-only or not. After
/// F3 it shows a letter only as a click asks for it, as from a task.
struct Editor {
    log: Log,
    text: String,
    composing: String,
    read_only: bool,
    late: Option<String>,
}

impl Component for Editor {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, text: String::new(), composing: String::new(), read_only: false, late: None }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let info = AccessibilityInfo::new(AccessibilityRole::TextInput).name("Editor");
        let info = info.focusable(true).read_only(self.read_only);
        let shown = [Node::label("line", &self.text), Node::label("composing", &self.composing)];
        let editor = Node::column("editor", shown).with_accessibility(info);
        Node::column("root", [editor, Node::button("apply", "Apply")])
    }
    fn update(&mut self, event: Event) {
        match &event {
            Event::TextInput { text, .. } if self.late.is_some() => {
                self.late.as_mut().expect("late").push_str(text);
            }
            Event::Click { .. } => {
                let late = self.late.as_mut().filter(|late| !late.is_empty());
                self.text.extend(late.map(|late| late.remove(0)));
            }
            Event::KeyDown { key: KeyCode::Function(3), .. } => self.late = Some(String::new()),
            Event::TextInput { text, .. } => {
                self.text.extend(text.chars().filter(|letter| !letter.is_ascii_digit()));
            }
            Event::Composition { composition: Composition::Updated { text, .. }, .. } => {
                self.composing.clone_from(text);
            }
            Event::Composition { .. } => self.composing.clear(),
            Event::KeyDown { key: KeyCode::Function(2), .. } => self.read_only ^= true,
            Event::KeyDown { key: KeyCode::Backspace, .. } => {
                let last = self.text.grapheme_indices(true).next_back();
                self.text.truncate(last.map_or(0, |(at, _)| at));
            }
            Event::KeyDown { key: KeyCode::Enter, .. } => self.text.clear(),
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

// U41b, I2 on GTK: a method that corrects what it typed (ibus-unikey writes
// "tiê" for "tie" and one more "e") was told of no text, and could take
// nothing back.
#[test]
fn an_input_method_edits_the_text_before_the_caret() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application = Application::new(
            Editor::new(log.clone()),
            Window::new("Surrounding", Size::new(320, 240)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.gtk_window(WindowId::PRIMARY).expect("a window").present();
        harness.expect("editor").grab_focus();
        harness.pump();
        let im: HeardIm = gtk::glib::Object::new();
        harness.with_registry(|registry| {
            let runtime = registry.windows.get_mut(&WindowId::PRIMARY).expect("open");
            let snapshot = &runtime.renderer.snapshot;
            runtime.input.take_input_method(WindowId::PRIMARY, im.clone().upcast(), snapshot);
        });
        let commit = |text: &str| im.emit_by_name::<()>("commit", &[&text]);
        let compose = |text: &'static str| {
            *gtk::subclass::prelude::ObjectSubclassIsExt::imp(&im).composed.borrow_mut() = text;
            let step = if text.is_empty() { "preedit-end" } else { "preedit-changed" };
            im.emit_by_name::<()>(step, &[]);
        };
        let press = |key| {
            let (window, modifiers) = (WindowId::PRIMARY, KeyModifiers::default());
            post(Work::Key { window, key, modifiers, stroke: Stroke::Pressed });
        };
        let shows = || {
            harness.pump();
            harness.expect_as::<gtk::Label>("line").text().to_string()
        };
        let told = || {
            harness.pump();
            let (text, caret, anchor) = im.surrounding_with_selection().expect("it is told");
            let end = i32::try_from(text.len()).expect("a short text");
            assert_eq!((caret, anchor), (end, end), "{text}");
            text.to_string()
        };
        assert_eq!(told(), "", "nothing is typed yet");
        for letter in ["t", "i", "e"] {
            commit(letter);
        }
        assert_eq!((shows(), told()), ("tie".into(), "tie".into()));
        assert!(im.delete_surrounding(-1, 1));
        commit("ê");
        assert_eq!((shows(), told()), ("tiê".into(), "tiê".into()));
        // The accent of a letter alone, and what is composed after it.
        commit("e\u{301}");
        compose("x");
        harness.pump();
        log.borrow_mut().clear();
        assert!(im.delete_surrounding(-1, 1));
        assert_eq!((shows(), told()), ("tiêe".into(), "tiêe".into()));
        let (target, modifiers) = (Some(NodeId::from_key("editor")), KeyModifiers::default());
        let step = |composition| Event::Composition { target, composition };
        assert_eq!(
            *log.borrow(),
            [
                step(Composition::Cancelled),
                Event::key_down(target, KeyCode::Backspace, modifiers),
                Event::KeyUp { target, key: KeyCode::Backspace, modifiers },
                Event::TextInput { target, text: "e".into() },
                step(Composition::Started),
                step(Composition::Updated { text: "x".into(), cursor: 1 }),
            ]
        );
        compose("");
        // More than it typed, and a place that is not before the caret.
        assert!(!im.delete_surrounding(-9, 9) && !im.delete_surrounding(-3, 1));
        assert_eq!((shows(), told()), ("tiêe".into(), "tiêe".into()));
        // A key, a press, and the component's own change: other text is
        // before the caret then.
        let keys = harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].input.key_controller.clone().expect("a controller")
        });
        // As GTK does with a key that the method let through. That a modifier
        // alone moves no caret is not tested: GTK asks for that of the event
        // itself, and a signal emitted here has none.
        let (left, held) = (gtk::gdk::Key::Left.into_glib(), gtk::gdk::ModifierType::empty());
        keys.emit_by_name::<bool>("key-pressed", &[&left, &0_u32, &held]);
        assert_eq!((shows(), told()), ("tiêe".into(), String::new()));
        assert!(!im.delete_surrounding(-1, 1));
        commit("n");
        assert_eq!(told(), "n");
        super::backend::answer(WindowId::PRIMARY, |registry| {
            let (primary, none) = (Some(PointerButton::Primary), PointerButtons::none());
            registry.pointer(WindowId::PRIMARY, sample(PointerPhase::Down, 5.0, 5.0, primary, none))
        });
        assert_eq!((shows(), told()), ("tiêen".into(), String::new()));
        commit("g");
        assert_eq!(told(), "g");
        press(KeyCode::Enter);
        assert_eq!((shows(), told()), (String::new(), String::new()), "sent");
        // What was composed goes before it is committed, and the editor,
        // which showed it, changes: typing all the same.
        compose("ng");
        harness.pump();
        assert_eq!(harness.expect_as::<gtk::Label>("composing").text(), "ng");
        compose("");
        commit("ng");
        assert_eq!((shows(), told()), ("ng".into(), "ng".into()));
        assert!(im.delete_surrounding(-1, 1));
        assert_eq!((shows(), told()), ("n".into(), "n".into()));
        // A digit changes nothing here, and what the editor does after the
        // next letter is its own doing.
        commit("7");
        commit("g");
        assert_eq!(shows(), "ng");
        press(KeyCode::Enter);
        assert_eq!((shows(), told()), (String::new(), String::new()), "sent again");
        // Where nothing can be typed the method is told so, not of a text
        // that is empty: it would go on correcting what it wrote.
        press(KeyCode::Function(2));
        harness.pump();
        assert!(im.surrounding_with_selection().is_none() && !im.delete_surrounding(-1, 1));
        press(KeyCode::Function(2));
        assert_eq!(told(), "", "it can be changed again");
        // Letters it shows later are as much typed: the method can correct
        // them.
        press(KeyCode::Function(3));
        commit("a");
        commit("b");
        assert_eq!((shows(), told()), (String::new(), "ab".into()));
        harness.click("apply");
        assert_eq!((shows(), told()), ("a".into(), "ab".into()));
        harness.click("apply");
        assert_eq!((shows(), told()), ("ab".into(), "ab".into()));
        assert!(im.delete_surrounding(-1, 1));
        assert_eq!((shows(), told()), ("a".into(), "a".into()));
        // Those it has not shown when the focus leaves are not waited for: the
        // editor's changes after the focus is back are its own.
        for letter in ["c", "e", "f"] {
            commit(letter);
        }
        harness.pump();
        harness.expect("apply").grab_focus();
        harness.pump();
        harness.expect("editor").grab_focus();
        harness.pump();
        let next: HeardIm = gtk::glib::Object::new();
        harness.with_registry(|registry| {
            let runtime = registry.windows.get_mut(&WindowId::PRIMARY).expect("open");
            let snapshot = &runtime.renderer.snapshot;
            runtime.input.take_input_method(WindowId::PRIMARY, next.clone().upcast(), snapshot);
        });
        next.emit_by_name::<()>("commit", &[&"d"]);
        let kept = || {
            let line = shows();
            (line, next.surrounding_with_selection().expect("it is told").0.to_string())
        };
        assert_eq!(kept(), ("a".into(), "d".into()));
        harness.click("apply");
        assert_eq!(kept(), ("ac".into(), "d".into()));
        harness.click("apply");
        assert_eq!(kept(), ("ace".into(), String::new()));
    });
}

/// A row whose children have their centers at different heights.
struct Uneven;

impl Component for Uneven {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn update(&mut self, _event: Event) {}
    fn view(&self) -> Node {
        let tall = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(120));
        let low = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(30));
        Node::row_with_layout(
            "row",
            [
                Node::button_with_layout("first", "First", tall),
                Node::button_with_layout("second", "Second", low),
                Node::button_with_layout("third", "Third", tall),
            ],
            LayoutStyle::new(),
            RowStyle::new().align_items(Alignment::Start),
        )
    }
}

#[test]
fn tab_follows_the_declared_order_whatever_the_children_s_places() {
    on_gtk(|| {
        let mut application =
            Application::new(Uneven::new(()), Window::new("Tab", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.settle();
        let walk = |direction| {
            window.child_focus(direction);
            let focus = gtk::prelude::GtkWindowExt::focus(&window).expect("something has focus");
            ["first", "second", "third"]
                .into_iter()
                .find(|key| harness.expect(key) == focus)
                .expect("one of the three")
        };
        let forward = [0; 3].map(|_| walk(gtk::DirectionType::TabForward));
        assert_eq!(forward, ["first", "second", "third"]);
        let backward = [0; 2].map(|_| walk(gtk::DirectionType::TabBackward));
        assert_eq!(backward, ["second", "first"]);
    });
}

/// Buttons `a` to `e`, `c` and `d` in a box of their own, without those a
/// link names; `cd` takes the box too.
struct Thinned {
    gone: String,
}

impl Component for Thinned {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { gone: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn update(&mut self, event: Event) {
        if let Event::DeepLink { url } = event {
            self.gone = url;
        }
    }
    fn view(&self) -> Node {
        let buttons = |keys: &[&str]| {
            keys.iter()
                .filter(|key| !self.gone.contains(**key))
                .map(|key| Node::button(*key, *key))
                .collect::<Vec<_>>()
        };
        let mut rows = buttons(&["a", "b"]);
        if self.gone != "cd" {
            rows.push(Node::column("box", buttons(&["c", "d"])));
        }
        rows.extend(buttons(&["e"]));
        Node::column("page", rows)
    }
}

/// Focuses `on`, removes `gone`, and presses Tab or Shift+Tab: what the
/// window said had the focus before the key, where GTK's own traversal would
/// have gone, and where the key went.
fn tab_after_removing(on: &str, gone: &str, backwards: bool) -> (bool, String, String) {
    use gtk::glib::translate::IntoGlib as _;

    let mut application =
        Application::new(Thinned::new(()), Window::new("Tab", Size::new(320, 240)));
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { Harness::attach(&mut application) };
    let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
    let focused = || {
        let focus = gtk::prelude::GtkWindowExt::focus(&window)?;
        ["a", "b", "c", "d", "e"]
            .into_iter()
            .find(|key| harness.widget(WindowId::PRIMARY, key).as_ref() == Some(&focus))
            .map(ToOwned::to_owned)
    };
    let remove = || {
        post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url: String::new() }));
        harness.pump();
        harness.settle();
        assert!(harness.expect(on).grab_focus());
        harness.settle();
        assert_eq!(focused().as_deref(), Some(on));
        post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url: gone.to_owned() }));
        harness.pump();
        harness.settle();
    };
    let (direction, key, held) = if backwards {
        let shift = gtk::gdk::ModifierType::SHIFT_MASK;
        (gtk::DirectionType::TabBackward, gtk::gdk::Key::ISO_Left_Tab, shift)
    } else {
        let none = gtk::gdk::ModifierType::empty();
        (gtk::DirectionType::TabForward, gtk::gdk::Key::Tab, none)
    };
    window.present();

    remove();
    window.child_focus(direction);
    let own = focused().unwrap_or_default();

    remove();
    let nowhere = focused().is_none();
    let keys = harness.with_registry(|registry| {
        registry.windows[&WindowId::PRIMARY].input.key_controller.clone().expect("a controller")
    });
    // What GTK does with a key press: the window's controller first, and its
    // own traversal if that lets the key through.
    if !keys.emit_by_name::<bool>("key-pressed", &[&key.into_glib(), &0_u32, &held]) {
        window.child_focus(direction);
    }
    harness.pump();
    (nowhere, own, focused().unwrap_or_default())
}

// L5-F16, U51 A37: the probe of where GTK's traversal goes on from, and the
// rule every other backend follows.
#[test]
fn tab_after_the_focused_node_was_removed_goes_to_its_neighbour() {
    on_gtk(|| {
        for (on, gone, backwards, expected) in [
            ("c", "c", false, "d"),
            ("c", "c", true, "b"),
            ("d", "d", false, "e"),
            ("c", "cd", false, "e"),
            ("d", "cd", true, "b"),
            ("e", "e", false, "a"),
            ("a", "a", true, "e"),
        ] {
            let (nowhere, own, moved) = tab_after_removing(on, gone, backwards);
            println!("{gone} removed, backwards {backwards}: GTK alone goes to {own:?}");
            assert!(nowhere, "{gone} removed: GTK put the focus on another node");
            assert_eq!(moved, expected, "{gone} removed, backwards: {backwards}");
        }
    });
}

/// Two editors that draw their text themselves; a link takes the first one
/// away, as it says.
struct Leaving {
    log: Log,
    how: String,
}

impl Component for Leaving {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, how: String::new() }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn update(&mut self, event: Event) {
        if let Event::DeepLink { url } = event {
            self.how = url;
        } else {
            self.log.borrow_mut().push(event);
        }
    }
    fn view(&self) -> Node {
        let editor = |key: &str| {
            Node::column(key, []).with_accessibility(
                rustnative_core::AccessibilityInfo::new(
                    rustnative_core::AccessibilityRole::TextInput,
                )
                .focusable(true),
            )
        };
        let first = match self.how.as_str() {
            "" => vec![Node::column("box", [editor("editor")])],
            "removed" => vec![Node::column("box", [])],
            "a label now" => vec![Node::column("box", [Node::label("editor", "gone")])],
            _ => vec![],
        };
        Node::column("page", first.into_iter().chain([editor("other")]))
    }
}

/// What is heard once the focused editor goes, `composing` "ni" or nothing,
/// and the other one has the keyboard, which GTK may give it by itself. Its
/// input method says the end of the word late, before that and after.
fn heard_of_a_removal(how: &str, composing: bool) -> Vec<Event> {
    let log: Log = Rc::default();
    let window = Window::new("Leaving", Size::new(320, 240));
    let mut application = Application::new(Leaving::new(log.clone()), window);
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { Harness::attach(&mut application) };
    harness.gtk_window(WindowId::PRIMARY).expect("a window").present();
    let focus = |key: &str| {
        let what = format!("{key} is told of its focus ({how}, composing: {composing})");
        assert!(harness.expect(key).grab_focus());
        let gained = Event::FocusGained { target: NodeId::from_key(key) };
        pump_until(&what, Duration::from_secs(2), || {
            harness.pump();
            log.borrow().contains(&gained)
        });
    };
    let method = || {
        harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].input.im.clone().expect("an input method")
        })
    };
    let end = |im: &gtk::IMContext| {
        im.emit_by_name::<()>("preedit-end", &[]);
        harness.settle();
        harness.pump();
    };
    focus("editor");
    let first = method();
    if composing {
        first.emit_by_name::<()>("preedit-start", &[]);
        // As the method says it: a test cannot give it text of its own.
        post(Work::Composition {
            window: WindowId::PRIMARY,
            target: Some(NodeId::from_key("editor")),
            composition: Composition::Updated { text: "ni".into(), cursor: 2 },
        });
        harness.pump();
    }
    log.borrow_mut().clear();
    post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url: how.to_owned() }));
    harness.pump();
    harness.settle();
    end(&first);
    focus("other");
    end(&first);
    end(&method());
    log.take()
}

// U41b: the component hears from core what an editor that goes was in the
// middle of. What GTK says of the same afterwards is nobody's: neither the
// component's a second time, nor the editor's that gets the keyboard.
#[test]
fn what_a_removed_editor_was_in_the_middle_of_is_told_once_and_to_no_other() {
    on_gtk(|| {
        let target = NodeId::from_key("editor");
        for how in ["removed", "removed with its container", "a label now"] {
            for composing in [true, false] {
                let said = |composition| Event::Composition { target: Some(target), composition };
                let mut expected = match (composing, how) {
                    (false, _) => vec![],
                    // Still a node, so its word ends as at any loss of the focus.
                    (true, "a label now") => vec![
                        said(Composition::Committed { text: "ni".to_owned() }),
                        Event::TextInput { target: Some(target), text: "ni".to_owned() },
                    ],
                    (true, _) => vec![said(Composition::Cancelled)],
                };
                expected.push(Event::FocusLost { target });
                expected.push(Event::FocusGained { target: NodeId::from_key("other") });
                let heard = heard_of_a_removal(how, composing);
                assert_eq!(heard, expected, "{how}, composing: {composing}");
            }
        }
    });
}

// L6-F11
#[test]
fn a_shortcut_works_on_a_layout_without_latin_letters() {
    /// The keycode of C on every evdev keyboard, XTest's included.
    const C: u32 = 54;
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("changes the X server's layouts (tools/linux-session.sh xvfb)");
        return;
    }
    // On the GTK thread, so no other test types while the layouts differ.
    let read = on_gtk(|| {
        let layouts = |layouts: &str| {
            std::process::Command::new("setxkbmap").args(["-layout", layouts]).status()
        };
        let set = layouts("us,ru,il").ok()?;
        assert!(set.success(), "setxkbmap sets the layouts");
        let display = gtk::gdk::Display::default().expect("a display");
        let typed = |group| {
            display
                .translate_key(C, gtk::gdk::ModifierType::empty(), group)
                .map(|(keyval, _, _, _)| keyval)
        };
        // GDK hears of the new layouts from the server.
        let start = std::time::Instant::now();
        while typed(1) != Some(gtk::gdk::Key::Cyrillic_es)
            && start.elapsed() < Duration::from_secs(5)
        {
            super::testing::pump_for(Duration::from_millis(20));
        }
        let read = [0_u32, 1, 2].map(|group| {
            typed(i32::try_from(group).expect("small")).map(|keyval| {
                super::input::keys::key_code(
                    keyval,
                    super::input::keys::unshifted(&display, C, group),
                )
            })
        });
        assert!(layouts("us").is_ok_and(|status| status.success()), "the layout is put back");
        Some(read)
    });
    match read {
        Some(read) => {
            assert_eq!(read, [Some(KeyCode::Character('C')); 3], "US, Russian and Hebrew");
        }
        None => crate::skip::skip("setxkbmap is not installed"),
    }
}

#[test]
fn a_drop_negotiates_through_the_component() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let pad = NodeId::from_key("pad");
        let has_target = harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY]
                .renderer
                .registry
                .get(pad)
                .is_some_and(|object| object.drop.is_some())
        });
        assert!(has_target, "a drop-interested node has a GtkDropTarget");
        let data = DragData::new().with_text("hello");
        let effect = super::backend::answer(WindowId::PRIMARY, |registry| {
            registry.drag(
                WindowId::PRIMARY,
                Event::DragEnter {
                    target: pad,
                    data: data.clone(),
                    position: rustnative_core::Point::new(3, 4),
                },
            )
        });
        assert_eq!(effect, Some(DropEffect::Copy), "the component's answer");
        assert!(matches!(log.borrow().last(), Some(Event::DragEnter { .. })));
    });
}

#[test]
fn clipboard_changes_and_shortcuts_are_reported() {
    if !crate::skip::clipboard_or_skip() {
        return;
    }
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.clipboard().set_text("copied");
        pump_until("the clipboard change", Duration::from_secs(2), || {
            harness.pump();
            log.borrow().contains(&Event::ClipboardChanged { window: WindowId::PRIMARY })
        });
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        post(Work::Key {
            window: WindowId::PRIMARY,
            key: KeyCode::Character('V'),
            modifiers: ctrl,
            stroke: Stroke::Pressed,
        });
        pump_until("the paste", Duration::from_secs(2), || {
            harness.pump();
            log.borrow().iter().any(|event| matches!(event, Event::Clipboard { .. }))
        });
        assert!(log.borrow().iter().any(|event| matches!(
            event,
            Event::Clipboard { action: ClipboardAction::Paste { text: Some(text) }, .. } if text == "copied"
        )));
    });
}

/// Real input through the X server's XTest extension: a click on a button
/// and text typed into a field, delivered by the X server as for a person.
#[test]
fn real_x11_input_reaches_the_component() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip(
            "real input is injected through XTest, on a private X server (tools/linux-session.sh xvfb)",
        );
        return;
    }
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.expect("field").grab_focus();
        harness.pump();
        // With no window manager, X keyboard focus follows the pointer:
        // put it over the window.
        let surface =
            window.surface().and_downcast::<gdk4_x11::X11Surface>().expect("an X11 surface");
        let moved = std::process::Command::new("xdotool")
            .args(["mousemove", "--window", &surface.xid().to_string(), "20", "20"])
            .status();
        assert!(moved.is_ok_and(|status| status.success()), "xdotool moves the pointer");
        harness.pump();
        let typed =
            std::process::Command::new("xdotool").args(["type", "--delay", "20", "hi"]).status();
        assert!(
            typed.is_ok_and(|status| status.success()),
            "xdotool is installed (tools/linux-session.sh needs it)"
        );
        pump_until("typed text", Duration::from_secs(3), || {
            harness.pump();
            harness.expect_as::<gtk::Entry>("field").text() == "hi"
        });
        assert!(
            log.borrow()
                .iter()
                .any(|event| matches!(event, Event::TextChanged { value, .. } if value == "hi"))
        );
        assert!(
            log.borrow()
                .iter()
                .any(|event| matches!(event, Event::KeyDown { key: KeyCode::Character('H'), .. }))
        );
    });
}

/// Gives the X server its plain layout back.
struct UsKeyboard;

impl Drop for UsKeyboard {
    fn drop(&mut self) {
        let restored = std::process::Command::new("setxkbmap").args(["us", "-option"]).status();
        if !restored.is_ok_and(|status| status.success()) {
            eprintln!("the X server keeps this test's keyboard layout");
        }
    }
}

// L6-F11, and U43 review T1: the keys of a person whose layout is Russian
// at that moment, from the X server to the command they mean, once.
#[test]
fn a_real_ctrl_s_on_a_russian_layout_reaches_its_command_once() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip(
            "it changes the X server's keyboard, so it needs a private one \
             (tools/linux-session.sh xvfb)",
        );
        return;
    }
    on_gtk(|| {
        let run = |program: &str, arguments: &[&str]| {
            let status = std::process::Command::new(program).args(arguments).status();
            assert!(status.is_ok_and(|status| status.success()), "{program} {arguments:?}");
        };
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.expect("custom").grab_focus();
        let xid = window
            .surface()
            .and_downcast::<gdk4_x11::X11Surface>()
            .expect("an X11 surface")
            .xid()
            .to_string();
        // With no window manager, the keyboard follows the pointer.
        run("xdotool", &["mousemove", "--window", &xid, "20", "20"]);
        let _restored = UsKeyboard;
        // xdotool sends every key in the first layout, so that is the Russian
        // one, whose S key types ы.
        run("setxkbmap", &["-layout", "ru,us"]);
        super::testing::pump_for(Duration::from_millis(200));
        // Keys by their code, as a keyboard sends them.
        run("xdotool", &["key", "39"]);
        let typed = |log: &Log| {
            events(log, |event| matches!(event, Event::TextInput { text, .. } if text == "ы"))
        };
        pump_until("the layout to be Russian", Duration::from_secs(5), || {
            harness.pump();
            !typed(&log).is_empty()
        });
        log.borrow_mut().clear();
        run("xdotool", &["key", "ctrl+39"]);
        super::testing::pump_for(Duration::from_millis(500));
        harness.pump();
        let commands = events(&log, |event| matches!(event, Event::Command { .. }));
        assert_eq!(commands, [Event::Command { id: SAVE }]);
        assert!(typed(&log).is_empty(), "a shortcut types nothing");
    });
}

/// What tells a lost focus from an engine that is not composing: where the
/// keyboard is, and what ibus says of its engine.
fn keyboard_and_engine(window: &gtk::Window, widget: &gtk::Widget) -> String {
    let ask = |program: &str, arguments: &[&str]| {
        let said = std::process::Command::new(program).args(arguments).output();
        said.map_or_else(
            |error| format!("{program}: {error}"),
            |said| String::from_utf8_lossy(&said.stdout).trim().to_owned(),
        )
    };
    let begins = ["get", "org.freedesktop.ibus.engine.hangul", "initial-input-mode"];
    format!(
        "the window is active: {}, the node has the focus: {}, ibus's engine is {:?} and is set to \
         begin in {}",
        window.is_active(),
        widget.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN),
        ask("ibus", &["engine"]),
        ask("gsettings", &begins),
    )
}

/// A real input method: `ibus-hangul` composes two syllables from keys the
/// X server delivers, into GTK's own field and into a node the application
/// draws itself. The CI job `linux-ibus` starts the daemon and its Hangul
/// engine, already in Hangul mode.
#[test]
#[ignore = "needs an ibus daemon with its Hangul engine"]
fn ibus_hangul_composes_into_a_field_and_into_a_drawn_node() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let (mut application, log) = launch(&log);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        window.present();
        harness.pump();
        let xid = window
            .surface()
            .and_downcast::<gdk4_x11::X11Surface>()
            .expect("an X11 surface")
            .xid()
            .to_string();
        // ㅎㅏㄴ ㄱㅡㄹ on the two-set layout; the space commits the last.
        let keys = |keys: &[&str]| {
            let mut arguments = vec!["windowfocus", "--sync", &xid, "key", "--delay", "60"];
            arguments.extend(keys);
            let pressed = std::process::Command::new("xdotool").args(arguments).status();
            assert!(pressed.is_ok_and(|status| status.success()), "xdotool presses keys");
        };
        let word = ["g", "k", "s", "r", "m", "f", "space"];
        let soon = Duration::from_secs(10);

        harness.expect("field").grab_focus();
        harness.pump();
        keys(&word);
        let held = || harness.expect_as::<gtk::Entry>("field").text();
        let instead = || {
            let state = keyboard_and_engine(&window, &harness.expect("field"));
            format!("the word in the field, which holds {:?}; {state}", held())
        };
        pump_until_or(instead, soon, || {
            harness.pump();
            held().trim_end() == "한글"
        });

        log.borrow_mut().clear();
        harness.expect("custom").grab_focus();
        harness.pump();
        keys(&word);
        let committed = || -> String {
            log.borrow()
                .iter()
                .filter_map(|event| match event {
                    Event::Composition { composition: Composition::Committed { text }, .. }
                    | Event::TextInput { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect()
        };
        let instead = || {
            let state = keyboard_and_engine(&window, &harness.expect("custom"));
            format!("the word in the drawn node, which was given {:?}; {state}", committed())
        };
        pump_until_or(instead, soon, || {
            harness.pump();
            committed().trim_end() == "한글"
        });
        let previews = events(&log, |event| {
            matches!(event, Event::Composition { composition: Composition::Updated { .. }, .. })
        });
        assert!(previews.len() >= 4, "each syllable was shown as it grew: {previews:?}");
    });
}
