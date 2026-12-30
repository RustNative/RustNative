//! The native controls of `rustnative_core::control` on Windows (`PLAN.md`
//! Milestone 48): each is the system's own control, raises its event when
//! the person changes it, and shows what the component decided afterwards.

use rustnative_core::{
    Application, CalendarDate, Component, Event, Node, NodeId, Size, Window, WindowId,
};
use windows_sys::Win32::Foundation::{HWND, SYSTEMTIME};
use windows_sys::Win32::UI::Controls::{
    DTM_SETSYSTEMTIME, DTN_DATETIMECHANGE, GDT_VALID, NMHDR, PBM_GETPOS, TB_THUMBPOSITION,
    TBM_SETPOS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F4;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, GetClassNameW, GetParent, SendMessageW,
    SetWindowTextW, WM_COMMAND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NOTIFY,
};

use super::WM_MOUSELEAVE;
use super::harness::NativeHarness;
use super::input::read_only::is_open;
use super::util::focus_window;

struct Settings {
    remember: bool,
    locked: bool,
    volume: i64,
    copies: i64,
    fruit: Option<usize>,
    due: CalendarDate,
    notes: String,
}

impl Component for Settings {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self {
            remember: false,
            locked: false,
            volume: 10,
            copies: 1,
            fruit: None,
            due: CalendarDate::new(2026, 9, 25).unwrap_or_default(),
            notes: String::new(),
        }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "settings",
            [
                Node::checkbox("remember", "Remember me", self.remember),
                Node::checkbox("locked", "Locked", self.locked),
                Node::slider("volume", self.volume, 0, 100),
                Node::spinner("copies", self.copies, 1, 9),
                Node::select("fruit", ["Apple", "Pear", "Plum"], self.fruit),
                Node::date_picker("due", self.due),
                Node::multiline_text("notes", self.notes.clone()),
                Node::progress("progress", Some(40)),
                Node::separator("rule"),
                Node::link("help", "Help"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let key = |target: NodeId, key: &str| target == NodeId::from_key(key);
        match event {
            Event::Toggled { target, on } if key(target, "remember") => self.remember = on,
            Event::ValueChanged { target, value } if key(target, "volume") => self.volume = value,
            Event::ValueChanged { target, value } if key(target, "copies") => self.copies = value,
            Event::SelectionChanged { index, .. } => self.fruit = index,
            Event::DateChanged { date, .. } => self.due = date,
            Event::TextChanged { value, .. } => self.notes = value,
            _ => {}
        }
    }
}

fn class(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 64];
    // SAFETY: a live window; the buffer's length is passed.
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: a live control of this thread; each message takes plain values
    // or a pointer valid for the call.
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

fn set_text(hwnd: HWND, text: &str) {
    let text = super::util::wide(text);
    // SAFETY: a live control; NUL-terminated text alive for the call.
    unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
}

#[test]
fn native_controls_are_the_systems_own_and_controlled() {
    let mut application =
        Application::new(Settings::new(()), Window::new("controls", Size::new(420, 720)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let control = |harness: &NativeHarness, key| harness.expect_control(WindowId::PRIMARY, key);

    for (key, expected) in [
        ("remember", "Button"),
        ("volume", "msctls_trackbar32"),
        ("copies", "Edit"),
        ("fruit", "ComboBox"),
        ("due", "SysDateTimePick32"),
        ("notes", "Edit"),
        ("progress", "msctls_progress32"),
        ("rule", "Static"),
    ] {
        assert_eq!(class(control(&harness, key)), expected, "{key}");
    }
    // `SysLink` needs Common Controls 6, which an application's manifest
    // brings, and so does this test binary's.
    assert_eq!(class(control(&harness, "help")), "SysLink", "help");
    assert_eq!(send(control(&harness, "progress"), PBM_GETPOS, 0, 0), 40);

    // A check box the component accepts, and one it refuses.
    harness.click(WindowId::PRIMARY, "remember");
    assert_eq!(send(control(&harness, "remember"), BM_GETCHECK, 0, 0), 1);
    harness.click(WindowId::PRIMARY, "locked");
    assert_eq!(send(control(&harness, "locked"), BM_GETCHECK, 0, 0), 0, "put back");

    // The trackbar, moved as a drag would (it notifies with `WM_HSCROLL`).
    let volume = control(&harness, "volume");
    send(volume, TBM_SETPOS, 1, 60);
    // SAFETY: a live control.
    let parent = unsafe { GetParent(volume) };
    send(
        parent,
        windows_sys::Win32::UI::WindowsAndMessaging::WM_HSCROLL,
        TB_THUMBPOSITION as usize,
        volume as isize,
    );
    harness.pump();
    let volume = &application_state(&harness).volume;
    assert_eq!(*volume, 60);

    // The spinner's field, typed into.
    set_text(control(&harness, "copies"), "4");
    harness.pump();
    assert_eq!(application_state(&harness).copies, 4);

    // The select, chosen from.
    let fruit = control(&harness, "fruit");
    send(fruit, CB_SETCURSEL, 2, 0);
    // SAFETY: a live control.
    let parent = unsafe { GetParent(fruit) };
    send(parent, WM_COMMAND, (CBN_SELCHANGE as usize) << 16, fruit as isize);
    harness.pump();
    assert_eq!(application_state(&harness).fruit, Some(2));
    assert_eq!(send(fruit, CB_GETCURSEL, 0, 0), 2);

    // The date picker, picked from.
    let due = control(&harness, "due");
    let time = SYSTEMTIME { wYear: 2027, wMonth: 1, wDay: 31, ..SYSTEMTIME::default() };
    send(due, DTM_SETSYSTEMTIME, GDT_VALID as usize, (&raw const time) as isize);
    let header = NMHDR { hwndFrom: due, idFrom: 0, code: DTN_DATETIMECHANGE };
    // SAFETY: a live control.
    let parent = unsafe { GetParent(due) };
    send(parent, WM_NOTIFY, 0, (&raw const header) as isize);
    harness.pump();
    assert_eq!(application_state(&harness).due, CalendarDate::new(2027, 1, 31).unwrap_or_default());

    // The multi-line field.
    // The multi-line field, typed into (a multi-line `EDIT` reports no
    // change for text set programmatically, only for typing).
    let notes = control(&harness, "notes");
    for character in "hi".encode_utf16() {
        send(
            notes,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR,
            usize::from(character),
            0,
        );
        harness.pump();
    }
    assert_eq!(application_state(&harness).notes, "hi");
}

/// Catches: text with `\n` between its lines, as every host gives it and as
/// it was saved on another, shown on one line; and `\r\n` told of what a
/// person types or pastes.
#[test]
fn the_lines_of_a_field_end_for_the_application_as_on_every_host() {
    use windows_sys::Win32::UI::Controls::{
        EM_CANUNDO, EM_GETLINECOUNT, EM_GETSEL, EM_REPLACESEL, EM_SETSEL,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR;

    let mut settings = Settings::new(());
    settings.notes = "a\nb".to_owned();
    let mut application = Application::new(settings, Window::new("controls", Size::new(420, 720)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let field = harness.expect_control(WindowId::PRIMARY, "notes");
    let shown = |lines, text: &str| {
        assert_eq!(super::util::window_text(field), text);
        assert_eq!(send(field, EM_GETLINECOUNT, 0, 0), lines, "{text:?}");
    };
    let selected = || {
        let (mut start, mut end) = (0_u32, 0_u32);
        send(field, EM_GETSEL, (&raw mut start) as usize, (&raw mut end) as isize);
        (start, end)
    };
    shown(2, "a\r\nb");

    // Typed at the end of the first line.
    send(field, EM_SETSEL, 1, 1);
    for character in "\rc".encode_utf16() {
        send(field, WM_CHAR, usize::from(character), 0);
        harness.pump();
    }
    assert_eq!(application_state(&harness).notes, "a\nc\nb");
    shown(3, "a\r\nc\r\nb");
    assert_eq!(selected(), (4, 4), "the caret stays after what was typed");
    assert_ne!(send(field, EM_CANUNDO, 0, 0), 0, "and it can be undone");
    harness.click(WindowId::PRIMARY, "remember");
    assert_eq!(selected(), (4, 4), "nothing is written again at another render");

    // Written in one piece, as pasting does, with any line break.
    let pasted = super::util::wide("x\ny\rz\r\n");
    send(field, EM_REPLACESEL, 1, pasted.as_ptr() as isize);
    harness.pump();
    assert_eq!(application_state(&harness).notes, "a\ncx\ny\nz\n\nb");
    shown(6, "a\r\ncx\r\ny\r\nz\r\n\r\nb");
    assert_eq!(selected(), (13, 13), "the caret is after it");
}

/// Catches: `\r\n` told of what a person has an accessibility client write.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn native_uia_lines_that_a_client_sets_end_for_the_application_as_on_every_host() {
    use windows::Win32::UI::Accessibility::{IValueProvider, UIA_ValuePatternId};
    use windows::core::{Interface, w};

    let window = Window::new("controls", Size::new(420, 720));
    let mut application = Application::new(Settings::new(()), window);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let field = harness.expect_control(WindowId::PRIMARY, "notes");
    let window = harness.hwnd(WindowId::PRIMARY) as usize;
    let provider = harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        super::uia::provider_for_node(runtime, window, NodeId::from_key("notes")).unwrap()
    });
    // SAFETY: a provider of this thread's.
    let provider = unsafe { provider.GetPatternProvider(UIA_ValuePatternId) }.unwrap();
    let provider: IValueProvider = provider.cast().unwrap();
    // SAFETY: a provider of this thread's, and a static string.
    unsafe { provider.SetValue(w!("p\r\nq")) }.unwrap();
    harness.pump();
    assert_eq!(application_state(&harness).notes, "p\nq");
    assert_eq!(super::util::window_text(field), "p\r\nq");
}

/// The component's state, read back through the inspector's view of it.
fn application_state(harness: &NativeHarness) -> Observed {
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let node = |key: &str| {
            runtime
                .renderer
                .snapshot
                .nodes()
                .find(|node| node.id.local_key().as_deref() == Some(key))
                .and_then(|node| node.control.clone())
        };
        let mut observed = Observed::default();
        if let Some(rustnative_core::Control::Slider { value, .. }) = node("volume") {
            observed.volume = value;
        }
        if let Some(rustnative_core::Control::Spinner { value, .. }) = node("copies") {
            observed.copies = value;
        }
        if let Some(rustnative_core::Control::Select { selected, .. }) = node("fruit") {
            observed.fruit = selected;
        }
        if let Some(rustnative_core::Control::DatePicker { date }) = node("due") {
            observed.due = date;
        }
        if let Some(rustnative_core::Control::MultilineText { value }) = node("notes") {
            observed.notes = value;
        }
        observed
    })
}

#[derive(Default)]
struct Observed {
    volume: i64,
    copies: i64,
    fruit: Option<usize>,
    due: CalendarDate,
    notes: String,
}

/// Host content (`C28`): media is the system's `MCIWnd` player, and web
/// content — which this backend does not offer — is the application's
/// fallback, never an empty rectangle.
struct Player;

impl Component for Player {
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
        let capabilities = rustnative_core::Platform::capabilities(&crate::WindowsPlatform::new());
        let layout = rustnative_core::LayoutStyle::new();
        Node::column(
            "player",
            [
                rustnative_core::host_content(
                    "clip",
                    &rustnative_core::HostContent::Media { source: "missing-clip.wav".into() },
                    layout,
                    &capabilities,
                    || Node::label("clip-fallback", "No media"),
                ),
                rustnative_core::host_content(
                    "page",
                    &rustnative_core::HostContent::Web { url: "https://example.com".into() },
                    layout,
                    &capabilities,
                    || Node::label("page-fallback", "Open example.com in the browser"),
                ),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

#[test]
fn native_host_content_is_the_hosts_player_or_the_stated_fallback() {
    let mut application =
        Application::new(Player::new(()), Window::new("player", Size::new(640, 600)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    assert_eq!(class(harness.expect_control(WindowId::PRIMARY, "clip")), "MCIWndClass");
    assert!(harness.control(WindowId::PRIMARY, "page").is_none());
    assert!(harness.control(WindowId::PRIMARY, "page-fallback").is_some());
}

/// Each click changes what only a node's `control` or `foreign` field
/// carries — the changes L3-F1's diff could not see, which left the native
/// object showing the old value.
struct Swapped {
    second: bool,
}

impl Component for Swapped {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { second: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let named =
            rustnative_core::AccessibilityInfo::new(rustnative_core::AccessibilityRole::CheckBox)
                .name("Remember me");
        Node::column(
            "swapped",
            [
                Node::button("go", "Go"),
                Node::select(
                    "fruit",
                    ["Apple", if self.second { "Plum" } else { "Pear" }],
                    Some(0),
                ),
                Node::checkbox("remember", "Remember", self.second).with_accessibility(named),
                Node::foreign(
                    "embed",
                    if self.second { "test-edit" } else { "test-static" },
                    rustnative_core::LayoutStyle::new(),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("go")) {
            self.second = true;
        }
    }
}

fn foreign_child(class: &str, parent: HWND) -> Option<crate::ForeignControl> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CHILD, WS_VISIBLE};
    let class = super::util::wide(class);
    let empty = super::util::wide("");
    // SAFETY: `parent` is the live window the factory is given; the class
    // and title are NUL-terminated and alive for the call.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            empty.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            40,
            20,
            parent,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    (!hwnd.is_null()).then_some(crate::ForeignControl { hwnd, ownership: crate::Ownership::Owned })
}

/// L3-F1: options, a named check box's state, and a foreign object's kind
/// are read back from the native controls after they change.
#[test]
fn a_change_only_the_control_carries_reaches_the_native_control() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CB_GETCOUNT, CB_GETLBTEXT};
    crate::register_foreign("test-static", Size::new(40, 20), |parent| {
        foreign_child("Static", parent)
    });
    crate::register_foreign("test-edit", Size::new(40, 20), |parent| foreign_child("Edit", parent));
    let mut application =
        Application::new(Swapped::new(()), Window::new("swapped", Size::new(420, 400)));
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let control = |harness: &NativeHarness, key| harness.expect_control(WindowId::PRIMARY, key);
    assert_eq!(class(control(&harness, "embed")), "Static");

    harness.click(WindowId::PRIMARY, "go");

    let fruit = control(&harness, "fruit");
    assert_eq!(send(fruit, CB_GETCOUNT, 0, 0), 2);
    let mut buffer = [0_u16; 32];
    let length = send(fruit, CB_GETLBTEXT, 1, buffer.as_mut_ptr() as isize);
    let second = String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)]);
    assert_eq!(second, "Plum", "the options changed under the same selection");
    assert_eq!(send(control(&harness, "remember"), BM_GETCHECK, 0, 0), 1, "named, toggled");
    assert_eq!(class(control(&harness, "embed")), "Edit", "a different factory kind");
}

/// A drop-down whose name says how often the application changed it.
struct Counted(u32);

impl Component for Counted {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let fruit = Node::select("fruit", ["Apple", "Pear", "Plum"], Some(0));
        let info = fruit.accessibility().clone().name(format!("Fruit, {}", self.0));
        Node::column("root", [fruit.with_accessibility(info), Node::button("more", "More")])
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Click { .. }));
    }
}

/// Catches: an open list that closes under the person, with nothing chosen: as
/// the pointer comes to the box or leaves it, as the application changes the
/// control, and as the button is let go at the box.
#[test]
fn native_an_open_list_stays_open_until_the_person_closes_it() {
    let window = Window::new("list", Size::new(320, 240));
    let mut application = Application::new(Counted::new(()), window);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let fruit = harness.expect_control(WindowId::PRIMARY, "fruit");
    focus_window(fruit);
    harness.pump();
    harness.post(fruit, WM_KEYDOWN, usize::from(VK_F4), 0);
    assert!(is_open(fruit), "F4 opens it");
    let at = 0x000C_000C;
    harness.post(fruit, WM_MOUSEMOVE, 0, at);
    assert!(is_open(fruit), "the pointer is over the box");
    // (Where the real pointer is elsewhere, Windows has said so already.)
    harness.post(fruit, WM_MOUSELEAVE, 0, 0);
    assert!(is_open(fruit), "the pointer left the box");
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let target = NodeId::from_key("more");
        runtime.dispatch(Event::Click { target }).expect("the window renders");
    });
    harness.pump();
    assert!(is_open(fruit), "the application changed the control");
    harness.post(fruit, WM_KEYDOWN, usize::from(VK_F4), 0);
    assert!(!is_open(fruit), "F4 closes it");

    harness.post(fruit, WM_LBUTTONDOWN, 1, at);
    assert!(is_open(fruit), "a press opens it");
    harness.post(fruit, WM_LBUTTONUP, 0, at);
    assert!(is_open(fruit), "the button was let go");
}
