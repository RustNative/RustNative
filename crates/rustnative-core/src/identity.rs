//! Stable identity primitives.
//!
//! This module is deliberately small and self-contained: every other module
//! that needs a framework identity (components, nodes, windows, tasks)
//! depends on it, but it depends on nothing else in the crate. That makes it
//! the natural place to enforce the single invariant the rest of the
//! reconciliation pipeline is built on — **two different declarative keys
//! must never resolve to the same [`NodeId`]** — in one location instead of
//! scattered across reconciliation code.
//!
//! # Why interning, not hashing
//!
//! An earlier design derived [`NodeId::from_key`] from an FNV-1a hash of the
//! key string. A hash digest is compact and stateless, but it is
//! fundamentally a many-to-one mapping: the pigeonhole principle guarantees
//! that *some* pair of distinct strings collides onto the same 64-bit value,
//! even though a real collision is astronomically unlikely for any one
//! application. That residual risk is exactly the kind of thing a framework
//! should design away rather than accept, especially since a collision would
//! silently merge two logically distinct UI nodes into one identity —
//! corrupting native object reuse and event routing without ever raising an
//! error a developer could act on.
//!
//! [`NodeId::from_key`] therefore uses a true interning table keyed by exact
//! string equality instead. Distinct strings are *always* assigned distinct
//! integers — there is no hash, so there is no collision to worry about,
//! full stop. The costs are that an id, once assigned, is never given to
//! another key (the counter only moves forward, which is what gives the
//! "never collides" guarantee its teeth, even for an id that outlived its
//! key), and that interning is a call into thread-local state rather than
//! a pure function of the bytes. The table itself is bounded by the keys
//! that are live: a key interned outside a component's render is kept for
//! the life of the thread (whoever asked may keep the id: a menu item, a
//! prebuilt node, a comparison in `update`), mounted component trees hold
//! the keys their nodes use, and a sweep drops the keys only a render made
//! once no tree holds them (see `KeyInterner`), so an application whose
//! rendered keys come from data (`row-{id}`) or change every frame costs
//! what is on screen, not everything it ever showed (U32).
//!
//! # Why component-scoped, not globally unique
//!
//! A single interned key is only unique among *other keys*, not among every
//! node any component in the application might ever create — two unrelated,
//! independently reusable components are still allowed to each use the
//! ordinary key `"submit"`. `NodeId::scoped` combines an interned local key
//! with the owning [`ComponentId`] to produce the identity a platform
//! backend actually sees, so reuse across components can never alias either:
//! the upper bits carry the component identity (itself an allocator that can
//! never repeat a live value — see `ComponentId::next`) and the lower bits
//! carry the interned, collision-free local key.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Stable, opaque identity for a UI node as seen by a platform backend.
///
/// Application and component code never constructs a [`NodeId`] used for
/// native realization directly; it authors [`crate::Node`]s with an ordinary
/// string key (see [`NodeId::from_key`]), and the component runtime scopes
/// that local key against the owning component (see `NodeId::scoped`)
/// before the tree is handed to a platform backend. The two-level model is
/// intentional: a component's local key is the only part an application
/// author has to reason about, while the runtime-assigned global identity is
/// what backends and reconciliation actually key native/tree state by.
///
/// A `NodeId` is neither serialized nor deserialized (`L3-F15`): its key
/// half indexes this thread's interner, so the same number names a
/// different key — or none — in another process or on another thread.
/// What crosses a boundary is a key ([`crate::wire::key_of`], or a
/// recording's `NodeRef`), resolved against the receiving side's tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(u128);

thread_local! {
    static KEY_INTERNER: RefCell<KeyInterner> = RefCell::new(KeyInterner::new());
}

/// Backing table for [`NodeId::from_key`]. Thread-local rather than a
/// process-wide `Mutex`/`RwLock` because every type that touches a `NodeId`
/// through the declarative tree (`Node`, `ComponentTree`, ...) is already
/// `Rc`-based and therefore confined to a single thread; a lock would only
/// add contention with no corresponding safety benefit.
///
/// Consequences, stated rather than discovered:
///
/// - **A `NodeId` means something only on the thread that made it.** The
///   same key interned on two threads can get two numbers, so ids never
///   cross threads; what crosses (the wire, a Live session, the inspector)
///   carries the *key* ([`crate::wire::key_of`]) and re-interns it.
/// - **An id is never given to a second key.** The counter only moves
///   forward, so an id that outlived its key refers to nothing rather than
///   to someone else's node.
/// - **An id handed to code outside a render never goes stale (U32 fix
///   round 1).** A key interned while no component is rendering is
///   *pinned*: kept for the life of the thread, because the caller may
///   keep the id (a [`crate::MenuItem`], a prebuilt [`crate::Node`], the
///   `target == NodeId::from_key("save")` an `update` compares against).
///   Pinning is sticky: a key a render made and someone outside a render
///   then asks for is pinned from then on. Such keys are the application's
///   own vocabulary, so they are bounded by its code, not its data.
/// - **Keys only renders made are bounded by what is mounted (U32).** A key
///   a mounted component tree holds ([`KeyHolds`]), of a node or of what a
///   node carries (a virtual element, a shared id), stays, as does every key
///   interned in the last two commits; any other unpinned key is dropped by
///   the next sweep, which runs after a commit once the table has doubled
///   since the last one; a pass that fails counts as a commit, and none
///   sweeps while a component renders. So rendered keys made from data
///   (`row-{id}`, a frame counter) cost what is on screen, not everything
///   that ever was. Such a key that comes back after it was dropped gets a new id: its
///   node is new to every backend, as a node that left the tree and came
///   back is anyway. Only an id a render obtained and smuggled out (into a
///   `RefCell`, say) or an event's target kept after its node unmounted can
///   go stale this way: keep the key ([`NodeId::local_key`]) instead.
/// - **Lookups never grow it.** [`NodeId::lookup_key`] and
///   [`NodeId::is_key`] read the table without adding to it, for a key that
///   may name no node.
/// - **Keys read off a wire live apart, and are never pinned (U37 fix
///   round 1).** A wire key that is not a plain root key (a component's
///   node, `owner~key`, or a node without a key, `#n`) gets an id in a
///   namespace of its own, so it never aliases a key the receiver's code
///   wrote and [`crate::wire::arrived_key`] gives back exactly the key it
///   arrived under. Every key `into_node` interns is unpinned whether or not a
///   render is running: a tree off a wire costs what is mounted, like a
///   rendered one, never the table for good.
struct KeyInterner {
    ids: HashMap<Rc<str>, u64>,
    /// Keys read off a wire that are not plain root keys (see above).
    wire_ids: HashMap<Rc<str>, u64>,
    /// Every interned key by id — what lets a diagnostic (a golden file,
    /// the inspector, a failed test query) name a node by the key its
    /// author wrote rather than by a number.
    entries: HashMap<u64, KeyEntry>,
    next: u64,
    /// Commits so far; an entry carries the one it was last interned in.
    epoch: u64,
    /// The size at which the next commit sweeps.
    sweep_at: usize,
    /// How many component renders are running on this thread (nested
    /// children render inside their parent's render).
    rendering: u32,
}

struct KeyEntry {
    key: Rc<str>,
    /// How many component trees hold the key live.
    holds: u32,
    /// The epoch it was last interned in.
    seen: u64,
    /// Interned at least once outside a render: kept for good.
    pinned: bool,
    /// In `wire_ids` rather than `ids`.
    wire: bool,
}

/// The table never sweeps below this many keys: a sweep costs the table,
/// and a small table costs nothing to keep.
#[cfg(not(miri))]
pub(crate) const SWEEP_FLOOR: usize = 4096;
/// Under Miri it sweeps earlier than in a product, so that its tests see
/// many sweeps with few keys: a sweep is where a key in use could go.
#[cfg(miri)]
pub(crate) const SWEEP_FLOOR: usize = 256;

impl KeyInterner {
    fn new() -> Self {
        Self {
            ids: HashMap::new(),
            wire_ids: HashMap::new(),
            entries: HashMap::new(),
            next: 0,
            epoch: 0,
            sweep_at: SWEEP_FLOOR,
            rendering: 0,
        }
    }

    fn intern(&mut self, key: &str) -> u64 {
        let pinned = self.rendering == 0;
        self.intern_in(key, false, pinned)
    }

    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id; there is no caller that \
    /// could act on a `Result` here"
    )]
    fn intern_in(&mut self, key: &str, wire: bool, pinned: bool) -> u64 {
        let ids = if wire { &mut self.wire_ids } else { &mut self.ids };
        if let Some(&id) = ids.get(key) {
            if let Some(entry) = self.entries.get_mut(&id) {
                entry.seen = self.epoch;
                entry.pinned |= pinned;
            }
            return id;
        }
        let id = self.next;
        self.next = self.next.checked_add(1).expect(
            "local node-key interner exhausted: more than u64::MAX distinct node keys have \
             been used by this process. This almost always means keys are being generated \
             from an unbounded per-render value (a counter, a timestamp, a random id) \
             instead of a stable, small, developer-authored key vocabulary — see \
             `NodeId::from_key` for the identity model this interner backs.",
        );
        let key: Rc<str> = key.into();
        ids.insert(Rc::clone(&key), id);
        self.entries.insert(id, KeyEntry { key, holds: 0, seen: self.epoch, pinned, wire });
        id
    }

    fn lookup(&self, key: &str) -> Option<u64> {
        self.ids.get(key).copied()
    }

    fn key(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(|entry| entry.key.as_ref())
    }

    fn hold(&mut self, id: u64) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.holds += 1;
        }
    }

    fn release(&mut self, id: u64) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.holds = entry.holds.saturating_sub(1);
        }
    }

    /// Ends a commit. Once the table has doubled since the last sweep,
    /// drops every key that is not pinned, that no tree holds, and that
    /// nobody interned during this commit or the one before (a key made for
    /// a node about to mount): amortized, a key costs O(1) here however
    /// many come and go, and the table stays within twice the live and
    /// pinned keys or [`SWEEP_FLOOR`], plus one commit's.
    fn commit(&mut self) {
        let epoch = self.epoch;
        self.epoch += 1;
        if self.entries.len() < self.sweep_at {
            return;
        }
        let (ids, wire_ids) = (&mut self.ids, &mut self.wire_ids);
        self.entries.retain(|_, entry| {
            let keep = entry.pinned || entry.holds > 0 || entry.seen + 1 >= epoch;
            if !keep {
                if entry.wire { &mut *wire_ids } else { &mut *ids }.remove(&entry.key);
            }
            keep
        });
        self.sweep_at = (self.entries.len() * 2).max(SWEEP_FLOOR);
        // `retain` keeps the peak's buckets; give back what the next
        // sweep's threshold does not need (F-8).
        self.entries.shrink_to(self.sweep_at);
        self.ids.shrink_to(self.sweep_at);
        self.wire_ids.shrink_to(self.sweep_at);
    }
}

/// Whether this thread's keys can be read now: not while the interner is
/// being changed, nor once the thread's locals are gone. For a panic hook,
/// where a borrow that fails would end the process ([`crate::crash`]).
pub(crate) fn readable() -> bool {
    KEY_INTERNER.try_with(|interner| interner.try_borrow().is_ok()).unwrap_or(false)
}

/// Runs `f` as if a panic had come while this thread's keys were changing.
#[cfg(test)]
pub(crate) fn while_changing<R>(f: impl FnOnce() -> R) -> R {
    KEY_INTERNER.with(|interner| {
        let _changing = interner.borrow_mut();
        f()
    })
}

/// Marks the span of one component render on this thread: a key interned
/// while one is alive is a rendered key, reclaimable once no tree holds it;
/// any other is pinned (see `KeyInterner`). The tree makes one around each
/// component's render.
pub(crate) struct Rendering(());

impl Rendering {
    pub(crate) fn enter() -> Self {
        KEY_INTERNER.with(|interner| interner.borrow_mut().rendering += 1);
        Self(())
    }
}

impl Drop for Rendering {
    fn drop(&mut self) {
        KEY_INTERNER
            .try_with(|interner| {
                let mut interner = interner.borrow_mut();
                interner.rendering = interner.rendering.saturating_sub(1);
            })
            .unwrap_or_default();
    }
}

/// The keys one component tree has mounted, or that one component's nodes
/// carry beside their own, held live in this thread's interner so a sweep
/// keeps them (U32). Each key is held once however often it is used there;
/// dropping the holds releases them all.
#[derive(Debug, Default)]
pub(crate) struct KeyHolds {
    held: std::collections::HashSet<u64>,
}

impl KeyHolds {
    /// Holds `local`'s key (a component-local id from [`NodeId::from_key`]).
    pub(crate) fn hold(&mut self, local: NodeId) {
        let id = local.local_part();
        if self.held.insert(id) {
            KEY_INTERNER.with(|interner| interner.borrow_mut().hold(id));
        }
    }

    /// Releases `local`'s key.
    pub(crate) fn release(&mut self, local: NodeId) {
        let id = local.local_part();
        if self.held.remove(&id) {
            KEY_INTERNER.with(|interner| interner.borrow_mut().release(id));
        }
    }

    /// Whether this tree holds `local`'s key.
    pub(crate) fn holds(&self, local: NodeId) -> bool {
        self.held.contains(&local.local_part())
    }

    /// Whether these are none.
    pub(crate) fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Ends a commit in this thread's interner, sweeping it if it has grown
    /// enough: the tree calls it after a commit, when its holds are current,
    /// and after a pass that failed, whose keys are nobody's. While a
    /// component of another tree renders on this thread it does nothing: that
    /// one's keys are about to be mounted, and its own commit sweeps these as
    /// well.
    pub(crate) fn sweep() {
        KEY_INTERNER.with(|interner| {
            let mut interner = interner.borrow_mut();
            if interner.rendering == 0 {
                interner.commit();
            }
        });
    }
}

impl Drop for KeyHolds {
    fn drop(&mut self) {
        // `try_with`: a tree dropped while the thread's locals are being
        // destroyed has nothing left to release into.
        KEY_INTERNER
            .try_with(|interner| {
                let mut interner = interner.borrow_mut();
                for id in self.held.drain() {
                    interner.release(id);
                }
            })
            .unwrap_or_default();
    }
}

impl NodeId {
    /// Creates a component-local node identity from a stable application
    /// key.
    ///
    /// Distinct key strings are *always* assigned distinct identities:
    /// see the module-level documentation for why this is a true interning
    /// table rather than a hash, and therefore has no collision risk at all
    /// for distinct inputs, no matter how many keys an application uses over
    /// its lifetime.
    ///
    /// # Stability
    ///
    /// On one thread, the same key gives the same id for as long as any
    /// holder outside a render could have it: a key asked for outside a
    /// component's render (when a window's [`crate::MenuBar`] is built, a
    /// [`crate::Node`] is prebuilt, or `update` compares an event's target
    /// with `NodeId::from_key("save")`) keeps its id for the life of the
    /// thread. A key that only renders ever asked for keeps its id while a
    /// node with it, or with a [`crate::VirtualElement`] or a shared id of
    /// it, is mounted, and for two commits after; once it has been
    /// gone longer it may be forgotten, and asking again gives a new id.
    /// So keep keys, not ids, for a node a render made: an event's target
    /// remembered after its node unmounted, or an id carried out of a render
    /// through a `RefCell`, can go stale (U32; see the migration notes in
    /// `docs/components.md`).
    ///
    /// This holds whatever the id is used for: an id made during a render
    /// lives only while a node with that key is mounted, even when the
    /// render keeps it for something else (a command list, a lookup table
    /// it owns). Make such an id outside the render — when the component is
    /// created, or in `update` — or keep the key and look it up with
    /// [`Self::is_key`] (U32 fix round 2, N4).
    ///
    /// ```
    /// use rustnative_core::NodeId;
    ///
    /// // Asked for outside a render: the same id for the life of the thread.
    /// let quit = NodeId::from_key("file.quit");
    /// assert_eq!(quit, NodeId::from_key("file.quit"));
    /// ```
    #[must_use]
    pub fn from_key(key: &str) -> Self {
        let interned = KEY_INTERNER.with(|interner| interner.borrow_mut().intern(key));
        Self(u128::from(interned))
    }

    /// The id of `key` read off a wire (`crate::wire`): a plain or escaped
    /// root key is the receiver's own key, unpinned; any other key gets an
    /// id of its own namespace, which [`Self::wire_key`] gives back. Never
    /// pinned (see `KeyInterner`).
    pub(crate) fn from_wire(key: &str, own: bool) -> Self {
        let interned =
            KEY_INTERNER.with(|interner| interner.borrow_mut().intern_in(key, !own, false));
        Self(u128::from(interned))
    }

    /// The id a [`crate::RelationTarget`] read off a wire as `key` has, in
    /// the namespace of wire keys. Pinned as [`Self::from_key`] pins: props
    /// read outside a render keep the target for as long as they like.
    pub(crate) fn outside(key: &str) -> Self {
        let interned = KEY_INTERNER.with(|interner| {
            let mut interner = interner.borrow_mut();
            let pinned = interner.rendering == 0;
            interner.intern_in(key, true, pinned)
        });
        Self(u128::from(interned))
    }

    /// Whether this node's key is pinned (kept for good).
    #[cfg(test)]
    pub(crate) fn is_pinned(self) -> bool {
        let local = self.local_part();
        KEY_INTERNER.with(|interner| {
            interner.borrow().entries.get(&local).is_some_and(|entry| entry.pinned)
        })
    }

    /// Whether this node was read off a wire under a key that is not a root
    /// key (one [`Self::wire_key`] gives back), without copying the key.
    pub(crate) fn is_wire(self) -> bool {
        let local = self.local_part();
        KEY_INTERNER
            .with(|interner| interner.borrow().entries.get(&local).is_some_and(|entry| entry.wire))
    }

    /// What a component tree calls the node that its component `owner` calls
    /// this.
    ///
    /// A node read off a wire under a component's key is scoped under the
    /// root component too, so every such node a tree holds has an owner,
    /// and `wire::key_of` can write it in a form no node of this tree's own
    /// takes (U37 fix round 2, R1: two mounts, or such a wire key and an own
    /// key, never share one). A server root key is read as this tree's own
    /// key, by design, and is scoped as one (U37 fix round 3, N3).
    pub(crate) fn below(self, owner: ComponentId) -> Self {
        if owner == ComponentId::ROOT && !self.is_wire() { self } else { Self::scoped(owner, self) }
    }

    /// The wire key this node arrived under, for a node read off a wire
    /// under a key that is not a root key (see [`Self::from_wire`]).
    pub(crate) fn wire_key(self) -> Option<String> {
        let local = self.local_part();
        KEY_INTERNER.with(|interner| {
            let interner = interner.borrow();
            interner
                .entries
                .get(&local)
                .filter(|entry| entry.wire)
                .map(|entry| entry.key.to_string())
        })
    }

    /// The id `key` has on this thread, if it has one, without interning
    /// it: for a key from outside (a client's event, a test harness query)
    /// that may name no node. A key no node was ever made with has no id,
    /// and looking it up costs the table nothing.
    ///
    /// ```
    /// use rustnative_core::NodeId;
    ///
    /// let save = NodeId::from_key("save");
    /// assert_eq!(NodeId::lookup_key("save"), Some(save));
    /// assert_eq!(NodeId::lookup_key("never-made-anywhere"), None);
    /// ```
    #[must_use]
    pub fn lookup_key(key: &str) -> Option<Self> {
        KEY_INTERNER
            .with(|interner| interner.borrow().lookup(key))
            .map(|interned| Self(u128::from(interned)))
    }

    /// Whether this is the id `key` has on this thread — what `update`
    /// compares an event's target with — without interning `key`, so a
    /// comparison against data-made keys (`format!("row-{id}")`) does not
    /// pin each one (see [`Self::from_key`]'s stability rules).
    ///
    /// ```
    /// use rustnative_core::NodeId;
    ///
    /// let target = NodeId::from_key("row-7");
    /// assert!(target.is_key("row-7"));
    /// assert!(!target.is_key("row-8"));
    /// ```
    #[must_use]
    pub fn is_key(self, key: &str) -> bool {
        Self::lookup_key(key) == Some(self)
    }

    /// The identity whose raw value is `raw` ([`Self::get`]'s inverse), for
    /// reading back one this process printed.
    #[cfg(test)]
    pub(crate) const fn from_raw_value(raw: u128) -> Self {
        Self(raw)
    }

    /// How many keys this thread's interner holds now — bounded by the
    /// keys mounted trees use plus those interned since the last sweep, for
    /// a long-lived server to watch.
    #[must_use]
    pub fn interned_keys() -> usize {
        KEY_INTERNER.with(|interner| interner.borrow().entries.len())
    }

    /// The interned, component-local half of the id.
    #[allow(clippy::cast_possible_truncation, reason = "masked to the low 64 bits first")]
    const fn local_part(self) -> u64 {
        (self.0 & (u64::MAX as u128)) as u64
    }

    /// Combines a component-local identity with its owning component,
    /// producing the identity a platform backend and the reconciliation
    /// pipeline actually use.
    ///
    /// The owner's bits and the local key's bits occupy disjoint halves of
    /// the value (rather than being combined through arithmetic or hashing),
    /// so the result is unique whenever *either* input differs — no new
    /// collision can be introduced by this step, matching the "no hash is
    /// treated as uniqueness without collision handling" principle applied
    /// throughout this module.
    pub(crate) const fn scoped(owner: ComponentId, local: Self) -> Self {
        Self(((owner.0 as u128) << 64) | (local.0 & (u64::MAX as u128)))
    }

    /// The identity the component tree gives node `key` rendered by
    /// `owner` — the bare key for the root component, the key scoped to
    /// `owner` otherwise. For a renderer that must name a node before the
    /// tree does (a server rendering a page's islands).
    ///
    /// ```
    /// use rustnative_core::{ComponentId, NodeId};
    ///
    /// assert_eq!(NodeId::in_component(ComponentId::ROOT, "save"), NodeId::from_key("save"));
    /// ```
    #[must_use]
    pub fn in_component(owner: ComponentId, key: &str) -> Self {
        let local = Self::from_key(key);
        if owner == ComponentId::ROOT { local } else { Self::scoped(owner, local) }
    }

    /// The key this node was created with — the component-local part of its
    /// identity, as its author wrote it — if it was interned on this thread.
    ///
    /// For diagnostics only: a golden file, an inspector, or a failed test
    /// query names a node this way. Identity itself is the id, never the
    /// string.
    ///
    /// ```
    /// use rustnative_core::NodeId;
    ///
    /// assert_eq!(NodeId::from_key("submit").local_key().as_deref(), Some("submit"));
    /// ```
    #[must_use]
    pub fn local_key(self) -> Option<String> {
        let local = self.local_part();
        KEY_INTERNER.with(|interner| interner.borrow().key(local).map(str::to_owned))
    }

    /// The component that owns this node, or `None` for a node the root
    /// component rendered (whose identity is its bare key).
    #[must_use]
    pub fn owner(self) -> Option<ComponentId> {
        #[allow(clippy::cast_possible_truncation, reason = "the high half of a u128 fits a u64")]
        let owner = (self.0 >> 64) as u64;
        (owner != 0).then_some(ComponentId(owner))
    }

    /// Returns the raw numeric value. Exposed for backends that need a
    /// stable, hashable, FFI-friendly representation (for example, as a key
    /// into a native object registry or a diagnostic log), not for
    /// application code to construct or compare identities out-of-band.
    #[must_use]
    pub const fn get(self) -> u128 {
        self.0
    }
}

/// Stable identity for an entry in the framework-managed component tree.
///
/// Allocated sequentially by `ComponentId::next` and never reused within
/// one [`crate::ComponentTree`]'s lifetime, which is what lets
/// `NodeId::scoped` guarantee no two live components' nodes can alias.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ComponentId(u64);

impl ComponentId {
    /// The identity of a tree's root component. Chosen away from zero/small
    /// integers so it does not collide with the low end of the sequential
    /// allocator used for every other component, even though the allocator
    /// starting at `1` already makes that impossible on its own — this is
    /// belt-and-braces, not load-bearing.
    pub const ROOT: Self = Self(0x6a09_e667_f3bc_c909);

    /// Returns the identity's raw numeric value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The identity with raw value `raw`, as [`Self::get`] gave it — for
    /// tests: a key off a wire is resolved against the keys sent
    /// ([`crate::wire::WireKeys`]), never parsed back into an identity.
    #[cfg(test)]
    pub(crate) const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Allocates the next sequential id from `counter`, advancing it.
    ///
    /// # Panics
    ///
    /// Panics if the counter has been exhausted (`u64::MAX` components
    /// created by one tree over its lifetime). This is intentional: per the
    /// standards audit (P1.20), an identity allocator must never silently
    /// wrap and risk reusing a live id — it must fail loudly, and at this
    /// magnitude "loudly" cannot realistically be observed in practice.
    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id; there is no caller that \
    /// could act on a `Result` here"
    )]
    pub(crate) fn next(counter: &mut u64) -> Self {
        let id = Self(*counter);
        *counter = counter.checked_add(1).expect(
            "framework component identity space exhausted (more than u64::MAX components \
                      were created by one ComponentTree over its lifetime)",
        );
        id
    }
}

/// Stable identity for one native top-level window.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct WindowId(u64);

impl WindowId {
    /// The application's initial window, created by every `Application`
    /// constructor.
    pub const PRIMARY: Self = Self(0);

    /// Returns the identity's raw numeric value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Allocates the next sequential id from `counter`, advancing it.
    ///
    /// # Panics
    ///
    /// Panics on exhaustion, for the same reason as `ComponentId::next`.
    #[allow(
        clippy::expect_used,
        reason = "the standards audit's P1.20 finding requires an identity allocator to fail loudly on \
    /// exhaustion rather than silently wrap and reuse a live id; there is no caller that \
    /// could act on a `Result` here"
    )]
    pub(crate) fn next(counter: &mut u64) -> Self {
        let id = Self(*counter);
        *counter = counter.checked_add(1).expect(
            "framework window identity space exhausted (more than u64::MAX windows were \
                      created by one Application over its lifetime)",
        );
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_key_is_stable_and_injective_for_distinct_keys() {
        let a1 = NodeId::from_key("submit");
        let a2 = NodeId::from_key("submit");
        let b = NodeId::from_key("cancel");
        assert_eq!(a1, a2, "the same key must always intern to the same id");
        assert_ne!(a1, b, "distinct keys must never intern to the same id");
    }

    #[test]
    fn from_key_has_no_hash_collision_risk_for_a_large_key_set() {
        // A regression guard for the exact defect the standards audit
        // flagged (P0.1): with the previous FNV-1a-hash-based
        // implementation this test would still almost certainly pass (a
        // real collision in a few thousand keys is still very unlikely),
        // so its value is less "proves no collision happened this run" and
        // more "documents, in a runnable form, the property the interning
        // design makes *structurally impossible* rather than merely
        // unlikely."
        let mut seen = std::collections::HashSet::new();
        for i in 0..if cfg!(miri) { 1_000 } else { 10_000u32 } {
            let key = format!("node-{i}");
            let id = NodeId::from_key(&key);
            assert!(seen.insert(id), "key {key:?} collided with a previously interned key");
        }
    }

    #[test]
    fn scoped_ids_never_alias_across_different_owners_for_the_same_local_key() {
        let local = NodeId::from_key("submit");
        let owner_a = ComponentId::next(&mut 1);
        let owner_b = ComponentId::next(&mut 2);
        assert_ne!(
            NodeId::scoped(owner_a, local),
            NodeId::scoped(owner_b, local),
            "two different components must be able to reuse the same local key \
             without their scoped identities colliding"
        );
    }

    /// A screen whose every frame has new keys: the soak app's churn
    /// scenarios in miniature.
    struct Churn {
        frame: u32,
    }

    impl crate::Component for Churn {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self { frame: 0 }
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> crate::Node {
            let rows = (0..16)
                .map(|row| crate::Node::label(format!("item-{}-{row}", self.frame), "row"))
                .collect::<Vec<_>>();
            crate::Node::column(
                "root",
                std::iter::once(crate::Node::label("title", "Churn"))
                    .chain(rows)
                    .collect::<Vec<_>>(),
            )
        }
        fn update(&mut self, event: crate::Event) {
            if matches!(event, crate::Event::Click { .. }) {
                self.frame += 1;
            }
        }
    }

    // U32: the interner was append-only, so a key made from data cost its
    // bytes for the life of the thread.
    #[test]
    fn the_key_table_stays_bounded_while_every_frame_has_new_keys() {
        let mut tree = crate::ComponentTree::new(<Churn as crate::component::Component>::new(()));
        let title = NodeId::from_key("title");
        for _ in 0..if cfg!(miri) { 50 } else { 20_000 } {
            tree.dispatch(crate::Event::Click { target: title });
        }
        // 17 keys a frame for 20 000 frames would be 340 000.
        assert!(
            NodeId::interned_keys() <= 2 * SWEEP_FLOOR,
            "{} keys interned",
            NodeId::interned_keys()
        );
        // A mounted key keeps its id and its name through every sweep.
        assert_eq!(NodeId::from_key("title"), title);
        assert_eq!(title.local_key().as_deref(), Some("title"));
        // A key only a render made, long gone, was dropped.
        assert_eq!(NodeId::lookup_key("item-5-3"), None);
        drop(tree);
    }

    /// Frames enough for many sweeps.
    const FRAMES: u32 = if cfg!(miri) { 40 } else { 2_000 };

    /// Runs `churn` frames of [`Churn`] on a fresh tree: enough new
    /// rendered keys for many sweeps.
    fn churn(frames: u32) {
        let mut tree = crate::ComponentTree::new(<Churn as crate::component::Component>::new(()));
        let title = NodeId::from_key("title");
        for _ in 0..frames {
            tree.dispatch(crate::Event::Click { target: title });
        }
    }

    // U32 fix round 1, H1: a menu bar's ids are interned when the window is
    // built, outside any tree, and were swept once keyed lists churned, so
    // `item == NodeId::from_key("file.quit")` stopped matching.
    #[test]
    fn a_menu_item_keeps_its_identity_while_rendered_keys_churn() {
        let quit = crate::MenuItem::action("file.quit", "Quit");
        churn(FRAMES);
        assert_eq!(quit.id(), NodeId::from_key("file.quit"));
        assert_eq!(quit.id().local_key().as_deref(), Some("file.quit"));
    }

    #[test]
    fn a_prebuilt_node_keeps_its_identity_while_rendered_keys_churn() {
        let later = crate::Node::label("later", "Shown later");
        let first = NodeId::from_key("item-0-0");
        churn(FRAMES);
        assert_eq!(later.id(), NodeId::from_key("later"));
        // Asked for outside a render, so kept although only renders mount it.
        assert_eq!(first, NodeId::from_key("item-0-0"));
        assert_eq!(first.local_key().as_deref(), Some("item-0-0"));
    }

    #[test]
    fn a_rendered_key_asked_for_outside_a_render_is_kept_from_then_on() {
        let rendered = {
            let _rendering = Rendering::enter();
            NodeId::from_key("rendered-then-asked")
        };
        let asked = NodeId::from_key("rendered-then-asked");
        assert_eq!(rendered, asked);
        churn(FRAMES);
        assert_eq!(NodeId::lookup_key("rendered-then-asked"), Some(asked));
    }

    // U32 fix round 2, N4 (the reviewer's probe): an id a render made for
    // its own use, with no node mounted under that key, is forgotten like
    // any rendered key; one made outside a render is kept.
    #[test]
    fn an_id_a_render_keeps_for_its_own_use_lives_only_while_a_node_has_it() {
        let made_in_render = {
            let _rendering = Rendering::enter();
            NodeId::from_key("palette.copy")
        };
        let made_outside = NodeId::from_key("palette.paste");
        churn(FRAMES);
        assert_eq!(NodeId::lookup_key("palette.copy"), None, "documented on `from_key`");
        assert!(!made_in_render.is_key("palette.copy"));
        assert_eq!(NodeId::lookup_key("palette.paste"), Some(made_outside));
    }

    #[test]
    fn a_held_key_survives_sweeps_and_a_released_one_goes() {
        let rendered = |key: &str| {
            let _rendering = Rendering::enter();
            NodeId::from_key(key)
        };
        let mut holds = KeyHolds::default();
        let held = rendered("held");
        holds.hold(held);
        let released = rendered("released");
        holds.hold(released);
        holds.release(released);
        for round in 0..(4 * SWEEP_FLOOR) {
            let _interned = rendered(&format!("passing-{round}"));
            KeyHolds::sweep();
        }
        assert_eq!(held.local_key().as_deref(), Some("held"));
        assert_eq!(released.local_key(), None);
        drop(holds);
        for round in 0..(4 * SWEEP_FLOOR) {
            let _interned = rendered(&format!("later-{round}"));
            KeyHolds::sweep();
        }
        assert_eq!(held.local_key(), None, "dropping the holds releases them");
    }

    // U32 fix round 1: looking a key up (as `update` comparing a target
    // with data-made keys does) never adds it, with or without commits.
    #[test]
    fn looking_keys_up_never_grows_the_table() {
        let before = NodeId::interned_keys();
        for n in 0..if cfg!(miri) { 500 } else { 50_000 } {
            assert_eq!(NodeId::lookup_key(&format!("nobody-{n}")), None);
            assert!(!NodeId::from_key("title").is_key(&format!("nobody-{n}")));
        }
        assert!(NodeId::interned_keys() <= before + 1, "{} keys", NodeId::interned_keys());
    }

    /// A key that a render has made and nobody holds yet is that of a node about
    /// to mount: a sweep at the end of that commit or of the next keeps it.
    #[test]
    fn a_key_just_made_is_kept_by_the_sweeps_of_two_commits() {
        let mut interner = KeyInterner::new();
        interner.rendering = 1;
        let made = interner.intern("made");
        for kept in [Some(made), Some(made), None] {
            // Due now, however few keys there are.
            interner.sweep_at = 0;
            interner.commit();
            assert_eq!(interner.lookup("made"), kept);
        }
    }

    // F-8: a sweep gives back the buckets of a past peak.
    #[test]
    fn a_sweep_gives_back_the_capacity_of_a_past_peak() {
        let mut interner = KeyInterner::new();
        interner.rendering = 1;
        for n in 0..if cfg!(miri) { 3_000 } else { 100_000 } {
            interner.intern(&format!("peak-{n}"));
        }
        interner.commit();
        interner.commit();
        // Due now, whatever the threshold the peak set.
        interner.sweep_at = 0;
        interner.commit();
        assert_eq!(interner.entries.len(), 0);
        assert!(interner.ids.capacity() <= 4 * SWEEP_FLOOR, "{}", interner.ids.capacity());
        assert!(interner.entries.capacity() <= 4 * SWEEP_FLOOR, "{}", interner.entries.capacity());
    }

    #[test]
    fn component_id_allocator_never_reuses_a_value() {
        let mut counter = 0u64;
        let a = ComponentId::next(&mut counter);
        let b = ComponentId::next(&mut counter);
        assert_ne!(a, b);
        assert_ne!(a, ComponentId::ROOT);
        assert_ne!(b, ComponentId::ROOT);
    }

    #[test]
    #[should_panic(expected = "identity space exhausted")]
    fn component_id_allocator_panics_instead_of_wrapping_on_exhaustion() {
        let mut counter = u64::MAX;
        let _ = ComponentId::next(&mut counter);
    }

    #[test]
    #[should_panic(expected = "identity space exhausted")]
    fn window_id_allocator_panics_instead_of_wrapping_on_exhaustion() {
        let mut counter = u64::MAX;
        let _ = WindowId::next(&mut counter);
    }

    // L3-F15
    #[test]
    fn a_node_id_cannot_be_serialized_or_deserialized() {
        use std::marker::PhantomData;
        // Autoref specialization: the first method applies only when the
        // bound holds.
        struct Probe<T>(PhantomData<T>);
        #[allow(dead_code, reason = "a probe pair: only the answer that applies is called")]
        trait Serializable {
            fn serializable(&self) -> bool {
                true
            }
        }
        impl<T: serde::Serialize> Serializable for Probe<T> {}
        #[allow(dead_code, reason = "a probe pair: only the answer that applies is called")]
        trait NotSerializable {
            fn serializable(&self) -> bool {
                false
            }
        }
        impl<T> NotSerializable for &Probe<T> {}
        struct Back<T>(PhantomData<T>);
        #[allow(dead_code, reason = "a probe pair: only the answer that applies is called")]
        trait Deserializable {
            fn deserializable(&self) -> bool {
                true
            }
        }
        impl<T: serde::de::DeserializeOwned> Deserializable for Back<T> {}
        #[allow(dead_code, reason = "a probe pair: only the answer that applies is called")]
        trait NotDeserializable {
            fn deserializable(&self) -> bool {
                false
            }
        }
        impl<T> NotDeserializable for &Back<T> {}
        assert!(
            !(&Probe::<NodeId>(PhantomData)).serializable(),
            "a NodeId means nothing elsewhere"
        );
        assert!(!(&Back::<NodeId>(PhantomData)).deserializable());
    }
}
