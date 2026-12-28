//! The portable accessibility model: what a node *is* to assistive
//! technology, independent of any platform's accessibility API.
//!
//! # What this covers
//!
//! Every requirement `PLAN.md`'s Milestone 26 lists, as data a backend
//! projects onto its platform's accessibility system (UI Automation on
//! Windows, `NSAccessibility`, `AccessibilityNodeInfo`, ARIA, AT-SPI):
//!
//! | Requirement | Here |
//! |---|---|
//! | roles | [`AccessibilityRole`] |
//! | names, descriptions | [`AccessibilityInfo::name`], [`AccessibilityInfo::description`] |
//! | value/state | [`AccessibleValue`], [`CheckedState`] and the other state setters |
//! | actions | [`AccessibleActionKind`] (declared) and [`AccessibleAction`] (invoked) |
//! | ranges | [`AccessibleValue::Range`] |
//! | relationships | [`AccessibilityInfo::labelled_by`] and friends |
//! | focus | [`AccessibilityInfo::focusable`] |
//! | place in a tree | [`AccessibilityInfo::level`], [`AccessibilityInfo::position_in_set`] |
//! | virtualized children | [`AccessibilityInfo::position_in_set`], [`VirtualElement`] |
//!
//! plus live regions ([`LiveRegion`], spoken by the rule of
//! [`LiveAnnouncements`]) and stable automation ids.
//!
//! # Virtual elements
//!
//! A node realized as a single native object can still present several
//! semantic elements: a custom-drawn chart's bars, a canvas' hit regions, a
//! custom tab strip. [`VirtualElement`]s describe those — each with its own
//! role, name, value, actions, and bounds relative to the node — without
//! turning them into native objects. A backend exposes them as child
//! elements of the node (UI Automation fragments on Windows); an action an
//! assistive technology invokes on one arrives as
//! [`crate::Event::AccessibilityAction`] with its element id.
//!
//! # Relationship keys
//!
//! Relationship targets are written as the same component-local keys nodes
//! are, and the component runtime scopes them exactly as it scopes node
//! keys (see `crate::identity`), so `labelled_by("title")` inside a reusable
//! component refers to *that* component's `"title"`. A field in a child
//! component is labelled by its parent's node through a [`RelationTarget`]
//! the parent makes ([`crate::ComponentContext::relation_target`]) and hands
//! down in the child's props. It serializes, so the props of an island (a
//! component the browser runs) can hold one, for a node of the page that is
//! in no island. A target that does not resolve to a node in
//! the current tree is ignored, not an error: relationships are advisory
//! metadata.

mod live;
mod tree;

pub use live::{Announcement, LiveAnnouncements};
pub use tree::{AccessibilityTree, AccessibleNode, Relation};

pub use crate::semantics::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, AccessibleValue,
    CheckedState, LiveRegion, RelationTarget, VirtualElement,
};
