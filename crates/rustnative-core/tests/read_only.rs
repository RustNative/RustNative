//! A node whose value is read only is told of no change to it, on any
//! backend; what else a person does there still arrives.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, Application, CalendarDate, Component,
    Control, Event, KeyCode, KeyModifiers, Node, NodeId, Size, Window,
};

/// One field, and what the component heard.
struct Field {
    read_only: bool,
    role: Option<AccessibilityRole>,
    log: Rc<RefCell<Vec<Event>>>,
}

impl Component for Field {
    type Props = bool;
    type Message = ();

    fn new(read_only: bool) -> Self {
        Self { read_only, role: None, log: Rc::default() }
    }

    fn props(&self) -> &bool {
        &self.read_only
    }

    fn set_props(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    fn view(&self) -> Node {
        let number = Control::Spinner { value: 1, min: 0, max: 9 };
        let info = self.role.map_or_else(|| number.accessibility(), AccessibilityInfo::new);
        let info = info.read_only(self.read_only);
        Node::column("root", [Node::control("field", number).with_accessibility(info)])
    }

    fn update(&mut self, event: Event) {
        self.log.borrow_mut().push(event);
    }
}

#[test]
fn a_read_only_node_hears_of_no_change_of_its_value() {
    let target = NodeId::from_key("field");
    let date = CalendarDate::new(2026, 5, 7).expect("a date");
    let asked = |action| Event::AccessibilityAction { target, element: None, action };
    let changes = [
        Event::TextChanged { target, value: "2".to_owned() },
        Event::ValueChanged { target, value: 2 },
        Event::Toggled { target, on: true },
        Event::SelectionChanged { target, index: Some(1) },
        Event::DateChanged { target, date },
        asked(AccessibleAction::SetValue("2".to_owned())),
        asked(AccessibleAction::Increment),
    ];
    let key = KeyCode::ArrowUp;
    let others = [
        Event::FocusGained { target },
        Event::KeyDown { target: Some(target), key, modifiers: KeyModifiers::default() },
        Event::Click { target },
        asked(AccessibleAction::Focus),
    ];
    for read_only in [true, false] {
        let field = Field::new(read_only);
        let log = field.log.clone();
        let mut application = Application::new(field, Window::new("field", Size::new(100, 100)));
        for event in changes.iter().chain(&others) {
            application.dispatch(event.clone());
        }
        let heard = log.take();
        for change in &changes {
            assert_eq!(heard.contains(change), !read_only, "{change:?}");
        }
        for other in &others {
            assert!(heard.contains(other), "{other:?}, read only: {read_only}");
        }
    }
}

/// Selecting is a change of a radio button's own value, and of no row's.
#[test]
fn a_read_only_radio_button_is_not_selected() {
    let target = NodeId::from_key("field");
    let select =
        Event::AccessibilityAction { target, element: None, action: AccessibleAction::Select };
    for (role, heard) in
        [(AccessibilityRole::RadioButton, false), (AccessibilityRole::ListItem, true)]
    {
        let mut field = Field::new(true);
        field.role = Some(role);
        let log = field.log.clone();
        let mut application = Application::new(field, Window::new("field", Size::new(100, 100)));
        application.dispatch(select.clone());
        assert_eq!(log.take().contains(&select), heard, "{role:?}");
    }
}
