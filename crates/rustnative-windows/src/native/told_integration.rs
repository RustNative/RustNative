//! How often, and when at all, a component hears of what another program did
//! to a native control: a client's choice once (`uia::subclass`), and nothing
//! behind an open dialog (`message_loop::control_tells`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{
    Application, CalendarDate, Component, ComponentContext, Control, Event, KeyCode, LayoutStyle,
    Node, NodeId, Size, SizeMode, Window, WindowId, WindowRequests,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::{EM_SETSEL, EM_UNDO, UDM_SETPOS32};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_DOWN, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_CHAR, WM_CLEAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
};

use super::harness::NativeHarness;
use super::uia_integration::with_client;
use super::uia_kinds_integration::second_item;

/// What was chosen in each of [`KEYS`], as it was told.
type Told = Rc<RefCell<Vec<(NodeId, usize)>>>;

const KEYS: [&str; 3] = ["tabs", "list", "select"];

#[derive(Clone)]
struct Props {
    told: Told,
    /// Whether it goes on showing the first item, whatever is chosen.
    keeps: bool,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.told, &other.told) && self.keeps == other.keeps
    }
}

struct Choices {
    props: Props,
    chosen: [usize; 3],
}

impl Component for Choices {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props, chosen: [0; 3] }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let [tab, list, select] = self.chosen;
        let items = || vec!["one".to_owned(), "two".to_owned()];
        let style = LayoutStyle::new().width(SizeMode::Fixed(200)).height(SizeMode::Fixed(30));
        Node::column(
            "root",
            vec![
                Node::tab_bar("tabs", ["One", "Two"], tab, style),
                Node::control("list", Control::ListBox { items: items(), selected: Some(list) }),
                Node::control(
                    "select",
                    Control::Select { options: items(), selected: Some(select) },
                ),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        let (Event::TabSelected { target, index }
        | Event::SelectionChanged { target, index: Some(index) }) = event
        else {
            return;
        };
        self.props.told.borrow_mut().push((target, index));
        if !self.props.keeps {
            let at = KEYS.iter().position(|key| target == NodeId::from_key(key));
            self.chosen[at.expect("one of them")] = index;
        }
    }
}

/// How a client chooses, as often as `calls` says.
#[derive(Debug, Clone, Copy)]
enum By {
    /// `SelectionItem.Select`.
    Pattern { calls: usize },
    /// `LegacyIAccessible.Select`, on the one pattern it got, and not all at
    /// once: that is told as one call (`uia::subclass::once_a_call`).
    Older { calls: usize },
}

/// Has a client choose the second item of `key`; returns what was told.
fn choose(harness: &mut NativeHarness, told: &Told, key: &'static str, by: By) -> usize {
    told.borrow_mut().clear();
    let hwnd = harness.expect_control(WindowId::PRIMARY, key) as usize;
    let said = with_client(harness, move |automation| {
        let item = second_item(automation, key, hwnd)?;
        // SAFETY: (whole block) pattern calls on a live element.
        unsafe {
            match by {
                By::Pattern { calls } => {
                    let item = item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )?;
                    (0..calls).try_for_each(|_| item.Select())
                }
                By::Older { calls } => {
                    let item = item.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                        UIA_LegacyIAccessiblePatternId,
                    )?;
                    let take_selection = 2;
                    (0..calls).try_for_each(|call| {
                        std::thread::sleep(Duration::from_millis(400) * u32::from(call > 0));
                        item.Select(take_selection)
                    })
                }
            }
        }
    });
    said.expect("the client's choice");
    harness.pump();
    let target = NodeId::from_key(key);
    assert!(told.borrow().iter().all(|told| *told == (target, 1)), "{key}: {told:?}");
    told.borrow().len()
}

/// Catches: the system's proxy, which asks for one choice twice, told as two
/// where the component kept its old one; and a second call of the client's,
/// or a person's click, lost for being the same.
fn told_once(key: &'static str) {
    for (keeps, by, expected) in [
        (true, By::Pattern { calls: 2 }, 2),
        (true, By::Older { calls: 2 }, 2),
        (true, By::Pattern { calls: 1 }, 1),
        (true, By::Older { calls: 1 }, 1),
        (false, By::Pattern { calls: 2 }, 1),
        (false, By::Older { calls: 2 }, 1),
    ] {
        let told = Told::default();
        let mut application = Application::new(
            Choices::new(Props { told: told.clone(), keeps }),
            Window::new("choices", Size::new(320, 400)),
        );
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        assert_eq!(choose(&mut harness, &told, key, by), expected, "{key}, {keeps}, {by:?}");
        if key == "select" || !keeps {
            continue;
        }
        // Where the second item is: beside the first tab, below the first row.
        let at = if key == "tabs" { 0x0008_0040 } else { 0x0016_0008 };
        let hwnd = harness.expect_control(WindowId::PRIMARY, key);
        told.borrow_mut().clear();
        harness.post(hwnd, WM_LBUTTONDOWN, 1, at);
        harness.post(hwnd, WM_LBUTTONUP, 0, at);
        harness.pump();
        let clicked = (NodeId::from_key(key), 1);
        assert_eq!(*told.borrow(), [clicked], "a person's click after {by:?}");
    }
}

// U51k fourth review 1.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_a_choice_of_a_tab_is_told_once() {
    told_once("tabs");
}

// U51k fourth review 1.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_a_choice_in_a_list_box_is_told_once() {
    told_once("list");
}

// U51k fourth review 1.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_a_choice_in_a_combo_box_is_told_once() {
    told_once("select");
}

/// Fields that show what is written in them, and Escape opens a dialog; so
/// does Down, among the radio buttons.
struct Writes {
    log: Rc<RefCell<Vec<Event>>>,
    windows: Option<WindowRequests>,
    text: String,
}

impl Component for Writes {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { log: Rc::default(), windows: None, text: "typed".to_owned() }
    }

    fn props(&self) -> &() {
        &()
    }

    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        let date = CalendarDate::new(2026, 5, 7).expect("a date");
        Node::column(
            "root",
            [
                Node::text_input("input", &self.text),
                Node::control("spin", Control::Spinner { value: 2, min: 0, max: 9 }),
                Node::control("date", Control::DatePicker { date }),
                Node::radio("one", "One", true),
                Node::radio("two", "Two", false),
            ],
        )
    }

    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }

    fn update(&mut self, event: Event) {
        match &event {
            Event::TextChanged { value, .. } => self.text.clone_from(value),
            Event::KeyDown { key: KeyCode::Escape | KeyCode::ArrowDown, .. } => {
                let dialog = Choices::new(Props { told: Told::default(), keeps: true });
                let window = Window::new("dialog", Size::new(320, 400));
                let windows = self.windows.as_ref().expect("it was rendered");
                windows.open(dialog, window, Some(WindowId::PRIMARY));
            }
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

/// Runs `test` with a [`Writes`], and what it heard.
fn with_writes(test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Event>>)) {
    let component = Writes::new(());
    let log = component.log.clone();
    let mut application = Application::new(component, Window::new("writes", Size::new(320, 320)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    test(&mut harness, &log);
}

/// Puts the keyboard in `key`'s control, and types `text` there.
fn write(harness: &mut NativeHarness, key: &str, text: u8) -> HWND {
    let hwnd = harness.expect_control(WindowId::PRIMARY, key);
    super::util::focus_window(hwnd);
    harness.post(hwnd, WM_CHAR, usize::from(text), 0);
    harness.pump();
    hwnd
}

/// Has the component open its dialog, as `key` pressed in `hwnd` does.
fn open_dialog(harness: &mut NativeHarness, hwnd: HWND, key: u16) {
    for message in [WM_KEYDOWN, WM_KEYUP] {
        harness.post(hwnd, message, usize::from(key), 0);
    }
    harness.pump();
    let owner = harness.hwnd(WindowId::PRIMARY);
    assert!(!super::uia::reachable(owner).enabled, "the dialog is open");
}

// U51k fourth review 2: a posted message is handled as this thread's own, as
// what a person wrote is.
#[test]
fn native_what_is_posted_behind_a_dialog_is_undone_and_untold() {
    with_writes(|harness, log| {
        let input = write(harness, "input", b'a');
        assert!(log.borrow().iter().any(|event| matches!(event, Event::TextChanged { .. })));
        open_dialog(harness, input, VK_ESCAPE);
        let shown = super::util::window_text(input);
        let spin = harness.expect_control(WindowId::PRIMARY, "spin");
        let arrows = harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let object = runtime.renderer.registry.get(NodeId::from_key("spin"));
            object.expect("a window").told_hwnd()
        });
        for (what, hwnd, message, wparam, lparam) in [
            ("undo", input, EM_UNDO, 0, 0),
            ("select", input, EM_SETSEL, 0, -1),
            ("clear", input, WM_CLEAR, 0, 0),
            ("select", spin, EM_SETSEL, 0, -1),
            ("clear", spin, WM_CLEAR, 0, 0),
            ("arrows", arrows, UDM_SETPOS32, 0, 7),
        ] {
            log.borrow_mut().clear();
            let at = hwnd as usize;
            // SAFETY: a live window, and plain values.
            let post = move || unsafe { PostMessageW(at as HWND, message, wparam, lparam) };
            assert_ne!(std::thread::spawn(post).join().expect("the other thread"), 0);
            harness.pump();
            assert!(log.borrow().is_empty(), "{what}: {:?}", log.borrow());
            assert_eq!(super::util::window_text(input), shown, "{what}");
            assert_eq!(super::util::window_text(spin), "2", "{what}");
        }
    });
}

/// Catches: what a person wrote last refused with a client's writing, where
/// the control tells of it only as the dialog takes the keyboard.
#[test]
fn native_a_date_being_typed_when_its_component_opens_a_dialog_is_told() {
    with_writes(|harness, log| {
        // Half of a day or a month, whichever this person's dates begin with.
        let date = write(harness, "date", b'1');
        log.borrow_mut().clear();
        open_dialog(harness, date, VK_ESCAPE);
        let told = |event: &&Event| matches!(event, Event::DateChanged { .. });
        assert_eq!(log.borrow().iter().filter(told).count(), 1, "{:?}", log.borrow());
    });
}

/// Catches: what a person wrote refused because the keyboard had left by the
/// time the notification was handled, not when it came.
#[test]
fn native_what_was_written_is_told_though_the_keyboard_left_before_it_is_handled() {
    with_writes(|harness, log| {
        write(harness, "date", b'1');
        log.borrow_mut().clear();
        let owner = harness.hwnd(WindowId::PRIMARY);
        // As one callback does that opens a dialog and then looks where the
        // keyboard is: the control tells as it loses it, and is heard after.
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            // SAFETY: a live window of this thread.
            unsafe { EnableWindow(owner, 0) };
            super::util::focus_window(std::ptr::null_mut());
            super::input::sync_focus(runtime);
        });
        harness.pump();
        // SAFETY: as above.
        unsafe { EnableWindow(owner, 1) };
        let told = |event: &&Event| matches!(event, Event::DateChanged { .. });
        assert_eq!(log.borrow().iter().filter(told).count(), 1, "{:?}", log.borrow());
    });
}

/// Catches: an arrow key that has its component open a dialog, and then takes
/// the keyboard back to the radio buttons behind it and chooses one.
#[test]
fn native_an_arrow_key_that_opens_a_dialog_chooses_no_radio_button() {
    with_writes(|harness, log| {
        let one = harness.expect_control(WindowId::PRIMARY, "one");
        super::util::focus_window(one);
        harness.pump();
        log.borrow_mut().clear();
        open_dialog(harness, one, VK_DOWN);
        let chosen = |event: &&Event| matches!(event, Event::Toggled { .. });
        assert_eq!(log.borrow().iter().find(chosen), None);
        let owner = harness.hwnd(WindowId::PRIMARY);
        let at = super::context::root_window(super::util::focused_window());
        assert_ne!(at, owner, "the dialog keeps the keyboard");
    });
}
