//! `no_std` value types shared by every Rust Native target.
//!
//! `PLAN.md`'s roadmap puts a `no_std`-capable core subset ahead of the
//! embedded and browser backends: the values every layer passes around —
//! geometry, colour, and totally ordered scalars — must not drag an
//! operating system along with them. This crate is that subset. It uses
//! neither `std` nor `alloc`, and `rustnative-core` re-exports every item at
//! its historical path (`rustnative_core::Size`, `rustnative_core::Color`,
//! ...), so moving them here changed no call site.
//!
//! ```
//! use rustnative_types::{Color, EdgeInsets, Rect};
//!
//! let inset = EdgeInsets::symmetric(4, 8);
//! assert_eq!(inset.horizontal(), 16);
//! assert_eq!(Rect::new(0, 0, 10, 10).width, 10);
//! assert_eq!(Color::from_rgb_u32(0x00FF00), Some(Color::rgb(0, 255, 0)));
//! ```
//!
//! # Migrating
//!
//! - `SizeMode::Fixed` holds a `u32`: a negative fixed size is no longer
//!   representable, in Rust or serialized (`{"Fixed":-4}` fails to
//!   deserialize). Pass the size as a `u32`; the style resolver now ignores
//!   a negative `width`/`height` declaration, as a browser does.
//! - [`EdgeInsets`] holds `u32`s: a negative padding or safe area is not
//!   representable. A margin, which may be negative, is a [`Margin`] of
//!   `i32`s; `EdgeInsets` turn into one. A negative inset that was stored or
//!   is sent reads as 0, and one past `i32::MAX` is written as `i32::MAX`.
//! - `From<u32> for Color` is gone: it read `0xRRGGBB` and silently dropped
//!   the top byte of anything wider. Use [`Color::from_rgb_u32`] (which
//!   returns `None` for a value wider than 24 bits) or
//!   [`Color::from_rgba_u32`].
//! - [`Scalar::new`] maps `±∞` to `±f32::MAX` instead of keeping it, and
//!   [`Scalar`] is now `Ord`.
//! - Serialized forms are unchanged: every name is now written out
//!   explicitly and pinned by a test.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(feature = "serde")]
#[doc(hidden)]
pub mod as_i32;
pub mod color;
pub mod geometry;
pub mod scalar;

pub use color::Color;
pub use geometry::{
    Alignment, EdgeInsets, LayoutDirection, Margin, Overflow, Point, Rect, Size, SizeMode,
};
pub use scalar::Scalar;
