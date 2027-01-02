//! Where the primary window was when it last closed, and where it opens.
//!
//! It is kept with the application's own state, under the key that every
//! backend uses, as the frame in the system's coordinates. The system could
//! keep it by itself, in the person's preferences for the application; then
//! an application with its state elsewhere, or with none, would not have its
//! say.

use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use rustnative_apple::runtime::{Registry, best_effort};
use rustnative_core::{ServiceError, StateStore};

use super::window::RnWindow;
use super::{AppKit, Presence};

const KEY: &str = "rust-native/window-placement/primary";

/// What is known of the last run's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Saved {
    /// It was there.
    At(NSRect),
    /// Nothing.
    Never,
    /// There is something that cannot be read now, which is to stay.
    Unread,
}

fn encode(frame: NSRect) -> Vec<u8> {
    let NSRect { origin, size } = frame;
    format!("{} {} {} {}", origin.x, origin.y, size.width, size.height).into_bytes()
}

fn decode(bytes: &[u8]) -> Option<NSRect> {
    let text = std::str::from_utf8(bytes).ok()?;
    let parts: Vec<f64> = text
        .split(' ')
        .map(|part| part.parse().ok().filter(|part: &f64| part.is_finite()))
        .collect::<Option<_>>()?;
    let [x, y, width, height] = parts[..] else { return None };
    (width >= 1.0 && height >= 1.0)
        .then(|| NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)))
}

fn store_of(registry: &Registry<AppKit>) -> Option<std::sync::Arc<dyn StateStore>> {
    registry.with_application(|application| application.services().state_store().cloned())
}

/// Where the primary window was.
pub(crate) fn saved(registry: &Registry<AppKit>) -> Saved {
    let Some(store) = store_of(registry) else { return Saved::Never };
    match store.load(KEY) {
        Ok(saved) => saved.as_deref().and_then(decode).map_or(Saved::Never, Saved::At),
        Err(error) => {
            best_effort(
                Err::<(), _>(error),
                "reading the window's saved placement",
                "it opens at its default place, and what is saved is kept",
            );
            Saved::Unread
        }
    }
}

/// Keeps where `window`, the primary one, is as it closes.
pub(crate) fn save(registry: &Registry<AppKit>, window: &RnWindow) {
    let Some(store) = store_of(registry) else { return };
    // A store that panics is one that refuses: the window still goes.
    let saved = rustnative_core::panic::guarded("a save", true, || {
        store.save(KEY, &encode(window.usual_frame()))
    });
    best_effort(
        saved.unwrap_or_else(|panic| Err(ServiceError::from_error(panic))),
        "saving the window placement",
        "the window opens at its default place next time",
    );
}

/// Puts `window` at `frame`, if that is on a screen that is there now, and
/// otherwise leaves it where it is, in that size.
pub(crate) fn restore(window: &RnWindow, frame: NSRect, presence: Presence, mtm: MainThreadMarker) {
    let screens: Vec<NSRect> = match presence {
        Presence::Seen => NSScreen::screens(mtm).iter().map(|it| it.visibleFrame()).collect(),
        Presence::Unseen => Vec::new(),
    };
    if let Some(frame) = on_screen(frame, &screens) {
        window.setFrame_display(frame, false);
        return;
    }
    let origin = window.frame().origin;
    let size = screens.first().map_or(frame.size, |screen| fits(frame.size, screen.size));
    window.setFrame_display(NSRect::new(origin, size), false);
    if presence == Presence::Seen {
        window.center();
    }
}

fn fits(size: NSSize, within: NSSize) -> NSSize {
    NSSize::new(size.width.min(within.width), size.height.min(within.height))
}

/// `frame` where it is on one of `screens` with enough of its title bar to
/// take hold of, and no larger than that.
fn on_screen(frame: NSRect, screens: &[NSRect]) -> Option<NSRect> {
    /// The height of a title bar, and a width that a hand finds.
    const HOLD: NSSize = NSSize::new(80.0, 28.0);
    let top = frame.origin.y + frame.size.height;
    screens.iter().find_map(|screen| {
        let left = frame.origin.x.max(screen.origin.x);
        let right = (frame.origin.x + frame.size.width).min(screen.origin.x + screen.size.width);
        let held = right - left >= HOLD.width.min(frame.size.width)
            && top <= screen.origin.y + screen.size.height
            && top - HOLD.height >= screen.origin.y;
        held.then(|| {
            let size = fits(frame.size, screen.size);
            NSRect::new(NSPoint::new(frame.origin.x, top - size.height), size)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn a_placement_is_read_as_it_was_written_and_nothing_else_is() {
        let frame = rect(-12.5, 40.0, 640.0, 480.5);
        assert_eq!(decode(&encode(frame)), Some(frame));
        for broken in ["", "1 2 3", "1 2 3 4 5", "a b c d", "1 2 0 4", "1 2 NaN 4", "1 2 inf 4"] {
            assert_eq!(decode(broken.as_bytes()), None, "{broken:?}");
        }
    }

    #[test]
    fn a_window_opens_where_a_hand_can_take_hold_of_it() {
        let screens = [rect(0.0, 0.0, 1000.0, 800.0), rect(1000.0, 0.0, 500.0, 400.0)];
        let there = rect(1100.0, 50.0, 300.0, 200.0);
        assert_eq!(on_screen(there, &screens), Some(there), "on the second screen");
        // That screen is gone, or the title bar is above, below, or beside.
        assert_eq!(on_screen(there, &screens[..1]), None);
        assert_eq!(on_screen(rect(10.0, 700.0, 300.0, 200.0), &screens), None);
        assert_eq!(on_screen(rect(10.0, -190.0, 300.0, 200.0), &screens), None);
        assert_eq!(on_screen(rect(-250.0, 10.0, 300.0, 200.0), &screens), None);
        // One from a larger screen is made to fit, under the same title bar.
        assert_eq!(
            on_screen(rect(0.0, -100.0, 1200.0, 900.0), &screens),
            Some(rect(0.0, 0.0, 1000.0, 800.0))
        );
    }
}
