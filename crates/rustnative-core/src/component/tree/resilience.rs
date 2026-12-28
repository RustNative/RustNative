//! The tree's side of Milestone 47: containing a failed subtree at its
//! boundary, store selections, and values provided to a subtree by type.

use std::any::TypeId;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::{ComponentEntry, ComponentTree, Failures, RenderCause};
use crate::component::boundary::{BoundaryState, Failure};
use crate::component::context::AnimationRequest;
use crate::identity::ComponentId;
use crate::panic::{Caught, Kept, spend};
use crate::scheduler::SupervisionPolicy;
use crate::scheduler::suspend::Removal;
use crate::state::{Selection, Store};

/// How [`ComponentTree::call`] went.
pub(super) enum Called<R> {
    /// There is no such component.
    Missing,
    /// It panicked and a boundary contained the panic.
    Contained,
    /// It returned this.
    Done(R),
}

impl ComponentTree {
    pub(crate) fn register_boundary(&mut self, id: ComponentId, state: Rc<RefCell<BoundaryState>>) {
        {
            let mut state = state.borrow_mut();
            if state.failure.is_none() && state.built.is_none() {
                state.built = Some(self.scheduler.now());
            }
        }
        self.boundaries.insert(id, state);
    }

    /// Whether `id` is below `ancestor`, or was when it was taken out in
    /// this pass.
    fn is_descendant(&self, id: ComponentId, ancestor: ComponentId) -> bool {
        let above = |id: &ComponentId| match self.parents.get(id) {
            Some(parent) => Some(*parent),
            None => self.removed.get(id)?.parent,
        };
        std::iter::successors(above(&id), above).any(|parent| parent == ancestor)
    }

    /// Removes every component below `boundary`, records the failure on
    /// it, and returns its policy. Background work of theirs, and of those
    /// that went from below it earlier in this pass, fails as a part of
    /// this failure from here on ([`Self::removed`]); not where the policy is
    /// to pass the failure on, to whoever contains it above.
    pub(crate) fn contain(&mut self, boundary: ComponentId, message: String) -> SupervisionPolicy {
        let mut doomed = self
            .parents
            .keys()
            .copied()
            .filter(|id| self.is_descendant(*id, boundary))
            .collect::<Vec<_>>();
        // Children after their parents, oldest first, whatever order the
        // map gives them in.
        doomed.sort_unstable();
        let mut failures = Failures::new();
        for id in doomed {
            // Every component is still in the map, the ones rendering when
            // the panic unwound included (`abandon_render`), so each is torn
            // down as if unmounted. A panic in that teardown is a second
            // failure of a subtree already being discarded: contained too.
            if let Some(mut entry) = self.components.remove(&id) {
                self.note_removed(id, &entry);
                entry.task_scope.cancel_all();
                Self::dispose_effects(&mut entry, &mut failures, true);
                Self::unmount(&mut entry, &mut failures, true);
            }
            self.paths.remove(&id);
            self.forget(id);
            self.pending_children.remove(&id);
            self.pending_effects.remove(&id);
            self.composed.remove(&id);
            self.animation_requests.borrow_mut().push_back(AnimationRequest::CancelOwner(id));
        }
        if let Some(entry) = self.components.get_mut(&boundary) {
            entry.children.clear();
        }
        if let Some(children) = self.pending_children.get_mut(&boundary) {
            children.clear();
        }
        // What stands in for the failed subtree may use its keys.
        self.composed.remove(&boundary);
        let component = self.path_of(boundary);
        self.log_teardown(&component, failures);
        let Some(state) = self.boundaries.get(&boundary).cloned() else {
            return SupervisionPolicy::Escalate;
        };
        let mut state = state.borrow_mut();
        state.failures = state.failures.saturating_add(1);
        // As for a supervised task: a subtree that stood for long enough has
        // all its restarts again.
        let built = state.built.take();
        let stood =
            built.map_or(Duration::ZERO, |built| self.scheduler.now().saturating_sub(built));
        if stood > state.policy.steady_after() {
            state.close = 0;
        }
        state.close = state.close.saturating_add(1);
        state.retry = state.policy.restart_delay(state.close);
        let failure = Failure { component, message, attempt: state.failures };
        if state.policy != SupervisionPolicy::Escalate {
            let went = self.removed.keys().copied();
            let went = went.filter(|id| self.is_descendant(*id, boundary)).collect::<Vec<_>>();
            for gone in went.iter().filter_map(|id| self.removed.remove(id)) {
                gone.contained.get_or_init(|| Removal {
                    boundary: failure.component.clone(),
                    attempt: failure.attempt,
                });
            }
        }
        state.failure = Some(failure.clone());
        self.record_failure(failure);
        state.policy
    }

    /// Logs `failure`, which a boundary contained, and keeps it for whoever
    /// asks ([`crate::Application::take_failures`]).
    pub(super) fn record_failure(&mut self, failure: Failure) {
        // The panic hook recorded this panic for a development run's error
        // dialog; it was contained, so there is nothing to show.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the contained panic was handled here; taking it only clears the development error dialog"
        )]
        let _ = crate::dev::take_panic();
        crate::log::error(&format!(
            "rustnative-core: contained a failure in {}: {}",
            failure.component, failure.message
        ));
        // Bounded: an application that never asks must not accumulate every
        // failure of a long run.
        if self.failures.len() == 64 {
            self.failures.remove(0);
        }
        self.failures.push(failure);
    }

    /// Contains a panic raised by component `id` outside rendering, at the
    /// nearest boundary above it that contains failures; with none, the
    /// panic continues to the application's panic policy.
    pub(crate) fn fail(&mut self, id: ComponentId, payload: Caught) {
        let Some(boundary) = self.containing_boundary(id) else {
            payload.resume();
        };
        self.contain(boundary, spend(payload));
        self.mark_dirty(boundary, RenderCause::Failure);
    }

    /// Whether `id` is a boundary that contains failures.
    pub(super) fn contains_failures(&self, id: ComponentId) -> bool {
        self.boundaries
            .get(&id)
            .is_some_and(|state| state.borrow().policy != SupervisionPolicy::Escalate)
    }

    /// The nearest boundary above `id` that contains failures.
    pub(super) fn containing_boundary(&self, id: ComponentId) -> Option<ComponentId> {
        let mut current = self.parents.get(&id).copied();
        while let Some(ancestor) = current {
            if self.contains_failures(ancestor) {
                return Some(ancestor);
            }
            current = self.parents.get(&ancestor).copied();
        }
        None
    }

    /// Runs component `id`'s own code outside rendering — an event, a
    /// message, its effects — with its entry out of the map. Every such
    /// call goes through here, so the entry is back in the map however `f`
    /// ends (L3-F2), and a panic is contained at the nearest boundary that
    /// contains failures, or continues to the application's panic policy
    /// ([`Self::fail`]). The panic hook sees which of the two it is
    /// ([`crate::panic::catch`]).
    ///
    /// [`Called::Missing`] when there is no such component;
    /// [`Called::Contained`] when `f` panicked and a boundary contained it.
    pub(super) fn call<R>(
        &mut self,
        id: ComponentId,
        f: impl FnOnce(&mut Self, &mut ComponentEntry) -> R,
    ) -> Called<R> {
        let Some(mut entry) = self.components.remove(&id) else {
            return Called::Missing;
        };
        let contains = self.containing_boundary(id).is_some();
        let outcome = crate::panic::catch(contains, || f(self, &mut entry));
        self.components.insert(id, entry);
        match outcome {
            Ok(value) => Called::Done(value),
            Err(payload) => {
                if !contains {
                    // It may have changed something before it panicked, and
                    // nothing else would have it shown (L3-F2).
                    self.mark_dirty(id, RenderCause::Failure);
                }
                self.fail(id, payload);
                Called::Contained
            }
        }
    }

    /// The failures contained since the last call, oldest first.
    pub fn take_failures(&mut self) -> Vec<Failure> {
        std::mem::take(&mut self.failures)
    }

    pub(crate) fn record_selection(&mut self, id: ComponentId, selection: Selection) {
        self.selections.entry(id).or_default().push(selection);
    }

    /// Marks every component whose selected slice of a store changed.
    pub(super) fn mark_stale_selections(&mut self) {
        let epoch = crate::state::epoch();
        if epoch == self.seen_epoch {
            return;
        }
        self.seen_epoch = epoch;
        let stale = self
            .selections
            .iter()
            .filter(|(_, selections)| {
                // It runs the component's closure, outside its boundary: one
                // that panics counts as changed, so that the component runs
                // it again in its render, where the panic is its own.
                let stale = || selections.iter().any(Selection::is_stale);
                crate::panic::catch(true, stale).unwrap_or_else(|payload| {
                    let message = spend(payload);
                    crate::log::error(&format!(
                        "rustnative-core: a selection failed as it was looked at again: {message}"
                    ));
                    true
                })
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        // `dirty` is a set of ids, so the order they are marked in is not
        // seen by anything.
        for id in stale {
            if self.components.contains_key(&id) {
                self.mark_dirty(id, RenderCause::Store);
            }
        }
    }

    /// Whether a store changed since the last render pass looked.
    pub(super) fn stores_changed(&self) -> bool {
        crate::state::epoch() != self.seen_epoch
    }

    pub(crate) fn provide_scoped<T: Clone + 'static>(&mut self, id: ComponentId, value: T) {
        self.scoped
            .entry(id)
            .or_default()
            .insert(TypeId::of::<T>(), Kept::new("a scoped value", Rc::new(value)));
    }

    pub(crate) fn provide_scoped_with<T: Clone + 'static>(
        &mut self,
        id: ComponentId,
        make: impl FnOnce() -> T,
    ) -> T {
        let values = self.scoped.entry(id).or_default();
        let value = values
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Kept::new("a scoped value", Rc::new(make())));
        value.downcast_ref::<T>().cloned().unwrap_or_else(|| unreachable!("keyed by its type"))
    }

    pub(crate) fn scoped<T: Clone + 'static>(&self, id: ComponentId) -> Option<T> {
        let mut current = Some(id);
        while let Some(owner) = current {
            if let Some(value) =
                self.scoped.get(&owner).and_then(|values| values.get(&TypeId::of::<T>()))
            {
                return value.downcast_ref::<T>().cloned();
            }
            current = self.parents.get(&owner).copied();
        }
        None
    }
}

impl<M: Send + 'static> crate::ComponentContext<'_, M> {
    /// Reads a slice of `store`, chosen by `select`, and re-renders this
    /// component when — and only when — that slice changes by value (see
    /// [`crate::state`]).
    pub fn select<T: 'static, R>(
        &mut self,
        store: &Store<T>,
        select: impl Fn(&T) -> R + 'static,
    ) -> R
    where
        R: PartialEq + Clone + 'static,
    {
        let value = store.read(&select);
        self.tree.record_selection(self.parent, Selection::new(store, value.clone(), select));
        value
    }

    /// Provides `value` to this component's descendants, found by its type
    /// with [`Self::scoped`]. Providing again replaces it.
    ///
    /// This is how a store, or a service with a narrower lifetime than the
    /// application (`C16`), is scoped to a subtree: a window's root
    /// provides window-scoped services; a navigation destination's screen
    /// provides destination-scoped ones. The value is dropped when this
    /// component unmounts.
    pub fn provide_scoped<T: Clone + 'static>(&mut self, value: T) {
        self.tree.provide_scoped(self.parent, value);
    }

    /// Provides the value `make` constructs — once, on this component's
    /// first render — and returns it; later renders return the same value.
    pub fn provide_scoped_with<T: Clone + 'static>(&mut self, make: impl FnOnce() -> T) -> T {
        self.tree.provide_scoped_with(self.parent, make)
    }

    /// The nearest value of type `T` provided by this component or an
    /// ancestor.
    #[must_use]
    pub fn scoped<T: Clone + 'static>(&self) -> Option<T> {
        self.tree.scoped(self.parent)
    }

    /// This component's identity — stable for as long as it stays mounted,
    /// which is what a data layer keys its observers by.
    #[must_use]
    pub fn component_id(&self) -> ComponentId {
        self.parent
    }

    /// A handle for message-less background work; see
    /// [`crate::Background`].
    #[must_use]
    pub fn background(&self) -> crate::Background {
        self.task_scope.background()
    }

    /// Delivers every item of `stream`, mapped to a message, for as long as
    /// this component is mounted (`C12`; see [`crate::scheduler::supervise`]).
    pub fn collect<S>(
        &self,
        stream: S,
        map: impl Fn(S::Item) -> M + Send + 'static,
    ) -> crate::TaskHandle
    where
        S: futures_core::Stream + Send + 'static,
    {
        self.task_scope.collect(stream, map)
    }

    /// Computes `prepare` off the UI thread and delivers its result as one
    /// message (`C09-2`). It must not wait for other blocking work given to
    /// the same executor: a few pieces run at once, and pieces waiting for
    /// each other can take every place and wait forever (R7).
    pub fn prepare(&self, prepare: impl FnOnce() -> M + Send + 'static) -> crate::TaskHandle {
        self.task_scope.prepare(prepare)
    }
}
