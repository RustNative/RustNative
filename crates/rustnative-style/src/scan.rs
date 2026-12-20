//! The one pass over style text that every splitter in this crate uses
//! (`L1-F5`): the style file's statements, a declaration block's
//! declarations (`resolve_declarations`, `styles!`), and the separators
//! inside a class or a value. It follows CSS Syntax 3's tokenizer as far as
//! splitting needs:
//!
//! - a string runs from `"` or `'` to the same quote; inside it a `\`
//!   escapes the next character, and an unescaped line break or the end of
//!   the text ends it unclosed (a bad string);
//! - outside a string a `\` escapes the next character too, so `Foo\'s`
//!   opens no string;
//! - `/* … */` is a comment, outside strings;
//! - `(` and `[` open a level, `)` and `]` close one, and a closer with
//!   nothing open is text.
//!
//! A string or comment that is never closed is recorded, so the caller can
//! report it rather than let it swallow what follows.

use std::ops::Range;

use crate::sheet::StyleError;

/// The bytes of a text outside strings, escapes and comments, each with the
/// bracket depth it sits at.
pub(crate) struct Scan<'a> {
    bytes: &'a [u8],
    index: usize,
    depth: u32,
    /// Strings that end at a line break or the end of the text.
    pub(crate) unclosed_strings: Vec<Range<usize>>,
    /// Every comment, `/*` through `*/` (or the end of the text).
    pub(crate) comments: Vec<Range<usize>>,
    /// A comment that runs to the end of the text.
    pub(crate) unclosed_comment: Option<Range<usize>>,
}

impl<'a> Scan<'a> {
    pub(crate) fn new(text: &'a str, from: usize) -> Self {
        Self {
            bytes: text.as_bytes(),
            index: from,
            depth: 0,
            unclosed_strings: Vec::new(),
            comments: Vec::new(),
            unclosed_comment: None,
        }
    }

    /// The first unclosed string or comment, as an error.
    pub(crate) fn error(&self) -> Option<StyleError> {
        if let Some(range) = self.unclosed_strings.first() {
            return Some(StyleError::new(
                "this string is never closed: close its quote (or write `\\'` for a quote that is text), \
                 or everything after it on the line would be part of it",
                range.clone(),
            ));
        }
        self.unclosed_comment.clone().map(|range| {
            StyleError::new(
                "this comment is never closed (`*/`): everything after it would be ignored",
                range,
            )
        })
    }

    fn string(&mut self, quote: u8) {
        let start = self.index;
        self.index += 1;
        while let Some(&byte) = self.bytes.get(self.index) {
            match byte {
                // A continuation byte is never ASCII, so stepping over one
                // byte of a multi-byte character misreads nothing.
                b'\\' => self.index += 2,
                b'\n' => break,
                _ if byte == quote => {
                    self.index += 1;
                    return;
                }
                _ => self.index += 1,
            }
        }
        self.index = self.index.min(self.bytes.len());
        self.unclosed_strings.push(start..self.index);
    }

    fn comment(&mut self) {
        let start = self.index;
        let end = self.bytes[start + 2..]
            .windows(2)
            .position(|pair| pair == b"*/")
            .map(|found| start + 2 + found + 2);
        if end.is_none() {
            self.unclosed_comment = Some(start..self.bytes.len());
        }
        self.index = end.unwrap_or(self.bytes.len());
        self.comments.push(start..self.index);
    }
}

impl Iterator for Scan<'_> {
    /// A byte's index, the byte, and the bracket depth outside it.
    type Item = (usize, u8, u32);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let index = self.index;
            let &byte = self.bytes.get(index)?;
            match byte {
                b'"' | b'\'' => self.string(byte),
                b'\\' => self.index = (index + 2).min(self.bytes.len()),
                b'/' if self.bytes.get(index + 1) == Some(&b'*') => self.comment(),
                b'(' | b'[' => {
                    self.index += 1;
                    self.depth += 1;
                    return Some((index, byte, self.depth - 1));
                }
                b')' | b']' => {
                    self.index += 1;
                    self.depth = self.depth.saturating_sub(1);
                    return Some((index, byte, self.depth));
                }
                _ => {
                    self.index += 1;
                    return Some((index, byte, self.depth));
                }
            }
        }
    }
}

/// The parts of `text` between top-level `separator`s (an ASCII byte), with
/// what [`Scan`] found unclosed.
#[allow(clippy::string_slice, reason = "every cut is at, or just past, an ASCII separator")]
pub(crate) fn split_scanned(text: &str, separator: u8) -> (Vec<&str>, Scan<'_>) {
    let mut scan = Scan::new(text, 0);
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, byte, depth) in scan.by_ref() {
        if byte == separator && depth == 0 {
            parts.push(&text[start..index]);
            start = index + 1;
        }
    }
    parts.push(&text[start..]);
    (parts, scan)
}

/// The parts of `text` between top-level `separator`s (an ASCII byte): for
/// a class's variants, a value list's items, a shorthand's words. A string
/// left open runs to the end of its line, as CSS reads it; the caller that
/// must refuse one uses [`split_scanned`].
pub(crate) fn split_top_level(text: &str, separator: u8) -> Vec<&str> {
    split_scanned(text, separator).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_escapes_brackets_and_comments_hide_a_separator() {
        assert_eq!(split_top_level(r#"a"x;y"b;c"#, b';'), [r#"a"x;y"b"#, "c"]);
        assert_eq!(split_top_level(r"a\;b;c", b';'), [r"a\;b", "c"]);
        assert_eq!(split_top_level("f(a;b)[c;d];e", b';'), ["f(a;b)[c;d]", "e"]);
        assert_eq!(split_top_level("a/*;*/b;c", b';'), ["a/*;*/b", "c"]);
        assert_eq!(split_top_level("a);b", b';'), ["a)", "b"]);
    }

    #[test]
    fn an_open_string_is_recorded_and_ends_at_its_line() {
        let (parts, scan) = split_scanned("a: Foo's; b: c\nd: e; f: g", b';');
        assert_eq!(parts, ["a: Foo's; b: c\nd: e", " f: g"]);
        assert_eq!(
            (scan.unclosed_strings.len(), scan.unclosed_strings.first()),
            (1, Some(&(6..14)))
        );
        let (parts, scan) = split_scanned(r"a: Foo\'s; b: c", b';');
        assert_eq!(parts, [r"a: Foo\'s", " b: c"]);
        assert!(scan.error().is_none());
    }
}
