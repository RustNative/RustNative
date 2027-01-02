//! Text typed into what the application draws itself: the view with the
//! keyboard is the input method's client, and what the method says becomes
//! the portable composition.
//!
//! A key goes to the input method first. It may keep the key for itself (a
//! list of candidates is open, or the accents of a key that is held), write
//! with it, or give it back as a command, and only in the last two cases the
//! key is one that was pressed. What a method says apart from any key (from
//! dictation, or the character palette) is reported as it comes.

use std::ops::Range;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSView};
use objc2_foundation::{
    NSAttributedString, NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString,
};
use rustnative_apple::typed::{Deletion, Typed};
use rustnative_core::Composition;

use super::view::RnView;
use super::{Work, node_of, post};

/// What an input method did with a key.
#[derive(Debug)]
enum Said {
    /// It wrote.
    Composition(Composition),
    /// It took characters before the caret away.
    Deletion(usize),
    /// It had no use for the key, which may be one of the application's.
    Key,
}

/// What is being composed, in UTF-16 units.
#[derive(Debug, Clone, Default)]
struct Marked {
    text: Vec<u16>,
    selected: Range<usize>,
}

/// What a view has of the text that the application draws in it.
#[derive(Debug, Default)]
pub(crate) struct Typing {
    /// Whether a person can type in it.
    takes: bool,
    typed: Typed,
    marked: Option<Marked>,
    /// Where the caret is, in the view.
    caret: NSRect,
    /// What is said of a key that the input method has just been given.
    hearing: Option<Vec<Said>>,
}

const NOWHERE: NSRange = NSRange { location: NSNotFound.cast_unsigned(), length: 0 };

/// The text of what an input method hands over: a string, with attributes or
/// without.
fn words_of(given: &AnyObject) -> String {
    given.downcast_ref::<NSAttributedString>().map_or_else(
        || given.downcast_ref::<NSString>().map(ToString::to_string).unwrap_or_default(),
        |given| given.string().to_string(),
    )
}

/// How many `char`s the first `units` units of `text` are.
fn chars_in(text: &[u16], units: usize) -> usize {
    String::from_utf16_lossy(text.get(..units.min(text.len())).unwrap_or_default()).chars().count()
}

impl Typing {
    fn all(&self) -> Vec<u16> {
        let marked = self.marked.as_ref().map(|marked| marked.text.as_slice()).unwrap_or_default();
        [self.typed.text(), marked].concat()
    }

    /// `range` in the text that is known, if it names one.
    fn part(range: NSRange) -> Option<Range<usize>> {
        (range.location != NOWHERE.location)
            .then(|| range.location..range.location.saturating_add(range.length))
    }

    /// Takes away what the method says it replaces. `None` when that is not
    /// known, and nothing may be written in its place.
    fn replace(&mut self, range: NSRange) -> Option<Vec<Said>> {
        let before = self.typed.text().len();
        let Some(range) = Self::part(range).filter(|range| range.start < before) else {
            return Some(Vec::new());
        };
        // What is being composed goes in any case.
        let all = before + self.marked.as_ref().map_or(0, |marked| marked.text.len());
        if range.end != before && range.end != all {
            return None;
        }
        let Deletion { characters, left } = self.typed.delete(range.start..before)?;
        let mut said = Vec::new();
        if self.marked.take().is_some() {
            said.push(Said::Composition(Composition::Cancelled));
        }
        said.push(Said::Deletion(characters));
        if !left.is_empty() {
            said.push(Said::Composition(Composition::Committed { text: left }));
        }
        Some(said)
    }

    fn insert(&mut self, text: String, range: NSRange) -> Vec<Said> {
        let Some(mut said) = self.replace(range) else { return Vec::new() };
        self.marked = None;
        self.typed.keep(&text);
        said.push(Said::Composition(Composition::Committed { text }));
        said
    }

    fn compose(&mut self, text: &str, selected: NSRange, range: NSRange) -> Vec<Said> {
        let Some(mut said) = self.replace(range) else { return Vec::new() };
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() {
            if self.marked.take().is_some() {
                said.push(Said::Composition(Composition::Cancelled));
            }
            return said;
        }
        if self.marked.is_none() {
            said.push(Said::Composition(Composition::Started));
        }
        let end = units.len();
        let selected = Self::part(selected).unwrap_or(end..end);
        let selected = selected.start.min(end)..selected.end.min(end);
        let cursor = chars_in(&units, selected.end);
        said.push(Said::Composition(Composition::Updated { text: text.to_owned(), cursor }));
        self.marked = Some(Marked { text: units, selected });
        said
    }
}

/// What becomes of a key that the input method was given.
#[derive(Debug, PartialEq, Eq)]
enum Use {
    /// It was pressed, and then it may have written.
    Pressed,
    /// It was pressed once the method had said the rest.
    PressedAfter,
    /// It was the method's own.
    Kept,
}

/// What a key was for of which the method said `said`, and `handled`, when
/// something was being composed before if `composed`.
fn use_of(said: &[Said], handled: bool, composed: bool) -> Use {
    let plain = |said: &Said| matches!(said, Said::Composition(Composition::Committed { .. }));
    if said.iter().any(|said| matches!(said, Said::Key)) || !handled {
        if said.len() > 1 { Use::PressedAfter } else { Use::Pressed }
    } else if !composed && !said.is_empty() && said.iter().all(plain) {
        Use::Pressed
    } else {
        Use::Kept
    }
}

impl RnView {
    /// Whether a person can type into what is drawn in it.
    pub(crate) fn takes_text(&self) -> bool {
        self.typing().borrow().takes
    }

    /// Says whether a person can type into what is drawn in it.
    pub(crate) fn set_takes_text(&self, takes: bool) {
        let before = std::mem::replace(&mut self.typing().borrow_mut().takes, takes);
        if before && !takes {
            self.stop_composing();
            self.forget_typed();
        }
    }

    /// Whether something is being composed in it.
    pub(crate) fn composes(&self) -> bool {
        self.typing().borrow().marked.is_some()
    }

    /// The caret is at `area`.
    pub(crate) fn set_caret(&self, area: NSRect) {
        let moved = std::mem::replace(&mut self.typing().borrow_mut().caret, area) != area;
        if moved && let Some(context) = self.takes_text().then(|| self.inputContext()).flatten() {
            context.invalidateCharacterCoordinates();
        }
    }

    /// What was typed is no longer what is before the caret.
    pub(crate) fn forget_typed(&self) {
        self.typing().borrow_mut().typed.start_again();
    }

    /// Ends what is being composed, and has the input method forget it. The
    /// component has heard of its end already.
    pub(crate) fn stop_composing(&self) {
        let composed = self.typing().borrow_mut().marked.take().is_some();
        if composed && let Some(context) = self.inputContext() {
            context.discardMarkedText();
        }
    }

    /// Gives `event`, a key that is pressed, to the input method, and has
    /// `press` hear it if it is none of the method's own. What the method
    /// wrote is reported, unless `press` says that the key is used up.
    pub(crate) fn hear_key(&self, event: &NSEvent, press: impl FnOnce() -> bool) {
        let composed = self.composes();
        let before = self.typing().borrow().typed.clone();
        self.typing().borrow_mut().hearing = Some(Vec::new());
        let handled = self.inputContext().is_some_and(|context| context.handleEvent(event));
        let said = self.typing().borrow_mut().hearing.take().unwrap_or_default();
        match use_of(&said, handled, composed) {
            Use::Pressed => {
                let after = self.typing().borrow().typed.clone();
                if press() {
                    // What the method wrote with it is nowhere.
                    let typed = &mut self.typing().borrow_mut().typed;
                    if *typed == after {
                        *typed = before;
                    }
                    return;
                }
                self.tell(said);
            }
            Use::PressedAfter => {
                self.tell(said);
                let _used = press();
            }
            Use::Kept => self.tell(said),
        }
    }

    /// Reports what the input method said, or notes it while a key is being
    /// heard.
    fn say(&self, said: Vec<Said>) {
        let mut typing = self.typing().borrow_mut();
        if let Some(hearing) = &mut typing.hearing {
            hearing.extend(said);
            return;
        }
        drop(typing);
        self.tell(said);
    }

    fn tell(&self, said: Vec<Said>) {
        let (window, target) = (self.window_id(), node_of(self));
        for said in said {
            match said {
                Said::Composition(composition) => {
                    post(Work::Composition { window, target, composition });
                }
                Said::Deletion(characters) => {
                    post(Work::Deletion { window, target, characters });
                }
                Said::Key => {}
            }
        }
    }

    /// `insertText:replacementRange:`
    pub(super) fn insert(&self, text: &AnyObject, range: NSRange) {
        let said = self.typing().borrow_mut().insert(words_of(text), range);
        self.say(said);
    }

    /// `doCommandBySelector:`, whichever it is: the component hears the key.
    pub(super) fn command(&self) {
        self.say(vec![Said::Key]);
    }

    /// `setMarkedText:selectedRange:replacementRange:`
    pub(super) fn mark(&self, text: &AnyObject, selected: NSRange, range: NSRange) {
        let said = self.typing().borrow_mut().compose(&words_of(text), selected, range);
        self.say(said);
    }

    /// `unmarkText`
    pub(super) fn unmark(&self) {
        let marked = self.typing().borrow_mut().marked.take();
        let Some(marked) = marked else { return };
        let text = String::from_utf16_lossy(&marked.text);
        self.typing().borrow_mut().typed.keep(&text);
        self.say(vec![Said::Composition(Composition::Committed { text })]);
    }

    /// `selectedRange`
    pub(super) fn selected(&self) -> NSRange {
        let typing = self.typing().borrow();
        let before = typing.typed.text().len();
        let selected = typing.marked.as_ref().map(|marked| marked.selected.clone());
        let selected = selected.unwrap_or(0..0);
        NSRange::new(before + selected.start, selected.len())
    }

    /// `markedRange`
    pub(super) fn marked(&self) -> NSRange {
        let typing = self.typing().borrow();
        typing
            .marked
            .as_ref()
            .map_or(NOWHERE, |marked| NSRange::new(typing.typed.text().len(), marked.text.len()))
    }

    /// `attributedSubstringForProposedRange:actualRange:`: what is known of
    /// the text there, and where it is.
    pub(super) fn known(&self, range: NSRange) -> Option<(Retained<NSAttributedString>, NSRange)> {
        let all = self.typing().borrow().all();
        let range = Typing::part(range)?;
        let range = range.start.min(all.len())..range.end.min(all.len());
        let text = all.get(range.clone()).filter(|text| !text.is_empty())?;
        let text = NSString::from_str(&String::from_utf16_lossy(text));
        Some((NSAttributedString::from_nsstring(&text), NSRange::new(range.start, range.len())))
    }

    /// `firstRectForCharacterRange:actualRange:`: where the caret is, on the
    /// screen.
    pub(super) fn caret_on_screen(&self) -> NSRect {
        let caret = self.typing().borrow().caret;
        let view: &NSView = self;
        view.window().map_or(NSRect::new(NSPoint::ZERO, NSSize::ZERO), |window| {
            window.convertRectToScreen(view.convertRect_toView(caret, None))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(said: &[Said]) -> Vec<String> {
        said.iter().map(|said| format!("{said:?}").replace("Composition(", "(")).collect()
    }

    fn typed(text: &str) -> Typing {
        let mut typing = Typing { takes: true, ..Typing::default() };
        typing.typed.keep(text);
        typing
    }

    #[test]
    fn an_accent_chosen_for_a_letter_replaces_it() {
        let mut typing = typed("cafe");
        let heard = typing.insert("é".to_owned(), NSRange::new(3, 1));
        assert_eq!(said(&heard), ["Deletion(1)", "(Committed { text: \"é\" })"]);
        assert_eq!(String::from_utf16_lossy(typing.typed.text()), "café");
        // Of what nobody here knows nothing is replaced, nor written twice.
        let heard = typing.insert("x".to_owned(), NSRange::new(1, 1));
        assert!(heard.is_empty(), "{heard:?}");
    }

    #[test]
    fn a_word_is_composed_with_its_caret_counted_in_characters() {
        let mut typing = typed("");
        let heard = typing.compose("a👧b", NSRange::new(3, 0), NOWHERE);
        let updated = "(Updated { text: \"a👧b\", cursor: 2 })";
        assert_eq!(said(&heard), ["(Started)", updated]);
        let heard = typing.compose("", NSRange::new(0, 0), NOWHERE);
        assert_eq!(said(&heard), ["(Cancelled)"]);
        assert!(typing.compose("", NSRange::new(0, 0), NOWHERE).is_empty(), "nothing was composed");
    }

    #[test]
    fn a_key_is_pressed_unless_the_input_method_keeps_it() {
        let wrote = || Said::Composition(Composition::Committed { text: "a".to_owned() });
        let shown = || Said::Composition(Composition::Started);
        assert_eq!(use_of(&[wrote()], true, false), Use::Pressed, "a letter");
        assert_eq!(use_of(&[Said::Key], true, false), Use::Pressed, "an arrow");
        assert_eq!(use_of(&[], false, false), Use::Pressed, "no method's business");
        assert_eq!(use_of(&[shown()], true, false), Use::Kept, "a dead key");
        assert_eq!(use_of(&[wrote()], true, true), Use::Kept, "Return ends a word");
        assert_eq!(use_of(&[], true, false), Use::Kept, "a held key's accents are open");
        assert_eq!(use_of(&[wrote(), Said::Key], true, true), Use::PressedAfter, "Hangul, arrow");
    }
}
