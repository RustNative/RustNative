//! The one pass over style text that every splitter in this crate uses
//! (`L1-F5`): the style file's statements, a declaration block's
//! declarations (`resolve_declarations`, `styles!`), a class, and the
//! separators inside a value. It follows CSS Syntax 3's tokenizer as far as
//! splitting needs:
//!
//! - a string runs from `"` or `'` to the same quote; inside it a `\`
//!   escapes the next character (a line break, CR LF included, being a
//!   line continuation), and an unescaped line break (LF, CR or FF) or the
//!   end of the text ends it unclosed (a bad string);
//! - outside a string a `\` escapes the next character too, so `Foo\'s`
//!   opens no string;
//! - `/* … */` is a comment, outside strings;
//! - `(`, `[` and `{` open a level that only the matching `)`, `]` or `}`
//!   closes.
//!
//! One structural rule covers every construct (fix round 3): anything
//! unbalanced — a string or comment never closed, an opener never closed,
//! a closer with nothing of its kind open — is a [`StyleError`] spanned to
//! it, so no construct can swallow what follows it unnoticed.

use std::ops::Range;

use crate::sheet::StyleError;

/// The bytes of a text outside strings, escapes and comments, each with the
/// number of brackets open around it.
pub(crate) struct Scan<'a> {
    bytes: &'a [u8],
    index: usize,
    /// The open `(`, `[` and `{`, innermost last.
    open: Vec<(u8, usize)>,
    finished: bool,
    /// Every unbalanced construct, in the order it was found.
    pub(crate) errors: Vec<StyleError>,
    /// Every comment, `/*` through `*/` (or the end of the text).
    pub(crate) comments: Vec<Range<usize>>,
}

impl<'a> Scan<'a> {
    pub(crate) fn new(text: &'a str, from: usize) -> Self {
        Self {
            bytes: text.as_bytes(),
            index: from,
            open: Vec::new(),
            finished: false,
            errors: Vec::new(),
            comments: Vec::new(),
        }
    }

    /// The whole of `text`, scanned.
    pub(crate) fn all(text: &'a str) -> Self {
        let mut scan = Self::new(text, 0);
        scan.by_ref().for_each(drop);
        scan
    }

    fn string(&mut self, quote: u8) {
        let start = self.index;
        self.index += 1;
        while let Some(&byte) = self.bytes.get(self.index) {
            match byte {
                // A continuation byte is never ASCII, so stepping over one
                // byte of a multi-byte character misreads nothing. A `\`
                // before CR LF continues the line past both (fix round 4).
                b'\\' if self.bytes.get(self.index + 1..self.index + 3) == Some(&b"\r\n"[..]) => {
                    self.index += 3;
                }
                b'\\' => self.index += 2,
                b'\n' | b'\r' | b'\x0c' => break,
                _ if byte == quote => {
                    self.index += 1;
                    return;
                }
                _ => self.index += 1,
            }
        }
        self.index = self.index.min(self.bytes.len());
        self.errors.push(StyleError::new(
            "this string is never closed: close its quote (or write `\\'` for a quote that is text), \
             or everything after it on the line would be part of it",
            start..self.index,
        ));
    }

    fn comment(&mut self) {
        let start = self.index;
        let end = self.bytes[start + 2..]
            .windows(2)
            .position(|pair| pair == b"*/")
            .map(|found| start + 2 + found + 2);
        if end.is_none() {
            self.errors.push(StyleError::new(
                "this comment is never closed (`*/`): everything after it would be ignored",
                start..self.bytes.len(),
            ));
        }
        self.index = end.unwrap_or(self.bytes.len());
        self.comments.push(start..self.index);
    }

    fn close(&mut self, index: usize, closer: u8) {
        let opener = match closer {
            b')' => b'(',
            b']' => b'[',
            _ => b'{',
        };
        if self.open.last().is_some_and(|&(open, _)| open == opener) {
            self.open.pop();
        } else {
            let what = match self.open.last() {
                Some(&(open, _)) => {
                    format!("the `{}` open here is not one", char::from(open))
                }
                None => format!("no `{}` is open", char::from(opener)),
            };
            self.errors.push(StyleError::new(
                format!("this `{}` closes nothing: {what}", char::from(closer)),
                index..index + 1,
            ));
        }
    }
}

impl Iterator for Scan<'_> {
    /// A byte's index, the byte, and the number of brackets open outside
    /// it (an opener and its closer both count as outside themselves).
    type Item = (usize, u8, usize);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let index = self.index;
            let Some(&byte) = self.bytes.get(index) else {
                if !self.finished {
                    self.finished = true;
                    for &(open, at) in &self.open {
                        self.errors.push(StyleError::new(
                            format!(
                                "this `{}` is never closed: everything after it would be part of it",
                                char::from(open)
                            ),
                            at..at + 1,
                        ));
                    }
                }
                return None;
            };
            match byte {
                b'"' | b'\'' => self.string(byte),
                b'\\' => self.index = (index + 2).min(self.bytes.len()),
                b'/' if self.bytes.get(index + 1) == Some(&b'*') => self.comment(),
                b'(' | b'[' | b'{' => {
                    self.index += 1;
                    self.open.push((byte, index));
                    return Some((index, byte, self.open.len() - 1));
                }
                b')' | b']' | b'}' => {
                    self.index += 1;
                    self.close(index, byte);
                    return Some((index, byte, self.open.len()));
                }
                _ => {
                    self.index += 1;
                    return Some((index, byte, self.open.len()));
                }
            }
        }
    }
}

/// The parts of `text` between top-level `separator`s (an ASCII byte), with
/// the finished scan.
pub(crate) fn split_scanned(text: &str, separator: u8) -> (Vec<&str>, Scan<'_>) {
    split_where(text, |byte| byte == separator)
}

/// The words of `text`: its parts between top-level white space, which a tab
/// and a line break are too.
pub(crate) fn split_words(text: &str) -> Vec<&str> {
    let (mut words, _) = split_where(text, |byte| byte.is_ascii_whitespace());
    words.retain(|word| !word.is_empty());
    words
}

#[allow(clippy::string_slice, reason = "every cut is at, or just past, an ASCII separator")]
fn split_where(text: &str, separates: impl Fn(u8) -> bool) -> (Vec<&str>, Scan<'_>) {
    let mut scan = Scan::new(text, 0);
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, byte, depth) in scan.by_ref() {
        if separates(byte) && depth == 0 {
            parts.push(&text[start..index]);
            start = index + 1;
        }
    }
    parts.push(&text[start..]);
    (parts, scan)
}

/// The parts of `text` between top-level `separator`s (an ASCII byte): for
/// a value list's items or a shorthand's words, inside text that was
/// already checked whole. A caller that must refuse what is unbalanced uses
/// [`split_scanned`] or [`Scan::all`].
pub(crate) fn split_top_level(text: &str, separator: u8) -> Vec<&str> {
    split_scanned(text, separator).0
}

/// `source` with every comment replaced by spaces, keeping every byte
/// offset (a line break stays a line break), and the error for a comment
/// never closed (`L1-F4`).
pub(crate) fn blank_comments(source: &str) -> (String, Option<StyleError>) {
    let scan = Scan::all(source);
    let mut out = String::with_capacity(source.len());
    let mut kept = 0;
    for comment in &scan.comments {
        out.push_str(source.get(kept..comment.start).unwrap_or_default());
        for blanked in source.get(comment.clone()).unwrap_or_default().chars() {
            if blanked == '\n' {
                out.push('\n');
            } else {
                // One space per byte keeps every later offset exact.
                out.extend(std::iter::repeat_n(' ', blanked.len_utf8()));
            }
        }
        kept = comment.end;
    }
    out.push_str(source.get(kept..).unwrap_or_default());
    let unclosed = scan.errors.into_iter().find(|error| error.message.contains("comment"));
    (out, unclosed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_escapes_brackets_and_comments_hide_a_separator() {
        assert_eq!(split_top_level(r#"a"x;y"b;c"#, b';'), [r#"a"x;y"b"#, "c"]);
        assert_eq!(split_top_level(r"a\;b;c", b';'), [r"a\;b", "c"]);
        assert_eq!(split_top_level("f(a;b)[c;d]{e;f};g", b';'), ["f(a;b)[c;d]{e;f}", "g"]);
        assert_eq!(split_top_level("a/*;*/b;c", b';'), ["a/*;*/b", "c"]);
    }

    #[test]
    fn an_escaped_quote_opens_no_string() {
        for quote in ['\'', '"'] {
            let text = format!(r"font-family: Foo\{quote}s; color: red");
            let first = format!(r"font-family: Foo\{quote}s");
            assert_eq!(split_top_level(&text, b';'), [first.as_str(), " color: red"]);
            assert!(Scan::all(&text).errors.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_blanked_comment_keeps_its_lines_and_its_length() {
        let (blanked, unclosed) = blank_comments("a/*é\n*/b/*c");
        assert_eq!(blanked, "a    \n  b   ");
        assert_eq!(unclosed.map(|error| error.range), Some(9..12));
    }

    #[test]
    fn every_unbalanced_construct_is_an_error_spanned_to_it() {
        for (text, at) in [
            ("a: Foo's; b: c", 6),
            ("a: Foo\"s; b: c", 6),
            ("a: Foo/*; b: c", 6),
            ("a: Foo(; b: c", 6),
            ("a: Foo[; b: c", 6),
            ("a: Foo{; b: c", 6),
            ("a: Foo); b: c", 6),
            ("a: Foo]; b: c", 6),
            ("a: Foo}; b: c", 6),
            ("a: f(Foo]); b: c", 8),
        ] {
            let scan = Scan::all(text);
            let first = scan.errors.first().map(|error| error.range.start);
            assert_eq!(first, Some(at), "{text}: {:?}", scan.errors);
            // Of a bracket, the bracket alone.
            if !text.contains(['\'', '"', '*']) {
                let first = scan.errors.first().map(|error| error.range.end);
                assert_eq!(first, Some(at + 1), "{text}: {:?}", scan.errors);
            }
        }
        for newline in ["\n", "\r", "\x0c"] {
            let text = format!("a: 'x{newline}b: c");
            let first = Scan::all(&text).errors.first().map(|error| error.range.clone());
            assert_eq!(first, Some(3..5), "{text:?}");
        }
        // A `\` before a line break continues the string, CR LF as well as
        // LF (fix round 4).
        for continued in ["a: 'x\\\nb'; c: d", "a: 'x\\\r\nb'; c: d", "a: 'x\\\rb'; c: d"] {
            let scan = Scan::all(continued);
            assert!(scan.errors.is_empty(), "{continued:?}: {:?}", scan.errors);
            assert_eq!(split_top_level(continued, b';').len(), 2, "{continued:?}");
        }
        let scan = Scan::all(r"a: Foo\'s; b: (c) [d] {e}");
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
    }
}
