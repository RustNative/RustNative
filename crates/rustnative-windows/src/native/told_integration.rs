//! How often, and when at all, a component hears of what another program did
//! to a native control: a client's choice once (`uia::subclass`), and nothing
//! behind an open dialog (`message_loop::control_tells`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rustnative_core::{
    Application, CalendarDate, Command, CommandId, Component, ComponentContext, Control, Event,
    KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, PanicPolicy, Shortcut, Size, SizeMode,
    Window, WindowId, WindowRequests,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Controls::{EM_SETSEL, EM_UNDO, UDM_SETPOS32};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, VK_DOWN, VK_ESCAPE, VK_F2, VK_F3, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_ENABLEDPOPUP, GetWindow, LB_SETCURSEL, MB_OK, MessageBoxW, PostMessageW, SendMessageW,
    WM_CHAR, WM_CLEAR, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_SETTEXT,
};

use super::harness::NativeHarness;
use super::uia::subclass::list_of;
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

/// Catches: a client's choice taken for the second half of the one before,
/// though a person chose something else in between.
// U51k fifth review 4.
#[test]
fn native_a_choice_made_again_after_a_person_chose_another_is_told() {
    for key in ["list", "select"] {
        let told = Told::default();
        let mut application = Application::new(
            Choices::new(Props { told: told.clone(), keeps: false }),
            Window::new("choices", Size::new(320, 400)),
        );
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let hwnd = harness.expect_control(WindowId::PRIMARY, key);
        let list = if key == "select" { list_of(hwnd).expect("its list") } else { hwnd };
        super::util::focus_window(hwnd);
        let started = Instant::now();
        // As the older interface chooses, twice, and a person's Up between.
        harness.send(list, LB_SETCURSEL, 1, 0);
        harness.post(hwnd, WM_KEYDOWN, usize::from(VK_UP), 0);
        harness.send(list, LB_SETCURSEL, 1, 0);
        let took = started.elapsed();
        let target = NodeId::from_key(key);
        assert_eq!(*told.borrow(), [1, 0, 1].map(|item| (target, item)), "{key}, in {took:?}");
    }
}

/// Fields that show what is written in them, and a dialog that a key in them
/// opens, each in its own way ([`OPENS`]); so does Down, among the radio
/// buttons.
struct Writes {
    log: Rc<RefCell<Vec<Event>>>,
    windows: Option<WindowRequests>,
    text: String,
    /// How many tasks were asked for that open the dialog when they are done.
    tasks: u32,
    dialog: Dialog,
}

/// What [`Writes`] opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    /// A window of the application's own.
    Own,
    /// One whose component panics as it is first rendered.
    Panics,
    /// A message box, which runs a loop of its own inside the callback.
    Box,
    /// One of another thread, as the system's pickers are.
    Elsewhere,
    /// One that disables the window, and then cannot be shown.
    Fails,
}

/// Panics as it is rendered.
struct Broken;

impl Component for Broken {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        panic!("the dialog's own")
    }
    fn update(&mut self, _: Event) {}
}

/// Shows a message box over `owner` until it is closed.
fn message_box(owner: HWND) {
    let text = super::util::wide("Go on?");
    // SAFETY: a live window, and texts that outlive the call.
    unsafe { MessageBoxW(owner, text.as_ptr(), text.as_ptr(), MB_OK) };
}

/// The keys that open the dialog of [`Writes`]: Escape as the component hears
/// of it, F2 as a command's shortcut, and F3 by a task that ends later, which
/// is handled in this backend's loop or, where that is `true`, in a host's.
const OPENS: [(u16, bool); 4] = [(VK_ESCAPE, false), (VK_F2, false), (VK_F3, false), (VK_F3, true)];

const OPEN: CommandId = CommandId::new("told.open");

impl Writes {
    fn open(&self) {
        let window = Window::new("dialog", Size::new(320, 400));
        let windows = self.windows.as_ref().expect("it was rendered");
        let owner = super::window_handles::get(WindowId::PRIMARY).expect("it is open");
        match self.dialog {
            Dialog::Own => {
                let dialog = Choices::new(Props { told: Told::default(), keeps: true });
                windows.open(dialog, window, Some(WindowId::PRIMARY));
            }
            Dialog::Panics => {
                windows.open(Broken, window, Some(WindowId::PRIMARY));
            }
            Dialog::Box => message_box(owner as HWND),
            Dialog::Elsewhere => drop(std::thread::spawn(move || message_box(owner as HWND))),
            // SAFETY: a live window of this thread.
            Dialog::Fails => unsafe {
                EnableWindow(owner as HWND, 0);
                EnableWindow(owner as HWND, 1);
            },
        }
    }
}

impl Component for Writes {
    type Props = ();
    /// A task has ended.
    type Message = u32;

    fn new((): ()) -> Self {
        let text = "typed".to_owned();
        Self { log: Rc::default(), windows: None, text, tasks: 0, dialog: Dialog::Own }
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

    fn render(&mut self, context: &mut ComponentContext<'_, u32>) -> Node {
        self.windows = Some(context.windows());
        let key = Shortcut::new(KeyCode::Function(2), KeyModifiers::default());
        context.command(Command::new(OPEN, "Open").shortcut(key));
        let task = self.tasks;
        context.effect("task", task, move |effects| {
            if task > 0 {
                effects.spawn(async move { task });
            }
            Box::new(|| {})
        });
        self.view()
    }

    fn message(&mut self, _: u32) {
        self.open();
    }

    fn update(&mut self, event: Event) {
        match &event {
            Event::TextChanged { value, .. } => self.text.clone_from(value),
            Event::KeyDown { key: KeyCode::Escape | KeyCode::ArrowDown, .. } => self.open(),
            Event::Command { id } if *id == OPEN => self.open(),
            Event::KeyDown { key: KeyCode::Function(3), .. } => self.tasks += 1,
            _ => {}
        }
        self.log.borrow_mut().push(event);
    }
}

/// Runs `test` with a [`Writes`], and what it heard.
fn with_writes(test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Event>>)) {
    with_writes_and(Dialog::Own, test);
}

/// [`with_writes`], where what it opens is a `dialog`.
fn with_writes_and(dialog: Dialog, test: impl FnOnce(&mut NativeHarness, &RefCell<Vec<Event>>)) {
    let mut component = Writes::new(());
    component.dialog = dialog;
    let log = component.log.clone();
    let mut application = Application::new(component, Window::new("writes", Size::new(320, 320)));
    application.set_panic_policy(PanicPolicy::ReportAndContinue);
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

/// Has the component open its dialog, as `key` pressed in `hwnd` does, and
/// leaves the application as it is right after that.
fn just_open_dialog(harness: &mut NativeHarness, hwnd: HWND, (key, by_host): (u16, bool)) {
    // SAFETY: a live window of this thread, and plain values.
    let posted = unsafe { PostMessageW(hwnd, WM_KEYDOWN, usize::from(key), 0) };
    assert_ne!(posted, 0);
    let owner = harness.hwnd(WindowId::PRIMARY);
    NativeHarness::pump_until(by_host, || !super::uia::reachable(owner).enabled);
}

/// [`just_open_dialog`], and whatever comes of it.
fn open_dialog(harness: &mut NativeHarness, hwnd: HWND, how: (u16, bool)) {
    just_open_dialog(harness, hwnd, how);
    harness.post(hwnd, WM_KEYUP, usize::from(how.0), 0);
}

// U51k fifth review 1. (What another thread sends is handled as what this one
// does, and this one is sure to be in time.)
#[test]
fn native_what_is_written_as_a_dialog_opens_is_undone_and_untold() {
    for how in OPENS {
        with_writes(|harness, log| {
            let input = write(harness, "input", b'a');
            let shown = super::util::window_text(input);
            just_open_dialog(harness, input, how);
            log.borrow_mut().clear();
            let text: Vec<u16> = "by a client\0".encode_utf16().collect();
            harness.send(input, WM_SETTEXT, 0, text.as_ptr() as isize);
            let told = |event: &&Event| matches!(event, Event::TextChanged { .. });
            assert_eq!(log.borrow().iter().find(told), None, "{how:?}");
            assert_eq!(super::util::window_text(input), shown, "{how:?}");
        });
    }
}

/// On another thread, does `behind` once a dialog has disabled `owner`, and
/// closes the dialog; whether it came and went.
fn closes_dialog(
    owner: usize,
    behind: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        let owner = owner as HWND;
        let mut behind = Some(behind);
        while Instant::now() < until {
            if super::uia::reachable(owner).enabled {
                if behind.is_none() {
                    return true;
                }
            } else {
                if let Some(behind) = behind.take() {
                    behind();
                }
                // SAFETY: windows that are live, or refused.
                unsafe {
                    // Until it closes: at first it may not be there.
                    let over = GetWindow(owner, GW_ENABLEDPOPUP);
                    if !over.is_null() && over != owner {
                        PostMessageW(over, WM_CLOSE, 0, 0);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    })
}

/// Catches: a kind of dialog the window behind does not hear of. A client
/// writes there while it is open, and closes it.
// U51k fifth review 1.
#[test]
fn native_no_kind_of_dialog_opens_without_the_window_behind_it_hearing() {
    for dialog in [Dialog::Box, Dialog::Elsewhere] {
        for (key, by_host) in OPENS {
            let case = format!("{dialog:?}, by {key:#x}, in a host's loop: {by_host}");
            with_writes_and(dialog, |harness, log| {
                let owner = harness.hwnd(WindowId::PRIMARY) as usize;
                let input = write(harness, "input", b'a') as usize;
                let shown = super::util::window_text(input as HWND);
                log.borrow_mut().clear();
                let client = closes_dialog(owner, move || {
                    let text: Vec<u16> = "by a client\0".encode_utf16().collect();
                    // SAFETY: a live window, and a text that outlives the call.
                    unsafe {
                        SendMessageW(input as HWND, WM_SETTEXT, 0, text.as_ptr() as isize);
                    }
                });
                // SAFETY: a live window of this thread, and plain values.
                unsafe { PostMessageW(input as HWND, WM_KEYDOWN, usize::from(key), 0) };
                NativeHarness::pump_until(by_host, || client.is_finished());
                assert!(client.join().expect("the client"), "{case}: it opened and closed");
                harness.pump();
                let heard = log.borrow();
                let told = |event: &&Event| matches!(event, Event::TextChanged { .. });
                assert_eq!(heard.iter().find(told), None, "{case}");
                let left = Event::FocusLost { target: NodeId::from_key("input") };
                assert!(heard.contains(&left), "{case}: {heard:?}");
                assert_eq!(super::util::window_text(input as HWND), shown, "{case}");
            });
        }
    }
}

/// Catches: a window left without its keyboard, or taken to be without it, by
/// a dialog that did not come up.
// U51k fifth review 1.
#[test]
fn native_a_dialog_that_does_not_open_leaves_the_keyboard_where_it_was() {
    for dialog in [Dialog::Fails, Dialog::Panics] {
        for (key, by_host) in OPENS {
            let case = format!("{dialog:?}, by {key:#x}, in a host's loop: {by_host}");
            with_writes_and(dialog, |harness, log| {
                let input = write(harness, "input", b'a');
                // SAFETY: a live window of this thread, and plain values.
                unsafe { PostMessageW(input, WM_KEYDOWN, usize::from(key), 0) };
                let until = Instant::now() + Duration::from_millis(100);
                NativeHarness::pump_until(by_host, || Instant::now() > until);
                assert_eq!(super::util::focused_window(), input, "{case}");
                log.borrow_mut().clear();
                harness.post(input, WM_CHAR, usize::from(b'b'), 0);
                harness.pump();
                let told = |event: &Event| matches!(event, Event::TextChanged { .. });
                assert!(log.borrow().iter().any(told), "{case}: {:?}", log.borrow());
            });
        }
    }
}

/// Catches: a tree in a host's window left without the keyboard for good once
/// the host has disabled its window and enabled it again.
// U51k review 7.
#[test]
fn native_a_tree_its_host_disables_and_enables_keeps_the_keyboard() {
    let host = super::test_support::TestWindow::new_top_level();
    let component = Writes::new(());
    let log = component.log.clone();
    let mut application = Application::new(component, Window::new("tree", Size::new(320, 320)));
    let embedded = crate::WindowsPlatform::new().embed(host.hwnd, &mut application, |tree| {
        let input = super::context::with_runtime(tree.hwnd(), |runtime| {
            let object = runtime.renderer.registry.get(NodeId::from_key("input"));
            object.expect("a window").hwnd()
        });
        let input = input.expect("it is open");
        let pump = || {
            let until = Instant::now() + Duration::from_millis(50);
            NativeHarness::pump_until(false, || Instant::now() > until);
        };
        super::util::focus_window(input);
        pump();
        // SAFETY: a live window of this thread.
        unsafe { EnableWindow(tree.hwnd(), 0) };
        assert_ne!(super::util::focused_window(), input, "while it is disabled");
        // SAFETY: as above.
        unsafe { EnableWindow(tree.hwnd(), 1) };
        assert_eq!(super::util::focused_window(), input);
        pump();
        log.borrow_mut().clear();
        // SAFETY: a live window of this thread, and plain values.
        unsafe { PostMessageW(input, WM_CHAR, usize::from(b'b'), 0) };
        pump();
        let told = |event: &Event| matches!(event, Event::TextChanged { .. });
        assert!(log.borrow().iter().any(told), "{:?}", log.borrow());
    });
    embedded.expect("it runs");
}

// U51k fourth review 2: a posted message is handled as this thread's own, as
// what a person wrote is.
#[test]
fn native_what_is_posted_behind_a_dialog_is_undone_and_untold() {
    with_writes(|harness, log| {
        let input = write(harness, "input", b'a');
        assert!(log.borrow().iter().any(|event| matches!(event, Event::TextChanged { .. })));
        open_dialog(harness, input, OPENS[0]);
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
/// the control tells of it only as the dialog takes the keyboard. One of our
/// own takes it first and disables the window behind it then; the system's
/// disable that window first.
#[test]
fn native_a_date_being_typed_when_its_component_opens_a_dialog_is_told() {
    for dialog in [Dialog::Own, Dialog::Box, Dialog::Elsewhere] {
        for how in OPENS {
            with_writes_and(dialog, |harness, log| {
                // Half of a day or a month, whichever this person's dates begin with.
                let date = write(harness, "date", b'1');
                log.borrow_mut().clear();
                if matches!(dialog, Dialog::Own) {
                    open_dialog(harness, date, how);
                } else {
                    let owner = harness.hwnd(WindowId::PRIMARY) as usize;
                    let closes = closes_dialog(owner, || ());
                    // SAFETY: a live window of this thread, and plain values.
                    unsafe { PostMessageW(date, WM_KEYDOWN, usize::from(how.0), 0) };
                    NativeHarness::pump_until(how.1, || closes.is_finished());
                    assert!(closes.join().expect("the closer"), "{dialog:?}, {how:?}");
                    harness.pump();
                }
                let told = |event: &&Event| matches!(event, Event::DateChanged { .. });
                let log = log.borrow();
                assert_eq!(log.iter().filter(told).count(), 1, "{dialog:?}, {how:?}: {log:?}");
            });
        }
    }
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
        open_dialog(harness, one, (VK_DOWN, false));
        let chosen = |event: &&Event| matches!(event, Event::Toggled { .. });
        assert_eq!(log.borrow().iter().find(chosen), None);
        let owner = harness.hwnd(WindowId::PRIMARY);
        let at = super::context::root_window(super::util::focused_window());
        assert_ne!(at, owner, "the dialog keeps the keyboard");
    });
}
