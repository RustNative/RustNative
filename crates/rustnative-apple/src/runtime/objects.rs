//! What realizes each node of one window.

use std::collections::HashMap;

use rustnative_core::NodeId;

use super::Toolkit;

/// Every object of one window, by node.
pub struct Objects<T: Toolkit> {
    by_node: HashMap<NodeId, T::Object>,
    /// How many were made, for the lifetime census and the inspector.
    pub created: u64,
    /// How many were let go of.
    pub destroyed: u64,
}

impl<T: Toolkit> Default for Objects<T> {
    fn default() -> Self {
        Self { by_node: HashMap::new(), created: 0, destroyed: 0 }
    }
}

impl<T: Toolkit> std::fmt::Debug for Objects<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Objects").field("len", &self.by_node.len()).finish_non_exhaustive()
    }
}

impl<T: Toolkit> Objects<T> {
    /// What realizes `id`.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&T::Object> {
        self.by_node.get(&id)
    }

    /// What realizes `id`, to change.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut T::Object> {
        self.by_node.get_mut(&id)
    }

    /// Has the new `object` realize `id`, and returns what did before.
    pub(super) fn insert(&mut self, id: NodeId, object: T::Object) -> Option<T::Object> {
        self.created += 1;
        let previous = self.by_node.insert(id, object);
        self.destroyed += u64::from(previous.is_some());
        previous
    }

    /// Lets go of what realizes `id`.
    pub(super) fn remove(&mut self, id: NodeId) -> Option<T::Object> {
        let removed = self.by_node.remove(&id);
        self.destroyed += u64::from(removed.is_some());
        removed
    }

    /// Takes what realizes `id` for another node, which [`Self::adopt`]s it.
    pub(super) fn take(&mut self, id: NodeId) -> Option<T::Object> {
        self.by_node.remove(&id)
    }

    /// Has `object`, which another node had, realize `id`.
    pub(super) fn adopt(&mut self, id: NodeId, object: T::Object) {
        self.by_node.insert(id, object);
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_node.len()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_node.is_empty()
    }

    /// Every one, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &T::Object)> {
        self.by_node.iter().map(|(id, object)| (*id, object))
    }

    /// The node whose object `is` the one looked for.
    pub fn find(&self, is: impl Fn(&T::Object) -> bool) -> Option<NodeId> {
        self.by_node.iter().find(|(_, object)| is(object)).map(|(id, _)| *id)
    }
}
