//! What Rust Native's Apple backends share (`PLAN.md` Milestone 39, `C65`;
//! `docs/conformance/platform-groups.md`).
//!
//! macOS is the first member; iOS, iPadOS, tvOS, and visionOS join it. They
//! agree on the run loop, on Foundation, and on a toolkit of retained views
//! that the caller places, so what reconciles a tree onto such views is
//! written here once:
//!
//! - [`run_loop`]: the main run loop as the place work waits in, and timers.
//! - [`runtime`]: the queue every callback goes through, the windows of one
//!   run, and the renderer, each over a [`runtime::Toolkit`] that a backend
//!   implements with its own views.
//! - [`services`]: the services that Foundation and its neighbours give alike
//!   everywhere.
//! - [`typed`]: what an input method typed into a text the application draws.
//! - [`Error`]: why a backend of the group could not run, and where.
//!
//! An application never names this crate: it names a backend, or
//! `rustnative-host`. Its API is for the group's members and may change with
//! them.
#![deny(missing_docs)]

mod error;
#[cfg(target_vendor = "apple")]
pub mod run_loop;
#[cfg(target_vendor = "apple")]
pub mod runtime;
#[cfg(target_vendor = "apple")]
pub mod services;
#[cfg(target_vendor = "apple")]
pub mod typed;

pub use error::{Error, NativeContext};
