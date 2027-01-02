//! What the system asks of the application as a whole.
//!
//! | The system says | The application hears |
//! |---|---|
//! | Quit, from the menu, the Dock, or a script | the primary window is asked to close, as by its own button; the run ends if it does. Under a dialog nothing: the person is shown that |
//! | the person logs out, restarts, or shuts down | the same, and the system waits: an application that keeps its window open keeps the person logged in, as every application of the system's does |
//! | a link or a file to open | `Event::DeepLink` |
//! | the Dock opens its menu | nothing: the menu has the tasks of the jump list ([`super::surfaces`]) |
//! | it sleeps, and wakes | `Lifecycle::Suspending`, `Lifecycle::Resuming` ([`super::AppKit`]) |
//! | memory is short | `Lifecycle::LowMemory` ([`MemoryWatch`]) |
//!
//! State is saved before the application hears of any of these, and after.

use dispatch2::{DispatchObject as _, DispatchQueue, DispatchRetained, DispatchSource};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSMenu};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSArray, NSNotification, NSURL,
};
use rustnative_apple::runtime::current;
use rustnative_core::{Event, Lifecycle, WindowId};

use super::window::RnWindow;
use super::{AppKit, Work, answer, guarded, post};

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeApplicationDelegate"]
    #[derive(Debug)]
    pub(crate) struct Delegate;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _application: &NSApplication) -> NSApplicationTerminateReply {
            guarded(
                "quitting",
                Some(WindowId::PRIMARY),
                || NSApplicationTerminateReply::TerminateCancel,
                || asked_to_quit(session_ends()),
            )
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            // The process ends as this returns, and with it the run.
            if let Some(backend) = current::<AppKit>() {
                backend.terminating();
            }
        }

        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            for url in urls {
                if let Some(url) = url.absoluteString() {
                    let url = url.to_string();
                    post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url }));
                }
            }
        }

        #[unsafe(method_id(applicationDockMenu:))]
        fn dock_menu(&self, _application: &NSApplication) -> Option<Retained<NSMenu>> {
            super::surfaces::dock_menu()
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn restores_securely(&self, _application: &NSApplication) -> bool {
            true
        }
    }
);

impl Delegate {
    /// Has `application` ask this, for as long as it is held.
    pub(crate) fn of(application: &NSApplication) -> Retained<Self> {
        let this = Self::alloc(application.mtm()).set_ivars(());
        // SAFETY: the superclass's own initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        application.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        this
    }
}

/// Whether the application is asked to quit because the person's session
/// ends: the system then says why.
fn session_ends() -> bool {
    let event = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent();
    event.is_some_and(|event| says_why(&event))
}

/// `kAEQuitReason`, of the framework's Apple events.
pub(crate) const WHY: u32 = u32::from_be_bytes(*b"why?");

/// Whether `event`, which asks to quit, has the reason with it.
pub(crate) fn says_why(event: &NSAppleEventDescriptor) -> bool {
    // SAFETY: the method takes a keyword and returns a descriptor, or nothing.
    let why: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![event, attributeDescriptorForKeyword: WHY] };
    why.is_some()
}

/// A window that a dialog is open over, if there is one.
fn covered() -> Option<Retained<RnWindow>> {
    answer(WindowId::PRIMARY, |registry| {
        let mut windows = registry.windows.values().filter_map(|it| it.window.as_ref());
        Ok(windows.find(|it| it.window.is_under()).map(|it| it.window.clone()))
    })?
}

/// Asks the application to end, as the person does who closes its primary
/// window, and answers the system. `session_ends` is whether it waits for the
/// process to be gone.
pub(crate) fn asked_to_quit(session_ends: bool) -> NSApplicationTerminateReply {
    let Some(backend) = current::<AppKit>() else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    if !backend.is_finished() {
        // The person answers a dialog first, as in the system's applications:
        // neither Quit nor the end of the session goes past one, whichever
        // window it is over.
        if covered().is_some_and(|window| window.show_what_is_over()) {
            return NSApplicationTerminateReply::TerminateCancel;
        }
        post(Work::CloseRequested(WindowId::PRIMARY));
    }
    // By itself the run ends by returning to who started it. The system would
    // end the process in place of that; where it asked for the end of the
    // session, a no would keep the person logged in.
    if backend.is_finished() && session_ends {
        NSApplicationTerminateReply::TerminateNow
    } else {
        NSApplicationTerminateReply::TerminateCancel
    }
}

/// Hears that the machine is short of memory, until it is dropped.
#[derive(Debug)]
pub(crate) struct MemoryWatch(Option<DispatchRetained<DispatchSource>>);

impl MemoryWatch {
    pub(crate) fn start(_main: MainThreadMarker) -> Self {
        use dispatch2::dispatch_source_memorypressure_flags_t as Pressure;
        let wanted =
            Pressure::DISPATCH_MEMORYPRESSURE_WARN.0 | Pressure::DISPATCH_MEMORYPRESSURE_CRITICAL.0;
        let Ok(wanted) = usize::try_from(wanted) else { return Self(None) };
        // SAFETY: the kind of source is the framework's constant, which takes
        // no handle and this mask.
        let source = unsafe {
            DispatchSource::new(
                (&raw const dispatch2::_dispatch_source_type_memorypressure).cast_mut(),
                0,
                wanted,
                Some(DispatchQueue::main()),
            )
        };
        let heard = block2::RcBlock::new(memory_is_short);
        // SAFETY: the source copies the block, which holds nothing, and runs
        // it on the main queue.
        unsafe { source.set_event_handler_with_block(block2::RcBlock::as_ptr(&heard)) };
        source.resume();
        Self(Some(source))
    }
}

impl Drop for MemoryWatch {
    fn drop(&mut self) {
        if let Some(source) = self.0.take() {
            source.cancel();
        }
    }
}

/// Tells the application that memory is short.
pub(crate) fn memory_is_short() {
    guarded("low memory", None, || (), || post(Work::Lifecycle(Lifecycle::LowMemory)));
}
