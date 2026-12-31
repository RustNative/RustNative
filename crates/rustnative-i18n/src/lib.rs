//! Message catalogues (`PLAN.md` Milestone 46): a documented subset of
//! Fluent, CLDR plural rules for every language CLDR covers, and resolution
//! with arguments, plural categories, and grammatical gender.
//!
//! Platform-free, and free of the framework: `rustnative-core` resolves
//! messages through it, `rustnative-build` generates typed message functions
//! from it, and `rustnative i18n` extracts into and merges its files.
//!
//! # The file format
//!
//! One file per locale (`locales/<tag>.ftl`), holding these constructs:
//!
//! ```text
//! # A comment above a message is the translator's context for it.
//! -brand = RustNative
//! hello = Hello, { $name }!
//! inbox-count = { $count ->
//!     [0] Your inbox is empty.
//!     [one] You have one message.
//!    *[other] You have { $count } messages.
//! }
//! invited = { $gender ->
//!     [feminine] { $count ->
//!         [one] { $name } invited you.
//!        *[other] { $name } invited { $count } people.
//!     }
//!    *[other] { $name } invited you to their team.
//! }
//! about = About { -brand } { "{" }beta{ "}" }
//! ```
//!
//! - **Messages** (`name = pattern`) may continue on indented lines, and
//!   across blank lines followed by one. As in Fluent, the lines lose only
//!   their common indentation: `a =`, `    one`, `        two` is
//!   `one`, `    two`. Spaces and line ends around a message or variant
//!   are trimmed, but a string literal's are text (`{ " " }` at either end
//!   keeps a blank), and so is other whitespace: a no-break space or a tab
//!   at the edge stays.
//! - **Comments**: a `#` comment directly above a message is its
//!   translator's context; `##` and `###` comments describe the file and
//!   attach to nothing.
//! - **Placeables** are `{ $variable }`, `{ -term }`, and string literals
//!   (`{ "{" }`, with `\"`, `\\`, `\uXXXX`, and `\UXXXXXX` escapes).
//! - **Selectors** are `{ $variable -> … }`, and may nest. A selector
//!   whose keys are all plural categories or numbers (`[0]`, `[-1.5]`),
//!   with at least one besides `other`, selects by number: an exact number
//!   first, then the plural category (`[one]`, `[few]`, …) by the locale's
//!   CLDR cardinal rules. Any other selector (`[feminine]`, `[inf]`, or
//!   `*[other]` alone) selects by text, which is how grammatical gender is
//!   expressed. The `*` variant is the default.
//! - **Terms** (`-name = …`) are shared text messages can reference. A
//!   term's value is text and other terms; a term a locale lacks is taken
//!   from the locales it falls back to.
//!
//! Anything else Fluent has (functions, message references, attributes,
//! term arguments) is an error that names the construct.
//!
//! # What a catalogue must satisfy
//!
//! [`Catalogues::parse`] and [`Catalogues::with_file`] — the build and a
//! running application's live edit alike — refuse catalogues that would
//! show the wrong text:
//!
//! - a plural selector that lacks a category its locale uses (Polish needs
//!   `one`, `few`, `many`, and `other`), or in a language CLDR has no
//!   plural rules for;
//! - a translation that reads a variable its source message is never
//!   given, or selects on one differently (by plural category where the
//!   source passes text, or the reverse);
//! - a term no catalogue in the chain defines, a cycle of terms, terms
//!   nested more than 32 deep, a term or message whose text, with its terms written out, is longer than 64 KiB,
//!   or a catalogue whose messages come to more than 8 MiB that way in all.
//!
//! Terms are written out only while a message is formatted, so a file's
//! memory follows its size however its terms multiply, and checking it
//! takes time in proportion to its size.
//!
//! # Resolution
//!
//! Locale tags are matched without regard to case or separator (`pt-br`,
//! `pt_BR`). A locale falls back to less specific tags of the same script,
//! then to the source: `zh-Hant-TW` → `zh-TW` → `zh-Hant` → source, never to
//! `zh` (written in Simplified). Which script a language, or a language in
//! a region, is written in by default comes from CLDR's likely subtags
//! (`zh-TW` is Traditional, `sr` Cyrillic, `ha-Latn-NG` is plain `ha`); see
//! `VENDORED.md`. Where CLDR names another parent for a locale, that comes
//! before the less specific tag: `es-MX` → `es-419` → `es`, `pt-AO` →
//! `pt-PT` → `pt`, `nb` → `no`. Only an alphabetic four-letter subtag is a script
//! (`de-1996` is German with a variant).
//!
//! A variable's value, and a selector's chosen variant, is isolated from the
//! text around it with U+2068 FIRST STRONG ISOLATE … U+2069 POP DIRECTIONAL
//! ISOLATE, as Fluent does, so a left-to-right name does not reorder a
//! right-to-left sentence (or the reverse). A placeable that is the whole
//! pattern is not isolated.
//!
//! ```
//! use rustnative_i18n::{Arg, Catalogues};
//!
//! let catalogues = Catalogues::parse("en", &[
//!     ("en", "inbox = { $n ->\n    [one] One message\n   *[other] { $n } messages\n}\n"),
//!     ("pl", "inbox = { $n ->\n    [one] Jedna wiadomość\n    [few] { $n } wiadomości\n    [many] { $n } wiadomości\n   *[other] { $n } wiadomości\n}\n"),
//! ]).unwrap();
//! assert_eq!(catalogues.format("en", "inbox", &[("n", Arg::Number(1))]), "One message");
//! assert_eq!(catalogues.format("en", "inbox", &[("n", Arg::Number(5))]), "\u{2068}5\u{2069} messages");
//! assert_eq!(catalogues.format("pl", "inbox", &[("n", Arg::Number(3))]), "\u{2068}3\u{2069} wiadomości");
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::fmt;

mod casing;
mod formats;
#[doc(hidden)]
pub mod panicking;
mod plural;

pub use casing::{lowercase, uppercase};
pub use formats::{Formats, minor_digits};
pub use plural::{PluralCategory, plural_categories, plural_category};

/// How deep placeables may nest in selectors, and terms in terms.
const MAX_DEPTH: usize = 32;

/// What indents a line: Fluent's space, and the tab this subset also
/// accepts. Other Unicode whitespace (a no-break space, U+3000) is text.
const INDENT: [char; 2] = [' ', '\t'];

/// The longest text a message or term may produce from its own text and
/// terms.
const MAX_EXPANSION: usize = 64 * 1024;

/// The most text one catalogue's messages may produce, every variant
/// counted, with their terms written out.
const MAX_TOTAL_EXPANSION: usize = 8 * 1024 * 1024;

/// CLDR's likely script for each language (`ha Latn`), and for each
/// language in a region whose likely script differs (`zh_TW Hant`),
/// derived from the vendored `data/likelySubtags.xml` (the tests check it).
const DEFAULT_SCRIPTS: &str = include_str!("default-scripts.txt");

/// The locales whose parent CLDR names, each with it (`child parent`):
/// `tests/vendored.rs` derives them from `data/supplementalData.xml`.
const PARENT_LOCALES: &str = include_str!("parent-locales.txt");

/// U+2068 FIRST STRONG ISOLATE and U+2069 POP DIRECTIONAL ISOLATE.
const ISOLATE: (char, char) = ('\u{2068}', '\u{2069}');

// Steps the parser and the checks take, counted by the tests to show
// they grow linearly with the file: a ratio of counts, not a clock.
#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `count` steps of work (only in tests).
#[cfg(test)]
fn step(count: usize) {
    STEPS.with(|steps| steps.set(steps.get().saturating_add(count)));
}

#[cfg(not(test))]
fn step(_: usize) {}

/// An argument to a message.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Arg {
    /// A whole number: selects plural categories.
    Number(i64),
    /// A whole number too large for [`Arg::Number`] (above `i64::MAX`):
    /// selects plural categories and is written as a number, as it does.
    Unsigned(u64),
    /// A decimal number shown with this many fraction digits: selects
    /// plural categories by CLDR's rules for them (in English `1` is `one`,
    /// `1.0` is `other`). It is rounded to its digits first, and the plural
    /// rules and the host's formatter are both given the rounded value.
    Decimal(f64, u8),
    /// Text: selects by its value (grammatical gender, and anything else).
    Text(String),
}

impl fmt::Display for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(value) => write!(f, "{value}"),
            Self::Unsigned(value) => write!(f, "{value}"),
            Self::Decimal(value, digits) => write!(f, "{value:.*}", usize::from(*digits)),
            Self::Text(value) => f.write_str(value),
        }
    }
}

impl From<i64> for Arg {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

/// Integers that fit an `i64` are numbers.
macro_rules! number_from {
    ($($integer:ty),*) => {$(
        impl From<$integer> for Arg {
            fn from(value: $integer) -> Self {
                Self::Number(i64::from(value))
            }
        }
    )*};
}

number_from!(i8, i16, i32, u8, u16, u32);

impl From<u64> for Arg {
    /// [`Arg::Number`] when it fits an `i64`, [`Arg::Unsigned`] above.
    fn from(value: u64) -> Self {
        i64::try_from(value).map_or(Self::Unsigned(value), Self::Number)
    }
}

impl From<usize> for Arg {
    /// As a `u64` (and shown as written on a target where it is wider).
    fn from(value: usize) -> Self {
        u64::try_from(value).map_or_else(|_| Self::Text(value.to_string()), Self::from)
    }
}

impl From<f64> for Arg {
    /// A decimal with the fraction digits of its shortest form (`1.5` has
    /// one, `2.0` none); `NaN`, an infinity, and a number needing more
    /// than 255 digits are shown as written.
    fn from(value: f64) -> Self {
        let written = value.to_string();
        let digits = written.split_once('.').map_or(0, |(_, fraction)| fraction.len());
        match u8::try_from(digits) {
            Ok(digits) if value.is_finite() => Self::Decimal(value, digits),
            _ => Self::Text(written),
        }
    }
}

/// Every text a `String` is made from: what a variable that is only
/// shown took when it was `impl Into<String>`.
macro_rules! text_from {
    ($($text:ty),*) => {$(
        impl From<$text> for Arg {
            fn from(value: $text) -> Self {
                Self::Text(value.into())
            }
        }
    )*};
}

text_from!(&str, &mut str, String, &String, Box<str>, std::borrow::Cow<'_, str>, char);

/// One piece of a pattern. More of Fluent may become pieces, so a match
/// outside this crate needs a `_` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Element {
    /// Literal text.
    Text(String),
    /// `{ $name }`.
    Variable(String),
    /// `{ -name }`.
    Term(String),
    /// `{ $name -> … }`.
    Select {
        /// The variable selected on.
        selector: String,
        /// The variants, in order.
        variants: Vec<Variant>,
        /// Which variant is the default (`*`).
        default: usize,
    },
}

/// One variant of a selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// Its key: a plural category, a number, or any text.
    pub key: String,
    /// What it says.
    pub pattern: Vec<Element>,
}

/// One message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Its identifier.
    pub id: String,
    /// What it says.
    pub pattern: Vec<Element>,
    /// The comment above it: the translator's context.
    pub comment: Option<String>,
    /// The line it starts on, 1-based.
    pub line: usize,
    /// The last line it spans, 1-based: its `line` for a one-line
    /// message, else its last continuation line or closing `}` (not the
    /// blank lines after it). Lines are counted as [`str::lines`] splits
    /// them, so `line..=end_line` is the message as written, comment
    /// excluded, and nothing else needs its own copy of the continuation
    /// rule (`rustnative i18n merge` copies exactly those lines).
    pub end_line: usize,
}

/// Whether `key` is a number literal as Fluent writes them: `-?[0-9]+`,
/// optionally `.[0-9]+` (not `inf`, `NaN`, or `1e3`).
fn is_number(key: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let unsigned = key.strip_prefix('-').unwrap_or(key);
    match unsigned.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(unsigned),
    }
}

/// Whether a selector's variants select by plural category: every key is
/// a category or a number, and one is not `other` (`[feminine] …
/// *[other]`, `[inf]`, and `*[other]` alone select on text).
fn is_plural(variants: &[Variant]) -> bool {
    variants.iter().any(|variant| variant.key != "other")
        && variants
            .iter()
            .all(|variant| PluralCategory::parse(&variant.key).is_some() || is_number(&variant.key))
}

/// Calls `visit` for every element of `pattern`, variants' included.
fn walk<'a>(pattern: &'a [Element], visit: &mut impl FnMut(&'a Element)) {
    for element in pattern {
        visit(element);
        if let Element::Select { variants, .. } = element {
            for variant in variants {
                walk(&variant.pattern, visit);
            }
        }
    }
}

impl Message {
    /// Every variable it reads, and whether each selects plural categories
    /// (is a selector whose keys are all plural categories or numbers).
    #[must_use]
    pub fn variables(&self) -> BTreeMap<String, bool> {
        let mut variables = BTreeMap::new();
        walk(&self.pattern, &mut |element| match element {
            Element::Variable(name) => {
                variables.entry(name.clone()).or_insert(false);
            }
            Element::Select { selector, variants, .. } => {
                *variables.entry(selector.clone()).or_insert(false) |= is_plural(variants);
            }
            Element::Text(_) | Element::Term(_) => {}
        });
        variables
    }

    /// Every variable it selects on, and whether by plural category.
    #[must_use]
    pub fn selectors(&self) -> BTreeMap<String, bool> {
        let mut selectors = BTreeMap::new();
        walk(&self.pattern, &mut |element| {
            if let Element::Select { selector, variants, .. } = element {
                *selectors.entry(selector.clone()).or_insert(false) |= is_plural(variants);
            }
        });
        selectors
    }
}

/// A problem in a catalogue file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// The line, 1-based.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// One thing that is wrong in a set of catalogues.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CatalogueError {
    /// The locale whose file it is in.
    pub locale: String,
    /// The line, 1-based; `None` when it is no single line's.
    pub line: Option<usize>,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { locale, line, message } = self;
        match line {
            Some(line) => write!(f, "{locale}.ftl:{line}: {message}"),
            None => write!(f, "{locale}.ftl: {message}"),
        }
    }
}

impl std::error::Error for CatalogueError {}

/// Everything that is wrong in a set of catalogues, as one error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueErrors(Vec<CatalogueError>);

impl CatalogueErrors {
    /// Each of them.
    #[must_use]
    pub fn errors(&self) -> &[CatalogueError] {
        &self.0
    }

    /// The problems of `locale`'s file.
    fn of_file(locale: &str, found: Vec<ParseError>) -> Self {
        let error = |ParseError { line, message }| CatalogueError {
            locale: locale.to_owned(),
            line: Some(line),
            message,
        };
        Self(found.into_iter().map(error).collect())
    }
}

impl fmt::Display for CatalogueErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            error.fmt(f)?;
        }
        Ok(())
    }
}

impl std::error::Error for CatalogueErrors {}

/// One locale's messages and terms.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bundle {
    /// Messages, by identifier.
    pub messages: BTreeMap<String, Message>,
    /// Terms, by name (without `-`).
    pub terms: BTreeMap<String, Vec<Element>>,
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    characters.next().is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
}

/// A message's value, read by recursive descent: its first line's text
/// after `=`, then its continuation lines as written.
struct Parser<'a> {
    text: &'a str,
    at: usize,
    line: usize,
}

impl Parser<'_> {
    fn rest(&self) -> &str {
        self.text.get(self.at..).unwrap_or_default()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.at += character.len_utf8();
        if character == '\n' {
            self.line += 1;
        }
        Some(character)
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError { line: self.line, message: message.into() })
    }

    /// Fluent's blank inside a placeable: spaces and line ends (and the
    /// tab this subset also indents with), not a no-break space.
    fn skip_blank(&mut self) {
        while self.peek().is_some_and(|c| INDENT.contains(&c) || c == '\n') {
            self.bump();
        }
    }

    fn identifier(&mut self) -> String {
        let start = self.at;
        while self.peek().is_some_and(|c| {
            c.is_ascii_alphabetic()
                || (self.at > start && (c.is_ascii_digit() || c == '-' || c == '_'))
        }) {
            self.bump();
        }
        self.text.get(start..self.at).unwrap_or_default().to_owned()
    }

    /// Text and placeables, up to the end — or, in a variant, up to the
    /// line that starts the next variant or closes the selector.
    ///
    /// Spaces and line ends written around the pattern are trimmed (only
    /// those, as in Fluent: a no-break space is text), but a string
    /// literal's are text (`{ " " }` keeps a blank), so trimming happens
    /// here, where the two are still told apart. Continuation lines lose
    /// their common indentation, in one pass at the end.
    fn pattern(&mut self, depth: usize, in_variant: bool) -> Result<Vec<Element>, ParseError> {
        let mut out = Vec::new();
        let mut literal = String::new();
        // Where each continuation line starts (the element its text
        // becomes, the offset in it, and the line's own indentation), and
        // the least indentation among them: Fluent removes only that much.
        let mut starts: Vec<(usize, usize, usize)> = Vec::new();
        let mut indent = usize::MAX;
        // Whether anything but source blanks has been read, and how many
        // bytes at the end of `literal` are source blanks.
        let mut begun = false;
        let mut blank_tail = 0;
        loop {
            match self.peek() {
                None => break,
                Some('{') => {
                    self.bump();
                    self.placeable(depth + 1, &mut out, &mut literal)?;
                    begun = true;
                    blank_tail = 0;
                }
                Some('}') if in_variant => break,
                Some('}') => {
                    return self.error("a `}` closes nothing: write `{ \"}\" }` for the character");
                }
                Some('\n') => {
                    let next = self.rest().get(1..).unwrap_or_default();
                    let text = next.trim_start_matches(INDENT);
                    match text.chars().next() {
                        Some('[' | '*' | '}') if in_variant => break,
                        Some('[' | '*') => {
                            self.bump();
                            return self.error(
                                "a line starting `[` or `*[` is a variant, which belongs inside `{ $variable -> … }`",
                            );
                        }
                        Some('.') => {
                            self.bump();
                            return self.error("attributes (`.name = …`) are not in this subset");
                        }
                        // A blank line: kept, and not counted for indentation.
                        Some('\n') | None => {}
                        Some(_) => {
                            let own = next.len() - text.len();
                            indent = indent.min(own);
                            if begun {
                                starts.push((out.len(), literal.len() + 1, own));
                            }
                        }
                    }
                    self.bump();
                    if begun {
                        literal.push('\n');
                        blank_tail += 1;
                    } else {
                        // Before any text, a line's indentation is not text.
                        while self.peek().is_some_and(|c| INDENT.contains(&c)) {
                            self.bump();
                        }
                    }
                }
                Some(character) => {
                    self.bump();
                    // Fluent's blank is U+0020: a no-break space or a tab
                    // at the edge is text.
                    if character == ' ' {
                        if begun {
                            literal.push(character);
                            blank_tail += 1;
                        }
                    } else {
                        begun = true;
                        blank_tail = 0;
                        literal.push(character);
                    }
                }
            }
        }
        literal.truncate(literal.len() - blank_tail);
        if !literal.is_empty() {
            out.push(Element::Text(literal));
        }
        let mut starts = starts.into_iter().peekable();
        for (index, element) in out.iter_mut().enumerate() {
            let Element::Text(text) = element else { continue };
            let mut kept = String::new();
            let mut from = 0;
            while let Some((_, offset, own)) = starts.next_if(|(at, ..)| *at == index) {
                // The text may end inside the line (trailing blanks cut).
                let offset = offset.min(text.len());
                kept.push_str(text.get(from..offset).unwrap_or_default());
                from = (offset + own.min(indent)).min(text.len());
            }
            if from > 0 {
                kept.push_str(text.get(from..).unwrap_or_default());
                step(kept.len());
                *text = kept;
            }
        }
        Ok(out)
    }

    /// After a `{`: one placeable, through its `}`.
    fn placeable(
        &mut self,
        depth: usize,
        out: &mut Vec<Element>,
        literal: &mut String,
    ) -> Result<(), ParseError> {
        if depth > MAX_DEPTH {
            return self.error(format!("placeables are nested too deeply (over {MAX_DEPTH})"));
        }
        self.skip_blank();
        let flush = |out: &mut Vec<Element>, literal: &mut String, element: Element| {
            if !literal.is_empty() {
                out.push(Element::Text(std::mem::take(literal)));
            }
            out.push(element);
        };
        match self.peek() {
            Some('"') => {
                let text = self.string()?;
                self.skip_blank();
                if self.rest().starts_with("->") {
                    return self.error("selecting on a string literal is not in this subset");
                }
                self.close()?;
                literal.push_str(&text);
            }
            Some('$') => {
                self.bump();
                let name = self.identifier();
                if name.is_empty() {
                    return self.error("`$` is not followed by a variable name");
                }
                self.skip_blank();
                if self.rest().starts_with("->") {
                    self.at += 2;
                    let select = self.select(&name, depth)?;
                    flush(out, literal, select);
                } else {
                    self.close()?;
                    flush(out, literal, Element::Variable(name));
                }
            }
            Some('-') => {
                self.bump();
                let name = self.identifier();
                if name.is_empty() {
                    return self.error("`-` is not followed by a term name");
                }
                self.skip_blank();
                if self.peek() == Some('(') {
                    return self.error("term arguments (`-term(…)`) are not in this subset");
                }
                if self.peek() == Some('.') {
                    return self
                        .error("term attributes (`-term.attribute`) are not in this subset");
                }
                if self.rest().starts_with("->") {
                    return self.error("selecting on a term is not in this subset");
                }
                self.close()?;
                flush(out, literal, Element::Term(name));
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let name = self.identifier();
                self.skip_blank();
                return if self.peek() == Some('(') {
                    self.error(format!("functions (`{name}(…)`) are not in this subset"))
                } else {
                    self.error(format!(
                        "message references (`{{ {name} }}`) are not in this subset: use a term (`{{ -{name} }}`)"
                    ))
                };
            }
            None => return self.error("a `{` is never closed"),
            Some(_) => {
                let shown: String = self.rest().chars().take_while(|c| *c != '}').collect();
                return self.error(format!(
                    "`{{ {} }}` is not a placeable this subset has: use `{{ $variable }}`, `{{ -term }}`, `{{ \"text\" }}`, or `{{ $variable -> … }}`",
                    shown.trim()
                ));
            }
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), ParseError> {
        self.skip_blank();
        match self.bump() {
            Some('}') => Ok(()),
            None => self.error("a `{` is never closed"),
            Some(found) => self.error(format!("`{found}` where the placeable's `}}` belongs")),
        }
    }

    /// A string literal, from its opening `"`.
    fn string(&mut self) -> Result<String, ParseError> {
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(text),
                Some('\\') => match self.bump() {
                    Some(escaped @ ('"' | '\\')) => text.push(escaped),
                    Some(kind @ ('u' | 'U')) => {
                        let length = if kind == 'u' { 4 } else { 6 };
                        let digits: String = self.rest().chars().take(length).collect();
                        let character = (digits.len() == length)
                            .then(|| u32::from_str_radix(&digits, 16).ok())
                            .flatten()
                            .and_then(char::from_u32);
                        let Some(character) = character else {
                            return self.error(format!("`\\{kind}{digits}` is not a character"));
                        };
                        self.at += length;
                        text.push(character);
                    }
                    _ => {
                        return self.error(
                            "a string literal escapes only `\\\"`, `\\\\`, `\\u`, and `\\U`",
                        );
                    }
                },
                Some('\n') | None => return self.error("a string literal is never closed"),
                Some(character) => text.push(character),
            }
        }
    }

    /// After `$selector ->`: the variants, through the closing `}`.
    fn select(&mut self, selector: &str, depth: usize) -> Result<Element, ParseError> {
        let mut variants: Vec<Variant> = Vec::new();
        let mut keys = std::collections::BTreeSet::new();
        let mut default = None;
        loop {
            self.skip_blank();
            let is_default = match self.peek() {
                Some('}') => {
                    self.bump();
                    break;
                }
                None => return self.error(format!("`{{ ${selector} -> …` is never closed")),
                Some('*') => {
                    self.bump();
                    true
                }
                Some('[') => false,
                Some(_) => {
                    let line: String = self.rest().chars().take_while(|c| *c != '\n').collect();
                    return self.error(format!("`{line}` is not a variant (`[key] text`)"));
                }
            };
            if self.bump() != Some('[') {
                return self.error("`*` is not followed by a variant's `[key]`");
            }
            let line: String = self.rest().chars().take_while(|c| *c != '\n').collect();
            let Some(length) = line.find(']') else {
                return self.error("a variant's `[` is never closed");
            };
            let key = line.get(..length).unwrap_or_default().trim_matches(INDENT).to_owned();
            self.at += length + 1;
            if key.is_empty() {
                return self.error(format!("`${selector}` has a variant with an empty key"));
            }
            step(1);
            if !keys.insert(key.clone()) {
                return self.error(format!("`${selector}` has two `[{key}]` variants"));
            }
            if is_default {
                if default.is_some() {
                    return self.error(format!("`${selector}` has two default (`*`) variants"));
                }
                default = Some(variants.len());
            }
            let pattern = self.pattern(depth, true)?;
            variants.push(Variant { key, pattern });
        }
        let Some(default) = default else {
            return self.error(format!("`${selector}` has no default (`*`) variant"));
        };
        Ok(Element::Select { selector: selector.to_owned(), variants, default })
    }
}

/// Parses one locale's file.
///
/// # Errors
///
/// Every construct outside the subset, with its line.
pub fn parse(source: &str) -> Result<Bundle, Vec<ParseError>> {
    // Notepad writes UTF-8 with a byte-order mark.
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut bundle = Bundle::default();
    let mut errors = Vec::new();
    let mut comment: Vec<String> = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let number = index + 1;
        index += 1;
        let trimmed_line = line.trim_matches(INDENT);
        if trimmed_line.is_empty() {
            comment.clear();
            continue;
        }
        if trimmed_line.starts_with("##") {
            // A group or resource comment describes the file, not the
            // message below it.
            comment.clear();
            continue;
        }
        if let Some(text) = trimmed_line.strip_prefix('#') {
            comment.push(text.trim_matches(' ').to_owned());
            continue;
        }
        if line.starts_with(INDENT) {
            errors.push(ParseError {
                line: number,
                message: "an indented line outside a message".into(),
            });
            continue;
        }
        let Some((name, first)) = line.split_once('=') else {
            errors.push(ParseError {
                line: number,
                message: format!("`{trimmed_line}` is not `name = text`"),
            });
            continue;
        };
        // The value continues on indented lines (and a selector's closing
        // `}` on its own line), across blank lines followed by one; the
        // parser removes their common indentation.
        // Only spaces are cut from the text: a no-break space or a tab at
        // either end is the translator's.
        let mut value: Vec<&str> = vec![first.trim_matches(' ')];
        loop {
            let mut ahead = index;
            while lines.get(ahead).is_some_and(|line| line.trim_matches(INDENT).is_empty()) {
                ahead += 1;
            }
            let Some(next) = lines.get(ahead) else { break };
            if !(next.starts_with(INDENT) || next.trim_matches(INDENT) == "}") {
                break;
            }
            value.extend(std::iter::repeat_n("", ahead - index));
            value.push(next.trim_end_matches(' '));
            index = ahead + 1;
        }
        // Only spaces around the name: a no-break space before it is
        // neither indentation nor part of a name, so the line is an error.
        let name = name.trim_matches(INDENT);
        let (is_term, id) = name.strip_prefix('-').map_or((false, name), |id| (true, id));
        if !is_identifier(id) {
            errors.push(ParseError {
                line: number,
                message: format!("`{name}` is not a message name"),
            });
            comment.clear();
            continue;
        }
        let text = value.join("\n");
        let mut parser = Parser { text: &text, at: 0, line: number };
        let pattern = parser.pattern(0, false);
        let defined =
            if is_term { bundle.terms.contains_key(id) } else { bundle.messages.contains_key(id) };
        if defined {
            errors.push(ParseError { line: number, message: format!("`{name}` is defined twice") });
        }
        match pattern {
            Ok(pattern) if is_term => {
                if pattern
                    .iter()
                    .any(|element| !matches!(element, Element::Text(_) | Element::Term(_)))
                {
                    errors.push(ParseError {
                        line: number,
                        message: format!(
                            "`{name}`: a term's value is text and `{{ -term }}` references in this subset"
                        ),
                    });
                }
                bundle.terms.insert(id.to_owned(), pattern);
            }
            Ok(pattern) => {
                let context = (!comment.is_empty()).then(|| comment.join("\n"));
                bundle.messages.insert(
                    id.to_owned(),
                    Message {
                        id: id.to_owned(),
                        pattern,
                        comment: context,
                        line: number,
                        end_line: index,
                    },
                );
            }
            Err(error) => errors.push(error),
        }
        comment.clear();
    }
    if errors.is_empty() { Ok(bundle) } else { Err(errors) }
}

/// Languages whose code was changed, with the one they have now: what Java, and
/// so an older Android, still calls Hebrew, Indonesian and Yiddish. They are
/// CLDR's aliases (`languageAlias`, reason `deprecated`), the ones a host says.
const OLD_LANGUAGES: [(&str, &str); 3] = [("iw", "he"), ("in", "id"), ("ji", "yi")];

/// `tag` in canonical case, separated by `-`, and with its language's code of
/// today: `pt_br` → `pt-BR`, `zh-hant-tw` → `zh-Hant-TW`, `iw_IL` → `he-IL`.
#[must_use]
pub fn normalize_locale(tag: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut extension = false;
    for (index, part) in tag.split(['-', '_']).filter(|part| !part.is_empty()).enumerate() {
        extension |= index > 0 && part.len() == 1;
        let alphabetic = part.bytes().all(|byte| byte.is_ascii_alphabetic());
        out.push(if index == 0 {
            let language = part.to_ascii_lowercase();
            OLD_LANGUAGES
                .iter()
                .find(|(old, _)| *old == language)
                .map_or(language, |(_, new)| (*new).to_owned())
        } else if extension {
            part.to_ascii_lowercase()
        } else if part.len() == 4 && alphabetic {
            let lower = part.to_ascii_lowercase();
            let mut characters = lower.chars();
            characters.next().map_or(String::new(), |first| {
                first.to_ascii_uppercase().to_string() + characters.as_str()
            })
        } else if (part.len() == 2 && alphabetic)
            || (part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            part.to_ascii_uppercase()
        } else {
            part.to_ascii_lowercase()
        });
    }
    out.join("-")
}

/// CLDR's likely script for `tag`: a language (`ha`), or a language in a
/// region (`zh_TW`) where that differs from the language's.
fn likely_script(tag: &str) -> Option<&'static str> {
    static TABLE: std::sync::OnceLock<BTreeMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    TABLE
        .get_or_init(|| DEFAULT_SCRIPTS.lines().filter_map(|line| line.split_once(' ')).collect())
        .get(tag)
        .copied()
}

/// CLDR's parent for `tag`, where it is not the less specific tag: another
/// locale, or `root` for none.
fn parent_locale(tag: &str) -> Option<&'static str> {
    static TABLE: std::sync::OnceLock<BTreeMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    TABLE
        .get_or_init(|| PARENT_LOCALES.lines().filter_map(|line| line.split_once(' ')).collect())
        .get(tag)
        .copied()
}

/// The tags that answer for `locale`, most specific first: its own names,
/// then those of its parent, and so on. A less specific tag is of the same
/// script; a parent that CLDR names may be of another language (`nb` has
/// `no`).
fn candidates(locale: &str) -> Vec<String> {
    chain(locale, parent_locale)
}

/// [`candidates`], with the parents that `parent` names.
fn chain<'a>(locale: &str, parent: impl Fn(&str) -> Option<&'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut next = Some(normalize_locale(locale));
    while let Some(tag) = next.take() {
        for names in names(&tag) {
            let above = names.iter().find_map(|name| parent(name));
            for name in names {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            match above {
                Some("root") => return out,
                // One that was there already would lead round in a circle.
                Some(above) if !out.iter().any(|name| name == above) => {
                    next = Some(above.to_owned());
                    break;
                }
                _ => {}
            }
        }
    }
    out
}

/// The names of the normalized `tag` itself (`zh-Hant-TW` and `zh-TW` are
/// one locale), then those of its language in the same script.
fn names(tag: &str) -> [Vec<String>; 2] {
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or_default().to_owned();
    let (mut script, mut region) = (None, None);
    let alphabetic = |part: &str| part.bytes().all(|byte| byte.is_ascii_alphabetic());
    // Up to the first singleton (`-u-…`); a variant (`1996`) is neither.
    for part in parts.take_while(|part| part.len() > 1) {
        if part.len() == 4 && alphabetic(part) && script.is_none() && region.is_none() {
            script = Some(part);
        } else if region.is_none()
            && ((part.len() == 2 && alphabetic(part))
                || (part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit())))
        {
            region = Some(part);
        }
    }
    let default = likely_script(&language);
    // The script the region implies, where it differs from the language's.
    let implied = region.and_then(|region| likely_script(&format!("{language}_{region}")));
    let wanted = script.or(implied);
    let mut own = vec![tag.to_owned()];
    if let Some(region) = region {
        if let Some(script) = wanted {
            own.push(format!("{language}-{script}-{region}"));
        }
        if wanted.is_none() || implied.or(default) == wanted {
            own.push(format!("{language}-{region}"));
        }
    }
    let mut general: Vec<String> =
        wanted.iter().map(|script| format!("{language}-{script}")).collect();
    if wanted.is_none() || wanted == default {
        general.push(language);
    }
    [own, general]
}

/// Every locale's bundle, and which locale is the source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalogues {
    source: String,
    bundles: BTreeMap<String, Bundle>,
}

/// A text shown in place of a missing message: its key, bracketed, so it is
/// found on screen rather than silently empty.
#[must_use]
pub fn missing(id: &str) -> String {
    format!("⟦{id}⟧")
}

/// Every term `pattern` references.
fn term_references(pattern: &[Element]) -> Vec<&str> {
    let mut found = Vec::new();
    walk(pattern, &mut |element| {
        if let Element::Term(name) = element {
            found.push(name.as_str());
        }
    });
    found
}

/// The text `pattern` holds and its terms add, every variant counted;
/// `terms` holds each term's length written out.
fn static_length(pattern: &[Element], terms: &BTreeMap<String, usize>) -> usize {
    let mut length = 0_usize;
    walk(pattern, &mut |element| match element {
        Element::Text(text) => length = length.saturating_add(text.len()),
        Element::Term(name) => {
            length = length.saturating_add(terms.get(name).copied().unwrap_or(0));
        }
        Element::Variable(_) | Element::Select { .. } => {}
    });
    length
}

impl Catalogues {
    /// Parses each `(locale, source)`; `source_locale` is the one messages
    /// are written in first and fall back to.
    ///
    /// # Errors
    ///
    /// Each file's errors, or what [`Catalogues::from_bundles`] refuses.
    pub fn parse(source_locale: &str, files: &[(&str, &str)]) -> Result<Self, CatalogueErrors> {
        let mut bundles = Vec::new();
        let mut errors = Vec::new();
        for (locale, text) in files {
            match parse(text) {
                Ok(bundle) => bundles.push(((*locale).to_owned(), bundle)),
                Err(found) => errors.extend(CatalogueErrors::of_file(locale, found).0),
            }
        }
        if errors.is_empty() {
            Self::from_bundles(source_locale, bundles)
        } else {
            Err(CatalogueErrors(errors))
        }
    }

    /// Catalogues of parsed bundles, `(locale, bundle)`; `source_locale` is
    /// the one messages are written in first and fall back to.
    ///
    /// # Errors
    ///
    /// Everything the crate documentation's "What a catalogue must
    /// satisfy" lists, each with its locale and line; and two bundles for
    /// one locale (`pt-br` and `pt-BR`).
    pub fn from_bundles(
        source_locale: &str,
        bundles: impl IntoIterator<Item = (String, Bundle)>,
    ) -> Result<Self, CatalogueErrors> {
        let mut errors = Vec::new();
        let mut keyed = BTreeMap::new();
        for (locale, bundle) in bundles {
            let tag = normalize_locale(&locale);
            if keyed.insert(tag.clone(), bundle).is_some() {
                errors.push(CatalogueError {
                    message: format!("two catalogues are for the locale `{tag}`"),
                    locale: tag,
                    line: None,
                });
            }
        }
        let catalogues = Self { source: normalize_locale(source_locale), bundles: keyed };
        catalogues.check(&mut errors);
        if errors.is_empty() { Ok(catalogues) } else { Err(CatalogueErrors(errors)) }
    }

    /// These catalogues with `locale`'s file replaced by `source` — a
    /// translator's edit, applied to a running application.
    ///
    /// # Errors
    ///
    /// The file's errors, and what [`Catalogues::from_bundles`] refuses.
    pub fn with_file(&self, locale: &str, source: &str) -> Result<Self, CatalogueErrors> {
        let bundle = parse(source).map_err(|found| CatalogueErrors::of_file(locale, found))?;
        let mut bundles = self.bundles.clone();
        bundles.insert(normalize_locale(locale), bundle);
        Self::from_bundles(&self.source, bundles)
    }

    /// The source locale.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The locales with a bundle, normalized (`pt-BR`).
    pub fn locales(&self) -> impl Iterator<Item = &str> {
        self.bundles.keys().map(String::as_str)
    }

    /// One locale's bundle.
    #[must_use]
    pub fn bundle(&self, locale: &str) -> Option<&Bundle> {
        self.bundles.get(&normalize_locale(locale))
    }

    /// The bundles that answer for `locale`, in order: its own,
    /// those it falls back to ([`candidates`]), then the source's.
    fn chain(&self, locale: &str) -> Vec<(&str, &Bundle)> {
        let mut tags = candidates(locale);
        if !tags.contains(&self.source) {
            tags.push(self.source.clone());
        }
        tags.iter()
            .filter_map(|tag| self.bundles.get_key_value(tag.as_str()))
            .map(|(tag, bundle)| (tag.as_str(), bundle))
            .collect()
    }

    /// The lengths of `locale`'s terms written out through its chain;
    /// what is wrong with them goes to `errors`, each problem once.
    fn term_lengths(
        &self,
        locale: &str,
        bundle: &Bundle,
        errors: &mut Vec<CatalogueError>,
    ) -> BTreeMap<String, usize> {
        let mut terms =
            Terms { chain: self.chain(locale), states: BTreeMap::new(), errors: Vec::new() };
        for name in bundle.terms.keys() {
            terms.measure(name, &mut Vec::new());
        }
        for message in bundle.messages.values() {
            for name in term_references(&message.pattern) {
                terms.measure(name, &mut Vec::new());
            }
        }
        errors.extend(terms.errors.into_iter().map(|message| CatalogueError {
            locale: locale.to_owned(),
            line: None,
            message,
        }));
        terms
            .states
            .into_iter()
            .filter_map(|(name, state)| match state {
                Term::Measured { length, .. } => Some((name.to_owned(), length)),
                Term::Measuring | Term::Failed => None,
            })
            .collect()
    }

    /// Terms, plural completeness, the translations against the source,
    /// and message sizes.
    fn check(&self, errors: &mut Vec<CatalogueError>) {
        let reference = self.bundles.get(&self.source);
        for (locale, bundle) in &self.bundles {
            let terms = self.term_lengths(locale, bundle, errors);
            let mut total = 0_usize;
            for (id, message) in &bundle.messages {
                let wrong = |problem: String| CatalogueError {
                    locale: locale.clone(),
                    line: Some(message.line),
                    message: format!("`{id}` {problem}"),
                };
                let length = static_length(&message.pattern, &terms);
                total = total.saturating_add(length);
                if length > MAX_EXPANSION {
                    errors.push(wrong(format!(
                        "is longer than {MAX_EXPANSION} bytes with its terms written out"
                    )));
                }
                walk(&message.pattern, &mut |element| {
                    let Element::Select { selector, variants, .. } = element else { return };
                    if !is_plural(variants) {
                        return;
                    }
                    let Some(categories) = plural_categories(locale) else {
                        errors.push(wrong(format!(
                            "selects on `${selector}` by plural category, but CLDR has no plural rules for `{locale}`"
                        )));
                        return;
                    };
                    let lacking: Vec<String> = categories
                        .iter()
                        .map(|category| category.name())
                        .filter(|name| !variants.iter().any(|variant| variant.key == *name))
                        .map(|name| format!("[{name}]"))
                        .collect();
                    if !lacking.is_empty() {
                        errors.push(wrong(format!(
                            "selects on `${selector}` without the {locale} plural categories {}",
                            lacking.join(", ")
                        )));
                    }
                });
                let Some(original) = reference
                    .filter(|_| *locale != self.source)
                    .and_then(|reference| reference.messages.get(id))
                else {
                    continue;
                };
                let passed = original.variables();
                for variable in message.variables().keys() {
                    if !passed.contains_key(variable) {
                        errors.push(wrong(format!(
                            "reads `${variable}`, which {}.ftl's `{id}` is never given",
                            self.source
                        )));
                    }
                }
                for (selector, plural) in message.selectors() {
                    match passed.get(&selector) {
                        Some(true) if !plural => errors.push(wrong(format!(
                            "selects on `${selector}` by text, but {}.ftl passes it as a number",
                            self.source
                        ))),
                        Some(false) if plural => errors.push(wrong(format!(
                            "selects on `${selector}` by plural category, but {}.ftl passes it as text",
                            self.source
                        ))),
                        _ => {}
                    }
                }
            }
            if total > MAX_TOTAL_EXPANSION {
                errors.push(CatalogueError {
                    locale: locale.clone(),
                    line: None,
                    message: format!(
                        "its messages come to more than {MAX_TOTAL_EXPANSION} bytes in all with their terms written out"
                    ),
                });
            }
        }
    }

    /// Formats message `id` for `locale` with `args`. A missing message is
    /// shown as its key (`⟦id⟧`); a missing argument as `{$name}`. Numbers
    /// are written with ASCII digits; [`Catalogues::format_with`] lets the
    /// host write them.
    #[must_use]
    pub fn format(&self, locale: &str, id: &str, args: &[(&str, Arg)]) -> String {
        self.write(locale, id, args, None)
    }

    /// [`Catalogues::format`], with each number argument written by
    /// `number(value, fraction_digits)` — the host's locale-aware
    /// formatting.
    #[must_use]
    pub fn format_with(
        &self,
        locale: &str,
        id: &str,
        args: &[(&str, Arg)],
        number: &dyn Fn(f64, u8) -> String,
    ) -> String {
        self.write(locale, id, args, Some(number))
    }

    fn write(
        &self,
        locale: &str,
        id: &str,
        args: &[(&str, Arg)],
        number: Option<&dyn Fn(f64, u8) -> String>,
    ) -> String {
        for (tag, bundle) in self.chain(locale) {
            if let Some(message) = bundle.messages.get(id) {
                let mut out = String::new();
                let terms = self.chain(tag);
                let writer = Writer { locale: tag, terms: &terms, args, number };
                writer.pattern(&mut out, &message.pattern);
                return out;
            }
        }
        missing(id)
    }
}

/// What the term check knows of one term.
enum Term {
    /// Being measured: reaching it again is a cycle.
    Measuring,
    /// Its length written out, and how many terms deep it nests (itself
    /// counted).
    Measured { length: usize, height: usize },
    /// Refused; the reason is already in the errors.
    Failed,
}

/// The term check for one locale. Each term is measured once, whether it
/// passes or fails, and each problem is reported once where it is found,
/// so the check takes steps in proportion to the terms' size however
/// often they are referenced: a translator's file cannot make it slow.
struct Terms<'a> {
    chain: Vec<(&'a str, &'a Bundle)>,
    states: BTreeMap<&'a str, Term>,
    errors: Vec<String>,
}

impl<'a> Terms<'a> {
    /// The length and height of term `name`, reached through `stack`; its
    /// text is never built. `None` when it is refused.
    fn measure(&mut self, name: &'a str, stack: &mut Vec<&'a str>) -> Option<(usize, usize)> {
        step(1);
        match self.states.get(name) {
            Some(Term::Measured { length, height }) => return Some((*length, *height)),
            Some(Term::Failed) => return None,
            Some(Term::Measuring) => {
                let from = stack.iter().position(|seen| *seen == name).unwrap_or(0);
                let cycle = stack.get(from..).unwrap_or_default().join("`, `-");
                self.errors.push(format!("the terms `-{cycle}` refer to each other in a cycle"));
                return None;
            }
            None => {}
        }
        let found = self.chain.iter().find_map(|&(_, bundle)| bundle.terms.get(name));
        let Some(pattern) = found else {
            let tags: Vec<&str> = self.chain.iter().map(|(tag, _)| *tag).collect();
            self.errors.push(match stack.last() {
                Some(user) => {
                    format!("`-{user}` uses `-{name}`, which none of {} defines", tags.join(", "))
                }
                None => format!("`-{name}` is used, but none of {} defines it", tags.join(", ")),
            });
            self.states.insert(name, Term::Failed);
            return None;
        };
        self.states.insert(name, Term::Measuring);
        stack.push(name);
        let measured = self.add_up(name, pattern, stack);
        stack.pop();
        self.states.insert(
            name,
            measured.map_or(Term::Failed, |(length, height)| Term::Measured { length, height }),
        );
        measured
    }

    /// Reports a chain too deep, named by the term it starts from (the
    /// root of `stack`): `name`, where the limit was reached, may be a
    /// short term that only a deep chain leads to.
    fn too_deep(&mut self, name: &str, stack: &[&str]) {
        let root = stack.first().copied().unwrap_or(name);
        self.errors.push(if root == name {
            format!("`-{name}` nests terms more than {MAX_DEPTH} deep")
        } else {
            format!("`-{root}` nests terms more than {MAX_DEPTH} deep (through `-{name}`)")
        });
    }

    /// The length and height of term `name`'s `pattern`.
    fn add_up(
        &mut self,
        name: &str,
        pattern: &'a [Element],
        stack: &mut Vec<&'a str>,
    ) -> Option<(usize, usize)> {
        let (mut length, mut height) = (0_usize, 1);
        for element in pattern {
            step(1);
            match element {
                Element::Text(part) => length = length.saturating_add(part.len()),
                Element::Term(inner) => {
                    // A term nested past the limit is refused without
                    // going deeper, so the recursion stays shallow.
                    if stack.len() >= MAX_DEPTH {
                        self.too_deep(name, stack);
                        return None;
                    }
                    let (inner_length, inner_height) = self.measure(inner, stack)?;
                    length = length.saturating_add(inner_length);
                    height = height.max(inner_height + 1);
                }
                // `parse` refuses these in a term.
                Element::Variable(_) | Element::Select { .. } => {}
            }
        }
        if height > MAX_DEPTH {
            self.too_deep(name, stack);
            return None;
        }
        if length > MAX_EXPANSION {
            self.errors.push(format!("`-{name}` expands to more than {MAX_EXPANSION} bytes"));
            return None;
        }
        Some((length, height))
    }
}

/// `value` rounded to `digits` fraction digits, as written and as read
/// back: what the plural rules and the host's formatter both see.
fn rounded(value: f64, digits: u8) -> (String, f64) {
    let written = format!("{value:.*}", usize::from(digits));
    let read = written.parse().unwrap_or(value);
    (written, read)
}

/// What formatting one message needs.
struct Writer<'a> {
    locale: &'a str,
    /// The bundles a term is looked up in, in order.
    terms: &'a [(&'a str, &'a Bundle)],
    args: &'a [(&'a str, Arg)],
    number: Option<&'a dyn Fn(f64, u8) -> String>,
}

impl Writer<'_> {
    fn argument(&self, name: &str) -> Option<&Arg> {
        self.args.iter().find(|(arg, _)| *arg == name).map(|(_, value)| value)
    }

    fn text(&self, value: &Arg) -> String {
        match (value, self.number) {
            (Arg::Number(value), Some(number)) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "the host formats an f64; a count past 2^53 is not shown digit-exact"
                )]
                let value = *value as f64;
                number(value, 0)
            }
            (Arg::Unsigned(value), Some(number)) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "the host formats an f64; a count past 2^53 is not shown digit-exact"
                )]
                let value = *value as f64;
                number(value, 0)
            }
            (Arg::Decimal(value, digits), Some(number)) => {
                number(rounded(*value, *digits).1, *digits)
            }
            _ => value.to_string(),
        }
    }

    fn choose(&self, variants: &[Variant], argument: Option<&Arg>) -> Option<usize> {
        let category = |category: PluralCategory| {
            variants.iter().position(|variant| variant.key == category.name())
        };
        match argument? {
            Arg::Number(number) => variants
                .iter()
                .position(|variant| variant.key.parse::<i64>().ok() == Some(*number))
                .or_else(|| category(plural_category(self.locale, *number))),
            Arg::Unsigned(number) => variants
                .iter()
                .position(|variant| variant.key.parse::<u64>().ok() == Some(*number))
                .or_else(|| {
                    let operands = plural::Operands::parse(&number.to_string())?;
                    category(plural::category_of(self.locale, &operands))
                }),
            Arg::Decimal(value, digits) => {
                let (written, value) = rounded(*value, *digits);
                variants
                    .iter()
                    .position(|variant| {
                        is_number(&variant.key) && variant.key.parse::<f64>().ok() == Some(value)
                    })
                    .or_else(|| {
                        let operands = plural::Operands::parse(&written)?;
                        category(plural::category_of(self.locale, &operands))
                    })
            }
            Arg::Text(text) => variants.iter().position(|variant| variant.key == *text),
        }
    }

    fn pattern(&self, out: &mut String, pattern: &[Element]) {
        // Fluent isolates a variable or select placeable unless it is the
        // whole pattern; a term is not isolated.
        let isolate = pattern.len() > 1;
        for element in pattern {
            match element {
                Element::Text(text) => out.push_str(text),
                Element::Variable(name) => match self.argument(name) {
                    Some(value) if isolate => {
                        out.push(ISOLATE.0);
                        out.push_str(&self.text(value));
                        out.push(ISOLATE.1);
                    }
                    Some(value) => out.push_str(&self.text(value)),
                    None => out.extend(["{$", name.as_str(), "}"]),
                },
                Element::Term(name) => self.term(out, name, 0),
                Element::Select { selector, variants, default } => {
                    let chosen = self.choose(variants, self.argument(selector)).unwrap_or(*default);
                    if let Some(variant) = variants.get(chosen) {
                        if isolate {
                            out.push(ISOLATE.0);
                        }
                        self.pattern(out, &variant.pattern);
                        if isolate {
                            out.push(ISOLATE.1);
                        }
                    }
                }
            }
        }
    }

    /// Writes term `name`, `depth` terms deep. The catalogues' check has
    /// refused cycles, terms none defines, and text past the size limits.
    fn term(&self, out: &mut String, name: &str, depth: usize) {
        let found = self.terms.iter().find_map(|(_, bundle)| bundle.terms.get(name));
        let Some(pattern) = found.filter(|_| depth < MAX_DEPTH) else {
            out.extend(["{-", name, "}"]);
            return;
        };
        for element in pattern {
            match element {
                Element::Text(text) => out.push_str(text),
                Element::Term(inner) => self.term(out, inner, depth + 1),
                Element::Variable(_) | Element::Select { .. } => {}
            }
        }
    }
}

#[cfg(test)]
mod cost_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const EN: &str = "# Shown on the inbox button.\ninbox = { $count ->\n    [0] Your inbox is empty.\n    [one] You have one message.\n   *[other] You have { $count } messages.\n}\ninvited = { $gender ->\n    [feminine] { $name } invited you to her team.\n    [masculine] { $name } invited you to his team.\n   *[other] { $name } invited you to their team.\n}\n-brand = RustNative\nabout = About { -brand }\n";
    const AR: &str = "inbox = { $count ->\n    [zero] لا رسائل\n    [one] رسالة واحدة\n    [two] رسالتان\n    [few] { $count } رسائل\n    [many] { $count } رسالة\n   *[other] { $count } رسالة\n}\n";

    fn isolated(text: &str) -> String {
        format!("\u{2068}{text}\u{2069}")
    }

    #[test]
    fn plurals_numbers_and_gender_select_their_variants() {
        let catalogues = Catalogues::parse("en", &[("en", EN), ("ar", AR)]).unwrap();
        let inbox = |locale: &str, count: i64| {
            catalogues.format(locale, "inbox", &[("count", Arg::Number(count))])
        };
        assert_eq!(inbox("en", 0), "Your inbox is empty.", "an exact number before the category");
        assert_eq!(inbox("en", 1), "You have one message.");
        assert_eq!(
            inbox("en-GB", 7),
            format!("You have {} messages.", isolated("7")),
            "the language's bundle answers a region"
        );
        assert_eq!(inbox("ar", 2), "رسالتان");
        assert_eq!(inbox("ar", 3), format!("{} رسائل", isolated("3")));
        assert_eq!(inbox("ar", 11), format!("{} رسالة", isolated("11")));
        let invited = |gender: &str| {
            catalogues.format("en", "invited", &[("gender", gender.into()), ("name", "Ada".into())])
        };
        assert_eq!(invited("feminine"), format!("{} invited you to her team.", isolated("Ada")));
        assert_eq!(
            invited("nonbinary"),
            format!("{} invited you to their team.", isolated("Ada")),
            "the default"
        );
        assert_eq!(
            catalogues.format("ar", "about", &[]),
            "About RustNative",
            "the source answers what a locale lacks"
        );
        assert_eq!(catalogues.format("en", "nowhere", &[]), "⟦nowhere⟧");
        assert_eq!(catalogues.format("en", "inbox", &[]), "You have {$count} messages.");
        let inbox = &catalogues.bundle("en").unwrap().messages["inbox"];
        assert_eq!(inbox.comment.as_deref(), Some("Shown on the inbox button."));
        assert_eq!(inbox.variables(), BTreeMap::from([("count".to_owned(), true)]));
        let invited = &catalogues.bundle("en").unwrap().messages["invited"];
        assert_eq!(
            invited.variables(),
            BTreeMap::from([("gender".to_owned(), false), ("name".to_owned(), false)]),
            "a gender selector selects on text, though it has an `other`"
        );
    }

    #[test]
    fn what_the_subset_lacks_is_an_error_with_its_line() {
        let errors =
            parse("ok = fine\nbad = { NUMBER($n) }\nsel = { $n ->\n    [one] x\n}\n").unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].line, 2);
        assert!(errors[1].message.contains("no default"));
        assert!(parse("x = { $n").is_err());
        assert!(parse("a = 1\na = 2\n").is_err());
    }

    #[test]
    fn continuation_lines_lose_their_indentation() {
        let bundle = parse("a = One\n    two\n").unwrap();
        assert_eq!(bundle.messages["a"].pattern, [Element::Text("One\ntwo".into())]);
    }

    #[test]
    fn a_variant_and_a_second_language_are_no_region() {
        assert_eq!(normalize_locale("CA-es-Valencia"), "ca-ES-valencia");
        assert_eq!(normalize_locale("zh-Yue-hk"), "zh-yue-HK");
        for (tag, language) in [("de-1996", "de"), ("ca-valencia", "ca"), ("zh-yue", "zh")] {
            assert_eq!(names(tag), [vec![tag.to_owned()], vec![language.to_owned()]]);
        }
        assert_eq!(names("de-DE-1996")[0], ["de-DE-1996", "de-DE"]);
    }

    #[test]
    fn tags_are_normalized_and_fall_back_within_their_script() {
        assert_eq!(normalize_locale("zh_hant_tw"), "zh-Hant-TW");
        assert_eq!(normalize_locale("es-419"), "es-419");
        assert_eq!(normalize_locale("de-u-co-phonebk"), "de-u-co-phonebk");
        assert_eq!(normalize_locale("de-u-in-iw"), "de-u-in-iw", "a language comes first");
        assert_eq!(candidates("pt-br"), ["pt-BR", "pt"]);
        assert_eq!(candidates("zh-Hant-TW"), ["zh-Hant-TW", "zh-TW", "zh-Hant"]);
        assert_eq!(candidates("zh-Hans-CN"), ["zh-Hans-CN", "zh-CN", "zh-Hans", "zh"]);
        assert_eq!(candidates("de-1996"), ["de-1996", "de"]);
        assert_eq!(candidates("ha-Latn-NG"), ["ha-Latn-NG", "ha-NG", "ha-Latn", "ha"]);
        assert_eq!(candidates("sr-Latn"), ["sr-Latn"]);
        assert_eq!(candidates("de-u-co-phonebk"), ["de-u-co-phonebk", "de"]);
    }

    // Second pass, 12: a host that says `iw` did not reach `he.ftl`.
    #[test]
    fn an_old_code_reaches_the_catalogue_of_the_language() {
        assert_eq!(candidates("iw_IL"), ["he-IL", "he"]);
        let files = [("en", "a = One"), ("he", "a = Two"), ("id", "a = Three"), ("ji", "a = Four")];
        let catalogues = Catalogues::parse("en", &files).unwrap();
        for (host, text) in
            [("iw", "Two"), ("in-ID", "Three"), ("ji", "Four"), ("yi", "Four"), ("he-IL", "Two")]
        {
            assert_eq!(catalogues.format(host, "a", &[]), text, "{host}");
        }
        for (old, new) in OLD_LANGUAGES {
            assert_eq!(Formats::of(old), Formats::of(new), "{old}");
            assert_eq!(plural_categories(old), plural_categories(new), "{old}");
        }
    }

    /// The walk alone, over parents made up for it: `qaa` to `qac` and the
    /// regions `XA` to `XE` are for private use, and CLDR names none.
    #[test]
    fn a_named_parent_comes_before_the_less_specific_tag() {
        let made_up = BTreeMap::from([
            ("qaa-XA", "qaa-XB"),
            ("qaa-XB", "qaa-XC"),
            ("qab", "qaa"),
            ("qac-XA", "root"),
            ("qac-XD", "qac-XE"),
            ("qac-XE", "qac-XD"),
            ("zh-Hant-XA", "zh-Hant-XB"),
        ]);
        let of = |tag: &str| chain(tag, |tag| made_up.get(tag).copied());
        assert_eq!(of("qaa-XA"), ["qaa-XA", "qaa-XB", "qaa-XC", "qaa"]);
        assert_eq!(of("qaa_xb-u-nu-latn"), ["qaa-XB-u-nu-latn", "qaa-XB", "qaa-XC", "qaa"]);
        assert_eq!(of("qab-XA"), ["qab-XA", "qab", "qaa"], "a language has a parent too");
        assert_eq!(of("qac-XA"), ["qac-XA"], "root ends it");
        assert_eq!(of("qac-XD"), ["qac-XD", "qac-XE", "qac"], "a circle ends");
        assert_eq!(of("zh-Hant-XA"), ["zh-Hant-XA", "zh-Hant-XB", "zh-Hant"], "never `zh`");
    }

    #[test]
    fn every_locale_reaches_the_parent_cldr_names() {
        assert!(!PARENT_LOCALES.is_empty(), "no parents");
        for (child, parent) in PARENT_LOCALES.lines().filter_map(|line| line.split_once(' ')) {
            let tags = candidates(child);
            if parent == "root" {
                let language = child.split('-').next().unwrap();
                assert!(
                    tags.iter().all(|tag| tag != language || tag == child),
                    "{child}: {tags:?}"
                );
            } else {
                assert!(tags.iter().any(|tag| tag == parent), "{child}: {tags:?}");
            }
        }
    }
}
