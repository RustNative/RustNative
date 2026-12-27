//! A panic that a test puts into the framework's own steps (L6-F3): no
//! application code runs in layout, measuring or painting, so nothing else
//! can make one of them panic. Compiled for this crate's tests only.

use std::cell::Cell;

/// Where the panic goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// A node taken into a layout that has begun.
    Layout,
    /// A label measured.
    Measure,
    /// A node painted.
    Paint,
}

thread_local! {
    static ARMED: Cell<Option<(Step, &'static str)>> = const { Cell::new(None) };
}

/// Has `step` panic on this thread, once, at the node that shows `text`.
pub(crate) fn arm(step: Step, text: &'static str) {
    ARMED.set(Some((step, text)));
}

/// Whether the panic [`arm`] asked for is still to come.
pub(crate) fn is_armed() -> bool {
    ARMED.get().is_some()
}

/// `step` has come to a node that shows `text`.
pub(crate) fn reach(step: Step, text: Option<&str>) {
    if ARMED.get().is_some_and(|armed| (armed.0, Some(armed.1)) == (step, text)) {
        ARMED.set(None);
        panic!("{step:?} panicked");
    }
}
