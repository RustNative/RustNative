//! Frames: the display's own, while something animates.

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSView;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use objc2_quartz_core::CADisplayLink;
use rustnative_core::WindowId;

use super::{Work, post};

#[derive(Debug)]
pub(crate) struct Ivars {
    window: WindowId,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeFrames"]
    #[ivars = Ivars]
    struct Ticker;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Ticker {}

    impl Ticker {
        #[unsafe(method(tick:))]
        fn tick(&self, _sender: &NSObject) {
            post(Work::Frame(self.ivars().window));
        }
    }
);

/// How often a window that is on no display draws.
const UNSEEN: f64 = 1.0 / 60.0;

/// Calls for a frame as often as the display draws one, while it is held.
#[derive(Debug)]
pub(crate) enum Frames {
    Display(Retained<CADisplayLink>),
    Timer(Retained<NSTimer>),
}

impl Frames {
    pub(crate) fn of(root: &NSView, window: WindowId, mtm: MainThreadMarker) -> Self {
        let this = Ticker::alloc(mtm).set_ivars(Ivars { window });
        // SAFETY: the superclass's own initializer.
        let ticker: Retained<Ticker> = unsafe { msg_send![super(this), init] };
        let on_screen = root.window().is_some_and(|window| window.screen().is_some());
        // SAFETY: the target has the method, which takes one object; the link
        // and the timer hold it until they are ended, as this is dropped. The
        // mode is the framework's constant.
        unsafe {
            if on_screen {
                let link = root.displayLinkWithTarget_selector(&ticker, sel!(tick:));
                link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
                Self::Display(link)
            } else {
                let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    UNSEEN,
                    &ticker,
                    sel!(tick:),
                    None,
                    true,
                );
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                Self::Timer(timer)
            }
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        match self {
            Self::Display(link) => link.invalidate(),
            Self::Timer(timer) => timer.invalidate(),
        }
    }
}
