//! Text longer than the 32,767 characters that Windows lets a person enter
//! into a field nobody has set a limit for.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    Application, Component, Control, Event, Node, NodeId, Size, Window, WindowId,
};
use windows_sys::Win32::UI::Controls::{EM_REPLACESEL, EM_SETSEL};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR;

use super::harness::NativeHarness;
use super::util::{focus_window, wide};

const LONG: usize = 40_000;
const FIELDS: [&str; 3] = ["line", "lines", "secret"];

/// A field of each kind, which keep what is entered; how long that is.
struct Fields {
    texts: [String; 3],
    told: Rc<RefCell<Vec<usize>>>,
}

impl Component for Fields {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { texts: Default::default(), told: Rc::default() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let [line, lines, secret] = &self.texts;
        Node::column(
            "root",
            [
                Node::text_input("line", line),
                Node::control("lines", Control::MultilineText { value: lines.clone() }),
                Node::text_input("secret", secret).masked(true),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { target, value } = event {
            self.told.borrow_mut().push(value.chars().count());
            for (text, key) in self.texts.iter_mut().zip(FIELDS) {
                if NodeId::from_key(key) == target {
                    text.clone_from(&value);
                }
            }
        }
    }
}

// The hosts, second pass, 3: what was typed or pasted past them was dropped,
// and nobody was told.
#[test]
fn native_a_field_takes_what_is_entered_past_32767_characters() {
    for given in [0, LONG] {
        let mut fields = Fields::new(());
        fields.texts.fill("a".repeat(given));
        let told = Rc::clone(&fields.told);
        let window = Window::new("long", Size::new(320, 320));
        let mut application = Application::new(fields, window);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        for key in FIELDS {
            let field = harness.expect_control(WindowId::PRIMARY, key);
            focus_window(field);
            harness.pump();
            let end = usize::try_from(i32::MAX).expect("it fits");
            harness.send(field, EM_SETSEL, end, i32::MAX as isize);
            // At once, as a paste enters it.
            let long = wide("b".repeat(LONG));
            harness.send(field, EM_REPLACESEL, 1, long.as_ptr() as isize);
            harness.pump();
            assert_eq!(told.take(), [given + LONG], "`{key}`, with {given} from the application");
            harness.post(field, WM_CHAR, usize::from(b'c'), 0);
            assert_eq!(told.take(), [given + LONG + 1], "`{key}`: one more typed");
        }
    }
}
