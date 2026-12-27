//! The portable accessibility model on GTK's accessibility API, which GTK
//! carries to AT-SPI2 itself.
//!
//! | Portable | GTK (`GtkAccessible`) | AT-SPI2 |
//! |---|---|---|
//! | role | `accessible-role` (fixed at construction) | `GetRole` |
//! | name, description | `LABEL`, `DESCRIPTION` properties | `Name`, `Description` |
//! | range value | `VALUE_MIN`/`MAX`/`NOW` | `Value` interface |
//! | text value | `VALUE_TEXT` | `Value.Text` |
//! | checked, expanded, selected, busy | states | `GetState` |
//! | read-only, required, heading level, position in set | properties | attributes and states |
//! | labelled-by, described-by, controls | relations | `GetRelationSet` |
//! | automation id | the widget's buildable id | `AccessibleId` |
//! | live region | `gtk_accessible_announce`, as [`LiveAnnouncements`] says | an `Announcement` event |
//! | Invoke on a custom element | the container's activate signal | `Action` "activate" |
//!
//! Driven by the portable `AccessibilityTree` after every render, and only
//! for what changed since the last one.

use std::collections::{HashMap, HashSet};

use gtk::AccessibleRole as Gtk;
use gtk::prelude::*;
use gtk::{accessible, glib};
use rustnative_core::{
    AccessibilityRole, AccessibilityTree, AccessibleAction, AccessibleValue, CheckedState, Clock,
    Event, LiveAnnouncements, LiveRegion, NodeId, NodeKind, Relation, Scalar, SystemClock,
    TreeDiff, TreeNode, TreeSnapshot, WindowId,
};

use super::backend::{Work, post};
use super::rendering::{HostObject, NativeRegistry};
use super::timer::Timer;
use super::virtual_accessible::{Element, Elements, RnVirtual};

/// The GTK role for a portable role.
pub(crate) const fn gtk_role(role: AccessibilityRole) -> Gtk {
    match role {
        AccessibilityRole::Label => Gtk::Label,
        AccessibilityRole::Button => Gtk::Button,
        AccessibilityRole::TextInput => Gtk::TextBox,
        AccessibilityRole::CheckBox => Gtk::Checkbox,
        AccessibilityRole::RadioButton => Gtk::Radio,
        AccessibilityRole::Slider => Gtk::Slider,
        AccessibilityRole::ProgressBar => Gtk::ProgressBar,
        AccessibilityRole::List => Gtk::List,
        AccessibilityRole::ListItem => Gtk::ListItem,
        AccessibilityRole::TabList => Gtk::TabList,
        AccessibilityRole::Tab => Gtk::Tab,
        AccessibilityRole::TabPanel => Gtk::TabPanel,
        AccessibilityRole::Heading { .. } => Gtk::Heading,
        AccessibilityRole::Image => Gtk::Img,
        AccessibilityRole::Link => Gtk::Link,
        AccessibilityRole::Dialog => Gtk::Dialog,
        // A custom-drawn surface is a group of its virtual elements; AT-SPI
        // has no role GTK exposes for "canvas".
        AccessibilityRole::Group | AccessibilityRole::Canvas | AccessibilityRole::ScrollView => {
            Gtk::Group
        }
        AccessibilityRole::Toolbar => Gtk::Toolbar,
        AccessibilityRole::Menu => Gtk::Menu,
        AccessibilityRole::MenuItem => Gtk::MenuItem,
        AccessibilityRole::Tree => Gtk::Tree,
        AccessibilityRole::TreeItem => Gtk::TreeItem,
        AccessibilityRole::Table => Gtk::Table,
        AccessibilityRole::Cell => Gtk::Cell,
        AccessibilityRole::Status => Gtk::Status,
        AccessibilityRole::ComboBox => Gtk::ComboBox,
        AccessibilityRole::SpinButton => Gtk::SpinButton,
        AccessibilityRole::Separator => Gtk::Separator,
        AccessibilityRole::Alert => Gtk::Alert,
        // A structural node, and any role a later core adds that this
        // backend has not mapped yet: exposed as a generic element, which
        // AT-SPI clients flatten.
        _ => Gtk::Generic,
    }
}

/// The role a node's widget is constructed with. GTK fixes a widget's
/// accessible role at construction, so this is also what decides whether
/// an updated node needs a new widget.
pub(crate) fn construct_role(node: &TreeNode) -> Gtk {
    let declared = node.accessibility.role();
    match node.kind {
        // The widget's own role unless the node declares another one (a
        // label that is a heading, a button that is a tab).
        NodeKind::Label if declared == AccessibilityRole::None => Gtk::Label,
        NodeKind::Button if declared == AccessibilityRole::None => Gtk::Button,
        NodeKind::TextInput if declared == AccessibilityRole::None => Gtk::TextBox,
        NodeKind::TabBar => Gtk::TabList,
        _ => gtk_role(declared),
    }
}

/// The widget whose accessible represents `object`'s node: the control
/// itself where a node is realized as a small composite (a toggle's switch,
/// a multi-line field's text view).
pub(crate) fn accessible_of(object: &HostObject) -> gtk::Widget {
    if object.kind == NodeKind::Control {
        if let Some(switch) =
            object.widget.first_child().filter(glib::object::ObjectExt::is::<gtk::Switch>)
        {
            return switch;
        }
        if let Some(view) =
            object.widget.downcast_ref::<gtk::ScrolledWindow>().and_then(gtk::ScrolledWindow::child)
        {
            return view;
        }
    }
    object.widget.clone()
}

/// What was last applied to one node, to apply only what changes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Applied {
    name: Option<String>,
    description: Option<String>,
    value: Option<AccessibleValue>,
    checked: Option<CheckedState>,
    expanded: Option<bool>,
    selected: Option<bool>,
    busy: bool,
    read_only: bool,
    required: bool,
    level: Option<u8>,
    position: Option<(u32, u32)>,
    labelled_by: Vec<NodeId>,
    described_by: Vec<NodeId>,
    controls: Vec<NodeId>,
    automation_id: Option<String>,
}

/// The accessibility state of one window.
#[derive(Debug, Default)]
pub(crate) struct AccessibilityBridge {
    applied: HashMap<NodeId, Applied>,
    /// Each node's virtual elements, each with what was applied to it.
    elements: HashMap<NodeId, Elements>,
    /// The widget each node's properties were applied to: a replaced widget
    /// starts from nothing.
    widgets: HashMap<NodeId, gtk::Widget>,
    /// The accessible projection of the realized tree, kept up to date
    /// from each diff (L3-F30).
    tree: AccessibilityTree,
    /// The nodes re-read every commit (see `AccessibilityTree::touched`).
    watched: HashSet<NodeId>,
    /// The live regions, and which of them wait to be announced.
    live: LiveAnnouncements,
    /// Set while one waits ([`Work::Announce`]).
    announce: Timer,
}

impl AccessibilityBridge {
    /// Projects `snapshot`, which `diff` just brought to its current
    /// state, onto the realized widgets: the nodes `diff` touched (with
    /// the subtrees of updated and moved ones, whose exposure can follow
    /// theirs) and the nodes related to another, whose name can follow
    /// that node's (L3-F30).
    pub(crate) fn commit(
        &mut self,
        snapshot: &TreeSnapshot,
        diff: &TreeDiff,
        registry: &NativeRegistry,
        window: WindowId,
    ) {
        let candidates = AccessibilityTree::touched(snapshot, diff, &mut self.watched, |id| {
            self.applied.remove(&id);
            self.widgets.remove(&id);
            self.elements.remove(&id);
        });
        self.tree.update(snapshot, diff);
        let tree = std::mem::take(&mut self.tree);
        for node in candidates.iter().filter_map(|id| snapshot.get(*id)) {
            let Some(object) = registry.get(node.id) else { continue };
            if node.foreign.is_some() {
                // A foreign widget's accessibility is its own.
                continue;
            }
            let Some(exposed) = tree.node(node.id) else { continue };
            let info = &exposed.info;
            let resolve = |relation| tree.resolve(node.id, relation);
            let next = Applied {
                name: tree.name_of(node.id),
                description: info.description_hint().map(str::to_owned),
                value: info.value().cloned(),
                checked: info.checked_state(),
                expanded: info.expanded_state(),
                selected: info.selected_state(),
                busy: info.is_busy(),
                read_only: info.is_read_only(),
                required: info.is_required(),
                level: match info.role() {
                    AccessibilityRole::Heading { level } => Some(level),
                    _ => None,
                },
                position: info.position(),
                labelled_by: resolve(Relation::LabelledBy),
                described_by: resolve(Relation::DescribedBy),
                controls: resolve(Relation::Controls),
                automation_id: info.automation_id_hint().map(str::to_owned),
            };
            let target = accessible_of(object);
            let fresh = self.widgets.get(&node.id) != Some(&target);
            let previous = if fresh { None } else { self.applied.get(&node.id) };
            if previous == Some(&next) {
                continue;
            }
            crate::mappers::apply(
                &object.widget,
                node,
                crate::mappers::MappedProperty::Accessibility,
                || apply(target.upcast_ref(), previous, &next, registry),
            );
            self.widgets.insert(node.id, target);
            self.applied.insert(node.id, next);
        }
        self.live.commit(&tree, snapshot, &candidates);
        self.tree = tree;
        for node in candidates.iter().filter_map(|id| snapshot.get(*id)) {
            if let Some(object) = registry.get(node.id) {
                self.sync_elements(node, object, registry, window);
            }
        }
        self.announce(window);
    }

    /// Whether a live region waits, and the timer is set for it.
    #[cfg(test)]
    pub(crate) fn announcement_waits(&self) -> bool {
        self.announce.is_set()
    }

    /// Announces the live regions whose turn it is, and sets the timer for
    /// the next one that waits.
    pub(crate) fn announce(&mut self, window: WindowId) {
        let now = SystemClock.now();
        for said in self.live.take_due(now) {
            let target: Option<&gtk::Accessible> = match said.element {
                None => self.widgets.get(&said.node).map(Cast::upcast_ref),
                Some(id) => {
                    let elements = self.elements.get(&said.node).map(|elements| &elements.items);
                    let element = elements.into_iter().flatten().find(|item| item.id == id);
                    element.map(|item| item.accessible.upcast_ref())
                }
            };
            let Some(target) = target else { continue };
            let priority = if said.live == LiveRegion::Assertive {
                gtk::AccessibleAnnouncementPriority::High
            } else {
                gtk::AccessibleAnnouncementPriority::Medium
            };
            target.announce(&said.text, priority);
        }
        if let Some(due) = self.live.next_deadline() {
            let wait = due.saturating_sub(now).max(std::time::Duration::from_millis(1));
            self.announce.set(wait, move || post(Work::Announce(window)));
        } else {
            self.announce.stop();
        }
    }

    /// Creates, updates, and removes `node`'s virtual elements.
    fn sync_elements(
        &mut self,
        node: &TreeNode,
        object: &HostObject,
        registry: &NativeRegistry,
        window: WindowId,
    ) {
        let Some(host) = object.content.clone() else { return };
        let declared = node.accessibility.elements();
        if declared.is_empty() {
            if self.elements.remove(&node.id).is_some() {
                host.set_virtual_children(Vec::new());
            }
            return;
        }
        let previous = self.elements.remove(&node.id).unwrap_or_default();
        let host_widget: gtk::Widget = host.clone().upcast();
        let mut items = Vec::new();
        // Searched for one by one, each would walk all that there were.
        let mut kept: HashMap<NodeId, Vec<&Element>> = HashMap::new();
        for item in &previous.items {
            kept.entry(item.id).or_default().push(item);
        }
        for element in declared {
            let role = gtk_role(element.info().role());
            let existing = kept.get(&element.id()).into_iter().flatten().copied().find(|item| {
                rustnative_core::perf::visit(1);
                item.accessible.role() == role && item.accessible.is_in(&host_widget)
            });
            let accessible = existing.map(|item| item.accessible.clone());
            let accessible = accessible.unwrap_or_else(|| {
                let created = RnVirtual::new(&host_widget, role, element.bounds(), window);
                let (target, id) = (node.id, element.id());
                created.on_value_requested(move |value| {
                    crate::gtk::backend::guarded(
                        "virtual element set value",
                        Some(window),
                        || (),
                        || {
                            #[allow(
                                clippy::cast_possible_truncation,
                                reason = "an accessible range value"
                            )]
                            let value = Scalar::new(value as f32);
                            post(Work::Event(
                                window,
                                Event::AccessibilityAction {
                                    target,
                                    element: Some(id),
                                    action: AccessibleAction::SetRangeValue(value),
                                },
                            ));
                        },
                    );
                });
                created
            });
            accessible.set_bounds(element.bounds());
            let info = element.info();
            let next = Applied {
                name: info.name_hint().map(str::to_owned),
                description: info.description_hint().map(str::to_owned),
                value: info.value().cloned(),
                checked: info.checked_state(),
                expanded: info.expanded_state(),
                selected: info.selected_state(),
                busy: info.is_busy(),
                read_only: info.is_read_only(),
                required: info.is_required(),
                level: None,
                position: info.position(),
                labelled_by: Vec::new(),
                described_by: Vec::new(),
                controls: Vec::new(),
                automation_id: None,
            };
            let before = existing.map(|item| &item.applied);
            if before != Some(&next) {
                apply(accessible.upcast_ref(), before, &next, registry);
            }
            items.push(Element { id: element.id(), accessible, applied: next });
        }
        let elements = Elements { items };
        elements.link(&host);
        self.elements.insert(node.id, elements);
    }
}

/// Applies what differs between `previous` and `next` to `widget`. What
/// `next` no longer says is taken back, so the widget reads as if it had
/// never been said (its own label names it again, say): each part is
/// either set or reset (L6-F43).
fn apply(
    widget: &gtk::Accessible,
    previous: Option<&Applied>,
    next: &Applied,
    registry: &NativeRegistry,
) {
    use gtk::AccessibleProperty as Kind;

    let changed = |differs: &dyn Fn(&Applied) -> bool| previous.is_none_or(differs);
    // Nothing was said about a widget seen for the first time, so there is
    // nothing to take back from it.
    let reset = |kinds: &[Kind]| {
        if previous.is_some() {
            for kind in kinds {
                widget.reset_property(*kind);
            }
        }
    };
    let mut properties: Vec<accessible::Property<'_>> = Vec::new();
    if changed(&|previous| previous.name != next.name) {
        match &next.name {
            Some(name) => properties.push(accessible::Property::Label(name)),
            None => reset(&[Kind::Label]),
        }
    }
    if changed(&|previous| previous.description != next.description) {
        match &next.description {
            Some(description) => properties.push(accessible::Property::Description(description)),
            None => reset(&[Kind::Description]),
        }
    }
    if changed(&|previous| previous.value != next.value) {
        let range = matches!(next.value, Some(AccessibleValue::Range { .. }));
        if !range {
            reset(&[Kind::ValueMin, Kind::ValueMax, Kind::ValueNow]);
        }
        if !matches!(next.value, Some(AccessibleValue::Text(_))) {
            reset(&[Kind::ValueText]);
        }
        match &next.value {
            Some(AccessibleValue::Range { min, max, current, .. }) => {
                properties.push(accessible::Property::ValueMin(f64::from(min.get())));
                properties.push(accessible::Property::ValueMax(f64::from(max.get())));
                properties.push(accessible::Property::ValueNow(f64::from(current.get())));
            }
            Some(AccessibleValue::Text(text)) => {
                properties.push(accessible::Property::ValueText(text));
            }
            None => {}
        }
    }
    if changed(&|previous| previous.read_only != next.read_only) {
        properties.push(accessible::Property::ReadOnly(next.read_only));
    }
    if changed(&|previous| previous.required != next.required) {
        properties.push(accessible::Property::Required(next.required));
    }
    if changed(&|previous| previous.level != next.level) {
        match next.level {
            Some(level) => properties.push(accessible::Property::Level(i32::from(level))),
            None => reset(&[Kind::Level]),
        }
    }
    if !properties.is_empty() {
        widget.update_property(&properties);
    }

    let mut states: Vec<accessible::State> = Vec::new();
    if changed(&|previous| previous.checked != next.checked) {
        match next.checked {
            Some(checked) => states.push(accessible::State::Checked(match checked {
                CheckedState::Checked => gtk::AccessibleTristate::True,
                CheckedState::Unchecked => gtk::AccessibleTristate::False,
                CheckedState::Mixed => gtk::AccessibleTristate::Mixed,
            })),
            None if previous.is_some() => widget.reset_state(gtk::AccessibleState::Checked),
            None => {}
        }
    }
    if changed(&|previous| previous.expanded != next.expanded) {
        states.push(accessible::State::Expanded(next.expanded));
    }
    if changed(&|previous| previous.selected != next.selected) {
        states.push(accessible::State::Selected(next.selected));
    }
    if changed(&|previous| previous.busy != next.busy) {
        states.push(accessible::State::Busy(next.busy));
    }
    if !states.is_empty() {
        widget.update_state(&states);
    }

    let widgets_of = |ids: &[NodeId]| -> Vec<gtk::Widget> {
        ids.iter().filter_map(|id| registry.get(*id)).map(accessible_of).collect()
    };
    if changed(&|previous| previous.labelled_by != next.labelled_by) {
        relation(widget, gtk::AccessibleRelation::LabelledBy, &widgets_of(&next.labelled_by));
    }
    if changed(&|previous| previous.described_by != next.described_by) {
        relation(widget, gtk::AccessibleRelation::DescribedBy, &widgets_of(&next.described_by));
    }
    if changed(&|previous| previous.controls != next.controls) {
        relation(widget, gtk::AccessibleRelation::Controls, &widgets_of(&next.controls));
    }
    if changed(&|previous| previous.position != next.position) {
        if let Some((index, size)) = next.position {
            widget.update_relation(&[
                accessible::Relation::PosInSet(i32::try_from(index).unwrap_or(i32::MAX)),
                accessible::Relation::SetSize(i32::try_from(size).unwrap_or(i32::MAX)),
            ]);
        } else if previous.is_some() {
            widget.reset_relation(gtk::AccessibleRelation::PosInSet);
            widget.reset_relation(gtk::AccessibleRelation::SetSize);
        }
    }
    if changed(&|previous| previous.automation_id != next.automation_id) {
        if let Some(widget) = widget.downcast_ref::<gtk::Widget>() {
            if next.automation_id.is_some() || previous.is_some() {
                set_automation_id(widget, next.automation_id.as_deref());
            }
        }
    }
}

/// Sets (or, with no targets, clears) one relation.
fn relation(widget: &gtk::Accessible, kind: gtk::AccessibleRelation, targets: &[gtk::Widget]) {
    if targets.is_empty() {
        widget.reset_relation(kind);
        return;
    }
    let accessibles: Vec<&gtk::Accessible> =
        targets.iter().map(glib::object::Cast::upcast_ref).collect();
    widget.update_relation(&[match kind {
        gtk::AccessibleRelation::LabelledBy => accessible::Relation::LabelledBy(&accessibles),
        gtk::AccessibleRelation::DescribedBy => accessible::Relation::DescribedBy(&accessibles),
        _ => accessible::Relation::Controls(&accessibles),
    }]);
}

/// The automation id, as the buildable id GTK reports to AT-SPI as
/// `AccessibleId` — what a `GtkBuilder` file's `id` sets, and the one
/// stable, non-localized identifier the AT-SPI tree carries; `None` takes
/// it back.
fn set_automation_id(widget: &gtk::Widget, id: Option<&str>) {
    let value = id.map_or(std::ptr::null_mut(), |id| {
        std::ffi::CString::new(id.replace('\0', "")).unwrap_or_default().into_raw()
    });
    // SAFETY: "gtk-builder-set-id" is the key `GtkWidget` keeps its buildable
    // id under, as a `char*`; the value is null (which removes the key)
    // or a NUL-terminated string GLib frees with `free_c_string` when it is
    // replaced or the object goes.
    unsafe {
        glib::gobject_ffi::g_object_set_data_full(
            widget.as_ptr().cast(),
            c"gtk-builder-set-id".as_ptr(),
            value.cast(),
            Some(free_c_string),
        );
    }
}

unsafe extern "C" fn free_c_string(data: glib::ffi::gpointer) {
    if !data.is_null() {
        // SAFETY: `data` is the pointer `CString::into_raw` produced in
        // `set_automation_id`, handed back exactly once by GLib.
        drop(unsafe { std::ffi::CString::from_raw(data.cast()) });
    }
}
