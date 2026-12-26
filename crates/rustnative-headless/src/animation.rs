//! Animation on the headless model: `rustnative_core`'s [`Timeline`], timed
//! by the application's virtual clock.
//!
//! What a transition or an animation shows is held beside the realized tree
//! and never changes it, as on every backend: the realized rectangles stay
//! where layout put them, and [`crate::HeadlessApp::drawn_rect`] and
//! [`crate::HeadlessApp::animated`] answer for what is drawn meanwhile.

use std::time::Duration;

use rustnative_core::{
    AnimatedOverrides, AnimatedProperty, AnimatedValue, AnimationOwner, AnimationRequest, Finished,
    Frame, MotionPreference, NodeId, NodeTransition, Point, Timeline, Transition,
};

use crate::tree::{HeadlessTree, RealizedNode};

/// The time between two frames while anything animates: 60 Hz.
pub const FRAME: Duration = Duration::from_nanos(16_666_667);

/// A property a render or a layout changed, to be moved there.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Change {
    pub(crate) node: NodeId,
    pub(crate) property: AnimatedProperty,
    pub(crate) from: AnimatedValue,
    pub(crate) to: AnimatedValue,
    pub(crate) transition: Transition,
}

/// The value the realized tree gives `property`.
fn realized(node: &RealizedNode, property: AnimatedProperty) -> Option<AnimatedValue> {
    Some(match property {
        AnimatedProperty::Position => AnimatedValue::Offset(Point::new(node.rect.x, node.rect.y)),
        AnimatedProperty::Size => AnimatedValue::Size(node.rect.size()),
        AnimatedProperty::Opacity => AnimatedValue::opacity(node.opacity),
        AnimatedProperty::Background => {
            AnimatedValue::Color(node.style.properties().background_override()?)
        }
        AnimatedProperty::Foreground => {
            AnimatedValue::Color(node.style.properties().foreground_override()?)
        }
        other => other.constant_rest()?,
    })
}

/// What realizing `old`, `moved` since by where its rectangle counts from,
/// again as `new` changed of the properties `declared` to move.
pub(crate) fn changes(
    old: &RealizedNode,
    moved: Point,
    new: &RealizedNode,
    declared: &[NodeTransition],
) -> Vec<Change> {
    let change = |declared: &NodeTransition| {
        let from = match declared.property {
            AnimatedProperty::Position => {
                AnimatedValue::Offset(Point::new(old.rect.x, old.rect.y).moved_by(moved))
            }
            property => realized(old, property)?,
        };
        let to = realized(new, declared.property)?;
        (from != to).then_some(Change {
            node: new.id,
            property: declared.property,
            from,
            to,
            transition: declared.transition,
        })
    };
    declared.iter().filter_map(change).collect()
}

/// What animates in one window.
#[derive(Debug, Default)]
pub(crate) struct Animator {
    timeline: Timeline,
    pub(crate) overrides: AnimatedOverrides,
    /// Asked for since the last realization, which may have made the nodes
    /// they name.
    pub(crate) requests: Vec<AnimationRequest>,
}

impl Animator {
    pub(crate) fn is_active(&self) -> bool {
        self.timeline.is_active()
    }

    /// Starts what the last realization of `tree` changed and what
    /// components asked for, at `now`.
    pub(crate) fn after_realize(
        &mut self,
        tree: &mut HeadlessTree,
        motion: MotionPreference,
        now: Duration,
    ) {
        self.timeline.set_motion_preference(motion);
        for (node, by) in tree.take_rebased() {
            self.timeline.move_position(node, by);
            self.overrides.move_position(node, by);
        }
        let (changes, removed) = tree.take_changes();
        for Change { node, property, from, to, transition } in changes {
            self.timeline.transition(node, property, from, to, transition, now);
            // Held where it was until the first frame moves it.
            self.overrides.set(node, property, self.timeline.current(node, property));
        }
        for node in removed {
            self.timeline.forget(node);
            self.overrides.forget(node);
        }
        for request in std::mem::take(&mut self.requests) {
            match request {
                AnimationRequest::Start { node, animation, owner } => {
                    let Some(target) = tree.get(node) else { continue };
                    let property = animation.property();
                    let current = realized(target, property);
                    let owner = AnimationOwner::Component(owner);
                    self.timeline.start(node, &animation, owner, current, now);
                }
                AnimationRequest::Cancel { node, property } => {
                    let running = self.timeline.running_id(node, property);
                    let stopped = running.and_then(|id| self.timeline.cancel(id));
                    self.apply(stopped);
                }
                AnimationRequest::CancelOwner(owner) => {
                    let stopped = self.timeline.cancel_owner(AnimationOwner::Component(owner));
                    self.apply(stopped);
                }
                // A kind this backend has not caught up with leaves the
                // property where the tree puts it.
                _ => {}
            }
        }
    }

    /// One frame, at `now`; returns the animations components started that
    /// ended with it.
    pub(crate) fn frame(&mut self, now: Duration) -> Vec<Finished> {
        let output = self.timeline.tick(now);
        self.apply(output.frames);
        let mut finished = output.finished;
        // A transition's end is the backend's own business.
        finished.retain(|ended| matches!(ended.owner, AnimationOwner::Component(_)));
        finished
    }

    fn apply(&mut self, frames: impl IntoIterator<Item = Frame>) {
        for frame in frames {
            self.overrides.set(frame.node, frame.property, frame.value);
        }
    }
}
