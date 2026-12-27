//! The portable accessibility model on `AccessibilityNodeInfo` — what
//! TalkBack, Switch Access, and every other accessibility service read
//! (`docs/android/accessibility.md`).
//!
//! | Portable | Android |
//! |---|---|
//! | role | the class name services read (`android.widget.Button`, `SeekBar`, …), or a role description where no widget class says it |
//! | name, description | `contentDescription` (when it is not the visible text), hint text |
//! | range value | `RangeInfo`, with `ACTION_SET_PROGRESS` and scroll forward/backward |
//! | text value | `stateDescription` (API 30+) |
//! | checked, selected, expanded, busy, required | checkable/checked, selected, expand/collapse actions, the state description |
//! | heading | `setHeading` (API 28+) |
//! | read-only | not editable |
//! | position in set | `CollectionItemInfo` |
//! | labelled-by | `setLabeledBy` |
//! | automation id | `setViewIdResourceName` (what UI Automator and Espresso find it by) |
//! | live region | an announcement, as [`rustnative_core::LiveAnnouncements`] says; not `accessibilityLiveRegion`, whose every change the service speaks |
//! | hidden | `IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS` |
//! | virtual elements | an `AccessibilityNodeProvider`'s virtual views, explored by touch |
//! | actions a service performs | `Event::AccessibilityAction`, or the native control's own action |
//!
//! Driven by the portable `AccessibilityTree` after every render, and only
//! for what changed since the last one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::{
    AccessibilityRole, AccessibleAction, AccessibleValue, CheckedState, NodeId, NodeKind, Rect,
    Scalar, VirtualElement,
};

// Flags (`RnAccess`).
const CHECKABLE: i32 = 1;
const CHECKED: i32 = 2;
const MIXED: i32 = 4;
const EXPANDABLE: i32 = 8;
const EXPANDED: i32 = 16;
const SELECTED: i32 = 32;
const BUSY: i32 = 64;
const READ_ONLY: i32 = 128;
const REQUIRED: i32 = 256;
const HEADING: i32 = 512;
const INVOKE: i32 = 1024;
const RANGE: i32 = 2048;
const SELECTABLE: i32 = 4096;
const HIDDEN: i32 = 8192;
const FOCUSABLE: i32 = 16384;
const TEXT_VALUE: i32 = 32768;

/// The words a screen reader is given where Android has none of its own to
/// say: a role no widget class names, and states without an
/// `AccessibilityNodeInfo` property. The defaults are English; an
/// application that translates gives its own with [`set_spoken_words`]
/// (L6-F43).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpokenWords {
    /// The state of a check box that is neither checked nor unchecked.
    pub partially_checked: String,
    /// The state of a field that must be filled in.
    pub required: String,
    /// The state of an element that is still loading or working.
    pub busy: String,
    /// The role of a link.
    pub link: String,
    /// The role of one tab.
    pub tab: String,
    /// The role of what a tab shows.
    pub tab_panel: String,
    /// The role of a dialog.
    pub dialog: String,
    /// The role of a menu.
    pub menu: String,
    /// The role of one item of a menu.
    pub menu_item: String,
    /// The role of a tree.
    pub tree: String,
    /// The role of one item of a tree.
    pub tree_item: String,
    /// The role of a cell of a table.
    pub cell: String,
    /// The role of a separator.
    pub separator: String,
}

impl Default for SpokenWords {
    fn default() -> Self {
        Self {
            partially_checked: "Partially checked".into(),
            required: "Required".into(),
            busy: "Busy".into(),
            link: "Link".into(),
            tab: "Tab".into(),
            tab_panel: "Tab panel".into(),
            dialog: "Dialog".into(),
            menu: "Menu".into(),
            menu_item: "Menu item".into(),
            tree: "Tree".into(),
            tree_item: "Tree item".into(),
            cell: "Cell".into(),
            separator: "Separator".into(),
        }
    }
}

static WORDS: Mutex<Option<Arc<SpokenWords>>> = Mutex::new(None);

/// Gives the words a screen reader hears, in the application's language.
/// They are read as each node is described: set them before the first
/// window shows, and render anew after changing the language.
pub fn set_spoken_words(words: SpokenWords) {
    *WORDS.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(words));
}

#[cfg(target_os = "android")]
fn spoken_words() -> Arc<SpokenWords> {
    Arc::clone(
        WORDS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(Arc::default),
    )
}

/// The class name services read for a role, and the role description to
/// add where no widget class says it.
pub(crate) fn class_for(
    role: AccessibilityRole,
    words: &SpokenWords,
) -> (Option<&'static str>, Option<&str>) {
    match role {
        AccessibilityRole::Button => (Some("android.widget.Button"), None),
        AccessibilityRole::CheckBox => (Some("android.widget.CheckBox"), None),
        AccessibilityRole::RadioButton => (Some("android.widget.RadioButton"), None),
        AccessibilityRole::Slider => (Some("android.widget.SeekBar"), None),
        AccessibilityRole::ProgressBar => (Some("android.widget.ProgressBar"), None),
        AccessibilityRole::TextInput => (Some("android.widget.EditText"), None),
        AccessibilityRole::List => (Some("android.widget.ListView"), None),
        AccessibilityRole::TabList => (Some("android.widget.TabWidget"), None),
        AccessibilityRole::ComboBox => (Some("android.widget.Spinner"), None),
        AccessibilityRole::SpinButton => (Some("android.widget.NumberPicker"), None),
        AccessibilityRole::Image => (Some("android.widget.ImageView"), None),
        AccessibilityRole::Toolbar => (Some("android.widget.Toolbar"), None),
        AccessibilityRole::ScrollView => (Some("android.widget.ScrollView"), None),
        AccessibilityRole::Label
        | AccessibilityRole::Heading { .. }
        | AccessibilityRole::Status
        | AccessibilityRole::Alert => (Some("android.widget.TextView"), None),
        AccessibilityRole::Link => (Some("android.widget.TextView"), Some(&words.link)),
        AccessibilityRole::Tab => (Some("android.view.View"), Some(&words.tab)),
        AccessibilityRole::TabPanel => (Some("android.view.ViewGroup"), Some(&words.tab_panel)),
        AccessibilityRole::Dialog => (Some("android.view.ViewGroup"), Some(&words.dialog)),
        AccessibilityRole::Menu => (Some("android.view.ViewGroup"), Some(&words.menu)),
        AccessibilityRole::MenuItem => (Some("android.view.View"), Some(&words.menu_item)),
        AccessibilityRole::Tree => (Some("android.view.ViewGroup"), Some(&words.tree)),
        AccessibilityRole::TreeItem => (Some("android.view.View"), Some(&words.tree_item)),
        AccessibilityRole::Table => (Some("android.widget.GridView"), None),
        AccessibilityRole::Cell => (Some("android.view.View"), Some(&words.cell)),
        AccessibilityRole::ListItem => (Some("android.view.View"), None),
        AccessibilityRole::Separator => (Some("android.view.View"), Some(&words.separator)),
        AccessibilityRole::Group | AccessibilityRole::Canvas => {
            (Some("android.view.ViewGroup"), None)
        }
        _ => (None, None),
    }
}

/// The role a node's view has by itself: declaring it again changes
/// nothing.
const fn natural(kind: NodeKind) -> AccessibilityRole {
    match kind {
        NodeKind::Label => AccessibilityRole::Label,
        NodeKind::Button => AccessibilityRole::Button,
        NodeKind::TextInput => AccessibilityRole::TextInput,
        NodeKind::TabBar => AccessibilityRole::TabList,
        _ => AccessibilityRole::None,
    }
}

/// What is applied to one view or element: the arguments of
/// `RnAccess.apply`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Applied {
    pub(crate) strings: [Option<String>; 7],
    pub(crate) ints: [i32; 3],
    pub(crate) floats: [f32; 3],
    pub(crate) labelled_by: Option<NodeId>,
}

/// The arguments for a node or element with `info`, whose name is `name`.
pub(crate) fn applied(
    kind: Option<NodeKind>,
    info: &rustnative_core::AccessibilityInfo,
    name: Option<String>,
    hidden: bool,
    words: &SpokenWords,
) -> Applied {
    let role = info.role();
    let (class, role_description) = if kind.is_some_and(|kind| natural(kind) == role) {
        (None, None)
    } else {
        class_for(role, words)
    };
    let mut flags = 0;
    match info.checked_state() {
        Some(CheckedState::Checked) => flags |= CHECKABLE | CHECKED,
        Some(CheckedState::Mixed) => flags |= CHECKABLE | MIXED,
        Some(CheckedState::Unchecked) => flags |= CHECKABLE,
        None => {}
    }
    match info.expanded_state() {
        Some(true) => flags |= EXPANDABLE | EXPANDED,
        Some(false) => flags |= EXPANDABLE,
        None => {}
    }
    match info.selected_state() {
        Some(true) => flags |= SELECTABLE | SELECTED,
        Some(false) => flags |= SELECTABLE,
        None => {}
    }
    if info.is_busy() {
        flags |= BUSY;
    }
    if info.is_read_only() {
        flags |= READ_ONLY;
    }
    if info.is_required() {
        flags |= REQUIRED;
    }
    if matches!(role, AccessibilityRole::Heading { .. }) {
        flags |= HEADING;
    }
    if info.supports(rustnative_core::AccessibleActionKind::Invoke) {
        flags |= INVOKE;
    }
    if info.is_focusable() {
        flags |= FOCUSABLE;
    }
    if hidden {
        flags |= HIDDEN;
    }
    let mut floats = [0.0; 3];
    let mut state = None;
    match info.value() {
        Some(AccessibleValue::Range { min, max, current, .. }) => {
            flags |= RANGE;
            floats = [min.get(), max.get(), current.get()];
        }
        Some(AccessibleValue::Text(text)) => {
            flags |= TEXT_VALUE;
            state = Some(text.clone());
        }
        None => {}
    }
    if info.checked_state() == Some(CheckedState::Mixed) {
        state = Some(words.partially_checked.clone());
    }
    for (said, word) in [(info.is_required(), &words.required), (info.is_busy(), &words.busy)] {
        if said {
            state = Some(state.map_or_else(|| word.clone(), |state| format!("{state}, {word}")));
        }
    }
    let (index, size) = info.position().map_or((-1, 0), |(index, size)| {
        (i32::try_from(index).unwrap_or(i32::MAX), i32::try_from(size).unwrap_or(i32::MAX))
    });
    let pane = matches!(role, AccessibilityRole::Dialog).then(|| name.clone()).flatten();
    Applied {
        strings: [
            class.map(str::to_owned),
            role_description.map(str::to_owned),
            name,
            info.description_hint().map(str::to_owned),
            state,
            info.automation_id_hint().map(str::to_owned),
            pane,
        ],
        ints: [flags, index, size],
        floats,
        labelled_by: info.labelled_by_node(),
    }
}

/// The portable action `RnAccess` reported (`EV_ACCESSIBILITY`'s code and
/// value).
pub(crate) fn action_of(code: i64, value: Option<&str>) -> Option<AccessibleAction> {
    Some(match code {
        1 => AccessibleAction::Invoke,
        2 => AccessibleAction::Increment,
        3 => AccessibleAction::Decrement,
        4 => AccessibleAction::Expand,
        5 => AccessibleAction::Collapse,
        6 => AccessibleAction::Toggle,
        7 => AccessibleAction::Select,
        8 => AccessibleAction::SetValue(value.unwrap_or_default().to_owned()),
        9 => AccessibleAction::SetRangeValue(Scalar::new(
            value.and_then(|value| value.parse().ok()).unwrap_or(0.0),
        )),
        10 => AccessibleAction::ScrollIntoView,
        11 => AccessibleAction::Focus,
        _ => return None,
    })
}

/// One virtual element as `RnAccess.setElements` is told of it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Element {
    /// The id its virtual view keeps for as long as the element is there.
    pub(crate) id: i32,
    /// The id of the element it is in (`-1`: the node itself).
    pub(crate) parent: i32,
    pub(crate) applied: Applied,
    /// In the node's coordinates (dp).
    pub(crate) bounds: Rect,
}

/// One node's virtual elements and the ids services know them by. An id is
/// an element's own, never its place in the list: a service holds on to an
/// id (TalkBack's focus), and an element inserted before that one must not
/// take it over (L6-F73).
#[derive(Debug, Default)]
pub(crate) struct Elements {
    /// By key, and by which one of those with that key it is.
    ids: HashMap<(NodeId, usize), i32>,
    next: i32,
    sent: Vec<Element>,
}

impl Elements {
    /// Brings the elements up to `declared` (and all they hold); whether
    /// anything about them changed.
    pub(crate) fn update(&mut self, declared: &[VirtualElement], words: &SpokenWords) -> bool {
        let mut ids = HashMap::new();
        let mut seen: HashMap<NodeId, usize> = HashMap::new();
        let mut next = Vec::new();
        // An element comes before what it holds, so the last one under a
        // finger is the innermost.
        let mut waiting: Vec<(&VirtualElement, i32)> =
            declared.iter().rev().map(|element| (element, -1)).collect();
        while let Some((element, parent)) = waiting.pop() {
            let nth = seen.entry(element.id()).or_default();
            let key = (element.id(), *nth);
            *nth += 1;
            let id = self.ids.get(&key).copied().unwrap_or_else(|| {
                let id = self.next;
                self.next = self.next.wrapping_add(1).max(0);
                id
            });
            ids.insert(key, id);
            let info = element.info();
            let name = info.name_hint().map(str::to_owned);
            next.push(Element {
                id,
                parent,
                applied: applied(None, info, name, false, words),
                bounds: element.bounds(),
            });
            waiting.extend(info.elements().iter().rev().map(|inner| (inner, id)));
        }
        self.ids = ids;
        let changed = self.sent != next;
        self.sent = next;
        changed
    }

    /// The element a service means by `id`.
    pub(crate) fn named(&self, id: i64) -> Option<NodeId> {
        self.ids.iter().find(|(_, held)| i64::from(**held) == id).map(|((element, _), _)| *element)
    }
}

/// The accessibility state of one window.
#[derive(Debug, Default)]
pub(crate) struct AccessibilityBridge {
    applied: HashMap<NodeId, Applied>,
    /// The tag each node's view had when it was applied: a replaced view
    /// starts from nothing.
    tags: HashMap<NodeId, i32>,
    /// Each node's virtual elements.
    pub(crate) elements: HashMap<NodeId, Elements>,
    /// The accessible projection of the realized tree, kept up to date
    /// from each diff (L3-F30).
    tree: rustnative_core::AccessibilityTree,
    /// The pixels to a dp the elements' bounds were sent at.
    density: f32,
    /// The nodes re-read every commit (see `AccessibilityTree::touched`).
    watched: std::collections::HashSet<NodeId>,
    /// The live regions, and which of them wait to be announced.
    live: rustnative_core::LiveAnnouncements,
    /// The timer of the next one that waits, and when it is due.
    pub(crate) announce: Option<(i64, std::time::Duration)>,
}

/// Which of the announcements `due` together first cuts short what the
/// service is saying: one alone, or it would cut short the one before it. It
/// is one that `has_view`, for one without a view is not announced.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn interrupts(
    due: &[rustnative_core::Announcement],
    has_view: impl Fn(NodeId) -> bool,
) -> Option<usize> {
    let assertive = rustnative_core::LiveRegion::Assertive;
    due.iter().position(|said| said.live == assertive && has_view(said.node))
}

#[cfg(target_os = "android")]
pub(crate) use platform::{after_render, announce};

#[cfg(target_os = "android")]
mod platform {
    use std::time::Duration;

    use rustnative_core::{
        AccessibilityTree, Clock, SystemClock, TreeDiff, TreeSnapshot, WindowId,
    };

    use super::{AccessibilityBridge, Applied, applied};
    use crate::Error;
    use crate::jni_host::{Arg, Class, call_static};
    use crate::registry::WindowRegistry;
    use crate::rendering::NativeRegistry;
    use crate::units::to_px;

    impl AccessibilityBridge {
        /// Projects `snapshot`, which `diff` just brought to its current
        /// state, onto the realized views: only the nodes
        /// `AccessibilityTree::touched` names (L3-F30).
        pub(crate) fn commit(
            &mut self,
            snapshot: &TreeSnapshot,
            diff: &TreeDiff,
            registry: &NativeRegistry,
            window: u64,
            density: f32,
        ) {
            let candidates = AccessibilityTree::touched(snapshot, diff, &mut self.watched, |id| {
                self.applied.remove(&id);
                self.tags.remove(&id);
                self.elements.remove(&id);
            });
            self.tree.update(snapshot, diff);
            let tree = std::mem::take(&mut self.tree);
            let window_arg = i64::try_from(window).unwrap_or(0);
            let words = super::spoken_words();
            for node in candidates.iter().filter_map(|id| snapshot.get(*id)) {
                let Some(object) = registry.get(node.id) else { continue };
                if node.foreign.is_some() {
                    // A foreign view's accessibility is its own.
                    continue;
                }
                let Some(exposed) = tree.node(node.id) else { continue };
                let mut next = applied(
                    Some(node.kind),
                    &exposed.info,
                    tree.name_of(node.id),
                    node.hidden,
                    &words,
                );
                // Without an automation id of its own, a node is found by
                // its key (UI Automator's resource id).
                if next.strings[5].is_none() {
                    next.strings[5] = node.id.local_key();
                }
                let fresh = self.tags.get(&node.id) != Some(&object.tag);
                let previous = if fresh { None } else { self.applied.get(&node.id) };
                if previous != Some(&next) {
                    let view = object.view.clone();
                    if let Err(error) = crate::mappers::apply(
                        &view,
                        node,
                        crate::mappers::MappedProperty::Accessibility,
                        || {
                            apply_view(&view, window_arg, object.tag, &next)?;
                            if previous
                                .is_none_or(|previous| previous.labelled_by != next.labelled_by)
                            {
                                let label = next
                                    .labelled_by
                                    .and_then(|label| registry.get(label))
                                    .map(|label| label.view.clone());
                                let label_arg = label.as_ref().map_or(Arg::Null, Arg::Obj);
                                call_static(
                                    Class::Access,
                                    "setLabeledBy",
                                    "(Landroid/view/View;JILandroid/view/View;)V",
                                    &[
                                        Arg::Obj(&view),
                                        Arg::Long(window_arg),
                                        Arg::Int(object.tag),
                                        label_arg,
                                    ],
                                )?;
                            }
                            Ok(())
                        },
                    ) {
                        // The view keeps its previous accessibility state;
                        // the failure is logged, as `best_effort` does.
                        rustnative_core::log::error(&format!(
                            "applying accessibility properties failed ({error}); continuing"
                        ));
                    }
                    self.applied.insert(node.id, next);
                    self.tags.insert(node.id, object.tag);
                }
                self.sync_elements(node, object, window_arg, density, fresh, &words);
            }
            self.live.commit(&tree, snapshot, &candidates);
            self.tree = tree;
            // The bounds are pixels, and are declared in dp: they change with
            // the density though nothing about their node did.
            let sent_at = std::mem::replace(&mut self.density, density);
            if sent_at.to_bits() != density.to_bits() {
                for (id, elements) in &self.elements {
                    if let Some(object) = registry.get(*id) {
                        send_elements(&elements.sent, object, window_arg, density);
                    }
                }
            }
        }

        fn sync_elements(
            &mut self,
            node: &rustnative_core::TreeNode,
            object: &crate::rendering::HostObject,
            window: i64,
            density: f32,
            fresh: bool,
            words: &super::SpokenWords,
        ) {
            let declared = node.accessibility.elements();
            if declared.is_empty() && !self.elements.contains_key(&node.id) {
                return;
            }
            let elements = self.elements.entry(node.id).or_default();
            // Nothing is sent for elements that stayed as they were: each
            // sending has every service read the view again.
            if !elements.update(declared, words) && !fresh {
                return;
            }
            send_elements(&elements.sent, object, window, density);
            if declared.is_empty() {
                self.elements.remove(&node.id);
            }
        }
    }

    fn send_elements(
        sent: &[super::Element],
        object: &crate::rendering::HostObject,
        window: i64,
        density: f32,
    ) {
        let mut strings = Vec::new();
        let mut ints = Vec::new();
        let mut bounds = Vec::new();
        let mut floats = Vec::new();
        for element in sent {
            let spec = &element.applied;
            strings
                .extend(spec.strings.iter().take(6).map(|text| text.clone().unwrap_or_default()));
            ints.extend(spec.ints);
            ints.extend([element.id, element.parent]);
            let rect = element.bounds;
            bounds.extend([
                to_px(rect.x, density),
                to_px(rect.y, density),
                to_px(rect.x.saturating_add(rect.width), density),
                to_px(rect.y.saturating_add(rect.height), density),
            ]);
            floats.extend(spec.floats);
        }
        crate::jni_host::best_effort(
            Class::Access,
            "setElements",
            "(Landroid/view/View;JI[Ljava/lang/String;[I[I[F)V",
            &[
                Arg::Obj(&object.view),
                Arg::Long(window),
                Arg::Int(object.tag),
                Arg::Strs(&strings),
                Arg::Ints(&ints),
                Arg::Ints(&bounds),
                Arg::Floats(&floats),
            ],
        );
    }

    fn apply_view(
        view: &crate::jni_host::JavaRef,
        window: i64,
        tag: i32,
        next: &Applied,
    ) -> Result<(), Error> {
        // The Java side takes nulls for "not said": empty strings stand for
        // them across the array, and are turned back into nulls there.
        let strings: Vec<String> =
            next.strings.iter().map(|text| text.clone().unwrap_or_default()).collect();
        call_static(
            Class::Access,
            "apply",
            "(Landroid/view/View;JI[Ljava/lang/String;[I[F)V",
            &[
                Arg::Obj(view),
                Arg::Long(window),
                Arg::Int(tag),
                Arg::Strs(&strings),
                Arg::Ints(&next.ints),
                Arg::Floats(&next.floats),
            ],
        )
        .map(|_| ())
    }

    /// What follows a render for accessibility: announces the live regions
    /// whose turn it is, and sets the timer for the next one that waits.
    pub(crate) fn after_render(
        registry: &mut WindowRegistry,
        window: WindowId,
    ) -> Result<(), Error> {
        let renderer =
            registry.windows.get_mut(&window).and_then(|runtime| runtime.renderer.as_mut());
        let Some(renderer) = renderer else { return Ok(()) };
        let (bridge, views) = (&mut renderer.accessibility, &renderer.registry);
        let now = SystemClock.now();
        let due = bridge.live.take_due(now);
        let interrupts = super::interrupts(&due, |node| views.get(node).is_some());
        for (index, said) in due.iter().enumerate() {
            // An element is not a view: its node's view speaks for it.
            let Some(object) = views.get(said.node) else { continue };
            crate::jni_host::best_effort(
                Class::Access,
                "announce",
                "(Landroid/view/View;Ljava/lang/String;Z)V",
                &[
                    Arg::Obj(&object.view),
                    Arg::Str(&said.text),
                    Arg::Bool(interrupts == Some(index)),
                ],
            );
        }
        // A timer already set for this time is left: a region that changes
        // every frame would set one every frame.
        let next = bridge.live.next_deadline();
        if bridge.announce.map(|(_, due)| due) == next {
            return Ok(());
        }
        bridge.announce = None;
        let Some(due) = next else { return Ok(()) };
        let wait = due.saturating_sub(now).max(Duration::from_millis(1));
        let token =
            crate::timers::schedule(registry, crate::timers::Timer::Announce(window), wait)?;
        let renderer =
            registry.windows.get_mut(&window).and_then(|runtime| runtime.renderer.as_mut());
        if let Some(renderer) = renderer {
            renderer.accessibility.announce = Some((token, due));
        }
        Ok(())
    }

    /// The timer `token` fired.
    pub(crate) fn announce(
        registry: &mut WindowRegistry,
        window: WindowId,
        token: i64,
    ) -> Result<(), Error> {
        let renderer =
            registry.windows.get_mut(&window).and_then(|runtime| runtime.renderer.as_mut());
        let Some(renderer) = renderer else { return Ok(()) };
        // One set for a region that has stopped waiting, or in views that
        // are gone, says nothing.
        if renderer.accessibility.announce.is_none_or(|(set, _)| set != token) {
            return Ok(());
        }
        renderer.accessibility.announce = None;
        after_render(registry, window)
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::{AccessibilityInfo, AccessibleActionKind};

    use super::*;

    #[test]
    fn roles_become_the_class_names_services_read() {
        let words = SpokenWords::default();
        assert_eq!(class_for(AccessibilityRole::Slider, &words).0, Some("android.widget.SeekBar"));
        assert_eq!(
            class_for(AccessibilityRole::Link, &words),
            (Some("android.widget.TextView"), Some("Link"))
        );
        assert_eq!(class_for(AccessibilityRole::None, &words), (None, None));
        // A button's own role is not repeated.
        let button = applied(
            Some(NodeKind::Button),
            &AccessibilityInfo::new(AccessibilityRole::Button),
            Some("Go".into()),
            false,
            &words,
        );
        assert_eq!(button.strings[0], None);
        // A label declared a heading is reported as one.
        let heading = applied(
            Some(NodeKind::Label),
            &AccessibilityInfo::new(AccessibilityRole::Heading { level: 2 }),
            None,
            false,
            &words,
        );
        assert_eq!(heading.ints[0] & HEADING, HEADING);
        assert_eq!(heading.strings[0].as_deref(), Some("android.widget.TextView"));
    }

    #[test]
    fn states_values_and_actions_become_flags() {
        let words = SpokenWords::default();
        let info = AccessibilityInfo::new(AccessibilityRole::Slider)
            .range(0.0, 10.0, 4.0, 1.0)
            .required(true)
            .position_in_set(2, 5)
            .action(AccessibleActionKind::Invoke)
            .automation_id("volume");
        let spec = applied(Some(NodeKind::Column), &info, Some("Volume".into()), false, &words);
        assert_eq!(spec.ints[0] & (RANGE | REQUIRED | INVOKE), RANGE | REQUIRED | INVOKE);
        assert_eq!(spec.floats.map(f32::to_bits), [0.0_f32, 10.0, 4.0].map(f32::to_bits));
        assert_eq!((spec.ints[1], spec.ints[2]), (2, 5));
        assert_eq!(spec.strings[5].as_deref(), Some("volume"));
        let check = applied(
            None,
            &AccessibilityInfo::new(AccessibilityRole::CheckBox).checked(CheckedState::Mixed),
            None,
            true,
            &words,
        );
        assert_eq!(check.ints[0] & (CHECKABLE | MIXED | HIDDEN), CHECKABLE | MIXED | HIDDEN);
        assert_eq!(check.strings[4].as_deref(), Some("Partially checked"));
    }

    #[test]
    fn reported_actions_are_the_portable_ones() {
        assert_eq!(action_of(1, None), Some(AccessibleAction::Invoke));
        assert_eq!(
            action_of(9, Some("7.5")),
            Some(AccessibleAction::SetRangeValue(Scalar::new(7.5)))
        );
        assert_eq!(action_of(8, Some("hi")), Some(AccessibleAction::SetValue("hi".into())));
        assert_eq!(action_of(99, None), None);
    }

    // U36b review, L3: each assertive text cut short the one before it.
    #[test]
    fn announcements_made_together_interrupt_the_service_once() {
        use rustnative_core::{Announcement, LiveRegion};
        let due = |lives: &[LiveRegion]| -> Vec<Announcement> {
            let node = NodeId::from_key("region");
            let said = |live: &LiveRegion| Announcement {
                node,
                element: None,
                text: "said".into(),
                live: *live,
            };
            lives.iter().map(said).collect()
        };
        let (polite, assertive) = (LiveRegion::Polite, LiveRegion::Assertive);
        assert_eq!(interrupts(&due(&[assertive, assertive, polite]), |_| true), Some(0));
        assert_eq!(interrupts(&due(&[polite, polite]), |_| true), None);
        // U36b re-review, M6: the first had no view, and nothing was cut short.
        let mut due = due(&[assertive, assertive]);
        due[0].node = NodeId::from_key("gone");
        assert_eq!(interrupts(&due, |node| node == NodeId::from_key("region")), Some(1));
    }

    // L6-F43 (7): "Partially checked" was English whatever the application.
    #[test]
    fn a_screen_reader_hears_the_applications_words() {
        let words = SpokenWords {
            partially_checked: "Teilweise ausgewählt".into(),
            required: "Pflichtfeld".into(),
            busy: "Beschäftigt".into(),
            menu: "Menü".into(),
            ..SpokenWords::default()
        };
        let info = AccessibilityInfo::new(AccessibilityRole::Menu)
            .checked(CheckedState::Mixed)
            .required(true)
            .busy(true);
        let spec = applied(None, &info, None, false, &words);
        assert_eq!(spec.strings[1].as_deref(), Some("Menü"));
        assert_eq!(
            spec.strings[4].as_deref(),
            Some("Teilweise ausgewählt, Pflichtfeld, Beschäftigt")
        );
    }

    fn element(key: &str, x: i32) -> VirtualElement {
        let info = AccessibilityInfo::new(AccessibilityRole::Image).name(key);
        VirtualElement::new(key, info, Rect::new(x, 0, 10, 10))
    }

    // L6-F73
    #[test]
    fn an_element_keeps_its_id_when_others_come_and_go() {
        let words = SpokenWords::default();
        let mut elements = Elements::default();
        assert!(elements.update(&[element("a", 0), element("b", 10)], &words));
        let id = |elements: &Elements, key: &str| {
            let named = |id: &i32| elements.named(i64::from(*id)) == Some(NodeId::from_key(key));
            elements.sent.iter().map(|sent| sent.id).find(|id| named(id))
        };
        let b = id(&elements, "b");
        assert!(b.is_some());
        elements.update(&[element("new", 0), element("a", 10), element("b", 20)], &words);
        assert_eq!(id(&elements, "b"), b, "an insertion before it");
        elements.update(&[element("b", 0)], &words);
        assert_eq!(id(&elements, "b"), b, "a removal before it");
        elements.update(&[element("b", 0), element("c", 10)], &words);
        assert!(id(&elements, "c") > b, "an id is not given out again");
        assert_eq!(elements.named(-1), None);
    }

    // L6-F73: an animated canvas sent its unchanged elements every frame.
    #[test]
    fn unchanged_elements_are_not_sent_again() {
        let words = SpokenWords::default();
        let mut elements = Elements::default();
        assert!(!elements.update(&[], &words));
        assert!(elements.update(&[element("a", 0)], &words));
        assert!(!elements.update(&[element("a", 0)], &words));
        assert!(elements.update(&[element("a", 1)], &words), "it moved");
        assert!(elements.update(&[], &words));
    }

    #[test]
    fn elements_inside_elements_are_exposed_inside_them() {
        let words = SpokenWords::default();
        let group = AccessibilityInfo::new(AccessibilityRole::Group).element(element("in", 2));
        let outer = VirtualElement::new("out", group, Rect::new(0, 0, 50, 50));
        let mut elements = Elements::default();
        elements.update(&[outer, element("after", 60)], &words);
        let placed: Vec<_> = elements.sent.iter().map(|sent| (sent.id, sent.parent)).collect();
        assert_eq!(placed, [(0, -1), (1, 0), (2, -1)]);
        // The same key inside another element is another element.
        let twice = [element("same", 0), element("same", 10)];
        elements.update(&twice, &words);
        assert_ne!(elements.sent[0].id, elements.sent[1].id);
    }
}
