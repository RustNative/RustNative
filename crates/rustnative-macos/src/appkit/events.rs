//! What a person does, as the window hears it before its views.

use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSEventPhase, NSEventSubtype, NSEventType, NSTextInputClient,
    NSTextView, NSWindow,
};
use objc2_foundation::NSPoint;
use rustnative_apple::runtime::{self, Pointer, Press, Sample, Scrolled};
use rustnative_core::{KeyModifiers, PointerButton, PointerKind, PointerPhase};

use super::keys;
use super::parts::{changes, held_date};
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
    window
        .firstResponder()
        .and_then(|responder| responder.downcast::<NSTextView>().ok())
        .is_some_and(|text| text.hasMarkedText())
}

/// Hears `event`. Whether it is used up.
pub(crate) fn heard(window: &RnWindow, event: &NSEvent) -> bool {
    let id = window.id();
    match event.r#type() {
        NSEventType::KeyDown if !composes(window) => {
            runtime::press::<AppKit>(id, press(event)) || holds_key_back(window, event)
        }
        NSEventType::KeyUp => {
            let (key, held) = (keys::key_of(event), modifiers(event.modifierFlags()));
            runtime::release::<AppKit>(id, u32::from(event.keyCode()), key, held);
            false
        }
        _ => {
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

/// As [`holds_key_back`] of a press of the mouse, which gives the date the
/// keyboard.
fn holds_mouse_back(window: &RnWindow, event: &NSEvent) -> bool {
    if event.r#type() != NSEventType::LeftMouseDown {
        return false;
    }
    let date = window
        .contentView()
        .and_then(|root| {
            let around = super::parent_of(&root)?;
            root.hitTest(around.convertPoint_fromView(event.locationInWindow(), None))
        })
        .and_then(|view| held_date(&view));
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
        // What is typed comes through the input method.
        types: None,
    }
}

/// A key with Command, before the menu bar hears it. Whether it was the
/// application's own.
pub(crate) fn shortcut(window: &RnWindow, event: &NSEvent) -> bool {
    event.r#type() == NSEventType::KeyDown
        && modifiers(event.modifierFlags()).meta
        && !composes(window)
        && runtime::press::<AppKit>(window.id(), press(event))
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
        NSEventType::MouseExited => return Some(Pointer::Left),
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
