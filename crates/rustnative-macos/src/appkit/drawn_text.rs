//! Typing into a text that the application draws itself, with keys and with
//! an input method, in a real window.

use std::cell::RefCell;
use std::rc::Rc;

use objc2_app_kit::NSTextInputClient;
use objc2_foundation::{NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Command, CommandId, Component,
    ComponentContext, Composition, Event, InputRequests, KeyCode, KeyModifiers, LayoutStyle, Node,
    NodeId, Rect, Shortcut, Size, SizeMode, Window, WindowId,
};

use super::person;
use super::testing::{Harness, on_main};
use super::view::RnView;

type Log = Rc<RefCell<Vec<String>>>;

/// Two texts it draws itself, and a button.
struct Editor {
    log: Log,
    input: Option<InputRequests>,
}

impl Component for Editor {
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
        let size = LayoutStyle::new().width(SizeMode::Fixed(160)).height(SizeMode::Fixed(32));
        let text = |key: &str| {
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput);
            Node::column_with_layout(key, [], size, rustnative_core::ColumnStyle::new())
                .with_accessibility(info.name(key).focusable(true))
        };
        Node::column("root", [text("first"), text("second"), Node::button("go", "Go")])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        let shortcut = Shortcut::new(KeyCode::Character('j'), KeyModifiers::default());
        context.command(Command::new(CommandId::new("jump"), "Jump").shortcut(shortcut));
        self.view()
    }
    fn update(&mut self, event: Event) {
        let key = |id: Option<NodeId>| id.and_then(NodeId::local_key).unwrap_or_default();
        let said = match event {
            Event::KeyDown { target, key: pressed, .. } => format!("{}:{pressed:?}", key(target)),
            Event::TextInput { target, text } => {
                if let Some(input) = &self.input {
                    input.set_caret_area("first", Rect::new(30, 4, 1, 20));
                }
                format!("{}<{text}>", key(target))
            }
            Event::Composition { composition, .. } => match composition {
                Composition::Started => "started".to_owned(),
                Composition::Updated { text, cursor } => format!("[{text}|{cursor}]"),
                Composition::Committed { .. } => "committed".to_owned(),
                Composition::Cancelled => "cancelled".to_owned(),
            },
            Event::Command { id } => id.name().to_owned(),
            _ => return,
        };
        self.log.borrow_mut().push(said);
    }
}

struct Typist<'a> {
    harness: &'a Harness,
    log: Log,
}

impl Typist<'_> {
    fn view(&self, key: &str) -> objc2::rc::Retained<RnView> {
        self.harness.outer(key).downcast().expect("the framework's own view")
    }

    fn focus(&self, key: &str) -> objc2::rc::Retained<RnView> {
        let view = self.view(key);
        assert!(view.window().expect("a window").makeFirstResponder(Some(&view)));
        self.harness.pump();
        view
    }

    fn press(&self, key: KeyCode, modifiers: KeyModifiers) {
        let window = self.harness.window(WindowId::PRIMARY).expect("a window");
        assert!(person::press(&window, key, modifiers, 0), "{key:?}");
        self.harness.pump();
    }

    fn heard(&self) -> Vec<String> {
        self.log.take()
    }

    /// What an input method does apart from any key.
    fn mark(&self, view: &RnView, text: &str, selected: NSRange, over: NSRange) {
        // SAFETY: a string, as the protocol asks.
        unsafe {
            view.setMarkedText_selectedRange_replacementRange(
                &NSString::from_str(text),
                selected,
                over,
            );
        }
        self.harness.pump();
    }

    fn insert(&self, view: &RnView, text: &str, over: NSRange) {
        // SAFETY: a string, as the protocol asks.
        unsafe { view.insertText_replacementRange(&NSString::from_str(text), over) };
        self.harness.pump();
    }
}

const NOWHERE: NSRange = NSRange { location: NSNotFound.cast_unsigned(), length: 0 };

fn typing(test: impl FnOnce(&Typist<'_>) + Send + 'static) {
    on_main(move |main| {
        let log = Log::default();
        let window = Window::new("Editor", Size::new(320, 200));
        let mut application = Application::new(Editor::new(Rc::clone(&log)), window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        test(&Typist { harness: &harness, log });
    });
}

#[test]
fn a_key_is_pressed_and_then_types_into_a_drawn_text() {
    typing(|typist| {
        typist.focus("first");
        let plain = KeyModifiers::default();
        typist.press(KeyCode::Character('a'), plain);
        typist.press(KeyCode::Space, plain);
        assert_eq!(typist.heard(), ["first:Character('a')", "first<a>", "first:Space", "first< >"]);
        for key in [KeyCode::Backspace, KeyCode::ArrowLeft, KeyCode::Enter, KeyCode::Escape] {
            typist.press(key, plain);
            assert_eq!(typist.heard(), [format!("first:{key:?}")]);
        }
        // Once, though the system offers it twice: as a shortcut, and then as
        // a key.
        typist.press(KeyCode::Character('k'), KeyModifiers { meta: true, ..plain });
        assert_eq!(typist.heard(), ["first:Character('k')"]);
        typist.press(KeyCode::Tab, plain);
        typist.press(KeyCode::Character('b'), plain);
        assert_eq!(typist.heard(), ["second:Character('b')", "second<b>"]);
    });
}

#[test]
fn marked_text_arrives_as_composition() {
    typing(|typist| {
        let view = typist.focus("first");
        typist.mark(&view, "にほ", NSRange::new(2, 0), NOWHERE);
        assert!(view.hasMarkedText());
        assert_eq!(view.markedRange(), NSRange::new(0, 2));
        typist.mark(&view, "日本", NSRange::new(1, 1), NOWHERE);
        typist.insert(&view, "日本", NOWHERE);
        assert!(!view.hasMarkedText());
        let wanted = ["started", "[にほ|2]", "[日本|2]", "committed", "first<日本>"];
        assert_eq!(typist.heard(), wanted);
        // It is asked for what it wrote, and converts it again.
        assert_eq!(view.selectedRange(), NSRange::new(2, 0));
        typist.mark(&view, "にほん", NSRange::new(3, 0), NSRange::new(0, 2));
        typist.mark(&view, "", NSRange::new(0, 0), NOWHERE);
        let wanted = ["first:Backspace", "first:Backspace", "started", "[にほん|3]", "cancelled"];
        assert_eq!(typist.heard(), wanted);
    });
}

#[test]
fn the_accent_chosen_for_a_held_letter_replaces_it() {
    typing(|typist| {
        let view = typist.focus("first");
        typist.press(KeyCode::Character('e'), KeyModifiers::default());
        assert_eq!(view.selectedRange(), NSRange::new(1, 0));
        typist.log.take();
        typist.insert(&view, "é", NSRange::new(0, 1));
        assert_eq!(typist.heard(), ["first:Backspace", "first<é>"]);
        // After an arrow nobody knows what is before the caret.
        typist.press(KeyCode::ArrowLeft, KeyModifiers::default());
        assert_eq!(view.selectedRange(), NSRange::new(0, 0));
    });
}

// The method was told that it is before the caret, and had it replaced.
#[test]
fn a_letter_that_is_a_shortcut_is_not_typed() {
    typing(|typist| {
        let view = typist.focus("first");
        typist.press(KeyCode::Character('a'), KeyModifiers::default());
        typist.log.take();
        typist.press(KeyCode::Character('j'), KeyModifiers::default());
        assert_eq!(typist.heard(), ["jump"]);
        assert_eq!(view.selectedRange(), NSRange::new(1, 0), "only the first letter is there");
    });
}

#[test]
fn a_composition_ends_when_the_keyboard_goes_elsewhere() {
    typing(|typist| {
        let view = typist.focus("first");
        typist.mark(&view, "ni", NSRange::new(2, 0), NOWHERE);
        typist.focus("second");
        assert!(!view.hasMarkedText());
        assert_eq!(typist.heard(), ["started", "[ni|2]", "committed", "first<ni>"]);
        let button = typist.harness.outer("go");
        assert!(button.window().expect("a window").makeFirstResponder(Some(&button)));
        assert!(typist.view("second").inputContext().is_some());
        assert!(typist.view("root").inputContext().is_none(), "no method where nothing is typed");
    });
}

#[test]
fn the_input_methods_window_is_at_the_caret() {
    typing(|typist| {
        let view = typist.focus("first");
        typist.insert(&view, "a", NOWHERE);
        // SAFETY: nowhere to write the range to.
        let seen = unsafe {
            view.firstRectForCharacterRange_actualRange(NSRange::new(0, 1), std::ptr::null_mut())
        };
        let caret = NSRect::new(NSPoint::new(30.0, 4.0), NSSize::new(1.0, 20.0));
        let window = view.window().expect("a window");
        assert_eq!(seen, window.convertRectToScreen(view.convertRect_toView(caret, None)));
    });
}
