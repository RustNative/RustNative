//! Android platform backend (`PLAN.md` Milestone 35).
//!
//! The backend realizes the portable tree as Android's own platform views —
//! `TextView`, `Button`, `EditText`, `CheckBox`, `Switch`, `SeekBar`,
//! `Spinner`, … — inside framework `ViewGroup`s that place each view where
//! the portable layout engine put it, measures on prototypes of those views
//! and with `StaticLayout`, translates `MotionEvent`s and `KeyEvent`s into
//! the portable input model, carries the accessibility model on
//! `AccessibilityNodeInfo`, and maps the activity lifecycle onto the
//! portable lifecycle and restoration contracts. It ships a Java host
//! library (`java/`), which `rustnative build android` puts in the
//! generated Gradle project.
//!
//! Module map (private modules; the public API is re-exported flat):
//! - `jni_host`: the JNI boundary — the one module that names `jni::`.
//! - `entry`: where Android starts the application (`export_main!`).
//! - `backend`, `registry`: the work queue and every window's state.
//! - `rendering`, `scroll_view`, `measure`, `styling`, `units`: realization.
//! - `input`, `accessibility`, `animation`, `lifecycle`, `environment`,
//!   `host_traits`, `menus`, `intents`, `surfaces`, `services`: the rest.
//!
//! # Getting started
//!
//! An application's `main` is the same on every host. For Android, the
//! crate is built as a library and exports its `main` for the host to
//! start:
//!
//! ```no_run
//! use rustnative_core::{Application, Component, Event, Node, Platform, Size, Window};
//! use rustnative_android::AndroidPlatform;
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
//! pub fn main() {
//!     let application =
//!         Application::new(Greeter::new(()), Window::new("Greeter", Size::new(320, 200)));
//!     // On Android, `run` adopts the application and returns at once; the
//!     // host's own loop drives it from then on.
//!     AndroidPlatform::new().run(application).expect("the application started");
//! }
//!
//! #[cfg(target_os = "android")]
//! rustnative_android::export_main!(main);
//! ```
//!
//! # Migration note (2026-12, `U36b`)
//!
//! A live region is announced by the backend, and its view's
//! `getAccessibilityLiveRegion` is none: with it, the service would speak
//! every change. An assertive one was spoken twice.
//! `AccessibilityManager.interrupt()` is called once for the announcements
//! made together, before the first assertive one.
//!
//! # Migration note (2026-12, `U41b`)
//!
//! A custom text target (a canvas editor) hears a soft keyboard's deletions,
//! which reached no component before: one `Backspace` for each character that
//! goes, an extended grapheme cluster. The keyboard is told the text typed
//! since the caret last moved, so it corrects words there too: the old word
//! goes by Backspaces and the new one is typed. An editor whose `Backspace`
//! removes one `char` leaves the rest of an emoji behind.
//!
//! # Migration notes (2026-12, `U51`)
//!
//! - **Persisted state is saved while the application is in front**, 1.5 s
//!   after it changed, on a thread: a `StateStore` of your own is called
//!   there too, no longer only from the main thread at a pause or a stop. A
//!   save it refuses is made again after ever longer pauses, up to 49.5 s.
//!
//! # Migration notes (2026-12, `U44`)
//!
//! - **A surface's taps arrive only through the application's own
//!   components**, never as extras of the exported launcher activity
//!   (`RnActivity.EXTRA_SURFACE`, `EXTRA_ACTION`, and `EXTRA_WINDOW` are
//!   gone). A notification, widget, or shortcut an earlier version
//!   published only opens the application until it is published again; an
//!   old widget shows its title.
//! - **`read_document` and `write_document`** refuse what is not a
//!   `content://` URI and what the application's own providers serve, and
//!   `Event::ShareReceived` carries no such item: another application could
//!   name the receiver's private files. Each item has its own type.
//! - **`AndroidUpdater::install`** waits
//!   for the installer's answer, so it takes as long as the person does:
//!   call it on a thread of its own. On the main thread it is an error, and
//!   an update that was not installed is one too, a declined one and one
//!   nobody confirmed in 10 minutes included. It ends sessions with the
//!   package installer that the application opened to update itself.
//! - **Host content** (`HostContent::Web`, `HostContent::Media`) loads only
//!   `http`, `https`, a `content://` document, or (media) a file's path;
//!   `file:`, `data:`, `javascript:` and the rest show nothing, and a page
//!   cannot navigate to them.
//! - **Inspection** listens only in a debuggable build.
//! - **HTTP**: every hop of a pinned request checks its pins in the TLS
//!   handshake, before a header is sent, and a pinned host's redirect is
//!   handed back instead of followed. The certificate's key is held to the
//!   pins of the host that was connected to. A client with pins refuses a URL
//!   whose host is not a plain name before connecting: one with `%`, `\`
//!   or a user name in it, and an international one that is not written as
//!   `xn--…`. A GET or HEAD with a body is an error; `HttpURLConnection`
//!   silently made it a POST. A request's own `User-Agent` replaces the
//!   default one. A client with pins shares its connections with its clones
//!   alone, so keep one and clone it, and does not use the application's
//!   `HttpResponseCache`.
//! - **A window can refuse to close** (`WindowRequests::keep_open`): back in
//!   a window that would leave the screen asks it first. The person can
//!   still dismiss a task from Recents, which Android does not let an
//!   application refuse.
//! - **[`SurfaceHandle`]** is `Clone` and no longer `Copy`: it holds
//!   the `ANativeWindow`, so it does not dangle. When the surface goes
//!   (each time the activity stops, and when the node or what it is in is
//!   hidden) the node hears `Event::SurfaceResized` with a size of 0 × 0
//!   and the handle reports `HandleError::Unavailable`: stop presenting,
//!   and take the handle of the next surface.
//! - **`register_mapper`**: a virtual list hands a row's view on only to a
//!   row the same mappers apply to, undressed outside them, and only one
//!   that nobody can press: no control, no field, nothing that hears of
//!   input, and nothing a mapper made clickable.
//!   Since `U15b` it takes the application's proof of its thread first:
//!   `register_mapper(application.ui_thread(), …)`, once the application is
//!   built. A mapper registered on another thread used to be kept and never
//!   run; it no longer compiles.
//! - **Tab** follows the tree's order, not the positions on screen, and
//!   passes by a control whose node is not focusable.
//! - **Focus events** say where the focus went, once for each move: also
//!   when a render hid or replaced what had it, which was silent. A
//!   container that is focusable hears them too. A focus that leaves and
//!   returns before the application's turn is no move. Without a touch
//!   screen in use, Android gives the focus to the first control itself,
//!   and that is said too.
//! - **A tap** gives the focus to a focusable column or row that does not
//!   scroll, or canvas, with the text-input role, unless that is read-only,
//!   and shows the keyboard. It takes the touches that nothing inside it
//!   takes. Only a tap shows the keyboard there: a focus that arrives
//!   otherwise no longer does.
//! - **A secret** is typed into `Node::text_input(..).masked(true)`, not into
//!   a column or canvas of your own: a keyboard takes what is typed there
//!   for ordinary text, and may learn it.
//! - **The text** of a label, a link, a check box, a radio button, a toggle
//!   and of the rows of a list and a select begins where its view does, at the
//!   right in one that reads from right to left, as in a browser; it went by
//!   its first letter, so Latin text stayed on the left there, and Hebrew or
//!   Arabic on the right of a view that reads from left to right. A mapper
//!   that aligns such a view with `setGravity` alone calls
//!   `setTextAlignment(View.TEXT_ALIGNMENT_GRAVITY)` too. A text field still
//!   goes by what is typed into it.
//! - **`AndroidPlatform::with_app_id`** returns a `Result`, as
//!   `AppIdentity::new` does: add `?`.
#![deny(missing_docs)]
// The portable half (mapping tables, unit and style computation) is what
// the Android build calls; on another host only its tests do.
#![cfg_attr(
    target_os = "android",
    allow(
        clippy::missing_const_for_thread_local,
        reason = "every `thread_local!` here is `const` already; the lint misfires on Android's emulated TLS"
    )
)]
#![cfg_attr(
    not(target_os = "android"),
    allow(dead_code, unused_imports, reason = "the portable half is called by the Android build")
)]

mod accessibility;
mod canvas;
mod capabilities;
pub mod crash;
#[cfg(any(target_os = "android", test))]
mod echo;
mod environment;
mod error;
mod host_traits;
mod input;
mod intents;
mod lifecycle;
mod log;
mod menus;
mod pixels;
mod platform;
mod posture;
mod protocol;
mod sources;
mod styling;
mod surface;
mod units;
pub mod update;

#[cfg(target_os = "android")]
mod animation;
#[cfg(target_os = "android")]
mod backend;
#[cfg(all(target_os = "android", feature = "device-tests"))]
mod device_tests;
#[cfg(target_os = "android")]
mod entry;
#[cfg(target_os = "android")]
mod foreign;
#[cfg(any(target_os = "android", test))]
mod idle;
#[cfg(target_os = "android")]
mod inspect;
#[cfg(test)]
mod java_rules;
#[cfg(target_os = "android")]
mod jni_host;
#[cfg(target_os = "android")]
mod looper;
#[cfg(target_os = "android")]
mod mappers;
#[cfg(target_os = "android")]
mod measure;
#[cfg(any(test, all(target_os = "android", feature = "device-tests")))]
mod on_screen;
#[cfg(target_os = "android")]
mod registry;
#[cfg(target_os = "android")]
mod rendering;
#[cfg(any(test, all(target_os = "android", feature = "device-tests")))]
mod restore;
#[cfg(any(target_os = "android", test))]
mod scroll_view;
mod services;
#[cfg(target_os = "android")]
mod surfaces;
#[cfg(target_os = "android")]
mod timers;

pub use accessibility::{SpokenWords, set_spoken_words};
pub use error::{Error, NativeContext};
#[cfg(target_os = "android")]
pub use foreign::{ForeignView, Ownership, register_foreign, register_foreign_class};
#[cfg(target_os = "android")]
pub use mappers::{
    MappedProperty, MapperContext, MapperInfo, MapperMode, MapperTarget, NativeView,
    active_mappers, clear_mappers, register_mapper,
};
pub use platform::AndroidPlatform;
pub use services::FileStateStore;
#[cfg(target_os = "android")]
pub use services::{
    AndroidClipboard, AndroidConditions, AndroidDocuments, AndroidFileDialogs, AndroidHttp,
    AndroidLocale, AndroidPermissions, AndroidPrinting, AndroidPush, AndroidSecureStorage,
    AndroidSerial, AndroidStore, AndroidSystem, AndroidWork, BitmapDecoder, JobHandler,
    UnsettledDocument, read_document, unsettled_documents, write_document,
};
pub use surface::{SurfaceHandle, native_surface};

/// The process's Java VM as a JNI `JavaVM*`, for an application's own JNI
/// calls (a mapper's, a foreign view factory's). Null before the library is
/// loaded, and on every host but Android.
#[must_use]
pub fn java_vm() -> *mut std::ffi::c_void {
    #[cfg(target_os = "android")]
    {
        jni_host::raw_vm()
    }
    #[cfg(not(target_os = "android"))]
    {
        std::ptr::null_mut()
    }
}

/// Exports the application's `main` for Android to start: expands to the
/// library's `JNI_OnLoad`, which records `main` and connects the host
/// library. The launcher activity runs `main` on the main thread when it is
/// created; its `AndroidPlatform::run` adopts the application.
///
/// `main` returns `()` or a `Result` whose error is `Display`; an error is
/// written to the log (`adb logcat -s RustNative`), as a desktop `main`'s
/// is printed.
///
/// `export_main!(main, work = register)` also runs `register` whenever the
/// library loads — in every process, including one `JobScheduler` starts
/// for background work with no activity — so background jobs registered
/// there (`AndroidWork::register`) are known.
///
/// `export_main!()` with no `main` is library-only mode (Milestone 40): the
/// application model and services are linked into an existing Android
/// application, which embeds views with `RustNativeView` or uses no
/// framework UI at all.
#[macro_export]
macro_rules! export_main {
    ($main:path) => {
        $crate::export_main!(@load {}, {
            fn entry() {
                $crate::__private::MainResult::report($main());
            }
            ::core::option::Option::Some(entry)
        });
    };
    ($main:path, work = $work:path) => {
        // Every process start registers its background jobs, including one
        // `JobScheduler` starts with no activity.
        $crate::export_main!(@load { $work(); }, {
            fn entry() {
                $crate::__private::MainResult::report($main());
            }
            ::core::option::Option::Some(entry)
        });
    };
    () => {
        $crate::export_main!(@load {}, { ::core::option::Option::None });
    };
    (@load $first:block, $entry:block) => {
        /// The JNI entry Android calls when it loads this library.
        ///
        /// # Safety
        ///
        /// `vm` is the Java VM that is loading this library.
        #[unsafe(no_mangle)]
        pub unsafe extern "system" fn JNI_OnLoad(
            vm: *mut ::std::ffi::c_void,
            _reserved: *mut ::std::ffi::c_void,
        ) -> i32 {
            // A panic answers 0, which fails the load.
            $crate::__private::guard("JNI_OnLoad", || {
                $first
                // SAFETY: `vm` is the runtime's own VM pointer, passed to
                // `JNI_OnLoad` for exactly this.
                unsafe { $crate::__private::on_load(vm, $entry) }
            })
        }
    };
}

/// What `export_main!` expands to; not public API.
#[doc(hidden)]
pub mod __private {
    /// What an exported `main` may return.
    pub trait MainResult {
        /// Logs a failure.
        fn report(self);
    }

    impl MainResult for () {
        fn report(self) {}
    }

    impl<E: std::fmt::Display> MainResult for Result<(), E> {
        fn report(self) {
            if let Err(error) = self {
                #[cfg(target_os = "android")]
                rustnative_core::log::error(&format!("the application's main failed: {error}"));
                #[cfg(not(target_os = "android"))]
                let _ = error;
            }
        }
    }

    /// Runs `JNI_OnLoad`'s body through the guarded entry; a panic
    /// returns 0.
    pub fn guard(entry: &'static str, body: impl FnOnce() -> i32) -> i32 {
        #[cfg(target_os = "android")]
        {
            crate::jni_host::guard(entry, body)
        }
        #[cfg(not(target_os = "android"))]
        {
            rustnative_core::panic::guarded(entry, false, body).unwrap_or_default()
        }
    }

    /// `JNI_OnLoad`'s body.
    ///
    /// # Safety
    ///
    /// `vm` is the pointer the runtime passed to `JNI_OnLoad`.
    #[must_use]
    pub unsafe fn on_load(vm: *mut std::ffi::c_void, main: Option<fn()>) -> i32 {
        #[cfg(target_os = "android")]
        {
            // SAFETY: forwarded from this function's contract.
            unsafe { crate::jni_host::on_load(vm.cast(), main) }
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (vm, main);
            -1
        }
    }
}

/// Runs the preview catalogue (`rustnative_core::preview::Catalogue`) on
/// this backend, opened at the preview named `first` — what an
/// application's `main` does when `rustnative preview` runs it.
///
/// # Errors
///
/// As [`AndroidPlatform`]'s `run`.
pub fn run_catalogue(
    previews: Vec<rustnative_core::preview::Preview>,
    first: &str,
) -> Result<(), Error> {
    use rustnative_core::Platform as _;
    let application = rustnative_core::Application::new(
        rustnative_core::preview::Catalogue::open(previews, first),
        rustnative_core::Window::new("Previews", rustnative_core::Size::new(400, 800)),
    );
    Ok(AndroidPlatform::new().run(application)?)
}
