//! What assistive technology is told of each view, through the
//! `NSAccessibility` protocol that every view has.
//!
//! A control of the system knows its own role, words, value, and actions. It
//! is told only what the node says beside them. A view that the framework
//! draws knows nothing, and is told all.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{Message as _, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityButtonRole,
    NSAccessibilityCellRole, NSAccessibilityCheckBoxRole, NSAccessibilityComboBoxRole,
    NSAccessibilityDialogSubrole, NSAccessibilityGroupRole, NSAccessibilityImageRole,
    NSAccessibilityIncrementorRole, NSAccessibilityLinkRole, NSAccessibilityListRole,
    NSAccessibilityMenuItemRole, NSAccessibilityMenuRole, NSAccessibilityOutlineRole,
    NSAccessibilityOutlineRowSubrole, NSAccessibilityPostNotification,
    NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
    NSAccessibilityPriorityLevel, NSAccessibilityProgressIndicatorRole,
    NSAccessibilityRadioButtonRole, NSAccessibilityRole, NSAccessibilityRowRole,
    NSAccessibilityScrollAreaRole, NSAccessibilitySliderRole, NSAccessibilitySplitterRole,
    NSAccessibilityStaticTextRole, NSAccessibilitySwitchSubrole, NSAccessibilityTabButtonSubrole,
    NSAccessibilityTabGroupRole, NSAccessibilityTableRole, NSAccessibilityTextAreaRole,
    NSAccessibilityToolbarRole, NSAccessibilityValueChangedNotification, NSControl, NSView,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use rustnative_apple::runtime::{Exposed, Objects, exposed_element};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleValue, CheckedState, NodeId, NodeKind, TreeNode,
};

use super::AppKit;
use super::controls::HostObject;
use super::elements::{Acts, RnElement};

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

/// What the system's control for a node was told that it does not say by
/// itself. None of it can be taken back: a control of which it no longer
/// holds is replaced.
#[allow(clippy::struct_excessive_bools, reason = "independent facts, not a state machine")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Told {
    role: bool,
    expanded: bool,
    selected: bool,
    level: bool,
    position: bool,
}

impl Told {
    fn of(node: &TreeNode) -> Self {
        let info = &node.accessibility;
        Self {
            role: info.role() != node_role(node),
            expanded: info.expanded_state().is_some(),
            selected: info.selected_state().is_some(),
            level: info.stated_level().is_some(),
            position: info.position().is_some(),
        }
    }

    /// Whether some of it is not so of `node`.
    pub(crate) fn is_gone(self, node: &TreeNode) -> bool {
        let now = Self::of(node);
        (self.role && !now.role)
            || (self.expanded && !now.expanded)
            || (self.selected && !now.selected)
            || (self.level && !now.level)
            || (self.position && !now.position)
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

/// Gives `view` what `next` says of its value, as a `role` has one.
fn set_value(view: &Any, role: AccessibilityRole, next: &Exposed) {
    let number = |value: rustnative_core::Scalar| NSNumber::new_f32(value.get());
    let (mut value, mut ends): (Option<Retained<AnyObject>>, _) = (None, None);
    match (&next.checked, &next.value, role) {
        (Some(state), ..) => value = Some(NSNumber::new_i32(checked(*state)).into()),
        // The system's tabs are radio buttons, and say so by their value.
        (None, _, AccessibilityRole::Tab | AccessibilityRole::RadioButton) => {
            value = next.selected.map(|on| NSNumber::new_i32(i32::from(on)).into());
        }
        (None, Some(AccessibleValue::Text(words)), _) => {
            value = Some(NSString::from_str(words).into());
        }
        (None, Some(AccessibleValue::Range { min, max, current, .. }), _) => {
            value = Some(number(*current).into());
            ends = Some((number(*min), number(*max)));
        }
        // A heading's value is its level, as on a page.
        (.., AccessibilityRole::Heading { level }) => {
            value = Some(NSNumber::new_u8(level).into());
        }
        // Words alone are what they say.
        (.., AccessibilityRole::Label | AccessibilityRole::Status | AccessibilityRole::Alert) => {
            value = text(next.name.as_deref()).map(Into::into);
        }
        _ => {}
    }
    let (min, max) = ends.unzip();
    let same = match (view.accessibilityValue(), &value) {
        // SAFETY: every object can be compared with every other.
        (Some(before), Some(value)) => unsafe { msg_send![&*before, isEqual: &**value] },
        (None, None) => true,
        _ => false,
    };
    // SAFETY: a value is a string or a number, as the roles that have one
    // ask for.
    unsafe {
        view.setAccessibilityValue(value.as_deref());
        view.setAccessibilityMinValue(min.as_deref().map(AsRef::as_ref));
        view.setAccessibilityMaxValue(max.as_deref().map(AsRef::as_ref));
        if !same {
            NSAccessibilityPostNotification(view.as_ref(), NSAccessibilityValueChangedNotification);
        }
    }
}

/// Says that `view` is a `role`, with the value that one has.
fn set_role(view: &Any, role: AccessibilityRole, next: &Exposed) {
    view.setAccessibilityRole(native_role(role));
    // SAFETY: the framework's constants.
    view.setAccessibilitySubrole(unsafe {
        match role {
            AccessibilityRole::Tab => Some(NSAccessibilityTabButtonSubrole),
            AccessibilityRole::TreeItem => Some(NSAccessibilityOutlineRowSubrole),
            AccessibilityRole::Dialog => Some(NSAccessibilityDialogSubrole),
            _ => None,
        }
    });
    set_value(view, role, next);
}

/// Gives `view`, which the framework draws, its role and its state.
fn set_drawn(view: &Any, role: AccessibilityRole, next: &Exposed) {
    set_role(view, role, next);
    view.setAccessibilityEnabled(!next.disabled);
}

/// What `next` says beside role, name, and value.
fn set_rest(view: &Any, next: &Exposed) {
    view.setAccessibilityHelp(text(next.description.as_deref()).as_deref());
    view.setAccessibilityIdentifier(text(next.automation_id.as_deref()).as_deref());
    view.setAccessibilityRequired(next.required);
    if let Some(selected) = next.selected {
        view.setAccessibilitySelected(selected);
    }
    if let Some(expanded) = next.expanded {
        view.setAccessibilityExpanded(expanded);
    }
    if let Some(level) = next.level {
        view.setAccessibilityDisclosureLevel(isize::try_from(level).unwrap_or(0));
    }
    if let Some((place, _)) = next.position {
        view.setAccessibilityIndex(isize::try_from(place).map_or(0, |place| place - 1));
    }
}

/// Says of `element`, which no view realizes, what `info` says.
pub(crate) fn describe(element: &RnElement, info: &AccessibilityInfo, disabled: bool) {
    let view: &Any = ProtocolObject::from_ref(element);
    let next = exposed_element(info, disabled);
    set_drawn(view, info.role(), &next);
    view.setAccessibilityLabel(text(next.name.as_deref()).as_deref());
    set_rest(view, &next);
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
        // A group without a name is only a place where others are.
        let element = native_role(role).is_some()
            && (role != AccessibilityRole::Group || next.name.is_some() || next.value.is_some());
        view.setAccessibilityElement(element);
        // An image would have nothing in it.
        let holds = role == AccessibilityRole::Canvas && !node.accessibility.elements().is_empty();
        set_drawn(&view, if holds { AccessibilityRole::Group } else { role }, next);
        if let Some(content) = object.part.content() {
            let acts = Acts::of(&node.accessibility, node.disabled);
            content.accessible_acts().replace(acts);
        }
    } else if role != node_role(node) {
        // The node says that it is something else than what its control is.
        set_role(&view, role, next);
        view.setAccessibilityElement(native_role(role).is_some());
    } else if node.kind == NodeKind::Button {
        // One that stays pressed has a value, which the control knows not of.
        set_value(&view, role, next);
    } else if matches!(node.control, Some(rustnative_core::Control::Toggle { .. })) {
        // SAFETY: the framework's constants.
        unsafe {
            // It says by itself that it is a button.
            view.setAccessibilityRole(Some(NSAccessibilityCheckBoxRole));
            view.setAccessibilitySubrole(Some(NSAccessibilitySwitchSubrole));
        }
    }
    if !drawn {
        object.note_told(Told::of(node));
    }
    // A control whose words are its name says them itself.
    let own = if node.control.is_some() { own_words(node) } else { node.text.as_deref() };
    let name = next.name.as_deref().filter(|name| drawn || Some(*name) != own);
    view.setAccessibilityLabel(text(name).as_deref());
    set_rest(&view, next);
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
