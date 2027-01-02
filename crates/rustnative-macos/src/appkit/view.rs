//! `RnView`: the view that holds what the framework places, and paints what a
//! style says of a box.
//!
//! It lays nothing out and knows no Auto Layout: the portable engine gives
//! every child its frame, counted from the top left. A container is one; so
//! are a canvas, a surface's host, and the box around a control whose style
//! the system's own control cannot show.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{
    AllocAnyThread as _, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _,
    define_class, msg_send,
};
use objc2_app_kit::{
    NSCursor, NSEvent, NSGraphicsContext, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_core_graphics::{CGContext, CGPathDrawingMode};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use rustnative_core::{ControlState, Cursor, DrawList, Size, WindowId};

use super::styling::{Look, Looks, cg_color, shadow_path};
use super::{canvas, guarded, post};

/// What a view tells when its size changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tells {
    /// Nobody.
    Nothing,
    /// The window, whose tree is laid out again.
    Window,
    /// The surface drawn in it.
    Surface,
}

#[derive(Debug)]
pub(crate) struct Ivars {
    window: Cell<WindowId>,
    tells: Cell<Tells>,
    looks: RefCell<Looks>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    focused: Cell<bool>,
    disabled: Cell<bool>,
    focusable: Cell<bool>,
    cursor: Cell<Option<Cursor>>,
    list: RefCell<DrawList>,
}

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeView"]
    // (In a box: an id is 16 bytes wide, and the runtime aligns no ivar so.)
    #[ivars = Box<Ivars>]
    #[derive(Debug)]
    pub(crate) struct RnView;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for RnView {}

    impl RnView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            self.ivars().focusable.get()
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let before = self.frame().size;
            // SAFETY: the superclass's own method, given its own argument.
            unsafe { msg_send![super(self), setFrameSize: size] }
            if before != size {
                self.resized();
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guarded("drawing a view", Some(self.ivars().window.get()), || (), || self.draw());
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), updateTrackingAreas] }
            self.follow_pointer();
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_state(&self.ivars().hovered, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_state(&self.ivars().hovered, false);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), resetCursorRects] }
            if let Some(cursor) = self.ivars().cursor.get() {
                self.addCursorRect_cursor(self.visibleRect(), &native_cursor(cursor));
            }
        }
    }
);

impl RnView {
    pub(crate) fn new(window: WindowId, tells: Tells, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Box::new(Ivars {
            window: Cell::new(window),
            tells: Cell::new(tells),
            looks: RefCell::default(),
            hovered: Cell::new(false),
            pressed: Cell::new(false),
            focused: Cell::new(false),
            disabled: Cell::new(false),
            focusable: Cell::new(false),
            cursor: Cell::new(None),
            list: RefCell::default(),
        }));
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    /// The window it is in.
    pub(crate) fn window_id(&self) -> WindowId {
        self.ivars().window.get()
    }

    fn resized(&self) {
        let window = self.window_id();
        match self.ivars().tells.get() {
            Tells::Nothing => {}
            Tells::Window => post(super::Work::Resized(window, size_of(self.bounds().size))),
            Tells::Surface => {
                super::post_later(super::Work::Own(super::Own::SurfaceResized(window)));
            }
        }
    }

    /// Whether it may have the keyboard.
    pub(crate) fn set_focusable(&self, focusable: bool) {
        self.ivars().focusable.set(focusable);
    }

    /// The pointer's shape over it.
    pub(crate) fn set_cursor(&self, cursor: Option<Cursor>) {
        if self.ivars().cursor.replace(cursor) != cursor
            && let Some(window) = self.window()
        {
            window.invalidateCursorRectsForView(self);
        }
    }

    /// Draws `list` from the next frame on, if it is another than now.
    pub(crate) fn set_draw_list(&self, list: &DrawList) {
        let changed = *self.ivars().list.borrow() != *list;
        if changed {
            self.ivars().list.replace(list.clone());
            self.setNeedsDisplay(true);
        }
    }

    /// Looks as `looks` says in each state.
    pub(crate) fn set_looks(&self, looks: Looks) {
        if *self.ivars().looks.borrow() == looks {
            return;
        }
        let tracked = self.ivars().looks.borrow().reacts();
        let tracks = looks.reacts();
        self.ivars().looks.replace(looks);
        if tracked != tracks {
            self.follow_pointer();
        }
        self.show_look();
    }

    /// What it looks like now.
    pub(crate) fn look(&self) -> Look {
        self.ivars().looks.borrow().of(self.state()).clone()
    }

    /// The state its look is for.
    pub(crate) fn state(&self) -> ControlState {
        let ivars = self.ivars();
        if ivars.disabled.get() {
            ControlState::Disabled
        } else if ivars.pressed.get() {
            ControlState::Pressed
        } else if ivars.hovered.get() {
            ControlState::Hovered
        } else if ivars.focused.get() {
            ControlState::Focused
        } else {
            ControlState::Normal
        }
    }

    fn set_state(&self, state: &Cell<bool>, on: bool) {
        if state.replace(on) != on && self.ivars().looks.borrow().reacts() {
            self.show_look();
            // What is in the box takes its text colour and font from it.
            post(super::Work::Own(super::Own::StateChanged(self.retain())));
        }
    }

    pub(crate) fn set_pressed(&self, pressed: bool) {
        self.set_state(&self.ivars().pressed, pressed);
    }

    pub(crate) fn set_focused(&self, focused: bool) {
        self.set_state(&self.ivars().focused, focused);
    }

    /// Whether it looks as one that cannot be used. The caller paints what is
    /// in it.
    pub(crate) fn set_disabled(&self, disabled: bool) {
        if self.ivars().disabled.replace(disabled) != disabled {
            self.show_look();
        }
    }

    /// Hears the pointer come and go while its look depends on that.
    fn follow_pointer(&self) {
        for area in self.trackingAreas() {
            self.removeTrackingArea(&area);
        }
        if !self.ivars().looks.borrow().reacts() {
            return;
        }
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveInActiveApp
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: the owner is this view, which the area does not outlive:
        // it is one of the view's own.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&area);
    }

    /// Gives the layer what the look says of the box. Shadows inside it are
    /// drawn (`draw`), and those around it are another view's
    /// (`super::shadow`).
    fn show_look(&self) {
        let look = self.look();
        if look.is_plain() && self.layer().is_none() {
            return;
        }
        self.setWantsLayer(true);
        if let Some(layer) = self.layer() {
            layer.setBackgroundColor(look.background.map(cg_color).as_deref());
            layer.setBorderColor(look.border.map(cg_color).as_deref());
            layer.setBorderWidth(if look.border.is_some() { 1.0 } else { 0.0 });
            layer.setCornerRadius(look.radius_within(self.bounds().size));
        }
        self.setNeedsDisplay(true);
    }

    /// Fits what the look says of the corners to the size it has now.
    pub(crate) fn fit_look(&self) {
        if let Some(layer) = self.layer() {
            layer.setCornerRadius(self.look().radius_within(self.bounds().size));
        }
    }

    fn draw(&self) {
        let Some(context) = NSGraphicsContext::currentContext() else { return };
        let context = context.CGContext();
        let look = self.look();
        for layer in look.shadow.iter().filter(|layer| layer.inset) {
            draw_inset_shadow(&context, self.bounds(), &look, layer);
        }
        canvas::paint(&context, &self.ivars().list.borrow());
    }
}

/// Draws one shadow inside `bounds`, as the edge of a hole casts it.
fn draw_inset_shadow(
    context: &CGContext,
    bounds: NSRect,
    look: &Look,
    layer: &rustnative_core::ShadowLayer,
) {
    let radius = look.radius_within(bounds.size);
    CGContext::save_g_state(Some(context));
    let clip = shadow_path(bounds, radius, 0.0);
    CGContext::add_path(Some(context), Some(&clip));
    CGContext::clip(Some(context));
    // A plate far larger than the box with a hole in it, filled aside: only
    // what it casts is seen.
    let spread = layer.spread.to_f64();
    let reach = layer.blur.to_f64().abs()
        + spread.abs()
        + layer.x.to_f64().abs()
        + layer.y.to_f64().abs()
        + 10.0;
    let aside = bounds.size.width + 4.0 * reach;
    cast(context, layer, aside);
    CGContext::add_rect(Some(context), grown(bounds, reach, -aside));
    let hole = shadow_path(grown(bounds, 0.0, -aside), radius, -spread);
    CGContext::add_path(Some(context), Some(&hole));
    CGContext::draw_path(Some(context), CGPathDrawingMode::EOFill);
    CGContext::restore_g_state(Some(context));
}

/// `rect` with `by` more on each side, moved `aside` to the right.
pub(super) fn grown(rect: NSRect, by: f64, aside: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.origin.x - by + aside, rect.origin.y - by),
        NSSize::new(rect.size.width + 2.0 * by, rect.size.height + 2.0 * by),
    )
}

const fn opaque(color: rustnative_core::Color) -> rustnative_core::Color {
    rustnative_core::Color::rgb(color.red, color.green, color.blue)
}

/// Has what is filled next, `aside` to the left of where it belongs, cast
/// `layer`'s shadow where it does. A shadow's offset is not the view's to
/// flip: its y grows upwards.
pub(super) fn cast(context: &CGContext, layer: &rustnative_core::ShadowLayer, aside: f64) {
    CGContext::set_shadow_with_color(
        Some(context),
        NSSize::new(layer.x.to_f64() + aside, -layer.y.to_f64()),
        layer.blur.to_f64(),
        Some(&cg_color(layer.color)),
    );
    // What casts it is opaque: the shadow's own colour has the alpha.
    CGContext::set_fill_color_with_color(Some(context), Some(&cg_color(opaque(layer.color))));
}

/// `size` in whole points.
pub(crate) fn size_of(size: NSSize) -> Size {
    Size::new(whole(size.width), whole(size.height))
}

/// `length` in whole points, and no less than none.
pub(crate) fn whole(length: f64) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "`as` holds a length past the range at its end, which is what is wanted"
    )]
    let whole = length.round() as u32;
    whole
}

fn native_cursor(cursor: Cursor) -> Retained<NSCursor> {
    match cursor {
        Cursor::Pointer => NSCursor::pointingHandCursor(),
        Cursor::Text => NSCursor::IBeamCursor(),
        Cursor::Crosshair => NSCursor::crosshairCursor(),
        Cursor::Move => NSCursor::openHandCursor(),
        Cursor::NotAllowed => NSCursor::operationNotAllowedCursor(),
        Cursor::ResizeVertical => NSCursor::rowResizeCursor(),
        Cursor::ResizeHorizontal => NSCursor::columnResizeCursor(),
        // The system shows by itself that an application is busy, and has no
        // cursor for it or for help to give out.
        Cursor::Wait | Cursor::Progress | Cursor::Help | Cursor::Default => NSCursor::arrowCursor(),
    }
}
