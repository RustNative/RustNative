//! What assistive technology does to what the framework draws, and the
//! elements in it that no view realizes: the bars of a chart, the regions of
//! a canvas.
//!
//! The system tells what may be done by asking for each method whether it may
//! be called, so an element offers exactly what its node declared.

use std::cell::{Cell, RefCell};

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObjectProtocol, Sel};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel,
};
use objc2_app_kit::{NSAccessibility, NSAccessibilityElement, NSView};
use objc2_foundation::{NSArray, NSNumber, NSPoint, NSRect, NSSize, NSString};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind as Kind,
    AccessibleValue, Event, NodeId, Rect, Scalar, VirtualElement, WindowId,
};

use super::view::RnView;
use super::window::RnWindow;
use super::{Work, accessibility, guarded, node_of, post};

thread_local! {
    /// Whether it is the framework that says something of an element now, and
    /// not assistive technology, which calls the same methods.
    static TELLS: Cell<bool> = const { Cell::new(false) };
}

/// Runs `tell`, in which the framework says something of its elements.
pub(crate) fn telling<R>(tell: impl FnOnce() -> R) -> R {
    let outer = TELLS.replace(true);
    let told = tell();
    TELLS.set(outer);
    told
}

/// Whether the framework is saying it.
pub(crate) fn tells() -> bool {
    TELLS.get()
}

/// What may be done to an element, and what it is now.
#[derive(Debug, Clone, Default)]
pub(crate) struct Acts {
    kinds: Vec<Kind>,
    /// Its value and the size of a step, if that can be changed.
    range: Option<(f32, f32)>,
    expanded: Option<bool>,
    says: Says,
}

/// Which facts an element has. The system tells all that it was ever told,
/// whether they still hold or not, unless it may not ask.
#[allow(clippy::struct_excessive_bools, reason = "independent facts, not a state machine")]
#[derive(Debug, Clone, Copy, Default)]
struct Says {
    selected: bool,
    level: bool,
    position: bool,
    value: bool,
}

impl Acts {
    /// What `info` says may be done, unless it is `disabled`.
    pub(crate) fn of(info: &AccessibilityInfo, disabled: bool) -> Self {
        let says = Says {
            selected: info.selected_state().is_some(),
            level: info.stated_level().is_some(),
            position: info.position().is_some(),
            value: info.value().is_some(),
        };
        if disabled {
            return Self { says, expanded: info.expanded_state(), ..Self::default() };
        }
        let counts =
            matches!(info.role(), AccessibilityRole::Slider | AccessibilityRole::SpinButton)
                || info.supports(Kind::SetValue);
        let range = match info.value() {
            Some(AccessibleValue::Range { current, step, .. }) => Some((current.get(), step.get())),
            _ => None,
        };
        Self {
            kinds: info.actions().collect(),
            range: range.filter(|_| counts && !info.is_read_only()),
            expanded: info.expanded_state(),
            says,
        }
    }

    fn first(&self, kinds: &[(Kind, AccessibleAction)]) -> Option<AccessibleAction> {
        kinds.iter().find(|(kind, _)| self.kinds.contains(kind)).map(|(_, action)| action.clone())
    }

    /// What a press does.
    fn press(&self) -> Option<AccessibleAction> {
        let turn = if self.expanded == Some(true) {
            (Kind::Collapse, AccessibleAction::Collapse)
        } else {
            (Kind::Expand, AccessibleAction::Expand)
        };
        self.first(&[
            (Kind::Invoke, AccessibleAction::Invoke),
            (Kind::Toggle, AccessibleAction::Toggle),
            (Kind::Select, AccessibleAction::Select),
            turn,
        ])
    }

    /// What a step up does, or one down.
    fn step(&self, up: bool) -> Option<AccessibleAction> {
        let declared = if up {
            (Kind::Increment, AccessibleAction::Increment)
        } else {
            (Kind::Decrement, AccessibleAction::Decrement)
        };
        self.first(&[declared]).or_else(|| {
            let (current, step) = self.range?;
            let step = if step > 0.0 { step } else { 1.0 };
            let value = if up { current + step } else { current - step };
            Some(AccessibleAction::SetRangeValue(Scalar::new(value)))
        })
    }

    fn sets(&self) -> bool {
        self.range.is_some() || self.kinds.contains(&Kind::SetValue)
    }

    /// What giving it `value` does.
    fn set(&self, value: &AnyObject) -> Option<AccessibleAction> {
        if !self.sets() {
            return None;
        }
        if let Some(number) = value.downcast_ref::<NSNumber>() {
            return Some(AccessibleAction::SetRangeValue(Scalar::new(number.as_f32())));
        }
        let text = value.downcast_ref::<NSString>()?.to_string();
        if self.range.is_some() {
            return text.trim().parse().ok().map(Scalar::new).map(AccessibleAction::SetRangeValue);
        }
        Some(AccessibleAction::SetValue(text))
    }

    /// Whether `method` may be called; `None` leaves that to the system.
    fn allows(&self, method: Sel) -> Option<bool> {
        let has = |kind| self.kinds.contains(&kind);
        if method == sel!(accessibilityPerformPress) {
            Some(self.press().is_some())
        } else if method == sel!(accessibilityPerformIncrement) {
            Some(self.step(true).is_some())
        } else if method == sel!(accessibilityPerformDecrement) {
            Some(self.step(false).is_some())
        } else if method == sel!(setAccessibilityValue:) {
            Some(self.sets())
        } else if method == sel!(setAccessibilityExpanded:) {
            Some(has(Kind::Expand) || has(Kind::Collapse))
        } else if method == sel!(setAccessibilitySelected:) {
            Some(has(Kind::Select))
        } else if method == sel!(isAccessibilityExpanded) {
            Some(self.expanded.is_some())
        } else if method == sel!(isAccessibilitySelected) {
            Some(self.says.selected)
        } else if method == sel!(accessibilityDisclosureLevel) {
            Some(self.says.level)
        } else if method == sel!(accessibilityIndex) {
            Some(self.says.position)
        } else if method == sel!(accessibilityMinValue) || method == sel!(accessibilityMaxValue) {
            Some(self.says.value)
        } else {
            None
        }
    }
}

/// An element that assistive technology can act on.
pub(crate) trait Actor {
    /// What may be done to it.
    fn acts(&self) -> &RefCell<Acts>;
    /// The window it is in, its node, and which of the node's elements it is.
    fn place(&self) -> Option<(WindowId, NodeId, Option<NodeId>)>;
    /// The view that it is, or is in.
    fn host(&self) -> Option<Retained<RnView>>;

    /// Whether a window is open that is modal to its own.
    fn is_under(&self) -> bool {
        let window = self.host().and_then(|host| host.window());
        window
            .is_some_and(|window| window.downcast_ref::<RnWindow>().is_some_and(RnWindow::is_under))
    }

    /// Has the component do what `which` says, if it can be done.
    fn ask(&self, which: impl FnOnce(&Acts) -> Option<AccessibleAction>) -> bool {
        guarded(
            "an action of assistive technology",
            None,
            || false,
            || {
                if self.is_under() {
                    return false;
                }
                let action = which(&self.acts().borrow());
                let (Some(action), Some((window, target, element))) = (action, self.place()) else {
                    return false;
                };
                let event = Event::AccessibilityAction { target, element, action };
                post(Work::Event(window, event));
                true
            },
        )
    }

    fn pressed(&self) -> bool {
        self.ask(Acts::press)
    }

    fn stepped(&self, up: bool) -> bool {
        self.ask(|acts| acts.step(up))
    }

    fn set(&self, value: Option<&AnyObject>) {
        self.ask(|acts| acts.set(value?));
    }

    fn turned(&self, open: bool) {
        self.ask(|acts| {
            acts.first(&[if open {
                (Kind::Expand, AccessibleAction::Expand)
            } else {
                (Kind::Collapse, AccessibleAction::Collapse)
            }])
        });
    }

    fn chosen(&self) {
        self.ask(|acts| acts.first(&[(Kind::Select, AccessibleAction::Select)]));
    }

    fn allowed(&self, method: Sel) -> Option<bool> {
        if self.is_under() {
            return Acts::default().allows(method);
        }
        self.acts().borrow().allows(method)
    }
}

#[derive(Debug)]
pub(crate) struct Ivars {
    id: NodeId,
    host: Weak<RnView>,
    /// Where it is, in the host.
    bounds: Cell<Rect>,
    acts: RefCell<Acts>,
    inside: RefCell<Vec<Retained<RnElement>>>,
}

define_class!(
    // SAFETY: `NSAccessibilityElement` asks nothing of a subclass that this
    // one does not do, and it has no `Drop`.
    #[unsafe(super(NSAccessibilityElement))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeElement"]
    // (In a box: an id is 16 bytes wide, and the runtime aligns no ivar so.)
    #[ivars = Box<Ivars>]
    #[derive(Debug)]
    pub(crate) struct RnElement;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for RnElement {}

    impl RnElement {
        #[unsafe(method(accessibilityFrame))]
        fn frame(&self) -> NSRect {
            // Asked each time: the window moves, and what it is in scrolls.
            self.ivars()
                .host
                .load()
                .map_or(NSRect::ZERO, |host| on_screen(&host, self.ivars().bounds.get()))
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            self.pressed()
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn perform_increment(&self) -> bool {
            self.stepped(true)
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn perform_decrement(&self) -> bool {
            self.stepped(false)
        }

        #[unsafe(method(setAccessibilityValue:))]
        fn set_value(&self, value: Option<&AnyObject>) {
            if tells() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilityValue: value] }
            } else {
                self.set(value);
            }
        }

        #[unsafe(method(setAccessibilityExpanded:))]
        fn set_expanded(&self, expanded: bool) {
            if tells() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilityExpanded: expanded] }
            } else {
                self.turned(expanded);
            }
        }

        #[unsafe(method(setAccessibilitySelected:))]
        fn set_selected(&self, selected: bool) {
            if tells() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilitySelected: selected] }
            } else if selected {
                self.chosen();
            }
        }

        #[unsafe(method(isAccessibilitySelectorAllowed:))]
        fn is_allowed(&self, method: Sel) -> bool {
            self.allowed(method).unwrap_or_else(|| {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), isAccessibilitySelectorAllowed: method] }
            })
        }
    }
);

// SAFETY: its superclass conforms to the protocol, and so it does.
unsafe impl NSAccessibility for RnElement {}

impl Actor for RnElement {
    fn acts(&self) -> &RefCell<Acts> {
        &self.ivars().acts
    }

    fn place(&self) -> Option<(WindowId, NodeId, Option<NodeId>)> {
        let host = self.ivars().host.load()?;
        Some((host.window_id(), node_of(&host)?, Some(self.ivars().id)))
    }

    fn host(&self) -> Option<Retained<RnView>> {
        self.ivars().host.load()
    }
}

impl Actor for RnView {
    fn acts(&self) -> &RefCell<Acts> {
        self.accessible_acts()
    }

    fn place(&self) -> Option<(WindowId, NodeId, Option<NodeId>)> {
        Some((self.window_id(), node_of(self)?, None))
    }

    fn host(&self) -> Option<Retained<RnView>> {
        Some(self.retain())
    }
}

/// `bounds`, a place in `host`, on the screen.
fn on_screen(host: &RnView, bounds: Rect) -> NSRect {
    let view: &NSView = host;
    let place = NSRect::new(
        NSPoint::new(f64::from(bounds.x), f64::from(bounds.y)),
        NSSize::new(f64::from(bounds.width), f64::from(bounds.height)),
    );
    view.window().map_or(NSRect::ZERO, |window| {
        window.convertRectToScreen(view.convertRect_toView(place, None))
    })
}

impl RnElement {
    fn new(id: NodeId, host: &Retained<RnView>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Box::new(Ivars {
            id,
            host: Weak::from_retained(host),
            bounds: Cell::new(Rect::new(0, 0, 0, 0)),
            acts: RefCell::default(),
            inside: RefCell::default(),
        }));
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Elements for `declared` under `parent`, of those in `before` where they
/// are the same: a screen reader that is at one stays there.
pub(crate) fn elements(
    declared: &[VirtualElement],
    before: &[Retained<RnElement>],
    host: &Retained<RnView>,
    parent: &AnyObject,
    disabled: bool,
) -> Vec<Retained<RnElement>> {
    let kept: std::collections::HashMap<NodeId, &Retained<RnElement>> =
        before.iter().map(|element| (element.ivars().id, element)).collect();
    declared
        .iter()
        .map(|declared| {
            let element = kept.get(&declared.id()).map_or_else(
                || RnElement::new(declared.id(), host, MainThreadMarker::from(&**host)),
                |element| (*element).clone(),
            );
            let (ivars, info) = (element.ivars(), declared.info());
            ivars.bounds.set(declared.bounds());
            ivars.acts.replace(Acts::of(info, disabled));
            // SAFETY: a view or an element, which both are accessible. The
            // element does not hold on to it.
            unsafe { element.setAccessibilityParent(Some(parent)) };
            accessibility::describe(&element, info, disabled);
            let before = ivars.inside.take();
            let inside = elements(info.elements(), &before, host, &element, disabled);
            // SAFETY: each child is an accessible element.
            unsafe { element.setAccessibilityChildren(Some(&listed(&inside))) };
            ivars.inside.replace(inside);
            element
        })
        .collect()
}

/// `elements` as the system wants children.
pub(crate) fn listed(elements: &[Retained<RnElement>]) -> Retained<NSArray> {
    let all: Vec<Retained<AnyObject>> =
        elements.iter().map(|element| Retained::into_super(element.clone()).into()).collect();
    NSArray::from_retained_slice(&all)
}

/// The deepest of `elements` that `at` is in, a place in their host. Those
/// that come later are in front.
pub(crate) fn element_at(
    elements: &[Retained<RnElement>],
    at: NSPoint,
) -> Option<Retained<RnElement>> {
    let found = elements.iter().rev().find(|element| {
        let Rect { x, y, width, height } = element.ivars().bounds.get();
        let inside = |at: f64, from: i32, length: i32| {
            at >= f64::from(from) && at < f64::from(from) + f64::from(length)
        };
        inside(at.x, x, width) && inside(at.y, y, height)
    })?;
    element_at(&found.ivars().inside.borrow(), at).or_else(|| Some(found.clone()))
}
