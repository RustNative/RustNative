//! What a person types into a number field on real GTK: told when it is a
//! number the field permits, and brought into its range when they are done.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_core::{
    Application, Component, Control, Event, KeyCode, Node, NodeId, Size, Window, WindowId,
};

use super::testing::{Harness, on_gtk, pump_until};

struct Form {
    /// What the component makes of a number it is told.
    keeps: fn(i64) -> i64,
    range: (i64, i64),
    number: i64,
    clicks: u32,
    log: Rc<RefCell<Vec<Event>>>,
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let keeps = |number| number;
        Self { keeps, range: (10, 100), number: 20, clicks: 0, log: Rc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let (value, (min, max)) = (self.number, self.range);
        Node::column(
            "root",
            [
                Node::control("number", Control::Spinner { value, min, max }),
                Node::text_input("other", ""),
                Node::button("go", format!("{} clicks", self.clicks)),
                Node::button("most", "The most"),
                Node::control("twice", Control::Spinner { value: value * 2, min: -100, max: 1000 }),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match &event {
            // The component comes to another number by itself.
            Event::Click { target } if *target == NodeId::from_key("most") => {
                self.number = self.range.1;
            }
            Event::Click { .. } => self.clicks += 1,
            Event::ValueChanged { value, .. } => self.number = (self.keeps)(*value),
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

/// Runs `test` with the form and its number field, which has the keyboard.
fn with_form(form: Form, test: impl FnOnce(&Harness, &gtk::SpinButton, &RefCell<Vec<Event>>)) {
    let log = form.log.clone();
    let mut application = Application::new(form, Window::new("form", Size::new(320, 240)));
    // SAFETY: `application` outlives `harness`.
    let harness = unsafe { Harness::attach(&mut application) };
    harness.gtk_window(WindowId::PRIMARY).expect("a window").present();
    let spin = harness.expect_as::<gtk::SpinButton>("number");
    spin.grab_focus();
    harness.pump();
    log.borrow_mut().clear();
    test(&harness, &spin, &log);
}

/// Types `text` over all the field shows, as keystrokes arrive.
fn type_over(harness: &Harness, spin: &gtk::SpinButton, text: &str) {
    spin.select_region(0, -1);
    spin.delete_selection();
    type_on(harness, spin, text);
}

fn type_on(harness: &Harness, spin: &gtk::SpinButton, text: &str) {
    for character in text.chars() {
        let mut position = spin.position();
        spin.insert_text(&character.to_string(), &mut position);
        spin.set_position(position);
        harness.pump();
    }
}

fn leave(harness: &Harness) {
    harness.expect("other").grab_focus();
    harness.pump();
}

/// The numbers told, and forgets them.
fn numbers(log: &RefCell<Vec<Event>>) -> Vec<i64> {
    let number =
        |event| if let Event::ValueChanged { value, .. } = event { Some(value) } else { None };
    log.take().into_iter().filter_map(number).collect()
}

fn shown(spin: &gtk::SpinButton) -> String {
    spin.text().to_string()
}

/// Catches: a number told only once the person is done, the 5 of a 50 told of
/// a field from 10 on, or what is typed written over, by the answer to it or
/// by a render of something else.
#[test]
fn a_number_is_told_once_it_is_permitted_and_stays_as_typed() {
    on_gtk(|| {
        with_form(Form::new(()), |harness, spin, log| {
            type_over(harness, spin, "5");
            harness.click("go");
            assert_eq!((numbers(log), shown(spin)), (vec![], "5".to_owned()));
            type_on(harness, spin, "0");
            assert_eq!((numbers(log), shown(spin)), (vec![50], "50".to_owned()));
            type_on(harness, spin, "0");
            assert_eq!((numbers(log), shown(spin)), (vec![], "500".to_owned()));
            type_over(harness, spin, "060");
            harness.click("go");
            assert_eq!((numbers(log), shown(spin)), (vec![60], "060".to_owned()));
        });
    });
}

/// Catches: a number that is not permitted left standing in a field the person
/// left, told after the news that they left, or told twice.
#[test]
fn a_number_is_brought_into_the_range_when_the_field_is_left() {
    on_gtk(|| {
        for (typed, told, after) in [
            ("5", vec![10], "10"),
            ("500", vec![100], "100"),
            ("99999999999999999999", vec![100], "100"),
            ("60", vec![], "60"),
            // There is no number in them: the component's stays.
            ("", vec![], "20"),
            ("x", vec![], "20"),
        ] {
            with_form(Form::new(()), |harness, spin, log| {
                type_over(harness, spin, typed);
                log.borrow_mut().clear();
                leave(harness);
                let events = log.borrow().clone();
                assert_eq!(
                    (numbers(log), shown(spin)),
                    (told.clone(), after.to_owned()),
                    "{typed}"
                );
                let at = |wanted: fn(&Event) -> bool| events.iter().position(wanted);
                let changed = at(|event| matches!(event, Event::ValueChanged { .. }));
                let left = at(|event| matches!(event, Event::FocusLost { .. }));
                assert!(changed.is_none() || changed < left, "{typed}: {events:?}");
            });
        }
    });
}

/// Catches: Enter told before the number that was typed, or not ending it.
#[test]
fn enter_ends_the_typing_before_it_is_told() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("a real key, on a private X server (tools/linux-session.sh xvfb)");
        return;
    }
    on_gtk(|| {
        with_form(Form::new(()), |harness, spin, log| {
            let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
            let surface = window.surface().and_downcast::<gdk4_x11::X11Surface>();
            let xid = surface.expect("an X11 surface").xid().to_string();
            type_over(harness, spin, "5");
            log.borrow_mut().clear();
            // The keyboard follows the pointer, without a window manager.
            for args in [&["mousemove", "--window", &xid, "2", "2"][..], &["key", "Return"]] {
                let sent = std::process::Command::new("xdotool").args(args).status();
                assert!(sent.is_ok_and(|status| status.success()), "xdotool {args:?}");
                harness.pump();
            }
            let pressed =
                |event: &Event| matches!(event, Event::KeyDown { key: KeyCode::Enter, .. });
            pump_until("Enter", Duration::from_secs(3), || {
                harness.pump();
                log.borrow().iter().any(pressed)
            });
            let events = log.borrow().clone();
            let told = events.iter().position(|event| {
                *event == Event::ValueChanged { target: NodeId::from_key("number"), value: 10 }
            });
            assert!(told.is_some() && told < events.iter().position(pressed), "{events:?}");
            assert_eq!((numbers(log), shown(spin)), (vec![10], "10".to_owned()));
        });
    });
}

/// Catches: a component's own idea of a number written under the hands of the
/// person typing it, not shown when they are done, or the number told twice.
#[test]
fn a_component_that_rounds_does_so_when_typing_ends() {
    on_gtk(|| {
        let keeps = |number| number / 10 * 10;
        for (typed, told, after) in [("15", vec![15], "10"), ("35", vec![35], "30")] {
            with_form(Form { keeps, ..Form::new(()) }, |harness, spin, log| {
                type_over(harness, spin, typed);
                harness.click("go");
                assert_eq!((numbers(log), shown(spin)), (told.clone(), typed.to_owned()));
                leave(harness);
                assert_eq!((numbers(log), shown(spin)), (vec![], after.to_owned()));
            });
        }
    });
}

/// Catches: what the arrows or the component itself did hidden behind what
/// was typed before.
#[test]
fn the_arrows_and_the_component_write_over_what_was_typed() {
    on_gtk(|| {
        let keeps = |number: i64| number.min(40);
        with_form(Form { keeps, ..Form::new(()) }, |harness, spin, log| {
            let up = |spin: &gtk::SpinButton| {
                spin.spin(gtk::SpinType::StepForward, 1.0);
                harness.pump();
            };
            type_over(harness, spin, "39");
            up(spin);
            assert_eq!((numbers(log), shown(spin)), (vec![39, 40], "40".to_owned()));
            up(spin);
            assert_eq!((numbers(log), shown(spin)), (vec![41], "40".to_owned()), "refused");
            type_over(harness, spin, "5");
            harness.click("most");
            assert_eq!((numbers(log), shown(spin)), (vec![], "100".to_owned()));
        });
    });
}

/// Catches: a step back to the number last typed taken for the end of that
/// typing, and not told.
#[test]
fn a_step_back_to_the_number_last_typed_is_told() {
    on_gtk(|| {
        with_form(Form { range: (10, 40), ..Form::new(()) }, |harness, spin, log| {
            type_over(harness, spin, "39");
            harness.click("most");
            assert_eq!((numbers(log), shown(spin)), (vec![39], "40".to_owned()));
            spin.spin(gtk::SpinType::StepBackward, 1.0);
            harness.pump();
            assert_eq!((numbers(log), shown(spin)), (vec![39], "39".to_owned()));
        });
    });
}

/// Catches: another number field that is kept from showing what the component
/// makes of the one a person types into.
#[test]
fn a_field_that_follows_the_typed_one_shows_its_number() {
    on_gtk(|| {
        with_form(Form::new(()), |harness, spin, log| {
            type_over(harness, spin, "39");
            let twice = harness.expect_as::<gtk::SpinButton>("twice");
            assert_eq!((numbers(log), shown(&twice)), (vec![39], "78".to_owned()));
        });
    });
}

#[test]
fn a_number_below_zero_can_be_typed_where_there_are_some() {
    on_gtk(|| {
        with_form(Form { range: (-10, 30), ..Form::new(()) }, |harness, spin, log| {
            type_over(harness, spin, "-");
            assert_eq!((numbers(log), shown(spin)), (vec![], "-".to_owned()));
            type_on(harness, spin, "4");
            assert_eq!((numbers(log), shown(spin)), (vec![-4], "-4".to_owned()));
        });
    });
}
