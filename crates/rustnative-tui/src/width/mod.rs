//! Unicode display width: how many cells text takes (`PLAN.md` Milestone 38,
//! "measurement is Unicode display width … never byte or character
//! counts").
//!
//! The unit is the **grapheme cluster** (UAX #29, through
//! `unicode-segmentation`), because that is what a terminal draws in one
//! place: `e` + a combining acute is one cell, a family emoji joined by
//! zero-width joiners is one wide glyph, a flag is two regional indicators
//! in one wide glyph. A cluster's width is its first visible scalar's:
//!
//! | Scalar | Cells |
//! |---|---|
//! | East Asian Wide or Fullwidth | 2 |
//! | an emoji with emoji presentation | 2, or 1 followed by VS15 (U+FE0E) |
//! | an emoji with text presentation (`☺`, `®`, `♥`, `1`) | 1, or 2 followed by VS16 (U+FE0F) or a skin tone |
//! | East Asian Ambiguous | 1, or 2 when [`Width::ambiguous_wide`] (CJK locales) |
//! | a nonspacing or enclosing mark, a format or control character, a Hangul medial vowel or final consonant | 0 |
//! | a tab | 1: it is drawn as one blank, wherever it stands, so every measure of a line agrees |
//! | everything else | 1 |
//!
//! and a pair of regional indicators (a flag) is 2. The table is generated
//! from Unicode 17.0.0 by `width::generate::regenerate` (an ignored test).
//!
//! ```
//! use rustnative_tui::Width;
//!
//! let width = Width::default();
//! assert_eq!(width.of("abc"), 3);
//! assert_eq!(width.of("日本"), 4);
//! assert_eq!(width.of("e\u{301}"), 1, "a combining mark adds nothing");
//! assert_eq!(width.of("👩‍👩‍👧"), 2, "one joined emoji");
//! assert_eq!(width.of("🇯🇵"), 2, "one flag");
//! assert_eq!(width.of("☺"), 1);
//! assert_eq!(width.of("☺\u{fe0f}"), 2, "emoji presentation selected");
//! ```

#[cfg(test)]
#[allow(clippy::unreadable_literal, reason = "code points, in the UCD's own notation")]
mod differential;
#[cfg(test)]
mod generate;
#[allow(clippy::unreadable_literal, reason = "generated code points, in the UCD's own notation")]
mod table;

use unicode_segmentation::UnicodeSegmentation;

/// A code point's width class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// One cell (not stored in the table).
    Narrow,
    /// No cells.
    Zero,
    /// Two cells.
    Wide,
    /// East Asian Ambiguous: one cell, two in a CJK context.
    Ambiguous,
    /// An emoji with emoji presentation by default: two cells, one with VS15.
    Emoji,
    /// An emoji with text presentation by default: one cell, two with VS16
    /// or a skin tone.
    TextEmoji,
    /// Both `Ambiguous` and `TextEmoji`: two with VS16, wherever it is.
    AmbiguousEmoji,
}

fn class(scalar: char) -> Class {
    let code = u32::from(scalar);
    if code < 0x7F {
        return match scalar {
            '\0'..='\x1F' => Class::Zero,
            '#' | '*' | '0'..='9' => Class::TextEmoji,
            _ => Class::Narrow,
        };
    }
    table::RANGES
        .binary_search_by(|&(first, last, _)| {
            if last < code {
                std::cmp::Ordering::Less
            } else if first > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .map_or(Class::Narrow, |index| table::RANGES[index].2)
}

fn is_regional_indicator(scalar: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&scalar)
}

/// Whether terminals are known to draw this cluster in other numbers of cells
/// than [`Width::of_grapheme`] says: an emoji, a flag, one that a selector or
/// a joiner makes, a symbol of ambiguous width, one of several characters
/// that take space. Not a letter, nor what lines and boxes are drawn with:
/// a terminal that draws those wide is one set to, and
/// [`Width::ambiguous_wide`] is for it.
pub(crate) fn is_disputed(grapheme: &str) -> bool {
    if grapheme.is_ascii() {
        return false;
    }
    let selected = |scalar| matches!(scalar, '\u{200D}' | '\u{FE0E}' | '\u{FE0F}');
    let disputed = |scalar: char| match class(scalar) {
        Class::Emoji | Class::TextEmoji | Class::AmbiguousEmoji => true,
        Class::Ambiguous => !scalar.is_alphabetic() && !('\u{2500}'..='\u{259F}').contains(&scalar),
        Class::Zero | Class::Narrow | Class::Wide => {
            is_regional_indicator(scalar) || selected(scalar)
        }
    };
    let spacing = grapheme.chars().filter(|scalar| class(*scalar) != Class::Zero).count();
    spacing > 1 || grapheme.chars().any(disputed)
}

/// The width rules in force: whether East Asian Ambiguous characters take
/// two cells, as terminals in CJK locales draw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Width {
    ambiguous_wide: bool,
}

impl Width {
    /// The rules for `locale` (a BCP 47 tag or POSIX locale name): ambiguous
    /// characters are wide under Chinese, Japanese, and Korean, as a CJK
    /// locale's `wcwidth` makes them, and narrow everywhere else.
    /// `RUSTNATIVE_TUI_AMBIGUOUS=wide|narrow` overrides it, for a terminal
    /// configured against its locale.
    #[must_use]
    pub fn for_locale(locale: &str) -> Self {
        match std::env::var("RUSTNATIVE_TUI_AMBIGUOUS").ok().as_deref() {
            Some("wide") => return Self { ambiguous_wide: true },
            Some("narrow") => return Self { ambiguous_wide: false },
            _ => {}
        }
        let language = locale.split(['-', '_', '.']).next().unwrap_or("").to_ascii_lowercase();
        Self { ambiguous_wide: matches!(language.as_str(), "zh" | "ja" | "ko") }
    }

    /// Rules with ambiguous characters `wide` or not.
    #[must_use]
    pub const fn with_ambiguous_wide(wide: bool) -> Self {
        Self { ambiguous_wide: wide }
    }

    /// Whether ambiguous characters take two cells.
    #[must_use]
    pub const fn ambiguous_wide(&self) -> bool {
        self.ambiguous_wide
    }

    /// The cells one grapheme cluster takes: 0, 1, or 2.
    #[must_use]
    pub fn of_grapheme(&self, grapheme: &str) -> usize {
        let Some(first) = grapheme.chars().next() else { return 0 };
        if first == '\t' {
            return 1;
        }
        if is_regional_indicator(first) {
            return if grapheme.chars().filter(|c| is_regional_indicator(*c)).count() >= 2 {
                2
            } else {
                1
            };
        }
        // The first scalar that takes space sets the cluster's width.
        let mut scalars = grapheme.chars().skip_while(|scalar| class(*scalar) == Class::Zero);
        let Some(base) = scalars.next() else { return 0 };
        let presentation = scalars.find_map(|scalar| match scalar {
            // A skin tone makes an emoji of what it follows, as VS16 does.
            '\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}' => Some(2),
            '\u{FE0E}' => Some(1),
            _ => None,
        });
        match class(base) {
            Class::Zero => 0,
            Class::Narrow => 1,
            Class::Wide => 2,
            Class::Emoji => presentation.unwrap_or(2),
            Class::TextEmoji => presentation.unwrap_or(1),
            Class::AmbiguousEmoji if presentation == Some(2) => 2,
            Class::Ambiguous | Class::AmbiguousEmoji => {
                if self.ambiguous_wide {
                    2
                } else {
                    1
                }
            }
        }
    }

    /// The cells `text` takes on one line.
    #[must_use]
    pub fn of(&self, text: &str) -> usize {
        text.graphemes(true).map(|grapheme| self.of_grapheme(grapheme)).sum()
    }

    /// `text` cut to at most `columns` cells, whole clusters only, with `…`
    /// in the last cell when anything was cut. Returns the text and its
    /// width.
    #[must_use]
    pub fn truncate(&self, text: &str, columns: usize) -> (String, usize) {
        if self.of(text) <= columns {
            return (text.to_owned(), self.of(text));
        }
        if columns == 0 {
            return (String::new(), 0);
        }
        let mut out = String::new();
        let mut used = 0;
        for grapheme in text.graphemes(true) {
            let width = self.of_grapheme(grapheme);
            if used + width > columns - 1 {
                break;
            }
            out.push_str(grapheme);
            used += width;
        }
        out.push('…');
        (out, used + 1)
    }

    /// `text` broken into lines of at most `columns` cells: at line breaks
    /// first, then at spaces, then between wide characters (which CJK text
    /// breaks between), and only then inside a word, at a cluster boundary.
    /// Spaces where a line breaks are not carried to the next line. A
    /// no-break space is no place to break: it is a character of its word.
    #[must_use]
    pub fn wrap(&self, text: &str, columns: usize) -> Vec<String> {
        let columns = columns.max(1);
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let paragraph = paragraph.strip_suffix('\r').unwrap_or(paragraph);
            if paragraph.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut line = String::new();
            let mut used = 0;
            for word in split_breakable(paragraph, *self) {
                let width = self.of(&word);
                let is_space = word.chars().all(breaks_a_line);
                if used + width <= columns {
                    line.push_str(&word);
                    used += width;
                    continue;
                }
                if is_space {
                    // A break here: the space is dropped.
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                    continue;
                }
                if !line.is_empty() {
                    let whole = std::mem::take(&mut line);
                    lines.push(whole.trim_end_matches(breaks_a_line).to_owned());
                    used = 0;
                }
                // A word longer than a line breaks between clusters.
                for grapheme in word.graphemes(true) {
                    let width = self.of_grapheme(grapheme);
                    if used + width > columns && !line.is_empty() {
                        lines.push(std::mem::take(&mut line));
                        used = 0;
                    }
                    line.push_str(grapheme);
                    used += width;
                }
            }
            lines.push(line.trim_end_matches(breaks_a_line).to_owned());
        }
        lines
    }
}

/// Whether `character` is a space a line may break at.
fn breaks_a_line(character: char) -> bool {
    character.is_whitespace() && !matches!(character, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

/// Splits a paragraph into breakable pieces: runs of spaces, words, and
/// each wide character on its own, but for one beside a no-break space, which
/// is in one piece with what is on both its sides.
fn split_breakable(paragraph: &str, width: Width) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_space = false;
    let mut held = false;
    for grapheme in paragraph.graphemes(true) {
        let space = grapheme.chars().all(breaks_a_line);
        let wide = width.of_grapheme(grapheme) == 2;
        if !space && grapheme.chars().all(char::is_whitespace) {
            if current.is_empty() {
                // A wide character is a piece already.
                current = pieces.pop().unwrap_or_default();
            } else if current_space {
                pieces.push(std::mem::take(&mut current));
            }
            current.push_str(grapheme);
            (current_space, held) = (false, true);
            continue;
        }
        if std::mem::take(&mut held) && !space {
            current.push_str(grapheme);
            if wide {
                pieces.push(std::mem::take(&mut current));
            }
            continue;
        }
        if wide {
            if !current.is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            pieces.push(grapheme.to_owned());
            continue;
        }
        if !current.is_empty() && space != current_space {
            pieces.push(std::mem::take(&mut current));
        }
        current_space = space;
        current.push_str(grapheme);
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

/// The grapheme clusters of `text`, in order.
pub fn graphemes(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_follow_the_unicode_classes() {
        let width = Width::default();
        for (text, cells) in [
            ("", 0),
            ("a", 1),
            ("\t", 1), // drawn as one blank (L6-F64)
            ("\u{1b}", 0),
            ("中", 2),
            ("ｱ", 1),                // halfwidth katakana
            ("Ａ", 2),               // fullwidth A
            ("한", 2),               // a precomposed syllable
            ("\u{1100}\u{1161}", 2), // a syllable from jamo
            ("🙂", 2),
            ("👍🏽", 2), // a skin-tone modifier joins its base
            ("☝🏽", 2), // and makes an emoji of one drawn as text
            ("❤", 1),
            ("❤\u{fe0f}", 2),
            ("1", 1),
            ("1\u{fe0f}\u{20e3}", 2), // a keycap
            ("®", 1),
            ("®\u{fe0f}", 2),  // ambiguous, and an emoji
            ("±\u{fe0f}", 1),  // ambiguous, and no emoji
            ("⌚\u{fe0e}", 1), // text presentation selected
            ("中\u{fe0e}", 2), // which an ideograph has none of
            ("\u{200b}", 0),   // zero-width space
            ("\u{00ad}", 1),   // soft hyphen, as wcwidth counts it
            ("🇫", 1),          // a lone regional indicator
        ] {
            assert_eq!(width.of(text), cells, "{text:?}");
        }
    }

    #[test]
    fn ambiguous_characters_follow_the_locale() {
        assert_eq!(Width::default().of("±"), 1);
        assert_eq!(Width::with_ambiguous_wide(true).of("±"), 2);
        assert!(
            !Width::for_locale("en_US.UTF-8").ambiguous_wide()
                || std::env::var("RUSTNATIVE_TUI_AMBIGUOUS").is_ok()
        );
        assert!(
            Width::for_locale("ja-JP").ambiguous_wide()
                || std::env::var("RUSTNATIVE_TUI_AMBIGUOUS").is_ok()
        );
    }

    #[test]
    fn wrapping_breaks_at_spaces_then_between_wide_characters_then_inside_words() {
        let width = Width::default();
        assert_eq!(width.wrap("hello wide world", 10), ["hello wide", "world"]);
        assert_eq!(width.wrap("日本語の文章", 5), ["日本", "語の", "文章"]);
        assert_eq!(width.wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(width.wrap("one\ntwo", 10), ["one", "two"]);
        assert_eq!(width.wrap("", 10), [""]);
        for line in width.wrap("mixed 日本 text with a verylongword", 6) {
            assert!(width.of(&line) <= 6, "{line:?}");
        }
    }

    // U51c third review 4: a line broke at a no-break space.
    #[test]
    fn a_line_never_breaks_at_a_no_break_space() {
        let width = Width::default();
        for space in ['\u{a0}', '\u{2007}', '\u{202f}'] {
            let wrap = |text: &str, columns| {
                let lines = width.wrap(&text.replace('_', &space.to_string()), columns);
                lines.iter().map(|line| line.replace(space, "_")).collect::<Vec<_>>()
            };
            assert_eq!(wrap("about 10_000 km", 9), ["about", "10_000 km"]);
            assert_eq!(wrap("about 10_000_km", 9), ["about", "10_000_km"]);
            assert_eq!(wrap("日本_語の", 5), ["日", "本_語", "の"]);
            assert_eq!(wrap("12_円高 _x", 5), ["12_円", "高 _x"]);
            assert_eq!(wrap("a _ b_", 3), ["a _", "b_"]);
            assert_eq!(wrap("10_000", 4), ["10_0", "00"], "a word longer than its line");
        }
    }

    #[test]
    fn truncation_keeps_whole_clusters_and_marks_the_cut() {
        let width = Width::default();
        assert_eq!(width.truncate("short", 10), ("short".to_owned(), 5));
        assert_eq!(width.truncate("a longer text", 6), ("a lon…".to_owned(), 6));
        assert_eq!(width.truncate("日本語", 4), ("日…".to_owned(), 3));
        assert_eq!(width.truncate("abc", 0), (String::new(), 0));
    }

    #[test]
    fn the_table_is_sorted_and_disjoint() {
        for pair in table::RANGES.windows(2) {
            assert!(pair[0].0 <= pair[0].1 && pair[0].1 < pair[1].0, "{pair:?}");
        }
    }
}
