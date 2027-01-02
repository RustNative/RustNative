//! What the inspector draws over a window: a view in front of all others,
//! which the mouse goes through and assistive technology does not know.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSGraphicsContext, NSView};
use objc2_foundation::{NSPoint, NSRect};
use rustnative_core::DrawList;

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeOverlay"]
    #[ivars = RefCell<DrawList>]
    #[derive(Debug)]
    pub(crate) struct RnOverlay;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for RnOverlay {}

    impl RnOverlay {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _at: NSPoint) -> Option<Retained<NSView>> {
            None
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            super::guarded("drawing the overlay", None, || (), || {
                if let Some(context) = NSGraphicsContext::currentContext() {
                    super::canvas::paint(&context.CGContext(), &self.ivars().borrow());
                }
            });
        }
    }
);

impl RnOverlay {
    /// One over all that is in `root`.
    pub(crate) fn over(root: &NSView, main: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(RefCell::default());
        // SAFETY: the superclass's own initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: root.bounds()] };
        this.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        root.addSubview(&this);
        this
    }

    /// How many outlines are in it.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> usize {
        let list = self.ivars().borrow();
        let outline = |command: &&rustnative_core::DrawCommand| {
            matches!(command, rustnative_core::DrawCommand::StrokeRect(..))
        };
        list.commands().iter().filter(outline).count()
    }

    /// Draws `list` from the next frame on.
    pub(crate) fn show(&self, list: &DrawList) {
        self.ivars().replace(list.clone());
        self.setNeedsDisplay(true);
    }
}
