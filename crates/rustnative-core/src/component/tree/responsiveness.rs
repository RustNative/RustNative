//! The tree's side of Milestone 54: deferrable messages delivered in time
//! slices, suspension of hidden subtrees, deferred values, and the report
//! of components whose props can never be skipped.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use super::{Above, Bound, ComponentTree, RenderError};
use crate::identity::ComponentId;
use crate::node::Node;
use crate::panic::Kept;
use crate::scheduler::TaskHandle;
use crate::semantics::AccessibilityRole;
use crate::state::Store;

impl ComponentTree {
    /// How long one slice of deferrable work may take before the tree
    /// yields to the host (default: 4 ms, a quarter of a 60 Hz frame).
    pub fn set_render_budget(&mut self, budget: Duration) {
        self.render_budget = budget;
    }

    /// Whether deferrable messages are waiting. A host that sees this after
    /// a pump asks for another through its resume
    /// ([`crate::Application::request_deferred_pump_for`]), rather than
    /// waiting for input or queueing a pump beside the resume (R2).
    ///
    /// One sent since the last drain counts too: sent from a render, or from
    /// a deferrable message being delivered, it waits in the sink until the
    /// next pump queues it, and a host that did not see it would never pump
    /// for it.
    #[must_use]
    pub fn has_deferred_work(&self) -> bool {
        !self.deferred_messages.is_empty()
            || self
                .message_sink
                .borrow()
                .iter()
                .any(|queued| queued.priority == crate::scheduler::Priority::Deferrable)
    }

    /// Whether a task is ready for the next [`Self::pump_tasks`]. A host
    /// pumping only when woken never needs this: a pump that ends with work
    /// ready calls the host's resume itself ([`crate::HostWake`]). A host
    /// that must see every task finish (a server render, a test harness)
    /// pumps again while it is true.
    #[must_use]
    pub fn has_ready_tasks(&self) -> bool {
        self.local.has_ready_work() || self.scheduler.has_ready_work()
    }

    /// Has the tree act (`act` dispatches a person's event to it, say), and
    /// follows the tasks that begins to their end, with those they begin in
    /// their turn: [`Self::has_tracked_work`]. For a host that may let the tree
    /// go at any time, but not in the middle of what somebody asked for. What
    /// is followed, and what is not: `scheduler/tracked.rs`. What changed
    /// before and is not shown yet is rendered first, as nothing of the act.
    pub fn tracking_work<R>(&mut self, act: impl FnOnce(&mut Self) -> R) -> R {
        // What waits to be shown is nothing of this.
        if !self.message_sink.borrow().is_empty() || self.stores_changed() {
            let tracked = self.drain_messages();
            self.render_after(tracked);
        }
        let _following = self.scheduler.following();
        act(self)
    }

    /// Whether a task begun under [`Self::tracking_work`] goes on, or its
    /// result or a message it sent waits for the next [`Self::pump_tasks`]. The
    /// host is woken when the last one has ended.
    #[must_use]
    pub fn has_tracked_work(&self) -> bool {
        self.scheduler.has_tracked_work()
    }

    /// Delivers deferrable messages until the render budget is spent.
    /// Returns whether any was delivered, and whether they are of something
    /// that is followed ([`Self::tracking_work`]).
    pub(super) fn deliver_deferred_slice(&mut self) -> (bool, bool) {
        if self.deferred_messages.is_empty() {
            return (false, false);
        }
        // The host clock, through the executor: a target with no system
        // clock (a browser subtree) still slices deferred work.
        let started = self.scheduler.now();
        let (mut delivered, mut tracked) = (false, false);
        while let Some(queued) = self.deferred_messages.pop_front() {
            tracked = queued.tracked.is_some();
            let _following = tracked.then(|| self.scheduler.following());
            delivered |= self.deliver(queued.target, queued.message);
            // The others are the next slice: they share no render.
            if self.deferred_messages.front().is_some_and(|next| next.tracked.is_some() != tracked)
            {
                break;
            }
            if self.scheduler.now().saturating_sub(started) >= self.render_budget {
                break;
            }
        }
        (delivered, tracked)
    }

    /// Delivers one slice of deferrable messages — as many as fit the
    /// render budget — and renders. Returns whether anything changed.
    ///
    /// A host calls this when no input is waiting, and again (after
    /// handling any input that arrived) while [`Self::has_deferred_work`]:
    /// so deferrable work never delays the response to input, and each
    /// slice commits whole — a frame never shows half of one.
    pub fn pump_deferred(&mut self) -> bool {
        let (delivered, tracked) = self.deliver_deferred_slice();
        if delivered {
            self.render_after(tracked);
        }
        delivered
    }

    /// Marks the whole window as in the background (minimized) or not:
    /// every component's scope is suspended while it is.
    pub fn set_backgrounded(&mut self, backgrounded: bool) {
        if self.backgrounded != backgrounded {
            self.backgrounded = backgrounded;
            self.update_visibility();
        }
    }

    /// Suspends the task scopes of components whose output is hidden, and
    /// resumes those shown again (see [`crate::scheduler::suspend`]).
    pub(super) fn update_visibility(&mut self) {
        let all = self.components.keys().copied().collect::<Vec<_>>();
        // The root's own output, not the assembled view: outside a render that
        // has each disabled command's state in it, which is read when it is
        // needed and would stay here once the command is enabled again.
        let root = self.components.get(&ComponentId::ROOT).and_then(|entry| entry.view.clone());
        if let Some(root) = root {
            self.walk_visibility(Some(&root), &Above::default(), &all);
        }
    }

    /// [`Self::update_visibility`] for the components that rendered and
    /// those inside them, which is all a render can have hidden or shown:
    /// each is walked from where it sits, as recorded the last time
    /// (L3-F30). The first render, a render of the root, and a background
    /// change walk everything.
    pub(super) fn update_visibility_of(&mut self, rendered: &[ComponentId]) {
        // Who is not inside who asked for it, and who has it there, now or the
        // last time.
        let anywhere = self.strays.iter().flat_map(|(id, strays)| strays.iter().chain([id]));
        let anywhere = anywhere.copied().collect::<HashSet<_>>();
        let was_anywhere = std::mem::replace(&mut self.anywhere, anywhere.clone());
        let anywhere = anywhere.union(&was_anywhere).copied().collect::<HashSet<_>>();
        if self.backgrounded
            || rendered.contains(&ComponentId::ROOT)
            || !self.above.contains_key(&ComponentId::ROOT)
            || anywhere.iter().any(|id| !self.components.contains_key(id))
        {
            self.update_visibility();
            return;
        }
        let set: HashSet<ComponentId> = rendered.iter().copied().collect();
        let top = |id: ComponentId| {
            let mut current = self.parents.get(&id);
            while let Some(parent) = current {
                if set.contains(parent) {
                    return false;
                }
                current = self.parents.get(parent);
            }
            true
        };
        let tops = set.iter().copied().filter(|id| top(*id)).collect::<Vec<_>>();
        // Content may have gone from one to another: each is walked from where
        // things were before, and neither knows of both places.
        let is_handed_on = |id: &ComponentId| {
            std::iter::successors(self.parents.get(id), |id| self.parents.get(id))
                .any(|above| self.receivers.contains_key(above))
        };
        if tops.len() > 1 && tops.iter().any(is_handed_on) {
            self.update_visibility();
            return;
        }
        let walks = tops.into_iter().map(|id| {
            // A component its parent leaves out of the assembled view (a
            // parent rendering another child's output as its own) is placed
            // nowhere: nothing of it is walked, and it shares the visibility
            // of its nearest placed ancestor.
            let recorded = self.above.get(&id).cloned();
            let above = recorded.or_else(|| self.above_where_spliced(id));
            let scope = self.scope_of(id, above.as_ref());
            (id, above, scope)
        });
        let walks = walks.collect::<Vec<_>>();
        // Who stands elsewhere, or did, is not all where it is walked.
        let is_elsewhere = |(_, _, scope): &(ComponentId, _, Vec<ComponentId>)| {
            scope.iter().any(|id| anywhere.contains(id))
        };
        if walks.iter().any(is_elsewhere) {
            self.update_visibility();
            return;
        }
        for (id, above, scope) in walks {
            // Walked as it sits in the assembled view: its own output holds
            // content handed to it as it was handed, which the assembled
            // view has since replaced with the giver's current output.
            let Some(view) = self.output_at(id, above.as_ref()).cloned() else { continue };
            match above {
                Some(above) => self.walk_visibility(Some(&view), &above, &scope),
                None => self.walk_visibility(None, &Above::default(), &scope),
            }
        }
    }

    /// The components whose places a walk of component `id`'s output, which sits
    /// as `above` says, finds: it and those below it.
    fn scope_of(&self, id: ComponentId, above: Option<&Above>) -> Vec<ComponentId> {
        // With the children its parent handed it (content given to a
        // container), whose place is in its output, not their parent's,
        // and what one further up handed to that one, and so on.
        let mut scope = vec![id];
        // Each one placed inside it last time, or placed nowhere.
        let from = std::iter::successors(self.parents.get(&id), |id| self.parents.get(id));
        for from in from.filter(|from| self.receivers.contains_key(from)) {
            let inside = |child: &ComponentId| match (self.above.get(child), above) {
                (None, _) => true,
                (Some(placed), Some(here)) => placed.path.starts_with(&here.path),
                (Some(_), None) => false,
            };
            let children = self.components.get(from).map(|entry| entry.children.values());
            let children = children.into_iter().flatten().copied();
            scope.extend(children.filter(|child| *child != id && inside(child)));
        }
        let mut index = 0;
        while let Some(component) = scope.get(index).copied() {
            index += 1;
            if let Some(entry) = self.components.get(&component) {
                scope.extend(entry.children.values().copied());
            }
        }
        scope
    }

    /// Walks `view`, which sits under nodes that hide it and make it inert
    /// as `above` says, recording where each component found in it sits, and
    /// suspends or resumes the components of `scope` by what it finds.
    fn walk_visibility(&mut self, view: Option<&Node>, above: &Above, scope: &[ComponentId]) {
        let mut shown: HashSet<ComponentId> = HashSet::new();
        let mut authored: HashSet<ComponentId> = HashSet::new();
        let mut placed: Vec<(ComponentId, Above)> = Vec::new();
        // The commands bound above each node, as a chain of links: a node
        // with a command adds one, every other shares its parent's.
        let mut links: Vec<(Option<usize>, Bound)> = Vec::new();
        let mut top = None;
        for id in &above.commands {
            links.push((top, *id));
            top = Some(links.len() - 1);
        }
        // Each node's child-index path below `view`, as links likewise.
        let mut steps: Vec<(Option<usize>, usize)> = Vec::new();
        for id in scope {
            self.binders.remove(id);
            self.dialogs.remove(id);
        }
        let mut pending = view
            .map(|view| (view, above.hidden, above.inert, top, None))
            .into_iter()
            .collect::<Vec<_>>();
        while let Some((node, parent_hidden, parent_inert, chain, step)) = pending.pop() {
            crate::perf::visit(1);
            let hidden = parent_hidden || node.is_hidden();
            let inert = parent_inert || hidden || node.is_disabled();
            let owned = self.node_owners.get(&node.id());
            if let Some((owner, _)) = owned {
                authored.insert(*owner);
                if let Some(command) = node.command() {
                    let path = path_of(step, &steps, &above.path);
                    self.binders.entry(*owner).or_default().push((command, path));
                }
                if node.accessibility().role() == AccessibilityRole::Dialog {
                    let path = path_of(step, &steps, &above.path);
                    self.dialogs.entry(*owner).or_default().push(path);
                }
                if !hidden {
                    shown.insert(*owner);
                }
                // A component's root as its parent placed it: what sits
                // above it.
                let own_root = self.components.get(owner).and_then(|entry| entry.view.as_deref());
                if own_root.is_some_and(|root| root.id() == node.id()) {
                    let mut commands = Vec::new();
                    let mut link = chain;
                    while let Some(index) = link {
                        let (parent, id) = links[index];
                        commands.push(id);
                        link = parent;
                    }
                    commands.reverse();
                    let path = path_of(step, &steps, &above.path);
                    let place =
                        Above { hidden: parent_hidden, inert: parent_inert, commands, path };
                    // A parent that renders this component's output as its
                    // own, authoring no node, sits where it does: its next
                    // render is walked from here.
                    let mut current = *owner;
                    while let Some(parent) = self.parents.get(&current).copied().filter(|parent| {
                        self.components
                            .get(parent)
                            .and_then(|entry| entry.view.as_deref())
                            .is_some_and(|root| root.id() == node.id())
                    }) {
                        placed.push((parent, place.clone()));
                        current = parent;
                    }
                    placed.push((*owner, place));
                }
            }
            let chain = match node.command() {
                Some(id) => {
                    links.push((chain, (owned.map_or(ComponentId::ROOT, |(owner, _)| *owner), id)));
                    Some(links.len() - 1)
                }
                None => chain,
            };
            for (index, child) in node.child_nodes().iter().enumerate().rev() {
                steps.push((step, index));
                pending.push((child, hidden, inert, chain, Some(steps.len() - 1)));
            }
        }
        // What the walk did not place is placed nowhere now.
        let placed_now: HashSet<ComponentId> = placed.iter().map(|(owner, _)| *owner).collect();
        // One that stood elsewhere, and may until who has it there has the new one,
        // is known by this place alone, which it may lose.
        let was_outside = |(id, _): &(ComponentId, Above)| {
            self.above.get(id).is_some_and(|before| !before.path.starts_with(&above.path))
        };
        let outside = placed.iter().filter(|one| was_outside(one)).map(|(owner, _)| *owner);
        let outside = outside.collect::<Vec<_>>();
        self.anywhere.extend(outside);
        for id in scope {
            if !placed_now.contains(id) {
                self.above.remove(id);
            }
        }
        for (owner, place) in placed {
            self.above.insert(owner, place);
        }
        // Their commands are put in tree order again from where they are.
        self.placed_again.extend_from_slice(scope);
        // A component that authors no node of its own shares its parent's
        // visibility; one outside the walk keeps what it had.
        let in_scope: HashSet<ComponentId> = scope.iter().copied().collect();
        let mut hidden_now: HashMap<ComponentId, bool> = HashMap::new();
        for id in scope {
            let mut current = *id;
            let hidden = loop {
                if authored.contains(&current) {
                    break !shown.contains(&current);
                }
                if !in_scope.contains(&current) {
                    break self.hidden.contains(&current);
                }
                match self.parents.get(&current) {
                    Some(parent) => current = *parent,
                    None => break false,
                }
            };
            hidden_now.insert(*id, self.backgrounded || hidden);
        }
        for (id, now_hidden) in hidden_now {
            let Some(entry) = self.components.get(&id) else { continue };
            if now_hidden != self.hidden.contains(&id) {
                if now_hidden {
                    entry.task_scope.suspend();
                } else {
                    entry.task_scope.resume();
                }
            }
            if now_hidden {
                self.hidden.insert(id);
            } else {
                self.hidden.remove(&id);
            }
        }
        if scope.len() == self.components.len() {
            let components = &self.components;
            self.hidden.retain(|id| components.contains_key(id));
        }
    }
    /// The components whose tasks are suspended because they are hidden.
    #[must_use]
    pub fn suspended_components(&self) -> Vec<String> {
        let mut paths =
            self.hidden.iter().filter_map(|id| self.paths.get(id).cloned()).collect::<Vec<_>>();
        paths.sort();
        paths
    }

    /// The components whose props type compared unequal to its own clone —
    /// they re-render whenever their parent does, because their props can
    /// never be found equal (`C04-1`). Checked in debug builds.
    #[must_use]
    pub fn unskippable_components(&self) -> Vec<&'static str> {
        self.unskippable.iter().copied().collect()
    }
}

/// A value computed off the UI thread from an input, where the component
/// keeps showing the previous result while a newer one is prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deferred<T> {
    /// The most recent result, if any has been computed.
    pub current: Option<T>,
    /// Whether a newer result is being computed — what a component shows
    /// as "stale" or "updating".
    pub pending: bool,
}

struct DeferredSlot<I, O: 'static> {
    input: RefCell<Option<Kept<I>>>,
    requested: Cell<u64>,
    result: Store<(Option<O>, u64)>,
    task: RefCell<Option<TaskHandle>>,
}

impl<I, O> Drop for DeferredSlot<I, O> {
    fn drop(&mut self) {
        if let Some(task) = self.task.borrow_mut().take() {
            task.cancel();
        }
    }
}

impl<M: Send + 'static> crate::ComponentContext<'_, M> {
    /// The result of `compute(input)`, computed off the UI thread and kept
    /// under `key` (`C02`).
    ///
    /// When `input` changes (by value), the computation for the previous
    /// input is cancelled — superseded work is discarded — and a new one
    /// starts. Until it finishes, [`Deferred::current`] is the previous
    /// result and [`Deferred::pending`] is `true`, so the component keeps
    /// showing content and can show that it is updating. The component
    /// re-renders when the new result arrives; an input change never waits
    /// for it, so typing stays as fast as the rest of the render.
    ///
    /// Choose an `O` that is cheap to clone (an `Arc` of a large result):
    /// the component receives a copy on every render.
    ///
    /// `key` names one value of one type. In a later render with other
    /// types it starts afresh, cancelling the earlier computation, and the
    /// render reports [`RenderError::DeferredType`]. A second use in one
    /// render computes nothing and is never pending: the first use stands,
    /// and the render reports [`RenderError::DuplicateDeferredKey`].
    pub fn deferred<I, O>(
        &mut self,
        key: &str,
        input: I,
        compute: impl FnOnce(I) -> O + Send + 'static,
    ) -> Deferred<O>
    where
        I: PartialEq + Clone + Send + 'static,
        O: Clone + PartialEq + Send + 'static,
    {
        let owner = self.parent;
        // A second use in one render would replace what the first computes,
        // which would replace this one's in turn: the two would render
        // their component for good.
        if !self.tree.deferred_keys.entry(owner).or_default().insert(key.to_owned()) {
            let component = self.tree.path_of(owner);
            self.tree
                .pending_render_errors
                .push(RenderError::DuplicateDeferredKey { component, key: key.to_owned() });
            return Deferred { current: None, pending: false };
        }
        let kept = self
            .tree
            .deferreds
            .get(&owner)
            .and_then(|kept| kept.get(key))
            .map(|kept| Rc::clone(kept));
        let slot = match kept.map(Rc::downcast::<DeferredSlot<I, O>>) {
            Some(Ok(slot)) => slot,
            missing_or_other => {
                if missing_or_other.is_some() {
                    let component = self.tree.path_of(owner);
                    self.tree
                        .pending_render_errors
                        .push(RenderError::DeferredType { component, key: key.to_owned() });
                }
                let slot = Rc::new(DeferredSlot::<I, O> {
                    input: RefCell::new(None),
                    requested: Cell::new(0),
                    result: Store::new(format!("deferred {key}"), (None, 0)),
                    task: RefCell::new(None),
                });
                let kept = Kept::new("a deferred value", Rc::clone(&slot) as Rc<dyn Any>);
                self.tree.deferreds.entry(owner).or_default().insert(key.to_owned(), kept);
                slot
            }
        };
        let changed = slot.input.borrow().as_deref() != Some(&input);
        if changed {
            *slot.input.borrow_mut() = Some(Kept::new("a deferred value's input", input.clone()));
            let generation = slot.requested.get() + 1;
            slot.requested.set(generation);
            if let Some(previous) = slot.task.borrow_mut().take() {
                previous.cancel();
            }
            let background = self.background();
            let runner = background.clone();
            let result = slot.result.clone();
            // Offloaded when the task first runs, not now: a computation
            // superseded before then never starts.
            let handle = background.spawn_local(async move {
                let output = runner.compute(move || compute(input)).await;
                result.set((Some(output), generation));
            });
            *slot.task.borrow_mut() = Some(handle);
        }
        let requested = slot.requested.get();
        let (current, done) =
            self.select(&slot.result, |(output, generation)| (output.clone(), *generation));
        Deferred { current, pending: done != requested }
    }
}

/// A node's child-index path from the root: `prefix`, the path of the walk's
/// start, then the steps linked from `step`.
fn path_of(step: Option<usize>, steps: &[(Option<usize>, usize)], prefix: &[usize]) -> Vec<usize> {
    let mut path = Vec::new();
    let mut link = step;
    while let Some(index) = link {
        let (parent, child) = steps[index];
        path.push(child);
        link = parent;
    }
    path.extend(prefix.iter().rev());
    path.reverse();
    path
}
