//! Controls that are read only on real GTK: the keyboard gets to them and
//! their text can be selected, and nothing changes them but the application.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use rustnative_core::{
    Application, CalendarDate, Component, Control, Event, Node, NodeId, Size, Window, WindowId,
};

use super::rendering::secret;
use super::testing::{Harness, on_gtk};

/// Every kind of field a person types into.
const FIELDS: [&str; 4] = ["line", "secret", "lines", "number"];
/// Every other control with a value.
const OTHERS: [&str; 7] = ["check", "one", "toggle", "slider", "select", "list", "date"];

struct Form {
    read_only: Rc<Cell<bool>>,
    texts: [String; 3],
    number: i64,
    clicks: u32,
    log: Rc<RefCell<Vec<Event>>>,
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let texts = [(); 3].map(|()| "text".to_owned());
        Self { read_only: Rc::default(), texts, number: 10, clicks: 0, log: Rc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let [line, secret, lines] = &self.texts;
        let options = || ["a", "b"].map(str::to_owned).to_vec();
        let date = CalendarDate::new(2026, 5, 7).expect("a date");
        let nodes = [
            Node::text_input("line", line),
            Node::text_input("secret", secret).masked(true),
            Node::control("lines", Control::MultilineText { value: lines.clone() }),
            Node::control("number", Control::Spinner { value: self.number, min: 10, max: 100 }),
            Node::checkbox("check", "Check", false),
            Node::radio("one", "One", false),
            Node::radio("two", "Two", true),
            Node::toggle("toggle", "Toggle", false),
            Node::slider("slider", 5, 0, 10),
            Node::control("select", Control::Select { options: options(), selected: Some(0) }),
            Node::control("list", Control::ListBox { items: options(), selected: Some(0) }),
            Node::date_picker("date", date),
        ];
        let mut nodes = nodes
            .map(|node| {
                let info = node.accessibility().clone().read_only(self.read_only.get());
                node.with_accessibility(info)
            })
            .to_vec();
        nodes.push(Node::button("go", format!("{} clicks", self.clicks)));
        Node::column("root", nodes)
    }
    fn update(&mut self, event: Event) {
        match &event {
            Event::Click { .. } => self.clicks += 1,
            Event::ValueChanged { target, value } if *target == NodeId::from_key("number") => {
                self.number = *value;
            }
            Event::TextChanged { target, value } => {
                let at = FIELDS.iter().position(|key| *target == NodeId::from_key(key));
                self.texts[at.expect("a field of text")].clone_from(value);
            }
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

fn with_form(test: impl FnOnce(&Harness, &RefCell<Vec<Event>>, &Cell<bool>)) {
    let form = Form::new(());
    let (log, read_only) = (form.log.clone(), form.read_only.clone());
    let mut application = Application::new(form, Window::new("form", Size::new(320, 600)));
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { Harness::attach(&mut application) };
    harness.gtk_window(WindowId::PRIMARY).expect("a window").present();
    harness.pump();
    test(&harness, &log, &read_only);
}

/// What a person types into for `key`: GTK's own text, and what it is in.
fn typed_into(harness: &Harness, key: &str) -> gtk::Widget {
    let widget = harness.expect(key);
    if let Some(field) = widget.dynamic_cast_ref::<gtk::Editable>() {
        return secret::text_of(field).expect("a text inside").upcast();
    }
    let scrolled = widget.downcast::<gtk::ScrolledWindow>().expect("a field of several lines");
    scrolled.child().expect("its text")
}

/// The text `key` shows; a masked one what it keeps.
fn text(harness: &Harness, key: &str) -> String {
    let widget = harness.expect(key);
    if let Some(entry) = widget.downcast_ref::<gtk::PasswordEntry>() {
        return secret::value(entry);
    }
    if let Some(field) = widget.dynamic_cast_ref::<gtk::Editable>() {
        return field.text().to_string();
    }
    let buffer = view(harness, key).buffer();
    buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
}

fn view(harness: &Harness, key: &str) -> gtk::TextView {
    typed_into(harness, key).downcast().expect("a text view")
}

/// Selects all of `key`, and says how much that is.
fn select_all(harness: &Harness, key: &str) -> i32 {
    let widget = typed_into(harness, key);
    if let Some(text) = widget.downcast_ref::<gtk::Text>() {
        text.select_region(0, -1);
        return text.selection_bounds().map_or(0, |(start, end)| end - start);
    }
    let buffer = view(harness, key).buffer();
    buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
    buffer.selection_bounds().map_or(0, |(start, end)| end.offset() - start.offset())
}

/// Types `what` where the keyboard is in `key`, as GTK does for a key or an
/// input method.
fn type_in(harness: &Harness, key: &str, what: &str) {
    typed_into(harness, key).emit_by_name::<()>("insert-at-cursor", &[&what]);
    harness.pump();
}

/// The changes told, and forgets everything.
fn changes(log: &RefCell<Vec<Event>>) -> Vec<Event> {
    let changed = |event: &Event| {
        matches!(
            event,
            Event::TextChanged { .. }
                | Event::ValueChanged { .. }
                | Event::Toggled { .. }
                | Event::SelectionChanged { .. }
                | Event::DateChanged { .. }
        )
    };
    log.take().into_iter().filter(changed).collect()
}

fn render(harness: &Harness, read_only: &Cell<bool>, now: bool) {
    read_only.set(now);
    harness.click("go");
}

/// Catches: a field that says it is read only and is not, for a person or for
/// an accessibility client; one no keyboard gets to, or in which nothing can
/// be selected; and one that stays so when it no longer is.
#[test]
fn nothing_changes_a_field_that_is_read_only() {
    on_gtk(|| {
        with_form(|harness, log, read_only| {
            for key in FIELDS {
                // For undo to have something to undo.
                typed_into(harness, key).grab_focus();
                select_all(harness, key);
                typed_into(harness, key).emit_by_name::<()>("backspace", &[]);
                type_in(harness, key, "42");
                assert_eq!(text(harness, key), "42");
                assert!(!changes(log).is_empty(), "{key} can be written");
            }
            render(harness, read_only, true);
            changes(log);
            for key in FIELDS {
                let inside = typed_into(harness, key);
                assert!(inside.grab_focus(), "{key} takes the keyboard");
                harness.pump();
                assert!(inside.is_focus(), "{key} has the keyboard");
                assert_eq!(select_all(harness, key), 2, "{key}: all of it can be selected");
                type_in(harness, key, "7");
                inside.emit_by_name::<()>("backspace", &[]);
                // Refused where there is nothing to undo.
                drop(inside.activate_action("text.undo", None));
                if key == "number" {
                    let step = gtk::ScrollType::StepUp;
                    harness.expect(key).emit_by_name::<()>("change-value", &[&step]);
                }
                harness.pump();
                let untouched = || (vec![], "42".to_owned());
                assert_eq!((changes(log), text(harness, key)), untouched(), "{key}: a person");
                // What GTK lets in, by whichever way it comes.
                for written in ["9", "50", "x"] {
                    if let Some(text) = inside.downcast_ref::<gtk::Text>() {
                        text.set_text(written);
                    } else {
                        view(harness, key).buffer().set_text(written);
                    }
                    harness.pump();
                    let told = (changes(log), text(harness, key));
                    assert_eq!(told, untouched(), "{key}: {written:?} written");
                }
            }
            harness.expect_as::<gtk::SpinButton>("number").set_value(60.0);
            harness.pump();
            assert_eq!((changes(log), text(harness, "number")), (vec![], "42".to_owned()));
            render(harness, read_only, false);
            for key in FIELDS {
                select_all(harness, key);
                typed_into(harness, key).emit_by_name::<()>("backspace", &[]);
                type_in(harness, key, "43");
                assert_eq!(text(harness, key), "43", "{key} can be written again");
                assert!(!changes(log).is_empty(), "{key} is told again");
            }
        });
    });
}

/// What a control that is no field shows.
fn state(harness: &Harness, key: &str) -> String {
    let widget = harness.expect(key);
    if key == "one" {
        let other = harness.expect_as::<gtk::CheckButton>("two").is_active();
        return format!("{} {other}", harness.expect_as::<gtk::CheckButton>("one").is_active());
    }
    match key {
        "check" => harness.expect_as::<gtk::CheckButton>(key).is_active().to_string(),
        "toggle" => switch(&widget).is_active().to_string(),
        "slider" => harness.expect_as::<gtk::Scale>(key).value().to_string(),
        "select" => harness.expect_as::<gtk::DropDown>(key).selected().to_string(),
        "list" => {
            let row = harness.expect_as::<gtk::ListBox>(key).selected_row();
            format!("{:?}", row.map(|row| row.index()))
        }
        _ => calendar(&widget).date().format("%F").expect("a date").to_string(),
    }
}

fn switch(row: &gtk::Widget) -> gtk::Switch {
    row.first_child().and_downcast().expect("a switch")
}

fn calendar(button: &gtk::Widget) -> gtk::Calendar {
    let popover = button.downcast_ref::<gtk::MenuButton>().and_then(gtk::MenuButton::popover);
    popover.and_then(|popover| popover.child()).and_downcast().expect("a calendar")
}

/// Changes the control `key` as GTK does for a person: its own signal follows.
fn change(harness: &Harness, key: &str) {
    let widget = harness.expect(key);
    match key {
        "check" | "one" => harness.expect_as::<gtk::CheckButton>(key).set_active(true),
        "toggle" => switch(&widget).set_active(true),
        "slider" => harness.expect_as::<gtk::Scale>(key).set_value(8.0),
        "select" => harness.expect_as::<gtk::DropDown>(key).set_selected(1),
        "list" => {
            let list = harness.expect_as::<gtk::ListBox>(key);
            list.select_row(list.row_at_index(1).as_ref());
        }
        _ => {
            let day = gtk::glib::DateTime::from_local(2026, 5, 20, 0, 0, 0.0);
            calendar(&widget).select_day(&day.expect("a day"));
        }
    }
    harness.pump();
}

/// Catches: a control that is read only left showing what a person made of it,
/// or a radio button's choice taken from the one that has it.
#[test]
fn a_control_that_is_read_only_shows_what_it_did() {
    on_gtk(|| {
        with_form(|harness, log, read_only| {
            render(harness, read_only, true);
            for key in OTHERS {
                let before = state(harness, key);
                changes(log);
                change(harness, key);
                assert_eq!((changes(log), state(harness, key)), (vec![], before), "{key}");
            }
            // A key, the pointer or the wheel is refused before it moves it.
            let slider = harness.expect_as::<gtk::Scale>("slider");
            let moves = [&gtk::ScrollType::Jump as &dyn ToValue, &8.0_f64];
            assert!(slider.emit_by_name::<bool>("change-value", &moves), "refused");
            render(harness, read_only, false);
            assert!(!slider.emit_by_name::<bool>("change-value", &moves), "let through");
            harness.pump();
            slider.set_value(5.0);
            harness.pump();
            for key in OTHERS {
                changes(log);
                change(harness, key);
                assert_eq!(changes(log).len(), 1, "{key} is told of");
            }
        });
    });
}
