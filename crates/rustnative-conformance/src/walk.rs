//! Random trees, one after another, for a host that realizes only what
//! changed: after each, every object lies and reads as in a fresh window
//! that shows the same tree.
//!
//! A backend's test mounts [`Walk`], gives it each [`Step`] of [`steps`] in
//! turn and clicks its button `next`, and compares what it reads back from its native objects with what
//! a second window reads back that was only ever shown the one step. The
//! steps depend on the seed alone, so a failure names all there is to know.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, ColumnStyle, Component, Control, EdgeInsets,
    Event, LayoutDirection, LayoutStyle, Node, Overflow, SizeMode,
};

/// The nodes that come and go: containers first, each of which lies in an
/// earlier one or in the root, then leaves.
const KEYS: [&str; 14] =
    ["c0", "c1", "c2", "c3", "c4", "c5", "l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7"];
const CONTAINERS: usize = 6;

/// One tree of a walk.
#[derive(Debug, Clone)]
pub struct Step {
    /// The tree.
    pub view: Node,
    /// The language tag the window reads by.
    pub locale: &'static str,
    /// Every node of the tree but `root` and the button `next`, by key, with
    /// its parent's key.
    pub nodes: Vec<(&'static str, &'static str)>,
}

/// A component that shows the tree in its props: after a change there, an
/// event has it rendered.
#[derive(Debug)]
pub struct Walk(Rc<RefCell<Node>>);

impl Component for Walk {
    type Props = Rc<RefCell<Node>>;
    type Message = ();
    fn new(shown: Self::Props) -> Self {
        Self(shown)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, shown: Self::Props) {
        self.0 = shown;
    }
    fn view(&self) -> Node {
        self.0.borrow().clone()
    }
    fn update(&mut self, _event: Event) {}
}

/// The first `count` trees of the walk `seed` stands for. From one to the
/// next a few nodes come, go, move to another parent, turn round, or become
/// another kind of node, control or container; and the window turns.
#[must_use]
pub fn steps(seed: u64, count: usize) -> Vec<Step> {
    let mut dice = Dice(seed.wrapping_mul(7919).wrapping_add(1));
    let mut told: Vec<Told> = (0..KEYS.len()).map(|at| Told::any(&mut dice, at)).collect();
    (0..count)
        .map(|step| {
            if step > 0 {
                for (at, node) in told.iter_mut().enumerate() {
                    node.change(&mut dice, at);
                }
            }
            let mut nodes = Vec::new();
            let mut children = vec![Node::button("next", "Next")];
            children.extend(inside(&told, None, &mut nodes));
            let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
            let view = container("root", children, turned(fill, any_direction(&mut dice)), false);
            let locale = if dice.one_in(3) { "ar-EG" } else { "en-GB" };
            Step { view, locale, nodes }
        })
        .collect()
}

/// A small generator of its own: a seed gives the same walk for ever.
struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: usize) -> usize {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % sides as u64).unwrap_or_default()
    }

    fn one_in(&mut self, sides: usize) -> bool {
        self.below(sides) == 0
    }
}

/// What a node is to be, whether or not it is there.
#[derive(Debug, Clone, Copy)]
struct Told {
    there: bool,
    /// The container it lies in; the nearest one around that, if that is not
    /// there.
    parent: Option<usize>,
    direction: Option<LayoutDirection>,
    kind: usize,
}

impl Told {
    fn any(dice: &mut Dice, at: usize) -> Self {
        Self {
            there: !dice.one_in(6),
            parent: any_parent(dice, at),
            direction: any_direction(dice),
            kind: dice.below(KINDS),
        }
    }

    fn change(&mut self, dice: &mut Dice, at: usize) {
        if !dice.one_in(4) {
            return;
        }
        let next = Self::any(dice, at);
        if dice.one_in(3) {
            self.there = next.there;
        }
        if dice.one_in(3) {
            self.parent = next.parent;
        }
        if dice.one_in(2) {
            self.direction = next.direction;
        }
        if dice.one_in(3) {
            self.kind = next.kind;
        }
    }
}

fn any_parent(dice: &mut Dice, at: usize) -> Option<usize> {
    let containers = at.min(CONTAINERS);
    (containers > 0 && !dice.one_in(4)).then(|| dice.below(containers))
}

fn any_direction(dice: &mut Dice) -> Option<LayoutDirection> {
    [Some(LayoutDirection::Ltr), Some(LayoutDirection::Rtl), None, None][dice.below(4)]
}

/// The nodes that lie in `parent`, or in the root.
fn inside(
    told: &[Told],
    parent: Option<usize>,
    nodes: &mut Vec<(&'static str, &'static str)>,
) -> Vec<Node> {
    let lies_in = |node: &Told| {
        let mut around = node.parent;
        while let Some(at) = around.filter(|at| !told[*at].there) {
            around = told[at].parent;
        }
        around
    };
    let mut children = Vec::new();
    for (at, node) in told.iter().enumerate() {
        if node.there && lies_in(node) == parent {
            nodes.push((KEYS[at], parent.map_or("root", |parent| KEYS[parent])));
            let own = inside(told, Some(at), nodes);
            children.push(node_of(at, *node, own));
        }
    }
    children
}

/// How many kinds [`node_of`] tells apart.
const KINDS: usize = 8;

fn node_of(at: usize, told: Told, children: Vec<Node>) -> Node {
    let key = KEYS[at];
    let sized = |width, height| {
        let size = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height));
        turned(size.align_self(Alignment::Start), told.direction)
    };
    if at < CONTAINERS {
        let width = [300, 280, 260, 240, 220, 200][at];
        let node = container(key, children, sized(width, 90), told.kind % 4 == 0);
        // To assistive technology another kind of object, which a host may
        // have to make anew.
        return if told.kind % 4 == 1 { with_role(node, AccessibilityRole::Group) } else { node };
    }
    let (layout, text) = (sized(50, 20), "Ab");
    let control = |control| Node::control_with_layout(key, control, layout);
    match told.kind {
        0 => Node::label_with_layout(key, text, layout),
        1 => with_role(
            Node::label_with_layout(key, text, layout),
            AccessibilityRole::Heading { level: 2 },
        ),
        2 => Node::button_with_layout(key, text, layout),
        3 => Node::text_input_with_layout(key, text, layout),
        4 => control(Control::Checkbox { label: text.to_owned(), checked: false }),
        5 => control(Control::Toggle { label: text.to_owned(), on: false }),
        6 => control(Control::Slider { value: 1, min: 0, max: 2 }),
        _ => container(key, children, layout, false),
    }
}

fn container(key: &str, children: Vec<Node>, layout: LayoutStyle, scrolls: bool) -> Node {
    let overflow = if scrolls { Overflow::Scroll } else { Overflow::Visible };
    let plain = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(overflow);
    Node::column_with_layout(key, children, layout, plain)
}

fn with_role(node: Node, role: AccessibilityRole) -> Node {
    node.with_accessibility(AccessibilityInfo::new(role))
}

fn turned(mut layout: LayoutStyle, direction: Option<LayoutDirection>) -> LayoutStyle {
    layout.direction = direction;
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_is_its_seeds_and_changes_all_it_can() {
        let (walk, again) = (steps(3, 40), steps(3, 40));
        let told = |step: &Step| (step.view.clone(), step.locale, step.nodes.clone());
        assert!(walk.iter().map(told).eq(again.iter().map(told)));
        assert_ne!(walk[0].view, steps(4, 1)[0].view);

        // Every node is away at times, and lies in more than one parent.
        for key in KEYS {
            let parent = |step: &Step| {
                step.nodes.iter().find(|(node, _)| *node == key).map(|(_, parent)| *parent)
            };
            let parents = |seed| steps(seed, 8).iter().map(parent).collect::<Vec<_>>();
            let met: std::collections::HashSet<_> = (0..16).flat_map(parents).collect();
            assert!(
                met.contains(&None) && met.len() > usize::from(key != "c0") + 1,
                "{key}: {met:?}"
            );
        }
        assert!(walk.iter().any(|step| step.locale == "ar-EG"));
        assert!(walk.iter().any(|step| step.locale == "en-GB"));
    }
}
