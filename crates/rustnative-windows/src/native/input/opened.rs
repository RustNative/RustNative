//! Whose a key is while a control has something open over the window: a
//! drop-down its list, a date picker its calendar.
//!
//! It is the control's alone, as it is in a menu that Windows shows, whose keys
//! never come here: Escape closes the list and not the dialog under it. So it
//! runs no command, and the component is told of what it changes only. That is
//! settled as the key is pressed: held on once the list has closed, it does
//! nothing more, and its release is told to nobody. And one that was pressed
//! for the window and is held on while the list opens, as F4 is that opened it,
//! goes to the list, but its release is told, as its press was.

use std::cell::RefCell;

use windows_sys::Win32::UI::Controls::DTM_GETMONTHCAL;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MSG, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use super::super::message_loop::MessageFlow;
use super::super::registry::NativeObject;
use super::super::rendering::native_controls::send;
use super::super::runtime::Runtime;
use super::read_only::is_open;

/// The keys pressed for something open, of whichever window of this thread: one
/// may open a dialog, which has the keyboard while they are still held.
#[derive(Default)]
struct Theirs {
    down: Vec<usize>,
    /// Whether the last press was one, and so is the text it types.
    types: bool,
}

thread_local! {
    static THEIRS: RefCell<Theirs> = RefCell::default();
}

/// What becomes of the key message `message` where it is that of something
/// open, and `None` where it is not.
pub(crate) fn takes(runtime: &Runtime, message: &MSG) -> Option<MessageFlow> {
    let key = message.wParam;
    let pressed = matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN);
    // Tab leaves the control, which closes it.
    let open = pressed && key != usize::from(VK_TAB) && has_open(runtime, message);
    THEIRS.with_borrow_mut(|theirs| match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            theirs.types = open;
            let at = theirs.down.iter().position(|down| *down == key);
            // Bit 30 of `lParam`: the key was down before this message.
            let repeated = message.lParam & (1 << 30) != 0;
            if open {
                if at.is_none() && !repeated {
                    theirs.down.push(key);
                }
                return Some(MessageFlow::Dispatch);
            }
            let at = at?;
            if repeated {
                return Some(MessageFlow::Consumed);
            }
            // Its release went to another application.
            theirs.down.swap_remove(at);
            None
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let at = theirs.down.iter().position(|down| *down == key)?;
            theirs.down.swap_remove(at);
            Some(MessageFlow::Dispatch)
        }
        WM_CHAR => theirs.types.then_some(MessageFlow::Dispatch),
        _ => None,
    })
}

/// Whether the control that `message` is for has something open.
fn has_open(runtime: &Runtime, message: &MSG) -> bool {
    let registry = &runtime.renderer.registry;
    let object = registry.id_for_hwnd(message.hwnd).and_then(|id| registry.get(id));
    let Some(NativeObject::Control { hwnd, tag, .. }) = object else { return false };
    match *tag {
        "combobox" => is_open(*hwnd),
        "datetime" => send(*hwnd, DTM_GETMONTHCAL, 0, 0) != 0,
        _ => false,
    }
}
