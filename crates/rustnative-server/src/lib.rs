//! The server application model (`PLAN.md` Milestone 49).
//!
//! A server built from the same contracts as the client, not a second
//! framework with the same name:
//!
//! - routes use `rustnative_core::Route` patterns;
//! - request work runs in a [`RequestScope`] cancelled when the response
//!   is sent, as a component's tasks are cancelled when it unmounts;
//! - the application is a `tower::Service` over `http` types (`C37`), so
//!   it is served by `hyper` or mounted inside an existing service.
//!
//! ```
//! use rustnative_server::{Path, ServerApp, get};
//!
//! async fn greet(Path(name): Path<String>) -> String {
//!     format!("Hello, {name}")
//! }
//!
//! let app = ServerApp::new().route("/hello/:name", get(greet).public());
//! # let service = app.into_service();
//! # let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
//! # let response = runtime.block_on(service.handle(
//! #     http::Request::get("/hello/Ada").body(bytes::Bytes::new()).unwrap(), None));
//! # assert_eq!(response.body(), "Hello, Ada");
//! ```
//!
//! Secure by default (`docs/server/security-checklist.md`): request-forgery
//! protection, a content security policy with a nonce, secure cookies,
//! rate limiting, a body size limit, and escaping [`Html`] are on unless an
//! application turns them off.
//!
//! # Migration (2026-12, typed errors)
//!
//! No function answers with a text for an error; each error says what the text
//! said.
//!
//! - [`jobs::Job::run`] returns a `rustnative_core::AppError`: `?` makes one of
//!   every error, `.into()` of a text. What the queue keeps is its text.
//! - [`deploy::DeploymentAdapter`]'s methods return a [`deploy::DeployError`]:
//!   the revision exists, there is none of the name, there is no previous one,
//!   no other one could serve the rest of the clients, or `Other` with the
//!   adapter's own error.
//! - `auth::password::hash` returns a `PasswordError`,
//!   `serverless::outbound::send` a `SendError`, and the web page's `font` a
//!   `rustnative_web::fonts::FontError`.
//! - [`db::DbError`] answers `source()` with SQLite's error.

#![deny(missing_docs)]
// Only the edge host's imports (`serverless::outbound`, `serverless::kv`,
// built for `wasm32-wasip1`) need `unsafe_code`, each with its own `#[allow]`.
#![deny(unsafe_code)]

#[cfg(feature = "db")]
pub mod admin;
pub mod app;
pub mod assets;
pub mod auth;
pub mod body;
pub mod cache;
pub mod components;
pub mod config;
#[cfg(feature = "db")]
pub mod db;
pub mod deferred;
#[cfg(feature = "serve")]
pub mod deploy;
mod framing;
pub mod functions;
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing;
pub mod handler;
pub mod head;
#[cfg(feature = "db")]
pub mod jobs;
#[cfg(feature = "serve")]
use rustnative_core::listen;
pub mod local;
pub mod openapi;
pub mod push;
pub mod render;
pub mod request;
pub mod response;
pub mod scope;
pub mod security;
pub mod serverless;
#[cfg(feature = "serve")]
pub mod upgrade;
pub mod web;

#[cfg(feature = "serve")]
pub use app::Upgrade;
pub use app::{AppService, RouteInfo, ServerApp};
pub use body::{Body, Chunks, streamed};
pub use handler::{Guarded, Handler, MethodRouter, Unguarded, delete, get, patch, post, put};
pub use request::{Form, FromRequest, MountPrefix, Path, Query, RequestContext, State};
pub use response::{Html, IntoResponse, Json, Redirect, Response, ServerError};
pub use rustnative_web::live::LiveImages;
pub use scope::RequestScope;
pub use security::{Cookie, CspNonce, CsrfToken, Security, constant_time_eq, random_token};

pub use rustnative_server_macros::query;
#[doc(hidden)]
pub use serde;

/// Where the application keeps its state — its database, job queue, and
/// workflows: `RUSTNATIVE_DATA_DIR`, which every description `rustnative
/// deploy export` writes sets to a writable volume (or systemd's state
/// directory), else the working directory.
///
/// ```
/// let database = rustnative_server::data_dir().join("app.db");
/// # let _ = database;
/// ```
#[must_use]
pub fn data_dir() -> std::path::PathBuf {
    std::env::var_os("RUSTNATIVE_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from)
}
