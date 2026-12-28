//! Clipboard *events*: the person's copy/cut/paste shortcuts on the focused
//! node, and system-wide clipboard-change notifications.
//!
//! (Reading and writing the clipboard is a service —
//! `services::clipboard` — not input; this module only uses its synchronous
//! reader to attach the pasted text to a paste event.)
//!
//! What is pasted is read by a thread of its own: the clipboard waits for the
//! process that has it open, and for the one that wrote it to make the text,
//! as long as those take. The window's thread waits [`AT_ONCE`] and then goes
//! on; the paste is told when its text is there, in the order asked for, or
//! as failed after [`READ_LIMIT`]. The pastes of all windows read one after
//! another: to one, another that has the clipboard open is a holder like any.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::Duration;

use rustnative_core::{ClipboardAction, Event, KeyCode, KeyModifiers, NodeId, ServiceError};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

use super::super::runtime::Runtime;
use super::super::util::post;
use super::super::win32::{best_effort, ignored_by_contract};
use super::focus::focused_node;
use super::keys::{ClipboardShortcut, clipboard_shortcut};

/// `WM_CLIPBOARDUPDATE`.
pub(crate) const WM_CLIPBOARDUPDATE: u32 = 0x031D;

/// Posted to a top-level window in response to `WM_CLIPBOARDUPDATE`.
///
/// `WM_CLIPBOARDUPDATE` is *sent*, and a message sent from another thread is
/// delivered whenever this thread next waits inside a Win32 call that
/// processes sent messages — including calls made while this window's
/// `Runtime` is borrowed mid-render. Re-posting it moves the actual dispatch
/// to an unnested turn of the message loop.
pub(crate) const WM_FRAMEWORK_CLIPBOARD_CHANGED: u32 = WM_APP + 3;

/// Posted to a top-level window when what one of its pastes waited for has
/// been read.
pub(crate) const WM_FRAMEWORK_PASTED: u32 = WM_APP + 10;

/// How long the key press waits for the text. A clipboard nobody holds gives
/// it in less, so what is typed next comes after it; more would be felt.
const AT_ONCE: Duration = Duration::from_millis(10);

/// After how long a paste has failed, as on Linux.
const READ_LIMIT: Duration = Duration::from_secs(5);

/// What reads the clipboard's text.
pub(crate) type Read = fn() -> Result<Option<String>, ServiceError>;

/// The pastes of one window that wait for their text, the oldest first.
#[derive(Debug)]
pub(crate) struct Pastes {
    pub(crate) waiting: VecDeque<(Option<NodeId>, mpsc::Receiver<ClipboardAction>)>,
    /// The clipboard's reader; a test's own, which opens no clipboard.
    pub(crate) read: Read,
    /// How long the key press waits for it ([`AT_ONCE`]).
    pub(crate) at_once: Duration,
}

impl Default for Pastes {
    fn default() -> Self {
        Self {
            waiting: VecDeque::new(),
            read: crate::services::clipboard::read_text_now,
            at_once: AT_ONCE,
        }
    }
}

/// Subscribes the window to clipboard-change notifications.
pub(crate) fn listen(runtime: &Runtime) {
    // SAFETY: `runtime.window` is this runtime's live top-level HWND.
    let listening = unsafe { AddClipboardFormatListener(runtime.window) } != 0;
    best_effort(listening, "AddClipboardFormatListener", "clipboard changes are not reported");
}

/// Unsubscribes; called from `WM_DESTROY`.
pub(crate) fn stop_listening(runtime: &Runtime) {
    // Refused when the window is gone already, and its listener with it: the
    // rest of `WM_DESTROY` is postponed when the runtime was held.
    // SAFETY: any window handle may be given.
    ignored_by_contract(unsafe { RemoveClipboardFormatListener(runtime.window) });
}

/// Reports a clipboard shortcut on the focused node, after the key press
/// itself has been delivered. Native text controls perform the operation
/// themselves; this is the notification (see `ClipboardAction`).
pub(crate) fn shortcut(runtime: &mut Runtime, key: KeyCode, modifiers: KeyModifiers) {
    let Some(shortcut) = clipboard_shortcut(key, modifiers) else {
        return;
    };
    let target = focused_node(runtime);
    let action = match shortcut {
        ClipboardShortcut::Copy => ClipboardAction::Copy,
        ClipboardShortcut::Cut => ClipboardAction::Cut,
        ClipboardShortcut::Paste => return paste(runtime, target),
    };
    runtime.dispatch_or_quit(Event::Clipboard { target, action });
}

/// Has the clipboard read for `target`.
fn paste(runtime: &mut Runtime, target: Option<NodeId>) {
    let (tell, told) = mpsc::channel();
    let (window, read) = (runtime.window as isize, runtime.input.pastes.read);
    let reading =
        std::thread::Builder::new().name("rustnative-paste".to_owned()).spawn(move || {
            // Nobody listens any more where the window is gone.
            if tell.send(read_within(READ_LIMIT, read)).is_err() {
                return;
            }
            let posted = post(window as HWND, WM_FRAMEWORK_PASTED);
            best_effort(posted, "PostMessageW(pasted)", "the paste is told with the next one");
        });
    // Without a thread there is no answer, which says that the paste failed.
    drop(reading);
    let Pastes { waiting, at_once, .. } = &mut runtime.input.pastes;
    // One that waits is told first.
    if waiting.is_empty() {
        let action = match told.recv_timeout(*at_once) {
            Ok(action) => action,
            Err(mpsc::RecvTimeoutError::Disconnected) => ClipboardAction::PasteFailed,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                waiting.push_back((target, told));
                return;
            }
        };
        runtime.dispatch_or_quit(Event::Clipboard { target, action });
    } else {
        waiting.push_back((target, told));
    }
}

/// What the clipboard holds, if `read` says so within `limit`. A read that
/// takes longer goes on by itself: nothing ends one from outside. The wait
/// for the reads before it counts.
fn read_within(limit: Duration, read: Read) -> ClipboardAction {
    /// Held by the read whose turn it is, and never by a window's thread.
    static TURN: Mutex<()> = Mutex::new(());
    let (answer, answered) = mpsc::channel();
    let reading =
        std::thread::Builder::new().name("rustnative-clipboard".to_owned()).spawn(move || {
            let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            drop(answer.send(read()));
        });
    drop(reading);
    match answered.recv_timeout(limit) {
        Ok(Ok(text)) => ClipboardAction::Paste { text },
        Ok(Err(_)) | Err(_) => ClipboardAction::PasteFailed,
    }
}

/// [`WM_FRAMEWORK_PASTED`]: tells the pastes that have their text, up to the
/// first that still waits.
pub(crate) fn pasted(runtime: &mut Runtime) {
    while let Some((target, told)) = runtime.input.pastes.waiting.pop_front() {
        let action = match told.try_recv() {
            Ok(action) => action,
            Err(mpsc::TryRecvError::Disconnected) => ClipboardAction::PasteFailed,
            Err(mpsc::TryRecvError::Empty) => {
                runtime.input.pastes.waiting.push_front((target, told));
                return;
            }
        };
        if !runtime.dispatch_or_quit(Event::Clipboard { target, action }) {
            return;
        }
    }
}

/// [`WM_FRAMEWORK_CLIPBOARD_CHANGED`].
pub(crate) fn changed(runtime: &mut Runtime) {
    let window = runtime.window_id;
    runtime.dispatch_or_quit(Event::ClipboardChanged { window });
}
