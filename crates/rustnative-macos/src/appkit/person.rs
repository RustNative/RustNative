//! What a person does to a window, for the tests: events of the mouse and the
//! keyboard, made here and given to the window that they are for.
//!
//! They enter where `NSApplication` hands a window its own, one step past the
//! system's event queue: the system asks the person's leave before a program
//! may type or click in its name, and would do it over whatever they are at.
//! A control that follows the mouse in a loop of its own takes what comes
//! next from the application's queue, so that is put there first.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSPasteboard,
    NSPasteboardTypeString, NSText, NSTextInputClient, NSTextView, NSView, NSWindow,
};
use objc2_foundation::{
    NSArray, NSDate, NSDefaultRunLoopMode, NSNotFound, NSPoint, NSProcessInfo, NSRange, NSRect,
    NSString,
};
use rustnative_core::{Composition, KeyCode, KeyModifiers};

use super::embed::attached;
use super::keys;
use super::view::RnView;
use super::window::RnWindow;

fn now() -> f64 {
    NSProcessInfo::processInfo().systemUptime()
}

/// The application's queue, whose loop no test runs.
fn application(window: &NSWindow) -> Retained<NSApplication> {
    NSApplication::sharedApplication(objc2::MainThreadMarker::from(window))
}

/// What the mouse does at `at`, in the window's own coordinates.
pub(crate) fn mouse(window: &NSWindow, kind: NSEventType, at: NSPoint) -> Retained<NSEvent> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        at,
        NSEventModifierFlags::empty(),
        now(),
        window.windowNumber(),
        None,
        0,
        1,
        if kind == NSEventType::LeftMouseUp { 0.0 } else { 1.0 },
    )
    .expect("an event of the mouse")
}

/// Gives `window` an event of the mouse. One of a host's gets it from the
/// application, where the framework hears of it first.
fn give(window: &NSWindow, event: &NSEvent) {
    if window.downcast_ref::<RnWindow>().is_some() {
        window.sendEvent(event);
    } else {
        application(window).sendEvent(event);
    }
}

/// Gives `window` a key, as `NSApplication` does: what listens before it, then
/// everything that may have a shortcut if Command or Control is `held`, then
/// the view with the keyboard. (The application itself gives a key only to the
/// window in front of the program in front, which no test has.)
fn give_key(window: &NSWindow, event: &NSEvent, held: bool) {
    let listens = window.downcast_ref::<RnWindow>().is_none();
    let used = listens && attached().is_some_and(|attachment| attachment.heard(event));
    if !(used || held && window.performKeyEquivalent(event)) {
        window.sendEvent(event);
    }
}

/// Presses the mouse at the first of `along`, moves it through the others, and
/// lets go at the last.
pub(crate) fn drag(window: &NSWindow, along: &[NSPoint]) {
    let application = application(window);
    let (first, last) = (along[0], along[along.len() - 1]);
    // (First, and so the earliest by its own clock too.)
    let press = mouse(window, NSEventType::LeftMouseDown, first);
    for at in &along[1..] {
        application.postEvent_atStart(&mouse(window, NSEventType::LeftMouseDragged, *at), false);
    }
    application.postEvent_atStart(&mouse(window, NSEventType::LeftMouseUp, last), false);
    give(window, &press);
    // What no control took in a loop of its own, the window hears.
    let all = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
    // SAFETY: the mode is the framework's constant.
    let mode = unsafe { NSDefaultRunLoopMode };
    while let Some(event) = application.nextEventMatchingMask_untilDate_inMode_dequeue(
        all,
        Some(&NSDate::distantPast()),
        mode,
        true,
    ) {
        give(window, &event);
    }
}

/// The point of `view` at these parts of its width and height, in its
/// window's coordinates.
pub(crate) fn point_in(view: &NSView, [across, down]: [f64; 2]) -> NSPoint {
    let NSRect { origin, size } = view.bounds();
    let down = if view.isFlipped() { down } else { 1.0 - down };
    let at = NSPoint::new(origin.x + size.width * across, origin.y + size.height * down);
    view.convertPoint_toView(at, None)
}

pub(crate) fn click(view: &NSView, parts: [f64; 2]) {
    let window = view.window().expect("a view in a window");
    drag(&window, &[point_in(view, parts)]);
}

fn flags(modifiers: KeyModifiers) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    for (held, flag) in [
        (modifiers.shift, NSEventModifierFlags::Shift),
        (modifiers.ctrl, NSEventModifierFlags::Control),
        (modifiers.alt, NSEventModifierFlags::Option),
        (modifiers.meta, NSEventModifierFlags::Command),
    ] {
        if held {
            flags |= flag;
        }
    }
    flags
}

/// What the system sets for a key that is beside the letters.
const fn beside(code: u16) -> NSEventModifierFlags {
    match code {
        123..=126 => NSEventModifierFlags::NumericPad.union(NSEventModifierFlags::Function),
        96..=122 => NSEventModifierFlags::Function,
        _ => NSEventModifierFlags::empty(),
    }
}

/// What the system says that `key` types: the arrows and the function keys
/// have characters of `AppKit`'s own.
fn typed_by(key: KeyCode) -> Option<(u16, String)> {
    let code = keys::code_of(key)?;
    let character = match key {
        KeyCode::Character(character) => character,
        KeyCode::Enter => '\r',
        KeyCode::Tab => '\t',
        KeyCode::Space => ' ',
        KeyCode::Backspace => '\u{7f}',
        KeyCode::Escape => '\u{1b}',
        KeyCode::ArrowUp => '\u{f700}',
        KeyCode::ArrowDown => '\u{f701}',
        KeyCode::ArrowLeft => '\u{f702}',
        KeyCode::ArrowRight => '\u{f703}',
        KeyCode::Function(number) => char::from_u32(0xf703 + u32::from(number))?,
        KeyCode::Insert => '\u{f727}',
        KeyCode::Delete => '\u{f728}',
        KeyCode::Home => '\u{f729}',
        KeyCode::End => '\u{f72b}',
        KeyCode::PageUp => '\u{f72c}',
        KeyCode::PageDown => '\u{f72d}',
        _ => return None,
    };
    Some((code, character.to_string()))
}

/// The keys above the letters, and what each types with Shift.
const SHIFTED: [(char, char); 21] = [
    ('1', '!'),
    ('2', '@'),
    ('3', '#'),
    ('4', '$'),
    ('5', '%'),
    ('6', '^'),
    ('7', '&'),
    ('8', '*'),
    ('9', '('),
    ('0', ')'),
    ('-', '_'),
    ('=', '+'),
    ('[', '{'),
    (']', '}'),
    (';', ':'),
    ('\'', '"'),
    (',', '<'),
    ('.', '>'),
    ('/', '?'),
    ('`', '~'),
    ('\\', '|'),
];

/// The key that a person presses for `key`, and with what.
fn unshifted(key: KeyCode, modifiers: KeyModifiers) -> (KeyCode, KeyModifiers) {
    let KeyCode::Character(character) = key else { return (key, modifiers) };
    let plain = SHIFTED.iter().find(|(_, shifted)| *shifted == character).map(|(plain, _)| *plain);
    let plain =
        plain.or_else(|| character.is_ascii_uppercase().then(|| character.to_ascii_lowercase()));
    plain.map_or((key, modifiers), |plain| {
        (KeyCode::Character(plain), KeyModifiers { shift: true, ..modifiers })
    })
}

/// What `types` types with Shift.
fn shifted(types: &str) -> String {
    let mut shifted = types.to_uppercase();
    for (plain, other) in SHIFTED {
        if types == plain.to_string() {
            shifted = other.to_string();
        }
    }
    // Shift and Tab type a character of their own.
    if types == "\t" { "\u{19}".to_owned() } else { shifted }
}

fn stroke(
    window: &NSWindow,
    kind: NSEventType,
    (code, types): &(u16, String),
    modifiers: KeyModifiers,
    repeated: bool,
) -> Retained<NSEvent> {
    let shifted = NSString::from_str(&if modifiers.shift { shifted(types) } else { types.clone() });
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        kind,
        NSPoint::ZERO,
        flags(modifiers) | beside(*code),
        now(),
        window.windowNumber(),
        None,
        &shifted,
        &shifted,
        repeated,
        *code,
    )
    .expect("an event of the keyboard")
}

/// Presses `key` and lets go of it once it was told `repeats` times again.
/// Whether there is such a key on the keyboard.
pub(crate) fn press(
    window: &NSWindow,
    key: KeyCode,
    modifiers: KeyModifiers,
    repeats: usize,
) -> bool {
    let (key, modifiers) = unshifted(key, modifiers);
    let Some(types) = typed_by(key) else { return false };
    for pressed in 0..=repeats {
        let event = stroke(window, NSEventType::KeyDown, &types, modifiers, pressed > 0);
        give_key(window, &event, modifiers.meta || modifiers.ctrl);
    }
    give_key(window, &stroke(window, NSEventType::KeyUp, &types, modifiers, false), false);
    true
}

/// `key` as it is pressed in `window` with `modifiers`, given to nobody.
pub(crate) fn key_event(
    window: &RnWindow,
    key: KeyCode,
    modifiers: KeyModifiers,
) -> Retained<NSEvent> {
    let types = typed_by(key).expect("a key of the keyboard");
    stroke(window, NSEventType::KeyDown, &types, modifiers, false)
}

/// The text that has the keyboard in `window`.
pub(crate) fn editor(window: &NSWindow) -> Option<Retained<NSTextView>> {
    window.firstResponder()?.downcast().ok()
}

/// A clipboard of the tests' own: the person's is left alone.
fn clipboard() -> Retained<NSPasteboard> {
    NSPasteboard::pasteboardWithUniqueName()
}

fn forget(clipboard: &NSPasteboard) {
    // SAFETY: the method takes nothing and answers nothing.
    let () = unsafe { objc2::msg_send![clipboard, releaseGlobally] };
}

/// What a person gets who selects all of `text` and copies it.
pub(crate) fn copied(text: &NSTextView) -> String {
    let all: &NSText = text;
    // SAFETY: nobody reads the sender.
    unsafe { all.selectAll(None) };
    let clipboard = clipboard();
    // SAFETY: the type is the framework's constant, and the pasteboard is this
    // function's own.
    let words = unsafe {
        text.writeSelectionToPasteboard_types(&clipboard, &text.writablePasteboardTypes());
        clipboard.stringForType(NSPasteboardTypeString)
    };
    forget(&clipboard);
    words.map(|words| words.to_string()).unwrap_or_default()
}

/// Pastes `words` at the end of `text`. In a text that cannot be edited the
/// system's Paste is greyed out, and nothing is done.
pub(crate) fn paste(text: &NSTextView, words: &str) {
    if !text.isEditable() {
        return;
    }
    to_the_end(text);
    let clipboard = clipboard();
    // SAFETY: the type is the framework's constant, and the pasteboard is this
    // function's own.
    unsafe {
        let wanted = NSArray::from_slice(&[NSPasteboardTypeString]);
        clipboard.declareTypes_owner(&wanted, None);
        clipboard.setString_forType(&NSString::from_str(words), NSPasteboardTypeString);
        assert!(text.readSelectionFromPasteboard_type(&clipboard, NSPasteboardTypeString));
    }
    forget(&clipboard);
}

/// Puts the caret behind the last character.
pub(crate) fn to_the_end(text: &NSTextView) {
    text.setSelectedRange(NSRange::new(text.string().length(), 0));
}

/// Types `character` into `text`.
pub(crate) fn types(text: &NSTextView, character: char) {
    let words = NSString::from_str(&character.to_string());
    // SAFETY: a string, in place of what is selected.
    unsafe { NSTextInputClient::insertText_replacementRange(text, &words, NOWHERE) };
}

/// Where an input method says that it replaces nothing in particular.
const NOWHERE: NSRange = NSRange { location: NSNotFound.cast_unsigned(), length: 0 };

/// Has an input method show `preedit` in `client`, and commit `commit`.
pub(crate) fn compose(client: &NSTextView, preedit: &str, commit: &str) -> String {
    let end = NSRange::new(preedit.encode_utf16().count(), 0);
    let words = |words: &str| -> Retained<AnyObject> { NSString::from_str(words).into() };
    // SAFETY: an input method gives a string, and a range that is in it.
    unsafe {
        client.setMarkedText_selectedRange_replacementRange(&words(preedit), end, NOWHERE);
        let shown = client.string().to_string();
        NSTextInputClient::insertText_replacementRange(client, &words(commit), NOWHERE);
        shown
    }
}

/// Has the input method of `view`, a text the application draws, say `step`.
/// It has no word for a beginning: the first text it shows is one.
pub(crate) fn says(view: &RnView, step: &Composition) {
    let words = |words: &str| -> Retained<AnyObject> { NSString::from_str(words).into() };
    // SAFETY: an input method gives a string, and a range that is in it.
    unsafe {
        match step {
            Composition::Started => {}
            Composition::Updated { text, cursor } => {
                let before: String = text.chars().take(*cursor).collect();
                let caret = NSRange::new(before.encode_utf16().count(), 0);
                view.setMarkedText_selectedRange_replacementRange(&words(text), caret, NOWHERE);
            }
            Composition::Committed { text } => {
                view.insertText_replacementRange(&words(text), NOWHERE);
            }
            Composition::Cancelled => {
                let none = NSRange::new(0, 0);
                view.setMarkedText_selectedRange_replacementRange(&words(""), none, NOWHERE);
            }
        }
    }
}
