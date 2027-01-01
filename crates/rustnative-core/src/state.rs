//! Shared state (`PLAN.md` Milestone 47): a [`Store`] two distant
//! components can both read, provided to a subtree rather than made global,
//! and read by *slice* so a component re-renders only when the part it
//! selected changes (`C08`).
//!
//! # The contract
//!
//! - **Scoped.** A component provides a store to its descendants with
//!   [`ComponentContext::provide_scoped`](crate::ComponentContext::provide_scoped);
//!   they find it with [`ComponentContext::scoped`](crate::ComponentContext::scoped).
//!   Nothing outside that subtree sees it, and it is dropped with its
//!   provider.
//! - **Observed by slice.** [`ComponentContext::select`](crate::ComponentContext::select)
//!   reads a value computed from the store and records the read. After an
//!   update, the selector runs again, and the component re-renders only when
//!   its result is unequal to what it saw.
//! - **Ordered.** Updates apply in the order they are made. An update made
//!   while another is running (from inside its closure) is queued and
//!   applied right after it, never interleaved.
//! - **Same lifetime discipline as component state.** A store is plain
//!   data behind a shared handle, owned by whoever holds it, on the UI
//!   thread (it is deliberately `!Send`).
//!
//! # Example
//!
//! ```
//! use rustnative_core::{Component, ComponentContext, ComponentTree, Event, Node, Store};
//!
//! #[derive(Clone, Default)]
//! struct Cart {
//!     items: Vec<String>,
//!     coupon: Option<String>,
//! }
//!
//! struct Shop;
//! impl Component for Shop {
//!     type Props = ();
//!     type Message = ();
//!     fn new((): ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, (): ()) {}
//!     fn view(&self) -> Node { Node::column("shop", []) }
//!     fn update(&mut self, _: Event) {}
//!     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
//!         context.provide_scoped_with(|| Store::new("cart", Cart::default()));
//!         Node::column("shop", [context.child::<Badge>("badge")])
//!     }
//! }
//!
//! struct Badge;
//! impl Component for Badge {
//!     type Props = ();
//!     type Message = ();
//!     fn new((): ()) -> Self { Self }
//!     fn props(&self) -> &() { &() }
//!     fn set_props(&mut self, (): ()) {}
//!     fn view(&self) -> Node { Node::label("count", "") }
//!     fn update(&mut self, _: Event) {}
//!     fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
//!         let cart = context.scoped::<Store<Cart>>().expect("provided by Shop");
//!         // Re-renders when the number of items changes — not the coupon.
//!         let count = context.select(&cart, |cart| cart.items.len());
//!         Node::label("count", count.to_string())
//!     }
//! }
//!
//! let tree = ComponentTree::new(Shop);
//! # let _ = tree;
//!
//! // The badge's resting view in markup:
//! assert_eq!(rustnative_core::rsx! { <Label key="count" text="" /> }, Badge.view());
//! ```

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};

use crate::panic::Kept;

thread_local! {
    /// Bumped by every store update on this thread, so a component tree can
    /// tell in one comparison whether any selection might be stale.
    static EPOCH: Cell<u64> = const { Cell::new(0) };
    /// Every store made with [`Store::inspectable`], for the inspector.
    static REGISTRY: RefCell<Registry> =
        const { RefCell::new(Registry { stores: Vec::new(), prune_at: Registry::FLOOR }) };
}

/// The inspectable stores, as `Weak`s (a dead one still holds its store's
/// allocation, so the dead are pruned).
struct Registry {
    stores: Vec<Weak<dyn Inspectable>>,
    /// The length at which the next push prunes: twice the live stores
    /// the last prune left, so the list stays within twice the live stores
    /// (or [`Self::FLOOR`]) at amortized O(1) a push, and a past peak gives
    /// its room back (U32 fix round 1, review F-8: pruning at capacity kept
    /// a peak's dead stores for good).
    prune_at: usize,
}

impl Registry {
    const FLOOR: usize = 16;

    fn prune(&mut self) {
        self.stores.retain(|store| store.strong_count() > 0);
        self.prune_at = (self.stores.len() * 2).max(Self::FLOOR);
        self.stores.shrink_to(self.prune_at);
    }

    fn push(&mut self, store: Weak<dyn Inspectable>) {
        if self.stores.len() >= self.prune_at {
            self.prune();
        }
        self.stores.push(store);
    }
}

/// The number of store updates made on this thread so far.
pub(crate) fn epoch() -> u64 {
    EPOCH.with(Cell::get)
}

/// A change of a store's value, and the value it took out, if it did.
type PendingUpdate<T> = Box<dyn FnOnce(&mut T) -> Option<T>>;

struct Inner<T> {
    name: String,
    value: RefCell<T>,
    version: Cell<u64>,
    pending: RefCell<Vec<Kept<PendingUpdate<T>>>>,
    applying: Cell<bool>,
    snapshot: Option<fn(&T) -> serde_json::Value>,
}

trait Inspectable {
    fn describe(&self) -> StoreSnapshot;
}

impl<T> Inspectable for Inner<T> {
    fn describe(&self) -> StoreSnapshot {
        StoreSnapshot {
            name: self.name.clone(),
            version: self.version.get(),
            value: self.snapshot.map_or(serde_json::Value::Null, |snapshot| {
                let value = self.value.try_borrow().ok();
                value
                    .and_then(|value| crate::panic::seen("a store", || snapshot(&value)))
                    .unwrap_or_default()
            }),
        }
    }
}

/// One live store as the inspector sees it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StoreSnapshot {
    /// The name it was made with.
    pub name: String,
    /// How many updates it has had.
    pub version: u64,
    /// Its value, serialized.
    pub value: serde_json::Value,
}

/// Every live store made with [`Store::inspectable`] on this thread.
#[must_use]
pub fn inspect_stores() -> Vec<StoreSnapshot> {
    let stores = REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        registry.prune();
        registry.stores.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
    });
    // Serialized with the list free again: that may make a store.
    stores.iter().map(|store| store.describe()).collect()
}

/// A shared, observable value; see the [module documentation](self).
///
/// Clones are handles to the same store, and compare equal only to each
/// other.
pub struct Store<T: 'static> {
    inner: Rc<Inner<T>>,
}

impl<T> Clone for Store<T> {
    fn clone(&self) -> Self {
        Self { inner: Rc::clone(&self.inner) }
    }
}

impl<T> PartialEq for Store<T> {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}

impl<T> fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("name", &self.inner.name)
            .field("version", &self.inner.version.get())
            .finish_non_exhaustive()
    }
}

impl<T: 'static> Store<T> {
    /// A store named `name` (the name is for diagnostics) holding `value`.
    pub fn new(name: impl Into<String>, value: T) -> Self {
        Self {
            inner: Rc::new(Inner {
                name: name.into(),
                value: RefCell::new(value),
                version: Cell::new(0),
                pending: RefCell::new(Vec::new()),
                applying: Cell::new(false),
                snapshot: None,
            }),
        }
    }

    /// A store the inspector lists, with its value serialized
    /// (`rustnative inspect stores`).
    pub fn inspectable(name: impl Into<String>, value: T) -> Self
    where
        T: serde::Serialize,
    {
        let inner: Rc<Inner<T>> = Rc::new(Inner {
            name: name.into(),
            value: RefCell::new(value),
            version: Cell::new(0),
            pending: RefCell::new(Vec::new()),
            applying: Cell::new(false),
            snapshot: Some(|value| serde_json::to_value(value).unwrap_or_default()),
        });
        let weak: Weak<dyn Inspectable> = Rc::downgrade(&inner) as Weak<dyn Inspectable>;
        REGISTRY.with(|registry| registry.borrow_mut().push(weak));
        Self { inner }
    }

    /// The name it was made with.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// How many updates it has had.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.inner.version.get()
    }

    /// Reads the value.
    ///
    /// # Panics
    ///
    /// If called from inside an [`Self::update`] closure of the same store
    /// (read the `&mut T` you were given instead). An update from inside
    /// `read` panics too, there: see [`Self::update`].
    pub fn read<R>(&self, read: impl FnOnce(&T) -> R) -> R {
        read(&self.inner.value.borrow())
    }

    /// A copy of the value.
    #[must_use]
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        self.read(T::clone)
    }

    /// Replaces the value, as [`Self::update`] does. The one replaced is
    /// dropped after that: its drop may use the store.
    ///
    /// # Panics
    ///
    /// If called while the same store is read, as [`Self::update`].
    pub fn set(&self, value: T) {
        self.apply(Box::new(move |current| Some(std::mem::replace(current, value))));
    }

    /// Changes the value. Components that selected a slice of it re-render
    /// on the tree's next pass if their slice changed.
    ///
    /// Called from inside another update of the same store, the change is
    /// queued and applied as soon as the running one finishes.
    ///
    /// A change that panics ends its update there: the changes queued
    /// behind it are dropped, readers are told the value changed (it may
    /// have, part way), and the store takes updates again (L3-F40).
    ///
    /// # Panics
    ///
    /// If called while the same store is read: from the closure of a
    /// [`Self::read`], or from the selector of a
    /// [`ComponentContext::select`](crate::ComponentContext::select). Nothing
    /// is changed then. Return what the change depends on from the read and
    /// update after it, or do both in one update, whose closure is given the
    /// value:
    ///
    /// ```
    /// # use rustnative_core::Store;
    /// let count = Store::new("count", 3);
    /// if count.read(|count| *count > 2) {
    ///     count.set(0);
    /// }
    /// count.update(|count| if *count == 0 { *count = 1 });
    /// assert_eq!(count.get(), 1);
    /// ```
    pub fn update(&self, change: impl FnOnce(&mut T) + 'static) {
        self.apply(Box::new(move |current| {
            change(current);
            None
        }));
    }

    fn apply(&self, change: PendingUpdate<T>) {
        if self.inner.applying.get() {
            let change = Kept::new("a store's pending update", change);
            self.inner.pending.borrow_mut().push(change);
            return;
        }
        let _applying = Applying::begin(&self.inner);
        // Dropped once the value is no longer borrowed.
        let replaced = change(&mut self.inner.value.borrow_mut());
        drop(replaced);
        loop {
            let next = {
                let mut pending = self.inner.pending.borrow_mut();
                if pending.is_empty() { None } else { Some(pending.remove(0)) }
            };
            let Some(next) = next else { break };
            let replaced = next.into_inner()(&mut self.inner.value.borrow_mut());
            drop(replaced);
        }
    }
}

/// An update in progress; ends it however the update ends.
struct Applying<'a, T>(&'a Inner<T>);

impl<'a, T> Applying<'a, T> {
    fn begin(inner: &'a Inner<T>) -> Self {
        inner.applying.set(true);
        Self(inner)
    }
}

impl<T> Drop for Applying<'_, T> {
    fn drop(&mut self) {
        let given_up = if std::thread::panicking() {
            std::mem::take(&mut *self.0.pending.borrow_mut())
        } else {
            Vec::new()
        };
        self.0.applying.set(false);
        self.0.version.set(self.0.version.get().wrapping_add(1));
        EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
        // Last, when the store takes updates again: a value in one of them
        // may set it as it is dropped, and queued now that would be applied
        // behind a later update.
        drop(given_up);
    }
}

/// A recorded [`ComponentContext::select`](crate::ComponentContext::select):
/// answers whether the component that made it must render again.
pub(crate) struct Selection {
    stale: Kept<Box<dyn Fn() -> bool>>,
}

impl Selection {
    pub(crate) fn new<T, R>(store: &Store<T>, seen: R, select: impl Fn(&T) -> R + 'static) -> Self
    where
        R: PartialEq + 'static,
    {
        let store = store.clone();
        let version = store.version();
        let stale = move || {
            store.version() != version && {
                let now = store.read(&select);
                crate::node::with_what_was_set(|| now != seen)
            }
        };
        Self { stale: Kept::new("a store's selection", Box::new(stale)) }
    }

    pub(crate) fn is_stale(&self) -> bool {
        (self.stale)()
    }
}

/// A value computed from an input, cached, and recomputed only when the
/// input changes by value (`C08`).
///
/// Use it in a selector so a store update that leaves the input equal
/// costs one comparison, not a recomputation:
///
/// ```
/// use rustnative_core::Derived;
///
/// let total = Derived::new(|prices: &Vec<u32>| prices.iter().sum::<u32>());
/// assert_eq!(total.get(&vec![3, 4]), 7);
/// assert_eq!(total.get(&vec![3, 4]), 7);
/// assert_eq!(total.computations(), 1, "an equal input reuses the result");
/// assert_eq!(total.get(&vec![5]), 5);
/// assert_eq!(total.computations(), 2);
/// ```
pub struct Derived<I, O> {
    compute: Box<dyn Fn(&I) -> O>,
    cache: RefCell<Option<Rc<(I, O)>>>,
    computations: Cell<u64>,
}

impl<I, O> fmt::Debug for Derived<I, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Derived")
            .field("computations", &self.computations.get())
            .finish_non_exhaustive()
    }
}

impl<I: PartialEq + Clone, O: Clone> Derived<I, O> {
    /// A derived value computed by `compute`.
    pub fn new(compute: impl Fn(&I) -> O + 'static) -> Self {
        Self { compute: Box::new(compute), cache: RefCell::new(None), computations: Cell::new(0) }
    }

    /// The value for `input`: the cached one when `input` equals the last.
    pub fn get(&self, input: &I) -> O {
        // Compared and copied with the cell free: both are the application's
        // code, which may use this one.
        let last = self.cache.borrow().clone();
        if let Some(last) = last.filter(|last| last.0 == *input) {
            return last.1.clone();
        }
        let output = (self.compute)(input);
        self.computations.set(self.computations.get() + 1);
        let replaced = self.cache.replace(Some(Rc::new((input.clone(), output.clone()))));
        drop(replaced);
        output
    }

    /// How many times it has computed — what the inspector shows beside it.
    #[must_use]
    pub fn computations(&self) -> u64 {
        self.computations.get()
    }
}

/// Values provided to a subtree by type (see
/// [`ComponentContext::provide_scoped`](crate::ComponentContext::provide_scoped)).
pub(crate) type ScopedValues = std::collections::HashMap<std::any::TypeId, Kept<Rc<dyn Any>>>;

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads `store` as it is dropped, serialized, or compared.
    #[derive(Clone)]
    struct Curious(u32, Option<Store<Self>>);

    impl Curious {
        fn look(&self) {
            if let Some(store) = &self.1 {
                store.read(|current| SAW.with(|saw| saw.borrow_mut().push((self.0, current.0))));
            }
        }
    }

    impl Drop for Curious {
        fn drop(&mut self) {
            self.look();
        }
    }

    impl serde::Serialize for Curious {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let _made = Store::inspectable("made as another is looked at", 0_u32);
            serializer.serialize_u32(self.0)
        }
    }

    thread_local! {
        static SAW: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
    }

    #[test]
    fn a_value_replaced_may_use_the_store_as_it_is_dropped() {
        let store = Store::new("curious", Curious(0, None));
        store.set(Curious(1, Some(store.clone())));
        store.set(Curious(2, None));
        assert_eq!(SAW.with(RefCell::take), [(1, 2)]);
        // As one that was queued behind a running update.
        store.set(Curious(3, Some(store.clone())));
        let inner = store.clone();
        store.update(move |_| inner.set(Curious(4, None)));
        assert_eq!(SAW.with(RefCell::take), [(3, 4)]);
    }

    #[test]
    fn a_store_may_be_made_as_another_is_serialized() {
        let store = Store::inspectable("serialized", Curious(5, None));
        let seen = inspect_stores();
        assert_eq!(seen.iter().find(|one| one.name == "serialized").unwrap().value, 5);
        drop(store);
    }

    #[test]
    fn a_derived_input_replaced_may_use_it_as_it_is_dropped() {
        #[derive(Clone)]
        struct Input(u32, std::rc::Weak<Derived<Self, u32>>);
        impl PartialEq for Input {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
        impl Drop for Input {
            fn drop(&mut self) {
                if let Some(derived) = self.1.upgrade() {
                    let _ = derived.get(&Self(9, std::rc::Weak::new()));
                }
            }
        }
        let derived = Rc::new(Derived::new(|input: &Input| input.0));
        let input = Input(1, Rc::downgrade(&derived));
        assert_eq!(derived.get(&input), 1);
        assert_eq!(derived.get(&Input(2, std::rc::Weak::new())), 2);
        drop(input);
    }

    /// Whose code uses which derived value.
    type Whose = (&'static str, Rc<Derived<Back, Back>>);

    thread_local! {
        /// Who comes next, once.
        static BACK: RefCell<Option<Whose>> = const { RefCell::new(None) };
    }

    struct Back(u32);

    impl Back {
        fn come(from: &str) {
            let derived = BACK.with(|back| back.borrow_mut().take_if(|(whose, _)| *whose == from));
            if let Some((_, derived)) = derived {
                assert_eq!(derived.get(&Self(9)).0, 9);
            }
        }
    }

    impl PartialEq for Back {
        fn eq(&self, other: &Self) -> bool {
            Self::come("eq");
            self.0 == other.0
        }
    }

    impl Clone for Back {
        fn clone(&self) -> Self {
            Self::come("clone");
            Self(self.0)
        }
    }

    #[test]
    fn a_derived_value_may_be_used_as_its_input_is_compared_and_its_output_copied() {
        let derived = Rc::new(Derived::new(|input: &Back| Back(input.0)));
        for whose in ["eq", "clone"] {
            assert_eq!(derived.get(&Back(1)).0, 1);
            BACK.with(|back| back.replace(Some((whose, Rc::clone(&derived)))));
            assert_eq!(derived.get(&Back(1)).0, 1, "{whose}");
            assert!(BACK.with(RefCell::take).is_none(), "{whose} came back");
        }
    }

    #[test]
    fn an_update_given_up_that_sets_the_store_does_not_do_so_after_a_later_one() {
        struct Sets(Store<u32>);
        impl Drop for Sets {
            fn drop(&mut self) {
                self.0.set(5);
            }
        }
        let store = Store::new("given up", 0);
        let (inner, sets) = (store.clone(), Sets(store.clone()));
        let update = std::panic::AssertUnwindSafe(|| {
            store.update(move |_| {
                inner.update(move |_| drop(sets));
                panic!("on purpose");
            });
        });
        assert!(std::panic::catch_unwind(update).is_err());
        assert_eq!(store.get(), 5);
        store.set(9);
        assert_eq!(store.get(), 9);
    }

    #[test]
    fn nested_updates_are_applied_in_order_after_the_running_one() {
        let store = Store::new("log", Vec::<u32>::new());
        let inner = store.clone();
        store.update(move |log| {
            log.push(1);
            inner.update(|log| log.push(3));
            log.push(2);
        });
        assert_eq!(store.get(), vec![1, 2, 3]);
        assert_eq!(store.version(), 1, "one update, applied as a unit");
    }

    // L3-F40
    #[test]
    fn a_change_made_inside_a_read_panics_and_harms_nothing() {
        let store = Store::new("count", 1);
        let inside = store.clone();
        let change = || store.read(|_| inside.update(|count| *count = 9));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(change)).is_err());
        assert_eq!(store.get(), 1);
        store.set(2);
        assert_eq!(store.get(), 2, "it takes changes again");
    }

    #[test]
    fn a_selection_is_stale_only_when_its_slice_changes() {
        let store = Store::new("pair", (1, 1));
        let selection = Selection::new(&store, 1, |pair: &(i32, i32)| pair.0);
        store.update(|pair| pair.1 = 5);
        assert!(!selection.is_stale(), "the other half changed");
        store.update(|pair| pair.0 = 2);
        assert!(selection.is_stale());
    }

    #[test]
    fn inspectable_stores_are_listed_while_alive() {
        let store = Store::inspectable("counter", 3_u32);
        assert!(inspect_stores().iter().any(|s| s.name == "counter" && s.value == 3));
        drop(store);
        assert!(!inspect_stores().iter().any(|s| s.name == "counter"));
    }

    // U32: the registry kept a `Weak` per store ever made (and, through
    // it, the store's allocation) until the inspector next listed them.
    #[test]
    fn the_inspector_registry_keeps_only_live_stores() {
        for round in 0..if cfg!(miri) { 200 } else { 10_000_u32 } {
            drop(Store::inspectable("passing", round));
        }
        let kept = Store::inspectable("kept", 1_u32);
        let registered = REGISTRY.with(|registry| registry.borrow().stores.len());
        assert!(registered <= 64, "{registered} entries for one live store");
        drop(kept);
    }

    // U32 fix round 1 (review F-8): pruning only when the list was full kept
    // a peak's room, and the dead stores filling it, for good.
    #[test]
    fn the_inspector_registry_gives_back_a_past_peak() {
        let peak = if cfg!(miri) { 200 } else { 10_000_u32 };
        let stores: Vec<_> = (0..peak).map(|n| Store::inspectable("peak", n)).collect();
        drop(stores);
        for round in 0..3 * peak {
            drop(Store::inspectable("passing", round));
        }
        let kept = Store::inspectable("kept", 1_u32);
        let (len, capacity) = REGISTRY.with(|registry| {
            let registry = registry.borrow();
            (registry.stores.len(), registry.stores.capacity())
        });
        assert!(len <= 2 * Registry::FLOOR, "{len} entries for one live store");
        assert!(capacity <= 4 * Registry::FLOOR, "{capacity} slots for one live store");
        drop(kept);
    }
}
