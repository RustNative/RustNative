//! Declaration values: the subset of CSS value syntax the vocabulary
//! admits, parsed per property kind (`PLAN.md` Milestone 58, "The
//! declaration vocabulary").
//!
//! A value that does not parse is a [`StyleError`] whose range is the part
//! of the text it concerns. Numbers are finite (`L1-F10`), percentages and
//! fractions in range (`L1-F11`), and nested functions at most
//! [`MAX_NESTING`] deep (`L1-F12`): these parsers run inside the compiler's
//! macros and the language server, so deep input is an error, not a stack
//! overflow.

use std::borrow::Cow;
use std::ops::Range;

use crate::color::{self, ParsedColor};
use crate::model::{Fixed, Keyword, Length, ShadowLayer, StyleValue, ValueKind};
use crate::scan::{split_top_level, split_words};
use crate::sheet::StyleError;

/// How deeply `calc()`, its parentheses, and `color-mix()` may nest.
pub const MAX_NESTING: usize = 32;

/// The text a public parse began with, so that an error about any part of
/// it carries that part's range ([`StyleError::range`]).
pub(crate) struct Spans {
    address: usize,
    len: usize,
}

impl Spans {
    pub(crate) fn of(text: &str) -> Self {
        Self { address: text.as_ptr().addr(), len: text.len() }
    }

    /// The range of `part` in the text, when `part` is a slice of it; the
    /// whole text otherwise (a part rebuilt along the way).
    fn range(&self, part: &str) -> Range<usize> {
        let start = part.as_ptr().addr().wrapping_sub(self.address);
        match start.checked_add(part.len()) {
            Some(end) if end <= self.len => start..end,
            _ => 0..self.len,
        }
    }

    /// An error about `part`.
    pub(crate) fn error(&self, part: &str, message: impl Into<String>) -> StyleError {
        StyleError::new(message, self.range(part))
    }

    /// An error when `text` sits more than [`MAX_NESTING`] levels deep.
    pub(crate) fn nested(&self, text: &str, depth: usize) -> Result<(), StyleError> {
        if depth > MAX_NESTING {
            return Err(self.error(text, format!("nested more than {MAX_NESTING} levels deep")));
        }
        Ok(())
    }
}

/// `text` as a finite number (`L1-F10`): `NaN`, `inf`, and an exponent
/// past `f64`'s range are not numbers here.
pub(crate) fn finite(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// `var(--name)` → `name`.
#[must_use]
pub fn var_name(text: &str) -> Option<&str> {
    let (function, arguments) = function(text)?;
    if function != "var" {
        return None;
    }
    let name = arguments.trim().strip_prefix("--")?;
    let valid = !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        });
    valid.then_some(name)
}

/// `name(arguments)` → `(name, arguments)`, when the parentheses close at
/// the end.
#[must_use]
pub fn function(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let (name, rest) = text.split_once('(')?;
    if name.is_empty()
        || !name.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return None;
    }
    let inner = rest.strip_suffix(')')?;
    // The closing parenthesis must match the opening one.
    let mut depth = 0_i32;
    for character in inner.chars() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some((name, inner))
}

/// A length, or a token-bearing length: what a length-kind property
/// accepts.
#[derive(Debug, Clone, PartialEq)]
enum LengthLike {
    Length(Length),
    Number(f64),
    Token(String, f64),
}

/// Parses a length: `0`, `12px`, `1.5rem`, `2em`, `var(--x)`, or `calc()`
/// over those.
fn length_like(spans: &Spans, text: &str, depth: usize) -> Result<LengthLike, StyleError> {
    let text = text.trim();
    if let Some(name) = var_name(text) {
        return Ok(LengthLike::Token(name.to_owned(), 1.0));
    }
    if let Some(("calc", expression)) = function(text) {
        spans.nested(text, depth)?;
        return Calc::new(spans, expression, depth + 1).parse();
    }
    literal_length(spans, text)
}

fn literal_length(spans: &Spans, text: &str) -> Result<LengthLike, StyleError> {
    let split = text
        .char_indices()
        .find(|(_, character)| {
            !(character.is_ascii_digit() || matches!(character, '.' | '-' | '+'))
        })
        .map_or(text.len(), |(index, _)| index);
    let (digits, unit) = text.split_at(split);
    let value =
        finite(digits).ok_or_else(|| spans.error(text, format!("`{text}` is not a length")))?;
    match unit.to_ascii_lowercase().as_str() {
        "" => Ok(LengthLike::Number(value)),
        "px" => Ok(LengthLike::Length(Length::Px(Fixed::from_f64(value)))),
        "rem" => Ok(LengthLike::Length(Length::Rem(Fixed::from_f64(value)))),
        "em" => Ok(LengthLike::Length(Length::Em(Fixed::from_f64(value)))),
        "%" => Err(spans.error(
            text,
            format!(
                "`{text}`: a percentage has no typed equivalent here (sizes are fixed, `auto`, or `100%`)"
            ),
        )),
        other => Err(spans.error(
            unit,
            format!("`{other}` is not a unit the vocabulary admits (px, rem, em)"),
        )),
    }
}

/// A tiny `calc()` evaluator: `+ - * /` over numbers, lengths, and one
/// token scaled by a number — the forms the utility layer generates.
struct Calc<'a, 's> {
    spans: &'s Spans,
    expression: &'a str,
    tokens: Vec<CalcToken<'a>>,
    position: usize,
    depth: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CalcToken<'a> {
    Value(&'a str),
    Operator(char),
    Open,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
enum Term {
    Number(f64),
    /// px, rem, em.
    Length([f64; 3]),
    Token(String, f64),
}

impl<'a, 's> Calc<'a, 's> {
    fn new(spans: &'s Spans, expression: &'a str, depth: usize) -> Self {
        let mut tokens = Vec::new();
        let bytes = expression.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let character = bytes[index];
            match character {
                space if space.is_ascii_whitespace() => index += 1,
                b'(' => {
                    tokens.push(CalcToken::Open);
                    index += 1;
                }
                b')' => {
                    tokens.push(CalcToken::Close);
                    index += 1;
                }
                b'*' | b'/' | b'+' => {
                    tokens.push(CalcToken::Operator(char::from(character)));
                    index += 1;
                }
                // A `-` is an operator after a value, a sign before one.
                b'-' if matches!(tokens.last(), Some(CalcToken::Value(_) | CalcToken::Close))
                    && bytes.get(index + 1).is_some_and(u8::is_ascii_whitespace) =>
                {
                    tokens.push(CalcToken::Operator('-'));
                    index += 1;
                }
                _ => {
                    let start = index;
                    let mut depth = 0_i32;
                    while index < bytes.len() {
                        match bytes[index] {
                            b'(' => depth += 1,
                            b')' | b'*' | b'/' | b'+' if depth == 0 => break,
                            space if depth == 0 && space.is_ascii_whitespace() => break,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        index += 1;
                    }
                    #[allow(
                        clippy::string_slice,
                        reason = "`index` only ever steps over or stops at ASCII bytes"
                    )]
                    tokens.push(CalcToken::Value(&expression[start..index]));
                }
            }
        }
        Self { spans, expression, tokens, position: 0, depth }
    }

    fn error(&self, message: &str) -> StyleError {
        self.spans.error(self.expression, message)
    }

    fn parse(mut self) -> Result<LengthLike, StyleError> {
        let term = self.sum()?;
        if self.position != self.tokens.len() {
            return Err(self.error("`calc()` has trailing input"));
        }
        Ok(match term {
            Term::Number(value) => LengthLike::Number(value),
            Term::Token(name, factor) => LengthLike::Token(name, factor),
            Term::Length([px, rem, em]) => match (px != 0.0, rem != 0.0, em != 0.0) {
                (_, false, false) => LengthLike::Length(Length::Px(Fixed::from_f64(px))),
                (false, true, false) => LengthLike::Length(Length::Rem(Fixed::from_f64(rem))),
                (false, false, true) => LengthLike::Length(Length::Em(Fixed::from_f64(em))),
                _ => {
                    return Err(
                        self.error("`calc()` mixes units the model cannot hold as one length")
                    );
                }
            },
        })
    }

    fn sum(&mut self) -> Result<Term, StyleError> {
        let mut left = self.product()?;
        while let Some(CalcToken::Operator(operator @ ('+' | '-'))) =
            self.tokens.get(self.position).copied()
        {
            self.position += 1;
            let right = self.product()?;
            let sign = if operator == '+' { 1.0 } else { -1.0 };
            left = match (left, right) {
                (Term::Number(a), Term::Number(b)) => Term::Number(a + sign * b),
                (Term::Length(a), Term::Length(b)) => {
                    Term::Length([a[0] + sign * b[0], a[1] + sign * b[1], a[2] + sign * b[2]])
                }
                _ => {
                    return Err(self.error("`calc()` adds a token or mixes a number with a length"));
                }
            };
        }
        Ok(left)
    }

    fn product(&mut self) -> Result<Term, StyleError> {
        let mut left = self.factor()?;
        while let Some(CalcToken::Operator(operator @ ('*' | '/'))) =
            self.tokens.get(self.position).copied()
        {
            self.position += 1;
            let right = self.factor()?;
            left = match (left, right, operator) {
                (Term::Number(a), Term::Number(b), '*') => Term::Number(a * b),
                (Term::Number(a), Term::Number(b), _) => Term::Number(a / b),
                (Term::Length(l), Term::Number(n), '*')
                | (Term::Number(n), Term::Length(l), '*') => Term::Length(l.map(|v| v * n)),
                (Term::Length(l), Term::Number(n), _) => Term::Length(l.map(|v| v / n)),
                (Term::Token(name, f), Term::Number(n), '*')
                | (Term::Number(n), Term::Token(name, f), '*') => Term::Token(name, f * n),
                (Term::Token(name, f), Term::Number(n), _) => Term::Token(name, f / n),
                _ => return Err(self.error("`calc()` multiplies two dimensions")),
            };
            // A division by zero, or a product past `f64`, is not a value.
            let finite = match &left {
                Term::Number(value) | Term::Token(_, value) => value.is_finite(),
                Term::Length(parts) => parts.iter().all(|part| part.is_finite()),
            };
            if !finite {
                return Err(self.error("`calc()` does not come to a finite value"));
            }
        }
        Ok(left)
    }

    fn factor(&mut self) -> Result<Term, StyleError> {
        let token = self.tokens.get(self.position).copied();
        self.position += 1;
        match token {
            Some(CalcToken::Open) => {
                self.spans.nested(self.expression, self.depth)?;
                self.depth += 1;
                let inner = self.sum()?;
                self.depth -= 1;
                if self.tokens.get(self.position) != Some(&CalcToken::Close) {
                    return Err(self.error("`calc()` has an unclosed parenthesis"));
                }
                self.position += 1;
                Ok(inner)
            }
            Some(CalcToken::Value(text)) => {
                if let Some(name) = var_name(text) {
                    return Ok(Term::Token(name.to_owned(), 1.0));
                }
                if let Some(("calc", inner)) = function(text) {
                    self.spans.nested(text, self.depth)?;
                    return Ok(match Calc::new(self.spans, inner, self.depth + 1).parse()? {
                        LengthLike::Number(n) => Term::Number(n),
                        LengthLike::Token(name, f) => Term::Token(name, f),
                        LengthLike::Length(length) => Term::Length(components(length)),
                    });
                }
                if text == "infinity" {
                    return Ok(Term::Number(9_999.0));
                }
                Ok(match literal_length(self.spans, text)? {
                    LengthLike::Number(n) => Term::Number(n),
                    LengthLike::Length(length) => Term::Length(components(length)),
                    LengthLike::Token(name, f) => Term::Token(name, f),
                })
            }
            _ => Err(self.error("`calc()` is missing a value")),
        }
    }
}

fn components(length: Length) -> [f64; 3] {
    match length {
        Length::Px(v) => [v.to_f64(), 0.0, 0.0],
        Length::Rem(v) => [0.0, v.to_f64(), 0.0],
        Length::Em(v) => [0.0, 0.0, v.to_f64()],
    }
}

fn length_value(spans: &Spans, text: &str) -> Result<StyleValue, StyleError> {
    if let Some(name) = var_name(text.trim()) {
        return Ok(StyleValue::Token(name.to_owned().into()));
    }
    Ok(match length_like(spans, text, 0)? {
        // No length but a computed one has a bracket.
        LengthLike::Length(length) if length.is_negative() && text.contains('(') => {
            StyleValue::Computed(length)
        }
        LengthLike::Length(length) => StyleValue::Length(length),
        LengthLike::Number(0.0) => StyleValue::Length(Length::ZERO),
        LengthLike::Number(_) => {
            return Err(
                spans.error(text.trim(), format!("`{}` needs a unit (px, rem, em)", text.trim()))
            );
        }
        // Also by 1: what a `calc()` comes to is computed, and a negative
        // one is 0 where a negative token is ignored.
        LengthLike::Token(name, factor) => StyleValue::Scaled(name.into(), Fixed::from_f64(factor)),
    })
}

/// Parses `text` as a value for a property of `kind`.
///
/// # Errors
///
/// The value is not one the kind admits: the reason, and the range of
/// `text` it concerns.
pub fn parse_value(kind: ValueKind, text: &str) -> Result<StyleValue, StyleError> {
    value(&Spans::of(text), kind, text)
}

fn value(spans: &Spans, kind: ValueKind, text: &str) -> Result<StyleValue, StyleError> {
    let text = text.trim();
    if let Some(name) = var_name(text) {
        return Ok(StyleValue::Token(name.to_owned().into()));
    }
    let keyword = text.to_ascii_lowercase();
    let pick = |pairs: &[(&str, Keyword)]| {
        pairs
            .iter()
            .find(|(name, _)| *name == keyword)
            .map(|(_, keyword)| StyleValue::Keyword(*keyword))
            .ok_or_else(|| {
                let names: Vec<&str> = pairs.iter().map(|(name, _)| *name).collect();
                spans.error(text, format!("`{text}` is not one of: {}", names.join(", ")))
            })
    };
    match kind {
        ValueKind::Color => match color::color(spans, text, 0)? {
            ParsedColor::Literal(color) => Ok(StyleValue::Color(color)),
            ParsedColor::Token(name) => Ok(StyleValue::Token(name.into())),
            ParsedColor::Faded(name, percent) => Ok(StyleValue::Faded(name.into(), percent)),
        },
        ValueKind::Length => length_value(spans, text),
        ValueKind::Size => match keyword.as_str() {
            "auto" => Ok(StyleValue::Keyword(Keyword::Auto)),
            "100%" => Ok(StyleValue::Keyword(Keyword::Fill)),
            _ => length_value(spans, text),
        },
        ValueKind::Weight => match keyword.as_str() {
            "normal" => Ok(StyleValue::Number(Fixed::from_int(400))),
            "bold" => Ok(StyleValue::Number(Fixed::from_int(700))),
            _ => match finite(text) {
                Some(weight) if (1.0..=1000.0).contains(&weight) => {
                    Ok(StyleValue::Number(Fixed::from_f64(weight)))
                }
                _ => Err(spans.error(
                    text,
                    format!("`{text}` is not a font weight (1–1000, `normal`, `bold`)"),
                )),
            },
        },
        ValueKind::Ratio => {
            // L1-F11: a fraction out of range is an error, not a clamp.
            let value = match text.strip_suffix('%') {
                Some(percent) => finite(percent.trim()).map(|value| value / 100.0),
                None => finite(text),
            };
            match value {
                Some(value) if (0.0..=1.0).contains(&value) => {
                    Ok(StyleValue::Number(Fixed::from_f64(value)))
                }
                _ => Err(spans.error(
                    text,
                    format!("`{text}` is not a fraction 0–1 or a percentage 0%–100%"),
                )),
            }
        }
        ValueKind::Family => {
            if text.is_empty() {
                return Err(spans.error(text, "an empty font family"));
            }
            // Read by the one family parser (fix round 4), which every
            // consumer reads the kept text with: escapes decoded, quoted
            // names kept whole, generic families told apart.
            crate::family::parse_families(text)
                .map_err(|error| spans.error(text, error.message))?;
            Ok(StyleValue::Family(text.to_owned().into()))
        }
        ValueKind::Shadow => shadow(spans, text).map(|layers| StyleValue::Shadow(layers.into())),
        ValueKind::Alignment => pick(&[
            ("start", Keyword::Start),
            ("flex-start", Keyword::Start),
            ("center", Keyword::Center),
            ("end", Keyword::End),
            ("flex-end", Keyword::End),
            ("stretch", Keyword::Stretch),
        ]),
        ValueKind::SelfAlignment => pick(&[
            ("auto", Keyword::Auto),
            ("start", Keyword::Start),
            ("flex-start", Keyword::Start),
            ("center", Keyword::Center),
            ("end", Keyword::End),
            ("flex-end", Keyword::End),
            ("stretch", Keyword::Stretch),
        ]),
        ValueKind::Overflow => pick(&[
            ("visible", Keyword::Visible),
            ("hidden", Keyword::Clip),
            ("clip", Keyword::Clip),
            ("scroll", Keyword::Scroll),
            ("auto", Keyword::Scroll),
        ]),
        ValueKind::Display => {
            pick(&[("none", Keyword::Hidden), ("block", Keyword::Shown), ("flex", Keyword::Shown)])
        }
    }
}

/// Parses `none` or comma-separated shadow layers:
/// `[inset] <x> <y> [<blur> [<spread>]] <colour>`, lengths in px.
///
/// # Errors
///
/// A layer is malformed, or uses a token (shadow layers are folded at
/// build time): the reason, and the range of `text` it concerns.
pub fn parse_shadow(text: &str) -> Result<Vec<ShadowLayer>, StyleError> {
    shadow(&Spans::of(text), text)
}

fn shadow(spans: &Spans, text: &str) -> Result<Vec<ShadowLayer>, StyleError> {
    if text.trim().eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    split_top_level(text, b',')
        .into_iter()
        .map(|layer| {
            let mut inset = false;
            let mut lengths = Vec::new();
            let mut color = None;
            for part in split_words(layer) {
                if part.eq_ignore_ascii_case("inset") {
                    inset = true;
                } else if let Ok(length) = literal_length(spans, part) {
                    let px = match length {
                        LengthLike::Length(Length::Px(value)) => value,
                        LengthLike::Number(0.0) => Fixed::ZERO,
                        _ => {
                            return Err(spans.error(
                                part,
                                format!("shadow offsets are pixel lengths: `{part}`"),
                            ));
                        }
                    };
                    lengths.push(px);
                } else {
                    match color::color(spans, part, 0)? {
                        ParsedColor::Literal(value) => color = Some(value),
                        _ => {
                            return Err(spans.error(
                                part,
                                format!("a shadow's colour is folded at build time: `{part}`"),
                            ));
                        }
                    }
                }
            }
            let (x, y, blur, spread) = match lengths.as_slice() {
                [x, y] => (*x, *y, Fixed::ZERO, Fixed::ZERO),
                [x, y, blur] => (*x, *y, *blur, Fixed::ZERO),
                [x, y, blur, spread] => (*x, *y, *blur, *spread),
                _ => {
                    return Err(spans.error(layer, format!("`{layer}` needs two to four lengths")));
                }
            };
            if blur < Fixed::ZERO {
                return Err(
                    spans.error(layer, format!("a shadow's blur cannot be negative: `{layer}`"))
                );
            }
            Ok(ShadowLayer {
                x,
                y,
                blur,
                spread,
                color: color.unwrap_or(crate::model::Color::rgba(0, 0, 0, 255)),
                inset,
            })
        })
        .collect()
}

/// The kind a token's namespace promises, for the namespaces the style
/// model types (`--color-*`, `--spacing`, `--radius-*`, `--text-*`,
/// `--font-*`, `--font-weight-*`, `--shadow-*`, `--breakpoint-*`,
/// `--container-*`). A project token in one of these whose value does not
/// parse is an error; the rest are kept untyped.
#[must_use]
pub fn token_kind(name: &str) -> Option<ValueKind> {
    if name.contains("--") {
        return None;
    }
    if name.starts_with("color-") {
        Some(ValueKind::Color)
    } else if name.starts_with("font-weight-") {
        Some(ValueKind::Weight)
    } else if name.starts_with("font-") {
        Some(ValueKind::Family)
    } else if name == "shadow" || name.starts_with("shadow-") {
        Some(ValueKind::Shadow)
    } else if name == "spacing"
        || name == "radius"
        || ["radius-", "text-", "breakpoint-", "container-", "spacing-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    {
        Some(ValueKind::Length)
    } else {
        None
    }
}

/// Types a theme token's raw value from its namespace, or `None` when the
/// style model has no typed use for it (`--ease-*` curves, `--animate-*`,
/// line heights, …).
#[must_use]
pub fn type_token(name: &str, raw: &str) -> Option<StyleValue> {
    let raw = raw.trim();
    if raw.starts_with("--theme(") || name.contains("--") {
        return None;
    }
    let Some(kind) = token_kind(name) else {
        if let Ok(ParsedColor::Literal(color)) = color::parse_color(raw) {
            return Some(StyleValue::Color(color));
        }
        return length_value(&Spans::of(raw), raw).ok();
    };
    let value = parse_value(kind, raw).ok()?;
    Some(match value {
        StyleValue::Family(family) => StyleValue::Family(Cow::Owned(family.into_owned())),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A value may go on in the next line.
    #[test]
    fn a_tab_and_a_line_break_separate_as_a_space_does() {
        let length = |text| parse_value(ValueKind::Length, text);
        assert_eq!(length("calc(8px -\n\t2px)"), length("calc(8px - 2px)"));
        assert_eq!(length("calc(8px\t*\r\n2)"), length("calc(8px * 2)"));
        assert!(length("calc(8px - 2px)").is_ok());
        let shadow = |text| parse_shadow(text).unwrap();
        assert_eq!(shadow("0\t1px\n2px #000"), shadow("0 1px 2px #000"));
        let color = |text| parse_value(ValueKind::Color, text);
        assert_eq!(color("rgb(1\n2\t3)"), color("rgb(1 2 3)"));
        let mixed = color("color-mix(in oklab, #f00 50%, transparent)");
        assert_eq!(color("color-mix(in oklab, #f00\n50%, transparent)"), mixed);
        assert!(mixed.is_ok());
    }

    #[test]
    fn lengths_and_calc_forms() {
        assert_eq!(
            parse_value(ValueKind::Length, "12px"),
            Ok(StyleValue::Length(Length::Px(Fixed::from_int(12))))
        );
        assert_eq!(
            parse_value(ValueKind::Length, "calc(var(--spacing) * 4)"),
            Ok(StyleValue::Scaled("spacing".into(), Fixed::from_int(4)))
        );
        assert_eq!(
            parse_value(ValueKind::Length, "calc(var(--spacing) * -2.5)"),
            Ok(StyleValue::Scaled("spacing".into(), Fixed::from_milli(-2_500)))
        );
        assert_eq!(
            parse_value(ValueKind::Length, "calc(1rem + 0.5rem)"),
            Ok(StyleValue::Length(Length::Rem(Fixed::from_milli(1_500))))
        );
        assert_eq!(
            parse_value(ValueKind::Length, "calc(infinity * 1px)"),
            Ok(StyleValue::Length(Length::Px(Fixed::from_int(9_999))))
        );
        assert!(parse_value(ValueKind::Length, "calc(1rem + 1px)").is_err());
        assert!(parse_value(ValueKind::Length, "50%").is_err());
        assert_eq!(parse_value(ValueKind::Length, "0"), Ok(StyleValue::Length(Length::ZERO)));
    }

    #[test]
    fn calc_comes_to_what_css_says() {
        let px = |milli| StyleValue::Length(Length::Px(Fixed::from_milli(milli)));
        for (text, value) in [
            ("calc(3px + 2px)", px(5_000)),
            ("calc(1px - -5px)", px(6_000)),
            ("calc((1 + 2) * 4px)", px(12_000)),
            ("calc(2 * 3 * 1px)", px(6_000)),
            ("calc(6 / 3 * 1px)", px(2_000)),
            ("calc(7px / 2)", px(3_500)),
            ("calc(3em + 2em)", StyleValue::Length(Length::Em(Fixed::from_int(5)))),
            // Less than nothing, by calculation: 0 where it cannot be.
            ("calc(1px - 5px)", StyleValue::Computed(Length::Px(Fixed::from_int(-4)))),
            ("-4px", px(-4_000)),
        ] {
            assert_eq!(parse_value(ValueKind::Length, text), Ok(value), "{text}");
        }
    }

    #[test]
    fn calc_nests_as_deep_as_it_says_and_brackets_beside_each_other_are_not_deep() {
        let nested = |open: &str, depth: usize| {
            let text = format!("{}1px{}", open.repeat(depth), ")".repeat(depth));
            parse_value(ValueKind::Length, &text).is_ok()
        };
        assert!(nested("calc(", MAX_NESTING + 1) && !nested("calc(", MAX_NESTING + 2));
        let beside = vec!["(1px)"; 2 * MAX_NESTING].join(" + ");
        assert!(parse_value(ValueKind::Length, &format!("calc({beside})")).is_ok());
    }

    #[test]
    fn a_color_mix_nests_no_deeper_on_the_side_with_a_percentage() {
        let mix = |depth: usize| {
            format!("{}#000{}", "color-mix(in srgb, ".repeat(depth), " 50%, #fff)".repeat(depth))
        };
        assert!(parse_value(ValueKind::Color, &mix(3)).is_ok());
        assert!(parse_value(ValueKind::Color, &mix(2 * MAX_NESTING)).is_err());
    }

    #[test]
    fn a_variable_has_a_name() {
        for text in ["var(--)", "var(--a b)", "var(a)"] {
            assert_eq!(var_name(text), None, "{text}");
        }
        assert_eq!(var_name("var( --a-1.5_b )"), Some("a-1.5_b"));
    }

    #[test]
    fn a_weight_is_from_1_to_1000() {
        let weight = |text| parse_value(ValueKind::Weight, text);
        assert_eq!(weight("1000"), Ok(StyleValue::Number(Fixed::from_int(1000))));
        for text in ["0", "0.9", "1000.5"] {
            assert!(weight(text).is_err(), "{text}");
        }
    }

    #[test]
    fn sizes_take_auto_and_full() {
        assert_eq!(parse_value(ValueKind::Size, "100%"), Ok(StyleValue::Keyword(Keyword::Fill)));
        assert_eq!(parse_value(ValueKind::Size, "auto"), Ok(StyleValue::Keyword(Keyword::Auto)));
    }

    #[test]
    fn shadows_parse_every_layer() {
        let layers =
            parse_shadow("0 1px 3px 0 rgb(0 0 0 / 0.1), 0 1px 2px -1px rgb(0 0 0 / 0.1)").unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1].spread, Fixed::from_int(-1));
        assert_eq!(layers[0].color.alpha, 26);
        assert_eq!(parse_shadow("none"), Ok(Vec::new()));
    }

    #[test]
    fn tokens_are_typed_by_namespace() {
        assert_eq!(
            type_token("spacing", "0.25rem"),
            Some(StyleValue::Length(Length::Rem(Fixed::from_milli(250))))
        );
        assert_eq!(
            type_token("font-weight-bold", "700"),
            Some(StyleValue::Number(Fixed::from_int(700)))
        );
        for name in ["spacing", "radius", "radius-md", "text-sm"] {
            assert_eq!(token_kind(name), Some(ValueKind::Length), "{name}");
        }
        assert_eq!(type_token("text-sm--line-height", "calc(1.25 / 0.875)"), None);
        assert_eq!(type_token("ease-in", "cubic-bezier(0.4, 0, 1, 1)"), None);
        assert!(matches!(
            type_token("font-sans", "ui-sans-serif, system-ui"),
            Some(StyleValue::Family(_))
        ));
    }
}
