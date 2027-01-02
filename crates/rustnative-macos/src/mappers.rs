//! Per-property native mappers (`C24`) on `AppKit` views: the same contract
//! as on the other backends (`rustnative_apple::mappers`).
//!
//! ```no_run
//! # // (Not run: see `Cargo.toml`, `doctest`.)
//! use rustnative_core::NodeKind;
//! use rustnative_macos::{MappedProperty, MapperMode, MapperTarget, register_mapper};
//!
//! // Every button also gets a tooltip, which the portable model does not
//! // declare.
//! register_mapper(
//!     application.ui_thread(),
//!     MapperTarget::Kind(NodeKind::Button),
//!     MappedProperty::Text,
//!     MapperMode::Extend,
//!     |context| context.view.setToolTip(Some(ns_string!("Press me"))),
//! );
//! ```

use objc2_app_kit::NSView;
use rustnative_apple::mappers::{self, MappedProperty, MapperInfo, MapperMode, MapperTarget};
use rustnative_core::{TreeNode, UiThread};

/// What a mapper is given.
pub type MapperContext<'a> = mappers::MapperContext<'a, NSView>;

thread_local! {
    static MAPPERS: mappers::Mappers<NSView> = const { mappers::Mappers::new() };
}

/// Registers `mapper` for `property` on `target`. A later registration for
/// the same target, property, and mode takes the place of an earlier one.
///
/// `ui` is the proof of being on the application's thread
/// (`Application::ui_thread`): a mapper is kept by the thread that registers
/// it, and one registered on any other would never run (`L6-F23`).
///
/// For [`MappedProperty::Accessibility`]: a control of the system speaks
/// through its cell (`NSControl::cell`), and that is what to tell.
pub fn register_mapper(
    _ui: &UiThread,
    target: MapperTarget,
    property: MappedProperty,
    mode: MapperMode,
    mapper: impl Fn(&MapperContext<'_>) + 'static,
) {
    MAPPERS.with(|mappers| mappers.register(target, property, mode, mapper));
}

/// Removes every registered mapper on this thread.
pub fn clear_mappers() {
    MAPPERS.with(mappers::Mappers::clear);
}

/// Every mapper registered on this thread.
#[must_use]
pub fn active_mappers() -> Vec<MapperInfo> {
    MAPPERS.with(mappers::Mappers::active)
}

/// Applies `property` to `view` for `node`, as the mappers for it say.
pub(crate) fn apply(
    view: &NSView,
    node: &TreeNode,
    property: MappedProperty,
    built_in: impl FnOnce(),
) {
    MAPPERS.with(|mappers| mappers.apply(view, node, property, built_in));
}
