//! Matched-geometry transitions (`PLAN.md` Milestone 48, `C25`): a node
//! that leaves and a node that arrives with the same declared shared
//! identity are one thing moving, so the arriving one starts where the
//! leaving one was.

use std::collections::HashMap;
use std::time::Duration;

use super::{AnimatedProperty, Transition};
use crate::identity::NodeId;
use crate::layout::Rect;
use crate::reconcile::TreeSnapshot;

/// One arriving node and where it moves from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchedGeometry {
    /// The node that arrived.
    pub node: NodeId,
    /// The rectangle the node it replaces occupied.
    pub from: Rect,
    /// The container that rectangle counts from, so that a backend can move
    /// it with that container's
    /// [origin](crate::LayoutResult::origin).
    pub parent: Option<NodeId>,
    /// How it moves: its own position transition, or a short ease.
    pub transition: Transition,
}

/// The default motion for a node that declares no position transition.
const DEFAULT_MOTION: Duration = Duration::from_millis(250);

/// Pairs each node in `next` that did not exist in `previous` with the node
/// of the same shared identity that `previous` had and `next` does not,
/// and says where it moves from (its old rectangle in `previous_rects`).
///
/// A backend calls this between a render and its layout, and starts
/// position and size transitions from `from` to wherever layout puts the
/// arriving node. A shared identity that appears on more than one node of
/// a tree matches none of them: which one moved would be a guess.
#[must_use]
pub fn matched_geometry<S: std::hash::BuildHasher>(
    previous: &TreeSnapshot,
    previous_rects: &HashMap<NodeId, Rect, S>,
    next: &TreeSnapshot,
) -> Vec<MatchedGeometry> {
    let unique = |snapshot: &TreeSnapshot| {
        let mut by_shared: HashMap<NodeId, Option<NodeId>> = HashMap::new();
        for node in snapshot.nodes() {
            if let Some(shared) = node.shared_id {
                by_shared.entry(shared).and_modify(|owner| *owner = None).or_insert(Some(node.id));
            }
        }
        by_shared
    };
    let leaving = unique(previous);
    let mut matched = unique(next)
        .into_iter()
        .filter_map(|(shared, owner)| {
            let arriving = owner?;
            let left = (*leaving.get(&shared)?)?;
            if left == arriving || previous.contains(arriving) || next.contains(left) {
                return None;
            }
            let from = *previous_rects.get(&left)?;
            let parent = previous.get(left)?.parent;
            let transition = next
                .get(arriving)?
                .transitions
                .iter()
                .find(|declared| declared.property == AnimatedProperty::Position)
                .map_or(Transition::new(DEFAULT_MOTION), |declared| declared.transition);
            Some(MatchedGeometry { node: arriving, from, parent, transition })
        })
        .collect::<Vec<_>>();
    matched.sort_by_key(|entry| entry.node);
    matched
}

/// [`matched_geometry`] from the operations that brought `next` to its
/// state, for a backend that updates its snapshot in place and so has no
/// previous one to compare (L3-F30): only the nodes the diff inserted and
/// removed are looked at. The result is the same; a shared identity is
/// unique in either tree by the counts `next` keeps and what the diff
/// changed.
#[must_use]
pub fn matched_geometry_of<S: std::hash::BuildHasher>(
    diff: &crate::reconcile::TreeDiff,
    previous_rects: &HashMap<NodeId, Rect, S>,
    next: &TreeSnapshot,
) -> Vec<MatchedGeometry> {
    use crate::reconcile::TreeOp;

    let mut leaving: HashMap<NodeId, Option<NodeId>> = HashMap::new();
    let mut arriving: HashMap<NodeId, Option<NodeId>> = HashMap::new();
    let mut parents: HashMap<NodeId, Option<NodeId>> = HashMap::new();
    // How many more nodes carried each shared identity before than now.
    let mut gone: HashMap<NodeId, isize> = HashMap::new();
    let unique = |map: &mut HashMap<NodeId, Option<NodeId>>, shared: NodeId, id: NodeId| {
        map.entry(shared).and_modify(|owner| *owner = None).or_insert(Some(id));
    };
    for operation in diff.operations() {
        match operation {
            TreeOp::Remove(node) => {
                if let Some(shared) = node.shared_id {
                    unique(&mut leaving, shared, node.id);
                    parents.insert(node.id, node.parent);
                    *gone.entry(shared).or_default() += 1;
                }
            }
            TreeOp::Insert(node) => {
                if let Some(shared) = node.shared_id {
                    unique(&mut arriving, shared, node.id);
                    *gone.entry(shared).or_default() -= 1;
                }
            }
            TreeOp::Update(node) => {
                let old = diff.previous(node.id).and_then(|old| old.shared_id);
                if old != node.shared_id {
                    if let Some(shared) = old {
                        *gone.entry(shared).or_default() += 1;
                    }
                    if let Some(shared) = node.shared_id {
                        *gone.entry(shared).or_default() -= 1;
                    }
                }
            }
            TreeOp::Move { .. } => {}
        }
    }
    let mut matched = arriving
        .into_iter()
        .filter_map(|(shared, owner)| {
            let arriving = owner?;
            let left = (*leaving.get(&shared)?)?;
            let now = next.shared_count(shared);
            let before = now.checked_add_signed(gone.get(&shared).copied().unwrap_or(0))?;
            if now != 1 || before != 1 || left == arriving || next.contains(left) {
                return None;
            }
            let from = *previous_rects.get(&left)?;
            let transition = next
                .get(arriving)?
                .transitions
                .iter()
                .find(|declared| declared.property == AnimatedProperty::Position)
                .map_or(Transition::new(DEFAULT_MOTION), |declared| declared.transition);
            let parent = parents.get(&left).copied().flatten();
            Some(MatchedGeometry { node: arriving, from, parent, transition })
        })
        .collect::<Vec<_>>();
    matched.sort_by_key(|entry| entry.node);
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Node;

    #[test]
    fn an_arriving_node_moves_from_the_one_it_replaces() {
        let grid = Node::column("grid", [Node::label("thumb", "7").with_shared_id("photo")]);
        let detail = Node::column("detail", [Node::label("hero", "7").with_shared_id("photo")]);
        let previous = TreeSnapshot::from_node(&grid).unwrap();
        let next = TreeSnapshot::from_node(&detail).unwrap();
        let rects = HashMap::from([(NodeId::from_key("thumb"), Rect::new(10, 20, 30, 40))]);
        let matched = matched_geometry(&previous, &rects, &next);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].node, NodeId::from_key("hero"));
        assert_eq!(matched[0].from, Rect::new(10, 20, 30, 40));
        assert_eq!(matched[0].parent, Some(NodeId::from_key("grid")));

        let same = matched_geometry(&previous, &rects, &previous);
        assert!(same.is_empty(), "a node that stays is laid out, not matched");
    }

    #[test]
    fn matching_from_a_diff_agrees_with_matching_two_snapshots() {
        let root = |children: Vec<Node>| Node::column("root", children);
        let thumb = |key: &str| Node::label(key, "7").with_shared_id("photo");
        let rects = HashMap::from([
            (NodeId::from_key("thumb"), Rect::new(10, 20, 30, 40)),
            (NodeId::from_key("other"), Rect::new(1, 2, 3, 4)),
        ]);
        let cases = [
            (vec![thumb("thumb")], vec![thumb("hero")]),
            // Still on another node: not unique before, so no match.
            (vec![thumb("thumb"), thumb("other")], vec![thumb("hero"), thumb("other")]),
            // Two arrive: not unique after.
            (vec![thumb("thumb")], vec![thumb("hero"), thumb("hero-2")]),
            (vec![thumb("thumb")], vec![Node::label("hero", "7")]),
        ];
        for (before, after) in cases {
            let previous = TreeSnapshot::from_node(&root(before)).unwrap();
            let next = TreeSnapshot::from_node(&root(after.clone())).unwrap();
            let mut updated = previous.clone();
            let diff = updated.update(&root(after), None).unwrap();
            assert_eq!(
                matched_geometry_of(&diff, &rects, &updated),
                matched_geometry(&previous, &rects, &next)
            );
        }
    }
}
