//! A core in miniature.
//!
//! # Module map
//!
//! | Module | Owns |
//! |---|---|
//! | [`low`] | refers down the table to `high` (by path, through the root, and in a group) and to `fs`, and branches on the host twice |
//! | [`high`]/[`fs`] | may refer to `low` |
//!
//! `unlisted` is not in the table.

pub mod fs;
pub mod high;
pub mod low;
pub mod unlisted;

pub use high::{Other as Renamed, Thing};
