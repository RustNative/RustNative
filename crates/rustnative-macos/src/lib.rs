//! The macOS backend of Rust Native (`PLAN.md` Milestone 33, `docs/macos.md`).
//!
//! It realizes an application's tree with the system's own controls: every
//! button is an `NSButton`, every field an `NSTextField`, in the person's
//! appearance and accent colour. The portable layout engine places them, so
//! there is no Auto Layout in between. What decides when and what is rendered
//! is shared with the other Apple backends (`rustnative-apple`).
//!
//! macOS 14 is the oldest system it runs on.
#![deny(missing_docs)]

#[cfg(target_os = "macos")]
mod appkit;
mod platform;

pub use platform::MacosPlatform;
pub use rustnative_apple::{Error, NativeContext};
