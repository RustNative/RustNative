//! `RnView`: the view that holds what the framework places, and paints what a
//! style says of a box.
//!
//! It lays nothing out and knows no Auto Layout: the portable engine gives
//! every child its frame, counted from the top left. A container is one; so
//! are a canvas, a surface's host, and the box around a control whose style
//! the system's own control cannot show.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    AllocAnyThread as _, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _,
    define_class, msg_send,
};
use objc2_app_kit::{
    NSAccessibilityLayoutChangedNotification, NSAccessibilityPostNotification, NSApplication,
    NSCursor, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent, NSEventType,
    NSGraphicsContext, NSTextInputClient, NSTextInputContext, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_core_graphics::{CGContext, CGPathDrawingMode};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSNotFound, NSPoint, NSRange, NSRect,
    NSSize,
};
use rustnative_apple::runtime::{Pointer, Toolkit};
use rustnative_core::{ClipboardAction, ControlState, Cursor, DrawList, Event, Size, WindowId};

use super::elements::{self, Actor as _, Acts, RnElement, tells};
use super::styling::{Look, Looks, cg_color, shadow_path};
use super::typing::Typing;
use super::{answer, canvas, guarded, post};

/// What a view tells when its size changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tells {
    /// Nobody.
    Nothing,
    /// The window, whose tree is laid out again.
    Window,
    /// Likewise, where the window is a host's ([`super::embed`]).
    Host,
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
    typing: RefCell<Typing>,
    /// What assistive technology may do to it.
    acts: RefCell<Acts>,
    /// What it has for assistive technology that no view realizes.
    elements: RefCell<Vec<Retained<RnElement>>>,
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
                || (self.ivars().tells.get() == Tells::Host && !self.is_pressed_on())
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn did_move_to_window(&self) {
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), viewDidMoveToWindow] }
            if let Some(attachment) = self.attachment() {
                attachment.moved();
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if let Some(attachment) = self.attachment() {
                let id = self.window_id();
                guarded("an event", Some(id), || (), || attachment.mouse_moved(event));
            } else {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), mouseMoved: event] }
            }
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.spoken(|| (), || self.stop_composing());
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), resignFirstResponder] }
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

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn did_change_appearance(&self) {
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] }
            if self.is_root() {
                post(super::Work::HostTraitsChanged);
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_state(&self.ivars().hovered, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_state(&self.ivars().hovered, false);
            if self.is_root() {
                let id = self.window_id();
                guarded("the pointer's leaving", Some(id), || (), || {
                    answer(id, |registry| registry.pointer(id, Pointer::Left));
                });
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            // SAFETY: the superclass's own method.
            unsafe { msg_send![super(self), resetCursorRects] }
            if let Some(cursor) = self.ivars().cursor.get() {
                self.addCursorRect_cursor(self.visibleRect(), &native_cursor(cursor));
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // The component has heard it. Only what scrolls goes on, to what
            // it is in; the system would beep at the rest as at a mistake.
            if super::keys::scrolls(event.keyCode()) && self.enclosingScrollView().is_some() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), keyDown: event] }
            }
        }

        #[unsafe(method_id(accessibilityChildren))]
        fn accessible_children(&self) -> Option<Retained<NSArray>> {
            // SAFETY: the superclass's own method.
            let views: Option<Retained<NSArray>> =
                unsafe { msg_send![super(self), accessibilityChildren] };
            let elements = self.ivars().elements.borrow();
            if elements.is_empty() {
                views
            } else {
                let elements = elements::listed(&elements);
                Some(match views {
                    Some(views) => elements.arrayByAddingObjectsFromArray(&views),
                    None => elements,
                })
            }
        }

        #[unsafe(method_id(accessibilityHitTest:))]
        fn accessible_at(&self, at: NSPoint) -> Option<Retained<AnyObject>> {
            let place = self.window().map(|window| {
                self.convertPoint_fromView(window.convertPointFromScreen(at), None)
            });
            let found = place
                .and_then(|place| elements::element_at(&self.ivars().elements.borrow(), place));
            match found {
                Some(found) => Some(Retained::into_super(found).into()),
                // SAFETY: the superclass's own method, given its own argument.
                None => unsafe { msg_send![super(self), accessibilityHitTest: at] },
            }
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
        fn set_accessible_value(&self, value: Option<&AnyObject>) {
            if tells() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilityValue: value] }
            } else {
                self.set(value);
            }
        }

        #[unsafe(method(setAccessibilityExpanded:))]
        fn set_accessible_expanded(&self, expanded: bool) {
            if tells() {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), setAccessibilityExpanded: expanded] }
            } else {
                self.turned(expanded);
            }
        }

        #[unsafe(method(setAccessibilitySelected:))]
        fn set_accessible_selected(&self, selected: bool) {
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

        // What the Edit menu asks of whoever has the keyboard. The keys for it
        // come as keys do.
        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.clipboard(|_| ClipboardAction::Copy);
        }

        #[unsafe(method(cut:))]
        fn cut(&self, _sender: Option<&AnyObject>) {
            self.clipboard(|_| ClipboardAction::Cut);
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            self.clipboard(Toolkit::pasted);
        }

        #[unsafe(method_id(inputContext))]
        fn input_context(&self) -> Option<Retained<NSTextInputContext>> {
            // No method opens over what takes no text.
            self.takes_text()
                // SAFETY: the superclass's own method.
                .then(|| unsafe { msg_send![super(self), inputContext] })
                .flatten()
        }
    }

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSDraggingDestination for RnView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.spoken(|| NSDragOperation::None, || self.dragged(drag))
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.spoken(|| NSDragOperation::None, || self.dragged(drag))
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _drag: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.spoken(|| (), || self.drag_left());
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag(&self, drag: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            self.spoken(|| false, || self.dropped(drag))
        }
    }

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSTextInputClient for RnView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, text: &AnyObject, range: NSRange) {
            self.spoken(|| (), || self.insert(text, range));
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _command: Sel) {
            self.spoken(|| (), || self.command());
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked(&self, text: &AnyObject, selected: NSRange, range: NSRange) {
            self.spoken(|| (), || self.mark(text, selected, range));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.spoken(|| (), || self.unmark());
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            self.selected()
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            self.marked()
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.composes()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn substring(
            &self,
            range: NSRange,
            actual: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            self.known(range).map(|(text, range)| {
                if !actual.is_null() {
                    // SAFETY: the caller's own place for the answer.
                    unsafe { actual.write(range) };
                }
                text
            })
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, range: NSRange, actual: *mut NSRange) -> NSRect {
            if !actual.is_null() {
                // SAFETY: the caller's own place for the answer, if it has one.
                unsafe { actual.write(range) };
            }
            self.caret_on_screen()
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_at(&self, _at: NSPoint) -> usize {
            NSNotFound.cast_unsigned()
        }
    }
);

impl RnView {
    /// Has the application do `action` with the clipboard, for the node that
    /// has the keyboard.
    fn clipboard(&self, action: fn(&super::AppKit) -> ClipboardAction) {
        let window = self.ivars().window.get();
        guarded(
            "the Edit menu",
            Some(window),
            || (),
            || {
                answer(window, |registry| {
                    let focused = registry.windows.get(&window);
                    let target = focused.and_then(|runtime| runtime.input.focused);
                    let action = action(registry.toolkit());
                    registry.dispatch(window, Event::Clipboard { target, action })
                });
            },
        );
    }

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
            typing: RefCell::default(),
            acts: RefCell::default(),
            elements: RefCell::default(),
        }));
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    /// Runs what the system calls of a typed text or a drag.
    fn spoken<R>(&self, fallback: impl FnOnce() -> R, f: impl FnOnce() -> R) -> R {
        guarded("a text or a drag", Some(self.window_id()), fallback, f)
    }

    /// The window it is in.
    pub(crate) fn window_id(&self) -> WindowId {
        self.ivars().window.get()
    }

    fn resized(&self) {
        let window = self.window_id();
        if self.is_root() {
            post(super::Work::Resized(window, size_of(self.bounds().size)));
        }
    }

    /// Whether a window's whole tree is in it.
    fn is_root(&self) -> bool {
        self.ivars().tells.get() != Tells::Nothing
    }

    /// Tells nobody anything any more: its application is gone.
    pub(crate) fn retire(&self) {
        self.ivars().tells.set(Tells::Nothing);
        self.unregisterDraggedTypes();
        self.follow_pointer();
    }

    /// What hears the host's window for it, if it is in one.
    fn attachment(&self) -> Option<std::rc::Rc<super::embed::Attachment>> {
        (self.ivars().tells.get() == Tells::Host).then(super::embed::attached)?
    }

    /// Whether the mouse is being pressed: what it is pressed on may have the
    /// keyboard, and not all that this is around.
    fn is_pressed_on(&self) -> bool {
        let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
        event.is_some_and(|event| event.r#type() == NSEventType::LeftMouseDown)
    }

    /// What assistive technology may do to it.
    pub(super) fn accessible_acts(&self) -> &RefCell<Acts> {
        &self.ivars().acts
    }

    /// Gives it `declared` for assistive technology, which no view realizes.
    pub(crate) fn set_elements(
        &self,
        declared: &[rustnative_core::VirtualElement],
        disabled: bool,
    ) {
        let before = self.ivars().elements.take();
        let next = elements::telling(|| {
            elements::elements(declared, &before, &self.retain(), self, disabled)
        });
        let same = before.len() == next.len()
            && before.iter().zip(&next).all(|(a, b)| Retained::as_ptr(a) == Retained::as_ptr(b));
        self.ivars().elements.replace(next);
        if !same {
            // SAFETY: a view is accessible, and the name is the framework's.
            unsafe {
                NSAccessibilityPostNotification(self, NSAccessibilityLayoutChangedNotification);
            }
        }
    }

    /// The text typed into what it draws.
    pub(super) fn typing(&self) -> &RefCell<Typing> {
        &self.ivars().typing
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

    /// Hears the pointer come and go while its look depends on that, or the
    /// window's pointer leaves with it.
    fn follow_pointer(&self) {
        for area in self.trackingAreas() {
            self.removeTrackingArea(&area);
        }
        if !self.is_root() && !self.ivars().looks.borrow().reacts() {
            return;
        }
        let mut options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveInActiveApp
            | NSTrackingAreaOptions::InVisibleRect;
        if self.ivars().tells.get() == Tells::Host {
            // Its own window says so of itself.
            options |= NSTrackingAreaOptions::MouseMoved;
        }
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
