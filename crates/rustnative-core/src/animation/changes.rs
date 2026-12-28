//! Which properties a render or a layout changed, for the backends that hold
//! what is drawn beside the tree ([`AnimatedOverrides`]).
//!
//! What asks for a transition is that the *tree's* value changed. Where the
//! property is drawn meanwhile only says where the motion starts: a change
//! turned back before anything moved is drawn where it is going, and still has
//! a transition to call off; a component's own animation is drawn somewhere
//! else than the tree says, and only a change of that same property takes it
//! over.

use std::time::Duration;

use super::{AnimatedOverrides, Frame, Timeline};
use crate::identity::NodeId;
use crate::layout::{Point, Rect};
use crate::motion::{AnimatedProperty, AnimatedValue, Transition};
use crate::reconcile::{TreeDiff, TreeNode, TreeOp};

/// A transition a render or a layout asks for; see [`Timeline::request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionRequest {
    /// The node to animate.
    pub node: NodeId,
    /// The property that changed.
    pub property: AnimatedProperty,
    /// Where it is drawn now.
    pub from: AnimatedValue,
    /// What the tree says it is now.
    pub to: AnimatedValue,
    /// How the node asked it to move.
    pub transition: Transition,
}

impl AnimatedOverrides {
    /// The declared transitions of opacity and colours that `diff` asks for,
    /// each property held where it is drawn, so that applying the diff does
    /// not make it jump before the first frame. Only the nodes the diff
    /// updated can have changed (L3-F30).
    pub fn appearance_changes(&mut self, diff: &TreeDiff) -> Vec<TransitionRequest> {
        let mut found = Vec::new();
        for operation in diff.operations() {
            let TreeOp::Update(node) = operation else { continue };
            let Some(previous) = diff.previous(node.id) else { continue };
            let values =
                |property| Some((appearance(previous, property)?, appearance(node, property)?));
            self.collect(node, values, &mut found);
        }
        found
    }

    /// The declared transitions of place and size that laying `node` out at
    /// `after` asks for, held as by [`Self::appearance_changes`]. `before` is
    /// where it was laid out, in the numbers `after` is told in.
    pub fn geometry_changes(
        &mut self,
        node: &TreeNode,
        before: Rect,
        after: Rect,
    ) -> Vec<TransitionRequest> {
        let mut found = Vec::new();
        let values = |property| Some((geometry(before, property)?, geometry(after, property)?));
        self.collect(node, values, &mut found);
        found
    }

    /// `values` is what the tree said of a property and what it says now:
    /// without both there is nothing to move between.
    fn collect(
        &mut self,
        node: &TreeNode,
        values: impl Fn(AnimatedProperty) -> Option<(AnimatedValue, AnimatedValue)>,
        found: &mut Vec<TransitionRequest>,
    ) {
        for declared in &node.transitions {
            let property = declared.property;
            let Some((before, to)) = values(property) else { continue };
            if before == to {
                continue;
            }
            let from = self.shown(node.id, property).unwrap_or(before);
            self.set(node.id, property, Some(from));
            found.push(TransitionRequest {
                node: node.id,
                property,
                from,
                to,
                transition: declared.transition,
            });
        }
    }

    /// The value held for `property` of `node`, if one is.
    fn shown(&self, node: NodeId, property: AnimatedProperty) -> Option<AnimatedValue> {
        let held = self.get(node);
        match property {
            AnimatedProperty::Position => held.position.map(AnimatedValue::Offset),
            AnimatedProperty::Size => held.size.map(AnimatedValue::Size),
            AnimatedProperty::Translation => held.translation.map(AnimatedValue::Offset),
            AnimatedProperty::Opacity => held.opacity.map(AnimatedValue::Scalar),
            AnimatedProperty::Background => held.background.map(AnimatedValue::Color),
            AnimatedProperty::Foreground => held.foreground.map(AnimatedValue::Color),
        }
    }
}

/// The value the tree gives a property of `node` that layout does not decide.
fn appearance(node: &TreeNode, property: AnimatedProperty) -> Option<AnimatedValue> {
    let style = node.visual_style.properties();
    match property {
        AnimatedProperty::Opacity => Some(AnimatedValue::Scalar(node.opacity)),
        AnimatedProperty::Background => style.background_override().map(AnimatedValue::Color),
        AnimatedProperty::Foreground => style.foreground_override().map(AnimatedValue::Color),
        _ => None,
    }
}

/// The value layout gives a property of a node laid out at `rect`.
fn geometry(rect: Rect, property: AnimatedProperty) -> Option<AnimatedValue> {
    match property {
        AnimatedProperty::Position => Some(AnimatedValue::Offset(Point::new(rect.x, rect.y))),
        AnimatedProperty::Size => Some(AnimatedValue::Size(rect.size())),
        _ => None,
    }
}

impl Timeline {
    /// Starts `request` as [`Self::transition`] does. The property is drawn
    /// where it is going already when there is nothing to animate: then this
    /// is the frame that hands it back to the tree, to apply like any other.
    #[must_use]
    pub fn request(&mut self, request: &TransitionRequest, now: Duration) -> Option<Frame> {
        let TransitionRequest { node, property, from, to, transition } = *request;
        let started = self.transition(node, property, from, to, transition, now);
        started.is_none().then_some(Frame { node, property, value: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{Animation, Easing};
    use crate::reconcile::TreeSnapshot;
    use crate::{AnimationOwner, Node};

    /// What a backend does with a window's animations, less the window.
    #[derive(Default)]
    struct Host {
        snapshot: TreeSnapshot,
        held: AnimatedOverrides,
        timeline: Timeline,
    }

    impl Host {
        fn render(&mut self, opacity: f32, text: &str, declared: Transition, now: Duration) {
            let label = Node::label("n", text)
                .with_opacity(opacity)
                .with_transition(AnimatedProperty::Opacity, declared);
            let diff = self.snapshot.update(&label, None).unwrap();
            let requests = self.held.appearance_changes(&diff);
            self.start(&requests, now);
        }

        fn lay_out(&mut self, before: i32, after: i32, now: Duration) {
            let node = self.snapshot.get(id()).unwrap();
            let at = |y| Rect::new(0, y, 10, 10);
            let requests = self.held.geometry_changes(node, at(before), at(after));
            self.start(&requests, now);
        }

        fn start(&mut self, requests: &[TransitionRequest], now: Duration) {
            for request in requests {
                let over = self.timeline.request(request, now);
                self.apply(over);
            }
        }

        fn frame(&mut self, now: Duration) {
            let frames = self.timeline.tick(now).frames;
            self.apply(frames);
        }

        fn apply(&mut self, frames: impl IntoIterator<Item = Frame>) {
            for frame in frames {
                self.held.set(frame.node, frame.property, frame.value);
            }
        }

        fn opacity(&self) -> Option<f32> {
            self.held.get(id()).opacity.map(crate::Scalar::get)
        }

        fn at_rest(&self) -> bool {
            self.timeline.is_empty() && self.held.get(id()) == crate::NodeOverrides::default()
        }
    }

    fn id() -> NodeId {
        NodeId::from_key("n")
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn linear() -> Transition {
        Transition::new(ms(100)).easing(Easing::Linear)
    }

    // Review of core: what is drawn was compared with the new tree. Turned
    // back before anything moved the two are the same, so the way there ran
    // on, and the property jumped back at its end.
    #[test]
    fn a_change_turned_back_before_its_first_frame_does_not_run() {
        let mut host = Host::default();
        host.render(1.0, "a", linear(), ms(0));
        host.render(0.0, "a", linear(), ms(0));
        assert_eq!(host.opacity(), Some(1.0), "held where it was");
        host.render(1.0, "a", linear(), ms(0));
        assert!(host.at_rest());
        host.frame(ms(50));
        assert!(host.at_rest());
    }

    #[test]
    fn a_change_turned_back_within_its_delay_does_not_run() {
        let mut host = Host::default();
        let late = linear().delay(ms(300));
        host.render(1.0, "a", late, ms(0));
        host.render(0.0, "a", late, ms(0));
        host.frame(ms(200));
        assert_eq!(host.opacity(), Some(1.0), "it waits");
        host.render(1.0, "a", late, ms(210));
        assert!(host.at_rest());
        host.frame(ms(400));
        assert!(host.at_rest());
    }

    #[test]
    fn a_place_turned_back_before_its_first_frame_does_not_move() {
        let mut host = Host::default();
        let moving = Node::label("n", "a").with_transition(AnimatedProperty::Position, linear());
        host.snapshot.update(&moving, None).unwrap();
        host.lay_out(0, 80, ms(0));
        assert_eq!(host.held.get(id()).position, Some(Point::new(0, 0)), "held where it was");
        host.lay_out(80, 0, ms(0));
        assert!(host.at_rest());
    }

    // It was drawn elsewhere than the tree says, which was taken for a change:
    // any render of the node moved it back to the tree's value.
    #[test]
    fn a_components_own_animation_is_not_taken_over_by_a_declared_transition() {
        let mut host = Host::default();
        host.render(1.0, "a", linear(), ms(0));
        let owner = AnimationOwner::Component(crate::ComponentId::ROOT);
        let fade = Animation::new(AnimatedProperty::Opacity, AnimatedValue::opacity(0.0), linear());
        let own = host.timeline.start(id(), &fade, owner, Some(AnimatedValue::opacity(1.0)), ms(0));
        host.frame(ms(25));
        host.render(1.0, "b", linear(), ms(25));
        assert_eq!(host.timeline.running_id(id(), AnimatedProperty::Opacity), Some(own));
        host.frame(ms(50));
        assert_eq!(host.opacity(), Some(0.5));
        // A change of that property itself is the tree's to make.
        host.render(0.8, "b", linear(), ms(50));
        assert_ne!(host.timeline.running_id(id(), AnimatedProperty::Opacity), Some(own));
    }

    #[test]
    fn a_change_turned_back_on_its_way_goes_back_from_where_it_is_drawn() {
        let mut host = Host::default();
        host.render(1.0, "a", linear(), ms(0));
        host.render(0.0, "a", linear(), ms(0));
        host.frame(ms(50));
        host.render(1.0, "a", linear(), ms(50));
        assert_eq!(host.opacity(), Some(0.5), "it does not jump");
        host.frame(ms(100));
        assert_eq!(host.opacity(), Some(0.75));
        host.frame(ms(150));
        assert!(host.at_rest());
    }
}
