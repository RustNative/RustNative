//! Surfaces beyond the main window (`PLAN.md` Milestone 57): the tray
//! icon and its menu (`Shell_NotifyIconW`), its notifications (`NIF_INFO`,
//! which Windows 10 and 11 show as toasts), the jump list
//! (`ICustomDestinationList`), and taskbar progress (`ITaskbarList3`).
//!
//! What the application asks through `rustnative_core::surfaces::Surfaces`
//! is applied after each change it makes; the tray icon belongs to the
//! primary window, whose `WNDPROC` receives the icon's callback message
//! and turns it into `Event::SurfaceAction`.

use rustnative_core::capability::SurfaceKind;
use rustnative_core::surfaces::{ACTIVATE, JumpTask, NOTIFICATION, SurfaceCommand, TrayMenuItem};
use rustnative_core::{Event, WindowId};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::Common::IObjectCollection;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
    ITaskbarList3, ShellLink, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList,
};
use windows_core::{HSTRING, Interface, PCWSTR};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{
    NIF_MESSAGE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT,
    NINF_KEY, NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, IDI_APPLICATION, MSGFLT_ALLOW, RegisterWindowMessageW,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
    WM_CONTEXTMENU,
};

use super::context::with_runtime;
use super::runtime::Runtime;
use super::util::wide;
use super::win32::{best_effort, ignored_by_contract};
use crate::services::notifications::{icon, set_face, set_message, tell};

/// The icon chosen with the keyboard (`NIN_KEYSELECT` in `shellapi.h`).
pub(crate) const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

/// The tray icon's callback message to the primary window.
pub(crate) const WM_FRAMEWORK_TRAY: u32 = WM_APP + 8;

/// The icon's id within the window.
const TRAY_ID: u32 = 1;

/// `PKEY_Title` (`System.Title`): a jump-list task's label.
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows_core::GUID::from_u128(0xf29f_85e0_4ff9_1068_ab91_0800_2b27_b3d9),
    pid: 2,
};

/// The tray icon the application asked for, on the primary window's runtime.
#[derive(Debug, Default)]
pub(crate) struct Tray {
    /// Its tooltip and menu; `None` while no icon is asked for.
    icon: Option<(String, Vec<TrayMenuItem>)>,
}

impl Tray {
    /// Whether the application has an icon.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> bool {
        self.icon.is_some()
    }
}

/// The message Explorer broadcasts once its taskbar exists: at its first
/// start, and after it crashed or was restarted, when every icon is gone.
pub(crate) fn taskbar_created() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name = wide("TaskbarCreated");
        // SAFETY: a NUL-terminated name.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

fn show_tray(runtime: &mut Runtime, tooltip: String, menu: Vec<TrayMenuItem>) {
    let window = runtime.window;
    if runtime.tray.icon.is_none() {
        // Explorer does not run elevated, so an elevated application must
        // let its broadcast in.
        // SAFETY: this runtime's live window; no pointers but a null one.
        let allowed = unsafe {
            ChangeWindowMessageFilterEx(
                window,
                taskbar_created(),
                MSGFLT_ALLOW,
                std::ptr::null_mut(),
            )
        } != 0;
        best_effort(allowed, "ChangeWindowMessageFilterEx", "no icon after Explorer restarts");
    }
    runtime.tray.icon = Some((tooltip, menu));
    place_tray(runtime);
}

/// Puts the icon the application asked for in the notification area:
/// updates the one that is there, or adds it. An icon that cannot be added
/// now (no taskbar yet) is added when Explorer says it has one
/// ([`taskbar_created`], `L6-F71`).
pub(crate) fn place_tray(runtime: &Runtime) {
    let Some((tooltip, _)) = &runtime.tray.icon else { return };
    let mut data = icon(runtime.window, TRAY_ID);
    data.uFlags = NIF_MESSAGE;
    data.uCallbackMessage = WM_FRAMEWORK_TRAY;
    set_face(&mut data, IDI_APPLICATION, tooltip);
    if !tell(NIM_MODIFY, &data) && tell(NIM_ADD, &data) {
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        best_effort(
            tell(NIM_SETVERSION, &data),
            "Shell_NotifyIconW(NIM_SETVERSION)",
            "the icon does not answer the keyboard",
        );
    }
}

fn hide_tray(runtime: &mut Runtime) {
    if runtime.tray.icon.take().is_some() {
        // Refused only when the icon is gone already, with Explorer.
        ignored_by_contract(tell(NIM_DELETE, &icon(runtime.window, TRAY_ID)));
    }
}

fn notify(runtime: &mut Runtime, title: &str, body: &str) {
    if runtime.tray.icon.is_none() {
        show_tray(runtime, title.to_owned(), Vec::new());
    }
    let mut data = icon(runtime.window, TRAY_ID);
    set_message(&mut data, title, body);
    best_effort(
        tell(NIM_MODIFY, &data),
        "Shell_NotifyIconW(NIM_MODIFY)",
        "the notification is not shown",
    );
}

/// Replaces the jump list's tasks.
pub(crate) fn set_jump_list(tasks: &[JumpTask]) -> windows_core::Result<()> {
    let exe = std::env::current_exe().map_err(|error| {
        windows_core::Error::new(windows_core::HRESULT(-2_147_467_259), error.to_string())
    })?;
    let exe = HSTRING::from(exe.to_string_lossy().as_ref());
    // SAFETY: COM is initialized on this (the UI) thread by the backend;
    // every interface below is owned and released on drop.
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        let mut slots = 0u32;
        let _removed: windows::Win32::UI::Shell::Common::IObjectArray =
            list.BeginList(&raw mut slots)?;
        let collection: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        for task in tasks {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(PCWSTR(exe.as_ptr()))?;
            let arguments = HSTRING::from(task.arguments.as_str());
            link.SetArguments(PCWSTR(arguments.as_ptr()))?;
            let store: IPropertyStore = link.cast()?;
            let title = PROPVARIANT::from(task.label.as_str());
            let key = PKEY_TITLE;
            store.SetValue(&raw const key, &raw const title)?;
            store.Commit()?;
            collection.AddObject(&link)?;
        }
        // An empty list is committed without tasks: `AddUserTasks` refuses
        // an empty collection.
        if !tasks.is_empty() {
            list.AddUserTasks(
                &collection.cast::<windows::Win32::UI::Shell::Common::IObjectArray>()?,
            )?;
        }
        list.CommitList()
    }
}

/// Shows (0–1) or removes progress on `hwnd`'s taskbar button.
pub(crate) fn set_progress(hwnd: HWND, progress: Option<f32>) -> windows_core::Result<()> {
    let hwnd = windows::Win32::Foundation::HWND(hwnd);
    // SAFETY: as in `set_jump_list`; `hwnd` is a live top-level window.
    unsafe {
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        match progress {
            Some(value) => {
                // Hundredths: the precision a taskbar button can show.
                let done = (value.clamp(0.0, 1.0) * 100.0).round();
                taskbar.SetProgressState(hwnd, TBPF_NORMAL)?;
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "0–100 after the clamp"
                )]
                taskbar.SetProgressValue(hwnd, done as u64, 100)
            }
            None => taskbar.SetProgressState(hwnd, TBPF_NOPROGRESS),
        }
    }
}

/// Applies what the application asked of its surfaces since the last call.
pub(crate) fn apply(runtime: &mut Runtime) {
    if runtime.window_id != WindowId::PRIMARY {
        return;
    }
    let commands = runtime.with_application(|application| application.services().surfaces().take());
    for command in commands {
        match command {
            SurfaceCommand::ShowTray { tooltip, menu } => show_tray(runtime, tooltip, menu),
            SurfaceCommand::HideTray => hide_tray(runtime),
            // Surface commands have no reply channel.
            SurfaceCommand::JumpList(tasks) => best_effort(
                set_jump_list(&tasks).is_ok(),
                "ICustomDestinationList",
                "the jump list stays as it was",
            ),
            SurfaceCommand::Progress(progress) => best_effort(
                set_progress(runtime.window, progress).is_ok(),
                "ITaskbarList3",
                "the taskbar button stays as it was",
            ),
            // A balloon has no buttons: a notification with actions shows as
            // a plain one, and its click still arrives as `NOTIFICATION`.
            SurfaceCommand::Notify { title, body }
            | SurfaceCommand::NotifyWithActions { title, body, .. } => {
                notify(runtime, &title, &body);
            }
            _ => {}
        }
    }
}

/// The action for the tray icon's callback `event` (version 4: the event is
/// the low word of `lParam`) on `hwnd`, showing the menu when it asks for it.
///
/// The menu is a modal loop, so it runs with the runtime released: the
/// items are read, the borrow ends, the person chooses, and the choice is
/// dispatched under a new borrow (see `native::context` on why nothing may
/// run a modal loop while holding the runtime).
pub(crate) fn tray_callback(hwnd: HWND, event: u32) {
    let action = match event {
        // Chosen, with the mouse or the keyboard. A click also sends the
        // button messages, which say nothing more.
        NIN_SELECT | NIN_KEYSELECT => Some(ACTIVATE.to_owned()),
        NIN_BALLOONUSERCLICK => Some(NOTIFICATION.to_owned()),
        WM_CONTEXTMENU => with_runtime(hwnd, |runtime| runtime.tray.icon.clone())
            .flatten()
            .and_then(|(_, menu)| choose_from_menu(hwnd, &menu)),
        _ => None,
    };
    if let Some(action) = action {
        with_runtime(hwnd, |runtime| dispatch_action(runtime, action));
    }
}

/// Delivers a tray action as `Event::SurfaceAction`.
pub(crate) fn dispatch_action(runtime: &mut Runtime, action: String) {
    let window = runtime.window_id;
    runtime.dispatch_or_quit(Event::SurfaceAction {
        window,
        surface: SurfaceKind::TrayExtra,
        action,
    });
}

fn choose_from_menu(window: HWND, items: &[TrayMenuItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let menu = super::menu::popup(items.iter().map(|item| item.label.as_str())).ok()?;
    let point = super::util::cursor_position().unwrap_or_default();
    // SAFETY: the window is made foreground so the menu
    // closes when the person clicks elsewhere (documented requirement).
    let chosen = unsafe {
        SetForegroundWindow(window);
        TrackPopupMenu(
            menu.handle(),
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            window,
            std::ptr::null(),
        )
    };
    let index = usize::try_from(chosen).ok()?.checked_sub(1)?;
    items.get(index).map(|item| item.id.clone())
}

/// Removes the icon when the window goes.
pub(crate) fn teardown(runtime: &mut Runtime) {
    hide_tray(runtime);
}
