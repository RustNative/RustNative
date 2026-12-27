//! Random trees, one after another, for a host that realizes only what
//! changed: after each, every object lies and reads as in a fresh window
//! that shows the same tree.
//!
//! A backend's test mounts [`Walk`], gives it each [`Step`] of [`steps`] in
//! turn and clicks its button `next`, and compares what it reads back from
//! its native objects with what a second window reads back that was only ever
//! shown the one step. Between two steps the first is scrolled, to
//! [`Step::scrolled`]; the second is scrolled to where the first must still
//! be, [`Step::kept`]. The steps depend on the seed alone, so a failure names
//! all there is to know.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, Axis, ColumnStyle, Component, Control,
    EdgeInsets, Event, LayoutDirection, LayoutStyle, Node, Overflow, RowStyle, SizeMode,
};

/// The nodes that come and go: containers first, each of which lies in an
/// earlier one or in the root, then leaves. A container is at times a control
/// instead: what lay in it then lies in the one around it.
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
    /// How far from its start each scrolled container is once this tree is
    /// shown, by key: as far as it was scrolled before, or as it still can be.
    pub kept: Vec<(&'static str, Axis, u32)>,
    /// How far each is to be scrolled then, before the next tree.
    pub scrolled: Vec<(&'static str, Axis, u32)>,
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
/// another kind of node, a container of a control or a control of a
/// container; and the window turns.
#[must_use]
pub fn steps(seed: u64, count: usize) -> Vec<Step> {
    let mut dice = Dice(seed.wrapping_mul(7919).wrapping_add(1));
    let mut told: Vec<Told> = (0..KEYS.len()).map(|at| Told::any(&mut dice, at)).collect();
    let mut left: Vec<(&'static str, Axis, u32)> = Vec::new();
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
            let view = column("root", children, turned(fill, any_direction(&mut dice)), false);
            let locale = if dice.one_in(3) { "ar-EG" } else { "en-GB" };
            let (mut kept, mut scrolled) = (Vec::new(), Vec::new());
            for (key, axis, furthest) in ranges(&told, &nodes) {
                let before = left.iter().find(|before| (before.0, before.1) == (key, axis));
                kept.push((key, axis, before.map_or(0, |before| before.2.min(furthest))));
                let to = dice.below(furthest as usize + 1);
                scrolled.push((key, axis, u32::try_from(to).unwrap_or_default()));
            }
            left.clone_from(&scrolled);
            Step { view, locale, nodes, kept, scrolled }
        })
        .collect()
}

/// A row that turns round and back while it is scrolled: by its own
/// direction, with the container around it, and with the window.
#[must_use]
pub fn turns() -> [Vec<Step>; 3] {
    const BY: u32 = 110;
    let show = |turned_by: usize, rtl: bool| {
        let side = |width, height| {
            let size = LayoutStyle::new().width(SizeMode::Fixed(width));
            size.height(SizeMode::Fixed(height)).align_self(Alignment::Start)
        };
        let reads = |by: usize, layout: LayoutStyle| {
            let direction = if rtl { LayoutDirection::Rtl } else { LayoutDirection::Ltr };
            turned(layout, (by == turned_by).then_some(direction))
        };
        let keys = ["l0", "l1", "l2", "l3", "l4"];
        let leaves = keys.map(|key| Node::label_with_layout(key, "Ab", side(90, 20)));
        let plain = RowStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Overflow::Scroll);
        let row = Node::row_with_layout("c1", leaves, reads(0, side(200, 40)), plain);
        let around = column("c0", vec![row], reads(1, side(300, 60)), false);
        let fill = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
        let view = column("root", vec![Node::button("next", "Next"), around], fill, false);
        let mut nodes = vec![("c0", "root"), ("c1", "c0")];
        nodes.extend(keys.map(|key| (key, "c1")));
        let locale = if rtl && turned_by == 2 { "ar-EG" } else { "en-GB" };
        let (kept, scrolled) = [0, BY].map(|by| vec![("c1", Axis::Horizontal, by)]).into();
        Step { view, locale, nodes, kept, scrolled }
    };
    [0, 1, 2].map(|by| {
        let mut walk = [false, true, false].map(|rtl| show(by, rtl)).to_vec();
        for step in &mut walk[1..] {
            step.kept.clone_from(&step.scrolled);
        }
        walk
    })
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
        if dice.one_in(2) {
            self.kind = next.kind;
        }
    }
}

impl Told {
    /// Whether the container `at` is a control now.
    const fn is_control(self, at: usize) -> bool {
        at < CONTAINERS && self.kind >= 6
    }

    /// Which way the container `at` scrolls, if it does.
    const fn scrolls(self, at: usize) -> Option<Axis> {
        match self.kind {
            _ if at >= CONTAINERS => None,
            0 => Some(Axis::Vertical),
            3 | 5 => Some(Axis::Horizontal),
            _ => None,
        }
    }

    /// Its width and height.
    const fn size(self, at: usize) -> (u32, u32) {
        if at < CONTAINERS && self.kind < 6 {
            return ([300, 280, 260, 240, 220, 200][at], 90);
        }
        (50, 20)
    }
}

/// Every container of `nodes` that scrolls, and how far it can.
fn ranges(told: &[Told], nodes: &[(&'static str, &'static str)]) -> Vec<(&'static str, Axis, u32)> {
    let along = |axis: Axis, at: usize| match (axis, told[at].size(at)) {
        (Axis::Vertical, (_, height)) => height,
        (Axis::Horizontal, (width, _)) => width,
    };
    let at_of = |key: &str| KEYS.iter().position(|known| *known == key).unwrap_or_default();
    let range = |key: &'static str| {
        let at = at_of(key);
        let axis = told[at].scrolls(at)?;
        let within = nodes.iter().filter(|(_, parent)| *parent == key);
        let content: u32 = within.map(|(child, _)| along(axis, at_of(child))).sum();
        Some((key, axis, content.saturating_sub(along(axis, at))))
    };
    nodes.iter().filter_map(|(key, _)| range(key)).collect()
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
        while let Some(at) = around.filter(|at| !told[*at].there || told[*at].is_control(*at)) {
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
    let (width, height) = told.size(at);
    let size = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height));
    let (layout, text) = (turned(size.align_self(Alignment::Start), told.direction), "Ab");
    if at < CONTAINERS {
        let scrolls = told.scrolls(at).is_some();
        return match told.kind {
            // To assistive technology another kind of object, which a host
            // may have to make anew.
            1 => with_role(column(key, children, layout, scrolls), AccessibilityRole::Group),
            2 | 3 | 5 => {
                let plain = RowStyle::new().padding(EdgeInsets::all(0)).gap(0);
                Node::row_with_layout(key, children, layout, plain.overflow(overflow(scrolls)))
            }
            6 => Node::button_with_layout(key, text, layout),
            7 => Node::label_with_layout(key, text, layout),
            _ => column(key, children, layout, scrolls),
        };
    }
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
        _ => column(key, children, layout, false),
    }
}

fn column(key: &str, children: Vec<Node>, layout: LayoutStyle, scrolls: bool) -> Node {
    let plain = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
    Node::column_with_layout(key, children, layout, plain.overflow(overflow(scrolls)))
}

const fn overflow(scrolls: bool) -> Overflow {
    if scrolls { Overflow::Scroll } else { Overflow::Visible }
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
        let told = |step: &Step| {
            let places = (step.kept.clone(), step.scrolled.clone());
            (step.view.clone(), step.locale, step.nodes.clone(), places)
        };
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
        // Containers become controls and controls containers, and what
        // scrolls sideways turns round while it is scrolled.
        let kind = |step: &Step, key: &str| {
            let node = rustnative_core::TreeSnapshot::from_node(&step.view).unwrap();
            node.get(rustnative_core::NodeId::from_key(key)).map(|node| {
                let holds = matches!(
                    node.kind,
                    rustnative_core::NodeKind::Row | rustnative_core::NodeKind::Column
                );
                (holds, node.layout.direction)
            })
        };
        let mut met = [0; 3];
        for walk in (0..64).map(|seed| steps(seed, 8)) {
            for (before, after) in walk.iter().zip(&walk[1..]) {
                for key in &KEYS[..CONTAINERS] {
                    let (Some(was), Some(is)) = (kind(before, key), kind(after, key)) else {
                        continue;
                    };
                    met[0] += u32::from(was.0 && !is.0);
                    met[1] += u32::from(!was.0 && is.0);
                    let far = after.kept.iter().any(|(kept, axis, by)| {
                        kept == key && *axis == Axis::Horizontal && *by > 0
                    });
                    met[2] += u32::from(far && was.1 != is.1);
                }
            }
        }
        assert!(met.iter().all(|met| *met > 4), "{met:?}");
        assert!(walk.iter().any(|step| step.locale == "ar-EG"));
        assert!(walk.iter().any(|step| step.locale == "en-GB"));
    }
}
