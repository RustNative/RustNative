//! Time-based animation: what can animate, how it moves, and the timeline
//! that turns declarations into per-frame values.
//!
//! # Animation is not a rerender
//!
//! `PLAN.md`'s animation milestone states the constraint this module is
//! built around: *"Animations must not turn into full component rerenders
//! on every frame. Frame updates should target only the native properties
//! that need to change."*
//!
//! So an animation never touches component state. A [`Timeline`] holds the
//! running animations for one window, is advanced by a frame signal, and
//! produces [`Frame`]s — "this node's opacity is now 0.4" — that a backend
//! applies directly to native objects. The declarative tree is untouched
//! from the first frame to the last.
//!
//! # Two ways to animate
//!
//! - **Transitions** are declarative: a node says *how* a property should
//!   move ([`Node::with_transition`](crate::Node::with_transition)), and
//!   whenever a render changes that property the backend animates from the
//!   value currently on screen to the new one. Interrupting an in-flight
//!   transition retargets it from where it is now, so a value never jumps.
//! - **Explicit animations** are imperative: a component asks for one
//!   through [`ComponentContext::animations`](crate::ComponentContext::animations)
//!   and can cancel it by node and property. They belong to the component
//!   that started them and are cancelled when it unmounts, exactly like
//!   tasks.
//!
//! # Time comes from outside
//!
//! [`Timeline::tick`] is *given* the current time rather than reading a
//! clock, and a [`FrameClock`] supplies it at runtime. That is what makes
//! every behavior here — easing curves, spring settling, retargeting,
//! repeats — testable without waiting for real frames (see
//! [`ManualFrameClock`]).
//!
//! # Reduced motion
//!
//! A person who has asked their system for less motion gets it: with
//! [`MotionPreference::Reduced`], a transition completes on its first
//! frame, and an explicit animation does whatever its
//! [`ReducedMotion`] says. Turned on while something moves, it ends that
//! on the next frame too.

mod changes;
mod matched;
mod overrides;
mod timeline;

pub use changes::TransitionRequest;
pub use matched::{MatchedGeometry, matched_geometry, matched_geometry_of};
pub use overrides::{AnimatedOverrides, NodeOverrides};
pub use timeline::{Finished, Frame, TickOutput, Timeline};

pub use crate::motion::{
    AnimatedProperty, AnimatedValue, Animation, AnimationId, AnimationOwner, Easing, Fill,
    MotionPreference, ReducedMotion, Repeat, Transition,
};

use std::time::Duration;

/// A source of frame times.
///
/// The backend's real clock reads a monotonic timer; [`ManualFrameClock`]
/// is told what time it is, which is what makes animation behavior
/// testable to the nanosecond.
pub trait FrameClock: std::fmt::Debug {
    /// The time now, on a monotonic clock whose origin does not matter.
    fn now(&self) -> Duration;
}

/// A [`FrameClock`] that only moves when told to.
#[derive(Debug, Default, Clone)]
pub struct ManualFrameClock {
    /// In nanoseconds: enough for more than five centuries.
    now: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl ManualFrameClock {
    /// A clock at zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves the clock forward by `delta`.
    pub fn advance(&self, delta: Duration) {
        let nanos = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        self.now.fetch_add(nanos, std::sync::atomic::Ordering::Relaxed);
    }

    /// Sets the clock to `now`.
    pub fn set(&self, now: Duration) {
        let nanos = u64::try_from(now.as_nanos()).unwrap_or(u64::MAX);
        self.now.store(nanos, std::sync::atomic::Ordering::Relaxed);
    }
}

impl FrameClock for ManualFrameClock {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.now.load(std::sync::atomic::Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_clock_only_moves_when_told_to() {
        let clock = ManualFrameClock::new();
        assert_eq!(clock.now(), Duration::ZERO);
        clock.advance(Duration::from_millis(16));
        clock.advance(Duration::from_millis(16));
        assert_eq!(clock.now(), Duration::from_millis(32));
        clock.set(Duration::from_secs(1));
        assert_eq!(clock.now(), Duration::from_secs(1));
        // L3-F45: a 60 Hz frame is not a whole number of milliseconds.
        clock.advance(Duration::from_micros(16_667));
        assert_eq!(clock.now(), Duration::from_micros(1_016_667));
    }
}
