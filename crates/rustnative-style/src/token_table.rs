//! The theme's tokens at run time: what a `var(--…)` in a declaration
//! resolves against, and what a theme switch replaces.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use crate::defaults::TOKENS;
use crate::model::{Fixed, Length, StyleProperty, StyleValue};
use crate::vocabulary::faded;

/// Named token values. Cloning one is cheap (the map is shared until
/// written), so every window's theme can carry the same table.
///
/// ```
/// use rustnative_style::{Length, StyleValue, TokenTable};
///
/// let tokens = TokenTable::defaults();
/// // `p-4` is `calc(var(--spacing) * 4)`; with the default 0.25rem
/// // spacing, that is 1rem.
/// let four = StyleValue::Scaled("spacing".into(), rustnative_style::Fixed::from_int(4));
/// assert_eq!(tokens.resolve(&four), Some(StyleValue::Length(Length::Rem(rustnative_style::Fixed::ONE))));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenTable {
    tokens: Arc<BTreeMap<Cow<'static, str>, StyleValue>>,
}

// From the table in `defaults.rs`, not from the style file: an application
// reads no CSS as it starts. On the edge every request is such a start.
static DEFAULTS: LazyLock<TokenTable> = LazyLock::new(|| {
    let tokens = TOKENS.iter().map(|(name, value)| (Cow::Borrowed(*name), value.clone()));
    TokenTable { tokens: Arc::new(tokens.collect()) }
});

impl TokenTable {
    /// No tokens.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// The vendored default theme's tokens (Tailwind CSS v4's defaults).
    #[must_use]
    pub fn defaults() -> Self {
        DEFAULTS.clone()
    }

    /// Sets a token.
    pub fn insert(&mut self, name: impl Into<Cow<'static, str>>, value: StyleValue) {
        Arc::make_mut(&mut self.tokens).insert(name.into(), value);
    }

    /// `self` with a token set.
    #[must_use]
    pub fn with(mut self, name: impl Into<Cow<'static, str>>, value: StyleValue) -> Self {
        self.insert(name, value);
        self
    }

    /// `self` without every token whose name starts with `prefix` — what
    /// `--color-*: initial` does.
    #[must_use]
    pub fn without_namespace(mut self, prefix: &str) -> Self {
        Arc::make_mut(&mut self.tokens).retain(|name, _| !name.starts_with(prefix));
        self
    }

    /// `self` without the token `name` — what `--name: initial` does.
    #[must_use]
    pub fn without(mut self, name: &str) -> Self {
        Arc::make_mut(&mut self.tokens).remove(name);
        self
    }

    /// A token's value as written (it may itself reference a token).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&StyleValue> {
        self.tokens.get(name)
    }

    /// Every token, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &StyleValue)> {
        self.tokens.iter().map(|(name, value)| (name.as_ref(), value))
    }

    /// How many tokens there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// `value` with every token reference followed to a literal, or `None`
    /// when a token is missing, has the wrong kind for the operation, or
    /// refers in a cycle.
    #[must_use]
    pub fn resolve(&self, value: &StyleValue) -> Option<StyleValue> {
        resolve_with(value, &|name| self.tokens.get(name))
    }

    /// [`Self::resolve`], as `property`'s value: where a length cannot be
    /// negative, a `calc()` that comes to one is 0, as in a browser. A
    /// negative length that nobody computed stays, for the caller to ignore.
    #[must_use]
    pub fn resolve_for(&self, property: StyleProperty, value: &StyleValue) -> Option<StyleValue> {
        let resolved = self.resolve(value)?;
        let below = matches!(resolved, StyleValue::Length(length) if length.is_negative());
        if !below || property.is_signed() {
            return Some(resolved);
        }
        // It resolved, so the references end.
        let mut next = Some(value);
        while let Some(value) = next {
            if matches!(value, StyleValue::Scaled(..) | StyleValue::Computed(_)) {
                return Some(StyleValue::Length(Length::ZERO));
            }
            next = value.token().and_then(|name| self.tokens.get(name));
        }
        Some(resolved)
    }

    /// A resolved length, if `value` resolves to one (`0` counts).
    #[must_use]
    pub fn length(&self, value: &StyleValue) -> Option<Length> {
        match self.resolve(value)? {
            StyleValue::Length(length) => Some(length),
            StyleValue::Number(number) if number == Fixed::ZERO => Some(Length::ZERO),
            _ => None,
        }
    }
}

/// `value` with every token reference followed to a literal through
/// `lookup`: the one resolution both the run-time table and the build's
/// check of a reference use (`L1-F21`). `None` when a token is missing,
/// has the wrong kind for the operation, or refers in a cycle.
pub(crate) fn resolve_with<'a>(
    value: &StyleValue,
    lookup: &dyn Fn(&str) -> Option<&'a StyleValue>,
) -> Option<StyleValue> {
    fn depth<'a>(
        value: &StyleValue,
        lookup: &dyn Fn(&str) -> Option<&'a StyleValue>,
        level: usize,
    ) -> Option<StyleValue> {
        if level > 16 {
            return None;
        }
        let follow = |name: &str| depth(lookup(name)?, lookup, level + 1);
        match value {
            StyleValue::Computed(length) => Some(StyleValue::Length(*length)),
            StyleValue::Token(name) => follow(name),
            StyleValue::Scaled(name, factor) => match follow(name)? {
                StyleValue::Length(length) => Some(StyleValue::Length(length.scaled(*factor))),
                StyleValue::Number(number) => {
                    Some(StyleValue::Number(Fixed::from_f64(number.to_f64() * factor.to_f64())))
                }
                _ => None,
            },
            StyleValue::Faded(name, percent) => match follow(name)? {
                StyleValue::Color(color) => Some(StyleValue::Color(faded(color, *percent))),
                _ => None,
            },
            literal => Some(literal.clone()),
        }
    }
    depth(value, lookup, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Color, ShadowLayer};
    use crate::vocabulary::Vocabulary;

    /// The text of `defaults.rs` for the vendored theme.
    fn generated() -> String {
        fn milli(value: Fixed) -> String {
            grouped(value.milli())
        }
        fn grouped(value: i32) -> String {
            let (before, last) = (value / 1_000, value % 1_000);
            if before == 0 {
                return last.to_string();
            }
            format!("{}_{:03}", grouped(before), last.abs())
        }
        fn color(color: Color) -> String {
            let Color { red, green, blue, alpha } = color;
            format!("{red}, {green}, {blue}, {alpha}")
        }
        fn length(length: Length) -> String {
            match length {
                Length::Px(value) => format!("px({})", milli(value)),
                Length::Rem(value) => format!("rem({})", milli(value)),
                Length::Em(value) => format!("em({})", milli(value)),
            }
        }
        fn layer(layer: &ShadowLayer) -> String {
            let ShadowLayer { x, y, blur, spread, color: shade, inset } = layer;
            let lengths = [x, y, blur, spread].map(|value| milli(*value)).join(", ");
            format!("layer([{lengths}], Color::rgba({}), {inset})", color(*shade))
        }
        let table = Vocabulary::defaults().token_table();
        let lines: Vec<_> = table
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    StyleValue::Color(value) => format!("color({})", color(*value)),
                    StyleValue::Length(value) => format!("StyleValue::Length({})", length(*value)),
                    StyleValue::Computed(value) => {
                        format!("StyleValue::Computed({})", length(*value))
                    }
                    StyleValue::Number(value) => format!("number({})", milli(*value)),
                    StyleValue::Family(family) => {
                        format!("StyleValue::Family(Cow::Borrowed({family:?}))")
                    }
                    StyleValue::Shadow(layers) => {
                        let layers: Vec<_> = layers.iter().map(layer).collect();
                        format!("StyleValue::Shadow(Cow::Borrowed(&[{}]))", layers.join(", "))
                    }
                    other => panic!("`--{name}`: write {other:?} here and in `defaults.rs`"),
                };
                format!("    ({name:?}, {value}),")
            })
            .collect();
        let (before, _) = include_str!("defaults.rs").split_once("&[\n").unwrap();
        format!("{before}&[\n{}\n];\n", lines.join("\n"))
    }

    #[test]
    fn the_defaults_are_the_vendored_themes() {
        // Both without the two sides: they are 50 kB of text.
        assert!(
            TokenTable::defaults() == Vocabulary::defaults().token_table()
                && include_str!("defaults.rs") == generated(),
            "`defaults.rs` is not what the vendored theme gives: write it anew with \
             `cargo test -p rustnative-style -- --ignored write_the_defaults`"
        );
    }

    #[test]
    #[ignore = "writes `defaults.rs` anew when the vendored theme is another"]
    fn write_the_defaults() {
        let text = generated();
        // CI runs the ignored tests too: it finds nothing to write.
        if include_str!("defaults.rs") != text {
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/defaults.rs");
            std::fs::write(file, text).unwrap();
        }
    }

    #[test]
    fn references_chain_and_cycles_stop() {
        let table = TokenTable::empty()
            .with("color-brand", StyleValue::Color(Color::rgb(1, 2, 3)))
            .with("color-primary", StyleValue::Token("color-brand".into()))
            .with("loop", StyleValue::Token("loop".into()));
        assert_eq!(
            table.resolve(&StyleValue::Token("color-primary".into())),
            Some(StyleValue::Color(Color::rgb(1, 2, 3)))
        );
        assert_eq!(
            table.resolve(&StyleValue::Faded("color-primary".into(), 50)),
            Some(StyleValue::Color(Color::rgba(1, 2, 3, 128)))
        );
        assert_eq!(table.resolve(&StyleValue::Token("loop".into())), None);
        assert_eq!(table.resolve(&StyleValue::Token("missing".into())), None);
    }

    #[test]
    fn a_length_below_0_is_0_only_where_it_was_computed_and_cannot_be() {
        let px = |value| Length::Px(Fixed::from_int(value));
        let table = TokenTable::empty()
            .with("gap", StyleValue::Length(px(4)))
            .with("less", StyleValue::Length(px(-4)))
            .with("back", StyleValue::Scaled("gap".into(), Fixed::from_int(-1)));
        let token = |name: &'static str| StyleValue::Token(name.into());
        for (property, value, comes_to) in [
            (StyleProperty::PaddingTop, token("back"), 0),
            (StyleProperty::MarginTop, token("back"), -4),
            (StyleProperty::PaddingTop, StyleValue::Computed(px(-4)), 0),
            (StyleProperty::PaddingTop, token("less"), -4),
            (StyleProperty::PaddingTop, StyleValue::Scaled("gap".into(), Fixed::ONE), 4),
        ] {
            let resolved = table.resolve_for(property, &value);
            assert_eq!(resolved, Some(StyleValue::Length(px(comes_to))), "{property}: {value}");
        }
    }

    #[test]
    fn a_number_is_scaled_and_only_0_is_a_length() {
        let number = |milli| StyleValue::Number(Fixed::from_milli(milli));
        let table = TokenTable::empty().with("height", number(1_500));
        assert!(!table.is_empty() && TokenTable::empty().is_empty());
        let twice = StyleValue::Scaled("height".into(), Fixed::from_int(2));
        assert_eq!(table.resolve(&twice), Some(number(3_000)));
        assert_eq!(table.length(&number(0)), Some(Length::ZERO));
        assert_eq!(table.length(&twice), None);
    }

    #[test]
    fn a_chain_of_sixteen_references_is_followed_and_no_longer_one() {
        let mut table = TokenTable::empty().with("0", StyleValue::Length(Length::ZERO));
        for at in 1..=17 {
            table.insert(at.to_string(), StyleValue::Token((at - 1).to_string().into()));
        }
        let resolves = |name: &'static str| table.resolve(&StyleValue::Token(name.into()));
        assert!(resolves("15").is_some() && resolves("16").is_none());
    }

    #[test]
    fn the_defaults_carry_the_v4_scales() {
        let table = TokenTable::defaults();
        assert_eq!(
            table.get("spacing"),
            Some(&StyleValue::Length(Length::Rem(Fixed::from_milli(250))))
        );
        assert!(matches!(table.get("color-blue-500"), Some(StyleValue::Color(_))));
        assert!(
            matches!(table.get("shadow-md"), Some(StyleValue::Shadow(layers)) if layers.len() == 2)
        );
        assert_eq!(
            table.get("breakpoint-md"),
            Some(&StyleValue::Length(Length::Rem(Fixed::from_int(48))))
        );
        assert_eq!(table.get("font-weight-bold"), Some(&StyleValue::Number(Fixed::from_int(700))));
    }
}
