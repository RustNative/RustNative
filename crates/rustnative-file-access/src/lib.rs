//! The calls `rustnative_core::fs` needs to give a new file on Windows the
//! access list of the file it replaces.
//!
//! **Not for applications**: write files with `rustnative_core::fs`. This
//! crate exists because the core has no `unsafe` code and names no binding
//! of an operating system (`PLAN.md` 2.4), and `std` cannot create a file
//! with an access list. Only the core depends on it, and only on Windows
//! (`rustnative-conformance`'s `tests/architecture.rs`); elsewhere it is
//! empty. `system` holds its `unsafe` code, and nothing else does.
//!
//! A new file takes the access list its folder hands down. Replacing a file
//! with a new one would so open a file its owner had closed to others.
//! [`Access::of`] reads what the old file allows, and
//! [`Access::create_new`] makes the new one with that from its first
//! moment, and looks at what came of it before it hands the file out:
//!
//! - **The owner** is kept where the process may set it. Another person's
//!   file becomes the one's who writes it, as it did before.
//! - **The access list** and the integrity label are kept as they are, the
//!   mark of what was inherited included, so a later change to the folder
//!   still reaches the file.
//! - **Hidden, system and encrypted** are kept.
//! - **Where the system makes something else of it** (a share, another file
//!   system), the file is used if it allows nobody more than the old one
//!   did. Otherwise it is removed and the call fails.
#![deny(missing_docs)]

#[cfg(any(windows, test))]
mod list;
#[cfg(windows)]
mod system;

#[cfg(windows)]
pub use system::{Access, remove};
