//! One run of an application on a toolkit of retained views: the queue its
//! callbacks go through, its windows, and the renderer that reconciles each
//! window's tree onto views.
//!
//! What differs between `AppKit` and `UIKit` is behind [`Toolkit`], which a
//! backend implements: making a view for a node, updating and placing it,
//! and opening a window. Everything that decides *when* and *what* is here,
//! so the Apple backends cannot come to differ in it.
//!
//! ```text
//! a callback ─► post(Work) ─► Backend (one piece of work at a time)
//!                               └─► Registry::handle
//!                                     ├─ dispatch to the application
//!                                     ├─ Renderer::render   diff → views
//!                                     │    └─ relayout       frames
//!                                     └─ requests: focus, animation, windows
//! ```

mod accessibility;
mod animation;
mod backend;
mod context;
mod guest;
mod input;
mod inspect;
mod objects;
mod registry;
mod renderer;
mod toolkit;
mod traits;

pub use accessibility::{Exposed, exposed_element};
pub use animation::AnimationState;
pub use backend::{
    Backend, Call, Flow, Running, Work, answer, current, guarded, post, post_later, quit_later,
};
pub use context::HostRef;
pub use guest::Guest;
pub use input::{
    InputState, Pointer, Press, Sample, Scrolled, Stroke, down, draws_text, held_after, press,
    release, takes_text,
};
pub use inspect::{Described, Inspected, Tables};
pub use objects::Objects;
pub use registry::{Registry, WindowRuntime, WindowSpec};
pub use renderer::{Renderer, is_radio, overflow_of, scrolls};
pub use toolkit::{Painted, Slot, Toolkit};
pub use traits::HostTraits;

/// Handles a failure the run goes on without: says what failed and what
/// follows from it.
pub fn best_effort<T, E: std::fmt::Display>(
    result: Result<T, E>,
    operation: &str,
    consequence: &str,
) {
    if let Err(error) = result {
        rustnative_core::log::error(&format!(
            "rustnative: {operation} failed ({error}); {consequence}"
        ));
    }
}
