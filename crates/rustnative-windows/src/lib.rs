//! Windows platform backend.
//!
//! The backend owns native Win32 objects and reconciles them against the
//! platform-independent Rust UI tree. Containers are native child windows,
//! which makes the Rust tree hierarchy correspond to a real Win32 hierarchy.
//!
//! Module map (private modules; the public API is re-exported flat from
//! this crate root, listed below):
//! - `error`: the [`Error`] type `Platform::Error` resolves to, plus the
//!   [`NativeContext`]/[`Win32Category`] it carries.
//! - `platform`: [`WindowsPlatform`], the `Platform` trait implementation.
//! - `ffi`: tiny string/memory helpers shared across services and the
//!   native backend.
//! - `services`: clipboard, shell/system, file dialogs, and tray
//!   notifications — the non-window OS integrations.
//! - `native`: the Win32 window backend proper (tree reconciliation,
//!   layout, the message loop, and the window procedures).
//!
//! # Getting started
//!
//! ```no_run
//! use rustnative_core::{Application, Component, Event, Node, Platform, Size, Window};
//! use rustnative_windows::WindowsPlatform;
//!
//! # struct Greeter;
//! # impl Component for Greeter {
//! #     type Props = ();
//! #     type Message = ();
//! #     fn new((): Self::Props) -> Self { Self }
//! #     fn props(&self) -> &Self::Props { &() }
//! #     fn set_props(&mut self, (): Self::Props) {}
//! #     fn view(&self) -> Node { Node::label("greeting", "Hello") }
//! #     fn update(&mut self, _event: Event) {}
//! # }
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let mut application =
//!         Application::new(Greeter::new(()), Window::new("Greeter", Size::new(320, 200)));
//!
//!     // Blocks until the last window closes. A failure here carries the
//!     // window and node it concerns — see [`Error`] and [`NativeContext`].
//!     WindowsPlatform::new().run(&mut application)?;
//!     Ok(())
//! }
//! ```
//!
//! Register this backend's OS services so components can reach them through
//! the portable contracts in `rustnative_core::Services`:
//!
//! ```
//! use std::sync::Arc;
//!
//! use rustnative_core::Services;
//! # #[cfg(windows)]
//! use rustnative_windows::{WindowsClipboard, WindowsFileDialogs, WindowsSystem};
//!
//! # #[cfg(windows)]
//! let services = Services::default()
//!     .with_clipboard(Arc::new(WindowsClipboard))
//!     .with_file_dialogs(Arc::new(WindowsFileDialogs))
//!     .with_system(Arc::new(WindowsSystem::default()));
//! # #[cfg(windows)]
//! assert!(services.clipboard().is_some());
//! ```
//!
//! # Migration (2026-12, U51)
//!
//! For a UI Automation client (a screen reader, a test of an application's
//! windows):
//!
//! - A slider's and a spinner's `RangeValue` is the node's value, and a date
//!   picker's `Value` is an ISO date (`2026-01-02`); each can be set, which
//!   the component hears as a person's own change. They were a percentage of
//!   the slider's travel, no range at all, and the date as the locale writes
//!   it. A date in any other form, or before 1601, is refused.
//! - A spinner is two elements: its arrows are the `Spinner` with the
//!   `RangeValue`, and its field stays the system's `Edit`, with `Value` and
//!   `Text`. Both say what the node says: its name (also one from the node it
//!   is labelled by), description, automation id, required state and
//!   relationships.
//! - A text field, a multi-line one and a spinner's field offer `Text`, by
//!   character, word and line, as the system's `Edit` does (`CUIAutomation8`
//!   finds it; the older `CUIAutomation` never does). A masked one has no
//!   `Text`, and an empty name if it was given none.
//! - `IsEnabled` and `IsKeyboardFocusable` of a control this crate answers
//!   for come from the model and the windows above it, not from the system's
//!   proxy: a node behind an open modal dialog says it is disabled, and it
//!   refuses what a client does to it, as before.
//! - A choice a client makes in a list box or a combo box reaches the
//!   component as `SelectionChanged`; it changed the control alone. It is
//!   told once, also where the component keeps its old choice.
//! - A field, slider, spinner, progress bar, combo box or list that was given
//!   no name has none (`AccessibilityTree::name_of`); it was called after its
//!   value.
//! - A virtual element or container with the role `RadioButton` offers
//!   `SelectionItem`, as the system's own radio buttons do, and no longer
//!   `Toggle`. Its component still hears the action it declared, `Select` or
//!   `Toggle`.
//!
//! - While a modal dialog is open, nothing a client asks of a control behind
//!   it reaches the component, also where the system's own proxy answers the
//!   client: the control shows its value again. A list box, a tab bar and a
//!   radio button told the component.
//!
//! For everybody:
//!
//! - A radio button is chosen by a click, a key or a client, and no longer by
//!   the keyboard alone that reaches it (Tab, `SetFocus`), which chose it
//!   without a word from the person, and told the component twice when a
//!   client chose it.
//! - The radio buttons that one container holds are one stop for Tab, at the
//!   chosen one, and the arrow keys go from one to the next and choose it, as
//!   in any window of Windows. Tab stopped at each, and the arrows did
//!   nothing.
//! - Persisted state a store refused is saved again without an event, after
//!   3 to 4.5 s and then after ever longer pauses, up to 49.5 s: a
//!   `StateStore` of your own may be called with the same value more than
//!   once.
//! - A launch whose running instance does not answer shows a message box and
//!   returns `Error::InstanceNotAnswering`, and one whose running instance
//!   was started as administrator `Error::InstanceElevated`; both returned
//!   `Error::WindowsApi` and showed nothing.
//!
//! # Migration (2026-12, U42)
//!
//! - `SurfaceHandle` is `Clone` and no longer `Copy`: each one keeps the
//!   surface's window until it is dropped, so a render thread must drop the
//!   handle it holds when the surface goes away.
//! - `isolated::IsolatedWorker` runs in an `AppContainer`: the worker reads
//!   none of the person's files and reaches no network. Hand it its input
//!   through the channel (see that module).
//! - `isolated::Sandbox::memory` caps the worker and every process it starts
//!   together, where it was each process's own limit, and at most
//!   `IsolatedWorker::MAX_PROCESSES` of them run at once.
//! - Secure storage always takes a secret of `max_secret_bytes`. A longer
//!   one is refused with an error that says so when its sealed form does
//!   not fit, where Windows used to fail with an error of its own.
//! - An amount in a currency that is not the locale's own is written with
//!   its ISO code, not the locale's sign.
//! - A permission that cannot be read from the registry is an error, not
//!   `Granted`.
//! - `Capability::Storage` is advertised.
//! - A second launch hands its link to a running version of the same
//!   installation (`versions/<version>/`), not only to its own file.
//! - A virtual list's row whose property a mapper replaces starts from a
//!   control that shows nothing of an earlier row ([`MapperMode::Replace`]).
//! - `WinHttp` with pins refuses a host it cannot look up, such as an
//!   internationalized name not in its ASCII form
//!   (`rustnative_core::HostPins::NotPlain`).
//! - `update::Updater::stage` fails when the folder of the version it
//!   replaces has a file open, as the running version's has, and leaves that
//!   folder whole; it used to delete what it could of it first. Beside the
//!   versions, `versions/` can hold folders and files whose names start with a
//!   dot: updates in progress or interrupted, cleared by a later `stage`.
//! - A window whose component answers a close request with `keep_open` stays
//!   open, whatever asked for the close.
//!
//! # Migration (2026-12, U51)
//!
//! - `WindowsPlatform::with_app_id` returns a `Result`, as `AppIdentity::new`
//!   does: add `?`. It and `FileStateStore::for_app` take a reverse domain
//!   name (`com.example.notes`) and nothing else.
//!
//! # Migration (2026-12, U15b)
//!
//! - `register_mapper` takes the application's proof of its thread first:
//!   `register_mapper(application.ui_thread(), …)`, once the application is
//!   built. To register during the run, give a component a clone of the
//!   proof. A mapper registered on another thread used to be kept and never
//!   run; it no longer compiles.
//!
//! # Documentation coverage
//!
//! Every public item — fields and enum variants included — carries a doc
//! comment, enforced by `#![deny(missing_docs)]` below. `rustnative-core` has
//! had this since the standards audit's P2.23 pass; this crate did not, even
//! though its public surface is the one an application actually touches to
//! stand a backend up (`WindowsPlatform`, `Error`, the service types). The
//! lint is `deny` rather than `warn` so the coverage cannot silently regress.
#![deny(missing_docs)]

#[cfg(windows)]
pub mod crash;
mod error;
#[cfg(windows)]
mod ffi;
mod handle;
#[cfg(windows)]
pub mod isolated;
mod mappers;
#[cfg(windows)]
mod native;
mod platform;
mod services;
#[cfg(windows)]
mod surface;
#[cfg(windows)]
pub mod update;

pub use error::{Error, NativeContext, Win32Category};
pub use handle::{native_handle, validate_native_handle};
pub use mappers::{
    MappedProperty, MapperContext, MapperInfo, MapperMode, MapperTarget, active_mappers,
    clear_mappers, register_mapper,
};
#[cfg(windows)]
pub use native::embed::{EmbeddedRoot, ExternalLoop};
#[cfg(windows)]
pub use native::foreign::{ForeignControl, Ownership, register_foreign};
pub use platform::WindowsPlatform;
#[cfg(windows)]
pub use services::clipboard::WindowsClipboard;
#[cfg(windows)]
pub use services::data::{WicDecoder, WindowsConditions};
#[cfg(windows)]
pub use services::dialogs::WindowsFileDialogs;
#[cfg(windows)]
pub use services::http::WinHttp;
#[cfg(windows)]
pub use services::industrial::{WindowsPrinting, WindowsSerial};
#[cfg(windows)]
pub use services::locale::WindowsLocale;
#[cfg(windows)]
pub use services::permissions::WindowsPermissions;
#[cfg(windows)]
pub use services::product::{WindowsPush, WindowsStore};
#[cfg(windows)]
pub use services::secure_storage::WindowsSecureStorage;
#[cfg(windows)]
pub use services::state_store::FileStateStore;
#[cfg(windows)]
pub use services::system::WindowsSystem;
#[cfg(windows)]
pub use surface::{SurfaceHandle, native_surface};

/// Runs the preview catalogue (`rustnative_core::preview::Catalogue`) on
/// this backend, opened at the preview named `first` — what an
/// application's `main` does when `rustnative preview` runs it
/// (`rustnative_core::preview::requested`).
///
/// # Errors
///
/// As [`WindowsPlatform`]'s `run`.
pub fn run_catalogue(
    previews: Vec<rustnative_core::preview::Preview>,
    first: &str,
) -> Result<(), Error> {
    use rustnative_core::Platform as _;
    let mut application = rustnative_core::Application::new(
        rustnative_core::preview::Catalogue::open(previews, first),
        rustnative_core::Window::new("Previews", rustnative_core::Size::new(960, 640)),
    );
    WindowsPlatform::new().run(&mut application)
}

/// The top-level `HWND` of window `id`, as an integer, if it is open on
/// this backend — for code at the platform boundary (the escape hatch,
/// dialogs owned by a window). `None` on every other operating system.
#[must_use]
pub fn native_window_handle(id: rustnative_core::WindowId) -> Option<isize> {
    #[cfg(windows)]
    {
        native::window_handles::get(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        None
    }
}
