//! The frame signal: one thread that tells animating windows when to
//! produce their next frame.
//!
//! # Why a thread, and why only one
//!
//! Frames must arrive at the display's rhythm, and `DwmFlush` is what
//! Windows offers for that: it blocks until the compositor's next frame.
//! Blocking is exactly what a UI thread must not do, so the wait happens
//! here and the result is a posted message — never a sent one, so the UI
//! thread picks it up on its own terms, with no runtime borrowed.
//!
//! The compositor has no next frame while nothing on the screen changes, and
//! an animation need not change it: it waits before it begins, or its window
//! is covered. So `DwmFlush` is called on a second thread ([`Compositor`]), which
//! touches nothing of ours, and frames come without it while it waits.
//!
//! One thread serves every window in the process. It is created the first
//! time something animates and then **sleeps on a condition variable
//! whenever nothing is animating**: an idle application posts no messages
//! and burns no CPU, which is the difference between an animation system
//! and a busy loop.
//!
//! # Coalescing
//!
//! A window that has not yet handled its last frame message is not sent
//! another. If the UI thread falls behind (a long render, a modal loop),
//! frames are dropped rather than queued — the timeline is time-based, so
//! the next frame it *does* handle computes the right value for that
//! moment rather than replaying a backlog.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

use super::super::util::post;
use super::WM_FRAMEWORK_FRAME;

/// How long to wait between frames when the compositor cannot pace them
/// (`DwmFlush` failing, which it does when composition is off): 60 Hz.
const FALLBACK_FRAME: Duration = Duration::from_millis(16);

/// How long the first frame waits for a compositor that has nothing to compose:
/// longer than a frame of any display, so that one that does compose is never
/// overtaken. Until it answers, the next ones come each [`FALLBACK_FRAME`].
const STILL: Duration = Duration::from_millis(50);

/// The compositor's frames: the one thread of the process that waits for them,
/// one at a time and only when asked.
struct Compositor {
    ask: Sender<()>,
    composed: Receiver<bool>,
    /// Whether the thread still waits for the frame that was asked for last.
    waits: bool,
}

impl Compositor {
    /// `flush` waits for the next frame, and says whether there is one to wait
    /// for.
    fn new(flush: impl Fn() -> bool + Send + 'static) -> Self {
        let (ask, asked) = channel();
        let (answer, composed) = channel();
        let spawned = std::thread::Builder::new()
            .name("rustnative-compositor".to_owned())
            .spawn(move || while asked.recv().is_ok() && answer.send(flush()).is_ok() {});
        super::super::win32::best_effort(
            spawned.is_ok(),
            "spawn(compositor)",
            "animations do not keep to the display's rate",
        );
        Self { ask, composed, waits: false }
    }

    /// Waits for the next frame, but not for a compositor that stands still.
    fn wait(&mut self) {
        // An answer since the last wait is of a frame that has gone by.
        if self.composed.try_recv().is_ok() {
            self.waits = false;
        }
        let limit = if self.waits { FALLBACK_FRAME } else { STILL };
        self.waits = self.waits || self.ask.send(()).is_ok();
        match self.composed.recv_timeout(limit) {
            Ok(true) => self.waits = false,
            Err(RecvTimeoutError::Timeout) => {}
            Ok(false) | Err(RecvTimeoutError::Disconnected) => {
                self.waits = false;
                std::thread::sleep(FALLBACK_FRAME);
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Windows that want frames, by handle value.
    animating: HashSet<usize>,
    /// Windows with a frame message already posted and not yet handled.
    pending: HashSet<usize>,
}

/// The process-wide frame driver. See the module documentation.
pub(crate) struct FrameDriver {
    shared: Mutex<Shared>,
    wake: Condvar,
}

impl FrameDriver {
    fn instance() -> &'static Self {
        static DRIVER: OnceLock<FrameDriver> = OnceLock::new();
        DRIVER.get_or_init(|| Self { shared: Mutex::new(Shared::default()), wake: Condvar::new() })
    }

    /// Starts sending frames to `window`.
    fn start(&'static self, window: usize) {
        let mut shared = self.lock();
        if !shared.animating.insert(window) {
            return;
        }
        drop(shared);
        self.ensure_thread();
        self.wake.notify_all();
    }

    /// Stops sending frames to `window`.
    fn stop(&'static self, window: usize) {
        let mut shared = self.lock();
        shared.animating.remove(&window);
        shared.pending.remove(&window);
    }

    /// Records that `window` has handled the frame it was sent, so the next
    /// one may be posted.
    fn handled(&'static self, window: usize) {
        self.lock().pending.remove(&window);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ensure_thread(&'static self) {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let spawned = std::thread::Builder::new()
                .name("rustnative-frames".to_owned())
                .spawn(move || self.run());
            // Without the thread, animations simply never advance; every
            // value still reaches its target the moment something else
            // pumps a frame, and nothing else in the application is
            // affected.
            super::super::win32::best_effort(
                spawned.is_ok(),
                "spawn(frame driver)",
                "animations do not advance",
            );
        });
    }

    /// The frame loop: wait for something to animate, pace with the
    /// compositor, post.
    fn run(&'static self) {
        // `DwmFlush` returns an error when composition is unavailable.
        // SAFETY: takes no arguments.
        let mut compositor = Compositor::new(|| unsafe { DwmFlush() } == 0);
        loop {
            let targets = {
                let mut shared = self.lock();
                while shared.animating.is_empty() {
                    // Nothing is animating: sleep until something is. No
                    // timeout, so an idle application costs nothing.
                    shared =
                        self.wake.wait(shared).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                let targets: Vec<usize> =
                    shared.animating.difference(&shared.pending).copied().collect();
                for window in &targets {
                    shared.pending.insert(*window);
                }
                targets
            };

            for window in targets {
                // A UI thread registered `window` while it was alive; one
                // destroyed since then makes this fail, and goes.
                if !post(window as HWND, WM_FRAMEWORK_FRAME) {
                    self.stop(window);
                }
            }

            compositor.wait();
        }
    }
}

/// Starts frames for `window`.
pub(crate) fn start(window: HWND) {
    FrameDriver::instance().start(window as usize);
}

/// Stops frames for `window`.
pub(crate) fn stop(window: HWND) {
    FrameDriver::instance().stop(window as usize);
}

/// Whether `window` is currently being sent frames — the observable
/// "is anything still animating?" fact a test can assert on.
#[cfg(test)]
pub(crate) fn is_running(window: HWND) -> bool {
    FrameDriver::instance().lock().animating.contains(&(window as usize))
}

/// Records that `window` handled its frame.
pub(crate) fn handled(window: HWND) {
    FrameDriver::instance().handled(window as usize);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Found by the shared suites on a screen where nothing changed: `DwmFlush`
    // kept an animation waiting for 144 s.
    #[test]
    fn a_compositor_that_stands_still_holds_no_frame_back() {
        let (compose, composes) = channel::<()>();
        let (frame, frames) = channel();
        let _waits = std::thread::spawn(move || {
            let mut compositor = Compositor::new(move || composes.recv().is_ok());
            while frame.send(compositor.waits).is_ok() {
                compositor.wait();
            }
        });
        let next = || frames.recv_timeout(Duration::from_secs(20)).expect("a frame comes");
        assert!(!next(), "nothing is asked for before the first frame");
        for _ in 0..3 {
            assert!(next(), "it comes without the compositor");
        }
        // It answers from here on, and is heard.
        drop(compose);
        while next() {}
    }

    /// A compositor whose thread is the test.
    fn by_hand() -> (Compositor, Receiver<()>, Sender<bool>) {
        let ((ask, asked), (answer, composed)) = (channel(), channel());
        (Compositor { ask, composed, waits: false }, asked, answer)
    }

    #[test]
    fn the_compositor_is_asked_for_one_frame_at_a_time_and_only_for_one_that_is_wanted() {
        let (mut compositor, asked, answer) = by_hand();
        assert!(asked.try_recv().is_err(), "nobody waits for a frame");
        for _ in 0..3 {
            compositor.wait();
        }
        assert_eq!(asked.try_iter().count(), 1, "it is asked once while it stands still");
        answer.send(true).expect("it is heard");
        compositor.wait();
        assert_eq!(asked.try_iter().count(), 1, "and again after its answer");
    }

    #[test]
    fn an_answer_that_comes_late_is_not_the_next_frames() {
        let (mut compositor, _asked, answer) = by_hand();
        compositor.wait();
        answer.send(true).expect("it is heard");
        compositor.wait();
        assert!(compositor.waits, "the next frame has an answer of its own");
    }
}
