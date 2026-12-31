//! The activity and process lifecycle on the portable lifecycle and
//! state-restoration contracts (`PLAN.md` Milestone 35;
//! `docs/android/lifecycle.md`).
//!
//! | Android | Portable |
//! |---|---|
//! | primary `onResume` | `Lifecycle::Resuming` |
//! | primary `onPause` | state flushed, then `Lifecycle::Suspending` |
//! | any activity's `onStop` | its window's state flushed, then `WindowLifecycle::Backgrounded` to that window |
//! | its `onStart` after a stop | `WindowLifecycle::Foregrounded` to that window |
//! | `onSaveInstanceState` | state flushed (the process may be killed next) |
//! | primary `onDestroy`, finishing | state flushed, `Lifecycle::Terminating`; the application ends |
//! | the run fails (`Backend::finish`) | the same, before its activities finish |
//! | another window's `onDestroy`, finishing | the window closes (`Application::close_window`) |
//! | `onDestroy`, not finishing (recreation) | the window's views go; the window, its components, and their state stay for the next activity |
//! | `onConfigurationChanged` | host traits re-read and the window relaid out (no recreation: the manifest handles every change in place) |
//! | `onTrimMemory(RUNNING_LOW, RUNNING_CRITICAL, MODERATE, COMPLETE)`, `onLowMemory` | `Lifecycle::LowMemory` |
//! | `onMultiWindowModeChanged` | `keys::WINDOW_MODE` |
//! | the window extensions' folding features | `keys::POSTURE` |
//! | a changed value has waited long enough | nothing: written on a thread, as `Application::save_when_due` decides |
//!
//! After process death the next process starts the application's `main`
//! again, whose state store restores what was flushed. Recents may ask it for
//! a window the application opened, whose task outlived the process; the
//! windows themselves did not, so that task ends and the launcher opens
//! instead ([`arriving`], L6-F68).
//!
//! The main thread waits for the disk only where Android waits for it: every
//! flush in the table but the last, each of which waits for the thread too
//! (`Application::flush_state`), so the newest value is written last.

// `ComponentCallbacks2` trim levels.
const TRIM_MEMORY_RUNNING_LOW: i32 = 10;
const TRIM_MEMORY_RUNNING_CRITICAL: i32 = 15;
const TRIM_MEMORY_MODERATE: i32 = 60;
const TRIM_MEMORY_COMPLETE: i32 = 80;

/// What the activity Android created stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// The primary window's: the application starts in it.
    Start,
    /// The running application's window.
    Attach(rustnative_core::WindowId),
    /// A window no running application has — it closed, or went with the
    /// last process: the activity ends, its task with it, and the launcher
    /// opens instead.
    Replace,
}

/// What an activity showing window `raw` (0: the launcher's) stands for.
/// `running` is whether an application runs, and `window` the one it has
/// under that number.
pub(crate) fn arriving(
    raw: u64,
    running: bool,
    window: Option<rustnative_core::WindowId>,
) -> Arrival {
    match (raw, running, window) {
        (0, false, _) => Arrival::Start,
        (0, true, _) => Arrival::Attach(rustnative_core::WindowId::PRIMARY),
        (_, true, Some(window)) => Arrival::Attach(window),
        (_, false, _) | (_, true, None) => Arrival::Replace,
    }
}

/// Whether a trim level asks the application to give memory back.
pub(crate) const fn is_low_memory(level: i32) -> bool {
    matches!(
        level,
        TRIM_MEMORY_RUNNING_LOW
            | TRIM_MEMORY_RUNNING_CRITICAL
            | TRIM_MEMORY_MODERATE
            | TRIM_MEMORY_COMPLETE
    )
}

#[cfg(target_os = "android")]
pub(crate) use platform::{save_when_due, step};

#[cfg(target_os = "android")]
mod platform {
    use std::time::Duration;

    use rustnative_core::{
        Application, Clock as _, Lifecycle, SystemClock, WindowId, WindowLifecycle,
    };

    use crate::Error;
    use crate::backend::Flow;
    use crate::protocol;
    use crate::registry::WindowRegistry;
    use crate::timers::{Timer, schedule};

    /// Has the application save what is due (`Application::save_when_due`,
    /// which decides when), and a timer ask again at the next time. After
    /// every piece of work.
    pub(crate) fn save_when_due(registry: &mut WindowRegistry) {
        let now = SystemClock.now();
        let next = registry.with_application(|application| application.save_when_due(now));
        let armed = registry.timers.iter().find_map(|(token, timer)| match timer {
            Timer::SaveState(at) => Some((*token, *at)),
            Timer::LongPress(_) | Timer::Announce(_) => None,
        });
        if armed.map(|(_, at)| at) == next {
            return;
        }
        if let Some((token, _)) = armed {
            // The looper still calls it, and nothing is found.
            registry.timers.remove(&token);
        }
        let Some(at) = next else { return };
        // Rounded up: one that fires early finds nothing due.
        let wait = at.saturating_sub(now) + Duration::from_millis(1);
        if let Err(error) = schedule(registry, Timer::SaveState(at), wait) {
            // None is armed, so the next work asks again.
            rustnative_core::log::error(&format!("no timer to save state: {error}"));
        }
    }

    /// One lifecycle step of `window`'s activity.
    pub(crate) fn step(
        registry: &mut WindowRegistry,
        window: WindowId,
        what: i32,
        argument: i32,
    ) -> Result<Flow, Error> {
        let primary = window == WindowId::PRIMARY;
        match what {
            protocol::LC_START => {
                let returning = registry.windows.get_mut(&window).is_some_and(|runtime| {
                    runtime.started = true;
                    runtime.hidden = false;
                    std::mem::take(&mut runtime.backgrounded)
                });
                // This activity can be seen again; its first start is its
                // creation, not a return.
                if returning {
                    // The person may have been in the device's settings.
                    registry.refresh_host_traits()?;
                    registry.window_lifecycle(window, WindowLifecycle::Foregrounded);
                }
            }
            protocol::LC_STOP => {
                if let Some(runtime) = registry.windows.get_mut(&window) {
                    runtime.started = false;
                    runtime.backgrounded = true;
                    runtime.hidden = true;
                }
                // This activity can no longer be seen, while the process
                // (and its other activities) may run on.
                registry.window_lifecycle(window, WindowLifecycle::Backgrounded);
            }
            protocol::LC_RESUME => {
                if primary {
                    registry.lifecycle(Lifecycle::Resuming)?;
                }
                registry.open_the_refused()?;
            }
            protocol::LC_PAUSE if primary => registry.lifecycle(Lifecycle::Suspending)?,
            // A key released while another window had the focus is up as well.
            protocol::LC_FOCUS if argument != 0 => {
                if let Some(runtime) = registry.windows.get_mut(&window) {
                    runtime.input.taken.clear();
                    runtime.input.tab_told = false;
                }
            }
            protocol::LC_SAVE => {
                if let Err(error) = registry.with_application(Application::flush_state) {
                    rustnative_core::log::error(&format!(
                        "state was not flushed before saving: {error}"
                    ));
                }
            }
            protocol::LC_DESTROY => registry.activity_gone(window),
            protocol::LC_DESTROY_FINISHING if primary => {
                registry.lifecycle(Lifecycle::Terminating)?;
                registry.close(window);
            }
            protocol::LC_DESTROY_FINISHING => {
                registry.with_application(|application| application.close_window(window));
                registry.close(window);
                registry.sync()?;
            }
            protocol::LC_CONFIGURATION => {
                registry.refresh_host_traits()?;
                registry.relayout(window)?;
            }
            protocol::LC_TRIM if super::is_low_memory(argument) => {
                registry.lifecycle(Lifecycle::LowMemory)?;
            }
            protocol::LC_LOW_MEMORY => registry.lifecycle(Lifecycle::LowMemory)?,
            protocol::LC_POSTURE => {
                crate::environment::window_changed(registry, window);
                registry.render(window)?;
            }
            protocol::LC_MULTI_WINDOW => {
                if let Some(traits) =
                    registry.windows.get_mut(&window).and_then(|runtime| runtime.traits.as_mut())
                {
                    traits.multi_window = argument != 0;
                }
                crate::environment::window_changed(registry, window);
                registry.render(window)?;
            }
            _ => {}
        }
        Ok(registry.flow())
    }
}

#[cfg(test)]
mod tests {
    // L6-F68: a second window's task, reopened from Recents in a new
    // process, started the application as its primary window. This tests the
    // decision alone: opening a second task from Recents needs a person.
    #[test]
    fn only_the_primary_windows_activity_starts_the_application() {
        use super::{Arrival, arriving};
        use rustnative_core::WindowId;
        assert_eq!(arriving(0, false, None), Arrival::Start);
        assert_eq!(arriving(2, false, None), Arrival::Replace);
        assert_eq!(arriving(2, true, None), Arrival::Replace);
        assert_eq!(arriving(0, true, None), Arrival::Attach(WindowId::PRIMARY));
        assert_eq!(
            arriving(2, true, Some(WindowId::PRIMARY)),
            Arrival::Attach(WindowId::PRIMARY),
            "the window the application has under that id"
        );
    }

    #[test]
    fn only_pressure_levels_are_low_memory() {
        assert!(super::is_low_memory(10));
        assert!(super::is_low_memory(80));
        // UI_HIDDEN and BACKGROUND are not pressure: suspension covered them.
        assert!(!super::is_low_memory(20));
        assert!(!super::is_low_memory(40));
    }
}
