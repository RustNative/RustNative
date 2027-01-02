//! The macOS backend of Rust Native (`PLAN.md` Milestone 33, `docs/macos.md`).
//!
//! It realizes an application's tree with the system's own controls: every
//! button is an `NSButton`, every field an `NSTextField`, in the person's
//! appearance and accent colour. The portable layout engine places them, so
//! there is no Auto Layout in between. What decides when and what is rendered
//! is shared with the other Apple backends (`rustnative-apple`).
//!
//! macOS 14 is the oldest system it runs on.
#![deny(missing_docs)]

#[cfg(target_os = "macos")]
mod appkit;
#[cfg(target_os = "macos")]
mod mappers;
mod platform;
#[cfg(target_os = "macos")]
mod services;

#[cfg(target_os = "macos")]
pub use appkit::embed::{EmbeddedRoot, ExternalLoop};
#[cfg(target_os = "macos")]
pub use appkit::foreign::register_foreign;
#[cfg(target_os = "macos")]
pub use mappers::{MapperContext, active_mappers, clear_mappers, register_mapper};
pub use platform::MacosPlatform;
pub use rustnative_apple::mappers::{MappedProperty, MapperInfo, MapperMode, MapperTarget};
#[cfg(target_os = "macos")]
pub use rustnative_apple::services::{
    AppleHttp, AppleLocale, ApplePermissions, ApplePush, AppleStore, FileStateStore,
    ImageIoDecoder, Keychain,
};
#[cfg(target_os = "macos")]
pub use rustnative_apple::surface::{SurfaceHandle, native_surface};
pub use rustnative_apple::{Error, NativeContext};
#[cfg(target_os = "macos")]
pub use services::{
    MacosClipboard, MacosConditions, MacosFileDialogs, MacosPrinting, MacosSerial, MacosShare,
    MacosSystem, permissions,
};

/// Runs the preview catalogue (`rustnative_core::preview::Catalogue`) on
/// this backend, opened at the preview named `first` — what an
/// application's `main` does when `rustnative preview` runs it
/// (`rustnative_core::preview::requested`).
///
/// # Errors
///
/// As [`MacosPlatform`]'s `run`.
pub fn run_catalogue(
    previews: Vec<rustnative_core::preview::Preview>,
    first: &str,
) -> Result<(), Error> {
    use rustnative_core::Platform as _;
    let application = rustnative_core::Application::new(
        rustnative_core::preview::Catalogue::open(previews, first),
        rustnative_core::Window::new("Previews", rustnative_core::Size::new(960, 640)),
    );
    Ok(MacosPlatform::new().run(application)?)
}
