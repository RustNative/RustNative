//! Whose a key is while something of a control's is open over a dialog: its
//! list, its calendar, a field's menu. It is theirs alone, and the dialog's once
//! they closed. With real keys, on a private X server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_core::{
    Application, CalendarDate, Command, CommandId, Component, ComponentContext, Control, Event,
    KeyCode, KeyModifiers, Node, Shortcut, Size, Window, WindowId,
};

use super::guarantees::{LinuxDriver, xdotool};
use super::testing::{Harness, on_gtk, pump_for, pump_until};

const SOON: Duration = Duration::from_secs(5);

type Heard = Rc<RefCell<Vec<String>>>;

/// What a dialog asks, with a field, a drop-down and a date: Enter confirms it,
/// and Escape cancels it.
struct Asks {
    heard: Heard,
    chosen: usize,
    date: CalendarDate,
}

impl Component for Asks {
    type Props = Heard;
    type Message = ();
    fn new(heard: Heard) -> Self {
        Self { heard, chosen: 0, date: CalendarDate::new(2026, 5, 15).expect("a day") }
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
                Node::text_input("name", "typed"),
                Node::select("fruit", ["Apple", "Pear", "Zucchini"], Some(self.chosen)),
                Node::control("day", Control::DatePicker { date: self.date }),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let heard = match event {
            Event::Command { id } => id.name().to_owned(),
            Event::KeyDown { key, .. } => format!("{key:?} pressed"),
            Event::KeyUp { key, .. } => format!("{key:?} let go"),
            Event::TextInput { text, .. } => format!("{text:?} typed"),
            Event::Composition { composition, .. } => format!("{composition:?}"),
            Event::SelectionChanged { index: Some(index), .. } => {
                self.chosen = index;
                format!("chose {index}")
            }
            Event::DateChanged { date, .. } => {
                self.date = date;
                format!("chose day {}", date.day())
            }
            _ => return,
        };
        self.heard.borrow_mut().push(heard);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let plain = |key| Shortcut::new(key, KeyModifiers::default());
        for (name, key) in [("cancel", KeyCode::Escape), ("confirm", KeyCode::Enter)] {
            context.command(Command::new(CommandId::new(name), name).shortcut(plain(key)));
        }
        self.view()
    }
}

/// Runs `test` with the keyboard in the control `key`, on a display of its own.
fn asks(key: &'static str, test: impl FnOnce(&LinuxDriver<'_>, &Heard) + Send + 'static) {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("the keys are sent through XTest, on a private X server");
        return;
    }
    on_gtk(move || {
        let heard = Heard::default();
        let window = Window::new("asks", Size::new(320, 320));
        let mut application = Application::new(Asks::new(Rc::clone(&heard)), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let driver = LinuxDriver { harness: &harness, logind: None };
        driver.caret_in(key);
        test(&driver, &heard);
    });
}

/// Presses `key` and lets it go, after so long that the server has repeated it
/// where `held`.
fn press(driver: &LinuxDriver<'_>, key: &str, held: bool) {
    xdotool(&["keydown", key]);
    if held {
        pump_for(Duration::from_secs(1));
    }
    xdotool(&["keyup", key]);
    driver.settle();
}

/// What has the keyboard, if that is in something open over the window.
fn open(driver: &LinuxDriver<'_>) -> Option<gtk::Widget> {
    let window = driver.harness.gtk_window(WindowId::PRIMARY).expect("the window");
    let focus = gtk::prelude::GtkWindowExt::focus(&window)?;
    let popover = focus.ancestor(gtk::Popover::static_type())?;
    popover.is_mapped().then_some(focus)
}

fn opens(driver: &LinuxDriver<'_>, key: &str, heard: &Heard) {
    xdotool(&["key", key]);
    pump_until("it opens", SOON, || open(driver).is_some());
    driver.settle();
    heard.take();
}

// The hosts, second pass, 1: Escape in an open list cancelled the dialog under
// it, and what was typed was lost.
#[test]
fn escape_closes_an_open_list_and_only_then_the_dialog() {
    asks("fruit", |driver, heard| {
        for held in [false, true] {
            opens(driver, "space", heard);
            press(driver, "Escape", held);
            pump_until("Escape closes it", SOON, || open(driver).is_none());
            assert_eq!(heard.take(), [""; 0], "held: {held}: the list's alone");
            press(driver, "Escape", false);
            assert_eq!(heard.take()[..1], ["cancel"], "the next one is the dialog's");
        }
    });
}

// The hosts, second pass, 2.
#[test]
fn enter_in_an_open_list_chooses_and_confirms_nothing() {
    asks("fruit", |driver, heard| {
        for held in [false, true] {
            opens(driver, "space", heard);
            press(driver, "Down", false);
            press(driver, "Return", held);
            pump_until("Enter closes it", SOON, || open(driver).is_none());
            let heard = heard.take();
            let chosen = matches!(&heard[..], [one] if one.starts_with("chose "));
            assert!(chosen, "held: {held}: all that the application hears: {heard:?}");
        }
        opens(driver, "space", heard);
        press(driver, "z", false);
        press(driver, "Up", false);
        assert_eq!(heard.take(), [""; 0], "a letter and an arrow in the list");
        press(driver, "Escape", false);
    });
}

// The hosts, second pass, 1.
#[test]
fn a_key_in_an_open_calendar_is_the_calendars() {
    asks("day", |driver, heard| {
        opens(driver, "space", heard);
        press(driver, "Escape", false);
        pump_until("Escape closes it", SOON, || open(driver).is_none());
        assert_eq!(heard.take(), [""; 0], "the calendar's alone");
        press(driver, "Escape", false);
        assert_eq!(heard.take()[..1], ["cancel"], "the next one is the dialog's");
    });
}

// Found in review: a key that opened a list was never told let go.
#[test]
fn a_key_that_opens_a_list_is_told_let_go() {
    for control in ["fruit", "day"] {
        asks(control, move |driver, heard| {
            for held in [false, true] {
                heard.take();
                press(driver, "space", held);
                let told = heard.take();
                let of = |what: &str| told.iter().filter(|told| told.ends_with(what)).count();
                let case = format!("{control}, held: {held}: {told:?}");
                assert!(of("pressed") >= 1 && of("let go") == 1, "{case}");
                if open(driver).is_some() {
                    press(driver, "Escape", false);
                }
            }
        });
    }
}

// The hosts, second pass, 2: Enter on an entry of a field's menu confirmed the
// dialog, and the entry was never chosen.
#[test]
fn enter_in_a_fields_menu_chooses_the_entry_and_confirms_nothing() {
    asks("name", |driver, heard| {
        let text = driver.caret_in("name").downcast::<gtk::Text>().expect("the field's text");
        assert!(text.selection_bounds().is_none(), "nothing is selected yet");
        opens(driver, "Menu", heard);
        // One that leaves the clipboard alone. The label is in the entry.
        let says = |entry: &gtk::Widget| {
            let mut inside = vec![entry.clone()];
            while let Some(widget) = inside.pop() {
                if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                    return label.text().to_string();
                }
                inside.extend(std::iter::successors(
                    widget.first_child(),
                    gtk::prelude::WidgetExt::next_sibling,
                ));
            }
            String::new()
        };
        let mut passed = Vec::new();
        while !passed.last().is_some_and(|entry: &String| entry.contains("Select")) {
            assert!(passed.len() < 12, "the entries: {passed:?}");
            press(driver, "Down", false);
            passed.push(open(driver).map(|entry| says(&entry)).unwrap_or_default());
        }
        assert_eq!(heard.take(), [""; 0], "the arrows are the menu's: {passed:?}");
        press(driver, "Return", false);
        pump_until("Enter closes it", SOON, || open(driver).is_none());
        assert_eq!(heard.take(), [""; 0], "Enter was the menu's");
        assert_eq!(text.selection_bounds(), Some((0, 5)), "the entry was chosen");
        opens(driver, "Menu", heard);
        press(driver, "Escape", false);
        pump_until("Escape closes it", SOON, || open(driver).is_none());
        assert_eq!(heard.take(), [""; 0], "Escape was the menu's");
        press(driver, "Return", false);
        assert_eq!(heard.take()[..1], ["confirm"], "the next one is the dialog's");
    });
}

// The hosts, second pass, 3: GTK keeps no more than 65,535 bytes in a field of
// one line; one of several has no limit.
#[test]
fn a_field_of_several_lines_takes_text_of_any_length() {
    on_gtk(|| {
        for (key, given, kept) in [("line", 70_000, 65_534), ("lines", 200_000, 200_000)] {
            let text = "a".repeat(given);
            let field: gtk::Widget = if key == "line" {
                let field = gtk::Entry::new();
                field.set_text(&text);
                field.upcast()
            } else {
                let field = gtk::TextView::new();
                field.buffer().set_text(&text);
                field.upcast()
            };
            let holds = field.downcast_ref::<gtk::Entry>().map_or_else(
                || {
                    let buffer = field.downcast_ref::<gtk::TextView>().expect("a text").buffer();
                    buffer.char_count()
                },
                |field| i32::from(field.text_length()),
            );
            assert_eq!(usize::try_from(holds), Ok(kept), "`{key}`");
        }
    });
}
