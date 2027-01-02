//! What assistive technology is told of each node, and when.
//!
//! The portable `AccessibilityTree` is brought up to date after every render,
//! and the toolkit hears only of nodes whose exposure changed. Live regions
//! are announced as `LiveAnnouncements` says.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibilityTree, AccessibleActionKind, AccessibleValue,
    CheckedState, Clock as _, LiveAnnouncements, LiveRegion, NodeId, Relation, SystemClock,
    TreeDiff, TreeSnapshot, WindowId,
};

use super::{Objects, Toolkit, Work, post};
use crate::run_loop::Timer;

/// What is told of one node.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent semantic states, not a state machine"
)]
#[derive(Debug, Clone, PartialEq)]
pub struct Exposed {
    /// What it is.
    pub role: AccessibilityRole,
    /// Whether it can be used.
    pub disabled: bool,
    /// What can be done to it.
    pub actions: Vec<AccessibleActionKind>,
    /// Its name, resolved from what names it.
    pub name: Option<String>,
    /// Its description.
    pub description: Option<String>,
    /// Its range or text value.
    pub value: Option<AccessibleValue>,
    /// Whether it is checked, if it can be.
    pub checked: Option<CheckedState>,
    /// Whether it is expanded, if it can be.
    pub expanded: Option<bool>,
    /// Whether it is selected, if it can be.
    pub selected: Option<bool>,
    /// Whether it is being changed.
    pub busy: bool,
    /// Whether its value cannot be changed.
    pub read_only: bool,
    /// Whether it has to be filled in.
    pub required: bool,
    /// Its level, as of a heading or a tree's item.
    pub level: Option<u32>,
    /// Its place among the others like it, and how many those are.
    pub position: Option<(u32, u32)>,
    /// What labels it.
    pub labelled_by: Vec<NodeId>,
    /// What describes it.
    pub described_by: Vec<NodeId>,
    /// What it controls.
    pub controls: Vec<NodeId>,
    /// Its name for automation.
    pub automation_id: Option<String>,
}

/// What is told of a declared element, which no view realizes and which has
/// no relations, of a node that can be used unless it is `disabled`.
#[must_use]
pub fn exposed_element(info: &AccessibilityInfo, disabled: bool) -> Exposed {
    Exposed {
        role: info.role(),
        disabled,
        actions: info.actions().collect(),
        name: info.name_hint().map(str::to_owned),
        description: info.description_hint().map(str::to_owned),
        value: info.value().cloned(),
        checked: info.checked_state(),
        expanded: info.expanded_state(),
        selected: info.selected_state(),
        busy: info.is_busy(),
        read_only: info.is_read_only(),
        required: info.is_required(),
        level: info.stated_level(),
        position: info.position(),
        labelled_by: Vec::new(),
        described_by: Vec::new(),
        controls: Vec::new(),
        automation_id: info.automation_id_hint().map(str::to_owned),
    }
}

/// The accessibility state of one window.
#[derive(Debug, Default)]
pub(super) struct AccessibilityState {
    told: HashMap<NodeId, Exposed>,
    /// The nodes that had elements of their own.
    with_elements: HashSet<NodeId>,
    tree: AccessibilityTree,
    /// The nodes read again at every commit (`AccessibilityTree::touched`).
    watched: HashSet<NodeId>,
    live: LiveAnnouncements,
    /// Set while a live region waits.
    announce: Timer,
}

impl AccessibilityState {
    /// Another object realizes `id`, which was told nothing.
    pub(super) fn renewed(&mut self, id: NodeId) {
        self.told.remove(&id);
        self.with_elements.remove(&id);
    }

    /// Tells the toolkit what `diff`, which just brought `snapshot` up to
    /// date, changed.
    pub(super) fn commit<T: Toolkit>(
        &mut self,
        toolkit: &T,
        snapshot: &TreeSnapshot,
        diff: &TreeDiff,
        objects: &Objects<T>,
        window: WindowId,
    ) {
        let Self { told, with_elements, tree, watched, live, .. } = self;
        let candidates = AccessibilityTree::touched(snapshot, diff, watched, |id| {
            told.remove(&id);
            with_elements.remove(&id);
        });
        tree.update(snapshot, diff);
        for node in candidates.iter().filter_map(|id| snapshot.get(*id)) {
            let Some(object) = objects.get(node.id) else { continue };
            if node.foreign.is_some() {
                // A foreign view's accessibility is its own.
                continue;
            }
            if let Some(exposed) = tree.node(node.id) {
                let next = Exposed {
                    name: tree.name_of(node.id),
                    labelled_by: tree.resolve(node.id, Relation::LabelledBy),
                    described_by: tree.resolve(node.id, Relation::DescribedBy),
                    controls: tree.resolve(node.id, Relation::Controls),
                    ..exposed_element(&exposed.info, node.disabled)
                };
                let previous = told.get(&node.id);
                if previous != Some(&next) {
                    toolkit.expose(object, node, previous, &next, objects);
                    told.insert(node.id, next);
                }
            }
            let elements = node.accessibility.elements();
            let had = if elements.is_empty() {
                with_elements.remove(&node.id)
            } else {
                with_elements.insert(node.id);
                true
            };
            if had {
                toolkit.expose_elements(object, node, elements, window);
            }
        }
        live.commit(tree, snapshot, &candidates);
        self.announce(toolkit, objects, window);
    }

    /// Announces the live regions whose turn it is, and waits for the next.
    pub(super) fn announce<T: Toolkit>(
        &mut self,
        toolkit: &T,
        objects: &Objects<T>,
        window: WindowId,
    ) {
        let now = SystemClock.now();
        for said in self.live.take_due(now) {
            if let Some(object) = objects.get(said.node) {
                toolkit.announce(object, &said.text, said.live == LiveRegion::Assertive);
            }
        }
        if let Some(due) = self.live.next_deadline() {
            let wait = due.saturating_sub(now).max(Duration::from_millis(1));
            self.announce.set(toolkit.main(), wait, move || post::<T>(Work::Announce(window)));
        } else {
            self.announce.stop();
        }
    }

    pub(super) fn release(&self) {
        self.announce.stop();
    }
}
