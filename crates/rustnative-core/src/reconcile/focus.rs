//! Keyboard traversal: the one rule every host that moves focus itself
//! follows, from the focused node or from where it stood before it went.
//!
//! The radio buttons that one container holds itself are one group, as in a
//! browser and in GTK: Tab stops at one of them, and the arrow keys go from
//! one to the next and choose it.

use super::snapshot::{TreeNode, TreeSnapshot};
use crate::control::Control;
use crate::identity::NodeId;
use crate::input::{KeyCode, KeyModifiers};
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
/// assert_eq!(after.next_focus(&place, false, |_| true, |_| true), id("d"));
/// assert_eq!(after.next_focus(&place, true, |_| true, |_| true), id("b"));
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
    /// Of the radio buttons in one container the chosen one is a stop. With
    /// none chosen, or a chosen one that takes no focus or that a virtual
    /// list has not built, it is the first that `in_view` says a person sees
    /// ([`VirtualLists::shows`](crate::VirtualLists::shows)), or else the
    /// first. From any of them the next stop is outside, unless nothing else
    /// takes focus; [`Self::next_radio`] moves among them.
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
    /// assert_eq!(snapshot.next_focus(&place, false, |_| true, |_| true), ok);
    /// place.follow(&snapshot, ok);
    /// assert_eq!(snapshot.next_focus(&place, false, |_| true, |_| true), no);
    /// assert_eq!(snapshot.next_focus(&place, true, |_| true, |_| true), no, "wraps");
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn next_focus(
        &self,
        place: &FocusPlace,
        backwards: bool,
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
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
        let left = place.node.and_then(|node| self.radio_group(node));
        let mut stops = self.stops(&accept, &in_view);
        let mut at = from.unwrap_or(first);
        // One lap: at most every node once, ending where it began.
        for _ in 0..self.nodes.len() {
            let node = self.get(at)?;
            if (left.is_none() || self.radio_group(at) != left) && stops(node) {
                return Some(at);
            }
            at = self.beside(at, backwards).unwrap_or(first);
        }
        let stays = place.node.filter(|id| {
            self.is_shown(*id)
                && self.get(*id).is_some_and(|node| takes_focus(node) && accept(node))
        });
        stays.or_else(|| self.radio_stop(left?, &accept, &in_view))
    }

    /// Every node Tab stops at ([`Self::next_focus`]), in order.
    #[must_use]
    pub fn tab_order(
        &self,
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
    ) -> Vec<NodeId> {
        let mut stops = self.stops(&accept, &in_view);
        self.ordered_nodes()
            .into_iter()
            .filter(|node| self.is_shown(node.id) && stops(node))
            .map(|node| node.id)
            .collect()
    }

    /// Whether Tab stops at a node that is shown, asked in tree order: the
    /// last radio buttons met are remembered, so that many are read once.
    fn stops<'a>(
        &'a self,
        accept: &'a impl Fn(&TreeNode) -> bool,
        in_view: &'a impl Fn(&TreeNode) -> bool,
    ) -> impl FnMut(&TreeNode) -> bool + 'a {
        let mut met = None;
        move |node| {
            let Some(group) = self.radio_group(node.id) else {
                return takes_focus(node) && accept(node);
            };
            if met.is_none_or(|(met, _)| met != group) {
                met = Some((group, self.radio_stop(group, accept, in_view)));
            }
            met == Some((group, Some(node.id)))
        }
    }

    /// The radio button that `key`, pressed on the radio button `focused`,
    /// goes to and chooses: Down and Right the next one its container holds
    /// that is enabled, shown and taken by `accept`, Up and Left the one
    /// before, wrapping round. Left and Right mean the same from right to
    /// left, as in a browser. `None` for any other key or node, with a
    /// modifier held, when `focused` is disabled, and when there is no other
    /// to go to.
    ///
    /// In a virtual list it goes to no radio button that `in_view` says a
    /// person does not see ([`VirtualLists::shows`](crate::VirtualLists::shows)),
    /// and past none that the list has not built: it stops at the last one in
    /// view, and goes round only a list that is built whole.
    ///
    /// A host that moves focus itself focuses it and dispatches
    /// [`Event::Toggled`](crate::Event::Toggled) with `on: true` for it.
    ///
    /// ```
    /// use rustnative_core::{KeyCode, KeyModifiers, Node, NodeId, TreeSnapshot};
    ///
    /// // single-syntax: the example is about a snapshot's order, not about writing a tree.
    /// let sizes = ["small", "medium", "large"].map(|size| Node::radio(size, size, size == "small"));
    /// let snapshot = TreeSnapshot::from_node(&Node::column("sizes", sizes))?;
    /// let id = NodeId::from_key;
    /// let press = |from, key| {
    ///     snapshot.next_radio(id(from), key, KeyModifiers::default(), |_| true, |_| true)
    /// };
    /// assert_eq!(press("small", KeyCode::ArrowDown), Some(id("medium")));
    /// assert_eq!(press("small", KeyCode::ArrowUp), Some(id("large")), "wraps");
    /// assert_eq!(press("small", KeyCode::Home), None);
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn next_radio(
        &self,
        focused: NodeId,
        key: KeyCode,
        modifiers: KeyModifiers,
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
    ) -> Option<NodeId> {
        let backwards = match key {
            KeyCode::ArrowDown | KeyCode::ArrowRight => false,
            KeyCode::ArrowUp | KeyCode::ArrowLeft => true,
            _ => return None,
        };
        if modifiers != KeyModifiers::default() {
            return None;
        }
        let group = self.radio_group(focused)?;
        let mut last = self.get(focused).filter(|node| !node.disabled)?;
        let items = self.get(group)?.virtualization.map(|list| list.item_count.max(1));
        let siblings = self.child_ids(group);
        let from = last.index;
        for step in 1..siblings.len() {
            let ahead = if backwards { siblings.len() - step } else { step };
            let node = self.get(*siblings.get((from + ahead) % siblings.len())?)?;
            // What a list has not built between the two may be one as well.
            let (first, second) = if backwards { (node, last) } else { (last, node) };
            if items.is_some_and(|items| (item(first) + 1) % items != item(second)) {
                return None;
            }
            if is_radio(node) && !node.hidden && takes_focus(node) && accept(node) {
                return in_view(node).then_some(node.id);
            }
            last = node;
        }
        None
    }

    /// The container whose radio buttons `id` is one of.
    fn radio_group(&self, id: NodeId) -> Option<NodeId> {
        self.get(id).filter(|node| is_radio(node))?.parent
    }

    /// The radio buttons `group` holds itself that are not hidden, in order.
    fn radios(&self, group: NodeId) -> impl Iterator<Item = &TreeNode> + '_ {
        self.shown(group).filter_map(|child| self.get(child)).filter(|node| is_radio(node))
    }

    /// Where Tab enters the radio buttons of `group`.
    fn radio_stop(
        &self,
        group: NodeId,
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
    ) -> Option<NodeId> {
        let (mut first, mut first_seen) = (None, None);
        for node in self.radios(group).filter(|node| takes_focus(node) && accept(node)) {
            if matches!(node.control, Some(Control::Radio { selected: true, .. })) {
                return Some(node.id);
            }
            first = first.or(Some(node.id));
            if first_seen.is_none() && in_view(node) {
                first_seen = Some(node.id);
            }
        }
        first_seen.or(first)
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

fn takes_focus(node: &TreeNode) -> bool {
    node.accessibility.is_focusable() && !node.disabled
}

/// Which item of its list `node` is.
fn item(node: &TreeNode) -> usize {
    node.item_index.unwrap_or(node.index)
}

fn is_radio(node: &TreeNode) -> bool {
    matches!(node.control, Some(Control::Radio { .. }))
}
