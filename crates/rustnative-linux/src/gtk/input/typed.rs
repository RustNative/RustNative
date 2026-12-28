//! What an input method typed into a custom text target since the caret there
//! last moved: the text it is told of when it asks, and what its deletions
//! are to the component, which has no text of its own to be asked for.
//! Android keeps the same (`RnTyped`), and the browser's runtime.

use unicode_segmentation::UnicodeSegmentation as _;

/// The most characters that are kept.
const LONGEST: usize = 100;

/// The text before the caret, as far as an input method typed it. `None`
/// where no text is taken, or none can be changed: a method that is told so
/// composes instead of correcting what it wrote (ibus stops asking), while
/// one that is told of an empty text goes on trying to.
///
/// Text the component refuses is kept too, until it next changes its text by
/// itself: a component that shows what was typed only later, after a task,
/// looks the same from here, and must not lose its corrections.
#[derive(Debug, Default)]
pub(crate) struct Typed(Option<String>);

/// What a deletion of an input method's is to the component.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Deletion {
    /// How many characters go, as a person counts them (extended grapheme
    /// clusters): one Backspace each.
    pub(super) characters: usize,
    /// What is typed again: the part of the first of them that stays.
    pub(super) left: String,
}

/// Whether `text` begins inside a character: with an accent, say, that was
/// typed behind a letter nobody here knows. A Hangul syllable takes both such
/// marks and the letters that complete it, and nothing that stands alone. Not
/// seen: the second half of a flag, and what joins an Indic letter before it.
fn begins_inside_a_character(text: &str) -> bool {
    format!("\u{ac00}{text}").graphemes(true).count() == text.graphemes(true).count()
}

impl Typed {
    /// Nothing is typed yet in a node that takes text, if `takes_text`.
    pub(super) fn new(takes_text: bool) -> Self {
        Self(takes_text.then(String::new))
    }

    /// Whether the node takes text may have changed.
    pub(super) fn takes_text(&mut self, takes_text: bool) {
        if takes_text != self.0.is_some() {
            *self = Self::new(takes_text);
        }
    }

    pub(super) fn text(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// `text` was committed at the caret. What is before a line break is not
    /// kept: a break may send the text, which is typing as any other.
    pub(super) fn keep(&mut self, text: &str) {
        let Some(typed) = &mut self.0 else { return };
        let line = text.rsplit(['\n', '\r']).next().unwrap_or(text);
        if line.len() < text.len() {
            typed.clear();
        }
        typed.push_str(line);
        // Whole characters, or a method would delete a part of one.
        let mut kept = 0;
        let from = typed
            .grapheme_indices(true)
            .rev()
            .take_while(|(_, character)| {
                let first = kept == 0;
                kept += character.chars().count();
                first || kept <= LONGEST
            })
            .last()
            .map_or(0, |(from, _)| from);
        typed.drain(..from);
    }

    /// The caret moved, or the text is another: what was typed is no longer
    /// before it.
    pub(super) fn start_again(&mut self) {
        if let Some(typed) = &mut self.0 {
            typed.clear();
        }
    }

    /// Takes `chars` characters (code points) from `offset` on, counted from
    /// the caret, as `GtkIMContext::delete-surrounding` does. `None`, and
    /// nothing changed, if that is not all known, or does not end at the
    /// caret: the component is told of no caret inside its text. Nor is a
    /// character known whose beginning is not: a Backspace takes it whole.
    pub(super) fn delete(&mut self, offset: i32, chars: i32) -> Option<Deletion> {
        if chars <= 0 || offset.checked_add(chars) != Some(0) {
            return None;
        }
        let typed = self.0.as_mut()?;
        let last = usize::try_from(chars).ok()? - 1;
        let (cut, _) = typed.char_indices().rev().nth(last)?;
        let mut characters = 0;
        let mut from = cut;
        for (start, _) in typed.grapheme_indices(true).rev() {
            characters += 1;
            from = start;
            if start <= cut {
                break;
            }
        }
        if from == 0 && begins_inside_a_character(typed) {
            return None;
        }
        let left = typed.get(from..cut).unwrap_or_default().to_owned();
        typed.truncate(cut);
        Some(Deletion { characters, left })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deletion(characters: usize, left: &str) -> Deletion {
        Deletion { characters, left: left.to_owned() }
    }

    #[test]
    fn a_deletion_is_counted_in_the_characters_a_person_sees() {
        let mut typed = Typed::new(true);
        // An accented letter of two code points, and a family of five.
        typed.keep("ae\u{301}👨\u{200d}👩\u{200d}👧");
        assert_eq!(typed.delete(-5, 5), Some(deletion(1, "")));
        assert_eq!(typed.delete(-1, 1), Some(deletion(1, "e")), "its accent alone");
        assert_eq!(typed.text(), Some("ae"));
        assert_eq!(typed.delete(-2, 2), Some(deletion(2, "")));
        assert_eq!(typed.text(), Some(""));
    }

    #[test]
    fn what_is_not_known_or_not_before_the_caret_is_not_deleted() {
        let mut typed = Typed::new(true);
        typed.keep("abc");
        for (offset, chars) in [(-4, 4), (-2, 1), (-1, 2), (0, 1), (0, 0), (-1, 0), (1, -1)] {
            assert_eq!(typed.delete(offset, chars), None, "{offset}, {chars}");
        }
        assert_eq!(typed.delete(i32::MIN, i32::MAX), None);
        assert_eq!(typed.text(), Some("abc"));
        typed.start_again();
        assert_eq!(typed.delete(-1, 1), None, "the caret is elsewhere");
    }

    #[test]
    fn a_character_that_begins_before_what_is_known_is_not_deleted() {
        // An accent, and a letter that completes a syllable, typed behind
        // what was there: a Backspace takes the letter before them too.
        for inside in ["\u{301}", "\u{200d}👧", "\u{11a8}"] {
            let mut typed = Typed::new(true);
            typed.keep(inside);
            typed.keep("a");
            assert_eq!(typed.delete(-1, 1), Some(deletion(1, "")), "the letter after {inside:?}");
            let all = i32::try_from(inside.chars().count()).unwrap();
            assert_eq!(typed.delete(-all, all), None, "{inside:?}");
            assert_eq!(typed.text(), Some(inside));
        }
        for whole in ["a", "가", "\u{1100}", "👧", " "] {
            let mut typed = Typed::new(true);
            typed.keep(whole);
            assert_eq!(typed.delete(-1, 1), Some(deletion(1, "")), "{whole:?}");
        }
    }

    #[test]
    fn what_is_before_a_line_break_is_not_kept() {
        let mut typed = Typed::new(true);
        for (text, kept) in [("a", "a"), ("\n", ""), ("b", "b"), ("c\r\nd", "d"), ("e", "de")] {
            typed.keep(text);
            assert_eq!(typed.text(), Some(kept), "after {text:?}");
        }
    }

    #[test]
    fn where_no_text_is_taken_nothing_is_kept_or_deleted() {
        let mut typed = Typed::default();
        typed.keep("a");
        assert_eq!(typed.text(), None);
        assert_eq!(typed.delete(-1, 1), None);
        typed.takes_text(true);
        typed.keep("b");
        typed.takes_text(true);
        assert_eq!(typed.text(), Some("b"));
        typed.takes_text(false);
        assert_eq!(typed.text(), None);
    }

    #[test]
    fn what_is_kept_ends_and_begins_with_whole_characters() {
        let mut typed = Typed::new(true);
        for _ in 0..80 {
            typed.keep("e\u{301}");
        }
        assert_eq!(typed.text(), Some(&*"e\u{301}".repeat(LONGEST / 2)));
        let long = format!("e{}", "\u{301}".repeat(2 * LONGEST));
        typed.keep(&long);
        assert_eq!(typed.text(), Some(&*long), "one character is kept whole");
    }
}
