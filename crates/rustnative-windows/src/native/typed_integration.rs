//! What a person types into a number field: told when it is a number the
//! field permits, and brought into its range when they are done.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    Application, Component, Control, Event, KeyCode, Node, NodeId, Size, Window, WindowId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::EM_SETSEL;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN};

use super::harness::NativeHarness;
use super::test_support::who_has_what;
use super::util::{focus_window, focused_window, window_text};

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
                Node::control("twice", Control::Spinner { value: value * 2, min: -100, max: 1000 }),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match &event {
            // It renders the number field too, whose number is still the same.
            Event::Click { .. } => {
                self.clicks += 1;
                self.range.1 += 1;
            }
            // The component comes to another number by itself.
            Event::KeyDown { key: KeyCode::Escape, .. } => self.number = self.range.1,
            Event::ValueChanged { value, .. } => self.number = (self.keeps)(*value),
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

fn with_form(form: Form, test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Event>>)) {
    let log = form.log.clone();
    let mut application = Application::new(form, Window::new("form", Size::new(320, 420)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    test(&mut harness, &log);
}

/// Types `text` over all the number field shows, with the keyboard there.
fn type_over(harness: &mut NativeHarness, text: &str) -> HWND {
    let hwnd = harness.expect_control(WindowId::PRIMARY, "number");
    focus_window(hwnd);
    harness.send(hwnd, EM_SETSEL, 0, -1);
    type_on(harness, hwnd, text);
    hwnd
}

fn type_on(harness: &mut NativeHarness, hwnd: HWND, text: &str) {
    for unit in text.encode_utf16() {
        harness.post(hwnd, WM_CHAR, usize::from(unit), 0);
    }
}

fn press(harness: &mut NativeHarness, hwnd: HWND, key: u16) {
    harness.post(hwnd, WM_KEYDOWN, usize::from(key), 0);
}

/// The numbers told, and forgets them.
fn numbers(log: &RefCell<Vec<Event>>) -> Vec<i64> {
    let number =
        |event| if let Event::ValueChanged { value, .. } = event { Some(value) } else { None };
    log.take().into_iter().filter_map(number).collect()
}

/// Catches: the 5 of a 50 told of a field from 10 on, or written over, by the
/// answer to it or by a render of something else.
#[test]
fn native_a_number_is_told_once_it_is_permitted_and_stays_as_typed() {
    with_form(Form::new(()), |harness, log| {
        let hwnd = type_over(harness, "5");
        harness.click(WindowId::PRIMARY, "go");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "5".to_owned()));
        type_on(harness, hwnd, "0");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![50], "50".to_owned()));
        type_on(harness, hwnd, "0");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "500".to_owned()));
        type_over(harness, "050");
        harness.click(WindowId::PRIMARY, "go");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "050".to_owned()), "50 it is");
    });
}

/// Catches: a number that is not permitted left standing in a field the person
/// is done with, or told only after what Enter or the Tab does.
#[test]
fn native_a_number_is_brought_into_the_range_when_typing_ends() {
    for (key, typed, told) in [
        (VK_TAB, "5", 10),
        (VK_RETURN, "5", 10),
        (VK_TAB, "500", 100),
        (VK_RETURN, "99999999999999999999", 100),
    ] {
        with_form(Form::new(()), |harness, log| {
            let hwnd = type_over(harness, typed);
            log.borrow_mut().clear();
            press(harness, hwnd, key);
            let first = log.borrow().first().cloned();
            let target = NodeId::from_key("number");
            assert_eq!(first, Some(Event::ValueChanged { target, value: told }), "{typed}");
            assert_eq!(numbers(log), [told], "{typed}: once");
            assert_eq!(window_text(hwnd), told.to_string(), "{typed}");
            press(harness, hwnd, VK_TAB);
            assert_eq!(numbers(log), Vec::<i64>::new(), "{typed}: and not again");
        });
    }
}

#[test]
fn native_a_field_without_a_number_shows_the_components_again_when_typing_ends() {
    with_form(Form::new(()), |harness, log| {
        let hwnd = type_over(harness, "");
        press(harness, hwnd, VK_DELETE);
        assert_eq!(window_text(hwnd), "");
        press(harness, hwnd, VK_TAB);
        assert_ne!(focused_window(), hwnd, "{}", who_has_what());
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "20".to_owned()));
    });
}

/// Catches: a component's own idea of a number written under the hands of the
/// person typing it, not shown when they are done, or the number told twice.
#[test]
fn native_a_component_that_rounds_does_so_when_typing_ends() {
    with_form(Form { keeps: |number| number / 10 * 10, ..Form::new(()) }, |harness, log| {
        let hwnd = type_over(harness, "15");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![15], "15".to_owned()));
        harness.click(WindowId::PRIMARY, "go");
        assert_eq!(window_text(hwnd), "15");
        press(harness, hwnd, VK_TAB);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "10".to_owned()));
    });
}

/// Catches: what the arrows or the component itself did hidden behind what
/// was typed before.
#[test]
fn native_the_arrows_and_the_component_write_over_what_was_typed() {
    with_form(Form { keeps: |number| number.min(40), ..Form::new(()) }, |harness, log| {
        let hwnd = type_over(harness, "39");
        press(harness, hwnd, VK_UP);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![39, 40], "40".to_owned()));
        press(harness, hwnd, VK_UP);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![41], "40".to_owned()), "refused");
        type_over(harness, "5");
        press(harness, hwnd, VK_ESCAPE);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![], "100".to_owned()));
        type_over(harness, "0100");
        press(harness, hwnd, VK_ESCAPE);
        let typed = (vec![10, 100], "0100".to_owned());
        assert_eq!((numbers(log), window_text(hwnd)), typed, "it is what the component came to");
    });
}

/// Catches: a step back to the number last typed taken for the end of that
/// typing, and not told.
#[test]
fn native_a_step_back_to_the_number_last_typed_is_told() {
    with_form(Form { range: (10, 40), ..Form::new(()) }, |harness, log| {
        let hwnd = type_over(harness, "39");
        press(harness, hwnd, VK_ESCAPE);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![39], "40".to_owned()));
        press(harness, hwnd, VK_DOWN);
        assert_eq!((numbers(log), window_text(hwnd)), (vec![39], "39".to_owned()));
    });
}

/// Catches: another number field that is kept from showing what the component
/// makes of the one a person types into.
#[test]
fn native_a_field_that_follows_the_typed_one_shows_its_number() {
    with_form(Form::new(()), |harness, log| {
        type_over(harness, "39");
        let twice = harness.expect_control(WindowId::PRIMARY, "twice");
        assert_eq!((numbers(log), window_text(twice)), (vec![39], "78".to_owned()));
    });
}

/// Catches: a field with numbers below zero that takes no sign.
#[test]
fn native_a_number_below_zero_can_be_typed_where_there_are_some() {
    with_form(Form { range: (-10, 30), ..Form::new(()) }, |harness, log| {
        let hwnd = type_over(harness, "-");
        let typed = (numbers(log), window_text(hwnd));
        assert_eq!(typed, (vec![], "-".to_owned()), "{}", who_has_what());
        type_on(harness, hwnd, "4");
        assert_eq!((numbers(log), window_text(hwnd)), (vec![-4], "-4".to_owned()));
    });
    with_form(Form::new(()), |harness, _| {
        let hwnd = type_over(harness, "-x");
        assert_eq!(window_text(hwnd), "20", "digits alone");
    });
}
