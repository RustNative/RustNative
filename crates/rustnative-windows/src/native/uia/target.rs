//! What a UI Automation provider stands for — a node, or a virtual element
//! inside one — and how it reads that node's *current* state.
//!
//! A provider never caches a node's semantics. Assistive technology can
//! hold an element for as long as it likes, and the component tree
//! re-renders underneath it, so every property read and every pattern
//! call resolves the target afresh through the window's `Runtime`. A target
//! whose node (or element) no longer exists answers
//! `UIA_E_ELEMENTNOTAVAILABLE`, which is UI Automation's contract for
//! exactly that situation.

use rustnative_core::{
    AccessibilityInfo, AccessibleAction, Control, Event, NodeId, NodeKind, Rect,
};
use windows::Win32::Foundation::E_FAIL;
use windows::core::{Error, HRESULT, Result};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::GA_PARENT;

use super::super::context::{ancestor, window_state, with_runtime};
use super::super::dpi::on_screen;
use super::super::runtime::Runtime;

/// `UIA_E_ELEMENTNOTAVAILABLE` (`0x80040201`), as the signed value an
/// `HRESULT` stores.
pub(crate) const UIA_E_ELEMENTNOTAVAILABLE: HRESULT = HRESULT(-2_147_220_991);
/// `UIA_E_ELEMENTNOTENABLED` (`0x80040200`).
pub(crate) const UIA_E_ELEMENTNOTENABLED: HRESULT = HRESULT(-2_147_220_992);
/// `UIA_E_INVALIDOPERATION` (`0x80131509`).
pub(crate) const UIA_E_INVALIDOPERATION: HRESULT = HRESULT(-2_146_233_079);

/// A node (and optionally one of its virtual elements), addressed by the
/// top-level window whose `Runtime` owns it.
///
/// Handles are stored as integers because a COM object must not assume
/// which thread drops it; they are only ever used again on the UI thread,
/// inside provider calls that COM marshals there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    pub(crate) window: usize,
    pub(crate) hwnd: usize,
    pub(crate) node: NodeId,
    pub(crate) element: Option<NodeId>,
    /// Whether this is a spinner's field, an element beside the node's own
    /// (see `subclass::answers_for`).
    pub(crate) is_field: bool,
}

/// An `EDIT` this crate answers for, by what its text is to the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    Text,
    /// A spinner's count.
    Number,
}

/// What a person could do with a node now.
///
/// It is asked of the window of the node, which for a spinner is its field:
/// the arrows are disabled at a count they cannot step from, which can still
/// be set.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reach {
    /// Whether they could use it: a node disabled by itself is not, nor a
    /// window disabled by itself or an ancestor (an open modal dialog
    /// disables its owner, and `node.disabled` does not see that). What a
    /// client is told and what [`Target::actionable`] refuses are this one
    /// answer.
    pub(crate) enabled: bool,
    /// Whether they could see its window.
    pub(crate) shown: bool,
}

/// A target's current semantics, read out of the runtime.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    /// The accessibility metadata of the node, or of the element.
    pub(crate) info: AccessibilityInfo,
    /// The owning node's kind (an element is always "custom").
    pub(crate) kind: NodeKind,
    /// Whether the target is a system control's window this crate answers
    /// for (`subclass::answers_for`).
    pub(crate) answered: bool,
    /// What such a window shows, if its node is a [`Control`].
    pub(crate) control: Option<Control>,
    /// Which `EDIT` the target is, if it is one.
    pub(crate) edit: Option<Edit>,
    pub(crate) reach: Reach,
    /// Whether the target is a masked text input, whose contents no reader
    /// is told (L6-F28).
    pub(crate) masked: bool,
    /// The owning node's text (a text input's contents), unless masked.
    pub(crate) text: Option<String>,
    /// The computed accessible name (see `AccessibilityTree::name_of`).
    pub(crate) name: Option<String>,
    /// For an element: its bounds in screen coordinates.
    pub(crate) screen_bounds: Option<Rect>,
}

impl Target {
    /// Whether this target is backed by its own native window (as opposed
    /// to being a virtual element inside one).
    pub(crate) const fn is_native(&self) -> bool {
        self.element.is_none()
    }

    /// The same node, addressed as a different element (or as itself).
    pub(crate) const fn with_element(self, element: Option<NodeId>) -> Self {
        Self { element, ..self }
    }

    /// Runs `f` against the window's runtime, or reports the element as
    /// gone if the window is.
    pub(crate) fn with_runtime<R>(&self, f: impl FnOnce(&mut Runtime) -> Result<R>) -> Result<R> {
        with_runtime(self.window as HWND, f)
            .unwrap_or_else(|| Err(Error::from_hresult(UIA_E_ELEMENTNOTAVAILABLE)))
    }

    /// Reads the target's current semantics.
    pub(crate) fn resolve(&self) -> Result<Resolved> {
        let target = *self;
        self.with_runtime(|runtime| {
            target.resolve_in(runtime).ok_or_else(|| Error::from_hresult(UIA_E_ELEMENTNOTAVAILABLE))
        })
    }

    /// [`Self::resolve`], refusing a target a person could not act on now.
    ///
    /// Every pattern operation goes through here, so assistive technology
    /// can do nothing mouse and keyboard cannot: what is not
    /// [`Reach::enabled`] and a hidden window are refused. UI Automation
    /// does not filter these for a provider (it refuses only a disabled
    /// window's Value before asking).
    pub(crate) fn actionable(&self) -> Result<Resolved> {
        let resolved = self.resolve()?;
        if !resolved.reach.enabled {
            return Err(Error::from_hresult(UIA_E_ELEMENTNOTENABLED));
        }
        if !resolved.reach.shown {
            return Err(invalid_operation());
        }
        Ok(resolved)
    }

    /// [`Self::resolve`], for a caller already holding the runtime.
    pub(crate) fn resolve_in(&self, runtime: &Runtime) -> Option<Resolved> {
        let node = runtime.renderer.snapshot.get(self.node)?;
        let window = runtime.renderer.registry.get(self.node)?.hwnd();
        let mut reach = reachable(window);
        reach.enabled &= !node.disabled;
        let Some(element_id) = self.element else {
            let control = node.control.as_ref();
            let answered = super::subclass::answers_for(node.kind, control);
            let edit = if self.is_field {
                Some(Edit::Number)
            } else {
                super::subclass::is_edit(node.kind, control).then_some(Edit::Text)
            };
            return Some(Resolved {
                info: node.accessibility.clone(),
                kind: node.kind,
                answered,
                control: super::subclass::answered(node).cloned(),
                edit,
                reach,
                masked: node.masked,
                text: node.told_text().map(ToOwned::to_owned),
                // A client told that a live region changed reads its name.
                name: runtime
                    .renderer
                    .accessibility
                    .tree()
                    .live_name_of(&runtime.renderer.snapshot, self.node),
                screen_bounds: None,
            });
        };
        let element = node.accessibility.find_element(element_id)?;
        Some(Resolved {
            info: element.info().clone(),
            kind: node.kind,
            answered: false,
            control: None,
            edit: None,
            reach,
            masked: false,
            text: None,
            name: element.info().name_hint().map(ToOwned::to_owned),
            screen_bounds: on_screen(&runtime.renderer, self.node, element.bounds()),
        })
    }

    /// Delivers an assistive-technology action to the owning component.
    pub(crate) fn act(&self, action: AccessibleAction) -> Result<()> {
        let target = *self;
        self.with_runtime(|runtime| {
            if runtime.dispatch_or_quit(Event::AccessibilityAction {
                target: target.node,
                element: target.element,
                action,
            }) {
                Ok(())
            } else {
                Err(Error::from_hresult(E_FAIL))
            }
        })
    }
}

/// Whether `hwnd` and every window above it are enabled, and whether it is
/// shown (`IsWindowVisible` already looks at its ancestors).
pub(crate) fn reachable(hwnd: HWND) -> Reach {
    let (_, shown) = window_state(hwnd);
    let mut current = hwnd;
    while !current.is_null() {
        if !window_state(current).0 {
            return Reach { enabled: false, shown };
        }
        current = ancestor(current, GA_PARENT);
    }
    Reach { enabled: true, shown }
}

/// An `Err` meaning "this operation is not available on this element".
pub(crate) fn invalid_operation() -> Error {
    Error::from_hresult(UIA_E_INVALIDOPERATION)
}
