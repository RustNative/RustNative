//! What assistive technology is told of each view, through the
//! `NSAccessibility` protocol that every view has.
//!
//! A control of the system knows its own role, words, value, and actions. It
//! is told only what the node says beside them. A view that the framework
//! draws knows nothing, and is told all.

use objc2::Message as _;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityButtonRole,
    NSAccessibilityCellRole, NSAccessibilityCheckBoxRole, NSAccessibilityComboBoxRole,
    NSAccessibilityGroupRole, NSAccessibilityImageRole, NSAccessibilityIncrementorRole,
    NSAccessibilityLinkRole, NSAccessibilityListRole, NSAccessibilityMenuItemRole,
    NSAccessibilityMenuRole, NSAccessibilityOutlineRole,
    NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
    NSAccessibilityPriorityLevel, NSAccessibilityProgressIndicatorRole,
    NSAccessibilityRadioButtonRole, NSAccessibilityRole, NSAccessibilityRowRole,
    NSAccessibilityScrollAreaRole, NSAccessibilitySliderRole, NSAccessibilitySplitterRole,
    NSAccessibilityStaticTextRole, NSAccessibilityTabGroupRole, NSAccessibilityTableRole,
    NSAccessibilityTextAreaRole, NSAccessibilityToolbarRole, NSControl, NSView,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use rustnative_apple::runtime::{Exposed, Objects};
use rustnative_core::{
    AccessibilityRole, AccessibleValue, CheckedState, NodeId, NodeKind, TreeNode,
};

use super::AppKit;
use super::controls::HostObject;

/// The system's role for `role`; `None` is no element.
pub(crate) fn native_role(role: AccessibilityRole) -> Option<&'static NSAccessibilityRole> {
    // SAFETY: the framework's constants.
    Some(unsafe {
        match role {
            AccessibilityRole::None => return None,
            AccessibilityRole::Label | AccessibilityRole::Status | AccessibilityRole::Alert => {
                NSAccessibilityStaticTextRole
            }
            AccessibilityRole::Button => NSAccessibilityButtonRole,
            AccessibilityRole::TextInput => NSAccessibilityTextAreaRole,
            AccessibilityRole::CheckBox => NSAccessibilityCheckBoxRole,
            AccessibilityRole::RadioButton | AccessibilityRole::Tab => {
                NSAccessibilityRadioButtonRole
            }
            AccessibilityRole::Slider => NSAccessibilitySliderRole,
            AccessibilityRole::ProgressBar => NSAccessibilityProgressIndicatorRole,
            AccessibilityRole::List => NSAccessibilityListRole,
            AccessibilityRole::TreeItem => NSAccessibilityRowRole,
            AccessibilityRole::TabList => NSAccessibilityTabGroupRole,
            // WebKit gives a heading this role; `AppKit` has no name for it.
            AccessibilityRole::Heading { .. } => objc2_foundation::ns_string!("AXHeading"),
            AccessibilityRole::Image | AccessibilityRole::Canvas => NSAccessibilityImageRole,
            AccessibilityRole::Link => NSAccessibilityLinkRole,
            AccessibilityRole::ScrollView => NSAccessibilityScrollAreaRole,
            AccessibilityRole::Toolbar => NSAccessibilityToolbarRole,
            AccessibilityRole::Menu => NSAccessibilityMenuRole,
            AccessibilityRole::MenuItem => NSAccessibilityMenuItemRole,
            AccessibilityRole::Tree => NSAccessibilityOutlineRole,
            AccessibilityRole::Table => NSAccessibilityTableRole,
            AccessibilityRole::Cell => NSAccessibilityCellRole,
            AccessibilityRole::ComboBox => NSAccessibilityComboBoxRole,
            AccessibilityRole::SpinButton => NSAccessibilityIncrementorRole,
            AccessibilityRole::Separator => NSAccessibilitySplitterRole,
            _ => NSAccessibilityGroupRole,
        }
    })
}

/// What assistive technology speaks to for `view`: itself, or its cell.
pub(crate) fn element_of(view: &NSView) -> Retained<Any> {
    let cell = view.downcast_ref::<NSControl>().and_then(NSControl::cell);
    match cell.filter(|_| !view.isAccessibilityElement()) {
        Some(cell) => ProtocolObject::from_retained(cell),
        None => ProtocolObject::from_retained(view.retain()),
    }
}

/// A view or a cell.
pub(crate) type Any = ProtocolObject<dyn NSAccessibility>;

fn text(text: Option<&str>) -> Option<Retained<NSString>> {
    text.map(NSString::from_str)
}

/// The value of a checked state, as the system's own checkboxes give it.
const fn checked(state: CheckedState) -> i32 {
    match state {
        CheckedState::Unchecked => 0,
        CheckedState::Checked => 1,
        CheckedState::Mixed => 2,
    }
}

/// Gives `view`, which the framework draws, what `next` says of its value.
fn set_value(view: &Any, next: &Exposed) {
    let number = |value: rustnative_core::Scalar| NSNumber::new_f32(value.get());
    let (mut value, mut ends): (Option<Retained<AnyObject>>, _) = (None, None);
    match (&next.checked, &next.value) {
        (Some(state), _) => value = Some(NSNumber::new_i32(checked(*state)).into()),
        (None, Some(AccessibleValue::Text(words))) => {
            value = Some(NSString::from_str(words).into());
        }
        (None, Some(AccessibleValue::Range { min, max, current, .. })) => {
            value = Some(number(*current).into());
            ends = Some((number(*min), number(*max)));
        }
        _ => {}
    }
    let (min, max) = ends.unzip();
    // SAFETY: a value is a string or a number, as the roles that have one
    // ask for.
    unsafe {
        view.setAccessibilityValue(value.as_deref());
        view.setAccessibilityMinValue(min.as_deref().map(AsRef::as_ref));
        view.setAccessibilityMaxValue(max.as_deref().map(AsRef::as_ref));
    }
}

/// The views of `nodes`, for a relation.
fn views(nodes: &[NodeId], objects: &Objects<AppKit>) -> Option<Retained<NSArray>> {
    let views: Vec<Retained<AnyObject>> = nodes
        .iter()
        .filter_map(|node| objects.get(*node))
        .map(|object| element_of(&object.part.speaker()).into())
        .collect();
    (!views.is_empty()).then(|| NSArray::from_retained_slice(&views))
}

/// Tells of `object` what `next` says.
pub(crate) fn expose(
    object: &HostObject,
    node: &TreeNode,
    next: &Exposed,
    objects: &Objects<AppKit>,
) {
    let view = element_of(&object.part.speaker());
    let drawn = object.part.content().is_some() || node.kind == NodeKind::Surface;
    let role = node.accessibility.role();
    if drawn {
        let native = native_role(role);
        // A group without a name is only a place where others are.
        let element = native.is_some()
            && (role != AccessibilityRole::Group || next.name.is_some() || next.value.is_some());
        view.setAccessibilityElement(element);
        view.setAccessibilityRole(native);
        set_value(&view, next);
        view.setAccessibilitySelected(next.selected == Some(true));
    } else if role != node_role(node) {
        // The node says that it is something else than what its control is.
        view.setAccessibilityRole(native_role(role));
        view.setAccessibilityElement(native_role(role).is_some());
    }
    // A control whose words are its name says them itself.
    let own = node.text.as_deref().or_else(|| own_words(node));
    let name = next.name.as_deref().filter(|name| drawn || Some(*name) != own);
    view.setAccessibilityLabel(text(name).as_deref());
    view.setAccessibilityHelp(text(next.description.as_deref()).as_deref());
    view.setAccessibilityIdentifier(text(next.automation_id.as_deref()).as_deref());
    view.setAccessibilityRequired(next.required);
    if let Some(expanded) = next.expanded {
        view.setAccessibilityExpanded(expanded);
    }
    if let Some(level) = next.level {
        view.setAccessibilityDisclosureLevel(isize::try_from(level).unwrap_or(0));
    }
    if let Some((place, _)) = next.position {
        view.setAccessibilityIndex(isize::try_from(place).map_or(0, |place| place - 1));
    }
    // SAFETY: the array has accessible objects, which views are.
    unsafe {
        view.setAccessibilityLinkedUIElements(views(&next.controls, objects).as_deref());
    }
}

/// The role that the system's control for `node` has by itself.
fn node_role(node: &TreeNode) -> AccessibilityRole {
    match (node.kind, &node.control) {
        (NodeKind::Label, _) => AccessibilityRole::Label,
        (NodeKind::Button, _) => AccessibilityRole::Button,
        (NodeKind::TextInput, _) => AccessibilityRole::TextInput,
        (NodeKind::TabBar, _) => AccessibilityRole::TabList,
        (_, Some(control)) => control.role(),
        _ => AccessibilityRole::Group,
    }
}

/// The words a control shows that are its name.
fn own_words(node: &TreeNode) -> Option<&str> {
    use rustnative_core::Control;
    match node.control.as_ref()? {
        Control::Checkbox { label, .. } | Control::Radio { label, .. } => Some(label),
        Control::Link { text } => Some(text),
        _ => None,
    }
}

/// Has assistive technology say `words` of `object`.
pub(crate) fn announce(object: &HostObject, words: &str, assertive: bool) {
    let priority = if assertive {
        NSAccessibilityPriorityLevel::High
    } else {
        NSAccessibilityPriorityLevel::Medium
    };
    let view = object.view();
    // Said of the window: what speaks may be in no view that shows.
    let Some(window) = view.window() else { return };
    // SAFETY: the keys are the framework's constants, and each value is of
    // the class that its key's documentation names.
    unsafe {
        let words = NSString::from_str(words);
        let priority = NSNumber::new_isize(priority.0);
        let about: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(
            &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
            &[words.as_ref(), priority.as_ref()],
        );
        NSAccessibilityPostNotificationWithUserInfo(
            &window,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&about),
        );
    }
}
