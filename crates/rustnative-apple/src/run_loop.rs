//! The main run loop: work that waits for its next turn, and timers.
//!
//! Work goes in with `CFRunLoopPerformBlock` rather than to the main dispatch
//! queue. That queue does not run a second block while one is running, so
//! work asked for while a modal panel holds the loop from inside a block
//! would wait until the panel closed. A run loop runs its blocks at every
//! level it is nested to, in every common mode: while a menu is open, a
//! window is resized, or a panel is up.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_core_foundation::{
    CFIndex, CFRunLoop, CFRunLoopActivity, CFRunLoopObserver, kCFRunLoopCommonModes,
    kCFRunLoopDefaultMode,
};
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};

fn perform(block: &RcBlock<dyn Fn()>) {
    let Some(main) = CFRunLoop::main() else { return };
    // SAFETY: the mode is the framework's constant, and the block is copied
    // by the run loop. What it holds is either `Send` or stays on the main
    // thread, where the main run loop runs it and lets go of it.
    unsafe { main.perform_block(kCFRunLoopCommonModes.map(AsRef::as_ref), Some(block)) };
    main.wake_up();
}

/// Runs `f` on the main thread, on the main run loop's next turn.
pub fn defer(_main: MainThreadMarker, f: impl FnOnce() + 'static) {
    let f = Cell::new(Some(f));
    perform(&RcBlock::new(move || {
        if let Some(f) = f.take() {
            f();
        }
    }));
}

/// Runs `f` on the main thread once no menu, no panel, and no control that
/// follows the mouse holds the main run loop.
pub fn defer_to_outermost(_main: MainThreadMarker, f: impl FnOnce() + 'static) {
    let Some(main) = CFRunLoop::main() else { return };
    let f = Cell::new(Some(f));
    let block: RcBlock<dyn Fn()> = RcBlock::new(move || {
        if let Some(f) = f.take() {
            f();
        }
    });
    // SAFETY: as in `perform`, in the mode that the loop is in while nothing
    // holds it.
    unsafe { main.perform_block(kCFRunLoopDefaultMode.map(AsRef::as_ref), Some(&block)) };
    main.wake_up();
}

/// [`defer`], from any thread.
pub fn defer_from_anywhere(f: impl FnOnce() + Send + 'static) {
    let f = Cell::new(Some(f));
    perform(&RcBlock::new(move || {
        if let Some(f) = f.take() {
            f();
        }
    }));
}

/// Runs `f` on the main thread once the main run loop has nothing else to do
/// and is about to wait: after the input and the drawing that are due. What
/// `f` changes of the views is drawn at once.
pub fn when_idle(_main: MainThreadMarker, f: impl FnOnce() + 'static) {
    let f = Cell::new(Some(f));
    let block = RcBlock::new(move |_: *mut CFRunLoopObserver, _: CFRunLoopActivity| {
        if let Some(f) = f.take() {
            f();
            // What is drawn went out before this, as the loop was about to
            // wait. It goes out again only on another turn.
            if let Some(main) = CFRunLoop::main() {
                main.wake_up();
            }
        }
    });
    let Some(main) = CFRunLoop::main() else { return };
    // SAFETY: the block takes what an observer's does, is copied by the
    // observer, and runs on the main thread, where it is let go of too. The
    // mode is the framework's constant.
    unsafe {
        let observer = CFRunLoopObserver::with_handler(
            None,
            CFRunLoopActivity::BeforeWaiting.0,
            false,
            CFIndex::MAX,
            Some(&block),
        );
        main.add_observer(observer.as_deref(), kCFRunLoopCommonModes);
    }
    main.wake_up();
}

/// A timer of the main run loop, which fires once. Dropped, or set again, it
/// does not fire for what it was set for.
#[derive(Default)]
pub struct Timer(RefCell<Option<Retained<NSTimer>>>);

impl std::fmt::Debug for Timer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Timer").field(&self.is_set()).finish()
    }
}

impl Timer {
    /// Runs `f` once `after` has passed, in place of what was waited for.
    pub fn set(&self, _main: MainThreadMarker, after: Duration, f: impl FnOnce() + 'static) {
        self.stop();
        let f = Rc::new(Cell::new(Some(f)));
        let block = RcBlock::new(move |_| {
            if let Some(f) = f.take() {
                f();
            }
        });
        // SAFETY: the block stays on the main thread: the timer is added to
        // that thread's run loop, which calls it and lets go of it.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_repeats_block(after.as_secs_f64(), false, &block)
        };
        // SAFETY: the mode is the framework's constant.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        self.0.replace(Some(timer));
    }

    /// Stops waiting.
    pub fn stop(&self) {
        if let Some(timer) = self.0.take() {
            timer.invalidate();
        }
    }

    /// Whether it waits, and has not fired.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.0.borrow().as_ref().is_some_and(|timer| timer.isValid())
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.stop();
    }
}
