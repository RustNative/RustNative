//! Keyboard traversal: the one rule every host that moves focus itself
//! follows, from the focused node or from where it stood before it went.

use super::snapshot::{TreeNode, TreeSnapshot};
use crate::identity::NodeId;
use crate::node::Children;

/// Where keyboard focus is in a window's tree, kept by its host from render
/// to render so that Tab goes on from there when the focused node is gone:
/// from its neighbours, not from the window's first node.
///
/// ```
/// use rustnative_core::{FocusPlace, Node, NodeId, TreeSnapshot};
///
/// // single-syntax: the example is about a snapshot's order, not about writing a tree.
/// let rows = |keys: &[&str]| {
///     TreeSnapshot::from_node(&Node::column("rows", keys.iter().map(|key| Node::button(*key, *key))))
/// };
/// let id = |key| Some(NodeId::from_key(key));
/// let mut place = FocusPlace::default();
/// place.follow(&rows(&["a", "b", "c", "d"])?, id("c"));
/// // The row is deleted: the host sees no node focused now.
/// let after = rows(&["a", "b", "d"])?;
/// place.follow(&after, None);
/// assert_eq!(after.next_focus(&place, false, |_| true), id("d"));
/// assert_eq!(after.next_focus(&place, true, |_| true), id("b"));
/// # Ok::<(), rustnative_core::TreeError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct FocusPlace {
    node: Option<NodeId>,
    /// Each container the node was in, nearest first: which of its children
    /// led to the node, and those children. The list is the container's
    /// own, shared, so noting a place in a long one costs nothing.
    path: Vec<(NodeId, usize, Children)>,
}

impl FocusPlace {
    /// Notes where focus is after a render, or after it moved: `focused` is
    /// the node that has it now. With none, a node that is no longer shown
    /// leaves its place behind; one still shown gave focus up, and the next
    /// Tab starts over. A container that takes no focus itself and held a
    /// node that is gone was given its focus by the system, as Windows does,
    /// so the place stays too.
    pub fn follow(&mut self, snapshot: &TreeSnapshot, focused: Option<NodeId>) {
        match focused {
            Some(node) if self.fell_to(snapshot, node) => {}
            Some(node) if snapshot.is_shown(node) => {
                self.node = focused;
                self.path = snapshot.path(node);
            }
            None if self.node.is_some_and(|node| snapshot.is_shown(node)) => {
                *self = Self::default();
            }
            _ => {}
        }
    }

    /// Whether focus is on `container` only because the node here is gone.
    fn fell_to(&self, snapshot: &TreeSnapshot, container: NodeId) -> bool {
        self.node.is_some_and(|gone| !snapshot.is_shown(gone))
            && self.path.iter().any(|(held, ..)| *held == container)
            && snapshot.get(container).is_some_and(|node| !node.accessibility.is_focusable())
    }
}

impl TreeSnapshot {
    /// Where Tab (`backwards` false) or Shift+Tab moves focus from `place`:
    /// the next node in tree order that is focusable, enabled, shown, and
    /// that `accept` (what only the host knows) takes, wrapping round. From
    /// nowhere it is the first or the last. `None` only when nothing can
    /// take focus.
    ///
    /// It walks from `place`, so a key press costs the distance to the next
    /// stop, not the window (L3-F30).
    ///
    /// ```
    /// use rustnative_core::{FocusPlace, Node, NodeId, TreeSnapshot};
    ///
    /// // single-syntax: the example is about a snapshot's order, not about writing a tree.
    /// let form = Node::column("form", [Node::button("ok", "OK"), Node::button("no", "Cancel")]);
    /// let snapshot = TreeSnapshot::from_node(&form)?;
    /// let ok = Some(NodeId::from_key("ok"));
    /// let no = Some(NodeId::from_key("no"));
    /// let mut place = FocusPlace::default();
    /// assert_eq!(snapshot.next_focus(&place, false, |_| true), ok);
    /// place.follow(&snapshot, ok);
    /// assert_eq!(snapshot.next_focus(&place, false, |_| true), no);
    /// assert_eq!(snapshot.next_focus(&place, true, |_| true), no, "wraps");
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn next_focus(
        &self,
        place: &FocusPlace,
        backwards: bool,
        accept: impl Fn(&TreeNode) -> bool,
    ) -> Option<NodeId> {
        let root = self.children.get(&None).and_then(|roots| roots.first()).copied()?;
        if self.get(root)?.hidden {
            return None;
        }
        let first = if backwards { self.last_shown(root) } else { root };
        let from = match place.node {
            Some(node) if self.is_shown(node) => self.beside(node, backwards),
            Some(_) => self.resume(&place.path, backwards),
            None => None,
        };
        let mut at = from.unwrap_or(first);
        // One lap: at most every node once, ending where it began.
        for _ in 0..self.nodes.len() {
            let node = self.get(at)?;
            if node.accessibility.is_focusable() && !node.disabled && accept(node) {
                return Some(at);
            }
            at = self.beside(at, backwards).unwrap_or(first);
        }
        None
    }

    /// Whether `id` is in the tree, and neither it nor a container it is in
    /// is hidden.
    fn is_shown(&self, id: NodeId) -> bool {
        self.contains(id) && !self.is_effectively_hidden(id)
    }

    /// The containers `id` is in, for [`FocusPlace`].
    fn path(&self, id: NodeId) -> Vec<(NodeId, usize, Children)> {
        std::iter::successors(self.nodes.get(&id), |node| self.nodes.get(&node.parent?))
            .filter_map(|node| {
                let parent = node.parent?;
                Some((parent, node.index, self.sources.get(&parent)?.clone()))
            })
            .collect()
    }

    /// The shown node after (before, `backwards`) where the node at the end
    /// of `path` was: beside the nearest of its old siblings that is still
    /// there, in the nearest of its containers that is still shown.
    fn resume(&self, path: &[(NodeId, usize, Children)], backwards: bool) -> Option<NodeId> {
        let (parent, index, siblings) = path.iter().find(|(parent, ..)| self.is_shown(*parent))?;
        let staying = |at: usize| {
            crate::perf::visit(1);
            let sibling = siblings.get(at)?.id();
            let node = self.nodes.get(&sibling)?;
            (node.parent == Some(*parent)).then_some(sibling)
        };
        if backwards {
            let later = (index + 1..siblings.len()).find_map(staying);
            Some(later.map_or_else(
                || self.last_shown(*parent),
                |later| self.before(later).unwrap_or(*parent),
            ))
        } else {
            let earlier = (0..*index).rev().find_map(staying);
            match earlier {
                Some(earlier) => self.after(earlier),
                None => self.beside(*parent, false),
            }
        }
    }

    /// `id`'s children that are not hidden, in order.
    fn shown(&self, id: NodeId) -> impl DoubleEndedIterator<Item = NodeId> + '_ {
        self.child_ids(id).iter().copied().filter(move |child| self.is_unhidden(*child))
    }

    fn is_unhidden(&self, id: NodeId) -> bool {
        self.get(id).is_some_and(|node| !node.hidden)
    }

    /// The last shown node under `id`, or `id` when it has none.
    fn last_shown(&self, mut id: NodeId) -> NodeId {
        while let Some(last) = self.shown(id).next_back() {
            id = last;
        }
        id
    }

    /// The shown node after `id` in tree order, or before it.
    fn beside(&self, id: NodeId, backwards: bool) -> Option<NodeId> {
        if backwards {
            return self.before(id);
        }
        self.shown(id).next().or_else(|| self.after(id))
    }

    /// The shown node before `id` in tree order.
    fn before(&self, id: NodeId) -> Option<NodeId> {
        let node = self.nodes.get(&id)?;
        let parent = node.parent?;
        let earlier = self.child_ids(parent).get(..node.index)?;
        let previous = earlier.iter().rev().copied().find(|id| self.is_unhidden(*id));
        Some(previous.map_or(parent, |previous| self.last_shown(previous)))
    }

    /// The shown node after `id` and everything in it, in tree order.
    fn after(&self, mut id: NodeId) -> Option<NodeId> {
        loop {
            let node = self.nodes.get(&id)?;
            let parent = node.parent?;
            let later = self.child_ids(parent).get(node.index + 1..)?;
            if let Some(next) = later.iter().copied().find(|id| self.is_unhidden(*id)) {
                return Some(next);
            }
            id = parent;
        }
    }
}
