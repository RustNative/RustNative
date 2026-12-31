//! A click on a row that takes no focus yet, of a component that goes along
//! its rows itself. With a real pointer and real keys, on a private X server.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_conformance::host::Driver as _;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Component, ComponentContext, Event,
    InputRequests, KeyCode, KeyModifiers, Node, Size, Window,
};

use super::guarantees::LinuxDriver;
use super::testing::{Harness, on_gtk};

type Heard = Rc<RefCell<Vec<String>>>;

/// Three rows, of which only the current one takes the focus. A click makes a
/// row the current one and asks for the keyboard there, as a `ListView` does.
struct Rows {
    heard: Heard,
    current: String,
    input: Option<InputRequests>,
}

impl Component for Rows {
    type Props = Heard;
    type Message = ();
    fn new(heard: Heard) -> Self {
        Self { heard, current: "row-0".to_owned(), input: None }
    }
    fn props(&self) -> &Heard {
        &self.heard
    }
    fn set_props(&mut self, heard: Heard) {
        self.heard = heard;
    }
    fn view(&self) -> Node {
        Node::column("list", [])
    }
    fn update(&mut self, event: Event) {
        let (what, target) = match event {
            Event::Click { target } => ("click", target),
            Event::FocusGained { target } => ("to", target),
            _ => return,
        };
        let key = target.local_key().unwrap_or_default();
        self.heard.borrow_mut().push(format!("{what}:{key}"));
        if what == "click" {
            if let Some(input) = &self.input {
                input.focus(&key);
            }
            self.current = key;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.input = Some(context.input());
        let row = |at: usize| {
            let key = format!("row-{at}");
            let info = AccessibilityInfo::new(AccessibilityRole::ListItem).name(&key);
            Node::button(&key, &key).with_accessibility(info.focusable(self.current == key))
        };
        let list = AccessibilityInfo::new(AccessibilityRole::List).name("Rows");
        Node::column("list", (0..3).map(row)).with_accessibility(list)
    }
}

// Found by reading: GTK gives a click's focus to no row that takes none.
#[test]
fn a_click_on_a_row_that_takes_no_focus_yet_brings_the_keyboard_there() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("the clicks are sent through XTest, on a private X server");
        return;
    }
    on_gtk(|| {
        let heard = Heard::default();
        let window = Window::new("rows", Size::new(320, 240));
        let mut application = Application::new(Rows::new(Rc::clone(&heard)), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let mut driver = LinuxDriver { harness: &harness, logind: None };
        driver.settle();
        assert_eq!(driver.focused(), Ok(None), "nothing has the keyboard yet");
        heard.take();
        for row in ["row-1", "row-2"] {
            driver.click(row);
            driver.settle();
            let to = format!("to:{row}");
            assert_eq!(heard.take(), [format!("click:{row}"), to], "told once");
            assert_eq!(driver.focused(), Ok(Some(row.to_owned())), "where the keyboard is");
            assert_eq!(driver.press(KeyCode::Enter, KeyModifiers::default()), Ok(()));
            assert_eq!(heard.take(), [format!("click:{row}")], "Enter presses that row");
        }
    });
}
