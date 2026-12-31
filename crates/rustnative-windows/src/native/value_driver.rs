//! What a person, or a client of UI Automation, does to a control with a
//! value, for the shared suites (`guarantees_integration`): each by the
//! messages Windows itself sends for it, to the control's own window.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use rustnative_conformance::host::Unsupported;
use rustnative_core::{Control, NodeId, TreeNode, WindowId};
use windows::Win32::UI::Accessibility::{
    IUIAutomationRangeValuePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, UIA_RangeValuePatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::BSTR;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Controls::{
    COMBOBOXINFO, DTM_CLOSEMONTHCAL, DTM_GETMONTHCAL, EM_SETSEL, GetComboBoxInfo, MCHITTESTINFO,
    MCHT_CALENDARDATE, MCM_HITTEST, TBM_GETTHUMBRECT,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    IsWindowEnabled, VK_DOWN, VK_LEFT, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IsWindowVisible, KillTimer, LB_GETITEMRECT, PostMessageW, SetTimer, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

use super::harness::NativeHarness;
use super::input_integration::client_point;
use super::mouse_driver::{self, Press};
use super::rendering::native_controls::{self, send};
use super::uia_integration::{client, element, with_client};
use super::uia_kinds_integration::item;
use super::util::{focus_window, window_text};

/// The node `key` as the component rendered it last.
pub(super) fn node(harness: &NativeHarness, key: &str) -> TreeNode {
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let node = runtime.renderer.snapshot.get(NodeId::from_key(key));
        node.unwrap_or_else(|| panic!("no `{key}`")).clone()
    })
}

/// The window the node's own element is at: a number field's is its arrows'.
fn told_hwnd(harness: &NativeHarness, key: &str) -> HWND {
    harness.with_runtime(WindowId::PRIMARY, |runtime| {
        let object = runtime.renderer.registry.get(NodeId::from_key(key));
        object.unwrap_or_else(|| panic!("`{key}` has no window")).told_hwnd()
    })
}

/// Whether `node` holds a text.
pub(super) fn is_text(node: &TreeNode) -> bool {
    matches!(node.control, None | Some(Control::MultilineText { .. }))
}

/// Which other item than `selected` a person chooses.
fn another(selected: Option<usize>) -> i32 {
    i32::from(selected == Some(0))
}

/// Keys, as posted to the window that has the keyboard.
pub(super) fn by_keys(harness: &mut NativeHarness, key: &str) -> Result<(), Unsupported> {
    let hwnd = harness.expect_control(WindowId::PRIMARY, key);
    focus_window(hwnd);
    let next = |up: bool, keys: [u16; 2]| if up { keys[1] } else { keys[0] };
    let pressed = match node(harness, key).control {
        None | Some(Control::MultilineText { .. }) => {
            harness.send(hwnd, EM_SETSEL, 0x7FFF, 0x7FFF);
            harness.post(hwnd, WM_CHAR, usize::from(b'c'), 1);
            return Ok(());
        }
        Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => VK_SPACE,
        Some(Control::Slider { value, min, .. }) => next(value == min, [VK_LEFT, VK_RIGHT]),
        Some(Control::Spinner { value, min, .. }) => next(value == min, [VK_DOWN, VK_UP]),
        Some(Control::Select { selected, .. } | Control::ListBox { selected, .. }) => {
            next(another(selected) == 0, [VK_DOWN, VK_UP])
        }
        Some(Control::DatePicker { .. }) => VK_UP,
        _ => return Err(Unsupported),
    };
    harness.post(hwnd, WM_KEYDOWN, usize::from(pressed), 1);
    // As the system says it: without the last two bits it is a press to
    // `TranslateMessage`, and types a second character.
    harness.post(hwnd, WM_KEYUP, usize::from(pressed), 0xC000_0001);
    Ok(())
}

/// A press and a release at (`x`, `y`) of `hwnd`, unless Windows would give
/// it none.
fn click(harness: &mut NativeHarness, hwnd: HWND, x: i32, y: i32) -> Option<Press> {
    // SAFETY: a live window of this thread.
    let enabled = unsafe { IsWindowEnabled(hwnd) } != 0;
    enabled.then(|| mouse_driver::click(harness, hwnd, x, y))
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: a live window of this thread, and a writable rectangle.
    unsafe { GetClientRect(hwnd, &raw mut rect) };
    (rect.right, rect.bottom)
}

/// The mouse, at the part of the control that changes it. Where that changed
/// nothing that a person may change, the test's output has what the press met.
pub(super) fn by_mouse(harness: &mut NativeHarness, key: &str) -> Result<(), Unsupported> {
    let before = shown(harness, key);
    let press = mouse_on(harness, key)?;
    if shown(harness, key) == before && !node(harness, key).accessibility.is_read_only() {
        let met = press.map_or("no press".to_owned(), |press| press.to_string());
        eprintln!("`{key}` still shows {before} after the mouse: {met}");
    }
    Ok(())
}

/// The last press it took, unless Windows would give it none.
fn mouse_on(harness: &mut NativeHarness, key: &str) -> Result<Option<Press>, Unsupported> {
    let hwnd = told_hwnd(harness, key);
    let (width, height) = client_size(hwnd);
    Ok(match node(harness, key).control {
        Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
            click(harness, hwnd, 8, height / 2)
        }
        Some(Control::Slider { value, min, .. }) => drag_thumb(harness, hwnd, value > min),
        // Its arrows, one over the other.
        Some(Control::Spinner { value, min, .. }) => {
            click(harness, hwnd, width / 2, if value > min { height * 3 / 4 } else { height / 4 })
        }
        Some(Control::ListBox { selected, .. }) => click_item(harness, hwnd, another(selected)),
        Some(Control::Select { selected, .. }) => {
            click(harness, hwnd, width / 2, height / 2);
            let mut info = COMBOBOXINFO {
                cbSize: u32::try_from(size_of::<COMBOBOXINFO>()).expect("small"),
                ..COMBOBOXINFO::default()
            };
            // SAFETY: a live combo box, and a writable structure of its size.
            assert_ne!(unsafe { GetComboBoxInfo(hwnd, &raw mut info) }, 0, "a combo box's list");
            // SAFETY: a live window of this thread.
            let open = unsafe { IsWindowVisible(info.hwndList) } != 0;
            assert!(open || node(harness, key).accessibility.is_read_only(), "`{key}` is open");
            click_item(harness, info.hwndList, another(selected))
        }
        Some(Control::DatePicker { .. }) => {
            pick_a_day(harness, hwnd, (width - 8, height / 2));
            None
        }
        _ => return Err(Unsupported),
    })
}

/// The thumb of `slider`, drawn to its first end or its last. (Beside the thumb
/// Windows answers to no posted click.)
fn drag_thumb(harness: &mut NativeHarness, slider: HWND, back: bool) -> Option<Press> {
    let mut thumb = RECT::default();
    harness.send(slider, TBM_GETTHUMBRECT, 0, &raw mut thumb as isize);
    let y = i32::midpoint(thumb.top, thumb.bottom);
    let from = client_point(i32::midpoint(thumb.left, thumb.right), y);
    let to = client_point(if back { 12 } else { client_size(slider).0 - 12 }, y);
    // SAFETY: a live window of this thread.
    let enabled = unsafe { IsWindowEnabled(slider) } != 0;
    let messages = [(WM_LBUTTONDOWN, 1, from), (WM_MOUSEMOVE, 1, to), (WM_LBUTTONUP, 0, to)];
    enabled.then(|| mouse_driver::press(harness, slider, &messages))
}

fn click_item(harness: &mut NativeHarness, list: HWND, index: i32) -> Option<Press> {
    let mut rect = RECT::default();
    let index = usize::try_from(index).expect("an item");
    let found = harness.send(list, LB_GETITEMRECT, index, &raw mut rect as isize);
    assert_ne!(found, -1, "item {index} has a place");
    click(harness, list, 12, i32::midpoint(rect.top, rect.bottom))
}

thread_local! {
    /// The date picker whose calendar [`in_the_calendar`] clicks, how often
    /// it was called for it, and whether it has clicked.
    static PICKING: Cell<Option<(HWND, u32, bool)>> = const { Cell::new(None) };
}

/// Opens the calendar of `picker` by its button at `at` and clicks another
/// day there. While it is open Windows runs a loop of its own, so that a timer
/// has to do the second.
fn pick_a_day(harness: &mut NativeHarness, picker: HWND, at: (i32, i32)) {
    PICKING.set(Some((picker, 0, false)));
    let point = client_point(at.0, at.1);
    // SAFETY: a live window of this thread, plain values, and a timer
    // procedure with the signature asked for, which ends its timer.
    unsafe {
        assert_ne!(SetTimer(std::ptr::null_mut(), 0, 20, Some(in_the_calendar)), 0, "a timer");
        // Both before any is handled, as the first may start that loop.
        assert_ne!(PostMessageW(picker, WM_LBUTTONDOWN, 1, point), 0);
        assert_ne!(PostMessageW(picker, WM_LBUTTONUP, 0, point), 0);
    }
    let until = Instant::now() + Duration::from_secs(30);
    while PICKING.get().is_some() {
        harness.pump();
        assert!(Instant::now() < until, "the calendar closed");
        std::thread::sleep(Duration::from_millis(2));
    }
    harness.pump();
}

unsafe extern "system" fn in_the_calendar(_: HWND, _: u32, timer: usize, _: u32) {
    super::message_loop::guarded(
        "test timer",
        std::ptr::null_mut(),
        || (),
        || look_at_the_calendar(timer),
    );
}

fn look_at_the_calendar(timer: usize) {
    let Some((picker, calls, clicked)) = PICKING.get() else { return };
    let calendar = send(picker, DTM_GETMONTHCAL, 0, 0) as HWND;
    let day = if calendar.is_null() || clicked { None } else { another_day(picker, calendar) };
    if let Some(at) = day {
        // SAFETY: a live window of this thread, and plain values.
        unsafe {
            PostMessageW(calendar, WM_LBUTTONDOWN, 1, at);
            PostMessageW(calendar, WM_LBUTTONUP, 0, at);
        }
    }
    let clicked = clicked || day.is_some();
    // Closed by the click, or no longer waited for.
    if clicked && calendar.is_null() || calls > 200 {
        send(picker, DTM_CLOSEMONTHCAL, 0, 0);
        // SAFETY: this thread's own timer, ended once.
        unsafe { KillTimer(std::ptr::null_mut(), timer) };
        PICKING.set(None);
    } else {
        PICKING.set(Some((picker, calls + 1, clicked)));
    }
}

/// Where `calendar` shows a day that `picker` does not, of its month.
fn another_day(picker: HWND, calendar: HWND) -> Option<isize> {
    let shown = native_controls::date(picker)?;
    let (width, height) = client_size(calendar);
    let points = (0..height).step_by(6).flat_map(|y| (0..width).step_by(6).map(move |x| (x, y)));
    points.into_iter().find_map(|(x, y)| {
        let mut hit = MCHITTESTINFO {
            cbSize: u32::try_from(size_of::<MCHITTESTINFO>()).expect("small"),
            pt: POINT { x, y },
            ..MCHITTESTINFO::default()
        };
        send(calendar, MCM_HITTEST, 0, &raw mut hit as isize);
        let day = hit.uHit == MCHT_CALENDARDATE && hit.st.wDay != u16::from(shown.day());
        day.then(|| client_point(x, y))
    })
}

/// What a client asks for.
enum Asked {
    Text(String),
    Number(f64),
    Toggle,
    Choose,
    /// This item, of a list or, if it is one, of a combo box.
    Item(i32, bool),
}

/// The pattern of the control's own element, called from a client's thread as
/// a screen reader calls it. What is read only refuses it, or answers that it
/// did.
pub(super) fn by_a_client(harness: &mut NativeHarness, key: &str) -> Result<(), Unsupported> {
    let node = node(harness, key);
    #[expect(clippy::cast_precision_loss, reason = "a small number")]
    let number = |value: i64, min: i64| (if value > min { value - 1 } else { value + 1 }) as f64;
    let asked = match &node.control {
        None => Asked::Text(format!("{}c", node.text.clone().unwrap_or_default())),
        Some(Control::MultilineText { value }) => Asked::Text(format!("{value}c")),
        Some(Control::Checkbox { .. } | Control::Toggle { .. }) => Asked::Toggle,
        Some(Control::Radio { .. }) => Asked::Choose,
        Some(Control::Slider { value, min, .. } | Control::Spinner { value, min, .. }) => {
            Asked::Number(number(*value, *min))
        }
        Some(Control::Select { selected, .. }) => Asked::Item(another(*selected), true),
        Some(Control::ListBox { selected, .. }) => Asked::Item(another(*selected), false),
        Some(Control::DatePicker { date }) => {
            let day = if date.day() > 1 { date.day() - 1 } else { 2 };
            Asked::Text(format!("{:04}-{:02}-{day:02}", date.year(), date.month()))
        }
        _ => return Err(Unsupported),
    };
    let hwnd = told_hwnd(harness, key) as usize;
    let answered = with_client(harness, move |automation| {
        let own = element(automation, hwnd);
        // SAFETY: (whole block) pattern calls on live elements.
        unsafe {
            match asked {
                Asked::Text(text) => own
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
                    .SetValue(&BSTR::from(text)),
                Asked::Number(value) => own
                    .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)?
                    .SetValue(value),
                Asked::Toggle => own
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)?
                    .Toggle(),
                Asked::Choose => own
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )?
                    .Select(),
                Asked::Item(index, combo) => item(automation, combo, hwnd, 3, index),
            }
        }
    });
    harness.pump();
    match answered {
        Err(error) if node.accessibility.is_read_only() => {
            eprintln!("a client changing `{key}`, which is read only: {error}");
        }
        answered => answered.unwrap_or_else(|error| panic!("a client changing `{key}`: {error}")),
    }
    Ok(())
}

/// Whether a client is told that `key` is read only: by its value's pattern,
/// or, of a control that has none that says so, by the state's name.
pub(super) fn told_read_only(harness: &NativeHarness, key: &str) -> bool {
    let control = node(harness, key).control;
    let hwnd = told_hwnd(harness, key) as usize;
    let (sender, receiver) = channel();
    let worker = std::thread::spawn(move || {
        let told = client(|automation| {
            let own = element(automation, hwnd);
            // SAFETY: (whole block) property reads on a live element.
            unsafe {
                Ok::<bool, windows::core::Error>(match control {
                    Some(Control::Slider { .. } | Control::Spinner { .. }) => own
                        .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(
                            UIA_RangeValuePatternId,
                        )?
                        .CurrentIsReadOnly()?
                        .as_bool(),
                    None | Some(Control::MultilineText { .. } | Control::DatePicker { .. }) => own
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
                        .CurrentIsReadOnly()?
                        .as_bool(),
                    _ => own.CurrentAriaProperties()?.to_string().contains("readonly=true"),
                })
            }
        });
        // An error where nobody waits any more.
        drop(sender.send(told));
    });
    let told = RefCell::new(None);
    NativeHarness::pump_until(false, || {
        if let Ok(answer) = receiver.recv_timeout(Duration::from_millis(10)) {
            told.replace(Some(answer));
        }
        told.borrow().is_some()
    });
    worker.join().expect("the client's thread");
    let told = told.take().expect("an answer");
    told.unwrap_or_else(|error| panic!("asking whether `{key}` is read only: {error}"))
}

/// What the control itself shows, in words.
pub(super) fn shown(harness: &NativeHarness, key: &str) -> String {
    let hwnd = harness.expect_control(WindowId::PRIMARY, key);
    match node(harness, key).control {
        Some(Control::Checkbox { .. } | Control::Radio { .. } | Control::Toggle { .. }) => {
            native_controls::is_checked(hwnd).to_string()
        }
        Some(Control::Slider { .. }) => native_controls::slider_value(hwnd).to_string(),
        Some(Control::Select { .. }) => format!("{:?}", native_controls::selection(hwnd, false)),
        Some(Control::ListBox { .. }) => format!("{:?}", native_controls::selection(hwnd, true)),
        Some(Control::DatePicker { .. }) => format!("{:?}", native_controls::date(hwnd)),
        _ => window_text(hwnd),
    }
}
