//! A key that is held down acts once, at every control that a key acts on.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{Application, CalendarDate, Component, Control, Event, Node, Size, Window};

use super::guarantees::{LinuxDriver, xdotool};
use super::testing::{Harness, on_gtk, pump_for};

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

/// What the control `control` does with `key`, held down for a second or not,
/// and whether its list or calendar is open then.
fn does(control: &str, key: &str, held: bool) -> (Vec<&'static str>, bool) {
    let heard = Heard::default();
    let window = Window::new("held", Size::new(320, 320));
    let mut application = Application::new(Kinds::new(Rc::clone(&heard)), window);
    // SAFETY: `application` outlives `harness`, declared after it.
    let harness = unsafe { Harness::attach(&mut application) };
    let driver = LinuxDriver { harness: &harness, logind: None };
    driver.caret_in(control);
    heard.take();
    xdotool(&["keydown", key]);
    if held {
        // The server repeats it after 660 ms, and a button of GTK's clicks
        // again 250 ms after that.
        pump_for(Duration::from_millis(1_300));
    }
    xdotool(&["keyup", key]);
    pump_for(Duration::from_millis(300));
    driver.settle();
    let open = ["select", "date"].contains(&control) && driver.shows_list(control);
    (heard.take(), open)
}

// Found by reading, in a second pass over the hosts: a button that is asked to
// send or to delete did it again every 250 ms.
#[test]
fn a_held_enter_or_space_does_what_a_short_one_does_at_every_control() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("the keys are sent through XTest, on a private X server");
        return;
    }
    on_gtk(|| {
        let mut wrong = Vec::new();
        for control in ["button", "checkbox", "switch", "radio", "link", "select", "date"] {
            for key in ["Return", "space"] {
                let (short, held) = (does(control, key, false), does(control, key, true));
                if short != held {
                    wrong.push(format!("{key} at {control}: {short:?}, held {held:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}
