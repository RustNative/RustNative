//! Animation: a render or a layout finds the transitions it starts, the
//! window's `Timeline` runs them from the display's frames, and each frame's
//! values go to the views.
//!
//! No step touches a component except that an animation a component started
//! ends, which arrives as `Event::AnimationFinished`. With nothing animating
//! no frame is asked for.
//!
//! Geometry is animated in the coordinates views are *placed* at (after
//! right-to-left mirroring), since that is what a frame moves.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rustnative_core::{
    AnimatedProperty, AnimatedValue, AnimationOwner, AnimationRequest, Event, Frame, FrameClock,
    MotionPreference, NodeId, Point, Rect, Timeline, TransitionRequest, WindowId,
};

use super::{Registry, Renderer, Toolkit};
use crate::Error;

/// A monotonic clock for real frames, anchored at its creation.
#[derive(Debug)]
struct RealClock {
    epoch: Instant,
}

impl FrameClock for RealClock {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }
}

/// One window's animations.
pub struct AnimationState<T: Toolkit> {
    /// What runs.
    pub timeline: Timeline,
    clock: Box<dyn FrameClock>,
    /// What draws frames, while something animates.
    frames: Option<T::Frames>,
}

impl<T: Toolkit> Default for AnimationState<T> {
    fn default() -> Self {
        Self {
            timeline: Timeline::new(),
            clock: Box::new(RealClock { epoch: Instant::now() }),
            frames: None,
        }
    }
}

impl<T: Toolkit> std::fmt::Debug for AnimationState<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimationState")
            .field("active", &self.timeline.is_active())
            .finish_non_exhaustive()
    }
}

impl<T: Toolkit> AnimationState<T> {
    /// Replaces the clock that frames are timed by: how a test animates
    /// without waiting.
    pub fn set_clock(&mut self, clock: Box<dyn FrameClock>) {
        self.clock = clock;
    }
}

impl<T: Toolkit> Renderer<T> {
    /// Finds the geometry transitions a layout (placing views at `next`)
    /// starts, including matched geometry, and pins each at its start.
    /// `rebased` is the virtual lists whose origin it moved, and by how much
    /// that changed their items' rectangles.
    pub(super) fn collect_geometry_transitions(
        &mut self,
        next: &HashMap<NodeId, Rect>,
        rebased: &HashMap<NodeId, Point>,
    ) {
        let moved_by = |list: Option<NodeId>| {
            list.and_then(|list| rebased.get(&list)).copied().unwrap_or_default()
        };
        let mut geometry = Vec::new();
        for (id, new) in next {
            let Some(node) = self.snapshot.get(*id) else { continue };
            // The items did not move with their rectangles: where they were
            // is told in the new numbers.
            let moved = moved_by(node.parent);
            if moved != Point::default() {
                self.animated.move_position(*id, moved);
                self.rebased.push((*id, moved));
            }
            if node.transitions.is_empty() {
                continue;
            }
            let Some(previous) = self.placed.get(id).copied() else { continue };
            let at = Point::new(previous.x, previous.y).moved_by(moved);
            let previous = Rect::new(at.x, at.y, previous.width, previous.height);
            geometry.extend(self.animated.geometry_changes(node, previous, *new));
        }
        for matched in std::mem::take(&mut self.matched) {
            let Some(new) = next.get(&matched.node).copied() else { continue };
            let from = matched.from;
            // In the numbers of the list it left.
            let at = Point::new(from.x, from.y).moved_by(moved_by(matched.parent));
            let request = |property, from, to| TransitionRequest {
                node: matched.node,
                property,
                from,
                to,
                transition: matched.transition,
            };
            geometry.push(request(
                AnimatedProperty::Position,
                AnimatedValue::Offset(at),
                AnimatedValue::Offset(Point::new(new.x, new.y)),
            ));
            geometry.push(request(
                AnimatedProperty::Size,
                AnimatedValue::Size(from.size()),
                AnimatedValue::Size(new.size()),
            ));
        }
        for request in &geometry {
            self.animated.set(request.node, request.property, Some(request.from));
        }
        self.pending_transitions.extend(geometry);
    }

    /// A property's value right now: what animates it, or what the tree and
    /// the layout say. An animation a component asks for starts from it.
    #[must_use]
    pub fn current_value(&self, node: NodeId, property: AnimatedProperty) -> Option<AnimatedValue> {
        let animated = self.animated.get(node);
        let rendered = self.snapshot.get(node)?;
        let placed = || self.placed.get(&node).copied();
        let style = rendered.visual_style.properties();
        Some(match property {
            AnimatedProperty::Position => {
                let rect = placed()?;
                AnimatedValue::Offset(animated.position.unwrap_or(Point::new(rect.x, rect.y)))
            }
            AnimatedProperty::Size => {
                AnimatedValue::Size(animated.size.unwrap_or(placed()?.size()))
            }
            AnimatedProperty::Translation => {
                AnimatedValue::Offset(animated.translation.unwrap_or_default())
            }
            AnimatedProperty::Opacity => {
                AnimatedValue::Scalar(animated.opacity.unwrap_or(rendered.opacity))
            }
            AnimatedProperty::Background => {
                AnimatedValue::Color(animated.background.or(style.background_override())?)
            }
            AnimatedProperty::Foreground => {
                AnimatedValue::Color(animated.foreground.or(style.foreground_override())?)
            }
            // A property these backends do not realize: nothing to start from.
            _ => return None,
        })
    }

    /// Applies one frame to its view, if anything changed.
    fn apply_frame(&mut self, frame: &Frame) {
        if !self.animated.set(frame.node, frame.property, frame.value) {
            return;
        }
        match frame.property {
            AnimatedProperty::Position | AnimatedProperty::Size | AnimatedProperty::Translation => {
                self.place_node(frame.node);
            }
            AnimatedProperty::Opacity => {
                let Some(node) = self.snapshot.get(frame.node) else { return };
                let opacity = self.animated.get(frame.node).opacity.unwrap_or(node.opacity);
                if let Some(object) = self.objects.get(frame.node) {
                    self.toolkit.set_opacity(object, opacity);
                }
            }
            AnimatedProperty::Background | AnimatedProperty::Foreground => {
                if let Some(node) = self.snapshot.get(frame.node).cloned() {
                    self.paint(&node);
                }
            }
            _ => {}
        }
    }
}

impl<T: Toolkit> Registry<T> {
    /// Starts the transitions the last render or layout found, forgets the
    /// animations of removed nodes, and starts or stops the frames.
    pub(super) fn after_animation_change(&mut self, window: WindowId) {
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        let (renderer, animation) = (&mut runtime.renderer, &mut runtime.animation);
        let now = animation.clock.now();
        for (node, by) in std::mem::take(&mut renderer.rebased) {
            animation.timeline.move_position(node, by);
        }
        for request in std::mem::take(&mut renderer.pending_transitions) {
            if let Some(frame) = animation.timeline.request(&request, now) {
                renderer.apply_frame(&frame);
            }
        }
        for node in std::mem::take(&mut renderer.removed_nodes) {
            animation.timeline.forget(node);
        }
        self.sync_frames(window);
    }

    /// Applies what components asked to animate during the dispatch that just
    /// finished.
    pub(super) fn apply_animation_requests(&mut self, window: WindowId) {
        let requests =
            self.with_application(|application| application.take_animation_requests(window));
        if requests.is_empty() {
            return;
        }
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        let (renderer, animation) = (&mut runtime.renderer, &mut runtime.animation);
        let now = animation.clock.now();
        for request in requests {
            match request {
                AnimationRequest::Start { node, animation: asked, owner } => {
                    if !renderer.snapshot.contains(node) {
                        continue;
                    }
                    let current = renderer.current_value(node, asked.property());
                    let owner = AnimationOwner::Component(owner);
                    animation.timeline.start(node, &asked, owner, current, now);
                }
                AnimationRequest::Cancel { node, property } => {
                    if let Some(id) = animation.timeline.running_id(node, property)
                        && let Some(frame) = animation.timeline.cancel(id)
                    {
                        renderer.apply_frame(&frame);
                    }
                }
                AnimationRequest::CancelOwner(owner) => {
                    let owner = AnimationOwner::Component(owner);
                    for frame in animation.timeline.cancel_owner(owner) {
                        renderer.apply_frame(&frame);
                    }
                }
                // A kind this backend does not know leaves the property where
                // the tree puts it.
                _ => {}
            }
        }
        self.sync_frames(window);
    }

    /// One frame: advances the timeline, applies what moved, and tells
    /// components what ended.
    pub(super) fn animation_frame(&mut self, window: WindowId) -> Result<(), Error> {
        rustnative_core::perf::frame();
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let now = runtime.animation.clock.now();
        let output = runtime.animation.timeline.tick(now);
        for frame in &output.frames {
            runtime.renderer.apply_frame(frame);
        }
        for finished in output.finished {
            // A transition's end is the backend's own business.
            if matches!(finished.owner, AnimationOwner::Component(_)) {
                let (target, property) = (finished.node, finished.property);
                self.dispatch(window, Event::AnimationFinished { target, property })?;
            }
        }
        self.sync_frames(window);
        Ok(())
    }

    /// Has the display's frames drawn while something animates, and not
    /// otherwise.
    fn sync_frames(&mut self, window: WindowId) {
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        if !runtime.animation.timeline.is_active() {
            runtime.animation.frames = None;
        } else if runtime.animation.frames.is_none() {
            runtime.animation.frames = Some(self.toolkit.frames(&runtime.root, window));
        }
    }

    /// Follows the system's reduced-motion setting in every window.
    pub fn set_motion_preference(&mut self, motion: MotionPreference) {
        self.motion = motion;
        for runtime in self.windows.values_mut() {
            runtime.animation.timeline.set_motion_preference(motion);
        }
    }
}
