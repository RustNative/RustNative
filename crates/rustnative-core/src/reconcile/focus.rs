//! Keyboard traversal: the one rule every host that moves focus itself
//! follows, from the focused node or from where it stood before it went.
//!
//! The radio buttons that one container holds itself are one group, as in a
//! browser and in GTK: Tab stops at one of them, and the arrow keys go from
//! one to the next and choose it. So are the tabs a tab list holds itself, and
//! the buttons a toolbar does, which the arrow keys choose nothing among.
//!
//! A component makes the rows of its own list or tree one stop too: it lets
//! the current row alone take the focus, and moves it there itself
//! ([`crate::InputRequests::focus`], [`TreeSnapshot::goes_along_rows`]).

use super::snapshot::{TreeNode, TreeSnapshot};
use crate::control::Control;
use crate::event::Event;
use crate::geometry::LayoutDirection;
use crate::identity::NodeId;
use crate::input::{KeyCode, KeyModifiers};
use crate::kind::NodeKind;
use crate::node::Children;
use crate::semantics::AccessibilityRole;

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
    /// Of the radio buttons in one container, or the tabs in one tab list, the
    /// chosen one is a stop. With none chosen, or a chosen one that takes no
    /// focus or that a virtual list has not built, it is the first that
    /// `in_view` says a person sees
    /// ([`VirtualLists::shows`](crate::VirtualLists::shows)), or else the
    /// first, as it is of the buttons in a toolbar. From any of them the next
    /// stop is outside, unless nothing else takes focus;
    /// [`Self::next_in_group`] moves among them.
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
        let left = place.node.and_then(|node| self.group(node));
        let mut stops = self.stops(&accept, &in_view);
        let mut at = from.unwrap_or(first);
        // One lap: at most every node once, ending where it began.
        for _ in 0..self.nodes.len() {
            let node = self.get(at)?;
            if (left.is_none() || self.group(at) != left) && stops(node) {
                return Some(at);
            }
            at = self.beside(at, backwards).unwrap_or(first);
        }
        let stays = place.node.filter(|id| {
            self.is_shown(*id)
                && self.get(*id).is_some_and(|node| takes_focus(node) && accept(node))
        });
        stays.or_else(|| self.group_stop(left?, &accept, &in_view))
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
    /// last group met is remembered, so that a long one is read once.
    fn stops<'a>(
        &'a self,
        accept: &'a impl Fn(&TreeNode) -> bool,
        in_view: &'a impl Fn(&TreeNode) -> bool,
    ) -> impl FnMut(&TreeNode) -> bool + 'a {
        let mut met = None;
        move |node| {
            let Some(group) = self.group(node.id) else {
                return takes_focus(node) && accept(node);
            };
            if met.is_none_or(|(met, _)| met != group) {
                met = Some((group, self.group_stop(group, accept, in_view)));
            }
            met == Some((group, Some(node.id)))
        }
    }

    /// Where `key`, pressed on `focused`, goes among the radio buttons one
    /// container holds itself, the tabs of a tab list or the buttons of a
    /// toolbar, and the event that chooses what it goes to: a radio button and
    /// a tab are chosen as the focus comes to them, a toolbar's button is not.
    /// `None` for any other key or node, with a modifier held, when `focused`
    /// is disabled, and when there is no other to go to.
    ///
    /// Down and Right go to the next one that is enabled, shown and taken by
    /// `accept`, Up and Left to the one before, wrapping round. Among radio
    /// buttons Left and Right mean the same from right to left, as in a
    /// browser. Among the others they go where they point, by the direction
    /// of the container, which is the window's `direction` unless a node says
    /// otherwise; and Up and Down go nowhere in a row, Left and Right nowhere
    /// in a column.
    ///
    /// In a virtual list it goes to nothing that `in_view` says a person does
    /// not see ([`VirtualLists::shows`](crate::VirtualLists::shows)), and past
    /// nothing that the list has not built: it stops at the last one in view,
    /// and goes round only a list that is built whole.
    ///
    /// A host that moves focus itself focuses it and dispatches the event.
    ///
    /// ```
    /// use rustnative_core::{Event, KeyCode, KeyModifiers, LayoutDirection, Node, NodeId, TreeSnapshot};
    ///
    /// // single-syntax: the example is about a snapshot's order, not about writing a tree.
    /// let sizes = ["small", "medium", "large"].map(|size| Node::radio(size, size, size == "small"));
    /// let snapshot = TreeSnapshot::from_node(&Node::column("sizes", sizes))?;
    /// let press = |from, key| {
    ///     let (from, none, ltr) = (NodeId::from_key(from), KeyModifiers::default(), LayoutDirection::Ltr);
    ///     snapshot.next_in_group(from, key, none, ltr, |_| true, |_| true)
    /// };
    /// let chosen = |key| (NodeId::from_key(key), Some(Event::Toggled { target: NodeId::from_key(key), on: true }));
    /// assert_eq!(press("small", KeyCode::ArrowDown), Some(chosen("medium")));
    /// assert_eq!(press("small", KeyCode::ArrowUp), Some(chosen("large")), "wraps");
    /// assert_eq!(press("small", KeyCode::Home), None);
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn next_in_group(
        &self,
        focused: NodeId,
        key: KeyCode,
        modifiers: KeyModifiers,
        direction: LayoutDirection,
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
    ) -> Option<(NodeId, Option<Event>)> {
        use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
        let group = self.group(focused)?;
        let (container, among) = group;
        let kind = self.get(container)?.kind;
        let across = matches!(key, ArrowLeft | ArrowRight);
        let backwards = match key {
            ArrowDown | ArrowRight => false,
            ArrowUp | ArrowLeft => true,
            _ => return None,
        };
        let nowhere = among != Among::Radios
            && (kind == NodeKind::Row && !across || kind == NodeKind::Column && across);
        if nowhere || modifiers != KeyModifiers::default() {
            return None;
        }
        let mirrored =
            among != Among::Radios && across && self.direction_of(direction, container).is_rtl();
        let backwards = backwards != mirrored;
        let mut last = self.get(focused).filter(|node| !node.disabled)?;
        let items = self.get(container)?.virtualization.map(|list| list.item_count.max(1));
        let siblings = self.child_ids(container);
        let from = last.index;
        for step in 1..siblings.len() {
            let ahead = if backwards { siblings.len() - step } else { step };
            let node = self.get(*siblings.get((from + ahead) % siblings.len())?)?;
            // What a list has not built between the two may be one as well.
            let (first, second) = if backwards { (node, last) } else { (last, node) };
            if items.is_some_and(|items| (item(first) + 1) % items != item(second)) {
                return None;
            }
            let one = self.group(node.id) == Some(group);
            if one && !node.hidden && takes_focus(node) && accept(node) {
                let chosen = match among {
                    Among::Radios => Some(Event::Toggled { target: node.id, on: true }),
                    Among::Tabs => Some(Event::Click { target: node.id }),
                    Among::Tools => None,
                };
                return in_view(node).then_some((node.id, chosen));
            }
            last = node;
        }
        None
    }

    /// Whether `id` is one of several that the arrow keys go among
    /// ([`Self::next_in_group`]) and Tab leaves together, for a host that
    /// moves the focus itself only where its own way is another.
    #[must_use]
    pub fn is_in_group(&self, id: NodeId) -> bool {
        self.group(id).is_some()
    }

    /// Whether `key`, pressed on `focused` without a modifier, is one with
    /// which its component goes along the rows of a list or a tree: an arrow
    /// key, Home or End, and in a list Page Up or Page Down, on the one row that
    /// takes the focus there of several that are buttons, or the only row that a
    /// longer list has built so far ([`InputRequests::focus`]). A host whose own
    /// way is to move the focus or to scroll by it leaves it to the component,
    /// and tells it before anything else.
    ///
    /// [`InputRequests::focus`]: crate::InputRequests::focus
    ///
    /// ```
    /// use rustnative_core::{AccessibilityInfo, AccessibilityRole, KeyCode, KeyModifiers, Node, NodeId, TreeSnapshot};
    ///
    /// // single-syntax: the example is about a snapshot's rows, not about writing a tree.
    /// let row = |key: &str, current| {
    ///     let info = AccessibilityInfo::new(AccessibilityRole::ListItem).focusable(current);
    ///     Node::button(key, key).with_accessibility(info)
    /// };
    /// let list = Node::column("list", [row("a", true), row("b", false)])
    ///     .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List));
    /// let snapshot = TreeSnapshot::from_node(&list)?;
    /// let goes = |key| snapshot.goes_along_rows(NodeId::from_key("a"), key, KeyModifiers::default());
    /// assert!(goes(KeyCode::ArrowDown) && !goes(KeyCode::Enter));
    /// # Ok::<(), rustnative_core::TreeError>(())
    /// ```
    #[must_use]
    pub fn goes_along_rows(&self, focused: NodeId, key: KeyCode, modifiers: KeyModifiers) -> bool {
        use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, PageDown, PageUp};
        let role = |id: NodeId| self.get(id).map(|node| node.accessibility.role());
        let row = role(focused);
        let list = self.get(focused).and_then(|node| node.parent);
        let along = matches!(key, ArrowDown | ArrowLeft | ArrowRight | ArrowUp | End | Home);
        let of = match row {
            Some(AccessibilityRole::ListItem) if along || matches!(key, PageDown | PageUp) => {
                AccessibilityRole::List
            }
            // A tree has no pages of its own: the host scrolls it.
            Some(AccessibilityRole::TreeItem) if along => AccessibilityRole::Tree,
            _ => return false,
        };
        let Some(list) = list.filter(|list| role(*list) == Some(of)) else { return false };
        if modifiers != KeyModifiers::default() {
            return false;
        }
        let mut others = self
            .shown(list)
            .filter(|id| *id != focused && role(*id) == row)
            .filter_map(|id| self.get(id));
        // Of texts and one button no component goes along: the others are
        // something to press as well. A list that has built no other row yet
        // does not know what they are.
        let more = self.get(list).and_then(|list| list.virtualization);
        let (mut alone, mut presses) = (more.is_some_and(|list| list.item_count > 1), false);
        others.all(|node| {
            alone = false;
            presses |= node.kind == NodeKind::Button && !node.disabled;
            !node.accessibility.is_focusable()
        }) && (presses || alone)
    }

    /// The container that holds the group `id` is one of, and what kind.
    fn group(&self, id: NodeId) -> Option<(NodeId, Among)> {
        let node = self.get(id)?;
        let parent = node.parent?;
        if is_radio(node) {
            return Some((parent, Among::Radios));
        }
        // The one lookup more is for a button only.
        if node.kind != NodeKind::Button {
            return None;
        }
        let among = match (self.get(parent)?.accessibility.role(), node.accessibility.role()) {
            (AccessibilityRole::TabList, AccessibilityRole::Tab) => Among::Tabs,
            (AccessibilityRole::Toolbar, _) => Among::Tools,
            _ => return None,
        };
        Some((parent, among))
    }

    /// Where Tab enters `group`.
    fn group_stop(
        &self,
        group: (NodeId, Among),
        accept: impl Fn(&TreeNode) -> bool,
        in_view: impl Fn(&TreeNode) -> bool,
    ) -> Option<NodeId> {
        let (mut first, mut first_seen) = (None, None);
        let held = self.shown(group.0).filter(|child| self.group(*child) == Some(group));
        let held = held.filter_map(|child| self.get(child));
        for node in held.filter(|node| takes_focus(node) && accept(node)) {
            let chosen = match group.1 {
                Among::Radios => {
                    matches!(node.control, Some(Control::Radio { selected: true, .. }))
                }
                Among::Tabs => node.accessibility.selected_state() == Some(true),
                Among::Tools => false,
            };
            if chosen {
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

/// What the arrow keys go among in one container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Among {
    /// Its radio buttons.
    Radios,
    /// The tabs of a tab list. (A tab bar is one node.)
    Tabs,
    /// The buttons of a toolbar.
    Tools,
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
