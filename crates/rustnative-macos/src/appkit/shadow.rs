//! The shadows around a box: a view of their own behind it.
//!
//! A box that clips its content cannot draw outside itself, so what it casts
//! is drawn by a view behind it that is as much larger as the shadows reach.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSGraphicsContext, NSView};
use objc2_core_graphics::{CGContext, CGPathDrawingMode};
use objc2_foundation::{NSPoint, NSRect};

use super::styling::{Look, shadow_path};
use super::view::{cast, grown};

#[derive(Debug, Default)]
pub(crate) struct Ivars {
    look: RefCell<Look>,
}

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeShadow"]
    #[ivars = Ivars]
    #[derive(Debug)]
    pub(crate) struct Shadow;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Shadow {}

    impl Shadow {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _at: NSPoint) -> Option<Retained<NSView>> {
            None
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            super::guarded("drawing a shadow", None, || (), || self.draw());
        }
    }
);

impl Shadow {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn set_look(&self, look: &Look) {
        if *self.ivars().look.borrow() != *look {
            self.ivars().look.replace(look.clone());
            self.setNeedsDisplay(true);
        }
    }

    /// Goes behind a box at `frame` in the same container.
    pub(crate) fn surround(&self, frame: NSRect) {
        let reach = self.ivars().look.borrow().reach();
        self.setFrame(grown(frame, reach, 0.0));
    }

    fn draw(&self) {
        let Some(context) = NSGraphicsContext::currentContext() else { return };
        let context = context.CGContext();
        let look = self.ivars().look.borrow();
        let (reach, bounds) = (look.reach(), self.bounds());
        let of = grown(bounds, -reach, 0.0);
        let radius = look.radius_within(of.size);
        // Nothing under the box itself, which may be translucent.
        CGContext::add_rect(Some(&context), bounds);
        CGContext::add_path(Some(&context), Some(&shadow_path(of, radius, 0.0)));
        CGContext::eo_clip(Some(&context));
        // The first is in front.
        for layer in look.shadow.iter().filter(|layer| !layer.inset).rev() {
            CGContext::save_g_state(Some(&context));
            // Aside, out of the view: only what it casts lands here.
            let aside = 2.0 * bounds.size.width;
            cast(&context, layer, aside);
            let path = shadow_path(grown(of, 0.0, -aside), radius, layer.spread.to_f64());
            CGContext::add_path(Some(&context), Some(&path));
            CGContext::draw_path(Some(&context), CGPathDrawingMode::Fill);
            CGContext::restore_g_state(Some(&context));
        }
    }
}
