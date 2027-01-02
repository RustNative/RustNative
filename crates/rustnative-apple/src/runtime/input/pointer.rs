//! Pointer, touch, pen, hover, and wheel input for nodes that declared
//! interest in it (`rustnative_core::InputInterest`).
//!
//! The toolkit hands every event of a window here before a view sees it. The
//! sample is delivered to the nearest node under it that wants it, as pointer
//! events, to its gesture recognizer, or both. Nothing is used up except a
//! scroll that a node took, so the toolkit's own views behave as they would
//! without the framework.

use std::time::Duration;

use rustnative_core::{
    Event, Gesture, GestureConflict, GesturePhase, GestureRecognizer, InputInterest, InputRequest,
    KeyModifiers, NodeId, Point, PointerButton, PointerButtons, PointerEvent, PointerKind,
    PointerPhase, Scalar, WheelDelta, WheelRemainder, WindowId, Winner,
};

use super::super::{Registry, Toolkit, WindowRuntime, Work, post, scrolls};
use crate::Error;

/// Which node a contact is routed to, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    pub(super) node: NodeId,
    /// Taken by the backend for one press, ending with it; otherwise asked
    /// for by a component, ending when it releases.
    implicit: bool,
}

/// The mouse's pointer id.
const MOUSE: u32 = 0;
/// A pen's pointer id.
const PEN: u32 = 1;
/// Fingers are numbered from here.
const FIRST_TOUCH: u32 = 16;

/// A sample of a contact, in the coordinates of the window's root.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// What the contact did.
    pub phase: PointerPhase,
    /// Which finger it is, by a number the toolkit gives each while it
    /// touches; `None` for a mouse or a pen.
    pub contact: Option<usize>,
    /// What points.
    pub kind: PointerKind,
    /// Where, across.
    pub x: f64,
    /// Where, down.
    pub y: f64,
    /// The button that was pressed or let go.
    pub button: Option<PointerButton>,
    /// Whether the system says that some button is held: one whose release
    /// went unheard is forgotten by the next sample that says none is.
    pub held: bool,
    /// The keys held with it.
    pub modifiers: KeyModifiers,
    /// How hard it presses, from 0 to 1.
    pub pressure: Option<f32>,
    /// A pen's tilt from upright along x and y, in degrees.
    pub tilt: Option<(f32, f32)>,
    /// A pen's turn about its axis, in degrees.
    pub rotation: Option<f32>,
}

/// What the pointer did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pointer {
    /// A contact moved, pressed, or let go.
    Sample(Sample),
    /// The pointer left the window.
    Left,
    /// It scrolled at a place.
    Scroll {
        /// Where, across.
        x: f64,
        /// Where, down.
        y: f64,
        /// How far.
        by: Scrolled,
    },
    /// Two fingers on a trackpad pinched at a place, where the system itself
    /// tells the two apart from a scroll.
    Pinch {
        /// Where, across.
        x: f64,
        /// Where, down.
        y: f64,
        /// How far the pinch has come.
        phase: GesturePhase,
        /// By how much of its size the content grew since the last one.
        by: f64,
    },
}

/// A scroll in reading direction (positive y scrolls down), as fine as the
/// device tells it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scrolled {
    /// In the units of [`WheelDelta::Lines`].
    Lines(f64, f64),
    /// In the units of [`WheelDelta::Pixels`].
    Pixels(f64, f64),
}

impl Scrolled {
    /// What a component is told, with what `remainder` had; nothing while it
    /// is less than one unit.
    pub fn delta(self, remainder: &mut WheelRemainder) -> Option<WheelDelta> {
        match self {
            Self::Lines(x, y) => remainder.add(x, y).map(|(x, y)| WheelDelta::Lines { x, y }),
            Self::Pixels(x, y) => remainder.add(x, y).map(|(x, y)| WheelDelta::Pixels { x, y }),
        }
    }
}

/// The buttons held after a `phase` of `button`, when before it `held` were.
#[must_use]
pub fn held_after(
    held: PointerButtons,
    phase: PointerPhase,
    button: Option<PointerButton>,
) -> PointerButtons {
    match (phase, button) {
        (PointerPhase::Down, Some(button)) => held.with(button),
        (PointerPhase::Up, Some(released)) => [
            PointerButton::Primary,
            PointerButton::Secondary,
            PointerButton::Middle,
            PointerButton::Back,
            PointerButton::Forward,
        ]
        .into_iter()
        .filter(|button| *button != released && held.contains(*button))
        .fold(PointerButtons::none(), PointerButtons::with),
        (PointerPhase::Cancel, _) => PointerButtons::none(),
        _ => held,
    }
}

impl<T: Toolkit> WindowRuntime<T> {
    /// The nearest node at or above `start` whose interest satisfies `wants`.
    pub(super) fn interested(
        &self,
        start: Option<NodeId>,
        wants: impl Fn(InputInterest) -> bool,
    ) -> Option<NodeId> {
        let up = |id: NodeId| self.renderer.snapshot.get(id);
        std::iter::successors(start.and_then(up), |node| node.parent.and_then(up))
            .find(|node| wants(node.input))
            .map(|node| node.id)
    }

    /// The node realized by the deepest view at `(x, y)` in the root.
    pub(super) fn node_at(&self, x: f64, y: f64) -> Option<NodeId> {
        self.renderer.toolkit.hit(&self.root, (x, y), &self.renderer.objects)
    }

    /// `(x, y)` in the root, in `node`'s own coordinates.
    pub(super) fn local(&self, node: NodeId, x: f64, y: f64) -> Point {
        let object = self.renderer.objects.get(node);
        let (x, y) =
            object.map_or((x, y), |it| self.renderer.toolkit.local(&self.root, it, (x, y)));
        #[allow(clippy::cast_possible_truncation, reason = "a place in or near one window")]
        Point::new(x.floor() as i32, y.floor() as i32)
    }

    /// Whether a container that scrolls is between `from`, or above it, and
    /// `stop`, which is not looked at.
    fn scrolls_between(&self, from: Option<NodeId>, stop: Option<NodeId>) -> bool {
        let up = |id: NodeId| self.renderer.snapshot.get(id);
        std::iter::successors(from.and_then(up), |node| node.parent.and_then(up))
            .take_while(|node| Some(node.id) != stop)
            .any(scrolls)
    }

    fn interest(&self, node: NodeId) -> InputInterest {
        self.renderer.snapshot.get(node).map(|node| node.input).unwrap_or_default()
    }

    /// Forgets the input of nodes a render removed.
    pub(in super::super) fn prune(&mut self) {
        let snapshot = &self.renderer.snapshot;
        let input = &mut self.input;
        input.captures.retain(|_, capture| snapshot.contains(capture.node));
        input.recognizers.retain(|id, _| snapshot.contains(*id));
        input.carets.retain(|id, _| snapshot.contains(*id));
        input.hover = input.hover.filter(|id| snapshot.contains(*id));
        input.dragged_over = input.dragged_over.filter(|id| snapshot.contains(*id));
        input.pinched = input.pinched.filter(|(id, _)| snapshot.contains(*id));
        input.focused = input.focused.filter(|id| snapshot.contains(*id));
    }
}

impl<T: Toolkit> Registry<T> {
    /// Routes one pointer event. Returns whether it is used up: the toolkit
    /// leaves it alone then.
    ///
    /// # Errors
    ///
    /// What a component did with it could not be realized.
    pub fn pointer(&mut self, window: WindowId, pointer: Pointer) -> Result<bool, Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(false) };
        match pointer {
            Pointer::Left => {
                self.set_hover(window, None)?;
                Ok(false)
            }
            Pointer::Scroll { x, y, by } => {
                let under = runtime.node_at(x, y);
                let Some(target) = runtime.interested(under, InputInterest::wants_wheel) else {
                    return Ok(false);
                };
                // A nearer container scrolls, as it would without the
                // framework.
                if runtime.scrolls_between(under, Some(target)) {
                    return Ok(false);
                }
                if let Some(delta) = by.delta(&mut runtime.input.wheel) {
                    self.dispatch(window, Event::Wheel { target, delta })?;
                }
                Ok(true)
            }
            Pointer::Pinch { x, y, phase, by } => {
                self.pinch(window, (x, y), phase, by).map(|()| false)
            }
            Pointer::Sample(sample) => self.sample(window, sample).map(|()| false),
        }
    }

    /// A pinch is the node's that it began over, until it ends.
    fn pinch(
        &mut self,
        window: WindowId,
        (x, y): (f64, f64),
        phase: GesturePhase,
        by: f64,
    ) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        if phase == GesturePhase::Began {
            let under = runtime.node_at(x, y);
            let target = runtime.interested(under, InputInterest::wants_gestures);
            runtime.input.pinched = target.map(|target| (target, 1.0));
        }
        let Some((target, scale)) = &mut runtime.input.pinched else { return Ok(()) };
        *scale = (*scale * (1.0 + by)).max(0.01);
        let (target, scale) = (*target, *scale);
        if matches!(phase, GesturePhase::Ended | GesturePhase::Cancelled) {
            runtime.input.pinched = None;
        }
        let center = runtime.local(target, x, y);
        #[allow(clippy::cast_possible_truncation, reason = "a scale between two fingers")]
        let scale = Scalar::new(scale as f32);
        let gesture = Gesture::Pinch { phase, scale, center };
        self.dispatch(window, Event::Gesture { target, gesture })
    }

    fn sample(&mut self, window: WindowId, sample: Sample) -> Result<(), Error> {
        let Sample { phase, contact, kind, x, y, button, .. } = sample;
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let pointer = match contact {
            Some(contact) => {
                let next = &mut runtime.input.next_contact;
                *runtime.input.contacts.entry(contact).or_insert_with(|| {
                    *next += 1;
                    FIRST_TOUCH + *next
                })
            }
            None if kind == PointerKind::Pen => PEN,
            None => MOUSE,
        };
        if phase == PointerPhase::Down {
            runtime.caret_moves();
        }
        let buttons = if contact.is_some() {
            // A finger is the primary button, for as long as it touches.
            held_after(PointerButtons::none().with(PointerButton::Primary), phase, button)
        } else {
            let held = runtime.input.held;
            let held = if phase == PointerPhase::Move && !sample.held {
                PointerButtons::none()
            } else {
                held
            };
            runtime.input.held = held_after(held, phase, button);
            runtime.input.held
        };
        let under = runtime.node_at(x, y);
        if phase == PointerPhase::Move && kind != PointerKind::Touch {
            let hover = runtime.interested(under, InputInterest::wants_pointer);
            self.set_hover(window, hover)?;
        }
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let captured = runtime.input.captures.get(&pointer).map(|capture| capture.node);
        let target = captured
            .or_else(|| runtime.interested(under, |it| it.wants_pointer() || it.wants_gestures()));
        if let Some(target) = target {
            let press = kind == PointerKind::Touch
                || (button == Some(PointerButton::Primary)
                    && runtime.interest(target).wants_gestures());
            if phase == PointerPhase::Down && captured.is_none() && press {
                let capture = Capture { node: target, implicit: true };
                runtime.input.captures.insert(pointer, capture);
            }
            let at = runtime.local(target, x, y);
            let time = runtime.input.epoch.elapsed();
            let mut event = PointerEvent::new(pointer, kind, at, time)
                .with_buttons(buttons)
                .with_modifiers(sample.modifiers);
            if let Some(button) = button {
                event = event.with_button(button);
            }
            if let Some(pressure) = sample.pressure {
                event = event.with_pressure(pressure);
            }
            if let Some((across, down)) = sample.tilt {
                event = event.with_tilt_xy(across, down);
            }
            if let Some(degrees) = sample.rotation {
                event = event.with_roll(degrees.to_radians());
            }
            self.deliver(window, target, phase, event)?;
        }
        let ended = match phase {
            PointerPhase::Up => contact.is_some() || buttons.is_empty(),
            PointerPhase::Cancel => true,
            PointerPhase::Down | PointerPhase::Move => false,
        };
        if let Some(runtime) = self.windows.get_mut(&window).filter(|_| ended) {
            let input = &mut runtime.input;
            if input.captures.get(&pointer).is_some_and(|capture| capture.implicit) {
                input.captures.remove(&pointer);
            }
            if let Some(contact) = contact {
                runtime.input.contacts.remove(&contact);
            }
        }
        Ok(())
    }

    fn set_hover(&mut self, window: WindowId, next: Option<NodeId>) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let previous = std::mem::replace(&mut runtime.input.hover, next);
        if previous == next {
            return Ok(());
        }
        if let Some(previous) = previous {
            self.dispatch(window, Event::PointerLeave { target: previous })?;
        }
        if let Some(next) = next {
            self.dispatch(window, Event::PointerEnter { target: next })?;
        }
        Ok(())
    }

    /// Delivers one sample: as a pointer event if the node wants pointers,
    /// and to its gesture recognizer if it wants gestures.
    fn deliver(
        &mut self,
        window: WindowId,
        target: NodeId,
        phase: PointerPhase,
        sample: PointerEvent,
    ) -> Result<(), Error> {
        let Some(runtime) = self.windows.get(&window) else { return Ok(()) };
        let node = runtime.renderer.snapshot.get(target);
        let wants = runtime.interest(target);
        // On a canvas it says which drawn region it is in, tested at the
        // center of its pixel.
        let region = node.and_then(|node| node.draw_list.as_ref()).and_then(|list| {
            let position = sample.position();
            #[allow(clippy::cast_precision_loss, reason = "a place inside one window")]
            let (x, y) = (position.x as f32 + 0.5, position.y as f32 + 0.5);
            list.hit_test(x, y)
        });
        let sample = if region.is_some() { sample.with_region(region) } else { sample };
        let above = node.and_then(|node| node.parent);
        let pan_winner = if runtime.scrolls_between(above, None) {
            rustnative_core::arbitrate(GestureConflict::ScrollVsPan, wants.policy())
        } else {
            Winner::Framework
        };
        if wants.wants_pointer() {
            let pointer = sample.clone();
            let event = match phase {
                PointerPhase::Down => Event::PointerDown { target, pointer },
                PointerPhase::Move => Event::PointerMove { target, pointer },
                PointerPhase::Up => Event::PointerUp { target, pointer },
                PointerPhase::Cancel => Event::PointerCancel { target, pointer },
            };
            self.dispatch(window, event)?;
        }
        if wants.wants_gestures() {
            let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
            let gestures =
                runtime.input.recognizers.entry(target).or_default().handle(phase, &sample);
            for gesture in gestures {
                // Inside a container that scrolls, a pan is the container's
                // unless the node's policy claims it.
                if matches!(gesture, Gesture::Pan { .. }) && !pan_winner.framework_reports() {
                    continue;
                }
                self.dispatch(window, Event::Gesture { target, gesture })?;
            }
            self.arm_long_press(window);
        }
        Ok(())
    }

    /// Waits for the earliest long press of any recognizer in the window.
    fn arm_long_press(&mut self, window: WindowId) {
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        let input = &runtime.input;
        input.long_press.stop();
        let now = input.epoch.elapsed();
        let next = input.recognizers.values().filter_map(GestureRecognizer::next_deadline).min();
        if let Some(deadline) = next {
            let wait = deadline.saturating_sub(now).max(Duration::from_millis(1));
            input.long_press.set(self.toolkit.main(), wait, move || {
                post::<T>(Work::LongPress(window));
            });
        }
    }

    /// The wait for a long press is over.
    pub(in super::super) fn long_press(&mut self, window: WindowId) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let now = runtime.input.epoch.elapsed();
        let mut fired = Vec::new();
        for (node, recognizer) in &mut runtime.input.recognizers {
            fired.extend(recognizer.tick(now).into_iter().map(|gesture| (*node, gesture)));
        }
        for (target, gesture) in fired {
            self.dispatch(window, Event::Gesture { target, gesture })?;
        }
        self.arm_long_press(window);
        Ok(())
    }
}

/// Applies what a component asked of a contact.
pub(super) fn apply_request<T: Toolkit>(runtime: &mut WindowRuntime<T>, request: &InputRequest) {
    let captures = &mut runtime.input.captures;
    match *request {
        InputRequest::CapturePointer { node, pointer_id }
            if runtime.renderer.snapshot.contains(node) =>
        {
            captures.insert(pointer_id, Capture { node, implicit: false });
        }
        InputRequest::ReleasePointer { node, pointer_id }
            if captures.get(&pointer_id).is_some_and(|capture| capture.node == node) =>
        {
            captures.remove(&pointer_id);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_is_held_from_its_press_to_its_release() {
        let none = PointerButtons::none();
        let back = held_after(none, PointerPhase::Down, Some(PointerButton::Back));
        assert_eq!(back, none.with(PointerButton::Back));
        let both = held_after(back, PointerPhase::Down, Some(PointerButton::Primary));
        assert_eq!(held_after(both, PointerPhase::Move, None), both);
        assert_eq!(held_after(both, PointerPhase::Up, Some(PointerButton::Primary)), back);
        assert!(held_after(back, PointerPhase::Up, Some(PointerButton::Back)).is_empty());
        assert!(held_after(both, PointerPhase::Cancel, None).is_empty());
    }

    #[test]
    fn a_scroll_is_told_in_whole_units() {
        let mut remainder = WheelRemainder::default();
        assert_eq!(Scrolled::Pixels(0.0, 0.4).delta(&mut remainder), None);
        assert_eq!(
            Scrolled::Pixels(0.0, 0.7).delta(&mut remainder),
            Some(WheelDelta::Pixels { x: 0, y: 1 })
        );
    }
}
