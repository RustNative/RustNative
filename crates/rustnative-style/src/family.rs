//! A `font-family` list, read once (fix round 4): the one parser every
//! consumer of a family value uses — the native font lookup
//! (each backend reads a typography's family with [`first_family`]), the
//! Web writer ([`crate::web::font_families`], which the browser runtime has a
//! copy of, held equal by a test) and `@theme` ([`crate::design_tokens`]).
//!
//! The list is CSS Fonts 4's: families separated by `,`, each either a
//! quoted string or a run of unquoted names separated by whitespace
//! (`Segoe UI`). Both are decoded the way CSS Syntax 3 decodes them: a `\`
//! followed by one to six hex digits (and one optional whitespace) is that
//! code point, zero, a surrogate or one past U+10FFFF being U+FFFD; a `\`
//! followed by any other character is that character; inside a string a
//! `\` before a line break (LF, CR LF, CR or FF) continues the string. So
//! `"It\'s"`, `It\'s`, `Foo\ Bar` and `\46 oo` all name what they mean, and
//! no backslash reaches a font lookup.
//!
//! A generic family (`serif`, `ui-monospace`, …) is only ever an unquoted
//! single name: `"serif"` is a font called serif, and stays one.

use std::fmt;

use crate::StyleError;
use crate::scan::split_scanned;
use crate::value::Spans;
use crate::web::css_string;

/// The generic font families, written as keywords.
pub const GENERIC_FAMILIES: [&str; 10] = [
    "system-ui",
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
];

/// The CSS-wide keywords, which are never a family name unquoted.
const CSS_WIDE: [&str; 6] = ["inherit", "initial", "unset", "revert", "revert-layer", "default"];

/// One family of a `font-family` list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FontFamily {
    /// A generic family, as its lowercase keyword.
    Generic(&'static str),
    /// A named font, decoded: no quotes, no escapes.
    Named(String),
}

impl FontFamily {
    /// A single family named by `name` as plain text (a theme's typography,
    /// a design token's array entry): the generic family it spells exactly,
    /// or the font of that name.
    #[must_use]
    pub fn of(name: &str) -> Self {
        match GENERIC_FAMILIES.iter().find(|generic| **generic == name) {
            Some(generic) => Self::Generic(generic),
            None => Self::Named(name.to_owned()),
        }
    }

    /// The family as CSS: a generic family as its keyword, a named font as
    /// a quoted [`css_string`], which nothing in the name can end.
    #[must_use]
    pub fn css(&self) -> String {
        match self {
            Self::Generic(keyword) => (*keyword).to_owned(),
            Self::Named(name) => css_string(name),
        }
    }
}

impl fmt::Display for FontFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.css())
    }
}

/// `list` as CSS, each family by [`FontFamily::css`].
#[must_use]
pub fn families_css(list: &[FontFamily]) -> String {
    list.iter().map(FontFamily::css).collect::<Vec<_>>().join(",")
}

/// A `font-family` value's families, in order, or why it is not one.
///
/// ```
/// use rustnative_style::family::{parse_families, FontFamily};
///
/// assert_eq!(
///     parse_families(r#""A, B", Segoe  UI, It\'s, serif"#),
///     Ok(vec![
///         FontFamily::Named("A, B".into()),
///         FontFamily::Named("Segoe UI".into()),
///         FontFamily::Named("It's".into()),
///         FontFamily::Generic("serif"),
///     ])
/// );
/// assert!(parse_families("A; color: red").is_err());
/// ```
///
/// # Errors
///
/// Anything unbalanced (a string never closed, a stray bracket), an empty
/// family, text after a quoted name, an unquoted character that is not part
/// of a CSS name (`:`, `;`, `#`, …), or a CSS-wide keyword written as a
/// family; with the range of the family that is wrong.
pub fn parse_families(list: &str) -> Result<Vec<FontFamily>, StyleError> {
    let (parts, scan) = split_scanned(list, b',');
    if let Some(error) = scan.errors.into_iter().next() {
        return Err(error);
    }
    let spans = Spans::of(list);
    let read = |part: &str| {
        family(part).map_err(|message| spans.error(part.trim_matches(is_space), message))
    };
    parts.into_iter().map(read).collect()
}

/// The first family of `list` — what every backend looks its font up by
/// (a typography's family is a family list). A text that is not a family
/// list (only one written by hand can be: `It's Font`) is one name, and an
/// empty text names none.
///
/// ```
/// use rustnative_style::family::{first_family, FontFamily};
///
/// assert_eq!(first_family(r#""A, B", serif"#), Some(FontFamily::Named("A, B".into())));
/// assert_eq!(first_family("ui-monospace, Consolas"), Some(FontFamily::Generic("ui-monospace")));
/// assert_eq!(first_family("It's Font"), Some(FontFamily::Named("It's Font".into())));
/// assert_eq!(first_family(" "), None);
/// ```
#[must_use]
pub fn first_family(list: &str) -> Option<FontFamily> {
    if let Ok(families) = parse_families(list) {
        return families.into_iter().next();
    }
    let name = list.trim_matches(is_space);
    (!name.is_empty()).then(|| FontFamily::Named(name.to_owned()))
}

/// CSS's whitespace.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// A character an unquoted name may hold as it is.
fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn family(part: &str) -> Result<FontFamily, String> {
    let text = part.trim_matches(is_space);
    let mut chars = text.chars().peekable();
    match chars.peek() {
        None => Err("an empty family: every `,` separates two names".to_owned()),
        Some(&quote @ ('"' | '\'')) => {
            chars.next();
            let name = string(&mut chars, quote)?;
            if chars.any(|c| !is_space(c)) {
                return Err(format!(
                    "`{text}`: text after a quoted name; separate families with `,`"
                ));
            }
            if name.is_empty() {
                return Err("an empty family name (`\"\"`)".to_owned());
            }
            Ok(FontFamily::Named(name))
        }
        Some(_) => {
            let mut words: Vec<String> = Vec::new();
            let mut word = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => match escape(&mut chars) {
                        Some(decoded) => word.push(decoded),
                        None => {
                            return Err(format!(
                                "`{text}`: a `\\` at a line break or the end of a name escapes nothing"
                            ));
                        }
                    },
                    c if is_space(c) => {
                        if !word.is_empty() {
                            words.push(std::mem::take(&mut word));
                        }
                    }
                    c if is_name(c) => word.push(c),
                    c => {
                        // The text is not echoed back in quotes: a quoted
                        // copy would keep its escapes, and the likelier
                        // mistake is an escaped `;` or `,` that was meant
                        // to end the declaration or the family.
                        let escaped = if text.contains("\\;") || text.contains("\\,") {
                            "; an escaped `;` or `,` does not end the declaration or the family"
                        } else {
                            ""
                        };
                        return Err(format!(
                            "`{text}`: `{c}` cannot be part of an unquoted family name: quote a name \
                             that holds it, or escape the character (`\\{c}`){escaped}"
                        ));
                    }
                }
            }
            words.push(word);
            if let [single] = words.as_slice() {
                let lower = single.to_ascii_lowercase();
                if let Some(generic) = GENERIC_FAMILIES.iter().find(|generic| **generic == lower) {
                    return Ok(FontFamily::Generic(generic));
                }
                if CSS_WIDE.contains(&lower.as_str()) {
                    return Err(format!(
                        "`{text}` is a CSS-wide keyword, not a family; a font of that name is written in \
                         quotes (`\"{text}\"`)"
                    ));
                }
            }
            Ok(FontFamily::Named(words.join(" ")))
        }
    }
}

/// The rest of a string opened by `quote`, decoded.
fn string(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: char,
) -> Result<String, String> {
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                // A line continuation: the break is not part of the string.
                Some('\n' | '\x0c') => {
                    chars.next();
                }
                Some('\r') => {
                    chars.next();
                    chars.next_if_eq(&'\n');
                }
                _ => name.extend(escape(chars)),
            },
            '\n' | '\r' | '\x0c' => break,
            // CSS reads a NUL as U+FFFD, as it does `\0`.
            '\0' => name.push(char::REPLACEMENT_CHARACTER),
            c if c == quote => return Ok(name),
            c => name.push(c),
        }
    }
    Err("this string is never closed: close its quote".to_owned())
}

/// The character a `\` (already read) escapes, or `None` for a `\` before
/// a line break or the end of the text, which escapes nothing.
fn escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    let first = *chars.peek()?;
    if matches!(first, '\n' | '\r' | '\x0c') {
        return None;
    }
    chars.next();
    let Some(digit) = first.to_digit(16) else {
        return Some(first);
    };
    let mut value = digit;
    for _ in 1..6 {
        match chars.peek().and_then(|c| c.to_digit(16)) {
            Some(digit) => {
                value = value * 16 + digit;
                chars.next();
            }
            None => break,
        }
    }
    // One whitespace after a hex escape ends it and is not part of the
    // text; CR LF counts as one.
    match chars.peek() {
        Some('\r') => {
            chars.next();
            chars.next_if_eq(&'\n');
        }
        Some(&c) if is_space(c) => {
            chars.next();
        }
        _ => {}
    }
    Some(char::from_u32(value).filter(|&c| c != '\0').unwrap_or(char::REPLACEMENT_CHARACTER))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> FontFamily {
        FontFamily::Named(name.to_owned())
    }

    #[test]
    fn quotes_commas_escapes_and_generics_are_read_as_css_reads_them() {
        for (text, families) in [
            (r#""Inter", serif"#, vec![named("Inter"), FontFamily::Generic("serif")]),
            (r#""A, B""#, vec![named("A, B")]),
            (r"'It\'s'", vec![named("It's")]),
            (r#""a\"b""#, vec![named("a\"b")]),
            (r"It\'s", vec![named("It's")]),
            (r"Foo\ Bar", vec![named("Foo Bar")]),
            (r"\46 oo", vec![named("Foo")]),
            (r"\000046oo", vec![named("Foo")]),
            (
                r"\0 x, \D800 y, \110000 z",
                vec![named("\u{fffd}x"), named("\u{fffd}y"), named("\u{fffd}z")],
            ),
            ("\"a\\\r\nb\"", vec![named("ab")]),
            ("\"a\\\nb\"", vec![named("ab")]),
            ("\\46\r\noo", vec![named("Foo")]),
            ("  Segoe \t UI ,SERIF", vec![named("Segoe UI"), FontFamily::Generic("serif")]),
            (r#""serif""#, vec![named("serif")]),
            (r"\73 erif", vec![FontFamily::Generic("serif")]),
            (
                "ui-monospace, Consolas",
                vec![FontFamily::Generic("ui-monospace"), named("Consolas")],
            ),
            ("Font Awesome 5 Free", vec![named("Font Awesome 5 Free")]),
            ("Noto Sans 日本", vec![named("Noto Sans 日本")]),
            (r#""inherit""#, vec![named("inherit")]),
            ("\"a\0b\"", vec![named("a\u{fffd}b")]),
        ] {
            assert_eq!(parse_families(text), Ok(families), "{text:?}");
        }
    }

    #[test]
    fn what_css_would_not_read_as_a_family_list_is_refused() {
        for text in [
            "",
            "A,",
            ",A",
            "A,,B",
            r#""""#,
            r#""A" B"#,
            "A; color: red",
            r"A\; color: #f00",
            "A: B",
            "#f00",
            "A(B)",
            "A/*c*/",
            "'open",
            "\"a\nb\"",
            "A\\",
            "A\\\nB",
            "inherit",
            "Initial",
        ] {
            assert!(
                parse_families(text).is_err(),
                "{text:?} was read as {:?}",
                parse_families(text)
            );
        }
    }

    // ERR-1
    #[test]
    fn an_error_says_which_family_is_wrong() {
        let list = "Inter,  A;B , serif";
        let error = parse_families(list).unwrap_err();
        assert_eq!(list.get(error.range), Some("A;B"), "{}", error.message);
        let error = parse_families("Inter, 'open").unwrap_err();
        assert_eq!(error.range.start, 7, "{}", error.message);
    }

    /// Round trip: whatever list the Web writer writes, this parser reads
    /// back as the same list.
    #[test]
    fn a_written_list_reads_back_as_the_same_list() {
        // A small deterministic generator: no dev-dependency needed.
        let mut seed: u64 = 0x5eed;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
        };
        // Every kind of character a name can hold once decoded; not NUL,
        // which CSS reads as U+FFFD, so no list holds it.
        let alphabet: Vec<char> =
            "aZ09 -_,;:'\"\\/*(){}[]#<>&\t\n\r\x0c\x7f\u{a0}é日\u{fffd}\u{10ffff}"
                .chars()
                .collect();
        for _ in 0..4000 {
            let list: Vec<FontFamily> = (0..=next(4))
                .map(|_| {
                    if next(4) == 0 {
                        FontFamily::Generic(GENERIC_FAMILIES[next(GENERIC_FAMILIES.len())])
                    } else {
                        let len = 1 + next(8);
                        named(&(0..len).map(|_| alphabet[next(alphabet.len())]).collect::<String>())
                    }
                })
                .collect();
            let css = families_css(&list);
            assert_eq!(parse_families(&css), Ok(list.clone()), "{list:?} written as {css:?}");
        }
    }
}
