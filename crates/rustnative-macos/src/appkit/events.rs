//! What a person does, as the window hears it before its views.

use objc2::rc::Retained;
use objc2_app_kit::{
    NSControl, NSEvent, NSEventModifierFlags, NSEventPhase, NSEventSubtype, NSEventType,
    NSTextInputClient, NSTextView, NSView, NSWindow,
};
use objc2_foundation::NSPoint;
use rustnative_apple::runtime::{self, Pointer, Press, Sample, Scrolled};
use rustnative_core::{GesturePhase, KeyModifiers, PointerButton, PointerKind, PointerPhase};

use super::keys;
use super::parts::{changes, held_date, says_held};
use super::view::RnView;
use super::window::RnWindow;
use super::{AppKit, answer};

/// The modifiers of a portable event.
pub(crate) fn modifiers(flags: NSEventModifierFlags) -> KeyModifiers {
    KeyModifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        meta: flags.contains(NSEventModifierFlags::Command),
    }
}

/// Whether an input method is composing in `window`.
fn composes(window: &NSWindow) -> bool {
    let Some(responder) = window.firstResponder() else { return false };
    responder.downcast_ref::<NSTextView>().is_some_and(NSTextInputClient::hasMarkedText)
        || responder.downcast_ref::<RnView>().is_some_and(RnView::composes)
}

/// The view with the keyboard, if the application draws the text in it.
fn drawn_text(window: &NSWindow) -> Option<Retained<RnView>> {
    window.firstResponder()?.downcast::<RnView>().ok().filter(|view| view.takes_text())
}

/// Hears a key that is pressed. Whether it is used up.
fn key_down(window: &RnWindow, event: &NSEvent) -> bool {
    let id = window.id();
    if window.has_heard(event) {
        return false;
    }
    if !event.isARepeat() {
        runtime::down::<AppKit>(id, u32::from(event.keyCode()));
    }
    let Some(text) = drawn_text(window) else {
        return !composes(window)
            && (runtime::press::<AppKit>(id, press(event)) || holds_key_back(window, event));
    };
    let KeyModifiers { ctrl, alt, meta, .. } = modifiers(event.modifierFlags());
    if (ctrl || alt || meta) && !text.composes() {
        // A shortcut comes before what Option types.
        if !runtime::press::<AppKit>(id, press(event)) {
            text.hear_key(event, || false);
        }
    } else {
        text.hear_key(event, || runtime::press::<AppKit>(id, press(event)));
    }
    true
}

/// Hears `event`. Whether it is used up.
pub(crate) fn heard(window: &RnWindow, event: &NSEvent) -> bool {
    let id = window.id();
    match event.r#type() {
        NSEventType::KeyDown => key_down(window, event) || super::menu::edits(window, event),
        NSEventType::KeyUp => {
            let (key, held) = (keys::key_of(event), modifiers(event.modifierFlags()));
            runtime::release::<AppKit>(id, u32::from(event.keyCode()), key, held);
            false
        }
        _ => {
            if only_raises(window, event) {
                return false;
            }
            show_pressed(window, event);
            pointer_of(window, event)
                .and_then(|pointer| answer(id, |registry| registry.pointer(id, pointer)))
                .unwrap_or(false)
                || holds_mouse_back(window, event)
        }
    }
}

/// Whether `event` would change a date that is read-only.
fn holds_key_back(window: &RnWindow, event: &NSEvent) -> bool {
    let focus = super::focus::Focus::of(window).map(|focus| focus.view);
    changes(event.keyCode()) && focus.is_some_and(|view| held_date(&view).is_some())
}

/// The view that `event` of the mouse is at.
fn view_at(window: &RnWindow, event: &NSEvent) -> Option<Retained<NSView>> {
    let root = window.contentView()?;
    let around = super::parent_of(&root)?;
    root.hitTest(around.convertPoint_fromView(event.locationInWindow(), None))
}

/// Whether `event` is of a press that does nothing but bring the window
/// forward, as the first one in a window behind another does, unless the
/// control that it is on takes it.
fn only_raises(window: &RnWindow, event: &NSEvent) -> bool {
    match event.r#type() {
        NSEventType::LeftMouseDown => {
            let raises = !window.isKeyWindow()
                && !view_at(window, event).is_some_and(|view| view.acceptsFirstMouse(Some(event)));
            window.set_raises(raises);
            raises
        }
        NSEventType::LeftMouseUp => window.set_raises(false),
        NSEventType::LeftMouseDragged => window.raises(),
        _ => false,
    }
}

/// Has what the mouse is pressed on look so, with all that it is in, until it
/// is let go.
fn show_pressed(window: &RnWindow, event: &NSEvent) {
    let faces = match event.r#type() {
        NSEventType::LeftMouseDown => {
            let mut at = view_at(window, event).filter(|view| {
                // One that is read-only is not pressed.
                !view.downcast_ref::<NSControl>().is_some_and(says_held)
            });
            let mut faces = Vec::new();
            while let Some(view) = at {
                faces.extend(view.downcast_ref::<RnView>().map(objc2::Message::retain));
                at = super::parent_of(&view);
            }
            faces
        }
        // (A menu keeps to itself that the mouse was let go.)
        NSEventType::LeftMouseUp | NSEventType::MouseMoved => Vec::new(),
        _ => return,
    };
    window.set_pressed(faces);
}

/// As [`holds_key_back`] of a press of the mouse, which gives the date the
/// keyboard.
fn holds_mouse_back(window: &RnWindow, event: &NSEvent) -> bool {
    if event.r#type() != NSEventType::LeftMouseDown {
        return false;
    }
    let date = view_at(window, event).and_then(|view| held_date(&view));
    date.is_some_and(|date| {
        window.makeFirstResponder(Some(&date));
        true
    })
}

/// `event`, a key that is pressed.
fn press(event: &NSEvent) -> Press {
    Press {
        code: u32::from(event.keyCode()),
        key: keys::key_of(event),
        modifiers: modifiers(event.modifierFlags()),
        repeated: event.isARepeat(),
        types: keys::typed_by(event),
    }
}

/// A key with Command, before the menu bar hears it. Whether it was the
/// application's own.
pub(crate) fn shortcut(window: &RnWindow, event: &NSEvent) -> bool {
    if event.r#type() != NSEventType::KeyDown
        || !modifiers(event.modifierFlags()).meta
        || composes(window)
        || window.has_heard(event)
    {
        return false;
    }
    window.hears(event);
    runtime::press::<AppKit>(window.id(), press(event))
}

/// `event` as what the pointer did, if it is the pointer's.
fn pointer_of(window: &RnWindow, event: &NSEvent) -> Option<Pointer> {
    let root = window.contentView()?;
    let NSPoint { x, y } = root.convertPoint_fromView(event.locationInWindow(), None);
    let (phase, button) = match event.r#type() {
        NSEventType::LeftMouseDown => (PointerPhase::Down, Some(PointerButton::Primary)),
        NSEventType::LeftMouseUp => (PointerPhase::Up, Some(PointerButton::Primary)),
        NSEventType::RightMouseDown => (PointerPhase::Down, Some(PointerButton::Secondary)),
        NSEventType::RightMouseUp => (PointerPhase::Up, Some(PointerButton::Secondary)),
        NSEventType::OtherMouseDown => (PointerPhase::Down, other_button(event)),
        NSEventType::OtherMouseUp => (PointerPhase::Up, other_button(event)),
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => (PointerPhase::Move, None),
        NSEventType::Magnify => {
            return phase_of(event.phase()).map(|phase| Pointer::Pinch {
                x,
                y,
                phase,
                by: event.magnification(),
            });
        }
        NSEventType::ScrollWheel => return scrolled(event).map(|by| Pointer::Scroll { x, y, by }),
        _ => return None,
    };
    let pen = event.subtype() == NSEventSubtype::TabletPoint;
    Some(Pointer::Sample(Sample {
        phase,
        contact: None,
        kind: if pen { PointerKind::Pen } else { PointerKind::Mouse },
        x,
        y,
        button,
        held: NSEvent::pressedMouseButtons() != 0 || phase == PointerPhase::Down,
        modifiers: modifiers(event.modifierFlags()),
        pressure: pen.then(|| event.pressure()),
        tilt: pen.then(|| {
            let tilt = event.tilt();
            #[allow(clippy::cast_possible_truncation, reason = "a part of one, times ninety")]
            let degrees = |part: f64| (part * 90.0) as f32;
            (degrees(tilt.x), degrees(tilt.y))
        }),
        rotation: pen.then(|| event.rotation()),
    }))
}

fn phase_of(phase: NSEventPhase) -> Option<GesturePhase> {
    [
        (NSEventPhase::Began, GesturePhase::Began),
        (NSEventPhase::Changed, GesturePhase::Changed),
        (NSEventPhase::Ended, GesturePhase::Ended),
        (NSEventPhase::Cancelled, GesturePhase::Cancelled),
    ]
    .into_iter()
    .find_map(|(native, portable)| phase.contains(native).then_some(portable))
}

fn other_button(event: &NSEvent) -> Option<PointerButton> {
    match event.buttonNumber() {
        2 => Some(PointerButton::Middle),
        3 => Some(PointerButton::Back),
        4 => Some(PointerButton::Forward),
        _ => None,
    }
}

/// How far `event` scrolls, in reading direction. What a trackpad still
/// does after the fingers left it is a scroll like any other.
fn scrolled(event: &NSEvent) -> Option<Scrolled> {
    let (x, y) = (-event.scrollingDeltaX(), -event.scrollingDeltaY());
    if event.phase() == NSEventPhase::MayBegin || (x == 0.0 && y == 0.0) {
        return None;
    }
    Some(if event.hasPreciseScrollingDeltas() {
        Scrolled::Pixels(x, y)
    } else {
        Scrolled::Lines(x, y)
    })
}
