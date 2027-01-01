//! Structural diffing between two [`TreeSnapshot`]s.

use super::snapshot::{TreeNode, TreeSnapshot};
use crate::identity::NodeId;

#[cfg(test)]
thread_local! {
    /// Steps of diff work, counted only in this crate's own tests: the
    /// wall-clock-free stand-in for an instruction count (plan Task 3.1).
    pub(crate) static WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `steps` of work: in this crate's tests as `WORK`, and as node
/// visits ([`crate::perf::visit`]) wherever visits are counted, so a
/// backend's witness sees the snapshot update and diff too (L3-F30).
/// ponytail: counts only the steps this file takes (`HashMap` work is
/// amortized O(1) per step); `tools/gate/instructions.py` counts the
/// instructions of everything.
#[inline]
pub(crate) fn tally(steps: usize) {
    #[cfg(test)]
    WORK.with(|work| work.set(work.get() + steps));
    crate::perf::visit(steps);
}

/// One structural change a backend must apply to keep its native objects
/// in sync with a new [`TreeSnapshot`] (see [`TreeDiff`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeOp {
    /// A node that did not exist in the previous snapshot.
    Insert(TreeNode),
    /// A node whose data changed since the previous snapshot.
    Update(TreeNode),
    /// A node whose parent changed, or whose order among the siblings it
    /// kept changed.
    ///
    /// A sibling whose index shifted only because another was inserted or
    /// removed does not move, and a reorder moves only the siblings outside
    /// the longest run already in order. So `index` is where the node ends
    /// up, not a step to replay: a backend places the children of every
    /// parent an operation touched in the new snapshot's order (L3-F9).
    Move {
        /// The moved node's identity.
        id: NodeId,
        /// The node's new parent, or `None` for the root.
        parent: Option<NodeId>,
        /// The node's new position among its siblings.
        index: usize,
    },
    /// A node that existed in the previous snapshot but not this one.
    Remove(TreeNode),
}

/// The set of operations needed to turn one [`TreeSnapshot`] into another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDiff {
    operations: Vec<TreeOp>,
    layout_dirty: bool,
    /// The generations of the snapshots this diff leads from and to.
    generations: (u64, u64),
    /// What each updated node was before, for a backend that animates from
    /// the old value without keeping the old snapshot.
    previous: std::collections::HashMap<NodeId, TreeNode>,
}

impl TreeDiff {
    /// A diff of `operations`, whose geometry effect is `layout_dirty`.
    pub(super) fn new(
        operations: Vec<TreeOp>,
        layout_dirty: bool,
        generations: (u64, u64),
        previous: std::collections::HashMap<NodeId, TreeNode>,
    ) -> Self {
        Self { operations, layout_dirty, generations, previous }
    }

    /// What node `id` was before this diff, if an [`TreeOp::Update`] or a
    /// [`TreeOp::Move`] here changed it (a move: where it came from): what a backend animates from, now that the snapshot it
    /// came from is updated in place (L3-F30).
    #[must_use]
    pub fn previous(&self, id: NodeId) -> Option<&TreeNode> {
        self.previous.get(&id)
    }

    /// The generations of the snapshots this diff leads from and to.
    pub(crate) fn generations(&self) -> (u64, u64) {
        self.generations
    }

    /// Computes the operations needed to turn `previous` into `next`.
    pub fn between(previous: &TreeSnapshot, next: &TreeSnapshot) -> Self {
        let mut operations = Vec::new();
        let mut layout_dirty = false;
        let mut replaced = std::collections::HashMap::new();
        // In the order of the tree, and so the same in every run: a host that
        // puts each new object behind the others makes siblings in order.
        let new = families(next);

        // Remove deepest descendants first so platform backends can safely
        // dispose child objects before their logical parents.
        let gone = |node: &&TreeNode| !next.contains(node.id);
        let mut removals: Vec<_> = previous.nodes().filter(gone).cloned().collect();
        if removals.len() > 1 {
            // Only now is there an order, and a walk of the old tree to pay for it.
            removals = previous.ordered_nodes().into_iter().filter(gone).cloned().collect();
        }
        removals.sort_by_key(|node| std::cmp::Reverse(previous.depth(node.id)));
        layout_dirty |= !removals.is_empty();
        operations.extend(removals.into_iter().map(TreeOp::Remove));

        // Insert shallow nodes before descendants so native parents can exist
        // before their children.
        let made = new.iter().map(|(node, _)| *node).filter(|node| !previous.contains(node.id));
        let mut inserts: Vec<_> = made.cloned().collect();
        inserts.sort_by_key(|node| next.depth(node.id));
        layout_dirty |= !inserts.is_empty();
        operations.extend(inserts.into_iter().map(TreeOp::Insert));

        // Existing nodes are updated only when their semantic data changed;
        // order/parent changes are represented separately as Move operations.
        for &(node, _) in &new {
            tally(1);
            let Some(previous_node) = previous.get(node.id) else {
                continue;
            };

            match classify(previous_node, node) {
                Change::None => {}
                change => {
                    layout_dirty |= change == Change::Geometry;
                    operations.push(TreeOp::Update(node.clone()));
                    replaced.insert(node.id, previous_node.clone());
                }
            }
        }

        let moves = moves(previous, &new);
        for op in &moves {
            if let TreeOp::Move { id, .. } = op
                && let Some(old) = previous.get(*id)
            {
                replaced.entry(*id).or_insert_with(|| old.clone());
            }
        }
        layout_dirty |= !moves.is_empty();
        operations.extend(moves);

        Self {
            operations,
            layout_dirty,
            generations: (previous.generation(), next.generation()),
            previous: replaced,
        }
    }

    /// The operations a backend must apply, in dependency-safe order
    /// (removals deepest-first, then insertions shallowest-first, then
    /// updates/moves), and each of these in the order of the tree.
    #[must_use]
    pub fn operations(&self) -> &[TreeOp] {
        &self.operations
    }

    /// Whether any operation in this diff can affect node geometry and
    /// therefore requires a full layout pass.
    ///
    /// This is deliberately *not* "any `Update` happened": a purely visual
    /// change (color, border) or an accessibility-only change (name,
    /// description) never affects size or position, so it must not force a
    /// relayout on every such update — see `classify` for
    /// the exact classification, and the standards audit's P1.12 finding
    /// ("layout invalidation is far too coarse") for why this matters.
    #[must_use]
    pub fn invalidates_layout(&self) -> bool {
        self.layout_dirty
    }
}

/// The nodes of `tree` in its order, each with its children: one walk for both,
/// as looking a node or its children up is most of what a diff costs.
fn families(tree: &TreeSnapshot) -> Vec<(&TreeNode, Vec<&TreeNode>)> {
    let mut ordered = Vec::with_capacity(tree.len());
    let mut pending: Vec<&TreeNode> = tree.root().into_iter().collect();
    while let Some(node) = pending.pop() {
        let children: Vec<_> = tree.children_of(node.id).collect();
        pending.extend(children.iter().rev());
        ordered.push((node, children));
    }
    ordered
}

/// The moves from `previous` to `next`: each surviving node whose parent
/// changed, and, among the siblings that kept their parent, those outside
/// the longest run that is already in order — the fewest a reorder needs.
/// `next` is given as its [`families`].
fn moves(previous: &TreeSnapshot, next: &[(&TreeNode, Vec<&TreeNode>)]) -> Vec<TreeOp> {
    let mut moves = Vec::new();
    let mut push = |node: &TreeNode| {
        moves.push(TreeOp::Move { id: node.id, parent: node.parent, index: node.index });
    };
    for (_, children) in next {
        tally(1);
        let kept: Vec<(&TreeNode, usize)> = children
            .iter()
            .filter_map(|&child| {
                tally(1);
                let old = previous.get(child.id).filter(|old| old.parent == child.parent)?;
                Some((child, old.index))
            })
            .collect();
        let old_order: Vec<usize> = kept.iter().map(|(_, index)| *index).collect();
        for ((child, _), stays) in kept.iter().zip(longest_in_order(&old_order)) {
            if !stays {
                push(child);
            }
        }
    }
    for (node, _) in next {
        if previous.get(node.id).is_some_and(|old| old.parent != node.parent) {
            push(node);
        }
    }
    moves
}

/// Marks the members of one longest strictly increasing subsequence of
/// `values` (patience sorting, O(n log n)).
pub(super) fn longest_in_order(values: &[usize]) -> Vec<bool> {
    let mut tails: Vec<usize> = Vec::new();
    let mut before = vec![None; values.len()];
    let search = 1 + usize::try_from(values.len().max(1).ilog2()).unwrap_or(0);
    for (at, &value) in values.iter().enumerate() {
        tally(search);
        let slot = tails.partition_point(|&tail| values[tail] < value);
        before[at] = slot.checked_sub(1).map(|slot| tails[slot]);
        if slot == tails.len() {
            tails.push(at);
        } else {
            tails[slot] = at;
        }
    }
    let mut keep = vec![false; values.len()];
    let mut cursor = tails.last().copied();
    while let Some(at) = cursor {
        keep[at] = true;
        cursor = before[at];
    }
    keep
}

/// How a surviving node's data changed between two snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    /// Nothing a backend applies changed.
    None,
    /// Something changed that cannot move geometry: the backend re-applies
    /// it, and layout stands.
    InPlace,
    /// Something changed that can move geometry (size, wrapping, or child
    /// layout): the backend re-applies it, and layout runs again.
    Geometry,
}

/// Whether `next` differs from `previous` in nothing that can move it or
/// change its size but its text: a leaf whose text changed and measures
/// as it did needs no layout (L3-F30).
pub(crate) fn only_text_can_move(previous: &TreeNode, next: &TreeNode) -> bool {
    let mut same_text = next.clone();
    same_text.text.clone_from(&previous.text);
    classify(previous, &same_text) != Change::Geometry
}

/// Classifies every field of a node, so the diff cannot be blind to one
/// (L3-F1: `control`, `grid`, `cursor`, `foreign`, and `shared_id` were
/// once compared nowhere, and native objects kept their old values).
///
/// The destructuring is exhaustive on purpose: a field added to
/// [`TreeNode`] does not compile here until it is classified as geometry,
/// in-place, or not node data at all.
pub(super) fn classify(previous: &TreeNode, next: &TreeNode) -> Change {
    let TreeNode {
        // Identity pairs the two nodes; position is a `Move`, not an `Update`.
        id: _,
        parent: _,
        index: _,
        kind,
        text,
        masked,
        layout,
        column_style,
        row_style,
        accessibility,
        style_override,
        visual_style,
        disabled,
        input,
        opacity,
        transitions,
        item_index,
        virtualization,
        draw_list,
        tabs,
        control,
        grid,
        hidden,
        cursor,
        shared_id,
        foreign,
    } = next;
    let geometry = previous.kind != *kind
        || previous.text != *text
        // Marks are not as wide as the characters they stand for.
        || previous.masked != *masked
        || previous.layout != *layout
        || previous.column_style != *column_style
        || previous.row_style != *row_style
        || previous.grid != *grid
        // An item that changed which index it realizes moves to that
        // index's offset, and a list whose item count or extent policy
        // changed has a different length and a different scroll range.
        || previous.item_index != *item_index
        || previous.virtualization != *virtualization
        // A hidden node gives up its space, and a shown one takes it back.
        || previous.hidden != *hidden
        // A control and a foreign object measure by what they are.
        // ponytail: any control change relayouts (a slider drag included);
        // a per-variant "can this change the measured size" rule if that
        // shows up in a profile, kept in one place with `measure_control`.
        || previous.control != *control
        || previous.foreign != *foreign
        || previous.visual_style.properties().typography_override()
            != visual_style.properties().typography_override()
        || previous.style_override.properties().typography_override()
            != style_override.properties().typography_override()
        // A text leaf's box is measured with its padding.
        || previous.visual_style.properties().padding_override()
            != visual_style.properties().padding_override();
    if geometry {
        return Change::Geometry;
    }
    let in_place = previous.accessibility != *accessibility
        || previous.style_override != *style_override
        || previous.visual_style != *visual_style
        || previous.disabled != *disabled
        || previous.input != *input
        || previous.opacity != *opacity
        || previous.transitions != *transitions
        // Redraws the canvas; never a layout change, since a canvas is as
        // big as layout makes it, whatever it draws.
        || previous.draw_list != *draw_list
        // A tab strip measures by its labels, which are its `text`.
        || previous.tabs != *tabs
        || previous.cursor != *cursor
        || previous.shared_id != *shared_id;
    if in_place { Change::InPlace } else { Change::None }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    use super::*;
    use crate::geometry::LayoutStyle;
    use crate::node::Node;
    use crate::style::{Color, VisualStyle};

    fn label(key: &str, text: &str) -> Node {
        Node::label(key, text)
    }

    #[test]
    fn a_new_drawing_updates_only_its_canvas_and_leaves_layout_alone() {
        use crate::graphics::{DrawList, Paint, RectF};
        use crate::style::Color;

        let scene = |color: Color| {
            Node::column(
                "root",
                [
                    Node::canvas(
                        "canvas",
                        DrawList::new()
                            .fill_rect(RectF::new(0.0, 0.0, 9.0, 9.0), Paint::color(color)),
                        LayoutStyle::new(),
                    ),
                    Node::label("steady", "unchanged"),
                ],
            )
        };
        let previous = TreeSnapshot::from_node(&scene(Color::rgb(255, 0, 0))).unwrap();
        let next = TreeSnapshot::from_node(&scene(Color::rgb(0, 0, 255))).unwrap();
        let diff = TreeDiff::between(&previous, &next);
        assert_eq!(diff.operations().len(), 1, "{:?}", diff.operations());
        assert!(matches!(
            &diff.operations()[0],
            TreeOp::Update(node) if node.id == NodeId::from_key("canvas")
        ));
        assert!(!diff.invalidates_layout(), "a canvas is as big as layout makes it");

        let same = TreeSnapshot::from_node(&scene(Color::rgb(255, 0, 0))).unwrap();
        assert_eq!(TreeDiff::between(&previous, &same).operations(), []);
    }

    // Review of U20c: they came out of a hash map, so a window's first render
    // made siblings in another order each time, and so did one with another
    // theme.
    #[test]
    fn operations_come_in_the_order_of_the_tree() {
        let keys: Vec<String> = (0..12).map(|at| format!("k{at}")).collect();
        let boxes = |named: &str, text: &str, from: usize| {
            let children = (0..12).map(|at| {
                let at = (at + from) % 12;
                Node::column(&keys[at], [label(&format!("{named}-{at}"), text)])
            });
            TreeSnapshot::from_node(&Node::column("root", children)).unwrap()
        };
        let named = |named: &str| -> Vec<NodeId> {
            (0..12).map(|at| NodeId::from_key(&format!("{named}-{at}"))).collect()
        };
        let all: Vec<NodeId> = keys.iter().map(|key| NodeId::from_key(key)).collect();
        let root = NodeId::from_key("root");
        let of = |previous: &TreeSnapshot, next: &TreeSnapshot| {
            let diff = TreeDiff::between(previous, next);
            let mut of = [const { Vec::new() }; 4];
            for operation in diff.operations() {
                match operation {
                    TreeOp::Remove(node) => of[0].push(node.id),
                    TreeOp::Insert(node) => of[1].push(node.id),
                    TreeOp::Update(node) => of[2].push(node.id),
                    TreeOp::Move { id, .. } => of[3].push(*id),
                }
            }
            of
        };
        let (empty, a) = (TreeSnapshot::default(), boxes("a", "one", 0));
        let whole = [vec![root], all.clone(), named("a")].concat();
        assert_eq!(of(&empty, &a), [vec![], whole, vec![], vec![]]);
        let whole = [named("a"), all.clone(), vec![root]].concat();
        assert_eq!(of(&a, &empty), [whole, vec![], vec![], vec![]]);
        assert_eq!(of(&a, &boxes("b", "one", 0)), [named("a"), named("b"), vec![], vec![]]);
        assert_eq!(of(&a, &boxes("a", "two", 0)), [vec![], vec![], named("a"), vec![]]);
        // The last six before the others: it is they that move.
        assert_eq!(of(&a, &boxes("a", "one", 6))[3], all[6..]);
        // Each to another parent.
        let flat =
            (0..12).flat_map(|at| [Node::column(&keys[at], []), label(&format!("a-{at}"), "one")]);
        let flat = TreeSnapshot::from_node(&Node::column("root", flat)).unwrap();
        assert_eq!(of(&a, &flat)[3], named("a"));
    }

    /// The operations as they were worked out before `families`, by a walk of
    /// both trees for every diff: slow, and plainly in the order of the tree.
    fn by_two_walks(previous: &TreeSnapshot, next: &TreeSnapshot) -> [Vec<TreeOp>; 4] {
        let (old, new) = (previous.ordered_nodes(), next.ordered_nodes());
        let mut removals: Vec<_> =
            old.into_iter().filter(|node| !next.contains(node.id)).cloned().collect();
        removals.sort_by_key(|node| std::cmp::Reverse(previous.depth(node.id)));
        let mut inserts: Vec<_> =
            new.iter().filter(|node| !previous.contains(node.id)).copied().cloned().collect();
        inserts.sort_by_key(|node| next.depth(node.id));
        let changed = |node: &&&TreeNode| {
            previous.get(node.id).is_some_and(|old| classify(old, node) != Change::None)
        };
        let updates = new.iter().filter(changed).map(|&node| TreeOp::Update(node.clone()));
        let move_of =
            |node: &TreeNode| TreeOp::Move { id: node.id, parent: node.parent, index: node.index };
        let mut moves = Vec::new();
        for parent in &new {
            let kept: Vec<(&TreeNode, usize)> = next
                .children_of(parent.id)
                .filter_map(|child| {
                    let old = previous.get(child.id).filter(|old| old.parent == child.parent)?;
                    Some((child, old.index))
                })
                .collect();
            let old_order: Vec<usize> = kept.iter().map(|(_, index)| *index).collect();
            let stays = longest_in_order(&old_order);
            moves.extend(
                kept.iter().zip(stays).filter(|(_, stays)| !stays).map(|(it, _)| move_of(it.0)),
            );
        }
        let elsewhere =
            |node: &&&TreeNode| previous.get(node.id).is_some_and(|old| old.parent != node.parent);
        moves.extend(new.iter().filter(elsewhere).map(|node| move_of(node)));
        [
            removals.into_iter().map(TreeOp::Remove).collect(),
            inserts.into_iter().map(TreeOp::Insert).collect(),
            updates.collect(),
            moves,
        ]
    }

    /// A tree of the keys drawn, each under one drawn before it. Every third
    /// key is a label or a button, and has no children.
    fn drawn(keys: &[usize], picks: &[usize]) -> TreeSnapshot {
        fn node(at: usize, of: &[(usize, usize, usize)]) -> Node {
            let (key, _, pick) = of[at];
            let made = if key % 3 == 0 {
                let text = ["one", "two"][pick % 2];
                let made = if pick / 8 % 4 == 0 { Node::button } else { label };
                made(&format!("k{key}"), text)
            } else {
                let under = (0..of.len()).filter(|&child| child != at && of[child].1 == at);
                Node::column(format!("k{key}"), under.map(|child| node(child, of)))
            };
            made.with_opacity([1.0, 0.5][pick / 2 % 2])
        }
        // The root, then each with the place of its parent.
        let mut of = vec![(1, 0, 0)];
        for (&key, &pick) in keys.iter().zip(picks) {
            let columns: Vec<usize> = (0..of.len()).filter(|&at| of[at].0 % 3 != 0).collect();
            of.push((key + 2, columns[pick / 4 % columns.len()], pick));
        }
        TreeSnapshot::from_node(&node(0, &of)).unwrap()
    }

    /// Two trees: the second keeps some of the first one's places, or none, and
    /// either may be empty.
    fn two_trees() -> impl Strategy<Value = (TreeSnapshot, TreeSnapshot)> {
        let keys = || Just((0..20).collect::<Vec<usize>>()).prop_shuffle();
        let picks = || proptest::collection::vec(0_usize..4096, 0..20);
        (keys(), picks(), keys(), picks(), any::<bool>(), 0_usize..20, 0..40).prop_map(
            |(keys, picks, other_keys, other_picks, near, cut, empty)| {
                let mut previous = drawn(&keys, &picks);
                let mut next = if near {
                    let mut near = (keys, picks);
                    let cut = cut.min(near.1.len());
                    near.0.drain(..cut);
                    near.1.drain(..cut);
                    for (pick, other) in near.1.iter_mut().zip(&other_picks).skip(cut) {
                        *pick = *other;
                    }
                    drawn(&near.0, &near.1)
                } else {
                    drawn(&other_keys, &other_picks)
                };
                if empty < 2 {
                    previous = TreeSnapshot::default();
                }
                if empty == 1 || empty == 2 {
                    next = TreeSnapshot::default();
                }
                (previous, next)
            },
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn a_diff_is_what_two_walks_of_the_trees_make_it((previous, next) in two_trees()) {
            let diff = TreeDiff::between(&previous, &next);
            prop_assert_eq!(diff.operations(), by_two_walks(&previous, &next).concat());
            for op in diff.operations() {
                if let TreeOp::Update(TreeNode { id, .. }) | TreeOp::Move { id, .. } = op {
                    prop_assert_eq!(diff.previous(*id), previous.get(*id));
                }
            }
        }
    }

    // What the test above compares. The draw is fixed here, so the count is the
    // same on every machine, whatever number of cases that one is given.
    #[test]
    #[cfg_attr(miri, ignore = "what is drawn is the same there, and the test above draws it too")]
    fn the_two_trees_drawn_differ_in_every_way() {
        let mut runner = TestRunner::deterministic();
        // Removals: one, several, one inside another, before one that stays.
        // Moves: among siblings, and away. An insert before one that was there,
        // another kind under the same key, and both trees empty.
        let mut seen = [0_usize; 9];
        for _ in 0..2_000 {
            let (previous, next) = two_trees().new_tree(&mut runner).unwrap().current();
            let expected = by_two_walks(&previous, &next);
            let gone: Vec<&TreeNode> =
                previous.nodes().filter(|it| !next.contains(it.id)).collect();
            let from = |op: &TreeOp| match op {
                TreeOp::Move { id, parent, .. } => {
                    previous.get(*id).is_some_and(|it| it.parent == *parent)
                }
                _ => false,
            };
            // Whether a node of `tree` that `other` has not comes before one it has.
            let before = |tree: &TreeSnapshot, other: &TreeSnapshot| {
                tree.nodes().any(|it| {
                    let mut children = tree.children_of(it.id).map(|it| other.contains(it.id));
                    children.any(|had| !had) && children.any(|had| had)
                })
            };
            let kind = |it: &TreeNode| previous.get(it.id).is_some_and(|old| old.kind != it.kind);
            let so = [
                gone.len() == 1,
                gone.len() > 1,
                gone.iter().any(|it| gone.iter().any(|over| it.parent == Some(over.id))),
                before(&previous, &next),
                expected[3].iter().any(from),
                !expected[3].iter().all(from),
                before(&next, &previous),
                next.nodes().any(kind),
                previous.is_empty() && next.is_empty(),
            ];
            for (times, so) in seen.iter_mut().zip(so) {
                *times += usize::from(so);
            }
        }
        assert!(seen.iter().all(|&times| times >= 20), "a kind was hardly drawn: {seen:?}");
    }

    #[test]
    fn diff_updates_existing_node_without_inserting_it() {
        let previous = TreeSnapshot::from_node(&label("a", "one")).unwrap();
        let next = TreeSnapshot::from_node(&label("a", "two")).unwrap();
        let diff = TreeDiff::between(&previous, &next);
        assert_eq!(diff.operations().len(), 1);
        assert!(matches!(diff.operations()[0], TreeOp::Update(_)));
    }

    #[test]
    fn diff_detects_insert_and_remove_without_moving_shifted_siblings() {
        let previous = Node::column("root", [label("a", "a"), label("b", "b")]);
        let next = Node::column("root", [label("b", "b"), label("c", "c")]);
        let previous_snapshot = TreeSnapshot::from_node(&previous).unwrap();
        let next_snapshot = TreeSnapshot::from_node(&next).unwrap();
        let diff = TreeDiff::between(&previous_snapshot, &next_snapshot);

        assert!(
            diff.operations()
                .iter()
                .any(|op| matches!(op, TreeOp::Remove(node) if node.id == NodeId::from_key("a")))
        );
        assert!(
            diff.operations()
                .iter()
                .any(|op| matches!(op, TreeOp::Insert(node) if node.id == NodeId::from_key("c")))
        );
        // `b` shifted only because `a` went: not a move (L3-F9).
        assert!(!diff.operations().iter().any(|op| matches!(op, TreeOp::Move { .. })));
    }

    #[test]
    fn text_update_invalidates_layout() {
        let previous = TreeSnapshot::from_node(&label("a", "one")).unwrap();
        let next = TreeSnapshot::from_node(&label("a", "a much longer piece of text")).unwrap();
        let diff = TreeDiff::between(&previous, &next);
        assert!(diff.invalidates_layout());
    }

    #[test]
    fn tree_diff_emits_update_when_only_visual_style_changes() {
        let previous_node = Node::label("a", "same").with_style(VisualStyle::new());
        let next_node =
            Node::label("a", "same").with_style(VisualStyle::new().foreground(Color::rgb(1, 2, 3)));
        let previous = TreeSnapshot::from_node(&previous_node).unwrap();
        let next = TreeSnapshot::from_node(&next_node).unwrap();
        let diff = TreeDiff::between(&previous, &next);

        assert_eq!(diff.operations().len(), 1);
        assert!(matches!(diff.operations()[0], TreeOp::Update(_)));
        assert!(
            !diff.invalidates_layout(),
            "a purely visual style change must not force a relayout (P1.12)"
        );
    }

    #[test]
    fn diff_updates_an_existing_node_when_its_disabled_state_changes() {
        let previous = TreeSnapshot::from_node(&Node::button("go", "Go")).unwrap();
        let next = TreeSnapshot::from_node(&Node::button("go", "Go").disabled(true)).unwrap();
        let diff = TreeDiff::between(&previous, &next);
        assert_eq!(diff.operations().len(), 1);
        assert!(matches!(diff.operations()[0], TreeOp::Update(_)));
    }

    /// Plan Task 3.1 step 4: one changed child among 10⁵ costs at most
    /// `diff_ratio_1e5_1e4` times what it costs among 10⁴ (linear work is
    /// 10), counted in steps of diff work rather than time.
    #[test]
    fn diffing_ten_times_the_children_is_at_most_the_budgeted_ratio_more_work() {
        let budget = include_str!("../../../../budgets/core.toml");
        let max: usize = budget
            .lines()
            .find(|line| line.starts_with("diff_ratio_1e5_1e4"))
            .and_then(|line| line.split("max = ").nth(1))
            .and_then(|rest| rest.split([',', ' ', '}']).next())
            .and_then(|max| max.parse().ok())
            .expect("budgets/core.toml has diff_ratio_1e5_1e4 = { max = N, ... }");
        // Where the children are few, the looking up of one grows more.
        let max = if cfg!(miri) { max + 2 } else { max };
        let work = |count: usize| {
            let tree = |changed: bool| {
                Node::column(
                    "root",
                    (0..count)
                        .map(|index| {
                            let text =
                                if changed && index == count / 2 { "changed" } else { "same" };
                            label(&format!("item-{index}"), text)
                        })
                        .collect::<Vec<_>>(),
                )
            };
            let previous = TreeSnapshot::from_node(&tree(false)).unwrap();
            let next = TreeSnapshot::from_node(&tree(true)).unwrap();
            WORK.with(|work| work.set(0));
            let diff = TreeDiff::between(&previous, &next);
            assert_eq!(diff.operations().len(), 1);
            WORK.with(std::cell::Cell::get)
        };
        let count = if cfg!(miri) { 10 } else { 10_000 };
        let (small, large) = (work(count), work(10 * count));
        assert!(
            large <= small * max,
            "{count}: {small} steps, ten times that: {large} steps (budget ×{max})"
        );
    }

    #[test]
    fn layout_style_change_does_invalidate_layout() {
        let previous =
            TreeSnapshot::from_node(&Node::label_with_layout("a", "x", LayoutStyle::new()))
                .unwrap();
        let next = TreeSnapshot::from_node(&Node::label_with_layout(
            "a",
            "x",
            LayoutStyle::new().width(crate::geometry::SizeMode::Fixed(20)),
        ))
        .unwrap();
        assert!(TreeDiff::between(&previous, &next).invalidates_layout());
    }
}
