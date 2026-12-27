//! `WM_GETOBJECT` for the system controls this crate creates.
//!
//! `BUTTON`, `EDIT`, `STATIC`, and the common controls run the system's own
//! window procedures, which answer UI Automation with nothing but their default proxy. A
//! comctl32 subclass puts this crate's procedure in front of theirs for
//! exactly one message; everything else goes straight through
//! `DefSubclassProc`, so the control behaves exactly as before.

use std::cell::Cell;
use std::time::{Duration, Instant};

use rustnative_core::{Control, NodeKind, TreeNode};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Controls::{
    COMBOBOXINFO, GetComboBoxInfo, NMHDR, TCM_GETCURSEL, TCM_SETCURFOCUS, TCM_SETCURSEL,
    TCN_SELCHANGE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, GA_PARENT, LB_GETCURSEL, LB_SETCURSEL, LBN_SELCHANGE, WM_COMMAND, WM_GETOBJECT,
    WM_NCDESTROY, WM_NOTIFY,
};

use super::super::rendering::native_controls::send;
use super::super::win32::best_effort;

/// Whether the system control realizing a node of `kind` (showing
/// `control`) is subclassed to answer `WM_GETOBJECT` with this crate's
/// provider.
///
/// Once a control's window answers, UI Automation stops consulting the
/// system's own proxy for it, so every pattern that proxy offered must come
/// from this crate's provider instead (`patterns::promised`; the table test
/// in `uia_kinds_integration.rs` asks a real client for each). So a control
/// is answered for only where the system's proxy says something else than
/// the node: a trackbar's reads a percentage of its travel, a date picker's
/// the date as the person's locale writes it, and a spinner's knows nothing
/// of the node's range (L4-F8). A tab bar and a list box are not: their items
/// are the proxy's, which this provider does not reproduce.
///
/// Two are answered for over the system's proxy, which stays behind this
/// crate's provider ([`keeps_proxy`]).
///
/// A spinner is answered for at its arrows (`NativeObject::told_hwnd`), as
/// Microsoft's `Spinner` control type has it, and at its field
/// (`NativeObject::field_hwnd`), an `EDIT` like the others, which is where
/// the keyboard is.
pub(crate) const fn answers_for(kind: NodeKind, control: Option<&Control>) -> bool {
    matches!(kind, NodeKind::Label | NodeKind::Button)
        || is_edit(kind, control)
        || matches!(
            control,
            Some(Control::Slider { .. } | Control::DatePicker { .. } | Control::Spinner { .. })
        )
}

/// Whether the node's own element is an `EDIT` (a spinner's is its arrows).
pub(crate) const fn is_edit(kind: NodeKind, control: Option<&Control>) -> bool {
    matches!(kind, NodeKind::TextInput) || matches!(control, Some(Control::MultilineText { .. }))
}

/// Whether the system's proxy stays behind the provider of a node this crate
/// answers for. An `EDIT`'s, as only the system reads its text by character,
/// word and line. And a date picker's: without it a client that asks for
/// `LegacyIAccessible`, as an inspection tool does, is sent to `oleacc`'s
/// proxy, which writes past its buffer on this thread and ends the
/// application (Windows 11 26100).
pub(crate) const fn keeps_proxy(kind: NodeKind, control: Option<&Control>) -> bool {
    is_edit(kind, control) || matches!(control, Some(Control::DatePicker { .. }))
}

/// The control of `node`, if this crate answers for it.
pub(crate) fn answered(node: &TreeNode) -> Option<&Control> {
    node.control.as_ref().filter(|control| answers_for(node.kind, Some(control)))
}

/// This crate's subclass id (any value unique among subclasses on the same
/// window works; this spells "UIA").
const SUBCLASS_ID: usize = 0x0055_4941;

/// [`subclass_proc`]'s reference data for a window it answers for; for any
/// other, the control whose choices it tells of ([`tell_choices`]).
const ANSWER: usize = 0;

/// Installs the `WM_GETOBJECT` hook on a system control. Best effort: a
/// control whose subclass cannot be installed keeps its native proxy.
pub(crate) fn install(hwnd: HWND) {
    subclass(hwnd, ANSWER);
}

/// Makes a list box, a combo box or a tab bar tell of a choice that is made
/// by a message: the system's proxy, which stays, chooses an item so for a
/// client, and none of them tells its parent of it, as the choice is a
/// program's.
///
/// A combo box's choice is the one of the list it opens, a window of its
/// own, which is where the proxy makes it.
///
/// Each is told once, though the proxy asks for it twice ([`once_a_call`]).
pub(crate) fn tell_choices(hwnd: HWND, node: &TreeNode) {
    let list = match &node.control {
        _ if node.kind == NodeKind::TabBar => hwnd,
        Some(Control::ListBox { .. }) => hwnd,
        Some(Control::Select { .. }) => {
            let Some(list) = list_of(hwnd) else {
                best_effort(false, "GetComboBoxInfo", "a client's choice is not told");
                return;
            };
            list
        }
        _ => return,
    };
    subclass(list, hwnd as usize);
}

/// The list that the combo box `hwnd` opens.
pub(crate) fn list_of(hwnd: HWND) -> Option<HWND> {
    // A size too large for the field would be refused, and logged.
    let mut info = COMBOBOXINFO {
        cbSize: u32::try_from(size_of::<COMBOBOXINFO>()).unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: a live combo box, and its size-stamped description.
    (unsafe { GetComboBoxInfo(hwnd, &raw mut info) } != 0).then_some(info.hwndList)
}

fn subclass(hwnd: HWND, data: usize) {
    // SAFETY: `hwnd` is a live control this thread just created;
    // `subclass_proc` has the signature `SetWindowSubclass` requires and
    // outlives the window (it is a function item).
    let installed = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, data) } != 0;
    best_effort(installed, "SetWindowSubclass", "the control keeps its native accessibility only");
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    super::super::message_loop::guarded(
        "uia subclass_proc",
        hwnd,
        // SAFETY: forwards the message unchanged to the next procedure in
        // the subclass chain, as a subclass procedure must.
        || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
        || subclass_proc_impl(hwnd, message, wparam, lparam, data),
    )
}

/// How long after a client's choice the same one still belongs to its call.
/// The proxy asks again within a few milliseconds, or as soon as this thread
/// is free to hear it.
const ONE_CALL: Duration = Duration::from_millis(250);

thread_local! {
    /// The choice a client's call has made, which it will ask for once more:
    /// where, which item, what was shown chosen after it, and when this
    /// thread was done with it.
    static CHOSE: Cell<Option<(HWND, WPARAM, LRESULT, Instant)>> = const { Cell::new(None) };
}

/// Runs `choose`, which handles `message`, a client's choice of an item, and
/// returns what it answers; or `None` where the client's call has already
/// made that choice, and the control is left as it is. `shown` is the item
/// the control shows chosen now.
///
/// One `SelectionItem.Select` reaches the control as two choices of the same
/// item, whatever became of the first (Windows 11 26100): one that takes the
/// keyboard along, which for a tab bar is `TCM_SETCURFOCUS`, and one that
/// does not. A component that kept its old choice was told of both (U51k
/// fourth review 1).
///
/// The older interface asks once, and with the same message a list box and a
/// combo box get twice from the other. So there the second is known by when
/// it comes, and two of the older interface's own calls for one item within
/// [`ONE_CALL`] are told as one, unless the control shows another item by
/// then: a person chose in between, so the second asks for something new.
fn once_a_call(
    list: HWND,
    message: u32,
    item: WPARAM,
    shown: impl Fn() -> LRESULT,
    choose: impl FnOnce() -> LRESULT,
) -> Option<LRESULT> {
    let before = CHOSE.take();
    let again = message != TCM_SETCURFOCUS
        && before.is_some_and(|(at, chosen, left, when)| {
            (at, chosen, left) == (list, item, shown()) && when.elapsed() < ONE_CALL
        });
    if again {
        return None;
    }
    let answer = choose();
    if message != TCM_SETCURSEL {
        CHOSE.set(Some((list, item, shown(), Instant::now())));
    }
    Some(answer)
}

/// Tells `control`'s parent of the choice `message` made in `list`, as the
/// control does of a person's.
/// (A combo box outlives its list.)
fn tell_choice(list: HWND, control: HWND, message: u32) {
    let parent = super::super::context::ancestor(control, GA_PARENT);
    if message == TCM_SETCURSEL {
        let told = NMHDR { hwndFrom: control, idFrom: 0, code: TCN_SELCHANGE };
        send(parent, WM_NOTIFY, 0, (&raw const told) as LPARAM);
    } else {
        let change = if control == list { LBN_SELCHANGE } else { CBN_SELCHANGE };
        send(parent, WM_COMMAND, (change as usize) << 16, control as LPARAM);
    }
}

fn subclass_proc_impl(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    data: usize,
) -> LRESULT {
    // SAFETY: forwards the message unchanged to the next procedure in the
    // subclass chain, as a subclass procedure must.
    let forward = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if data != ANSWER && !super::super::context::quiet() {
        let current =
            || send(hwnd, if message == LB_SETCURSEL { LB_GETCURSEL } else { TCM_GETCURSEL }, 0, 0);
        match message {
            // The tab bar tells of this one itself.
            TCM_SETCURFOCUS => {
                return once_a_call(hwnd, message, wparam, current, forward).unwrap_or_default();
            }
            LB_SETCURSEL | TCM_SETCURSEL => {
                let choose = || {
                    let before = current();
                    let answer = forward();
                    if current() != before {
                        tell_choice(hwnd, data as HWND, message);
                    }
                    answer
                };
                // What the control answers: a list the item, a tab bar the last.
                return once_a_call(hwnd, message, wparam, current, choose).unwrap_or_else(|| {
                    let item = LRESULT::try_from(wparam).ok();
                    item.filter(|_| message == LB_SETCURSEL).unwrap_or_else(current)
                });
            }
            _ => {}
        }
    }
    let handled = if data == ANSWER && message == WM_GETOBJECT {
        super::get_object(
            hwnd,
            windows::Win32::Foundation::WPARAM(wparam),
            windows::Win32::Foundation::LPARAM(lparam),
        )
        .map(|result| result.0)
    } else {
        None
    };
    if message == WM_NCDESTROY {
        // SAFETY: removes exactly the subclass `install` added, from its own
        // window, during that window's final message, as documented.
        let removed = unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) } != 0;
        best_effort(removed, "RemoveWindowSubclass(uia)", "the window is gone after this");
    }
    handled.unwrap_or_else(forward)
}
