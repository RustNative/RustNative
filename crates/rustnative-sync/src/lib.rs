//! Reconciliation beyond the screen (`PLAN.md` Milestone 55): the
//! framework's core idea — declare desired state, reconcile reality towards
//! it — applied to data replicated between devices and a server, to a UI
//! tree held on a server, and to a device fleet.
//!
//! - [`clock`]: hybrid logical clocks, the order of every write.
//! - [`crdt`]: conflict-free replicated counters, register, set, map, and
//!   sequence (collaborative text).
//! - [`replica`]: the sync service — local-first collections, background
//!   replication, server push, partial replication, per-collection
//!   conflict policy, and schema versioning.
//! - [`channel`]: channels and presence as service contracts.
//! - [`live`]: server-interactive mode — a component tree on the server,
//!   its trees sent to the client, events back, reconnection and draining.
//! - [`device`]: device desired and reported state, and messaging with
//!   stated delivery guarantees (an in-process broker and MQTT 3.1.1).
//!
//! # Migration notes (2026-12, `U37`)
//!
//! - `live::WireEvent::into_event` takes the [`rustnative_core::wire::WireKeys`]
//!   of the tree the session sent, and resolves the target (and an
//!   accessibility action's element, on that target only) against it; a
//!   key the peer was not sent names nothing. Build them with
//!   `WireKeys::of(&tree)`.
//! - A browser's host facts (`HostFacts`) name nodes by the same keys:
//!   sizes reported for a node the session did not send are ignored.
//! - `live::WireEvent::from_event` names a target by the key its node
//!   arrived under ([`rustnative_core::wire::arrived_key`]), and returns
//!   `None` for a target that did not come off the wire (U37 fix round 1).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(feature = "net")]
pub mod bus;
#[cfg(feature = "net")]
pub mod channel;
pub mod clock;
pub mod crdt;
#[cfg(feature = "net")]
pub mod device;
#[cfg(feature = "net")]
pub mod http;
#[cfg(feature = "net")]
use rustnative_core::listen;
#[cfg(feature = "net")]
pub mod live;
#[cfg(feature = "net")]
pub mod mqtt;
#[cfg(feature = "net")]
pub mod replica;

#[cfg(feature = "net")]
pub use channel::{Channel, LocalHub, Presence};
pub use clock::{ClockDrift, Hlc, HlcClock, ReplicaId};
pub use crdt::{Crdt, GCounter, LwwMap, LwwRegister, OrSet, PnCounter, Rga};
#[cfg(feature = "net")]
pub use replica::{
    Access, Change, ConflictPolicy, Filter, InMemory, Operation, Pull, PullReply, Push, PushReply,
    Record, SyncError, SyncReport, SyncServer, SyncTransport, SyncedCollection,
};
