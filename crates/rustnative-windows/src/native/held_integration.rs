//! A key that is held down acts once, at every control that a key acts on.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    Application, CalendarDate, Component, Control, Event, Node, Size, Window, WindowId,
};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};

use super::harness::NativeHarness;
use super::util::{focus_window, focused_window};

type Heard = Rc<RefCell<Vec<&'static str>>>;

/// One of each control that Enter or Space acts on.
struct Kinds {
    heard: Heard,
    on: bool,
    chosen: Option<usize>,
}

impl Component for Kinds {
    type Props = Heard;
    type Message = ();
    fn new(heard: Heard) -> Self {
        Self { heard, on: false, chosen: Some(0) }
    }
    fn props(&self) -> &Heard {
        &self.heard
    }
    fn set_props(&mut self, heard: Heard) {
        self.heard = heard;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::button("button", "Send"),
                Node::checkbox("checkbox", "All", self.on),
                Node::control("switch", Control::Toggle { label: "Loud".to_owned(), on: self.on }),
                Node::radio("radio", "One", false),
                Node::link("link", "More"),
                Node::select("select", ["Apple", "Pear", "Zucchini"], self.chosen),
                Node::date_picker("date", CalendarDate::default()),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let heard = match event {
            Event::Click { .. } => "clicked",
            Event::Toggled { on, .. } => {
                self.on = on;
                "toggled"
            }
            Event::SelectionChanged { index, .. } => {
                self.chosen = index;
                "chose"
            }
            Event::DateChanged { .. } => "dated",
            _ => return,
        };
        self.heard.borrow_mut().push(heard);
    }
}

/// What the control `control` does with `key`, held down for three more presses
/// or not, as Windows sends them to what has the keyboard.
fn does(control: &str, key: u16, held: bool) -> Vec<&'static str> {
    let heard = Heard::default();
    let window = Window::new("held", Size::new(320, 320));
    let mut application = Application::new(Kinds::new(Rc::clone(&heard)), window);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    focus_window(harness.expect_control(WindowId::PRIMARY, control));
    harness.pump();
    heard.take();
    let presses: &[isize] = if held { &[0, 1 << 30, 1 << 30, 1 << 30] } else { &[0] };
    for down in presses {
        harness.post(focused_window(), WM_KEYDOWN, usize::from(key), *down);
        harness.pump();
    }
    harness.post(focused_window(), WM_KEYUP, usize::from(key), 0xC000_0001);
    harness.pump();
    heard.take()
}

// Found by reading, in a second pass over the hosts.
#[test]
fn native_a_held_enter_or_space_does_what_a_short_one_does_at_every_control() {
    let mut wrong = Vec::new();
    for control in ["button", "checkbox", "switch", "radio", "link", "select", "date"] {
        for (name, key) in [("Enter", VK_RETURN), ("Space", VK_SPACE)] {
            let (short, held) = (does(control, key, false), does(control, key, true));
            println!("{name} at {control}: {short:?}, held {held:?}");
            if short != held {
                wrong.push(format!("{name} at {control}: {short:?}, held {held:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
