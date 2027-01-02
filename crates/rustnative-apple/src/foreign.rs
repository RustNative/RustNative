//! Views that the framework did not write, as leaves of the tree (embedding
//! outward, `PLAN.md` Milestone 40): made by the application's factory, then
//! measured, laid out, clipped, and let go of by the framework's own rules.
//! Such a view says of itself what assistive technology reads.
//!
//! Nobody states who owns one: an object of the system counts who keeps it,
//! so one that the application keeps outlives its node.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use rustnative_core::Size;

/// Why there is no view for a foreign node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoView {
    reason: &'static str,
}

impl NoView {
    /// None, for `reason`.
    #[must_use]
    pub const fn because(reason: &'static str) -> Self {
        Self { reason }
    }

    /// The reason, in words.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        self.reason
    }
}

impl std::fmt::Display for NoView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason)
    }
}

impl std::error::Error for NoView {}

type Create<V> = Rc<dyn Fn(MainThreadMarker) -> Option<Retained<V>>>;

struct Factory<V> {
    preferred: Size,
    create: Create<V>,
}

/// The factories of one thread, by the kind of foreign node.
pub struct Factories<V> {
    by_kind: RefCell<HashMap<String, Factory<V>>>,
}

impl<V> std::fmt::Debug for Factories<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.by_kind.borrow().keys()).finish()
    }
}

impl<V> Default for Factories<V> {
    fn default() -> Self {
        Self { by_kind: RefCell::default() }
    }
}

impl<V> Factories<V> {
    /// Has `create` make the view of every node of `kind`, whose natural size
    /// is `preferred`.
    pub fn register(
        &self,
        kind: String,
        preferred: Size,
        create: impl Fn(MainThreadMarker) -> Option<Retained<V>> + 'static,
    ) {
        let factory = Factory { preferred, create: Rc::new(create) };
        self.by_kind.borrow_mut().insert(kind, factory);
    }

    /// The natural size of `kind`, if it is registered.
    #[must_use]
    pub fn preferred(&self, kind: &str) -> Option<Size> {
        self.by_kind.borrow().get(kind).map(|factory| factory.preferred)
    }

    /// Makes a view of `kind`; `None` if it is not registered.
    ///
    /// # Errors
    ///
    /// The factory made none.
    #[must_use]
    pub fn create(
        &self,
        kind: &str,
        main: MainThreadMarker,
    ) -> Option<Result<Retained<V>, NoView>> {
        // Out of the registry first: a factory may register another.
        let create = Rc::clone(&self.by_kind.borrow().get(kind)?.create);
        Some(create(main).ok_or(NoView::because("its factory made no view")))
    }
}
