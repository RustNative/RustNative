//! Conflict-free replicated data types: counters, a register, a set, a
//! map, and a sequence for lists and collaborative text. Each merges in any
//! order, any grouping, any number of times, to the same value — the
//! property tests check commutativity, associativity, and idempotence.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use crate::clock::{Hlc, ReplicaId, by_name};

/// Whether a write of `value` at `stamp` replaces one of `current` at
/// `current_stamp`: the later stamp wins, and equal stamps (one replica
/// reusing a stamp, as after a restart with its clock set back) are settled
/// by the values' serialized bytes, the same way on every replica. Values
/// that JSON cannot hold all count as equal here, so each replica keeps its
/// own; `SyncedCollection` cannot send such a value either, and says so.
fn replaces<T: Serialize>(stamp: Hlc, value: &T, current_stamp: Hlc, current: &T) -> bool {
    stamp > current_stamp
        || (stamp == current_stamp
            && serde_json::to_vec(value).unwrap_or_default()
                > serde_json::to_vec(current).unwrap_or_default())
}

/// A replicated value.
pub trait Crdt: Clone {
    /// Folds `other`'s state into this one.
    fn merge(&mut self, other: &Self);
}

/// A counter that only grows.
///
/// A replica counts on from its own earlier total, so it keeps its counter
/// for as long as it uses its id: one that starts empty under an id it used
/// before counts from nothing, and the increments up to the old total are
/// lost in the merge. Restore the counter (merge a peer's copy into it)
/// before the first increment, or take a new [`ReplicaId`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GCounter(BTreeMap<ReplicaId, u64>);

impl GCounter {
    /// Adds `by` for `replica`.
    pub fn increment(&mut self, replica: ReplicaId, by: u64) {
        let entry = self.0.entry(replica).or_default();
        *entry = entry.saturating_add(by);
    }

    /// The total.
    #[must_use]
    pub fn value(&self) -> u64 {
        self.0.values().copied().fold(0, u64::saturating_add)
    }
}

impl Crdt for GCounter {
    fn merge(&mut self, other: &Self) {
        for (replica, count) in &other.0 {
            let entry = self.0.entry(*replica).or_default();
            *entry = (*entry).max(*count);
        }
    }
}

/// A counter that goes up and down.
///
/// Like a [`GCounter`], one that starts empty under a replica id used before
/// loses what it counts, up to the old totals: restore it before the first
/// change, or take a new [`ReplicaId`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PnCounter {
    up: GCounter,
    down: GCounter,
}

impl PnCounter {
    /// Adds `by` (negative to subtract) for `replica`.
    pub fn add(&mut self, replica: ReplicaId, by: i64) {
        if by >= 0 {
            self.up.increment(replica, by.unsigned_abs());
        } else {
            self.down.increment(replica, by.unsigned_abs());
        }
    }

    /// The value.
    #[must_use]
    pub fn value(&self) -> i64 {
        let up = i64::try_from(self.up.value()).unwrap_or(i64::MAX);
        let down = i64::try_from(self.down.value()).unwrap_or(i64::MAX);
        up.saturating_sub(down)
    }
}

impl Crdt for PnCounter {
    fn merge(&mut self, other: &Self) {
        self.up.merge(&other.up);
        self.down.merge(&other.down);
    }
}

/// A single value; the latest write wins.
///
/// A stamp far in the future would win until that time comes. The sync
/// server moves one that is in a pushed value back to its own time plus its
/// drift bound (`SyncServer::push`), in this type and in [`LwwMap`]. It knows
/// them by their JSON, so not inside a value the application encodes itself
/// (as text or bytes), and it does not know stamps the application compares
/// on its own. Whoever merges values that came another way checks their
/// stamps first ([`HlcClock::check`](crate::HlcClock::check)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LwwRegister<T> {
    value: T,
    stamp: Hlc,
}

/// Only what the server knows for a register is one: both fields, by name.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for LwwRegister<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(bound(deserialize = "T: Deserialize<'de>"))]
        struct Fields<T> {
            // Without this, a missing value is `None` in a map's entry.
            #[serde(deserialize_with = "T::deserialize")]
            value: T,
            stamp: Hlc,
        }
        let Fields { value, stamp } = by_name(deserializer)?;
        Ok(Self { value, stamp })
    }
}

impl<T> LwwRegister<T> {
    /// A register holding `value`, written at `stamp`.
    pub const fn new(value: T, stamp: Hlc) -> Self {
        Self { value, stamp }
    }

    /// The value.
    pub const fn get(&self) -> &T {
        &self.value
    }

    /// When it was written.
    pub const fn stamp(&self) -> Hlc {
        self.stamp
    }
}

impl<T: Serialize> LwwRegister<T> {
    /// Writes `value` at `stamp`, if that is later than the current write
    /// (equal stamps: see [`Crdt::merge`] for this type).
    pub fn set(&mut self, value: T, stamp: Hlc) {
        if replaces(stamp, &value, self.stamp, &self.value) {
            self.value = value;
            self.stamp = stamp;
        }
    }
}

impl<T: Clone + Serialize> Crdt for LwwRegister<T> {
    /// The later stamp wins; on equal stamps, the value whose JSON is
    /// greater, so replicas never keep two values for one stamp. This needs
    /// `T`'s JSON to be the same on every replica: no `HashMap` inside it
    /// (its order differs between processes); use a `BTreeMap`.
    fn merge(&mut self, other: &Self) {
        if replaces(other.stamp, &other.value, self.stamp, &self.value) {
            self.value = other.value.clone();
            self.stamp = other.stamp;
        }
    }
}

/// A unique tag for one add: the replica, and a number that grows with
/// its clock.
pub type Dot = (ReplicaId, u64);

/// A set where an add wins over a concurrent remove (observed-remove).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrSet<T: Ord> {
    adds: BTreeMap<T, BTreeSet<Dot>>,
    removed: BTreeSet<Dot>,
    counters: BTreeMap<ReplicaId, u64>,
}

impl<T: Ord> Default for OrSet<T> {
    fn default() -> Self {
        Self { adds: BTreeMap::new(), removed: BTreeSet::new(), counters: BTreeMap::new() }
    }
}

impl<T: Ord + Clone> OrSet<T> {
    /// Adds `value`, as the replica that made `stamp` (its
    /// [`HlcClock::now`](crate::HlcClock::now)).
    ///
    /// The add's dot follows the clock as well as this set's own count, so
    /// a replica restarted with an empty set and the same id does not reuse
    /// a dot its earlier life added and removed (which every peer holds as
    /// removed, so the new add would be invisible), as long as its wall
    /// clock is not set back past that earlier life. A replica whose clock
    /// may be set back keeps its last stamp across restarts and starts its
    /// clock past it.
    pub fn add(&mut self, value: T, stamp: Hlc) {
        let counter = self.counters.entry(stamp.replica).or_default();
        *counter = counter.saturating_add(1).max(dot_number(stamp));
        self.adds.entry(value).or_default().insert((stamp.replica, *counter));
    }

    /// Removes `value` as this replica sees it: adds made concurrently
    /// elsewhere survive.
    pub fn remove(&mut self, value: &T) {
        if let Some(dots) = self.adds.get(value) {
            self.removed.extend(dots.iter().copied());
        }
    }

    /// Whether `value` is present.
    #[must_use]
    pub fn contains(&self, value: &T) -> bool {
        self.adds.get(value).is_some_and(|dots| dots.iter().any(|dot| !self.removed.contains(dot)))
    }

    /// The present values, in order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.adds
            .iter()
            .filter(|(_, dots)| dots.iter().any(|dot| !self.removed.contains(dot)))
            .map(|(value, _)| value)
    }
}

impl<T: Ord + Clone> Crdt for OrSet<T> {
    fn merge(&mut self, other: &Self) {
        for (value, dots) in &other.adds {
            self.adds.entry(value.clone()).or_default().extend(dots.iter().copied());
        }
        self.removed.extend(other.removed.iter().copied());
        for (replica, counter) in &other.counters {
            let entry = self.counters.entry(*replica).or_default();
            *entry = (*entry).max(*counter);
        }
    }
}

/// A stamp as a dot number: wall milliseconds above 20 bits of counter.
/// Wall time in milliseconds fits in the rest until the year 2500.
fn dot_number(stamp: Hlc) -> u64 {
    const COUNTER_BITS: u32 = 20;
    let counter = u64::from(stamp.counter).min((1 << COUNTER_BITS) - 1);
    stamp.wall.saturating_mul(1 << COUNTER_BITS).saturating_add(counter)
}

/// A map whose entries are last-writer-wins registers; a removal is a
/// write of nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LwwMap<K: Ord, V> {
    entries: BTreeMap<K, LwwRegister<Option<V>>>,
}

impl<K: Ord, V> Default for LwwMap<K, V> {
    fn default() -> Self {
        Self { entries: BTreeMap::new() }
    }
}

impl<K: Ord + Clone, V: Clone + Serialize> LwwMap<K, V> {
    /// Sets `key` to `value` at `stamp`.
    pub fn insert(&mut self, key: K, value: V, stamp: Hlc) {
        self.write(key, Some(value), stamp);
    }

    /// Removes `key` at `stamp`.
    pub fn remove(&mut self, key: K, stamp: Hlc) {
        self.write(key, None, stamp);
    }

    fn write(&mut self, key: K, value: Option<V>, stamp: Hlc) {
        match self.entries.get_mut(&key) {
            Some(register) => register.set(value, stamp),
            None => {
                self.entries.insert(key, LwwRegister::new(value, stamp));
            }
        }
    }

    /// The value at `key`.
    #[must_use]
    pub fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)?.get().as_ref()
    }

    /// The present entries, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().filter_map(|(key, register)| Some((key, register.get().as_ref()?)))
    }
}

impl<K: Ord + Clone, V: Clone + Serialize> Crdt for LwwMap<K, V> {
    fn merge(&mut self, other: &Self) {
        for (key, register) in &other.entries {
            match self.entries.get_mut(key) {
                Some(mine) => mine.merge(register),
                None => {
                    self.entries.insert(key.clone(), register.clone());
                }
            }
        }
    }
}

/// An element's identity in a sequence: when and where it was inserted.
pub type ElementId = Hlc;

/// One element of an [`Rga`], as it serializes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element<T> {
    id: ElementId,
    after: Option<ElementId>,
    value: T,
    deleted: bool,
}

/// A replicated sequence (RGA): lists and collaborative text. Concurrent
/// inserts at the same place are ordered by their ids, the same way on
/// every replica. It serializes as a list of elements (JSON object keys
/// must be strings; element ids are not).
///
/// The document order is kept as elements arrive, so a local insert or
/// delete costs one scan of the kept order, not a re-ordering of the
/// whole sequence. An
/// element that arrives before the one it follows is held, invisible,
/// until that one arrives. Deleted elements stay as tombstones: a
/// concurrent insert may still name one as its place, and this type does
/// not know when every replica has seen a deletion.
///
/// An id is a name, so nobody corrects one that is stamped far in the
/// future: what is inserted later at the same place comes after that element
/// and what follows it, until that time comes. No text is lost by it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "Vec<Element<T>>", into = "Vec<Element<T>>")]
#[serde(bound(serialize = "T: Serialize + Clone", deserialize = "T: Deserialize<'de>"))]
pub struct Rga<T: Clone> {
    elements: BTreeMap<ElementId, Element<T>>,
    /// Every placed element, in document order (deleted ones included).
    // ponytail: a flat scan is O(n) per edit; a counted tree would make it
    // O(log n) if documents of millions of elements matter.
    order: Vec<Slot>,
}

/// A placed element: its id, and whether it shows (not deleted).
#[derive(Debug, Clone, Copy)]
struct Slot {
    id: ElementId,
    visible: bool,
}

impl<T: Clone + PartialEq> PartialEq for Rga<T> {
    fn eq(&self, other: &Self) -> bool {
        // The order is a function of the elements.
        self.elements == other.elements
    }
}

impl<T: Clone + Eq> Eq for Rga<T> {}

impl<T: Clone> From<Vec<Element<T>>> for Rga<T> {
    fn from(elements: Vec<Element<T>>) -> Self {
        let mut rga = Self {
            elements: elements.into_iter().map(|element| (element.id, element)).collect(),
            order: Vec::new(),
        };
        rga.order = rga.ordered();
        rga
    }
}

impl<T: Clone> From<Rga<T>> for Vec<Element<T>> {
    fn from(rga: Rga<T>) -> Self {
        rga.elements.into_values().collect()
    }
}

impl<T: Clone> Default for Rga<T> {
    fn default() -> Self {
        Self { elements: BTreeMap::new(), order: Vec::new() }
    }
}

impl<T: Clone> Rga<T> {
    /// Inserts `value` after the element `after` (`None`: at the start),
    /// with the new element's `id`. If `after` has not arrived yet, the
    /// element is held until it does.
    pub fn insert_after(&mut self, after: Option<ElementId>, value: T, id: ElementId) {
        let start = match after {
            None => Some(0),
            Some(after) => self.order.iter().position(|slot| slot.id == after).map(|at| at + 1),
        };
        self.add(Element { id, after, value, deleted: false }, start);
    }

    /// Inserts `value` at visible position `index`.
    pub fn insert(&mut self, index: usize, value: T, id: ElementId) {
        let (after, start) = match index.checked_sub(1).and_then(|previous| self.visible(previous))
        {
            Some(at) => (Some(self.order[at].id), at + 1),
            None => (None, 0),
        };
        self.add(Element { id, after, value, deleted: false }, Some(start));
    }

    /// Deletes the visible element at `index`.
    pub fn delete(&mut self, index: usize) {
        if let Some(at) = self.visible(index) {
            self.order[at].visible = false;
            if let Some(element) = self.elements.get_mut(&self.order[at].id) {
                element.deleted = true;
            }
        }
    }

    /// The position in `order` of the visible element at `index`.
    fn visible(&self, index: usize) -> Option<usize> {
        let mut seen = 0;
        for (at, slot) in self.order.iter().enumerate() {
            if slot.visible {
                if seen == index {
                    return Some(at);
                }
                seen += 1;
            }
        }
        None
    }

    /// Adds `element`, placing it from `start` (the position after its
    /// predecessor) or holding it when its predecessor is not placed.
    fn add(&mut self, element: Element<T>, start: Option<usize>) {
        let (id, after) = (element.id, element.after);
        if self.elements.contains_key(&id) {
            return;
        }
        self.elements.insert(id, element);
        let Some(start) = start else { return };
        // Skip the siblings that order first (newer ids) and everything
        // under them: the run of elements whose predecessor is the parent
        // or one of the skipped.
        let mut skipped = BTreeSet::from([after]);
        let mut at = start;
        while let Some(next) = self.order.get(at) {
            let Some(placed) = self.elements.get(&next.id) else { break };
            if !skipped.contains(&placed.after) || (placed.after == after && next.id < id) {
                break;
            }
            skipped.insert(Some(next.id));
            at += 1;
        }
        self.order.insert(at, Slot { id, visible: true });
        if self.order.len() < self.elements.len()
            && self.elements.values().any(|held| held.after == Some(id))
        {
            // An element was held for this one: place everything again.
            self.order = self.ordered();
        }
    }

    fn ordered(&self) -> Vec<Slot> {
        let mut children: BTreeMap<Option<ElementId>, Vec<ElementId>> = BTreeMap::new();
        for element in self.elements.values() {
            children.entry(element.after).or_default().push(element.id);
        }
        for siblings in children.values_mut() {
            // The newest insert at a place comes first.
            siblings.sort_by(|a, b| b.cmp(a));
        }
        let mut order = Vec::with_capacity(self.elements.len());
        let mut stack: Vec<ElementId> =
            children.get(&None).cloned().unwrap_or_default().into_iter().rev().collect();
        while let Some(id) = stack.pop() {
            let visible = self.elements.get(&id).is_some_and(|element| !element.deleted);
            order.push(Slot { id, visible });
            if let Some(next) = children.get(&Some(id)) {
                stack.extend(next.iter().rev().copied());
            }
        }
        order
    }

    /// The visible values, in order.
    #[must_use]
    pub fn to_vec(&self) -> Vec<T> {
        self.order
            .iter()
            .filter(|slot| slot.visible)
            .filter_map(|slot| self.elements.get(&slot.id))
            .map(|element| element.value.clone())
            .collect()
    }
}

impl Rga<char> {
    /// The text.
    #[must_use]
    pub fn text(&self) -> String {
        self.to_vec().into_iter().collect()
    }
}

impl<T: Clone> Crdt for Rga<T> {
    fn merge(&mut self, other: &Self) {
        let mut changed = false;
        for (id, element) in &other.elements {
            if let Some(mine) = self.elements.get_mut(id) {
                changed |= element.deleted && !mine.deleted;
                mine.deleted |= element.deleted;
            } else {
                self.elements.insert(*id, element.clone());
                changed = true;
            }
        }
        if changed {
            self.order = self.ordered();
        }
    }
}
