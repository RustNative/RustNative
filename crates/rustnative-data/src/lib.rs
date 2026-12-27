//! The application data layer (`PLAN.md` Milestone 47): what an
//! application does between its UI and its host.
//!
//! - [`query`]: cached, deduplicated, revalidated asynchronous data, with
//!   pagination and batching;
//! - [`mutation`]: optimistic changes with rollback, and an offline queue
//!   with a conflict policy;
//! - [`forms`]: one validation model for client and server, with a
//!   changeset, per-field errors, and a submission lifecycle;
//! - [`migrate`]: versioned persisted state, migrated up and down;
//! - [`history`]: undo and redo;
//! - [`machine`]: state machines whose states own their work;
//! - [`operation`]: long-running operations with progress and cancellation;
//! - [`work`]: background work under network, power, and deadline
//!   constraints;
//! - [`table`]: live queries over local storage, and a gap-filling paging
//!   source;
//! - [`http`]: an interceptor chain and declared endpoints;
//! - [`image`]: image loading with decode, downscale, and caches.
//!
//! Shared state, error boundaries, supervision, and streams are in
//! `rustnative-core` ([`rustnative_core::state`], [`rustnative_core::component::boundary`],
//! [`rustnative_core::scheduler`]), because every component can use them.
//! The guide is `docs/data.md`.
//!
//! # Migration note (persistence, L8-F1–F3, F6, F7, F9, F10)
//!
//! - [`LocalTable::persisted`] returns a `Result`: a store that cannot be
//!   read is an error instead of an empty table that the next save would
//!   write over.
//! - [`VersionedStore`]'s `save` refuses bytes that are not JSON when there
//!   are migrations (they used to be stored as `null`); with none, they pass
//!   through unchanged. It also refuses to write over a value of a newer
//!   version.
//! - [`document::DocumentError`] has a new variant, `Conflict`: `save` and
//!   autosave answer it when another program changed the file.
//! - [`ImageLoader`]'s disk entries have a new format (they record their URL,
//!   and since 2026-12 the owner they were fetched for). Entries written before
//!   it are fetched again. [`QueryClient::set_owner`] removes the previous
//!   owner's; an answer marked `no-store` is not written.
//!
//! # Migration note (2026-12, L8-F6)
//!
//! - [`VersionedStore`]'s `save` and `remove` are errors, and leave what is
//!   stored, whenever `load` of that key is one: `save` used to replace bytes
//!   that are not JSON and values a migration step fails on, and `remove`
//!   removed anything. To give such a key up, call `quarantine`, which keeps
//!   the value aside. Both need an inner store that has `update`.
//!
//! # Migration note (2026-12, `U51`)
//!
//! - An [`Endpoint`]'s write carries its idempotency key and owner only where
//!   [`BearerAuth`]'s rule says the request is the client's own. With a
//!   relative base (empty, or a path that starts with one `/`) that is a plain
//!   path; it used to be any URL without a readable origin. A client whose
//!   base is neither that nor a URL with an origin (`api` with no `/`, or
//!   `https://user@host`) sends nothing for an [`Endpoint`]: every call is an
//!   error that names the base, and a mutation is
//!   [`MutationError::NotSent`], so it is kept. Write the base as `/api`, and
//!   credentials in a header.
//! - A write that [`BearerAuth`] refuses to send, as the base has no origin or
//!   is plain `http` to another machine, is [`MutationError::NotSent`] too: it
//!   was `Rejected`, which dropped it. It is tried again after the growing
//!   delay, the mutations after it wait, and [`Cache::held_up`] says why.
//!
//! # Migration note (2026-12, L8-F12, F13, F16)
//!
//! - [`BearerAuth`] sends the token only to the origin of the client's base
//!   URL, and with an `http` base (other than this machine) fails until
//!   [`BearerAuth::allow_plain_http`] is called. An API on several origins
//!   takes one [`HttpClient`] for each. A base URL without an origin (no
//!   scheme, or a `user@`) makes its requests fail, saying so.
//! - [`Endpoint::path`] returns a `Result` and percent-encodes each value: a
//!   caller that encoded one itself stops doing so, and one that passed
//!   several segments in one value declares a placeholder for each.
//! - [`ResponseCache`] caches per request (URL and headers), keeps
//!   [`ResponseCache::DEFAULT_CAPACITY`] responses and
//!   [`ResponseCache::MAX_BYTES`], and nothing marked `no-store`;
//!   [`Logging`] keeps [`Logging::KEPT`] entries, without queries.
//! - A fetch's result no longer replaces data written since the fetch began,
//!   and an invalidation during a fetch fetches again. A panic in a fetch is
//!   a [`QueryError`] that is not retried. Fetching a
//!   [`Query::infinite`] query again loads every page it had, not the first
//!   alone.
//! - [`LocalTable::persisted`] takes a `Background`, and saves the changes
//!   after a turn's first together at the end of the turn
//!   ([`LocalTable::flush`] saves them now, and returns a `Result`).
//! - [`Valid::get`] returns a `Result`: a field the schema does not have, or
//!   has with another type, was not checked and is an error ([`NoValue`]). So
//!   is an optional number left empty, which used to read as `0`.
//!   [`Schema::field`] panics on a name declared twice, and on a
//!   [`Rule::Range`] for anything but a number.
//! - **Every mutation, made online or not, is stored and may be sent again**,
//!   so its handler must send its idempotency key. One that sends with
//!   [`Endpoint::write`] or [`Endpoint::call`] does; any other sends
//!   [`MutationRequest::key`]. Mutations are sent one at a time, in order; the
//!   other changes are in [`mutation`].
//! - The closure of [`Mutation::optimistic`] is a `Fn`: clone a captured value
//!   instead of moving it into the data.
//! - A [`QueryClient`] works in every component tree that uses it, and in the
//!   others once one has ended. It used to keep to the first, and to do
//!   nothing after that one's end.
//! - [`QueryClient::set_owner`] with another owner than the one named before
//!   empties the query cache and cancels what is in flight.
//! - The offline queue is stored as `{"version":2,"mutations":[…]}`, with the
//!   mutation being sent in it. A bare list is still read; an earlier
//!   version of the application sets the new form aside unread.
//! - **[`Constraints::max_delay`]** replaces `deadline`, and counts from when
//!   the job is scheduled, as Android's scheduler always did. A
//!   [`BackgroundWork`] job that was given `now + delay` is given `delay`.
//!
//! # Migration notes (2026-12, typed errors)
//!
//! - [`document::Document::read`], a step of [`Migrations`],
//!   [`ImageDecoder::decode`] and the work of [`Operation::start`] fail with a `rustnative_core::AppError`:
//!   `?` makes one of every error, `.into()` of a text.
//! - `OperationState::Failed` and `DocumentError::Format` hold one, and so does
//!   `MigrationError::error`, which was the text `message`. `DocumentError` may
//!   grow (`#[non_exhaustive]`).
//! - Their `source()` is that error. The error of JSON that does not decode is
//!   not kept, since it quotes the value.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod batch;
pub mod document;
pub mod forms;
pub mod history;
pub mod http;
pub mod image;
pub mod list;
pub mod machine;
pub mod migrate;
pub mod mutation;
pub mod operation;
pub mod query;
mod stored;
pub mod table;
pub mod work;

pub use batch::BatchLoader;
pub use forms::{
    Changeset, Field, FieldError, FieldErrors, FieldValue, Form, Kind, NoValue, Rule, Schema,
    Submission, SubmitError, Valid,
};
pub use history::History;
pub use http::{
    BearerAuth, Endpoint, HttpClient, Interceptor, Logging, Next, ResponseCache, Retry,
};
pub use image::{ImageDecoder, ImageLoader, PortableDecoder, fitted};
pub use machine::{MachineProblem, MachineState, StateMachine, StateScope};
pub use migrate::{MigrationError, Migrations, Planned, VersionedStore};
pub use mutation::{
    ConflictPolicy, HeldUp, Mutation, MutationError, MutationRequest, MutationStatus, Owner,
    PayloadError, QueuedMutation, Waiting,
};
pub use operation::{Operation, OperationState, Progress};
pub use query::{
    Cache, LocalFuture, Page, Pages, Query, QueryClient, QueryError, QueryKey, QueryState,
    Revalidate,
};
pub use table::{LocalTable, PagingSource, Row};
pub use work::{BackgroundWork, Conditions, Constraints, FixedConditions};
