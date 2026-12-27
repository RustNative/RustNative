//! UI Automation: the Windows half of Milestone 26's accessibility bridge.
//!
//! # How assistive technology reaches a node
//!
//! UI Automation asks a window for its provider by sending it
//! `WM_GETOBJECT` with `UiaRootObjectId`. This crate answers for every
//! window that realizes a node: its own container windows handle the
//! message in `container_proc`, and the system controls it creates
//! (`BUTTON`, `EDIT`, `STATIC`) are subclassed ([`subclass`]) to do the
//! same. The answer is a provider (see [`provider`]) that reads the node's
//! semantics live from the window's `Runtime` on every call.
//!
//! # Threading and reentrancy
//!
//! Providers are created on the UI thread, which is an OLE single-threaded
//! apartment (see `native::app::OleApartment`), and declare
//! `ProviderOptions_UseComThreading`, so every call from an assistive
//! technology — in any process or thread — is marshaled onto the UI thread
//! and runs from the message loop's own dispatch, never while a `Runtime`
//! is borrowed.
//!
//! The one direction this crate calls *into* UI Automation — raising events
//! and disconnecting providers — is kept out of every runtime borrow: a
//! render only *queues* what changed ([`UiaState::commit`]) and posts
//! [`WM_FRAMEWORK_UIA`] to the window; the posted message drains the queue
//! inside a borrow and raises the events after it ends. An in-process
//! client could otherwise call back into a provider synchronously from
//! inside `UiaRaise*`, re-resolving the runtime the render is still using.
//!
//! # What is and is not announced
//!
//! Property changes on nodes and elements that UI Automation reports through
//! patterns or properties this bridge owns (name, description, toggle,
//! expand/collapse, selection, text and range values), structure changes
//! when a node's virtual elements change, and live-region changes, as often
//! as [`LiveAnnouncements`] lets them. Changes
//! a system control reports on its own (its caption, its enabled state) are
//! left to it, as is the creation and destruction of native windows, which
//! UI Automation observes directly.

#![allow(
    non_upper_case_globals,
    reason = "matching on the `windows` crate's UI Automation id constants, which keep Microsoft's names"
)]

mod patterns;
mod properties;
mod provider;
pub(crate) mod subclass;
mod target;

#[cfg(test)]
pub(crate) use patterns::promised;
#[cfg(test)]
pub(crate) use target::{
    UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED, UIA_E_INVALIDOPERATION,
};

use std::collections::{HashMap, HashSet};

use rustnative_core::{
    AccessibilityInfo, AccessibilityTree, AccessibleValue, Announcement, Clock, LiveAnnouncements,
    NodeId, NodeKind, Point, SystemClock, TreeDiff, TreeSnapshot, VirtualElement,
};
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    StructureChangeType_ChildrenInvalidated, UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_HelpTextPropertyId, UIA_LiveRegionChangedEventId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_RangeValueValuePropertyId, UIA_SelectionItemIsSelectedPropertyId,
    UIA_ToggleToggleStatePropertyId, UIA_ValueValuePropertyId, UiaClientsAreListening,
    UiaDisconnectProvider, UiaRaiseAutomationEvent, UiaRaiseAutomationPropertyChangedEvent,
    UiaRaiseStructureChangedEvent, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::core::{BSTR, Interface, Result};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SetTimer, WM_APP};

use self::provider::{ElementProvider, HostProvider, NodeProvider, StructureProvider};
use self::target::Target;
use super::runtime::Runtime;
use super::win32::best_effort;

/// Posted to a top-level window when its UI Automation event queue is not
/// empty — see the module documentation.
pub(crate) const WM_FRAMEWORK_UIA: u32 = WM_APP + 4;

/// `SetTimer` id for a live region that waits for its next announcement on a
/// top-level window; its `WM_TIMER` drains the queue as
/// [`WM_FRAMEWORK_UIA`] does.
pub(crate) const ANNOUNCE_TIMER_ID: usize = 0x4652_0005;

/// Something to tell UI Automation, once no runtime borrow is live.
enum Pending {
    Property { target: Target, property: UIA_PROPERTY_ID, old: VARIANT, new: VARIANT },
    ChildrenInvalidated(Target),
    Disconnect(IRawElementProviderSimple),
}

/// A pending notification with its provider already created, ready to
/// raise outside the runtime borrow.
pub(crate) struct Ready {
    provider: IRawElementProviderSimple,
    kind: ReadyKind,
}

enum ReadyKind {
    Property { property: UIA_PROPERTY_ID, old: VARIANT, new: VARIANT },
    LiveRegion,
    ChildrenInvalidated,
    Disconnect,
}

/// A cached node provider, and whether it is the fragment-root kind.
struct NodeEntry {
    provider: IRawElementProviderSimple,
    host: bool,
}

/// One window's UI Automation bookkeeping.
#[derive(Default)]
pub(crate) struct UiaState {
    tree: AccessibilityTree,
    nodes: HashMap<NodeId, NodeEntry>,
    elements: HashMap<(NodeId, NodeId), IRawElementProviderSimple>,
    /// The nodes re-read every commit (see `AccessibilityTree::touched`).
    watched: HashSet<NodeId>,
    /// Windows that answered `WM_GETOBJECT` with a provider and so must be
    /// told UI Automation is done with them when they are destroyed.
    returned: HashSet<usize>,
    pending: Vec<Pending>,
    /// The live regions, and which of them wait to be announced.
    live: LiveAnnouncements,
    /// How often one of them was announced.
    #[cfg(test)]
    announced: usize,
}

impl std::fmt::Debug for UiaState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiaState")
            .field("elements", &self.tree.len())
            .field("providers", &self.nodes.len())
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl UiaState {
    /// The accessible projection of the most recent render.
    pub(crate) fn tree(&self) -> &AccessibilityTree {
        &self.tree
    }

    /// Adopts a freshly rendered tree, which `diff` just brought to its
    /// current state: queues the notifications that turn the previous
    /// accessible state into the new one, and schedules disconnection of
    /// providers for nodes and elements that are gone. Returns whether
    /// anything was queued (and so needs posting).
    ///
    /// Visits only the nodes `AccessibilityTree::touched` names: what
    /// `diff` touched, and the nodes whose state can follow another
    /// node's (L3-F30).
    pub(crate) fn commit(
        &mut self,
        window: usize,
        snapshot: &TreeSnapshot,
        diff: &TreeDiff,
        registry: &super::registry::NativeObjectRegistry,
    ) -> bool {
        let mut removed: Vec<NodeId> = Vec::new();
        let candidates =
            AccessibilityTree::touched(snapshot, diff, &mut self.watched, |id| removed.push(id));
        let before = candidates
            .iter()
            .filter_map(|id| {
                let node = self.tree.node(*id)?;
                Some((*id, node.info.clone(), self.tree.name_of(*id)))
            })
            .collect::<Vec<_>>();
        self.tree.update(snapshot, diff);
        let hwnd_of = |id: NodeId| registry.get(id).map_or(0, |object| object.hwnd() as usize);
        for (id, info, old_name) in before {
            let Some(node) = snapshot.get(id) else { continue };
            let target = Target { window, hwnd: hwnd_of(id), node: id, element: None };
            let native_text =
                matches!(node.kind, NodeKind::Label | NodeKind::Button | NodeKind::TextInput);
            let new_name = self.tree.name_of(id);
            queue_info_changes(
                &mut self.pending,
                target,
                (&info, old_name.as_deref()),
                (&node.accessibility, new_name.as_deref()),
                // A system control announces its own caption changes.
                !native_text,
                // A masked field's contents are not announced (L6-F28).
                !node.masked,
            );
            if info.elements() != node.accessibility.elements() {
                diff_elements(
                    &mut self.pending,
                    target,
                    info.elements(),
                    node.accessibility.elements(),
                );
            }
        }

        for id in &removed {
            if let Some(entry) = self.nodes.remove(id) {
                self.pending.push(Pending::Disconnect(entry.provider));
            }
        }
        // Only a removed or changed node can have lost an element.
        let armed = self.live.next_deadline();
        self.live.commit(&self.tree, snapshot, &candidates);
        let touched: HashSet<NodeId> = removed.into_iter().chain(candidates).collect();
        let stale = lost_elements(self.elements.keys(), &touched, snapshot);
        for key in stale {
            if let Some(provider) = self.elements.remove(&key) {
                self.pending.push(Pending::Disconnect(provider));
            }
        }
        // Also when a region stopped waiting: the timer is for nothing then.
        !self.pending.is_empty() || self.live.next_deadline() != armed
    }

    /// Whether a live region waits for its next announcement.
    #[cfg(test)]
    pub(crate) fn announcement_waits(&self) -> bool {
        self.live.next_deadline().is_some()
    }

    /// How many announcements were raised, whatever a client heard of them.
    #[cfg(test)]
    pub(crate) fn announced(&self) -> usize {
        self.announced
    }

    /// Forgets that `hwnd` returned a provider; used when the window
    /// itself is destroyed (see [`release_window`]).
    fn take_returned(&mut self) -> Vec<usize> {
        self.returned.drain().collect()
    }
}

/// Which of the `held` virtual elements, each with its node before it, are
/// there no more: only a node in `touched` can have lost one. What a node has
/// is gathered once, not searched for each of them.
fn lost_elements<'a>(
    held: impl Iterator<Item = &'a (NodeId, NodeId)>,
    touched: &HashSet<NodeId>,
    snapshot: &TreeSnapshot,
) -> Vec<(NodeId, NodeId)> {
    let mut there: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    held.filter(|(node, element)| {
        touched.contains(node)
            && !there
                .entry(*node)
                .or_insert_with(|| {
                    let node = snapshot.get(*node);
                    let elements = node.map_or(&[][..], |node| node.accessibility.elements());
                    let mut waiting: Vec<&VirtualElement> = elements.iter().collect();
                    let mut ids = HashSet::new();
                    while let Some(element) = waiting.pop() {
                        rustnative_core::perf::visit(1);
                        ids.insert(element.id());
                        waiting.extend(element.info().elements());
                    }
                    ids
                })
                .contains(element)
    })
    .copied()
    .collect()
}

/// Queues property-change notifications for the differences between two states of the same target.
fn queue_info_changes(
    pending: &mut Vec<Pending>,
    target: Target,
    (old, old_name): (&AccessibilityInfo, Option<&str>),
    (new, new_name): (&AccessibilityInfo, Option<&str>),
    announce_name: bool,
    announce_text: bool,
) {
    let mut changed = |property, old: VARIANT, new: VARIANT| {
        pending.push(Pending::Property { target, property, old, new });
    };
    let text = |value: Option<&str>| VARIANT::from(BSTR::from(value.unwrap_or_default()));
    let name_changed = old_name != new_name;
    if announce_name && name_changed {
        changed(UIA_NamePropertyId, text(old_name), text(new_name));
    }
    if old.description_hint() != new.description_hint() {
        changed(UIA_HelpTextPropertyId, text(old.description_hint()), text(new.description_hint()));
    }
    if old.checked_state() != new.checked_state() {
        if let (Some(before), Some(after)) = (old.checked_state(), new.checked_state()) {
            changed(
                UIA_ToggleToggleStatePropertyId,
                VARIANT::from(properties::toggle_state(before).0),
                VARIANT::from(properties::toggle_state(after).0),
            );
        }
    }
    if let (Some(before), Some(after)) = (old.expanded_state(), new.expanded_state()) {
        if before != after {
            changed(
                UIA_ExpandCollapseExpandCollapseStatePropertyId,
                VARIANT::from(properties::expand_collapse_state(before).0),
                VARIANT::from(properties::expand_collapse_state(after).0),
            );
        }
    }
    if let (Some(before), Some(after)) = (old.selected_state(), new.selected_state()) {
        if before != after {
            changed(
                UIA_SelectionItemIsSelectedPropertyId,
                VARIANT::from(before),
                VARIANT::from(after),
            );
        }
    }
    let value_changed = old.value() != new.value();
    match (old.value(), new.value()) {
        (Some(AccessibleValue::Text(before)), Some(AccessibleValue::Text(after)))
            if value_changed && announce_text =>
        {
            changed(UIA_ValueValuePropertyId, text(Some(before)), text(Some(after)));
        }
        (before, after) if value_changed => {
            if let (Some(before), Some(after)) =
                (properties::range_current(before), properties::range_current(after))
            {
                changed(UIA_RangeValueValuePropertyId, VARIANT::from(before), VARIANT::from(after));
            }
        }
        _ => {}
    }
}

/// Element-level notifications for one node whose virtual elements changed:
/// a structure change if the set of elements did, and property changes for
/// elements present in both.
fn diff_elements(
    pending: &mut Vec<Pending>,
    host: Target,
    before: &[VirtualElement],
    after: &[VirtualElement],
) {
    let flatten = |elements: &[VirtualElement]| {
        let mut out = HashMap::new();
        let mut stack: Vec<&VirtualElement> = elements.iter().collect();
        while let Some(element) = stack.pop() {
            out.insert(element.id(), element.clone());
            stack.extend(element.info().elements());
        }
        out
    };
    let (old, new) = (flatten(before), flatten(after));
    let structure =
        |elements: &[VirtualElement]| elements.iter().map(VirtualElement::id).collect::<Vec<_>>();
    if old.len() != new.len()
        || structure(before) != structure(after)
        || old.keys().any(|id| !new.contains_key(id))
    {
        pending.push(Pending::ChildrenInvalidated(host));
    }
    for (id, after) in &new {
        if let Some(before) = old.get(id) {
            if before.info() != after.info() {
                queue_info_changes(
                    pending,
                    host.with_element(Some(*id)),
                    (before.info(), before.info().name_hint()),
                    (after.info(), after.info().name_hint()),
                    true,
                    true,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------
// Provider lookup and creation (always inside a runtime borrow, on the UI
// thread; creating a COM object never calls into UI Automation).
// ---------------------------------------------------------------------

/// The provider for `node`, created on first use and cached so repeated
/// requests (and events) refer to the same object. Returns `None` for a
/// node with no native window.
pub(crate) fn provider_for_node(
    runtime: &mut Runtime,
    window: usize,
    node: NodeId,
) -> Option<IRawElementProviderSimple> {
    let renderer = &mut runtime.renderer;
    let hwnd = renderer.registry.get(node)?.hwnd() as usize;
    let host = !renderer.snapshot.get(node)?.accessibility.elements().is_empty();
    let uia = renderer.accessibility.uia_mut();
    if let Some(entry) = uia.nodes.get(&node) {
        if entry.host == host {
            return Some(entry.provider.clone());
        }
        // Elements appeared or disappeared: the provider's *kind* changes
        // (see `provider`'s module docs), so the old one is retired.
        if let Some(entry) = uia.nodes.remove(&node) {
            uia.pending.push(Pending::Disconnect(entry.provider));
        }
    }
    let target = Target { window, hwnd, node, element: None };
    let provider: IRawElementProviderSimple =
        if host { HostProvider { target }.into() } else { NodeProvider { target }.into() };
    uia.nodes.insert(node, NodeEntry { provider: provider.clone(), host });
    Some(provider)
}

fn element_provider(runtime: &mut Runtime, target: Target) -> Option<IRawElementProviderSimple> {
    let element = target.element?;
    let uia = runtime.renderer.accessibility.uia_mut();
    Some(
        uia.elements
            .entry((target.node, element))
            .or_insert_with(|| ElementProvider { target }.into())
            .clone(),
    )
}

fn host_provider(target: &Target) -> Result<IRawElementProviderFragmentRoot> {
    let target = *target;
    target.with_runtime(|runtime| {
        provider_for_node(runtime, target.window, target.node).ok_or_else(gone)?.cast()
    })
}

/// The virtual elements under `parent` (the node itself for `None`).
fn children_of(info: &AccessibilityInfo, parent: Option<NodeId>) -> Option<&[VirtualElement]> {
    match parent {
        None => Some(info.elements()),
        Some(id) => info.find_element(id).map(|element| element.info().elements()),
    }
}

/// `id`'s parent element (`None` for a top-level element) and its index
/// among its siblings.
fn locate(info: &AccessibilityInfo, id: NodeId) -> Option<(Option<NodeId>, usize)> {
    let mut levels = vec![(None, info.elements())];
    while let Some((parent, elements)) = levels.pop() {
        for (index, element) in elements.iter().enumerate() {
            if element.id() == id {
                return Some((parent, index));
            }
            if !element.info().elements().is_empty() {
                levels.push((Some(element.id()), element.info().elements()));
            }
        }
    }
    None
}

fn fragment(runtime: &mut Runtime, target: Target) -> Result<IRawElementProviderFragment> {
    element_provider(runtime, target).ok_or_else(windows::core::Error::empty)?.cast()
}

fn node_info(runtime: &Runtime, node: NodeId) -> Result<&AccessibilityInfo> {
    runtime.renderer.snapshot.get(node).map(|node| &node.accessibility).ok_or_else(gone)
}

fn gone() -> windows::core::Error {
    windows::core::Error::from_hresult(target::UIA_E_ELEMENTNOTAVAILABLE)
}

/// The fragment for one of `target`'s node's elements, or the empty answer
/// for "none there".
fn element_fragment(
    runtime: &mut Runtime,
    target: Target,
    element: Option<NodeId>,
) -> Result<IRawElementProviderFragment> {
    let element = element.ok_or_else(windows::core::Error::empty)?;
    fragment(runtime, target.with_element(Some(element)))
}

fn navigate_children(
    target: &Target,
    parent: Option<NodeId>,
    first: bool,
) -> Result<IRawElementProviderFragment> {
    let target = *target;
    target.with_runtime(|runtime| {
        let children = children_of(node_info(runtime, target.node)?, parent).unwrap_or_default();
        let child = if first { children.first() } else { children.last() };
        let child = child.map(VirtualElement::id);
        element_fragment(runtime, target, child)
    })
}

fn navigate_parent(target: &Target) -> Result<IRawElementProviderFragment> {
    let target = *target;
    target.with_runtime(|runtime| {
        let element = target.element.ok_or_else(windows::core::Error::empty)?;
        let (parent, _) = locate(node_info(runtime, target.node)?, element).ok_or_else(gone)?;
        match parent {
            Some(parent) => element_fragment(runtime, target, Some(parent)),
            None => provider_for_node(runtime, target.window, target.node)
                .ok_or_else(windows::core::Error::empty)?
                .cast(),
        }
    })
}

fn navigate_sibling(target: &Target, next: bool) -> Result<IRawElementProviderFragment> {
    let target = *target;
    target.with_runtime(|runtime| {
        let element = target.element.ok_or_else(windows::core::Error::empty)?;
        let info = node_info(runtime, target.node)?;
        let (parent, index) = locate(info, element).ok_or_else(gone)?;
        let siblings = children_of(info, parent).unwrap_or_default();
        let sibling = if next { index.checked_add(1) } else { index.checked_sub(1) };
        let sibling = sibling.and_then(|index| siblings.get(index)).map(VirtualElement::id);
        element_fragment(runtime, target, sibling)
    })
}

/// The deepest of `elements` containing `point`, topmost first.
fn hit(elements: &[VirtualElement], point: Point) -> Option<NodeId> {
    // The bounds are the application's: added wider than they come.
    let inside = |at: i32, from: i32, size: i32| {
        (i64::from(from)..i64::from(from) + i64::from(size)).contains(&i64::from(at))
    };
    let mut found = None;
    let mut level = elements;
    while let Some(hit) = level.iter().rev().find(|element| {
        let bounds = element.bounds();
        inside(point.x, bounds.x, bounds.width) && inside(point.y, bounds.y, bounds.height)
    }) {
        found = Some(hit.id());
        level = hit.info().elements();
    }
    found
}

/// The deepest virtual element of `target`'s node containing the screen
/// point `screen`.
fn element_at(target: &Target, screen: Point) -> Result<IRawElementProviderFragment> {
    let target = *target;
    target.with_runtime(|runtime| {
        let screen = windows_sys::Win32::Foundation::POINT { x: screen.x, y: screen.y };
        let local = super::dpi::node_point(&runtime.renderer, target.node, screen);
        let info = node_info(runtime, target.node)?;
        let found = local.and_then(|local| hit(info.elements(), local));
        element_fragment(runtime, target, found)
    })
}

// ---------------------------------------------------------------------
// The two message-level entry points.
// ---------------------------------------------------------------------

/// Answers `WM_GETOBJECT` for `hwnd`, a window realizing a node, if it asks
/// for the UI Automation root object. Returns `None` for any other request
/// (MSAA's `OBJID_CLIENT` and friends), which the caller passes on to the
/// window's default handling.
pub(crate) fn get_object(
    hwnd: windows_sys::Win32::Foundation::HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    // The object id travels in the low 32 bits of `lParam`, as a signed
    // `DWORD`; `UiaRootObjectId` is negative.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the object id is the signed `DWORD` in the low 32 bits of `lParam`"
    )]
    let object_id = lparam.0 as i32;
    if object_id != UiaRootObjectId {
        return None;
    }
    let root = super::context::root_window(hwnd);
    let provider = super::context::with_runtime(root, |runtime| {
        let node = runtime.renderer.registry.id_for_hwnd(hwnd)?;
        let provider = if runtime.renderer.registry.get(node)?.hwnd() == hwnd {
            provider_for_node(runtime, root as usize, node)?
        } else {
            // A container's inner content window: structure, not semantics
            // (see `provider::StructureProvider`).
            StructureProvider { hwnd: hwnd as usize }.into()
        };
        runtime.renderer.accessibility.uia_mut().returned.insert(hwnd as usize);
        Some(provider)
    })
    .flatten()?;
    // SAFETY: `hwnd` is the live window this message was sent to, and
    // `wparam`/`lparam` are forwarded unchanged, as the function requires;
    // it AddRefs the provider it hands to UI Automation.
    Some(unsafe { UiaReturnRawElementProvider(HWND(hwnd.cast()), wparam, lparam, &provider) })
}

/// Posts [`WM_FRAMEWORK_UIA`] so queued notifications are raised on a later,
/// unnested turn of the loop.
pub(crate) fn schedule(window: windows_sys::Win32::Foundation::HWND) {
    // SAFETY: `window` is this runtime's live top-level window.
    let posted = unsafe { PostMessageW(window, WM_FRAMEWORK_UIA, 0, 0) } != 0;
    best_effort(posted, "PostMessageW(UIA)", "the notifications are raised with the next batch");
}

/// Drains the queue for the window whose runtime this is, creating the
/// providers the notifications are about, and sets the timer for the live
/// regions that wait. Runs inside the runtime borrow; [`raise`] runs after
/// it.
pub(crate) fn take_ready(runtime: &mut Runtime) -> Vec<Ready> {
    let window = runtime.window as usize;
    let uia = runtime.renderer.accessibility.uia_mut();
    let pending = std::mem::take(&mut uia.pending);
    let now = SystemClock.now();
    // After the property changes: a client that is told a region changed
    // reads it, and finds what those said.
    let spoken = uia.live.take_due(now);
    arm(runtime.window, uia.live.next_deadline().map(|due| due.saturating_sub(now)));
    // SAFETY: takes no arguments.
    let listening = unsafe { UiaClientsAreListening() }.as_bool();
    let mut ready = Vec::new();
    for item in pending {
        let (target, kind) = match item {
            Pending::Disconnect(provider) => {
                ready.push(Ready { provider, kind: ReadyKind::Disconnect });
                continue;
            }
            // Nobody is listening, so no event would be delivered; skipping
            // them avoids creating providers only to announce to no one.
            _ if !listening => continue,
            Pending::Property { target, property, old, new } => {
                (target, ReadyKind::Property { property, old, new })
            }
            Pending::ChildrenInvalidated(target) => (target, ReadyKind::ChildrenInvalidated),
        };
        if let Some(provider) = provider_for(runtime, target) {
            ready.push(Ready { provider, kind });
        }
    }
    // The event carries no text: the client reads the region, as it is now.
    for Announcement { node, element, .. } in spoken.into_iter().filter(|_| listening) {
        let hwnd = runtime.renderer.registry.get(node).map_or(0, |object| object.hwnd() as usize);
        if let Some(provider) = provider_for(runtime, Target { window, hwnd, node, element }) {
            ready.push(Ready { provider, kind: ReadyKind::LiveRegion });
            #[cfg(test)]
            {
                runtime.renderer.accessibility.uia_mut().announced += 1;
            }
        }
    }
    ready
}

fn provider_for(runtime: &mut Runtime, target: Target) -> Option<IRawElementProviderSimple> {
    if target.is_native() {
        provider_for_node(runtime, target.window, target.node)
    } else {
        element_provider(runtime, target)
    }
}

/// Sets the timer of `window` for the region that is announced next, `wait`
/// from now, or stops it when none waits.
fn arm(window: windows_sys::Win32::Foundation::HWND, wait: Option<std::time::Duration>) {
    let Some(wait) = wait else {
        super::message_loop::kill_timer(window, ANNOUNCE_TIMER_ID);
        return;
    };
    let wait = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX).max(1);
    // SAFETY: `window` is this runtime's live top-level window; a null
    // callback means `WM_TIMER` is posted to it.
    let armed = unsafe { SetTimer(window, ANNOUNCE_TIMER_ID, wait, None) } != 0;
    best_effort(armed, "SetTimer(announce)", "a live region is announced at its next change");
}

/// Raises drained notifications. Must run with no runtime borrowed.
pub(crate) fn raise(ready: Vec<Ready>) {
    for Ready { provider, kind } in ready {
        // Every raise is best effort: a client that went away between the
        // change and the notification is not an error in this application.
        // SAFETY: `provider` is a live provider this crate created;
        // variants are passed by reference for the duration of each call.
        let raised = unsafe {
            match kind {
                ReadyKind::Property { property, old, new } => {
                    UiaRaiseAutomationPropertyChangedEvent(&provider, property, &old, &new)
                }
                ReadyKind::LiveRegion => {
                    UiaRaiseAutomationEvent(&provider, UIA_LiveRegionChangedEventId)
                }
                ReadyKind::ChildrenInvalidated => {
                    // A children-invalidated notification on a window-hosted
                    // root carries no runtime id of its own; UI Automation
                    // uses the provider's.
                    let mut id = [0_i32; 0];
                    UiaRaiseStructureChangedEvent(
                        &provider,
                        StructureChangeType_ChildrenInvalidated,
                        id.as_mut_ptr(),
                        0,
                    )
                }
                // A node's provider has no runtime id of its own (UI
                // Automation derives it from the node's window), so it cannot
                // be looked up to disconnect and UI Automation answers
                // E_INVALIDARG; it drops the provider with its window. Found
                // by U38 re-review 1: a button its own Invoke removed.
                ReadyKind::Disconnect => UiaDisconnectProvider(&provider)
                    .or_else(|e| if e.code() == E_INVALIDARG { Ok(()) } else { Err(e) }),
            }
        };
        best_effort(
            raised.is_ok(),
            "UiaRaise*/UiaDisconnectProvider",
            "one notification is not delivered",
        );
    }
}

/// Tells UI Automation the window's providers are finished with, as
/// Microsoft documents a provider-hosting window must on `WM_DESTROY`
/// (`UiaReturnRawElementProvider` with all-null arguments), and disconnects
/// every provider the window created. No live region is waited for any more.
pub(crate) fn release_window(runtime: &mut Runtime) -> Vec<Ready> {
    arm(runtime.window, None);
    let uia = runtime.renderer.accessibility.uia_mut();
    uia.live = LiveAnnouncements::default();
    let mut ready: Vec<Ready> = uia
        .nodes
        .drain()
        .map(|(_, entry)| Ready { provider: entry.provider, kind: ReadyKind::Disconnect })
        .collect();
    ready.extend(
        uia.elements.drain().map(|(_, provider)| Ready { provider, kind: ReadyKind::Disconnect }),
    );
    for hwnd in uia.take_returned() {
        // SAFETY: the documented "release everything" call for a window
        // that returned a provider; `hwnd` may already be mid-destruction,
        // which the call tolerates.
        unsafe {
            UiaReturnRawElementProvider(
                HWND(hwnd as *mut core::ffi::c_void),
                WPARAM(0),
                LPARAM(0),
                None::<&IRawElementProviderSimple>,
            );
        }
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustnative_core::{
        AccessibilityRole, Application, ColumnStyle, Component, Event, LayoutStyle, Node, Rect,
        Size, SizeMode, Window, WindowId,
    };

    use super::super::harness::NativeHarness;

    /// A drawn node with two virtual elements.
    struct Chart;

    impl Component for Chart {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            let bar = |key: &str, left, top| {
                let info = AccessibilityInfo::new(AccessibilityRole::Button).name(key);
                VirtualElement::new(key, info, Rect::new(left, top, 50, 40))
            };
            let size = LayoutStyle::new().width(SizeMode::Fixed(200)).height(SizeMode::Fixed(60));
            let chart = Node::column_with_layout("chart", [], size, ColumnStyle::new());
            let info = AccessibilityInfo::new(AccessibilityRole::Canvas).name("Chart");
            Node::column(
                "root",
                [chart.with_accessibility(info.element(bar("a", 0, 0)).element(bar("b", 60, 10)))],
            )
        }
        fn update(&mut self, _: Event) {}
    }

    fn element(key: &str, children: Vec<VirtualElement>) -> VirtualElement {
        let mut info = AccessibilityInfo::new(AccessibilityRole::Button);
        for child in children {
            info = info.element(child);
        }
        VirtualElement::new(key, info, Rect::new(0, 0, 1, 1))
    }

    #[test]
    fn elements_are_located_with_their_parent_and_index() {
        let info = AccessibilityInfo::new(AccessibilityRole::Canvas)
            .element(element("a", vec![element("a1", vec![]), element("a2", vec![])]))
            .element(element("b", vec![]));
        assert_eq!(locate(&info, NodeId::from_key("b")), Some((None, 1)));
        assert_eq!(locate(&info, NodeId::from_key("a2")), Some((Some(NodeId::from_key("a")), 1)));
        assert_eq!(locate(&info, NodeId::from_key("zzz")), None);
        assert_eq!(children_of(&info, Some(NodeId::from_key("a"))).map(<[_]>::len), Some(2));
    }

    // L3-F30: each element a screen reader holds was searched for among all
    // of its node's.
    #[test]
    fn the_elements_a_node_lost_are_found_in_one_walk_of_those_it_has() {
        let name = |at: usize| format!("bar{at}");
        for bars in [1_000, 10_000] {
            // Every second one is inside the one before it, and the last is gone.
            let info = (0..bars - 1).step_by(2).fold(
                AccessibilityInfo::new(AccessibilityRole::Canvas),
                |info, at| {
                    let inside =
                        (at + 1 < bars - 1).then(|| element(&name(at + 1), vec![])).into_iter();
                    info.element(element(&name(at), inside.collect()))
                },
            );
            let view = Node::column("chart", []).with_accessibility(info);
            let snapshot = TreeSnapshot::from_node(&view).unwrap();
            let chart = NodeId::from_key("chart");
            let held: Vec<_> = (0..bars).map(|at| (chart, NodeId::from_key(&name(at)))).collect();
            let _earlier = rustnative_core::perf::take_visits();
            let lost = lost_elements(held.iter(), &HashSet::from([chart]), &snapshot);
            let visits = rustnative_core::perf::take_visits();
            assert_eq!(lost, [held[bars - 1]]);
            assert!(visits <= 2 * bars, "{visits} visits for {bars} elements");
            assert_eq!(lost_elements(held.iter(), &HashSet::new(), &snapshot), []);
        }
    }

    // L6-F25: bounds the application gave, at the edge of the coordinates.
    #[test]
    fn a_point_is_found_in_bounds_that_end_past_the_last_coordinate() {
        let info = AccessibilityInfo::new(AccessibilityRole::Button);
        let edge = Rect::new(i32::MAX - 1, 0, i32::MAX, 10);
        let elements = [VirtualElement::new("edge", info, edge)];
        assert_eq!(hit(&elements, Point::new(i32::MAX, 5)), Some(NodeId::from_key("edge")));
        assert_eq!(hit(&elements, Point::new(0, 5)), None);
    }

    // Found with L6-F70: an element's bounds are logical, UI Automation's points and
    // rectangles are the screen's pixels.
    #[test]
    fn a_virtual_element_is_where_it_was_drawn_at_every_scale() {
        let _forced = super::super::dpi::force_dpi(192);
        let mut application = Application::new(Chart, Window::new("Chart", Size::new(320, 200)));
        // SAFETY: `application` is declared first, so it outlives the harness.
        let harness = unsafe { NativeHarness::attach(&mut application) };
        let chart = harness.expect_control(WindowId::PRIMARY, "chart");
        let window = harness.hwnd(WindowId::PRIMARY) as usize;
        let node = NodeId::from_key("chart");
        let target = Target { window, hwnd: chart as usize, node, element: None };
        let origin = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        let origin = super::super::util::client_to_screen(chart, origin).unwrap();

        // Twice "b"'s logical middle; outside every element if taken as is.
        let found = element_at(&target, Point::new(origin.x + 170, origin.y + 60)).unwrap();
        // SAFETY: a live provider of this thread.
        let bounds = unsafe { found.BoundingRectangle() }.unwrap();
        let (x, y) = (f64::from(origin.x), f64::from(origin.y));
        let place = [bounds.left - x, bounds.top - y, bounds.width, bounds.height];
        assert_eq!(format!("{place:?}"), "[120.0, 20.0, 100.0, 80.0]");
    }
}
