//! Linux platform backend (`PLAN.md` Milestone 34).
//!
//! The backend realizes the portable tree as native widgets of a Linux
//! toolkit — GTK 4 today, behind an internal seam (`toolkit`) so a second
//! toolkit can be added without touching the core — and reaches the desktop
//! through the freedesktop services every Linux desktop shares: portals,
//! the notification and tray protocols, AT-SPI2, logind, and the Secret
//! Service.
//!
//! Module map (private modules; the public API is re-exported flat):
//! - `error`: the [`Error`] type `Platform::Error` resolves to.
//! - `platform`: [`LinuxPlatform`], the `Platform` implementation.
//! - `toolkit`: the seam, and [`ToolkitKind`].
//! - `desktop`: the toolkit-independent half — the [`Session`] model and
//!   the D-Bus services.
//! - `gtk`: the GTK 4 realization (Linux only).
//!
//! # Getting started
//!
//! ```no_run
//! use rustnative_core::{Application, Component, Event, Node, Platform, Size, Window};
//! use rustnative_linux::LinuxPlatform;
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
//!     let application =
//!         Application::new(Greeter::new(()), Window::new("Greeter", Size::new(320, 200)));
//!     // Blocks until the last window closes.
//!     LinuxPlatform::new().run(application)?;
//!     Ok(())
//! }
//! ```
//!
//! # Migration (2026-12, U43)
//!
//! - `LinuxPlatform::start_external` is `with_external`, and `embed` takes a
//!   closure: the guest lives for the closure's extent, so no safe code can
//!   leave windows holding a dangling application. Run the host's main loop
//!   inside it. `ExternalLoop::close` and `EmbeddedRoot::close` end the
//!   guest early and return what saving its last state said.
//! - One application runs on a thread at a time: a second `run`,
//!   `with_external` or `embed` there is an error.
//! - `SurfaceHandle` is `Clone` and no longer `Copy`: each one keeps the
//!   surface until it is dropped, so a render thread must drop the handle it
//!   holds when the surface goes away.
//! - A window whose component answers a close request with `keep_open` stays
//!   open. `SIGTERM`, `SIGINT` and `SIGHUP` end the application as closing
//!   its last window does, and the system waits for its state before it
//!   sleeps or shuts down. Another `SIGTERM` or `SIGINT` a second or more
//!   later, or 30 seconds (`RUSTNATIVE_LINUX_EXIT_SECONDS`), ends a process
//!   that is stuck. `run` takes the place of the application's own handlers
//!   for these signals; install yours after it. When the run ends, a signal
//!   of the same request that is still on its way is dropped; any other one,
//!   and all that come after `run` returned, are the application's, by
//!   default the process's end.
//! - A letter key is the Latin letter of its key on a layout that has none,
//!   so `Ctrl+C` is `Ctrl+C` in Russian. A pointer's `Down` includes the
//!   button that went down, Back and Forward among them.
//! - `LinuxSecureStorage` will not wait for the person on the GTK thread:
//!   with a locked keyring, ask it from a task. It answers `Unavailable`
//!   within five seconds where there is no keyring, or one that hangs.
//! - `LinuxFileDialogs` returns an error for a place that is no file path
//!   (`smb://…`), where it returned the URI as one.
//! - Every link of one `Open` is delivered, not the first; what is no link
//!   (a control character, over 32 767 UTF-16 units) is not. A call from
//!   another user of the machine is refused.
//! - A media source is a file path or a `file:`, `http:` or `https:` URL;
//!   any other (`smb://`, `sftp://`) is refused.
//! - A notification's body is text: markup in it is shown, not read.
//! - `Capability::Storage` is advertised.
//!
//! # Migration (2026-12, the review of the native hosts)
//!
//! - `desktop::tray::Tray::show` takes a last argument that hears why no tray
//!   host took the icon, and returns before one has: it used to wait for the
//!   host, up to four seconds, and return that as its error.
//!
//! # Migration (2026-12, U51)
//!
//! - `LinuxPlatform::with_app_id` returns a `Result`, as `AppIdentity::new`
//!   does: add `?`. It and `FileStateStore::for_app` take a reverse domain
//!   name (`com.example.Notes`) and nothing else.
//! - A launch whose running instance does not answer shows a dialog and
//!   returns `Error::InstanceNotAnswering`; it used to return `Ok(())`.
//!
//! Persisted state a store refused is saved again without an event, after
//! 3 to 4.5 s and then after ever longer pauses, up to 49.5 s: a
//! `StateStore` of your own may be called with the same value more than once.
//!
//! Tab after the focused node was removed goes on from where it stood, as on
//! every backend that follows `rustnative_core::FocusPlace`, no longer from
//! the window's first node.
//!
//! The arrow keys go round the radio buttons of a container; they stopped at
//! the first and the last. A container may hold three or more: with that many
//! the application stopped answering at the second choice.
//!
//! # Migration (2026-12, U15b)
//!
//! - `register_mapper` takes the application's proof of its thread first:
//!   `register_mapper(application.ui_thread(), …)`, once the application is
//!   built. To register during the run, give a component a clone of the
//!   proof. A mapper registered on another thread used to be kept and never
//!   run; it no longer compiles.
//!
//! # Migration (2026-12, typed errors)
//!
//! The functions of [`desktop`] return a `desktop::DesktopError` that says
//! which step ended them and with which `glib::Error`. An error of a service
//! keeps the one it came from (`std::error::Error::source`).
//!
//! # Migration (2026-12, the size of an image)
//!
//! `PixbufDecoder` reads how large an image is before a loader has it, and
//! refuses what it does not read. These were decoded and no longer are:
//!
//! - TGA, PNM, XPM and XBM images: use PNG or JPEG instead.
//! - TIFF images of more than 64 bits for a pixel, `BigTIFF`, TIFF images with a
//!   JPEG of the old kind (compression 6), those packed in another way than for
//!   fax, by LZW, Deflate, `PackBits` or JPEG, those of more than 4,096 JPEGs, and
//!   those with a tag twice.
//! - GIF images with a frame, TIFF images with a tile, and ICO images with a
//!   picture in them of more than `ImageLoader::MAX_PIXELS`.
//! - SVG images with a picture inside that is not PNG, JPEG, GIF, BMP, TIFF, ICO
//!   or SVG, or whose pictures declare more than `ImageLoader::MAX_WHOLE_PIXELS`
//!   together; those with a `data:` address anywhere else (a `use`, a fill, a
//!   style, the DOCTYPE), unless it is a font's in base64; those with an
//!   `include`; and those that use an entity of their DOCTYPE in the text, in a
//!   picture's address or as a part of an attribute.
//! - SVG images that name an encoding other than UTF-8, ASCII, ISO 8859 and
//!   Windows 1250 to 1258, as GBK or KOI8-R: save them as UTF-8.
//! - Images whose header cannot be read for sure.
//!
//! The memory is bounded by this, and not small: an image at the limit
//! (`ImageLoader::MAX_WHOLE_PIXELS`) took up to 942 MiB while it was decoded, in
//! two processes.
//!
//! WebP and AVIF images were not decoded on Linux before, and still are not.
//! `docs/data.md` has a table of what each platform decodes.
#![deny(missing_docs)]

pub mod desktop;
mod error;
#[cfg(target_os = "linux")]
mod mappers;
mod platform;
mod toolkit;

#[cfg(all(test, target_os = "linux"))]
mod capability_tests;
#[cfg(target_os = "linux")]
mod gtk;
#[cfg(all(test, target_os = "linux"))]
mod skip;

#[cfg(target_os = "linux")]
mod services;
#[cfg(target_os = "linux")]
pub use services::{
    FileStateStore, LinuxClipboard, LinuxConditions, LinuxFileDialogs, LinuxLocale,
    LinuxPermissions, LinuxPrinting, LinuxPush, LinuxSecureStorage, LinuxSerial, LinuxStore,
    LinuxSystem, PixbufDecoder, SoupHttp,
};

#[cfg(target_os = "linux")]
pub use gtk::embed::{EmbeddedRoot, ExternalLoop};
#[cfg(target_os = "linux")]
pub use gtk::foreign::{ForeignWidget, Ownership, register_foreign};
#[cfg(target_os = "linux")]
pub use gtk::surface::{SurfaceHandle, native_surface};
#[cfg(target_os = "linux")]
pub use mappers::{
    MappedProperty, MapperContext, MapperInfo, MapperMode, MapperTarget, active_mappers,
    clear_mappers, register_mapper,
};

pub use desktop::{DesktopEnvironment, DisplayServer, Session};
pub use error::{Error, NativeContext};
pub use platform::LinuxPlatform;
pub use toolkit::ToolkitKind;

/// Runs the preview catalogue (`rustnative_core::preview::Catalogue`) on
/// this backend, opened at the preview named `first` — what an
/// application's `main` does when `rustnative preview` runs it
/// (`rustnative_core::preview::requested`).
///
/// # Errors
///
/// As [`LinuxPlatform`]'s `run`.
pub fn run_catalogue(
    previews: Vec<rustnative_core::preview::Preview>,
    first: &str,
) -> Result<(), Error> {
    use rustnative_core::Platform as _;
    let application = rustnative_core::Application::new(
        rustnative_core::preview::Catalogue::open(previews, first),
        rustnative_core::Window::new("Previews", rustnative_core::Size::new(960, 640)),
    );
    Ok(LinuxPlatform::new().run(application)?)
}
