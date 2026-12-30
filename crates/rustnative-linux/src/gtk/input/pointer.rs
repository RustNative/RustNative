//! Pointer, touch, pen, hover, and wheel input for nodes that declared
//! interest in it (`rustnative_core::InputInterest`).
//!
//! One `GtkEventControllerLegacy` per window, in the capture phase, sees
//! every pointer event before any widget does. The sample is hit-tested
//! against GTK's own picking (`gtk_widget_pick`), walked up to the nearest
//! node that wants it, and delivered — as pointer events, to its gesture
//! recognizer, or both. Nothing is consumed except a wheel a node took, so
//! GTK's own widgets under the pointer behave exactly as they would
//! without the framework.
//!
//! | Portable | GDK |
//! |---|---|
//! | mouse, pointer id 0 | `GDK_SOURCE_MOUSE`, `_TOUCHPAD`, `_TRACKPOINT` button and motion events |
//! | touch, one pointer id per contact | touch events, one id per `GdkEventSequence` |
//! | pen, pointer id 1, with pressure | `GDK_SOURCE_PEN` events and their pressure axis |
//! | wheel lines (1/120 notch) | discrete scroll, and smooth scroll in wheel units |
//! | wheel pixels | smooth scroll in surface units (touchpads) |

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{
    Event, Gesture, GestureConflict, InputInterest, InputRequest, KeyModifiers, NodeId, Point,
    PointerButton, PointerButtons, PointerEvent, PointerKind, PointerPhase, WheelDelta,
    WheelRemainder, WindowId, Winner,
};

use super::super::backend::{Work, answer, post};
use super::super::layout_widget::RnLayout;
use super::super::registry::{WindowRegistry, WindowRuntime};
use super::keys;

/// Which node a contact is routed to, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Capture {
    pub(crate) node: NodeId,
    /// Taken by the backend for one press (every touch contact, and a
    /// press on a gesture-interested node), ending with it; otherwise
    /// requested by a component, ending when it releases.
    pub(crate) implicit: bool,
}

/// The mouse's pointer id.
pub(crate) const MOUSE: u32 = 0;
/// A pen's pointer id (a desktop has one pen at a time).
pub(crate) const PEN: u32 = 1;
/// Touch contacts are numbered from here.
const FIRST_TOUCH: u32 = 16;

/// What a GDK event says, in the window root's coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Raw {
    /// A contact sample.
    Sample {
        phase: PointerPhase,
        pointer: u32,
        sequence: Option<usize>,
        kind: PointerKind,
        x: f64,
        y: f64,
        button: Option<PointerButton>,
        buttons: PointerButtons,
        modifiers: KeyModifiers,
        pressure: Option<f64>,
        /// A pen's tilt from the surface normal along x and y, in degrees.
        tilt: Option<(f64, f64)>,
        /// A pen's rotation about its axis, in degrees.
        rotation: Option<f64>,
    },
    /// The pointer left the window.
    Left,
    /// A scroll at a point.
    Scroll { x: f64, y: f64, by: Scrolled },
}

/// A scroll in reading direction (positive y scrolls down), as fine as the
/// device tells it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Scrolled {
    /// In the units of [`WheelDelta::Lines`].
    Lines(f64, f64),
    /// In the units of [`WheelDelta::Pixels`].
    Pixels(f64, f64),
}

impl Scrolled {
    /// What a component is told, with what `remainder` had; nothing while it
    /// is less than one unit.
    pub(crate) fn delta(self, remainder: &mut WheelRemainder) -> Option<WheelDelta> {
        match self {
            Self::Lines(x, y) => remainder.add(x, y).map(|(x, y)| WheelDelta::Lines { x, y }),
            Self::Pixels(x, y) => remainder.add(x, y).map(|(x, y)| WheelDelta::Pixels { x, y }),
        }
    }
}

/// The legacy controller's handler.
pub(crate) fn legacy_event(
    window: WindowId,
    native: &gtk::Native,
    root: &RnLayout,
    event: &gdk::Event,
) -> glib::Propagation {
    let Some(raw) = translate(native, root, event) else {
        return glib::Propagation::Proceed;
    };
    answer(window, |registry| registry.pointer(window, raw)).unwrap_or(glib::Propagation::Proceed)
}

fn kind_of(event: &gdk::Event) -> PointerKind {
    match event.device().map(|device| device.source()) {
        Some(gdk::InputSource::Touchscreen) => PointerKind::Touch,
        Some(gdk::InputSource::Pen | gdk::InputSource::TabletPad) => PointerKind::Pen,
        _ => PointerKind::Mouse,
    }
}

fn button_of(number: u32) -> Option<PointerButton> {
    match number {
        1 => Some(PointerButton::Primary),
        2 => Some(PointerButton::Middle),
        3 => Some(PointerButton::Secondary),
        8 => Some(PointerButton::Back),
        9 => Some(PointerButton::Forward),
        _ => None,
    }
}

/// The buttons held in `state`. Back and Forward (buttons 8 and 9) have no
/// mask in GDK, whose `BUTTON4_MASK` and `BUTTON5_MASK` are X's old wheel
/// buttons; [`WindowRegistry::pointer`] adds them from their own presses
/// (L6-F41).
pub(crate) fn buttons_of(state: gdk::ModifierType) -> PointerButtons {
    let mut buttons = PointerButtons::none();
    for (mask, button) in [
        (gdk::ModifierType::BUTTON1_MASK, PointerButton::Primary),
        (gdk::ModifierType::BUTTON2_MASK, PointerButton::Middle),
        (gdk::ModifierType::BUTTON3_MASK, PointerButton::Secondary),
    ] {
        if state.contains(mask) {
            buttons = buttons.with(button);
        }
    }
    buttons
}

/// What a scroll event says.
fn scrolled(
    direction: gdk::ScrollDirection,
    (dx, dy): (f64, f64),
    wheel_units: bool,
) -> Option<Scrolled> {
    let notch = f64::from(WheelDelta::DETENT);
    Some(match direction {
        gdk::ScrollDirection::Up => Scrolled::Lines(0.0, -notch),
        gdk::ScrollDirection::Down => Scrolled::Lines(0.0, notch),
        gdk::ScrollDirection::Left => Scrolled::Lines(-notch, 0.0),
        gdk::ScrollDirection::Right => Scrolled::Lines(notch, 0.0),
        gdk::ScrollDirection::Smooth if wheel_units => Scrolled::Lines(dx * notch, dy * notch),
        gdk::ScrollDirection::Smooth => Scrolled::Pixels(dx, dy),
        _ => return None,
    })
}

fn translate(native: &gtk::Native, root: &RnLayout, event: &gdk::Event) -> Option<Raw> {
    let kind = kind_of(event);
    let at = || -> Option<(f64, f64)> {
        let (x, y) = event.position()?;
        let (surface_x, surface_y) = native.surface_transform();
        let point = crate::gtk::point(x - surface_x, y - surface_y);
        let local = native.compute_point(root, &point)?;
        Some((f64::from(local.x()), f64::from(local.y())))
    };
    let modifier = event.modifier_state();
    let sample = |phase: PointerPhase,
                  button: Option<PointerButton>,
                  pointer: u32,
                  sequence: Option<usize>| {
        let (x, y) = at()?;
        Some(Raw::Sample {
            phase,
            pointer,
            sequence,
            kind,
            x,
            y,
            button,
            buttons: buttons_of(modifier),
            modifiers: keys::modifiers(modifier),
            pressure: event.axis(gdk::AxisUse::Pressure),
            tilt: tilt_of(event),
            rotation: event.axis(gdk::AxisUse::Rotation),
        })
    };
    let mouse_or_pen = if kind == PointerKind::Pen { PEN } else { MOUSE };
    let sequence = || Some(event.event_sequence().as_ptr() as usize);
    match event.event_type() {
        gdk::EventType::ButtonPress => {
            let button = event
                .downcast_ref::<gdk::ButtonEvent>()
                .and_then(|event| button_of(event.button()));
            sample(PointerPhase::Down, button, mouse_or_pen, None)
        }
        gdk::EventType::ButtonRelease => {
            let number =
                event.downcast_ref::<gdk::ButtonEvent>().map_or(0, gdk::ButtonEvent::button);
            let (x, y) = at()?;
            Some(Raw::Sample {
                phase: PointerPhase::Up,
                pointer: mouse_or_pen,
                sequence: None,
                kind,
                x,
                y,
                button: button_of(number),
                buttons: buttons_of(modifier),
                modifiers: keys::modifiers(modifier),
                pressure: event.axis(gdk::AxisUse::Pressure),
                tilt: tilt_of(event),
                rotation: event.axis(gdk::AxisUse::Rotation),
            })
        }
        gdk::EventType::MotionNotify => sample(PointerPhase::Move, None, mouse_or_pen, None),
        gdk::EventType::TouchBegin => {
            sample(PointerPhase::Down, Some(PointerButton::Primary), 0, sequence())
        }
        gdk::EventType::TouchUpdate => sample(PointerPhase::Move, None, 0, sequence()),
        gdk::EventType::TouchEnd => {
            sample(PointerPhase::Up, Some(PointerButton::Primary), 0, sequence())
        }
        gdk::EventType::TouchCancel => sample(PointerPhase::Cancel, None, 0, sequence()),
        gdk::EventType::LeaveNotify => Some(Raw::Left),
        gdk::EventType::Scroll => {
            let scroll = event.downcast_ref::<gdk::ScrollEvent>()?;
            let (x, y) = at()?;
            let wheel_units = scroll.unit() == gdk::ScrollUnit::Wheel;
            let by = scrolled(scroll.direction(), scroll.deltas(), wheel_units)?;
            Some(Raw::Scroll { x, y, by })
        }
        _ => None,
    }
}

/// The buttons held after a `phase` of `button`, when `before` it `held`
/// were: GDK reports an event's state as it was before the event.
pub(crate) fn held_after(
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
        _ => held,
    }
}

/// The nearest node at or above `start` whose interest satisfies `wants`.
fn interested(
    runtime: &WindowRuntime,
    start: Option<NodeId>,
    wants: impl Fn(InputInterest) -> bool,
) -> Option<NodeId> {
    let snapshot = &runtime.renderer.snapshot;
    let mut current = start;
    while let Some(node) = current.and_then(|id| snapshot.get(id)) {
        if wants(node.input) {
            return Some(node.id);
        }
        current = node.parent;
    }
    None
}

/// The node realized by the deepest widget under `(x, y)` in the root.
fn node_at(runtime: &WindowRuntime, x: f64, y: f64) -> Option<NodeId> {
    let widget = runtime.root.pick(x, y, gtk::PickFlags::DEFAULT)?;
    runtime.renderer.registry.node_for_widget(&widget)
}

/// `(x, y)` in the root, in `node`'s widget's coordinates.
fn local(runtime: &WindowRuntime, node: NodeId, x: f64, y: f64) -> Point {
    let point = crate::gtk::point(x, y);
    let converted = runtime
        .renderer
        .widget(node)
        .and_then(|widget| runtime.root.compute_point(widget, &point))
        .unwrap_or(point);
    let (x, y) = crate::gtk::pixel(converted);
    Point::new(x, y)
}

/// Whether `node` sits inside a container that scrolls.
fn inside_scroll_container(runtime: &WindowRuntime, node: NodeId) -> bool {
    let snapshot = &runtime.renderer.snapshot;
    let mut current = snapshot.get(node).and_then(|node| node.parent);
    while let Some(parent) = current.and_then(|id| snapshot.get(id)) {
        if super::super::rendering::controls::scrolls(parent) {
            return true;
        }
        current = parent.parent;
    }
    false
}

/// A scroll container strictly between `from` (walking up) and `stop`.
fn scroll_container_below(runtime: &WindowRuntime, from: Option<NodeId>, stop: NodeId) -> bool {
    let snapshot = &runtime.renderer.snapshot;
    let mut current = from;
    while let Some(node) = current.and_then(|id| snapshot.get(id)) {
        if node.id == stop {
            return false;
        }
        if super::super::rendering::controls::scrolls(node) {
            return true;
        }
        current = node.parent;
    }
    false
}

impl WindowRegistry {
    /// Routes one pointer event. Returns whether GTK should also handle it.
    pub(crate) fn pointer(
        &mut self,
        window: WindowId,
        raw: Raw,
    ) -> Result<glib::Propagation, crate::Error> {
        let Some(runtime) = self.windows.get_mut(&window) else {
            return Ok(glib::Propagation::Proceed);
        };
        match raw {
            Raw::Left => {
                // A side button released outside is not heard of; better
                // forgotten than held for ever.
                runtime.input.side_buttons = PointerButtons::none();
                self.set_hover(window, None)?;
                Ok(glib::Propagation::Proceed)
            }
            Raw::Scroll { x, y, by } => {
                let under = node_at(runtime, x, y);
                let Some(target) = interested(runtime, under, InputInterest::wants_wheel) else {
                    return Ok(glib::Propagation::Proceed);
                };
                // A nearer scroll container scrolls, as it would without the
                // framework.
                if scroll_container_below(runtime, under, target) {
                    return Ok(glib::Propagation::Proceed);
                }
                if let Some(delta) = by.delta(&mut runtime.input.wheel) {
                    self.dispatch(window, Event::Wheel { target, delta })?;
                }
                Ok(glib::Propagation::Stop)
            }
            Raw::Sample {
                phase,
                pointer,
                sequence,
                kind,
                x,
                y,
                button,
                buttons,
                modifiers,
                pressure,
                tilt,
                rotation,
            } => {
                let pointer = match sequence {
                    Some(sequence) => {
                        let next = &mut runtime.input.next_sequence_id;
                        *runtime.input.sequences.entry(sequence).or_insert_with(|| {
                            let id = FIRST_TOUCH + *next;
                            *next += 1;
                            id
                        })
                    }
                    None => pointer,
                };
                if phase == PointerPhase::Down {
                    runtime.input.caret_moves();
                }
                let buttons = if sequence.is_none() {
                    if matches!(button, Some(PointerButton::Back | PointerButton::Forward)) {
                        runtime.input.side_buttons =
                            held_after(runtime.input.side_buttons, phase, button);
                    }
                    let side = [PointerButton::Back, PointerButton::Forward];
                    side.into_iter()
                        .filter(|button| runtime.input.side_buttons.contains(*button))
                        .fold(held_after(buttons, phase, button), PointerButtons::with)
                } else {
                    buttons
                };
                let under = node_at(runtime, x, y);
                if phase == PointerPhase::Move && kind != PointerKind::Touch {
                    let hover = interested(runtime, under, InputInterest::wants_pointer);
                    self.set_hover(window, hover)?;
                }
                let Some(runtime) = self.windows.get_mut(&window) else {
                    return Ok(glib::Propagation::Proceed);
                };
                let target =
                    runtime.input.captures.get(&pointer).map(|capture| capture.node).or_else(
                        || {
                            interested(runtime, under, |interest| {
                                interest.wants_pointer() || interest.wants_gestures()
                            })
                        },
                    );
                let Some(target) = target else {
                    if matches!(phase, PointerPhase::Up | PointerPhase::Cancel) {
                        forget_sequence(runtime, sequence);
                    }
                    return Ok(glib::Propagation::Proceed);
                };
                let wants = runtime
                    .renderer
                    .snapshot
                    .get(target)
                    .map(|node| node.input)
                    .unwrap_or_default();
                if phase == PointerPhase::Down
                    && !runtime.input.captures.contains_key(&pointer)
                    && (kind == PointerKind::Touch
                        || (button == Some(PointerButton::Primary) && wants.wants_gestures()))
                {
                    runtime
                        .input
                        .captures
                        .insert(pointer, Capture { node: target, implicit: true });
                }
                let mut sample = PointerEvent::new(
                    pointer,
                    kind,
                    local(runtime, target, x, y),
                    runtime.input.epoch.elapsed(),
                )
                .with_buttons(buttons)
                .with_modifiers(modifiers);
                if let Some(button) = button {
                    sample = sample.with_button(button);
                }
                if let Some(pressure) = pressure {
                    #[allow(clippy::cast_possible_truncation, reason = "a pressure in 0–1")]
                    let pressure = pressure as f32;
                    sample = sample.with_pressure(pressure);
                }
                #[allow(clippy::cast_possible_truncation, reason = "angles in degrees")]
                let (tilt, rotation) = (
                    tilt.map(|(x, y)| (x as f32, y as f32)),
                    rotation.map(|degrees| degrees as f32),
                );
                if let Some((tilt_x, tilt_y)) = tilt {
                    sample = sample.with_tilt_xy(tilt_x, tilt_y);
                }
                if let Some(rotation) = rotation {
                    sample = sample.with_roll(rotation.to_radians());
                }
                self.deliver(window, target, phase, sample)?;
                if let Some(runtime) = self.windows.get_mut(&window) {
                    let ended = match phase {
                        PointerPhase::Up => kind == PointerKind::Touch || buttons.is_empty(),
                        PointerPhase::Cancel => true,
                        PointerPhase::Down | PointerPhase::Move => false,
                    };
                    if ended {
                        if runtime
                            .input
                            .captures
                            .get(&pointer)
                            .is_some_and(|capture| capture.implicit)
                        {
                            runtime.input.captures.remove(&pointer);
                        }
                        forget_sequence(runtime, sequence);
                    }
                }
                Ok(glib::Propagation::Proceed)
            }
        }
    }

    fn set_hover(&mut self, window: WindowId, next: Option<NodeId>) -> Result<(), crate::Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let previous = runtime.input.hover;
        if previous == next {
            return Ok(());
        }
        runtime.input.hover = next;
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
    ) -> Result<(), crate::Error> {
        let Some(runtime) = self.windows.get(&window) else { return Ok(()) };
        let wants =
            runtime.renderer.snapshot.get(target).map(|node| node.input).unwrap_or_default();
        // Input on a canvas says which of its drawn regions it landed in,
        // tested at the center of the pixel the sample is in.
        let region = runtime.renderer.snapshot.get(target).and_then(|node| {
            let list = node.draw_list.as_ref()?;
            let position = sample.position();
            #[allow(clippy::cast_precision_loss, reason = "a pixel coordinate inside one window")]
            let (x, y) = (position.x as f32 + 0.5, position.y as f32 + 0.5);
            list.hit_test(x, y)
        });
        let sample = if region.is_some() { sample.with_region(region) } else { sample };
        let pan_winner = if inside_scroll_container(runtime, target) {
            rustnative_core::arbitrate(GestureConflict::ScrollVsPan, wants.policy())
        } else {
            Winner::Framework
        };
        if wants.wants_pointer() {
            let event = match phase {
                PointerPhase::Down => Event::PointerDown { target, pointer: sample.clone() },
                PointerPhase::Move => Event::PointerMove { target, pointer: sample.clone() },
                PointerPhase::Up => Event::PointerUp { target, pointer: sample.clone() },
                PointerPhase::Cancel => Event::PointerCancel { target, pointer: sample.clone() },
            };
            self.dispatch(window, event)?;
        }
        if wants.wants_gestures() {
            let gestures = match self.windows.get_mut(&window) {
                Some(runtime) => {
                    runtime.input.recognizers.entry(target).or_default().handle(phase, &sample)
                }
                None => return Ok(()),
            };
            for gesture in gestures {
                // Gesture arbitration: inside a scroll container, a pan
                // belongs to the container unless the node's policy claims
                // it.
                if matches!(gesture, Gesture::Pan { .. }) && !pan_winner.framework_reports() {
                    continue;
                }
                self.dispatch(window, Event::Gesture { target, gesture })?;
            }
            self.arm_long_press(window);
        }
        Ok(())
    }

    /// Points the long-press timer at the earliest pending deadline of any
    /// recognizer in the window.
    fn arm_long_press(&mut self, window: WindowId) {
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        runtime.input.long_press.stop();
        let now = runtime.input.epoch.elapsed();
        let next = runtime
            .input
            .recognizers
            .values()
            .filter_map(rustnative_core::GestureRecognizer::next_deadline)
            .min();
        if let Some(deadline) = next {
            runtime.input.long_press.set(
                deadline.saturating_sub(now).max(std::time::Duration::from_millis(1)),
                move || post(Work::LongPress(window)),
            );
        }
    }

    /// The long-press timer fired.
    pub(crate) fn long_press(&mut self, window: WindowId) -> Result<(), crate::Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let now = runtime.input.epoch.elapsed();
        let fired: Vec<(NodeId, Gesture)> = runtime
            .input
            .recognizers
            .iter_mut()
            .flat_map(|(node, recognizer)| {
                recognizer.tick(now).into_iter().map(|gesture| (*node, gesture)).collect::<Vec<_>>()
            })
            .collect();
        for (target, gesture) in fired {
            self.dispatch(window, Event::Gesture { target, gesture })?;
        }
        self.arm_long_press(window);
        Ok(())
    }
}

fn forget_sequence(runtime: &mut WindowRuntime, sequence: Option<usize>) {
    if let Some(sequence) = sequence {
        runtime.input.sequences.remove(&sequence);
    }
}

/// Applies a component's deferred capture request.
pub(crate) fn apply_request(runtime: &mut WindowRuntime, request: InputRequest) {
    match request {
        InputRequest::CapturePointer { node, pointer_id }
            if runtime.renderer.snapshot.contains(node) =>
        {
            runtime.input.captures.insert(pointer_id, Capture { node, implicit: false });
        }
        InputRequest::ReleasePointer { node, pointer_id }
            if runtime
                .input
                .captures
                .get(&pointer_id)
                .is_some_and(|capture| capture.node == node) =>
        {
            runtime.input.captures.remove(&pointer_id);
        }
        _ => {}
    }
}

/// Forgets input state of nodes a render removed.
pub(crate) fn prune(runtime: &mut WindowRuntime) {
    let snapshot = &runtime.renderer.snapshot;
    runtime.input.captures.retain(|_, capture| snapshot.contains(capture.node));
    runtime.input.recognizers.retain(|id, _| snapshot.contains(*id));
    runtime.input.carets.retain(|id, _| snapshot.contains(*id));
    if runtime.input.hover.is_some_and(|id| !snapshot.contains(id)) {
        runtime.input.hover = None;
    }
    if runtime.input.focused.is_some_and(|id| !snapshot.contains(id)) {
        runtime.input.focused = None;
    }
}

/// A pen's tilt, in degrees from the surface normal along x and y: GDK
/// reports each tilt axis normalized to `-1..=1` of a quarter turn.
fn tilt_of(event: &gdk::Event) -> Option<(f64, f64)> {
    let x = event.axis(gdk::AxisUse::Xtilt);
    let y = event.axis(gdk::AxisUse::Ytilt);
    (x.is_some() || y.is_some()).then(|| {
        (x.unwrap_or(0.0).clamp(-1.0, 1.0) * 90.0, y.unwrap_or(0.0).clamp(-1.0, 1.0) * 90.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_directions_are_in_reading_direction() {
        let notch = WheelDelta::DETENT;
        let mut remainder = WheelRemainder::default();
        let mut told = |direction, deltas, wheel_units| {
            scrolled(direction, deltas, wheel_units)?.delta(&mut remainder)
        };
        assert_eq!(
            told(gdk::ScrollDirection::Down, (0.0, 0.0), true),
            Some(WheelDelta::Lines { x: 0, y: notch })
        );
        assert_eq!(
            told(gdk::ScrollDirection::Up, (0.0, 0.0), true),
            Some(WheelDelta::Lines { x: 0, y: -notch })
        );
        assert_eq!(
            told(gdk::ScrollDirection::Smooth, (0.0, 0.5), true),
            Some(WheelDelta::Lines { x: 0, y: notch / 2 })
        );
        assert_eq!(
            told(gdk::ScrollDirection::Smooth, (3.0, -12.4), false),
            Some(WheelDelta::Pixels { x: 3, y: -12 })
        );
    }

    #[test]
    fn button_numbers_and_masks_map() {
        assert_eq!(button_of(1), Some(PointerButton::Primary));
        assert_eq!(button_of(3), Some(PointerButton::Secondary));
        assert_eq!(button_of(8), Some(PointerButton::Back));
        let held = buttons_of(gdk::ModifierType::BUTTON1_MASK | gdk::ModifierType::BUTTON3_MASK);
        assert_eq!(
            held,
            PointerButtons::none().with(PointerButton::Primary).with(PointerButton::Secondary)
        );
        // L6-F41: these masks are the wheel's, not Back and Forward.
        let wheel = gdk::ModifierType::BUTTON4_MASK | gdk::ModifierType::BUTTON5_MASK;
        assert!(buttons_of(wheel).is_empty());
    }

    #[test]
    fn a_button_is_held_from_its_press_to_its_release() {
        let none = PointerButtons::none();
        let back = held_after(none, PointerPhase::Down, Some(PointerButton::Back));
        assert_eq!(back, none.with(PointerButton::Back));
        let both = held_after(back, PointerPhase::Down, Some(PointerButton::Primary));
        assert_eq!(held_after(both, PointerPhase::Move, None), both);
        assert_eq!(held_after(both, PointerPhase::Up, Some(PointerButton::Primary)), back);
        assert!(held_after(back, PointerPhase::Up, Some(PointerButton::Back)).is_empty());
    }
}
