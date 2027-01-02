//! `RnSurface`: the view that an application's own renderer draws in
//! (`rustnative_apple::surface`). It fills the box of its node.

use std::cell::{Cell, OnceCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView, NSViewLayerContentsRedrawPolicy};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::CALayer;
use rustnative_apple::surface::Placed;
use rustnative_core::{Scalar, Size, SurfaceId, WindowId};

use super::{Own, Work, guarded, post_later, view};

#[derive(Debug)]
pub(crate) struct Ivars {
    window: WindowId,
    /// What its component was told last: pixels, and how many make a point.
    told: Cell<Option<(Size, f64)>>,
}

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeSurface"]
    #[ivars = Ivars]
    #[derive(Debug)]
    pub(crate) struct RnSurface;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for RnSurface {}

    impl RnSurface {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            // (Quartz Core, which every view needs, has the class.)
            AnyClass::get(c"CAMetalLayer").map_or_else(CALayer::new, |metal| {
                // SAFETY: a kind of layer, made by its own constructor.
                unsafe { msg_send![metal, layer] }
            })
        }

        /// The renderer draws, and the system nothing.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        /// The mouse is at the node that it is in.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _at: NSPoint) -> Option<Retained<NSView>> {
            None
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the superclass's own method, given its own argument.
            let () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.changed();
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn did_move_to_window(&self) {
            // SAFETY: the superclass's own method.
            let () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            self.changed();
        }

        /// It is on another display.
        #[unsafe(method(viewDidChangeBackingProperties))]
        fn did_change_backing(&self) {
            // SAFETY: as above.
            let () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
            self.changed();
        }
    }
);

/// A surface of a node, until this is dropped.
#[derive(Debug)]
pub(crate) struct Drawable {
    pub(crate) view: Retained<RnSurface>,
    placed: OnceCell<Placed>,
}

impl Drawable {
    /// One that fills `around`, which is in `window`.
    pub(crate) fn within(around: &NSView, window: WindowId, mtm: MainThreadMarker) -> Self {
        let ivars = Ivars { window, told: Cell::new(None) };
        let this = RnSurface::alloc(mtm).set_ivars(ivars);
        // SAFETY: the superclass's own initializer.
        let view: Retained<RnSurface> =
            unsafe { msg_send![super(this), initWithFrame: around.bounds()] };
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
        view.setWantsLayer(true);
        around.setAutoresizesSubviews(true);
        around.addSubview(&view);
        let placed = OnceCell::new();
        if let Some(layer) = view.layer() {
            let object = Retained::into_super(Retained::into_super(Retained::into_super(
                Retained::into_super(view.clone()),
            )));
            drop(placed.set(Placed::new(object, &layer, mtm)));
        }
        Self { view, placed }
    }

    pub(crate) fn id(&self) -> Option<SurfaceId> {
        self.placed.get().map(Placed::id)
    }
}

impl RnSurface {
    pub(crate) fn window_id(&self) -> WindowId {
        self.ivars().window
    }

    fn changed(&self) {
        guarded(
            "a surface's size",
            Some(self.window_id()),
            || (),
            || {
                post_later(Work::Own(Own::SurfaceResized(self.retain())));
            },
        );
    }

    /// Gives its layer the size and the scale it has now. Returns them, in
    /// pixels, if they are others than before.
    pub(crate) fn fit(&self) -> Option<(Size, Scalar)> {
        let scale = self.window()?.backingScaleFactor();
        let NSRect { size, .. } = self.bounds();
        if size.width < 1.0 || size.height < 1.0 {
            return None;
        }
        let pixels = Size::new(view::whole(size.width * scale), view::whole(size.height * scale));
        if self.ivars().told.replace(Some((pixels, scale))) == Some((pixels, scale)) {
            return None;
        }
        let layer = self.layer()?;
        layer.setContentsScale(scale);
        let drawable = NSSize::new(f64::from(pixels.width), f64::from(pixels.height));
        // SAFETY: `make_backing_layer` made a Metal layer, which has this
        // method; if the system had none, this asks first.
        unsafe {
            if msg_send![&layer, respondsToSelector: objc2::sel!(setDrawableSize:)] {
                let () = msg_send![&layer, setDrawableSize: drawable];
            }
        }
        #[allow(clippy::cast_possible_truncation, reason = "a display's scale, 1 to 3")]
        let scale = Scalar::new(scale as f32);
        Some((pixels, scale))
    }
}
