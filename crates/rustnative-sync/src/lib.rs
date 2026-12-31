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
//! - `live::HostFacts` has a new field, `focused`: the wire key of the node
//!   the browser has focused (U36). Code that builds one names it; a page
//!   from before sends none. A session's components now hear
//!   `Event::FocusGained` and `Event::FocusLost` from a browser.
//! - A native `live::LiveClient` tells its session the focus too (U41b), from
//!   the events `LiveClient::send` is given, and the window's and the nodes'
//!   sizes if the host calls `LiveClient::report_host`. It hears every move of
//!   the focus among the other events, also those of a time without a
//!   connection, and what was typed then in a raw-text node as one text for
//!   each stay there. A browser sends `KeyDown` of `Backspace` from such a
//!   node whether or not it is a declared shortcut.
//!   `live::WireEvent::Composition` and `live::ServerFrame::Caret` are new
//!   variants: an exhaustive `match` names them.
//! - `live::LiveServer::accept` and `accept_from` take the upgraded connection
//!   (`AsyncRead + AsyncWrite`), and not a `WebSocketStream` on it: the server
//!   bounds its writes and what it reads itself (L9-F4).
//! - The Live wire has a version (`live::LIVE_PROTOCOL`): `ClientFrame::Hello`
//!   and `ServerFrame::Welcome` have a field `protocol`, which code that builds
//!   one sets, and `ServerFrame::Outdated` is a new variant. `Tree`, `Dom` and
//!   `Acknowledged` have `refused`, the numbers of events that no component was
//!   given; `LiveClient::undelivered` counts them, and
//!   `LiveClient::is_outdated` says that the servers are of another build.
//! - `live::LiveServer::mount` takes how the application models people and who
//!   is let in (`mount::<User>(app, path, |route| route.signed_in::<User>())`,
//!   or `mount::<()>(app, path, |route| route.public())` for everybody), and
//!   `live::LiveRoute::live` serves a live part by its page's own rule.
//!   `ServerFrame::Denied` is a new variant.
//! - A session begins in its page's language and direction, and hears the
//!   person's colour scheme, motion, contrast and pointer and the window's
//!   width: `ClientFrame::Hello` has a field `env`
//!   ([`rustnative_core::wire::WirePlace`]) and `HostFacts` a field `traits`
//!   ([`rustnative_core::wire::WireTraits`]), which code that builds one sets
//!   (`None`, `WireTraits::default()`: what it was).
//!
//! # Migration notes (2026-12, typed errors)
//!
//! - [`device::Actuate::apply`], [`device::DeviceModel::from_resources`] and
//!   [`Record::upgrade`] return a `rustnative_core::AppError`: `?` makes one of
//!   every error, `.into()` of a text.
//! - `DeviceAgent::reconcile` returns a [`device::DeviceError`]. It may grow
//!   (`#[non_exhaustive]`), and `Refused` holds the actuator's own error.
//! - [`SyncError::Unreachable`] holds an `AppError`.
//!
//! # Migration notes (2026-12, the sync service)
//!
//! - [`SyncError::TooLarge`] is a new variant, for a server's `413`, which was
//!   `Unreachable`: an exhaustive `match` names it.
//! - A [`PushReply`] may answer for the first of the writes only; push the rest
//!   again. It has a field `epoch`, which code that builds one names.
//! - A [`SyncedCollection`]'s snapshot says whose it is
//!   ([`SyncedCollection::set_owner`]). One that does not, as each from before,
//!   is refused with [`SyncError::NoOwner`]. An application that nobody signs in
//!   to calls [`SyncedCollection::restore_unowned`] in place of `restore`. That
//!   variant and [`SyncError::AnotherOwner`] are new.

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
mod format;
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
mod store;

/// What to connect to for `host`, as an origin has it. A name under `localhost`
/// is this machine to the rule on plain text
/// ([`in_the_clear`](rustnative_core::services::in_the_clear)), while some
/// systems ask the network for it, which could answer with another.
#[cfg(feature = "net")]
fn dialled(host: &str) -> &str {
    if host.ends_with(".localhost") { "localhost" } else { host }
}

#[cfg(all(test, feature = "net"))]
#[test]
fn a_name_under_localhost_is_not_asked_of_the_network() {
    assert_eq!(dialled("app.localhost"), "localhost");
    for as_it_is in ["localhost", "broker.example", "notlocalhost", "::1"] {
        assert_eq!(dialled(as_it_is), as_it_is);
    }
}

#[cfg(feature = "net")]
pub use channel::{Channel, LocalHub, Presence};
pub use clock::{ClockDrift, Hlc, HlcClock, ReplicaId};
pub use crdt::{Crdt, GCounter, LwwMap, LwwRegister, OrSet, PnCounter, Rga};
#[cfg(feature = "net")]
pub use replica::{
    Access, Change, Conflict, ConflictPolicy, Filter, InMemory, Operation, PAGE, PAGE_BYTES, Pull,
    PullReply, Push, PushReply, Record, SyncError, SyncReport, SyncServer, SyncTransport,
    SyncedCollection, Wait, Waited, Wrote,
};
