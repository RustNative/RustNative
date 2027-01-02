//! The host an application runs on, chosen once (`PLAN.md` 2.5).
//!
//! An application should ask for capabilities, never for a platform. This
//! crate is where the one unavoidable platform decision is made — which
//! native backend realizes the tree for the target being compiled — so no
//! application has to write a `cfg(target_os)` ladder or wire a dozen
//! services by hand:
//!
//! - [`HostPlatform`] is the backend for this target: `WindowsPlatform`,
//!   `LinuxPlatform`, `MacosPlatform`, or `AndroidPlatform`. On a target
//!   whose backend is planned but not built (iOS, iPadOS, embedded) it is
//!   [`NoBackend`], which compiles and fails at [`Platform::run`] naming the
//!   milestone that brings it — never a different platform's backend. This is
//!   deliberate (Task 4.3): a workspace that holds a desktop application
//!   still checks on those targets (CI's `apple` job), and running there
//!   is a typed error, [`NoBackendError`], never a silent fallback.
//! - [`services`] is that backend's full set of services: HTTP, clipboard,
//!   file dialogs and documents, URLs and notifications, the share sheet
//!   and background work where the host has them, crash-safe state,
//!   permissions, locale formatting, printing, serial ports, secure storage,
//!   push, and store billing (answered "unavailable, because…" where the
//!   host or build has none).
//! - [`run`] does both and runs the application.
//! - `export_main!`, on Android only, exports the application's `main` for
//!   the launcher activity to call:
//!   `#[cfg(target_os = "android")] rustnative_host::export_main!(run);`.
//! - [`terminal`] and [`terminal_services`] are the terminal backend
//!   (Milestone 38), for a binary that is also a terminal application:
//!   chosen by the application ([`wants_terminal`]), never by target.
//!
//! ```no_run
//! use rustnative_core::{Application, Component, Event, Node, Size, Window};
//! # struct Notes;
//! # impl Component for Notes {
//! #     type Props = ();
//! #     type Message = ();
//! #     fn new((): ()) -> Self { Self }
//! #     fn props(&self) -> &() { &() }
//! #     fn set_props(&mut self, (): ()) {}
//! #     fn view(&self) -> Node { Node::label("notes", "Notes") }
//! #     fn update(&mut self, _event: Event) {}
//! # }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let app = rustnative_host::AppIdentity::new("com.example.notes", "Notes")?;
//!     let services = rustnative_host::services(&app)?;
//!     let application =
//!         Application::with_services(Notes, Window::new("Notes", Size::new(480, 320)), services);
//!     rustnative_host::run(application, &app)?;
//!     Ok(())
//! }
//! ```
//!
//! # Migration (layer solidity, U39)
//!
//! - `AppIdentity::new` returns a `Result` (the id is checked: L5-F1), and
//!   the id is read with [`AppIdentity::id`]: add `?`.
//! - [`install_crash_capture`] returns whether capture is on.
//! - [`wants_terminal`] reads `RUSTNATIVE_TARGET` in debug builds only; a
//!   release build is switched by `--tui`, which `rustnative run tui` passes.
//!
//! # Migration (layer solidity, U51)
//!
//! - An Android application's entry is `rustnative_host::export_main!`. The
//!   macro in `rustnative_android` is the same one and still works; an
//!   application that names that crate for nothing else can drop it.
//! - `HostPlatform::with_app_id` returns a `Result`, as `AppIdentity::new`
//!   does (L6-F56): add `?`. [`platform`] and [`run`] take an identity that
//!   was checked already.
//!
//! # Migration (macOS, 2027-01)
//!
//! - On macOS `HostPlatform` is `rustnative_macos::MacosPlatform`, where it was
//!   [`NoBackend`], and [`run`] fails with that crate's `Error` in place of
//!   [`NoBackendError`]. [`services`] gives all but background work.
//!
//! The browser is not a host here: a web application is pages and islands
//! served by `rustnative-server`, and its capabilities are the browser's
//! (`rustnative_web::capability`). The headless backend is for tests
//! (`rustnative-headless`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::sync::Arc;

pub use rustnative_core::Platform;
use rustnative_core::{Application, RunError, ServiceError, Services};

/// Who the application is: what single-instance hand-off, the state store's
/// folder, the crash directory, secure storage, and notifications are keyed
/// by.
///
/// The id is checked when the identity is made ([`AppIdentity::new`]), by
/// the same rule `rustnative.toml`'s `app.id` is checked with
/// ([`rustnative_core::app_id::check`]), so every folder named after it is a
/// single plain name inside its base (L5-F1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity {
    id: String,
    /// The name people see (notifications are sent as it).
    pub display_name: String,
}

impl AppIdentity {
    /// The application `id` — a reverse domain name (`com.example.notes`):
    /// `rustnative.toml`'s `app.id` — shown as `display_name`.
    ///
    /// # Errors
    ///
    /// `id` is not a reverse domain name of ASCII letters, digits, `-`, and
    /// `_` ([`rustnative_core::app_id::check`]).
    pub fn new(
        id: impl Into<String>,
        display_name: impl Into<String>,
    ) -> Result<Self, InvalidAppId> {
        Ok(Self { id: rustnative_core::app_id::checked(id)?, display_name: display_name.into() })
    }

    /// The application's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

pub use rustnative_core::app_id::InvalidAppId;

#[cfg(target_os = "windows")]
pub use rustnative_windows::WindowsPlatform as HostPlatform;

#[cfg(target_os = "linux")]
pub use rustnative_linux::LinuxPlatform as HostPlatform;

#[cfg(target_os = "macos")]
pub use rustnative_macos::MacosPlatform as HostPlatform;

#[cfg(target_os = "android")]
pub use rustnative_android::AndroidPlatform as HostPlatform;

/// Exports the application's `main` for Android, which loads it as a library
/// and calls it when the launcher activity starts: the entry of an
/// application that names no backend. There only when compiling for Android,
/// as the entry itself is.
#[cfg(target_os = "android")]
pub use rustnative_android::export_main;

#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos",
    target_os = "android"
)))]
pub use NoBackend as HostPlatform;

/// The platform for a target with no backend yet: it compiles, so a
/// workspace builds everywhere, and fails at [`Platform::run`] naming the
/// milestone that brings the backend.
#[derive(Debug, Default, Clone)]
pub struct NoBackend {
    app_id: Option<String>,
}

impl NoBackend {
    /// The placeholder platform.
    #[must_use]
    pub const fn new() -> Self {
        Self { app_id: None }
    }

    /// The same signature as every backend's.
    ///
    /// # Errors
    ///
    /// `app_id` is not a reverse domain name
    /// ([`rustnative_core::app_id::check`]).
    pub fn with_app_id(mut self, app_id: impl Into<String>) -> Result<Self, InvalidAppId> {
        self.app_id = Some(rustnative_core::app_id::checked(app_id)?);
        Ok(self)
    }

    /// The application id, if one was set.
    #[must_use]
    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// What this target is, and the milestone that brings its backend.
    #[must_use]
    pub const fn missing() -> &'static str {
        if cfg!(target_os = "ios") {
            "iOS and iPadOS: their UIKit backends are Milestones 36 and 70"
        } else if cfg!(target_family = "wasm") {
            "the browser: a web application is served by rustnative-server, not run as a native host"
        } else {
            "this target: embedded targets are Milestone 37 (a terminal application runs anywhere through `terminal`)"
        }
    }
}

/// Why [`NoBackend`] cannot run an application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoBackendError;

impl fmt::Display for NoBackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "no Rust Native backend for {}", NoBackend::missing())
    }
}

impl std::error::Error for NoBackendError {}

impl From<rustnative_core::RunError<Self>> for NoBackendError {
    fn from(error: rustnative_core::RunError<Self>) -> Self {
        error.into_error()
    }
}

impl Platform for NoBackend {
    type Error = NoBackendError;

    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        Err(RunError::refused(application, NoBackendError))
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

/// The backend for this target, identified as `app` (which makes a desktop
/// application single-instance).
#[must_use]
#[allow(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "`AppIdentity::new` made the check that `with_app_id` makes"
)]
pub fn platform(app: &AppIdentity) -> HostPlatform {
    HostPlatform::new().with_app_id(&app.id).expect("an identity's id is valid")
}

/// Runs `application` on this target's backend.
///
/// # Errors
///
/// The backend failed to start or a component panicked under the
/// terminating policy — or, on a target with no backend, [`NoBackendError`].
/// A start that was refused gives the application back
/// ([`RunError::Refused`]), for [`terminal`], say.
pub fn run(
    application: Application,
    app: &AppIdentity,
) -> Result<(), RunError<<HostPlatform as Platform>::Error>> {
    platform(app).run(application)
}

/// Runs the preview catalogue (`rustnative preview`) on this target's
/// backend, starting at preview `first`.
///
/// # Errors
///
/// As [`run`].
pub fn run_catalogue(
    previews: Vec<rustnative_core::preview::Preview>,
    first: &str,
) -> Result<(), <HostPlatform as Platform>::Error> {
    host::run_catalogue(previews, first)
}

/// Every service this target's backend provides, for application `app`.
///
/// # Errors
///
/// The state store's folder could not be created.
pub fn services(app: &AppIdentity) -> Result<Services, ServiceError> {
    host::services(app)
}

/// The terminal backend (`PLAN.md` Milestone 38), for the same application
/// run in the terminal it was started from — chosen explicitly, never by
/// target, so one binary can be both a GUI and a terminal application (the
/// CLI's `rustnative run tui` passes `--tui`, which [`wants_terminal`]
/// reads).
///
/// A program that is only a terminal application depends on
/// `rustnative-tui` directly instead: this crate links the operating
/// system's GUI backend, which a server or a console without a desktop does
/// not have.
#[must_use]
#[allow(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "`AppIdentity::new` made the check that `with_app_id` makes"
)]
pub fn terminal(app: &AppIdentity) -> rustnative_tui::TuiPlatform {
    rustnative_tui::TuiPlatform::new().with_app_id(&app.id).expect("an identity's id is valid")
}

/// Whether this run was asked to be a terminal application:
///
/// | Asked by | Debug build | Release build |
/// |---|---|---|
/// | `--tui` before any `--` (`app --tui`, `app --tui file`) | yes | yes |
/// | `--tui` after `--` (`app -- --tui`: a file named `--tui`) | no | no |
/// | `RUSTNATIVE_TARGET=tui` (any case) | yes | no |
/// | neither | no | no |
///
/// The environment is a development switch only: a released application's
/// backend is never changed by a variable it inherits (L5-F2). Arguments
/// that are not Unicode are read as they are, never a panic (L5-F23).
#[must_use]
pub fn wants_terminal() -> bool {
    terminal_requested(
        std::env::args_os().skip(1),
        std::env::var_os("RUSTNATIVE_TARGET"),
        cfg!(debug_assertions),
    )
}

/// [`wants_terminal`]'s decision, from the arguments after the program
/// name, `RUSTNATIVE_TARGET`, and whether this is a debug build.
fn terminal_requested(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
    target: Option<std::ffi::OsString>,
    debug: bool,
) -> bool {
    arguments
        .into_iter()
        .take_while(|argument| argument != "--")
        .any(|argument| argument == "--tui")
        || (debug && target.is_some_and(|target| target.eq_ignore_ascii_case("tui")))
}

/// The terminal's services for `app` over `platform`'s channel — the OSC 52
/// clipboard, the terminal's notifications, state files — with what the
/// operating system offers without a window (HTTP, secure storage, locale
/// formatting) from this target's backend. Nothing that opens a window (a
/// file dialog, printing) is offered: a terminal application has none.
///
/// # Errors
///
/// The state store's folder could not be created.
pub fn terminal_services(
    app: &AppIdentity,
    platform: &rustnative_tui::TuiPlatform,
) -> Result<Services, ServiceError> {
    let services = rustnative_tui::services(&app.id, &app.display_name, platform.channel())?;
    Ok(host::windowless(app, services))
}

/// The host's answers about the device — network reachability and external
/// power — for constrained background work (`rustnative_data::BackgroundWork`).
#[must_use]
pub fn conditions() -> Arc<dyn rustnative_data::Conditions> {
    host::conditions()
}

/// Turns crash capture on for application `app` at `version`, and returns
/// whether it is on: a failure leaves a report in the application's crash
/// directory, which `rustnative crash list` reads (`rustnative_core::crash`).
///
/// What is captured differs by host (L5-F3):
///
/// | Host | A panic | The process's own failures |
/// |---|---|---|
/// | Windows | report and minidump | unhandled exceptions: report and minidump |
/// | Linux | report | none: a native signal or `abort` leaves no report |
/// | macOS | report | none here: the system keeps its own, which Console shows |
/// | Android | report, in `getFilesDir()/crashes` | none, as Linux |
/// | no backend | report | none |
///
/// It is off — `false`, with the reason on standard error — when there is
/// no crash directory: no state home on a desktop, or on Android before the
/// activity has started (call it again from the activity's start).
///
/// It is off too when other users can reach the crash directory that is
/// there, as a report may hold what a person typed. Only development
/// builds of 14 to 22 October 2026 made one like that (mode `0755`). The line
/// on standard error names it: remove it, with the reports of those builds, or
/// give it mode 700 (`chmod 700`), and capture is on at the next start.
#[must_use]
pub fn install_crash_capture(app: &AppIdentity, version: &str) -> bool {
    host::install_crash_capture(app, version)
}

/// The host's image decoder (`rustnative_data::ImageLoader`).
#[must_use]
pub fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
    host::image_decoder()
}

#[cfg(target_os = "windows")]
mod host {
    use std::sync::Arc;

    use rustnative_core::{ServiceError, Services};
    use rustnative_windows as backend;

    pub(super) fn windowless(app: &super::AppIdentity, services: Services) -> Services {
        services
            .with_http(Arc::new(backend::WinHttp::new()))
            .with_secure_storage(Arc::new(backend::WindowsSecureStorage::new(&app.id)))
            .with_locale_service(Arc::new(backend::WindowsLocale))
    }

    pub(super) fn services(app: &super::AppIdentity) -> Result<Services, ServiceError> {
        Ok(Services::default()
            .with_http(Arc::new(backend::WinHttp::new()))
            .with_clipboard(Arc::new(backend::WindowsClipboard))
            .with_file_dialogs(Arc::new(backend::WindowsFileDialogs))
            .with_documents(Arc::new(rustnative_core::services::FileDocuments))
            .with_system(Arc::new(backend::WindowsSystem::default()))
            .with_state_store(Arc::new(backend::FileStateStore::for_app(&app.id)?))
            .with_permissions(Arc::new(backend::WindowsPermissions::new()))
            .with_locale_service(Arc::new(backend::WindowsLocale))
            .with_printing(Arc::new(backend::WindowsPrinting))
            .with_serial(Arc::new(backend::WindowsSerial))
            .with_secure_storage(Arc::new(backend::WindowsSecureStorage::new(&app.id)))
            .with_push(Arc::new(backend::WindowsPush))
            .with_commerce(Arc::new(backend::WindowsStore)))
    }

    pub(super) fn conditions() -> Arc<dyn rustnative_data::Conditions> {
        Arc::new(backend::WindowsConditions)
    }

    pub(super) fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
        Arc::new(backend::WicDecoder)
    }

    pub(super) fn install_crash_capture(app: &super::AppIdentity, version: &str) -> bool {
        backend::crash::install(&app.id, version);
        rustnative_core::crash::installed()
    }

    pub(super) fn run_catalogue(
        previews: Vec<rustnative_core::preview::Preview>,
        first: &str,
    ) -> Result<(), backend::Error> {
        backend::run_catalogue(previews, first)
    }
}

#[cfg(target_os = "linux")]
mod host {
    use std::sync::Arc;

    use rustnative_core::{ServiceError, Services};
    use rustnative_linux as backend;

    pub(super) fn windowless(app: &super::AppIdentity, services: Services) -> Services {
        services
            .with_http(Arc::new(backend::SoupHttp::new()))
            .with_secure_storage(Arc::new(backend::LinuxSecureStorage::new(&app.id)))
            .with_locale_service(Arc::new(backend::LinuxLocale))
    }

    pub(super) fn services(app: &super::AppIdentity) -> Result<Services, ServiceError> {
        Ok(Services::default()
            .with_http(Arc::new(backend::SoupHttp::new()))
            .with_clipboard(Arc::new(backend::LinuxClipboard))
            .with_file_dialogs(Arc::new(backend::LinuxFileDialogs))
            .with_documents(Arc::new(rustnative_core::services::FileDocuments))
            .with_system(Arc::new(backend::LinuxSystem::named(app.display_name.clone())))
            .with_state_store(Arc::new(backend::FileStateStore::for_app(&app.id)?))
            .with_permissions(Arc::new(backend::LinuxPermissions::new()))
            .with_locale_service(Arc::new(backend::LinuxLocale))
            .with_printing(Arc::new(backend::LinuxPrinting))
            .with_serial(Arc::new(backend::LinuxSerial))
            .with_secure_storage(Arc::new(backend::LinuxSecureStorage::new(&app.id)))
            .with_push(Arc::new(backend::LinuxPush))
            .with_commerce(Arc::new(backend::LinuxStore)))
    }

    pub(super) fn conditions() -> Arc<dyn rustnative_data::Conditions> {
        Arc::new(backend::LinuxConditions)
    }

    pub(super) fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
        Arc::new(backend::PixbufDecoder)
    }

    pub(super) fn install_crash_capture(app: &super::AppIdentity, version: &str) -> bool {
        // `$XDG_STATE_HOME/<id>/crashes`.
        let on = rustnative_core::crash::install(&app.id, version);
        if let Err(error) = &on {
            rustnative_core::log::error(&format!("rustnative: crash capture is off: {error}"));
        }
        on.is_ok()
    }

    pub(super) fn run_catalogue(
        previews: Vec<rustnative_core::preview::Preview>,
        first: &str,
    ) -> Result<(), backend::Error> {
        backend::run_catalogue(previews, first)
    }
}

#[cfg(target_os = "android")]
mod host {
    use std::sync::Arc;

    use rustnative_android as backend;
    use rustnative_core::{ServiceError, Services};

    pub(super) fn windowless(_app: &super::AppIdentity, services: Services) -> Services {
        // A terminal emulator on Android is its own application, not a
        // target (`PLAN.md` Milestone 38): nothing is added.
        services
    }

    pub(super) fn services(_app: &super::AppIdentity) -> Result<Services, ServiceError> {
        // The package is the identity on Android: its state folder, its
        // Keystore entries, and its notification channels are its own.
        Ok(Services::default()
            .with_http(Arc::new(backend::AndroidHttp::new()))
            .with_clipboard(Arc::new(backend::AndroidClipboard))
            .with_file_dialogs(Arc::new(backend::AndroidFileDialogs))
            .with_documents(Arc::new(backend::AndroidDocuments))
            .with_system(Arc::new(backend::AndroidSystem::default()))
            .with_share(Arc::new(backend::AndroidSystem::default()))
            .with_work(Arc::new(backend::AndroidWork))
            .with_state_store(Arc::new(backend::FileStateStore::for_application()?))
            .with_permissions(Arc::new(backend::AndroidPermissions))
            .with_locale_service(Arc::new(backend::AndroidLocale))
            .with_printing(Arc::new(backend::AndroidPrinting))
            .with_serial(Arc::new(backend::AndroidSerial))
            .with_secure_storage(Arc::new(backend::AndroidSecureStorage))
            .with_push(Arc::new(backend::AndroidPush))
            .with_commerce(Arc::new(backend::AndroidStore)))
    }

    pub(super) fn conditions() -> Arc<dyn rustnative_data::Conditions> {
        Arc::new(backend::AndroidConditions)
    }

    pub(super) fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
        Arc::new(backend::BitmapDecoder)
    }

    pub(super) fn install_crash_capture(_app: &super::AppIdentity, version: &str) -> bool {
        // The package's own files directory: `getFilesDir()/crashes`. Before
        // the activity starts there is none: capture stays off, and says so.
        match backend::crash::install(version) {
            Ok(()) => true,
            Err(error) => {
                rustnative_core::log::error(&format!("rustnative: crash capture is off: {error}"));
                false
            }
        }
    }

    pub(super) fn run_catalogue(
        previews: Vec<rustnative_core::preview::Preview>,
        first: &str,
    ) -> Result<(), backend::Error> {
        backend::run_catalogue(previews, first)
    }
}

#[cfg(target_os = "macos")]
mod host {
    use std::sync::Arc;

    use rustnative_core::{ServiceError, Services};
    use rustnative_macos as backend;

    pub(super) fn windowless(app: &super::AppIdentity, services: Services) -> Services {
        services
            .with_http(Arc::new(backend::AppleHttp::new()))
            .with_secure_storage(Arc::new(backend::Keychain::new(&app.id)))
            .with_locale_service(Arc::new(backend::AppleLocale))
    }

    pub(super) fn services(app: &super::AppIdentity) -> Result<Services, ServiceError> {
        Ok(Services::default()
            .with_http(Arc::new(backend::AppleHttp::new()))
            .with_clipboard(Arc::new(backend::MacosClipboard))
            .with_file_dialogs(Arc::new(backend::MacosFileDialogs))
            .with_documents(Arc::new(rustnative_core::services::FileDocuments))
            .with_system(Arc::new(backend::MacosSystem::default()))
            .with_share(Arc::new(backend::MacosShare))
            .with_state_store(Arc::new(backend::FileStateStore::for_app(&app.id)?))
            .with_permissions(Arc::new(backend::permissions()))
            .with_locale_service(Arc::new(backend::AppleLocale))
            .with_printing(Arc::new(backend::MacosPrinting))
            .with_serial(Arc::new(backend::MacosSerial))
            .with_secure_storage(Arc::new(backend::Keychain::new(&app.id)))
            .with_push(Arc::new(backend::ApplePush))
            .with_commerce(Arc::new(backend::AppleStore)))
    }

    pub(super) fn conditions() -> Arc<dyn rustnative_data::Conditions> {
        Arc::new(backend::MacosConditions)
    }

    pub(super) fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
        Arc::new(backend::ImageIoDecoder)
    }

    pub(super) fn install_crash_capture(app: &super::AppIdentity, version: &str) -> bool {
        // `~/.local/state/<id>/crashes`, where `rustnative crash` looks.
        let on = rustnative_core::crash::install(&app.id, version);
        if let Err(error) = &on {
            rustnative_core::log::error(&format!("rustnative: crash capture is off: {error}"));
        }
        on.is_ok()
    }

    pub(super) fn run_catalogue(
        previews: Vec<rustnative_core::preview::Preview>,
        first: &str,
    ) -> Result<(), backend::Error> {
        backend::run_catalogue(previews, first)
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos",
    target_os = "android"
)))]
mod host {
    use std::sync::Arc;

    use rustnative_core::{ServiceError, Services};

    pub(super) fn windowless(_app: &super::AppIdentity, services: Services) -> Services {
        services
    }

    #[expect(clippy::unnecessary_wraps, reason = "the signature is shared with the other hosts")]
    pub(super) fn services(_app: &super::AppIdentity) -> Result<Services, ServiceError> {
        // No backend: the portable services that need no host.
        Ok(Services::default().with_documents(Arc::new(rustnative_core::services::FileDocuments)))
    }

    pub(super) fn conditions() -> Arc<dyn rustnative_data::Conditions> {
        Arc::new(rustnative_data::FixedConditions::default())
    }

    pub(super) fn image_decoder() -> Arc<dyn rustnative_data::ImageDecoder> {
        Arc::new(rustnative_data::PortableDecoder)
    }

    pub(super) fn install_crash_capture(app: &super::AppIdentity, version: &str) -> bool {
        let on = rustnative_core::crash::install(&app.id, version);
        if let Err(error) = &on {
            rustnative_core::log::error(&format!("rustnative: crash capture is off: {error}"));
        }
        on.is_ok()
    }

    pub(super) fn run_catalogue(
        _previews: Vec<rustnative_core::preview::Preview>,
        _first: &str,
    ) -> Result<(), super::NoBackendError> {
        Err(super::NoBackendError)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn identity(id: &str) -> AppIdentity {
        AppIdentity::new(id, "Host").unwrap()
    }

    // Without a backend it reads the error's text and does not call `run`. CI
    // checks this crate for iOS and runs none of its tests there.
    #[test]
    fn this_target_has_its_own_backend_or_says_which_milestone_brings_it() {
        let platform = platform(&identity("com.example.host"));
        if cfg!(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "macos",
            target_os = "android"
        )) {
            assert!(!std::any::type_name_of_val(&platform).contains("NoBackend"));
        } else {
            assert!(NoBackendError.to_string().contains("Milestone"));
        }
        assert_eq!(platform.app_id(), Some("com.example.host"));
    }

    // L5-F1
    #[test]
    fn an_identity_refuses_an_id_that_is_not_one_plain_folder_name() {
        for id in ["", "notes", "../x.y", r"C:\x.y", "con.example", "com..example", "a/b.c"] {
            let error = AppIdentity::new(id, "Host").unwrap_err();
            assert!(error.to_string().contains(&format!("{id:?}")), "{error}");
            let reason = std::error::Error::source(&error).and_then(|reason| reason.downcast_ref());
            assert_eq!(reason, rustnative_core::app_id::check(id).as_ref().err(), "{error}");
        }
        assert_eq!(identity("com.example.notes").id(), "com.example.notes");
    }

    /// Every service kind `Services` holds, with what this host gives: `Ok`
    /// for provided, `Err(why)` for intentionally absent. A kind this table
    /// does not list fails the test, so a new `Services` field is decided
    /// here for every host (L5-F4).
    fn expected_kinds() -> Vec<(&'static str, Result<(), &'static str>)> {
        let backend = cfg!(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "macos",
            target_os = "android"
        ));
        let android = cfg!(target_os = "android");
        let macos = cfg!(target_os = "macos");
        let no_backend = "no backend on this target";
        let on = |provided: bool, why: &'static str| if provided { Ok(()) } else { Err(why) };
        vec![
            ("http", on(backend, no_backend)),
            ("storage", Err("the key-value store is the application's choice, not the host's")),
            ("clipboard", on(backend, no_backend)),
            ("file_dialogs", on(backend, no_backend)),
            ("system", on(backend, no_backend)),
            ("state", on(backend, no_backend)),
            ("clock", Err("the system clock is the default when none is set")),
            ("permissions", on(backend, no_backend)),
            ("catalogues", Err("the application's own translations, added by it")),
            ("locale", on(backend, no_backend)),
            ("printing", on(backend, no_backend)),
            ("serial", on(backend, no_backend)),
            ("secure_storage", on(backend, no_backend)),
            ("push", on(backend, no_backend)),
            ("commerce", on(backend, no_backend)),
            (
                "share",
                on(
                    android || macos,
                    "not built yet for Windows (DataTransferManager) or Linux (portal)",
                ),
            ),
            (
                "work",
                on(
                    android,
                    "not built yet for Windows (background tasks), Linux (systemd timers), or \
                     macOS (NSBackgroundActivityScheduler)",
                ),
            ),
            ("documents", Ok(())),
        ]
    }

    // L5-F4
    #[test]
    fn the_default_services_are_every_kind_this_host_is_meant_to_give() {
        let services = services(&identity("com.example.host-tests")).unwrap();
        let debug = format!("{services:#?}");
        // The top-level fields of `Services`' debug form: `    name: value,`.
        let fields: Vec<(&str, &str)> = debug
            .lines()
            .filter(|line| line.starts_with("    ") && !line.starts_with("     "))
            .filter_map(|line| line.trim().split_once(": "))
            .map(|(name, value)| (name, value.trim_end_matches(',')))
            .collect();
        let expected = expected_kinds();
        let not_kinds = ["surfaces", "flags", "packages", "extensions"];
        for (name, value) in &fields {
            if not_kinds.contains(name) {
                continue;
            }
            let Some((_, wanted)) = expected.iter().find(|(kind, _)| kind == name) else {
                panic!("`Services::{name}` is a kind this host's table does not decide");
            };
            assert_eq!(*value == "true", wanted.is_ok(), "{name}: {wanted:?}");
        }
        for (kind, _) in &expected {
            assert!(fields.iter().any(|(name, _)| name == kind), "{kind} is not a field");
        }
    }

    // L5-F2, L5-F23
    #[test]
    fn the_terminal_is_chosen_by_this_decision_table() {
        let arguments = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        let tui = Some(OsString::from("TUI"));
        // (arguments, RUSTNATIVE_TARGET, debug build) -> terminal?
        let table: [(&[&str], Option<OsString>, bool, bool); 9] = [
            (&["--tui"], None, false, true),
            (&["file", "--tui"], None, false, true),
            (&["--tui", "--", "x"], None, true, true),
            (&["--", "--tui"], None, true, false),
            (&["--tuix", "-tui"], None, true, false),
            (&[], tui.clone(), true, true),
            (&[], tui.clone(), false, false),
            (&[], Some(OsString::from("gui")), true, false),
            (&[], None, true, false),
        ];
        for (list, target, debug, wanted) in table {
            assert_eq!(
                terminal_requested(arguments(list), target.clone(), debug),
                wanted,
                "{list:?} {target:?} debug={debug}"
            );
        }
        // An argument that is not Unicode is read, not a panic.
        #[cfg(unix)]
        let foreign = {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(b"caf\xE9.txt".to_vec())
        };
        #[cfg(windows)]
        let foreign = {
            use std::os::windows::ffi::OsStringExt as _;
            OsString::from_wide(&[0x63, 0xD800, 0x2E])
        };
        #[cfg(any(unix, windows))]
        assert!(terminal_requested([foreign, OsString::from("--tui")], None, false));
    }

    // L5-F3
    #[test]
    fn crash_capture_says_whether_it_is_on() {
        let on = install_crash_capture(&identity("dev.rustnative.host-crash-tests"), "0.0.0");
        assert_eq!(on, rustnative_core::crash::installed());
        if cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos")) {
            assert!(on, "a desktop with a state home has a crash directory");
        }
    }
}
