//! Keeping the framework's own changes to views from coming back as events.
//!
//! A view's listener fires inside the call that changed the view, so while
//! Rust is changing views ([`Muted`]) whatever they report is an echo, and
//! `backend::view_event` drops it. The state is Rust's alone: a flag kept in
//! Java as well had to be reset by a call that could fail, which left every
//! later event of the person's muted, and measuring a node reset it in the
//! middle of a render (L6-F34).

use std::cell::Cell;

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Mutes the views for as long as it lives.
#[derive(Debug)]
pub(crate) struct Muted(());

impl Muted {
    pub(crate) fn new() -> Self {
        DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self(())
    }
}

impl Drop for Muted {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Whether what a view reports now is an echo.
pub(crate) fn muted() -> bool {
    DEPTH.with(Cell::get) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F34: a guard inside a guard (a layout inside a render) unmuted what
    // was left of the outer one, and an error on the way out muted for good.
    #[test]
    fn views_are_heard_again_exactly_when_the_outermost_change_ends() {
        assert!(!muted());
        let render = Muted::new();
        drop(Muted::new());
        assert!(muted(), "the render is not over");
        drop(render);
        assert!(!muted());
        let failed = std::panic::catch_unwind(|| {
            let _render = Muted::new();
            panic!("a render that failed");
        });
        assert!(failed.is_err() && !muted());
    }
}
