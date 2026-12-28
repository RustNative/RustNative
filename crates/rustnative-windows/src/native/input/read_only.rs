//! What a person does to a native control that is read only and that would
//! change it: Windows has such a state for its `EDIT` alone.
//!
//! The control would show the change, and a screen reader say it, before it
//! showed the component's value again (`message_loop`'s `show_again`). That
//! still follows where a change comes another way: something chosen in an open
//! list, a date picked.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_ADD, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SUBTRACT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_GETDROPPEDSTATE, MSG, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_TOP,
    SCROLLBAR_COMMAND, WM_CHAR, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEWHEEL,
    WM_VSCROLL,
};

use super::super::registry::NativeObject;
use super::super::rendering::native_controls::send;
use super::super::runtime::Runtime;
use super::super::util::focus_window;

/// Whether `message`, a person's, is not to reach the control it is for. What
/// it still does there, take the keyboard or scroll, is done here.
pub(crate) fn refuses(runtime: &Runtime, message: &MSG) -> bool {
    let renderer = &runtime.renderer;
    let Some(id) = renderer.registry.id_for_hwnd(message.hwnd) else { return false };
    let Some(NativeObject::Control { hwnd, tag, .. }) = renderer.registry.get(id) else {
        return false;
    };
    if !renderer.snapshot.get(id).is_some_and(|node| node.accessibility.is_read_only()) {
        return false;
    }
    let key = if message.message == WM_KEYDOWN { message.wParam } else { 0 };
    let is = |keys: &[u16]| keys.iter().any(|one| usize::from(*one) == key);
    let moves = scrolls(key);
    let wheel = message.message == WM_MOUSEWHEEL;
    // A letter chooses the entry that starts with it, a digit a day.
    let typed = message.message == WM_CHAR;
    let pressed = matches!(message.message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK);
    if pressed && matches!(*tag, "trackbar" | "listbox") {
        focus_window(*hwnd);
    }
    match *tag {
        "trackbar" => pressed || moves.is_some() || wheel,
        // Open, it is looked through, until it closes (`message_loop`).
        "combobox" => (moves.is_some() || wheel || typed) && !is_open(*hwnd),
        // Its keys choose, so that they would never get past the neighbour of
        // what is chosen: they scroll it.
        "listbox" => {
            if let Some(command) = moves {
                send(*hwnd, WM_VSCROLL, usize::try_from(command).unwrap_or(0), 0);
            }
            pressed || moves.is_some() || typed
        }
        // The other two arrows go from its day to its month.
        "datetime" => {
            typed || is(&[VK_ADD, VK_SUBTRACT]) || moves.is_some() && !is(&[VK_LEFT, VK_RIGHT])
        }
        _ => false,
    }
}

/// How far `key`, which moves what a control shows, scrolls a list instead.
fn scrolls(key: usize) -> Option<SCROLLBAR_COMMAND> {
    let commands = [
        (VK_UP, SB_LINEUP),
        (VK_LEFT, SB_LINEUP),
        (VK_DOWN, SB_LINEDOWN),
        (VK_RIGHT, SB_LINEDOWN),
        (VK_PRIOR, SB_PAGEUP),
        (VK_NEXT, SB_PAGEDOWN),
        (VK_HOME, SB_TOP),
        (VK_END, SB_BOTTOM),
    ];
    commands.iter().find(|(own, _)| usize::from(*own) == key).map(|(_, command)| *command)
}

/// Whether the list of `combo` is open.
pub(crate) fn is_open(combo: HWND) -> bool {
    send(combo, CB_GETDROPPEDSTATE, 0, 0) != 0
}
