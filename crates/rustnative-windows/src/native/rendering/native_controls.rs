//! The native controls of `rustnative_core::control` (`PLAN.md` Milestone
//! 48), realized as the system's own: `BUTTON` check boxes and radio
//! buttons, the common-controls trackbar, progress bar, date picker,
//! up-down, and link, `COMBOBOX`, `LISTBOX`, multi-line `EDIT`, an etched
//! `STATIC` rule, and this crate's canvas for images.
//!
//! Each control is *controlled*: the person's change raises an event, and
//! after the component has answered, [`sync`] puts the control back to what
//! the node says. None of the setters used here raises a notification of
//! its own except `EDIT`'s, which the renderer already suppresses.
//!
//! Windows has no switch in Win32; a [`Control::Toggle`] is a check box
//! (`docs/idioms/windows.md`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::Once;

use rustnative_core::{CalendarDate, Control, DrawList, RectF};
use windows_sys::Win32::Foundation::{HWND, SYSTEMTIME};
use windows_sys::Win32::System::SystemServices::{SS_ETCHEDHORZ, SS_NOPREFIX, SS_NOTIFY};
use windows_sys::Win32::UI::Controls::{
    DTM_GETSYSTEMTIME, DTM_SETSYSTEMTIME, EM_GETMODIFY, EM_GETSEL, EM_SCROLLCARET, EM_SETLIMITTEXT,
    EM_SETREADONLY, EM_SETSEL, GDT_VALID, ICC_BAR_CLASSES, ICC_DATE_CLASSES, ICC_LINK_CLASS,
    ICC_PROGRESS_CLASS, ICC_UPDOWN_CLASS, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    PBM_SETMARQUEE, PBM_SETPOS, PBS_MARQUEE, PBS_SMOOTH, TBM_SETPOS, TBM_SETRANGEMAX,
    TBM_SETRANGEMIN, TBS_HORZ, TBS_NOTICKS, UDM_SETBUDDY, UDM_SETRANGE32, UDS_ALIGNRIGHT,
    UDS_ARROWKEYS, UDS_NOTHOUSANDS, UDS_SETBUDDYINT,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BM_SETDONTCLICK, BS_CHECKBOX, BS_MULTILINE, BS_RADIOBUTTON,
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBS_DROPDOWNLIST, CreateWindowExW,
    ES_AUTOVSCROLL, ES_LEFT, ES_MULTILINE, ES_NUMBER, ES_READONLY, ES_WANTRETURN, GWL_STYLE,
    GetWindowLongPtrW, LB_ADDSTRING, LB_GETCURSEL, LB_GETITEMHEIGHT, LB_RESETCONTENT, LB_SETCURSEL,
    LB_SETTOPINDEX, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, SendMessageW, SetWindowLongPtrW,
    SetWindowTextW, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};

use super::super::util::{client_rect, module_instance, wide, window_text};
use super::super::win32::{best_effort, ignored_by_contract, informational};

/// `TBM_GETPOS` (`WM_USER`), which `windows-sys` does not name.
const TBM_GETPOS: u32 = 0x0400;

/// Which native control realizes a control: a stable tag, so a node whose
/// control changes kind gets a new window.
#[must_use]
pub(crate) fn tag(control: &Control) -> &'static str {
    match control {
        Control::Checkbox { .. } | Control::Toggle { .. } => "check",
        Control::Radio { .. } => "radio",
        Control::Slider { .. } => "trackbar",
        Control::Progress { percent: Some(_) } => "progress",
        Control::Progress { percent: None } => "progress-marquee",
        Control::Select { .. } => "combobox",
        Control::ListBox { .. } => "listbox",
        Control::DatePicker { .. } => "datetime",
        Control::Spinner { .. } => "spinner",
        Control::Separator => "separator",
        Control::Link { .. } => "link",
        Control::MultilineText { .. } => "multiline",
        Control::Image { .. } => "image",
        _ => "unknown",
    }
}

/// Registers the common-control classes these need, once.
fn ensure_classes() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let size = u32::try_from(size_of::<INITCOMMONCONTROLSEX>()).unwrap_or(u32::MAX);
        for classes in [ICC_BAR_CLASSES, ICC_DATE_CLASSES, ICC_PROGRESS_CLASS, ICC_UPDOWN_CLASS] {
            let init = INITCOMMONCONTROLSEX { dwSize: size, dwICC: classes };
            // SAFETY: `init` is fully initialized and borrowed for the call.
            let registered = unsafe { InitCommonControlsEx(&raw const init) } != 0;
            best_effort(registered, "InitCommonControlsEx(controls)", "a control fails to create");
        }
        // `SysLink` exists only in Common Controls 6, which an application
        // gets from its manifest (`rustnative_build`); without it a link
        // falls back to clickable text (see `create`).
        let link = INITCOMMONCONTROLSEX { dwSize: size, dwICC: ICC_LINK_CLASS };
        // SAFETY: as above.
        ignored_by_contract(unsafe { InitCommonControlsEx(&raw const link) });
    });
}

#[allow(clippy::cast_sign_loss, reason = "the Win32 style constants are small positive flags")]
fn style(value: i32) -> u32 {
    value as u32
}

/// The window class, creation text, and styles realizing `control`.
fn class_of(control: &Control) -> (&'static str, String, u32) {
    match control {
        Control::Checkbox { label, .. } | Control::Toggle { label, .. } => {
            // On several lines where layout gave it several, as measured
            // (`IntrinsicMeasurer::measure_control`).
            ("BUTTON", literal(label), style(BS_CHECKBOX | BS_MULTILINE))
        }
        Control::Radio { label, .. } => {
            ("BUTTON", literal(label), style(BS_RADIOBUTTON | BS_MULTILINE))
        }
        Control::Slider { .. } => ("msctls_trackbar32", String::new(), TBS_HORZ | TBS_NOTICKS),
        Control::Progress { percent } => (
            "msctls_progress32",
            String::new(),
            if percent.is_some() { PBS_SMOOTH } else { PBS_MARQUEE },
        ),
        Control::Select { .. } => ("COMBOBOX", String::new(), style(CBS_DROPDOWNLIST) | WS_VSCROLL),
        Control::ListBox { .. } => (
            "LISTBOX",
            String::new(),
            style(LBS_NOTIFY) | style(LBS_NOINTEGRALHEIGHT) | WS_VSCROLL | WS_BORDER,
        ),
        Control::DatePicker { .. } => ("SysDateTimePick32", String::new(), 0),
        Control::Spinner { value, .. } => {
            ("EDIT", value.to_string(), WS_BORDER | style(ES_NUMBER) | style(ES_LEFT))
        }
        Control::Separator => ("STATIC", String::new(), SS_ETCHEDHORZ),
        Control::Link { text } => ("SysLink", format!("<a>{}</a>", escape_link(text)), 0),
        Control::MultilineText { value } => (
            "EDIT",
            edit_lines(value),
            WS_BORDER
                | WS_VSCROLL
                | style(ES_MULTILINE)
                | style(ES_AUTOVSCROLL)
                | style(ES_WANTRETURN),
        ),
        // Images are drawn by this crate's canvas (see `create`); this arm
        // is never reached for them.
        _ => ("STATIC", String::new(), 0),
    }
}

/// `text` with `\n` between its lines, the one line break an application
/// sees, whatever wrote it: what is typed into an `EDIT` has `\r\n`, and what
/// is pasted or comes from an accessibility client may have any.
pub(crate) fn application_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `text` with `\r\n` between its lines, the one line break an `EDIT` shows.
fn edit_lines(text: &str) -> String {
    application_lines(text).replace('\n', "\r\n")
}

/// Whether the field `hwnd` of several lines shows `text`.
pub(crate) fn shows_lines(hwnd: HWND, text: &str) -> bool {
    window_text(hwnd) == edit_lines(text)
}

/// What the field `hwnd` of several lines holds, as the application has it,
/// after something was written into it. A pasted line break that the field
/// does not show becomes one it does, with the caret where it was; that
/// empties the field's undo buffer, so nothing is written otherwise.
pub(crate) fn written_lines(hwnd: HWND) -> String {
    let shown = window_text(hwnd);
    let right = edit_lines(&shown);
    if right != shown {
        let units: Vec<_> = shown.encode_utf16().collect();
        let place = |at: u32| {
            let before = usize::try_from(at).ok().and_then(|at| units.get(..at)).unwrap_or(&units);
            edit_lines(&String::from_utf16_lossy(before)).encode_utf16().count()
        };
        let (mut start, mut end) = (0_u32, 0_u32);
        send(hwnd, EM_GETSEL, (&raw mut start) as usize, (&raw mut end) as isize);
        crate::native::context::quietly(|| write_text(hwnd, &right));
        let end = isize::try_from(place(end)).unwrap_or(isize::MAX);
        send(hwnd, EM_SETSEL, place(start), end);
        send(hwnd, EM_SCROLLCARET, 0, 0);
    }
    application_lines(&shown)
}

/// Lifts the limit of the field `hwnd` to the most that Windows' `EDIT` takes,
/// which is no fewer than 0x7FFFFFFE characters. It comes with one for what a
/// person types or pastes (32,767 characters by its documentation, and 30,000
/// were counted), and drops the rest without a word. What a program writes has
/// none.
pub(crate) fn take_text_of_any_length(hwnd: HWND) {
    send(hwnd, EM_SETLIMITTEXT, 0, 0);
}

fn write_text(hwnd: HWND, text: &str) {
    let text = wide(text);
    // SAFETY: a live window; NUL-terminated text alive for the call.
    unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
}

/// `text` where `&` underlines the next letter, showing each `&`.
fn literal(text: &str) -> String {
    text.replace('&', "&&")
}

/// A link's text with what `SysLink` would read as markup shown instead. It
/// has no entities (`&lt;` is shown as it is written), so a tag in the text
/// is broken by a character of no width.
fn escape_link(text: &str) -> String {
    let mut shown = literal(text);
    for tag in ["/", "a", "A"] {
        shown = shown.replace(&format!("<{tag}"), &format!("<\u{200b}{tag}"));
    }
    shown
}

/// The draw list showing an image at its natural size.
#[must_use]
pub(crate) fn image_draw_list(control: &Control) -> DrawList {
    match control {
        Control::Image { image } => {
            #[allow(
                clippy::cast_precision_loss,
                reason = "image sizes are far below f32's exact range"
            )]
            let rect = RectF::new(0.0, 0.0, image.width() as f32, image.height() as f32);
            DrawList::new().image(image.clone(), rect)
        }
        _ => DrawList::new(),
    }
}

/// Creates the window (and, for a spinner, its up-down companion) for
/// `control` under `parent`. Returns `(window, companion)`, or `None` when
/// creation failed. Images are created by the caller, as canvases.
pub(crate) fn create(control: &Control, parent: HWND) -> Option<(HWND, Option<HWND>)> {
    ensure_classes();
    let (class, mut text, extra) = class_of(control);
    if class == "EDIT" {
        // Written by `show`: what an `EDIT` is created with stays the
        // window's caption, whatever it holds later (`controls`).
        text.clear();
    }
    let hwnd = match (create_window(class, &text, extra, parent), control) {
        (Some(hwnd), _) => hwnd,
        (None, Control::Link { text }) => {
            create_window("STATIC", text, SS_NOTIFY | SS_NOPREFIX, parent)?
        }
        (None, _) => return None,
    };
    if class == "EDIT" {
        take_text_of_any_length(hwnd);
    }
    let companion = if let Control::Spinner { .. } = control {
        let updown = create_window(
            "msctls_updown32",
            "",
            UDS_SETBUDDYINT | UDS_ALIGNRIGHT | UDS_ARROWKEYS | UDS_NOTHOUSANDS,
            parent,
        );
        if let Some(updown) = updown {
            // Shown and enabled as it was just created; the renderer has it
            // follow its field next (`Renderer::apply_node`).
            send(updown, UDM_SETBUDDY, hwnd as usize, 0);
        }
        updown
    } else {
        None
    };
    if let Control::Radio { .. } = control {
        // Windows' radio button says it was clicked whenever it gets the
        // keyboard: with Tab, or before the click of an accessibility
        // client, which was then two.
        send(hwnd, BM_SETDONTCLICK, 1, 0);
    }
    show(hwnd, companion, control);
    Some((hwnd, companion))
}

fn create_window(class: &str, text: &str, extra: u32, parent: HWND) -> Option<HWND> {
    let class = wide(class);
    let text = wide(text);
    // SAFETY: NUL-terminated class and text; `parent` is a live window of
    // this thread; a null `lpParam` is read by none of these classes.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | extra,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            module_instance(),
            null(),
        )
    };
    (!hwnd.is_null()).then_some(hwnd)
}

thread_local! {
    /// The control each window last showed, so an unchanged one is not
    /// touched (and a list is not rebuilt, losing its scroll position).
    static SHOWN: RefCell<HashMap<isize, Control>> = RefCell::new(HashMap::new());
    /// The field of [`while_typing`], or 0.
    static TYPING: Cell<isize> = const { Cell::new(0) };
}

/// Forgets what `hwnd` showed — called when it is destroyed.
pub(crate) fn forget(hwnd: HWND) {
    SHOWN.with(|shown| shown.borrow_mut().remove(&(hwnd as isize)));
}

/// Whether what `hwnd` showed is still kept.
#[cfg(test)]
pub(crate) fn remembers(hwnd: HWND) -> bool {
    SHOWN.with(|shown| shown.borrow().contains_key(&(hwnd as isize)))
}

/// Whether a person has typed into `hwnd`, an `EDIT`, since a program last
/// wrote there, as the arrows of a number field do. Windows keeps the mark.
pub(crate) fn half_typed(hwnd: HWND) -> bool {
    send(hwnd, EM_GETMODIFY, 0, 0) != 0
}

/// The number `text` says, or the end of the range of `i64` it is past.
pub(crate) fn number(text: &str) -> Option<i64> {
    let text = text.trim();
    text.parse().ok().or_else(|| {
        let digits = text.trim_start_matches(['-', '+']);
        let long = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        long.then_some(if text.starts_with('-') { i64::MIN } else { i64::MAX })
    })
}

/// Runs `tell`, which tells the component a number a person is still typing
/// into `hwnd`: what it answers is not written over what they typed.
pub(crate) fn while_typing<R>(hwnd: HWND, tell: impl FnOnce() -> R) -> R {
    struct Before(isize);
    impl Drop for Before {
        fn drop(&mut self) {
            TYPING.with(|typing| typing.set(self.0));
        }
    }
    let _before = Before(TYPING.with(|typing| typing.replace(hwnd as isize)));
    tell()
}

fn window_style(hwnd: HWND) -> isize {
    // SAFETY: a live window of this thread and a documented index.
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) }
}

/// Lets a person type letters and signs into the number field `hwnd`, or
/// digits alone: only where no number has a sign.
fn digits_alone(hwnd: HWND, alone: bool) {
    let style = window_style(hwnd);
    let digits = ES_NUMBER as isize;
    let next = if alone { style | digits } else { style & !digits };
    if next != style {
        // SAFETY: as in `window_style`; the previous one is returned.
        informational(unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, next) });
    }
}

/// [`sync`], for a window whose state is not known: a new one, whose handle
/// may have been another's (review B9), or one the person changed.
pub(crate) fn show(hwnd: HWND, companion: Option<HWND>, control: &Control) {
    forget(hwnd);
    sync(hwnd, companion, control);
}

/// Makes a control realized as `tag`, whose node is gone, show nothing of
/// it: no text, choice, value or limits.
pub(crate) fn blank(hwnd: HWND, companion: Option<HWND>, tag: &str) {
    let label = String::new();
    let nothing = match tag {
        "check" => Control::Checkbox { label, checked: false },
        "radio" => Control::Radio { label, selected: false },
        "trackbar" => Control::Slider { value: 0, min: 0, max: 100 },
        "progress" => Control::Progress { percent: Some(0) },
        "combobox" => Control::Select { options: Vec::new(), selected: None },
        "listbox" => Control::ListBox { items: Vec::new(), selected: None },
        // It has no way to show no date.
        "datetime" => match CalendarDate::new(2000, 1, 1) {
            Some(date) => Control::DatePicker { date },
            None => return,
        },
        "spinner" => Control::Spinner { value: 0, min: 0, max: 0 },
        // Not empty, by which `sync` tells which class it writes to.
        "link" => Control::Link { text: " ".to_owned() },
        "multiline" => Control::MultilineText { value: label },
        // An image is a canvas; the others have nothing of their node's.
        _ => return,
    };
    show(hwnd, companion, &nothing);
    forget(hwnd);
}

/// Makes a spinner's arrows work, and be there, when its field does and is:
/// the node's state is set on the field alone (review B8). They also stop
/// at a value they cannot count from (`sync`), and in a field that is read
/// only.
pub(crate) fn follow(hwnd: HWND, companion: HWND, control: Option<&Control>) {
    let counts = match control {
        Some(Control::Spinner { value, .. }) => i32::try_from(*value).is_ok(),
        _ => true,
    } && !read_only(hwnd);
    // SAFETY: a live window of this thread.
    let enabled = unsafe { IsWindowEnabled(hwnd) } != 0;
    super::realization::set_enabled(companion, counts && enabled);
    super::realization::set_visible(companion, super::realization::is_shown(hwnd));
}

/// Whether `hwnd`, an `EDIT`, lets a person read, select and copy its text
/// and not change it.
pub(crate) fn read_only(hwnd: HWND) -> bool {
    window_style(hwnd) & ES_READONLY as isize != 0
}

/// Makes `hwnd`, an `EDIT`, [`read_only`], or not.
pub(crate) fn set_read_only(hwnd: HWND, now: bool) {
    if read_only(hwnd) != now {
        let set = send(hwnd, EM_SETREADONLY, usize::from(now), 0) != 0;
        best_effort(set, "EM_SETREADONLY", "a person can type into a field that is read only");
        if now {
            // Half a number that stands there goes: nobody can end it.
            forget(hwnd);
        }
    }
}

pub(crate) fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: `hwnd` is a window of this thread; every message sent
    // through here takes plain values, or a pointer valid for the call.
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation, reason = "wParam/lParam packing")]
fn signed(value: i64) -> isize {
    value as isize
}

fn set_items(hwnd: HWND, reset: u32, add: u32, items: &[String]) {
    send(hwnd, reset, 0, 0);
    for item in items {
        let text = wide(item);
        send(hwnd, add, 0, text.as_ptr() as isize);
    }
}

/// Whether not one entry of the list box `hwnd` fits into it, as before its
/// first layout. What is chosen in one then, Windows scrolls past, out of
/// sight.
pub(crate) fn shows_no_entry(hwnd: HWND) -> bool {
    let entry = send(hwnd, LB_GETITEMHEIGHT, 0, 0);
    client_rect(hwnd)
        .is_some_and(|rect| isize::try_from(rect.bottom).is_ok_and(|height| height < entry))
}

/// Scrolls the list box `hwnd` to what is chosen in it, or to its top.
pub(crate) fn show_chosen(hwnd: HWND) {
    let chosen = send(hwnd, LB_GETCURSEL, 0, 0);
    crate::native::context::quietly(|| {
        send(hwnd, LB_SETTOPINDEX, 0, 0);
        if let Ok(chosen) = usize::try_from(chosen) {
            send(hwnd, LB_SETCURSEL, chosen, 0);
        }
    });
}

/// `date` as a date picker takes it, or `None` before 1601, where Windows'
/// calendar starts: it can show no such day.
pub(crate) fn system_time(date: CalendarDate) -> Option<SYSTEMTIME> {
    let year = u16::try_from(date.year()).ok().filter(|year| *year >= 1601)?;
    Some(SYSTEMTIME {
        wYear: year,
        wMonth: u16::from(date.month()),
        wDay: u16::from(date.day()),
        ..SYSTEMTIME::default()
    })
}

/// Makes the window show `control`. Idempotent: an unchanged control is
/// not touched.
pub(crate) fn sync(hwnd: HWND, companion: Option<HWND>, control: &Control) {
    // The framework's own write: what the control sends about it is muted
    // (`native::context::quietly`), never reported as the person's edit.
    crate::native::context::quietly(|| sync_loudly(hwnd, companion, control));
}

fn sync_loudly(hwnd: HWND, companion: Option<HWND>, control: &Control) {
    let previous = SHOWN.with(|shown| shown.borrow_mut().insert(hwnd as isize, control.clone()));
    if previous.as_ref() == Some(control) {
        return;
    }
    let caption = |text: &str| {
        if window_text(hwnd) != text {
            write_text(hwnd, text);
        }
    };
    match control {
        Control::Checkbox { label, checked: on } | Control::Toggle { label, on } => {
            caption(&literal(label));
            send(hwnd, BM_SETCHECK, usize::from(*on), 0);
        }
        Control::Radio { label, selected } => {
            caption(&literal(label));
            send(hwnd, BM_SETCHECK, usize::from(*selected), 0);
        }
        Control::Slider { value, min, max } => {
            let track = Track::new(*min, *max);
            send(hwnd, TBM_SETRANGEMIN, 0, track.position(*min));
            send(hwnd, TBM_SETRANGEMAX, 0, track.position(*max));
            send(hwnd, TBM_SETPOS, 1, track.position(*value));
        }
        Control::Progress { percent: Some(percent) } => {
            send(hwnd, PBM_SETPOS, usize::from(*percent), 0);
        }
        Control::Progress { percent: None } => {
            send(hwnd, PBM_SETMARQUEE, 1, 30);
        }
        Control::Select { options, selected } => {
            if !matches!(&previous, Some(Control::Select { options: before, .. }) if before == options)
            {
                set_items(hwnd, CB_RESETCONTENT, CB_ADDSTRING, options);
            }
            send(hwnd, CB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
        }
        Control::ListBox { items, selected } => {
            if !matches!(&previous, Some(Control::ListBox { items: before, .. }) if before == items)
            {
                set_items(hwnd, LB_RESETCONTENT, LB_ADDSTRING, items);
            }
            send(hwnd, LB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
        }
        Control::DatePicker { date } => {
            let shown = system_time(*date).is_some_and(|time| {
                send(hwnd, DTM_SETSYSTEMTIME, GDT_VALID as usize, (&raw const time) as isize) != 0
            });
            best_effort(shown, "DTM_SETSYSTEMTIME", "the date picker shows another date");
        }
        Control::Spinner { value, min, max } => {
            if let Some(updown) = companion {
                // The arrows count in 32 bits. They stop at that range's
                // ends, and from a value past it, where a click would jump
                // back, they do nothing (`follow` disables them): the field
                // still takes any value.
                let clamp = |value: i64| {
                    i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
                };
                let (low, high) =
                    if i32::try_from(*value).is_ok() { (clamp(*min), clamp(*max)) } else { (0, 0) };
                #[allow(
                    clippy::cast_sign_loss,
                    reason = "wParam carries the signed minimum's bits"
                )]
                send(updown, UDM_SETRANGE32, low as usize, high as isize);
            }
            digits_alone(hwnd, *min >= 0);
            // What a person is typing stays until they are done
            // (`message_loop::number_typed`), or the component itself comes
            // to another number.
            let same = match &previous {
                Some(Control::Spinner { value: before, .. }) => before == value,
                _ => false,
            };
            let answered = TYPING.with(Cell::get) == hwnd as isize;
            let typing = previous.is_some() && half_typed(hwnd);
            if !typing || !(same || answered || number(&window_text(hwnd)) == Some(*value)) {
                caption(&value.to_string());
            }
        }
        Control::Link { text } => {
            if window_text(hwnd).contains("<a>") || window_text(hwnd).is_empty() {
                caption(&format!("<a>{}</a>", escape_link(text)));
            } else {
                caption(text);
            }
        }
        Control::MultilineText { value } => caption(&edit_lines(value)),
        _ => {}
    }
}

/// Re-attaches a spinner's up-down to its field after the field moved, so
/// the arrows follow it. The message shows the arrows, also a hidden
/// spinner's, so their state is set again.
pub(crate) fn realign(hwnd: HWND, companion: HWND) {
    send(companion, UDM_SETBUDDY, hwnd as usize, 0);
    let control = SHOWN.with(|shown| shown.borrow().get(&(hwnd as isize)).cloned());
    follow(hwnd, companion, control.as_ref());
}

/// Whether a check box or radio button shows checked.
#[must_use]
pub(crate) fn is_checked(hwnd: HWND) -> bool {
    send(hwnd, BM_GETCHECK, 0, 0) == 1
}

/// The value a trackbar's thumb is at.
#[must_use]
pub(crate) fn slider_value(hwnd: HWND) -> i64 {
    let position = i64::try_from(send(hwnd, TBM_GETPOS, 0, 0)).unwrap_or(0);
    let shown = SHOWN.with(|shown| shown.borrow().get(&(hwnd as isize)).cloned());
    match shown {
        Some(Control::Slider { min, max, .. }) => Track::new(min, max).value(position),
        _ => position,
    }
}

/// How a slider's values lie on a trackbar, which counts in 32 bits
/// (L6-F29): each on its own position where they fit, otherwise on
/// [`Track::STEPS`] of them.
#[derive(Clone, Copy)]
struct Track {
    min: i64,
    max: i64,
    /// Whether positions are the values themselves.
    exact: bool,
}

impl Track {
    /// Finer than any screen's track is long.
    const STEPS: i64 = 10_000;

    fn new(min: i64, max: i64) -> Self {
        // The trackbar subtracts the two in 32 bits as well.
        let fits = |value| i32::try_from(value).is_ok();
        let exact = fits(min) && fits(max) && max.checked_sub(min).is_some_and(fits);
        Self { min, max, exact }
    }

    fn position(self, value: i64) -> isize {
        if self.exact {
            return signed(value.clamp(self.min, self.max.max(self.min)));
        }
        let span = i128::from(self.max) - i128::from(self.min);
        let along = i128::from(value) - i128::from(self.min);
        let steps = if span > 0 { along * i128::from(Self::STEPS) / span } else { 0 };
        isize::try_from(steps.clamp(0, i128::from(Self::STEPS))).unwrap_or(0)
    }

    fn value(self, position: i64) -> i64 {
        if self.exact {
            return position;
        }
        let span = i128::from(self.max) - i128::from(self.min);
        let along = i128::from(position) * span / i128::from(Self::STEPS);
        i64::try_from(i128::from(self.min) + along).unwrap_or(self.max)
    }
}

/// A combo or list box's selection.
#[must_use]
pub(crate) fn selection(hwnd: HWND, list: bool) -> Option<usize> {
    usize::try_from(send(hwnd, if list { LB_GETCURSEL } else { CB_GETCURSEL }, 0, 0)).ok()
}

/// A date picker's date.
#[must_use]
pub(crate) fn date(hwnd: HWND) -> Option<CalendarDate> {
    let mut time = SYSTEMTIME::default();
    let valid = send(hwnd, DTM_GETSYSTEMTIME, 0, (&raw mut time) as isize) == 0;
    if !valid {
        return None;
    }
    CalendarDate::new(
        i32::from(time.wYear),
        u8::try_from(time.wMonth).ok()?,
        u8::try_from(time.wDay).ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // A2 (U38): layout gives a long label several lines, which a button draws
    // only when it is told to.
    #[test]
    fn a_control_whose_text_wraps_is_drawn_on_several_lines() {
        let label = String::from("Remember");
        for control in [
            Control::Checkbox { label: label.clone(), checked: false },
            Control::Radio { label: label.clone(), selected: false },
            Control::Toggle { label, on: false },
        ] {
            assert!(control.wrapping_text().is_some());
            assert_ne!(class_of(&control).2 & style(BS_MULTILINE), 0, "{control:?}");
        }
    }

    // U51k review: a day before Windows' calendar was sent as one of 1601.
    #[test]
    fn a_date_before_windows_calendar_is_none_of_its_dates() {
        let time = |year, month, day| system_time(CalendarDate::new(year, month, day).unwrap());
        assert!(time(1600, 12, 31).is_none());
        let first = time(1601, 1, 1).expect("its first day");
        assert_eq!((first.wYear, first.wMonth, first.wDay), (1601, 1, 1));
        assert!(time(9999, 12, 31).is_some());
    }

    // L6-F29: `i64` bounds were cut to the trackbar's 32 bits.
    #[test]
    fn a_slider_spans_its_whole_range_whatever_its_size() {
        let small = Track::new(-5, 40);
        assert_eq!((small.position(-5), small.position(7), small.value(7)), (-5, 7, 7));
        for (min, max) in
            [(0, 10_000_000_000), (i64::from(i32::MIN), i64::from(i32::MAX)), (i64::MIN, i64::MAX)]
        {
            let track = Track::new(min, max);
            assert_eq!(track.position(min), 0);
            assert_eq!(track.position(max), 10_000);
            assert_eq!((track.value(0), track.value(10_000)), (min, max));
            let middle = track.position(min / 2 + max / 2);
            assert!((4_999..=5_001).contains(&middle), "{min}..{max}: {middle}");
        }
        assert_eq!(Track::new(i64::MAX, i64::MIN).position(0), 0, "an empty range");
    }

    // Review B9: a window with a handle another had, and the same content,
    // was taken to show it already.
    #[test]
    fn a_window_whose_state_is_not_known_is_written_whatever_is_remembered() {
        let parent = crate::native::test_support::TestWindow::new();
        let control = Control::Checkbox { label: "On".into(), checked: true };
        let (hwnd, _) = create(&control, parent.hwnd).expect("a check box");
        // As if this were another window than the one remembered.
        send(hwnd, BM_SETCHECK, 0, 0);
        sync(hwnd, None, &control);
        assert!(!is_checked(hwnd), "it is remembered as showing this");
        show(hwnd, None, &control);
        assert!(is_checked(hwnd));
    }

    // L6-F29, L6-F75.
    #[test]
    fn a_link_shows_the_text_it_was_given() {
        assert_eq!(escape_link("Terms & Privacy"), "Terms && Privacy");
        assert_eq!(escape_link("a < b"), "a < b");
        assert!(!escape_link("x</a><a href=\"y\">").contains("</a>"));
        assert!(!escape_link("x</a><A href=\"y\">").contains("<A"));
    }
}
