//! What was typed into a text that the application draws, since the caret
//! there last moved.
//!
//! An input method asks for the text before the caret and replaces parts of
//! it: the accent chosen from the menu of a key that is held, a correction, a
//! word converted again. The component has no text of its own to be asked for,
//! so this keeps what came from the keyboard, and says what a replacement is
//! to the component: characters deleted as Backspace deletes them, and text
//! typed. Lengths and places are in UTF-16 units, as the system counts.

use std::ops::Range;

use objc2_foundation::NSString;

/// The most characters that are kept.
const LONGEST: usize = 100;

/// The text before the caret, as far as it was typed.
///
/// Text that the component refuses is kept too, until it next changes its text
/// by itself: one that shows what was typed only later, after a task, looks the
/// same from here, and must not lose its corrections.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Typed(Vec<u16>);

/// What a deletion of an input method's is to the component.
#[derive(Debug, PartialEq, Eq)]
pub struct Deletion {
    /// How many characters go, as a person counts them: one Backspace each.
    pub characters: usize,
    /// What is typed again: the part of the first of them that stays.
    pub left: String,
}

/// Where each character of `text` is, as a person counts them.
fn characters(text: &[u16]) -> Vec<Range<usize>> {
    let words = NSString::from_str(&String::from_utf16_lossy(text));
    let (mut found, mut at) = (Vec::new(), 0);
    while at < words.length() {
        let range = words.rangeOfComposedCharacterSequenceAtIndex(at);
        let end = (range.location + range.length).max(at + 1);
        found.push(at..end);
        at = end;
    }
    found
}

/// Whether `text` begins inside a character: with an accent, say, that was
/// typed behind a letter nobody here knows. A Hangul syllable takes both such
/// marks and the letters that complete it, and nothing that stands alone.
fn begins_inside_a_character(text: &[u16]) -> bool {
    let behind: Vec<u16> = std::iter::once(0xac00).chain(text.iter().copied()).collect();
    characters(&behind).first().is_some_and(|first| first.end > 1)
}

impl Typed {
    /// The text.
    #[must_use]
    pub fn text(&self) -> &[u16] {
        &self.0
    }

    /// `text` was committed at the caret. What is before a line break is not
    /// kept: a break may send the text, which is typing as any other.
    pub fn keep(&mut self, text: &str) {
        let line = text.rsplit(['\n', '\r']).next().unwrap_or(text);
        if line.len() < text.len() {
            self.0.clear();
        }
        self.0.extend(line.encode_utf16());
        // Whole characters, or a method would delete a part of one.
        let all = characters(&self.0);
        if let Some(first) = all.len().checked_sub(LONGEST).and_then(|first| all.get(first)) {
            self.0.drain(..first.start);
        }
    }

    /// The caret moved, or the text is another: what was typed is no longer
    /// before it.
    pub fn start_again(&mut self) {
        self.0.clear();
    }

    /// Takes the units `range`. `None`, and nothing changed, if that is not
    /// all known, or does not end at the caret: the component is told of no
    /// caret inside its text. Nor is a character known whose beginning is not:
    /// a Backspace takes it whole.
    pub fn delete(&mut self, range: Range<usize>) -> Option<Deletion> {
        if range.is_empty() || range.end != self.0.len() {
            return None;
        }
        let all = characters(&self.0);
        let first = all.iter().position(|character| character.end > range.start)?;
        let from = all.get(first)?.start;
        if from == 0 && begins_inside_a_character(&self.0) {
            return None;
        }
        let left = String::from_utf16_lossy(self.0.get(from..range.start)?);
        self.0.truncate(range.start);
        Some(Deletion { characters: all.len() - first, left })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deletion(characters: usize, left: &str) -> Deletion {
        Deletion { characters, left: left.to_owned() }
    }

    fn text(typed: &Typed) -> String {
        String::from_utf16_lossy(typed.text())
    }

    #[test]
    fn a_deletion_is_counted_in_the_characters_a_person_sees() {
        let mut typed = Typed::default();
        // An accented letter of two code points, and a family of five.
        typed.keep("ae\u{301}👨\u{200d}👩\u{200d}👧");
        assert_eq!(typed.text().len(), 11);
        assert_eq!(typed.delete(3..11), Some(deletion(1, "")));
        assert_eq!(typed.delete(2..3), Some(deletion(1, "e")), "its accent alone");
        assert_eq!(text(&typed), "ae");
        assert_eq!(typed.delete(0..2), Some(deletion(2, "")));
        assert_eq!(text(&typed), "");
    }

    #[test]
    fn what_is_not_known_or_not_before_the_caret_is_not_deleted() {
        let mut typed = Typed::default();
        typed.keep("abc");
        for range in [0..4, 1..2, 3..3, 4..4, 5..9] {
            assert_eq!(typed.delete(range.clone()), None, "{range:?}");
        }
        assert_eq!(text(&typed), "abc");
        typed.start_again();
        assert_eq!(typed.delete(0..1), None, "the caret is elsewhere");
    }

    #[test]
    fn a_character_that_begins_before_what_is_known_is_not_deleted() {
        // An accent, and a letter that completes a syllable, typed behind
        // what was there: a Backspace takes the letter before them too.
        for inside in ["\u{301}", "\u{11a8}"] {
            let mut typed = Typed::default();
            typed.keep(inside);
            typed.keep("a");
            assert_eq!(typed.delete(1..2), Some(deletion(1, "")), "the letter after {inside:?}");
            assert_eq!(typed.delete(0..1), None, "{inside:?}");
            assert_eq!(text(&typed), inside);
        }
    }

    #[test]
    fn what_is_before_a_line_break_is_not_kept() {
        let mut typed = Typed::default();
        for (new, kept) in [("a", "a"), ("\n", ""), ("b", "b"), ("c\r\nd", "d"), ("e", "de")] {
            typed.keep(new);
            assert_eq!(text(&typed), kept, "after {new:?}");
        }
    }

    #[test]
    fn what_is_kept_begins_with_a_whole_character() {
        let mut typed = Typed::default();
        for _ in 0..LONGEST + 30 {
            typed.keep("e\u{301}");
        }
        assert_eq!(text(&typed), "e\u{301}".repeat(LONGEST));
    }
}
