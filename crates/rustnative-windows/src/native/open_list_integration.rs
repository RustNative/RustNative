//! Whose a key is while something of a control's is open over a dialog: its
//! list, its calendar. It is theirs alone, and the dialog's once they closed.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    Application, CalendarDate, Command, CommandId, Component, ComponentContext, Control, Event,
    KeyCode, KeyModifiers, Node, Shortcut, Size, Window, WindowId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_F4, VK_LEFT, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};

use super::harness::NativeHarness;
use super::input::read_only::is_open;
use super::rendering::native_controls::send;
use super::util::{focus_window, focused_window};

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

/// Runs `test` with the keyboard in the control `key`.
fn asks(key: &str, test: impl FnOnce(&mut NativeHarness, HWND, &Heard)) {
    let heard = Heard::default();
    let window = Window::new("asks", Size::new(320, 320));
    let mut application = Application::new(Asks::new(Rc::clone(&heard)), window);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let control = harness.expect_control(WindowId::PRIMARY, key);
    focus_window(control);
    harness.pump();
    test(&mut harness, control, &heard);
}

/// The key `key`, held down for as long as `repeats` more presses take, to what
/// has the keyboard as each of them comes, as Windows sends them.
fn hold(harness: &mut NativeHarness, key: u16, repeats: usize) {
    for at in 0..=repeats {
        let down = if at == 0 { 0 } else { 1 << 30 };
        harness.post(focused_window(), WM_KEYDOWN, usize::from(key), down);
    }
    harness.post(focused_window(), WM_KEYUP, usize::from(key), 0xC000_0001);
}

fn press(harness: &mut NativeHarness, key: u16) {
    hold(harness, key, 0);
}

// The hosts, second pass, 1: Escape in an open list cancelled the dialog under
// it, and what was typed was lost.
#[test]
fn native_escape_closes_an_open_list_and_only_then_the_dialog() {
    asks("fruit", |harness, fruit, heard| {
        for repeats in [0, 3] {
            press(harness, VK_F4);
            assert!(is_open(fruit), "F4 opens it");
            heard.take();
            hold(harness, VK_ESCAPE, repeats);
            assert_eq!(heard.take(), [""; 0], "held for {repeats} more: the list's alone");
            assert!(!is_open(fruit), "Escape closes it");
            press(harness, VK_ESCAPE);
            assert_eq!(heard.take()[..1], ["cancel"], "the next one is the dialog's");
        }
    });
}

// The hosts, second pass, 2.
#[test]
fn native_enter_in_an_open_list_chooses_and_confirms_nothing() {
    asks("fruit", |harness, fruit, heard| {
        press(harness, VK_F4);
        heard.take();
        press(harness, VK_DOWN);
        hold(harness, VK_RETURN, 2);
        assert_eq!(heard.take(), ["chose 1"], "all that the application hears");
        assert!(!is_open(fruit), "Enter closes it");
        press(harness, VK_RETURN);
        assert_eq!(heard.take()[..1], ["confirm"], "the next one is the dialog's");
        // A letter goes to the entry that begins with it.
        press(harness, VK_F4);
        heard.take();
        press(harness, u16::from(b'Z'));
        assert_eq!(heard.take(), ["chose 2"], "a letter typed in the list");
        assert!(is_open(fruit));
    });
}

// The hosts, second pass, 1.
#[test]
fn native_a_key_in_an_open_calendar_is_the_calendars() {
    use windows_sys::Win32::UI::Controls::DTM_GETMONTHCAL;

    asks("day", |harness, day, heard| {
        let calendar = || send(day, DTM_GETMONTHCAL, 0, 0) != 0;
        press(harness, VK_F4);
        assert!(calendar(), "F4 opens it");
        heard.take();
        press(harness, VK_LEFT);
        hold(harness, VK_ESCAPE, 2);
        let told = heard.take();
        assert!(told.iter().all(|told| told.starts_with("chose")), "{told:?}");
        assert!(!calendar(), "Escape closes it");
        press(harness, VK_ESCAPE);
        assert_eq!(heard.take()[..1], ["cancel"], "the next one is the dialog's");
        press(harness, VK_F4);
        heard.take();
        hold(harness, VK_RETURN, 2);
        let told = heard.take();
        assert!(told.iter().all(|told| told.starts_with("chose")), "{told:?}");
        assert!(!calendar(), "Enter closes it");
    });
}

// Found in review: the first repeat of the key that opened a list made it the
// list's, and the component never heard it let go.
#[test]
fn native_a_key_that_opens_a_list_and_is_held_on_is_told_let_go() {
    for control in ["fruit", "day"] {
        asks(control, |harness, _, heard| {
            for repeats in 0..4 {
                hold(harness, VK_F4, repeats);
                let told = heard.take();
                let of = |what: &str| told.iter().filter(|told| told.ends_with(what)).count();
                let ends = told.last().is_some_and(|last| last.ends_with("let go"));
                let case = format!("{control}, held for {repeats} more: {told:?}");
                assert!(of("pressed") >= 1 && of("let go") == 1 && ends, "{case}");
                // Closed again, whichever way that left it.
                press(harness, VK_ESCAPE);
                heard.take();
            }
        });
    }
}
