//! Types defined in private modules keep the module paths they are public at.

use std::any::TypeId;

/// Each name is one type at the crate root and in the module named.
macro_rules! same_types {
    ($($module:ident: $($name:ident),+;)+) => {
        $($(
            assert_eq!(
                TypeId::of::<rustnative_core::$module::$name>(),
                TypeId::of::<rustnative_core::$name>(),
                concat!(stringify!($module), "::", stringify!($name)),
            );
        )+)+
    };
}

/// U36c moved these to the modules above the ones that read a whole tree.
#[test]
fn a_type_is_the_same_at_the_root_and_in_its_public_module() {
    same_types! {
        accessibility: AccessibilityInfo, AccessibilityRole, AccessibleAction,
            AccessibleActionKind, AccessibleValue, CheckedState, LiveRegion, RelationTarget,
            VirtualElement;
        animation: AnimatedProperty, AnimatedValue, Animation, AnimationId, AnimationOwner,
            Easing, Fill, MotionPreference, ReducedMotion, Repeat, Transition;
        event: AccessibilityInfo, AccessibilityRole, KeyCode, KeyModifiers;
        layout: Alignment, ColumnStyle, Constraints, ContentSize, EdgeInsets, GridPlacement,
            GridStyle, LayoutDirection, LayoutStyle, Overflow, Point, Rect, RowStyle,
            ScrollOffset, Size, SizeMode, Track;
        node: NodeKind;
        virtualization: Axis, ExtentCache, ItemExtent, ScrollAnchor, VirtualListStyle,
            VirtualRange;
        window: WindowPresentation;
    }
}
