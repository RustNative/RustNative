//! Durable and event-driven execution (`PLAN.md` Milestone 56).
//!
//! - [`workflow`]: durable workflows on the local SQLite engine. Steps are
//!   recorded and replayed after a restart. Workflows have durable timers,
//!   signals and approvals, compensation, and versioning for in-flight
//!   executions.
//! - [`events`]: event handlers. A standard envelope, batches that report
//!   partial failures, retries, dead letters, and deduplication.
//! - [`actor`]: stateful actors on the local actor system. Each has an
//!   identity, handles one message at a time, and has private durable
//!   storage and alarms.
//! - [`supervise`](mod@supervise): restarting long-lived workers by policy.
//! - [`operations`]: long-running operations whose progress and
//!   cancellation cross the client/server boundary.
//! - [`edge`]: the actor contract on an edge host (Web milestone K,
//!   `C46`): one instance per actor id, routed by the host, storage in the
//!   host's key-value store.
//!
//! Everything but the actor contract and its edge adapter needs the
//! `local` feature (the default): SQLite, and a multi-threaded runtime.
//!
//! # Migration (2026-12, typed errors)
//!
//! No function answers with a text for an error; each error says what the text
//! said.
//!
//! - The work of `step`, `transactional_step`, `compensate`, `supervise` and
//!   `Operations::start` fails with a `rustnative_core::AppError`: `?` makes
//!   one of every error, `.into()` of a text.
//! - `WorkflowError::Failed` and `Interrupted` hold an `AppError`. The journal
//!   keeps its text only, so a replay answers with that text: decide by what
//!   the error says, never by its type.
//! - [`actor::StorageError`] holds an `AppError`; `LocalActorSystem::ask`
//!   returns an `AskError`; `follow` and `cancel` return a `RemoteError`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod actor;
mod clock;
pub mod edge;
#[cfg(feature = "local")]
pub mod events;
#[cfg(feature = "local")]
pub mod operations;
pub mod supervise;
#[cfg(feature = "local")]
pub mod workflow;

pub use actor::{Actor, ActorContext, Backend, Storage, StorageError};
#[cfg(feature = "local")]
pub use actor::{AskError, LocalActorSystem};
#[cfg(feature = "local")]
pub use events::{BatchResult, EventEnvelope, EventHandler, EventRunner};
#[cfg(feature = "local")]
pub use operations::{Operations, RemoteError, RemoteState, Reporter};
pub use supervise::{WorkerEvent, supervise};
#[cfg(feature = "local")]
pub use workflow::{
    LocalEngine, Signalled, Status, Workflow, WorkflowContext, WorkflowEngine, WorkflowError,
};
