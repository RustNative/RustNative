//! The utility vocabulary — Tailwind CSS v4's, named with its version
//! because a compatibility claim without one is not a claim — and the
//! declaration vocabulary beneath it.
//!
//! [`Vocabulary`] holds the tokens (the vendored default theme, then the
//! project's `app.css` over it), the project's utilities, and its custom
//! variants; [`Vocabulary::resolve_classes`] lowers a class string and
//! [`Vocabulary::resolve_declarations`] a declaration block, both to
//! [`ConditionalDeclaration`]s, or to spanned errors. An unknown class is an
//! error, never silently nothing — the one place the framework deliberately
//! diverges from the vocabulary it implements.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use crate::model::{
    Color, Condition, ConditionalDeclaration, Declaration, Direction, Fixed, Keyword, Length,
    Pointer, Scheme, State, StyleProperty, StyleValue, ValueKind,
};
use crate::scan::{Scan, blank_comments, split_scanned, split_top_level, split_words};
use crate::sheet::{self, Item, StyleError, UtilityItem};
use crate::token_table::TokenTable;
use crate::value::{parse_value, token_kind, type_token};
use std::ops::Range;

/// [`parse_value`], with its reason as the message the vocabulary composes
/// into its own (the class or declaration carries the range).
fn parse(kind: ValueKind, text: &str) -> Result<StyleValue, String> {
    parse_value(kind, text).map_err(|error| error.message)
}

/// `text` as `property`'s value.
fn typed(property: StyleProperty, text: &str) -> Result<StyleValue, String> {
    parse(property.kind(), text).map(|value| of_property(property, value))
}

/// `value` as a declaration of `property` holds it: a computed length is
/// settled here, where the property is known.
fn of_property(property: StyleProperty, value: StyleValue) -> StyleValue {
    match value {
        StyleValue::Computed(length) => computed(property, length),
        value => value,
    }
}

/// `value` with its sign turned, as `-m-[…]` writes it.
fn negated(value: StyleValue) -> Result<StyleValue, String> {
    let turned = Fixed::from_int(-1);
    let opposite = |factor: Fixed| Fixed::from_milli(factor.milli().saturating_neg());
    Ok(match value {
        StyleValue::Length(length) | StyleValue::Computed(length) => {
            StyleValue::Length(length.scaled(turned))
        }
        StyleValue::Number(number) => StyleValue::Number(opposite(number)),
        StyleValue::Token(name) => StyleValue::Scaled(name, turned),
        StyleValue::Scaled(name, factor) => StyleValue::Scaled(name, opposite(factor)),
        value @ (StyleValue::Color(_)
        | StyleValue::Keyword(_)
        | StyleValue::Family(_)
        | StyleValue::Shadow(_)
        | StyleValue::Faded(..)) => return Err(format!("`{value}` has no negative")),
    })
}

/// A length that came out of a `calc()`: 0 where a negative one is out of
/// `property`'s range, as in a browser, which ignores only a literal.
fn computed(property: StyleProperty, length: Length) -> StyleValue {
    let below = length.is_negative() && !property.is_signed();
    StyleValue::Length(if below { Length::ZERO } else { length })
}

/// The pinned upstream version the utility vocabulary is compatible with.
pub const TAILWIND_VERSION: &str = "4.1.13";

/// The vendored default theme (`VENDORED.md`).
pub const DEFAULT_THEME: &str = include_str!("../vendor/tailwind-theme-4.1.13.css");

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    value: Option<StyleValue>,
    inline: bool,
}

/// What a project's style file changes about the default theme
/// ([`Vocabulary::project_theme`]): applied to the defaults, in this order,
/// it gives the table the build checked against.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectTheme {
    /// Namespaces cleared (`--color-*: initial`), as prefixes.
    pub cleared: Vec<String>,
    /// Single tokens the defaults have and the project's theme does not
    /// (`--color-red-500: initial`).
    pub removed: Vec<String>,
    /// Tokens set or changed.
    pub set: Vec<(String, StyleValue)>,
}

impl ProjectTheme {
    /// `table` with the changes applied — what the generated theme code
    /// (`tokens::token_table`) computes.
    #[must_use]
    pub fn apply(&self, table: TokenTable) -> TokenTable {
        let table =
            self.cleared.iter().fold(table, |table, prefix| table.without_namespace(prefix));
        let table = self.removed.iter().fold(table, |table, name| table.without(name));
        self.set.iter().fold(table, |table, (name, value)| table.with(name.clone(), value.clone()))
    }
}

/// The vocabulary one project's styles resolve against.
#[derive(Debug, Clone, Default)]
pub struct Vocabulary {
    tokens: BTreeMap<String, Token>,
    utilities: BTreeMap<String, Vec<ConditionalDeclaration>>,
    variants: BTreeMap<String, Condition>,
    cleared: Vec<String>,
    /// Project tokens whose value is a reference, with where each is, to
    /// check once every token is known (`L1-F21`).
    references: Vec<(String, Range<usize>)>,
}

static DEFAULTS: LazyLock<Vocabulary> = LazyLock::new(|| {
    let mut vocabulary = Vocabulary::default();
    if let Ok(sheet) = sheet::parse(DEFAULT_THEME) {
        for item in sheet.items {
            if let Item::Theme { inline, tokens } = item {
                for token in tokens {
                    let value = type_token(&token.name, &token.value);
                    vocabulary.tokens.insert(token.name, Token { value, inline });
                }
            }
        }
    }
    vocabulary
});

/// The non-state variants the vocabulary defines (breakpoints come from
/// the theme).
const BUILTIN_VARIANTS: [&str; 7] =
    ["dark", "rtl", "ltr", "motion-reduce", "motion-safe", "pointer-coarse", "pointer-fine"];

const STATES: [(&str, State); 5] = [
    ("hover", State::Hover),
    ("focus", State::Focus),
    ("focus-visible", State::FocusVisible),
    ("active", State::Active),
    ("disabled", State::Disabled),
];

impl Vocabulary {
    /// The vocabulary with the vendored default theme and nothing else.
    #[must_use]
    pub fn defaults() -> Self {
        DEFAULTS.clone()
    }

    /// The defaults with a project's style file applied over them.
    ///
    /// # Errors
    ///
    /// Every problem in the file, each with its range in `source`.
    pub fn with_style_file(source: &str) -> Result<Self, Vec<StyleError>> {
        let sheet = sheet::parse(source)?;
        let mut vocabulary = Self::defaults();
        let mut errors = Vec::new();
        let mut pending = Vec::new();
        let mut custom_variants = Vec::new();
        for item in sheet.items {
            match item {
                Item::Theme { inline, tokens } => {
                    for token in tokens {
                        vocabulary.theme_token(token, inline, &mut errors);
                    }
                }
                Item::CustomVariant { name, condition, range } => {
                    // L1-F6: a name is defined once, rather than one
                    // silently winning.
                    if vocabulary.variants.contains_key(&name) {
                        errors.push(StyleError::new(
                            format!("`@custom-variant {name}` is defined twice"),
                            range,
                        ));
                        continue;
                    }
                    custom_variants.push((name.clone(), range.clone()));
                    match custom_condition(&condition) {
                        Ok(condition) => {
                            vocabulary.variants.insert(name, condition);
                        }
                        Err(message) => errors.push(StyleError::new(message, range)),
                    }
                }
                Item::Utility { name, range, items } => {
                    if pending.iter().any(|(pending, _, _)| *pending == name) {
                        errors.push(StyleError::new(
                            format!("`@utility {name}` is defined twice"),
                            range,
                        ));
                    } else {
                        pending.push((name, range, items));
                    }
                }
            }
        }
        // Every token is known now: a token that refers to another is
        // checked as its value would be (L1-F21), so a reference may point
        // forward but not nowhere, in a cycle, or at the wrong kind.
        for (name, range) in std::mem::take(&mut vocabulary.references) {
            if !vocabulary.tokens.contains_key(&name) {
                continue;
            }
            if let Some(kind) = token_kind(&name)
                && let Err(message) = vocabulary.check_reference(&name, kind)
            {
                errors.push(StyleError::new(message, range));
            }
        }
        // Every token is known now, so every breakpoint is, wherever in the
        // file it stands, and a built-in utility is known too. Neither is
        // replaced (L1-F6).
        for (name, range) in custom_variants {
            if vocabulary.is_builtin_variant(&name) {
                errors.push(StyleError::new(
                    format!(
                        "`{name}:` is a built-in variant; a custom variant needs a name of its own"
                    ),
                    range,
                ));
            }
        }
        pending.retain(|(name, range, _)| {
            let builtin = vocabulary.utility(name).is_ok();
            if builtin {
                errors.push(StyleError::new(
                    format!(
                        "`{name}` is a built-in utility; a project utility needs a name of its own"
                    ),
                    range.clone(),
                ));
            }
            !builtin
        });
        // Utilities resolve after every token and variant is known, and in
        // dependency order: one may `@apply` another defined later.
        let mut remaining = pending;
        while !remaining.is_empty() {
            let names: Vec<String> = remaining.iter().map(|(name, _, _)| name.clone()).collect();
            let waits_on_another = |name: &str, items: &[UtilityItem]| {
                items.iter().any(|item| match item {
                    UtilityItem::Apply { classes, .. } => classes.split_whitespace().any(|class| {
                        let utility = class.rsplit(':').next().unwrap_or(class);
                        utility != name && names.iter().any(|pending| pending == utility)
                    }),
                    UtilityItem::Declaration { .. } => false,
                })
            };
            let (ready, waiting): (Vec<_>, Vec<_>) =
                remaining.into_iter().partition(|(name, _, items)| !waits_on_another(name, items));
            if ready.is_empty() {
                for (name, range, _) in waiting {
                    errors.push(StyleError::new(
                        format!(
                            "`@utility {name}` applies itself, directly or through another utility"
                        ),
                        range,
                    ));
                }
                break;
            }
            for (name, _, items) in ready {
                match vocabulary.project_utility(&items) {
                    Ok(declarations) => {
                        vocabulary.utilities.insert(name, declarations);
                    }
                    Err(mut problems) => errors.append(&mut problems),
                }
            }
            remaining = waiting;
        }
        if errors.is_empty() { Ok(vocabulary) } else { Err(errors) }
    }

    fn theme_token(&mut self, token: sheet::TokenDecl, inline: bool, errors: &mut Vec<StyleError>) {
        if token.value == "initial" {
            let prefix = token.name.trim_end_matches('*');
            if token.name.ends_with('*') {
                self.tokens.retain(|name, _| !name.starts_with(prefix));
                self.cleared.push(prefix.to_owned());
            } else {
                self.tokens.remove(&token.name);
            }
            return;
        }
        let value = type_token(&token.name, &token.value);
        if value.is_none()
            && let Some(kind) = token_kind(&token.name)
        {
            let reason = parse(kind, &token.value).err().unwrap_or_default();
            errors.push(StyleError::new(format!("`--{}`: {reason}", token.name), token.range));
            return;
        }
        if value.as_ref().is_some_and(|value| value.token().is_some()) {
            self.references.push((token.name.clone(), token.range));
        }
        self.tokens.insert(token.name, Token { value, inline });
    }

    fn project_utility(
        &self,
        items: &[UtilityItem],
    ) -> Result<Vec<ConditionalDeclaration>, Vec<StyleError>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for item in items {
            match item {
                UtilityItem::Declaration { name, value, range } => {
                    match self.declaration(name, value) {
                        Ok(mut declarations) => out.append(&mut declarations),
                        Err(message) => errors.push(StyleError::new(message, range.clone())),
                    }
                }
                UtilityItem::Apply { classes, range } => match self.resolve_classes(classes) {
                    Ok(mut declarations) => out.append(&mut declarations),
                    Err(problems) => errors.extend(problems.into_iter().map(|problem| {
                        StyleError::new(
                            problem.message,
                            range.start + problem.range.start..range.start + problem.range.end,
                        )
                    })),
                },
            }
        }
        if errors.is_empty() { Ok(out) } else { Err(errors) }
    }

    /// The theme's typed tokens, as the table a `Theme` carries.
    #[must_use]
    pub fn token_table(&self) -> TokenTable {
        let mut table = TokenTable::empty();
        for (name, token) in &self.tokens {
            if let Some(value) = &token.value {
                table.insert(Cow::Owned(name.clone()), value.clone());
            }
        }
        table
    }

    /// What the project's style file changed about the default theme —
    /// what `rustnative_build::compile_styles` writes over the defaults for
    /// the run-time theme. It is computed as the difference between the
    /// defaults and [`Self::token_table`], so applying it to the defaults
    /// gives exactly the table the build checked classes against
    /// (`L1-F8`): a single token reset with `--x: initial` is removed at
    /// run time too.
    #[must_use]
    pub fn project_theme(&self) -> ProjectTheme {
        let target = self.token_table();
        let base = self
            .cleared
            .iter()
            .fold(TokenTable::defaults(), |table, prefix| table.without_namespace(prefix));
        let removed = base
            .iter()
            .filter(|(name, _)| target.get(name).is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        let set = target
            .iter()
            .filter(|(name, value)| base.get(name) != Some(*value))
            .map(|(name, value)| (name.to_owned(), value.clone()))
            .collect();
        ProjectTheme { cleared: self.cleared.clone(), removed, set }
    }

    /// Every token name, for completion and diagnostics.
    pub fn token_names(&self) -> impl Iterator<Item = &str> {
        self.tokens.keys().map(String::as_str)
    }

    /// The class names this vocabulary resolves, as suggestions: fixed
    /// utilities, one example of each spacing and sizing prefix (`p-4`),
    /// the theme's token-backed classes (`bg-blue-500`), and the project's
    /// own `@utility` names — what an editor completes in a class string.
    #[must_use]
    pub fn class_names(&self) -> Vec<String> {
        known_classes(self)
    }

    /// Every variant prefix this vocabulary accepts (`hover`, `dark`,
    /// `md`, and the project's own), for tools and suggestions.
    #[must_use]
    pub fn variant_names(&self) -> Vec<String> {
        let mut known: Vec<String> = STATES.iter().map(|(name, _)| (*name).to_owned()).collect();
        known.extend(BUILTIN_VARIANTS.map(str::to_owned));
        known.extend(
            self.tokens
                .keys()
                .filter_map(|name| name.strip_prefix("breakpoint-").map(str::to_owned)),
        );
        known.extend(self.variants.keys().cloned());
        known
    }

    /// Whether `name` is a variant the vocabulary defines itself: a state,
    /// a scheme, direction, motion, or pointer variant, or a breakpoint.
    fn is_builtin_variant(&self, name: &str) -> bool {
        STATES.iter().any(|(state, _)| *state == name)
            || BUILTIN_VARIANTS.contains(&name)
            || self.tokens.contains_key(&format!("breakpoint-{name}"))
    }

    /// Lowers a class string.
    ///
    /// # Errors
    ///
    /// One error per class that does not resolve, with the class's range
    /// in `input` and the nearest thing it could have meant.
    pub fn resolve_classes(
        &self,
        input: &str,
    ) -> Result<Vec<ConditionalDeclaration>, Vec<StyleError>> {
        Ok(self
            .resolve_classes_sourced(input)?
            .into_iter()
            .map(|(declaration, _)| declaration)
            .collect())
    }

    /// [`Self::resolve_classes`], with the range in `input` of the class
    /// each declaration came from — its provenance, by construction one per
    /// declaration (`L1-F15`).
    ///
    /// # Errors
    ///
    /// As [`Self::resolve_classes`].
    pub fn resolve_classes_sourced(
        &self,
        input: &str,
    ) -> Result<Vec<(ConditionalDeclaration, Range<usize>)>, Vec<StyleError>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for (start, class) in words(input) {
            let range = start..start + class.len();
            match self.class(class) {
                Ok(declarations) => {
                    out.extend(
                        declarations.into_iter().map(|declaration| (declaration, range.clone())),
                    );
                }
                Err(message) => errors.push(StyleError::new(message, range)),
            }
        }
        if errors.is_empty() { Ok(out) } else { Err(errors) }
    }

    /// Lowers a declaration block (`padding: 1rem; color: var(--color-red-500)`).
    ///
    /// # Errors
    ///
    /// One error per declaration that does not lower, with its range, and
    /// one for a string or comment that is never closed.
    pub fn resolve_declarations(
        &self,
        input: &str,
    ) -> Result<Vec<ConditionalDeclaration>, Vec<StyleError>> {
        Ok(self
            .resolve_declarations_sourced(input)?
            .into_iter()
            .map(|(declaration, _)| declaration)
            .collect())
    }

    /// [`Self::resolve_declarations`], with the range in `input` of the
    /// declaration each lowered one came from. A `;` inside a quoted string,
    /// brackets or a comment, or escaped (`\;`), does not end a declaration.
    ///
    /// # Errors
    ///
    /// As [`Self::resolve_declarations`].
    pub fn resolve_declarations_sourced(
        &self,
        input: &str,
    ) -> Result<Vec<(ConditionalDeclaration, Range<usize>)>, Vec<StyleError>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        let mut offset = 0;
        // The crate's one scan splits here (`scan.rs`): anything left
        // unbalanced is an error, not the rest of the block. Comments are
        // blanked first, as in a style file, keeping every offset.
        let (blanked, unclosed) = blank_comments(input);
        errors.extend(unclosed);
        let (parts, scan) = split_scanned(&blanked, b';');
        // Where the scan found something unbalanced, that is the error the
        // declaration gets: its value is not parsed again, for a value
        // parser that scans (a family list) would report it a second time.
        let unbalanced: Vec<usize> = scan.errors.iter().map(|error| error.range.start).collect();
        errors.extend(scan.errors);
        for part in parts {
            let start = offset + (part.len() - part.trim_start().len());
            let range = start..start + part.trim().len();
            let whole = offset..offset + part.len() + 1;
            offset += part.len() + 1;
            if part.trim().is_empty() || unbalanced.iter().any(|at| whole.contains(at)) {
                continue;
            }
            let Some((name, value)) = part.split_once(':') else {
                errors.push(StyleError::new(
                    format!("`{}` is not a declaration (`name: value`)", part.trim()),
                    range,
                ));
                continue;
            };
            match self.declaration(name.trim(), value.trim()) {
                Ok(declarations) => {
                    out.extend(
                        declarations.into_iter().map(|declaration| (declaration, range.clone())),
                    );
                }
                Err(message) => errors.push(StyleError::new(message, range)),
            }
        }
        if errors.is_empty() { Ok(out) } else { Err(errors) }
    }

    /// One declaration, with the box shorthands and physical aliases
    /// expanded.
    fn declaration(&self, name: &str, value: &str) -> Result<Vec<ConditionalDeclaration>, String> {
        use StyleProperty as P;
        let name = name.to_ascii_lowercase();
        let boxed =
            |properties: [StyleProperty; 4]| -> Result<Vec<ConditionalDeclaration>, String> {
                let values = split_words(value);
                // top, end, bottom, start
                let [top, end, bottom, start] = match values.as_slice() {
                    [all] => [*all; 4],
                    [vertical, horizontal] => [*vertical, *horizontal, *vertical, *horizontal],
                    [top, horizontal, bottom] => [*top, *horizontal, *bottom, *horizontal],
                    [top, right, bottom, left] => [*top, *right, *bottom, *left],
                    _ => return Err(format!("`{name}` takes one to four lengths")),
                };
                properties
                    .iter()
                    .zip([top, end, bottom, start])
                    .map(|(property, value)| self.lowered(*property, value))
                    .collect()
            };
        let pair = |first: StyleProperty,
                    second: StyleProperty|
         -> Result<Vec<ConditionalDeclaration>, String> {
            let values = split_words(value);
            let (a, b) = match values.as_slice() {
                [both] => (*both, *both),
                [a, b] => (*a, *b),
                _ => return Err(format!("`{name}` takes one or two lengths")),
            };
            Ok(vec![self.lowered(first, a)?, self.lowered(second, b)?])
        };
        match name.as_str() {
            "padding" => boxed([P::PaddingTop, P::PaddingEnd, P::PaddingBottom, P::PaddingStart]),
            "margin" => boxed([P::MarginTop, P::MarginEnd, P::MarginBottom, P::MarginStart]),
            "padding-inline" => pair(P::PaddingStart, P::PaddingEnd),
            "padding-block" => pair(P::PaddingTop, P::PaddingBottom),
            "margin-inline" => pair(P::MarginStart, P::MarginEnd),
            "margin-block" => pair(P::MarginTop, P::MarginBottom),
            // The model is logical: physical left/right are its start/end,
            // equal in left-to-right and mirrored in right-to-left.
            "padding-left" => Ok(vec![self.lowered(P::PaddingStart, value)?]),
            "padding-right" => Ok(vec![self.lowered(P::PaddingEnd, value)?]),
            "margin-left" => Ok(vec![self.lowered(P::MarginStart, value)?]),
            "margin-right" => Ok(vec![self.lowered(P::MarginEnd, value)?]),
            "background" => Ok(vec![self.lowered(P::Background, value)?]),
            "row-gap" | "column-gap" => {
                Err(format!("`{name}`: a container has one gap, along its axis — write `gap`"))
            }
            _ => match StyleProperty::ALL.iter().find(|property| property.css_name() == name) {
                Some(property) => Ok(vec![self.lowered(*property, value)?]),
                None => Err(format!(
                    "`{name}` is not a property in the vocabulary{}",
                    nearest(&name, StyleProperty::ALL.iter().map(|property| property.css_name()))
                        .map(|near| format!(" — did you mean `{near}`?"))
                        .unwrap_or_default()
                )),
            },
        }
    }

    /// Parses, checks, and folds one value for `property`.
    fn lowered(
        &self,
        property: StyleProperty,
        value: &str,
    ) -> Result<ConditionalDeclaration, String> {
        let value = typed(property, value).map_err(|reason| format!("`{property}`: {reason}"))?;
        self.checked(property, value)
    }

    fn checked(
        &self,
        property: StyleProperty,
        value: StyleValue,
    ) -> Result<ConditionalDeclaration, String> {
        if let Some(name) = value.token() {
            self.check_token(name, property)?;
        }
        let value = self.fold_inline(property, value);
        Ok(ConditionalDeclaration {
            condition: Condition::ALWAYS,
            declaration: Declaration { property, value },
        })
    }

    fn check_token(&self, name: &str, property: StyleProperty) -> Result<(), String> {
        self.check_reference(name, property.kind())
            .map_err(|message| format!("{message} for `{property}`"))
    }

    /// Whether `--name` resolves to a value of `kind`, following every
    /// reference the way the run-time table does (`L1-F21`): a reference to
    /// a token that is not defined, a cycle, or a value of the wrong kind
    /// at the end of the chain is an error, as the same value written
    /// directly is.
    fn check_reference(&self, name: &str, kind: ValueKind) -> Result<(), String> {
        let Some(token) = self.tokens.get(name) else {
            return Err(format!(
                "`--{name}` is not defined in the theme{}",
                nearest(name, self.token_names())
                    .map(|near| format!(" — did you mean `--{near}`?"))
                    .unwrap_or_default()
            ));
        };
        let Some(value) = &token.value else {
            return Err(format!("`--{name}` has a value the style model cannot type"));
        };
        let lookup = |name: &str| self.tokens.get(name).and_then(|token| token.value.as_ref());
        let Some(resolved) = crate::token_table::resolve_with(value, &lookup) else {
            // Walk the chain again for the reason.
            let mut seen = vec![name.to_owned()];
            let mut current = value;
            while let Some(next) = current.token() {
                if seen.iter().any(|earlier| earlier == next) {
                    return Err(format!("`--{name}` refers to itself through `--{next}`"));
                }
                let Some(value) = lookup(next) else {
                    return Err(format!("`--{name}` refers to `--{next}`, which is not defined"));
                };
                seen.push(next.to_owned());
                current = value;
            }
            return Err(format!("`--{name}` ({value}) does not resolve to a value"));
        };
        let fits = matches!(
            (kind, &resolved),
            (ValueKind::Color, StyleValue::Color(_))
                | (
                    ValueKind::Length | ValueKind::Size,
                    StyleValue::Length(_) | StyleValue::Number(_)
                )
                | (ValueKind::Weight | ValueKind::Ratio, StyleValue::Number(_))
                | (ValueKind::Family, StyleValue::Family(_))
                | (ValueKind::Shadow, StyleValue::Shadow(_))
        );
        if fits {
            Ok(())
        } else {
            Err(format!("`--{name}` ({resolved}) is not a value of the kind needed"))
        }
    }

    /// Replaces a reference to an `inline` token with its value.
    fn fold_inline(&self, property: StyleProperty, value: StyleValue) -> StyleValue {
        let Some(name) = value.token() else { return value };
        let Some(Token { value: Some(literal), inline: true }) = self.tokens.get(name) else {
            return value;
        };
        match (&value, literal) {
            (StyleValue::Token(_), _) => of_property(property, literal.clone()),
            (
                StyleValue::Scaled(_, factor),
                StyleValue::Length(length) | StyleValue::Computed(length),
            ) => computed(property, length.scaled(*factor)),
            (StyleValue::Faded(_, percent), StyleValue::Color(color)) => {
                StyleValue::Color(faded(*color, *percent))
            }
            _ => value,
        }
    }

    fn class(&self, class: &str) -> Result<Vec<ConditionalDeclaration>, String> {
        if class.starts_with('!') || class.ends_with('!') {
            return Err(format!(
                "`{class}`: `!important` has nothing to be important over — there is no cascade"
            ));
        }
        // The one scan's structural rule (`scan.rs`): a class whose
        // arbitrary value leaves a quote, comment or bracket unbalanced
        // (`font-['A]`, `font-[Foo(]`) is refused, not taken as text.
        if let Some(error) = Scan::all(class).errors.first() {
            return Err(format!("`{class}`: {}", error.message));
        }
        let parts = split_top_level(class, b':');
        let (utility, variants) = parts.split_last().ok_or_else(|| "an empty class".to_owned())?;
        let mut condition = Condition::ALWAYS;
        for variant in variants {
            self.variant(&mut condition, variant)?;
        }
        let declarations = self.utility(utility)?;
        declarations
            .into_iter()
            .map(|declaration| {
                let merged = condition.and(declaration.condition)
                    .ok_or_else(|| format!("`{class}` combines two conditions that cannot both hold"))?;
                if merged.state.is_some() && !declaration.declaration.property.is_visual() {
                    return Err(format!(
                        "`{class}`: a state variant applies to visual properties (colours, radius, font, shadow); \
                         `{utility}` sets `{}`, which would re-run layout on every hover",
                        declaration.declaration.property
                    ));
                }
                Ok(ConditionalDeclaration { condition: merged, declaration: declaration.declaration })
            })
            .collect()
    }

    fn variant(&self, condition: &mut Condition, variant: &str) -> Result<(), String> {
        let mut add = Condition::ALWAYS;
        if let Some((_, state)) = STATES.iter().find(|(name, _)| *name == variant) {
            add.state = Some(*state);
        } else if let Some(custom) = self.variants.get(variant) {
            add = *custom;
        } else {
            match variant {
                "dark" => add.scheme = Some(Scheme::Dark),
                "rtl" => add.direction = Some(Direction::Rtl),
                "ltr" => add.direction = Some(Direction::Ltr),
                "motion-reduce" => add.reduced_motion = Some(true),
                "motion-safe" => add.reduced_motion = Some(false),
                "pointer-coarse" => add.pointer = Some(Pointer::Coarse),
                "pointer-fine" => add.pointer = Some(Pointer::Fine),
                _ => {
                    if let Some(width) = self.breakpoint(variant)? {
                        add.min_width = Some(width);
                    } else {
                        return Err(unknown_variant(variant, self));
                    }
                }
            }
        }
        *condition = condition
            .and(add)
            .ok_or_else(|| format!("`{variant}:` conflicts with another variant on the class"))?;
        Ok(())
    }

    /// `sm`, `md`, … (from `--breakpoint-*`) or `min-[640px]`, in px.
    fn breakpoint(&self, variant: &str) -> Result<Option<u32>, String> {
        let length = if let Some(arbitrary) = variant.strip_prefix("min-").and_then(bracketed) {
            match parse(ValueKind::Length, &arbitrary)? {
                StyleValue::Length(length) => length,
                _ => return Err(format!("`{variant}:` needs a length")),
            }
        } else if let Some(Token { value: Some(StyleValue::Length(length)), .. }) =
            self.tokens.get(&format!("breakpoint-{variant}"))
        {
            *length
        } else {
            return Ok(None);
        };
        min_width(length).map(Some).map_err(|reason| format!("`{variant}:`: {reason}"))
    }

    fn utility(&self, utility: &str) -> Result<Vec<ConditionalDeclaration>, String> {
        use StyleProperty as P;
        if let Some(declarations) = self.utilities.get(utility) {
            return Ok(declarations.clone());
        }
        let one =
            |property, value| self.checked(property, value).map(|declaration| vec![declaration]);
        let keyword = |property, keyword| one(property, StyleValue::Keyword(keyword));
        match utility {
            "hidden" => return keyword(P::Display, Keyword::Hidden),
            "block" | "flex" => return keyword(P::Display, Keyword::Shown),
            "overflow-visible" => return keyword(P::Overflow, Keyword::Visible),
            "overflow-hidden" | "overflow-clip" => return keyword(P::Overflow, Keyword::Clip),
            "overflow-scroll" | "overflow-auto" => return keyword(P::Overflow, Keyword::Scroll),
            "rounded" => return one(P::BorderRadius, StyleValue::Token("radius".into())),
            "rounded-none" => return one(P::BorderRadius, StyleValue::Length(Length::ZERO)),
            "rounded-full" => {
                return one(
                    P::BorderRadius,
                    StyleValue::Length(Length::Px(Fixed::from_int(9_999))),
                );
            }
            "shadow" => return one(P::Shadow, StyleValue::Token("shadow".into())),
            "shadow-none" => return one(P::Shadow, StyleValue::Shadow(Cow::Borrowed(&[]))),
            "flex-row" | "flex-col" | "flex-row-reverse" | "flex-col-reverse" => {
                return Err(format!(
                    "`{utility}`: a container's axis is its element — write `<Row>` or `<Column>`"
                ));
            }
            "border" => return Err(border_width(utility)),
            _ => {}
        }
        for (prefix, property) in [("items-", P::AlignItems), ("self-", P::AlignSelf)] {
            if let Some(value) = utility.strip_prefix(prefix) {
                return self
                    .lowered(property, value)
                    .map(|declaration| vec![declaration])
                    .map_err(|_| unknown_class(utility, self));
            }
        }
        let (negative, body) = match utility.strip_prefix('-') {
            Some(body) => (true, body),
            None => (false, utility),
        };
        let spacing: &[(&str, &[StyleProperty])] = &[
            ("p", &[P::PaddingTop, P::PaddingEnd, P::PaddingBottom, P::PaddingStart]),
            ("px", &[P::PaddingStart, P::PaddingEnd]),
            ("py", &[P::PaddingTop, P::PaddingBottom]),
            ("pt", &[P::PaddingTop]),
            ("pb", &[P::PaddingBottom]),
            ("ps", &[P::PaddingStart]),
            ("pe", &[P::PaddingEnd]),
            ("pl", &[P::PaddingStart]),
            ("pr", &[P::PaddingEnd]),
            ("m", &[P::MarginTop, P::MarginEnd, P::MarginBottom, P::MarginStart]),
            ("mx", &[P::MarginStart, P::MarginEnd]),
            ("my", &[P::MarginTop, P::MarginBottom]),
            ("mt", &[P::MarginTop]),
            ("mb", &[P::MarginBottom]),
            ("ms", &[P::MarginStart]),
            ("me", &[P::MarginEnd]),
            ("ml", &[P::MarginStart]),
            ("mr", &[P::MarginEnd]),
            ("gap", &[P::Gap]),
            ("w", &[P::Width]),
            ("h", &[P::Height]),
            ("size", &[P::Width, P::Height]),
            ("min-w", &[P::MinWidth]),
            ("min-h", &[P::MinHeight]),
            ("max-w", &[P::MaxWidth]),
            ("max-h", &[P::MaxHeight]),
        ];
        let split = body.rfind('-').and_then(|_| {
            spacing
                .iter()
                .filter_map(|(prefix, properties)| {
                    body.strip_prefix(prefix)
                        .and_then(|rest| rest.strip_prefix('-'))
                        .map(|rest| (*prefix, *properties, rest))
                })
                .max_by_key(|(prefix, _, _)| prefix.len())
        });
        if let Some((prefix, properties, value)) = split {
            if negative && !properties[0].is_signed() {
                return Err(format!("`{utility}`: only margins can be negative"));
            }
            let value =
                self.spacing_value(prefix, properties[0], value, negative).map_err(|reason| {
                    if reason.is_empty() {
                        unknown_class(utility, self)
                    } else {
                        format!("`{utility}`: {reason}")
                    }
                })?;
            return properties
                .iter()
                .map(|property| self.checked(*property, value.clone()))
                .collect();
        }
        if negative {
            return Err(unknown_class(utility, self));
        }
        if let Some(value) = body.strip_prefix("bg-") {
            return self.color_utility(utility, P::Background, value);
        }
        if let Some(value) = body.strip_prefix("border-") {
            if is_border_width(value) {
                return Err(border_width(utility));
            }
            if is_border_side(value) {
                return Err(format!(
                    "`{utility}`: a border is one colour on every side; per-side borders have no typed property"
                ));
            }
            return self.color_utility(utility, P::BorderColor, value);
        }
        if let Some(value) = body.strip_prefix("text-") {
            if self.tokens.contains_key(&format!("text-{value}")) {
                return one(P::FontSize, StyleValue::Token(format!("text-{value}").into()));
            }
            if let Some(arbitrary) = bracketed(value)
                && let Ok(StyleValue::Length(length)) = typed(P::FontSize, &arbitrary)
            {
                return one(P::FontSize, StyleValue::Length(length));
            }
            return self.color_utility(utility, P::Foreground, value);
        }
        if let Some(value) = body.strip_prefix("font-") {
            return self.font_utility(utility, value);
        }
        if let Some(value) = body.strip_prefix("rounded-") {
            if let Some(token) = variable(value) {
                return one(P::BorderRadius, token);
            }
            if let Some(arbitrary) = bracketed(value) {
                return self
                    .lowered(P::BorderRadius, &arbitrary)
                    .map(|declaration| vec![declaration]);
            }
            if self.tokens.contains_key(&format!("radius-{value}")) {
                return one(P::BorderRadius, StyleValue::Token(format!("radius-{value}").into()));
            }
            if ["t", "b", "l", "r", "s", "e", "tl", "tr", "bl", "br", "ss", "se", "es", "ee"]
                .iter()
                .any(|corner| value == *corner || value.starts_with(&format!("{corner}-")))
            {
                return Err(format!(
                    "`{utility}`: the radius is one value for every corner; per-corner radii have no typed property"
                ));
            }
            return Err(unknown_class(utility, self));
        }
        if let Some(value) = body.strip_prefix("shadow-") {
            if let Some(token) = variable(value) {
                return one(P::Shadow, token);
            }
            if let Some(arbitrary) = bracketed(value) {
                return self.lowered(P::Shadow, &arbitrary).map(|declaration| vec![declaration]);
            }
            if self.tokens.contains_key(&format!("shadow-{value}")) {
                return one(P::Shadow, StyleValue::Token(format!("shadow-{value}").into()));
            }
            if self.tokens.contains_key(&format!("color-{value}")) {
                return Err(format!(
                    "`{utility}`: a shadow's colour is part of its layers; write an arbitrary shadow, `shadow-[…]`"
                ));
            }
            return Err(unknown_class(utility, self));
        }
        if let Some(value) = body.strip_prefix("opacity-") {
            if let Some(token) = variable(value) {
                return one(P::Opacity, token);
            }
            if let Some(arbitrary) = bracketed(value) {
                return self.lowered(P::Opacity, &arbitrary).map(|declaration| vec![declaration]);
            }
            return match whole_percent(value) {
                Some(percent) => {
                    one(P::Opacity, StyleValue::Number(Fixed::from_milli(i32::from(percent) * 10)))
                }
                None => Err(unknown_class(utility, self)),
            };
        }
        Err(unknown_class(utility, self))
    }

    /// `font-…`: a weight, or a family.
    fn font_utility(
        &self,
        utility: &str,
        value: &str,
    ) -> Result<Vec<ConditionalDeclaration>, String> {
        use StyleProperty as P;
        let one =
            |property, value| self.checked(property, value).map(|declaration| vec![declaration]);
        // As upstream: a weight, unless it says that it is a family.
        if let Some(token) = variable(value) {
            return one(P::FontWeight, token);
        }
        if let Some(name) = value.strip_prefix("(family-name:") {
            let Some(token) = variable(&format!("({name}")) else {
                return Err(unknown_class(utility, self));
            };
            return one(P::FontFamily, token);
        }
        if self.tokens.contains_key(&format!("font-weight-{value}")) {
            return one(P::FontWeight, StyleValue::Token(format!("font-weight-{value}").into()));
        }
        if self.tokens.contains_key(&format!("font-{value}")) {
            return one(P::FontFamily, StyleValue::Token(format!("font-{value}").into()));
        }
        if let Some(arbitrary) = bracketed(value) {
            // L1-F18: a number is a weight or an error, never a family
            // named `900x`.
            if arbitrary.starts_with(|c: char| c.is_ascii_digit()) {
                return parse(ValueKind::Weight, &arbitrary)
                    .map_err(|reason| format!("`{utility}`: {reason}"))
                    .and_then(|weight| one(P::FontWeight, weight));
            }
            // Read by the one family parser, as a declared family is
            // (U31 fix round 4).
            return parse(ValueKind::Family, &arbitrary)
                .map_err(|reason| format!("`{utility}`: {reason}"))
                .and_then(|family| one(P::FontFamily, family));
        }
        Err(unknown_class(utility, self))
    }

    /// A spacing-scale value: `4` (`calc(var(--spacing) * 4)`), `px`,
    /// `[12px]`, `(--token)`; for sizes also `auto` and `full`; for
    /// `max-w-*` the container scale. An empty error means "not a value".
    fn spacing_value(
        &self,
        prefix: &str,
        property: StyleProperty,
        value: &str,
        negative: bool,
    ) -> Result<StyleValue, String> {
        let sign = if negative { -1 } else { 1 };
        if let Some(arbitrary) = bracketed(value) {
            let parsed = typed(property, &arbitrary)?;
            return if negative { negated(parsed) } else { Ok(parsed) };
        }
        if let Some(token) = variable(value) {
            return if negative { negated(token) } else { Ok(token) };
        }
        let sized = matches!(property, StyleProperty::Width | StyleProperty::Height);
        match value {
            "px" => return Ok(StyleValue::Length(Length::Px(Fixed::from_int(sign)))),
            "auto" if sized => return Ok(StyleValue::Keyword(Keyword::Auto)),
            // L1-F18: common upstream, so say why rather than "unknown".
            "auto"
                if matches!(
                    property,
                    StyleProperty::MarginTop
                        | StyleProperty::MarginEnd
                        | StyleProperty::MarginBottom
                        | StyleProperty::MarginStart
                ) =>
            {
                return Err(
                    "an automatic margin has no typed equivalent; centre a node with its parent's \
                     alignment (`items-center`) or its own (`self-center`)"
                        .to_owned(),
                );
            }
            "full" if sized => return Ok(StyleValue::Keyword(Keyword::Fill)),
            "full" | "screen" | "svh" | "dvh" | "min" | "max" | "fit" => {
                return Err(format!(
                    "`{value}` has no typed equivalent (sizes are fixed, `auto`, or `full`)"
                ));
            }
            _ => {}
        }
        if value.contains('/') {
            return Err(
                "a fractional size has no typed equivalent (sizes are fixed, `auto`, or `full`)"
                    .to_owned(),
            );
        }
        if prefix == "max-w" && self.tokens.contains_key(&format!("container-{value}")) {
            return Ok(StyleValue::Token(format!("container-{value}").into()));
        }
        // L1-F10: one spelling per class — no `p-1e2`, `p-+4`, or `p-04`.
        let Some(number) = plain_number(value) else { return Err(String::new()) };
        // v4 accepts the spacing scale in quarter steps: `p-13` and `p-1.5`,
        // not `p-1.3`.
        if (number * 4.0).fract() != 0.0 || number < 0.0 {
            return Err(String::new());
        }
        Ok(StyleValue::Scaled("spacing".into(), Fixed::from_f64(number * f64::from(sign))))
    }

    fn color_utility(
        &self,
        utility: &str,
        property: StyleProperty,
        value: &str,
    ) -> Result<Vec<ConditionalDeclaration>, String> {
        // `bg-sky-500/50`: an opacity modifier after the last `/` outside brackets.
        let (color, modifier) = match split_top_level(value, b'/').as_slice() {
            [color, modifier] => (*color, Some(*modifier)),
            [color] => (*color, None),
            _ => return Err(unknown_class(utility, self)),
        };
        let base = if let Some(arbitrary) = bracketed(color) {
            parse(ValueKind::Color, &arbitrary)
                .map_err(|reason| format!("`{utility}`: {reason}"))?
        } else if let Some(token) = variable(color) {
            token
        } else if color == "transparent" {
            StyleValue::Color(Color::rgba(0, 0, 0, 0))
        } else if is_cascade_word(color) {
            return Err(format!(
                "`{utility}` depends on the cascade, which the style model does not have"
            ));
        } else if self.tokens.contains_key(&format!("color-{color}")) {
            StyleValue::Token(format!("color-{color}").into())
        } else {
            return Err(unknown_class(utility, self));
        };
        let value = match modifier {
            None => base,
            Some(modifier) => {
                let percent = match bracketed(modifier) {
                    Some(arbitrary) => match parse(ValueKind::Ratio, &arbitrary) {
                        Ok(StyleValue::Number(ratio)) => (ratio.milli() + 5) / 10,
                        _ => return Err(format!("`{utility}`: `{modifier}` is not an opacity")),
                    },
                    None => whole_percent(modifier).map(i32::from).ok_or_else(|| {
                        format!("`{utility}`: `/{modifier}` is not an opacity (0–100)")
                    })?,
                };
                let percent = u8::try_from(percent.clamp(0, 100)).unwrap_or(100);
                match base {
                    StyleValue::Token(name) => StyleValue::Faded(name, percent),
                    StyleValue::Color(color) => StyleValue::Color(faded(color, percent)),
                    _ => return Err(format!("`{utility}`: an opacity modifier needs a colour")),
                }
            }
        };
        self.checked(property, value).map(|declaration| vec![declaration])
    }
}

/// A colour at `percent` of its opacity.
#[must_use]
pub fn faded(color: Color, percent: u8) -> Color {
    // Rounded half up, as the colour functions round alpha.
    let alpha = (u16::from(color.alpha) * u16::from(percent.min(100)) + 50) / 100;
    Color::rgba(color.red, color.green, color.blue, u8::try_from(alpha).unwrap_or(u8::MAX))
}

/// Whether a colour's name is CSS's word for what the cascade would give.
fn is_cascade_word(color: &str) -> bool {
    matches!(color, "current" | "inherit")
}

/// Whether `border-<value>` asks for a width.
fn is_border_width(value: &str) -> bool {
    value.chars().all(|c| c.is_ascii_digit()) || value.starts_with('[') && value.ends_with("px]")
}

/// Whether `border-<value>` is about one side, or two.
fn is_border_side(value: &str) -> bool {
    ["t", "b", "l", "r", "s", "e", "x", "y"]
        .iter()
        .any(|side| value == *side || value.starts_with(&format!("{side}-")))
}

fn border_width(utility: &str) -> String {
    format!(
        "`{utility}`: border width has no typed property (a node's border is the host's own); the colour is `border-{{colour}}`"
    )
}

/// The token of `(--name)`.
fn variable(value: &str) -> Option<StyleValue> {
    let name = value.strip_prefix("(--")?.strip_suffix(')')?;
    Some(StyleValue::Token(name.to_owned().into()))
}

/// An arbitrary value's text: `_` is a space, and `\_` an underscore
/// (`L1-F18`, as upstream).
fn bracketed(value: &str) -> Option<String> {
    let inner = value.strip_prefix('[')?.strip_suffix(']')?;
    let mut out = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.clone().next() == Some('_') => {
                out.push('_');
                characters.next();
            }
            '_' => out.push(' '),
            other => out.push(other),
        }
    }
    Some(out)
}

/// A number written the one way a class writes it (`L1-F10`): digits, with
/// no sign, exponent, or leading zero, and an optional fraction (`0.5`,
/// `13`, `2.5`).
fn plain_number(text: &str) -> Option<f64> {
    let (whole, fraction) =
        text.split_once('.').map_or((text, None), |(whole, fraction)| (whole, Some(fraction)));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let plain =
        digits(whole) && (whole == "0" || !whole.starts_with('0')) && fraction.is_none_or(digits);
    if plain { text.parse().ok() } else { None }
}

/// A whole percentage 0–100, written plainly.
fn whole_percent(text: &str) -> Option<u8> {
    plain_number(text)?;
    text.parse::<u8>().ok().filter(|percent| *percent <= 100)
}

/// A minimum window width in logical pixels, for a breakpoint or a
/// `min-width` condition (`L1-F9`): a negative one is an error, never a
/// condition that silently always holds. Breakpoints are fixed at 16px per
/// rem: they key to the window's logical width, not to the text-size
/// setting.
fn min_width(length: Length) -> Result<u32, String> {
    u32::try_from(length.to_px(16.0, 16.0))
        .map_err(|_| format!("a minimum width cannot be negative (`{length}`)"))
}

/// A `@custom-variant` condition the framework can evaluate.
fn custom_condition(text: &str) -> Result<Condition, String> {
    let mut condition = Condition::ALWAYS;
    let normalized: String =
        text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    let media = normalized.strip_prefix("@media").filter(|query| query.starts_with([' ', '(']));
    if let Some(query) = media {
        let query = query.trim().trim_start_matches('(').trim_end_matches(')');
        let (feature, value) =
            query.split_once(':').map_or((query, ""), |(f, v)| (f.trim(), v.trim()));
        match (feature, value) {
            ("prefers-color-scheme", "dark") => condition.scheme = Some(Scheme::Dark),
            ("prefers-color-scheme", "light") => condition.scheme = Some(Scheme::Light),
            ("prefers-reduced-motion", "reduce") => condition.reduced_motion = Some(true),
            ("prefers-reduced-motion", "no-preference") => condition.reduced_motion = Some(false),
            ("pointer", "coarse") => condition.pointer = Some(Pointer::Coarse),
            ("pointer", "fine") => condition.pointer = Some(Pointer::Fine),
            ("min-width", width) => match parse(ValueKind::Length, width)? {
                StyleValue::Length(length) => {
                    condition.min_width =
                        Some(min_width(length).map_err(|reason| format!("`{text}`: {reason}"))?);
                }
                _ => return Err(format!("`{text}`: a min-width needs a length")),
            },
            _ => {
                return Err(format!(
                    "`{text}`: the framework evaluates the colour scheme, reduced motion, pointer, and min-width media features"
                ));
            }
        }
        return Ok(condition);
    }
    let state = match normalized.as_str() {
        "&:hover" => Some(State::Hover),
        "&:focus" => Some(State::Focus),
        "&:focus-visible" => Some(State::FocusVisible),
        "&:active" => Some(State::Active),
        "&:disabled" => Some(State::Disabled),
        "&:dir(rtl)" => {
            condition.direction = Some(Direction::Rtl);
            None
        }
        "&:dir(ltr)" => {
            condition.direction = Some(Direction::Ltr);
            None
        }
        _ => {
            return Err(format!(
                "`{text}` selects by other nodes or by markup the framework does not match; a custom variant can name \
                 a state (`&:hover`), `&:dir(rtl)`, or a media feature (colour scheme, reduced motion, pointer, \
                 min-width)"
            ));
        }
    };
    condition.state = state;
    Ok(condition)
}

fn unknown_variant(variant: &str, vocabulary: &Vocabulary) -> String {
    if variant.starts_with("group-")
        || variant.starts_with("peer-")
        || variant.starts_with("has-")
        || variant.starts_with("in-")
    {
        return format!(
            "`{variant}:` is a relational variant — selector matching, which the style model refuses (`PLAN.md` Milestone 58)"
        );
    }
    if variant.starts_with('@') {
        return format!(
            "`{variant}:` is a container query, deferred until layout can answer it (`PLAN.md` Milestone 58)"
        );
    }
    if variant.starts_with("max-") {
        return format!(
            "`{variant}:`: breakpoints are minimums (mobile first); write the smaller style unprefixed and override it at `sm:`/`md:`/…"
        );
    }
    let mut known: Vec<String> = STATES.iter().map(|(name, _)| (*name).to_owned()).collect();
    known.extend(BUILTIN_VARIANTS.map(str::to_owned));
    known.extend(
        vocabulary
            .tokens
            .keys()
            .filter_map(|name| name.strip_prefix("breakpoint-").map(str::to_owned)),
    );
    known.extend(vocabulary.variants.keys().cloned());
    format!(
        "`{variant}:` is not a variant{}",
        nearest(variant, known.iter().map(String::as_str))
            .map(|near| format!(" — did you mean `{near}:`?"))
            .unwrap_or_default()
    )
}

/// Class names the vocabulary resolves, for suggestions and completion:
/// the fixed utilities, one example of each spacing and sizing prefix, one
/// per theme token a utility reads, and the project's own utilities.
fn known_classes(vocabulary: &Vocabulary) -> Vec<String> {
    let mut known: Vec<String> = [
        "hidden",
        "block",
        "flex",
        "overflow-hidden",
        "overflow-scroll",
        "overflow-visible",
        "rounded-full",
        "rounded-none",
        "shadow-none",
        "items-center",
        "items-start",
        "items-end",
        "items-stretch",
        "self-center",
        "self-start",
        "self-end",
        "self-stretch",
        "w-full",
        "h-full",
        "w-auto",
        "h-auto",
    ]
    .map(str::to_owned)
    .to_vec();
    // A theme can do without these three tokens, and then without their classes.
    let has = |name, property| vocabulary.check_token(name, property).is_ok();
    if has("radius", StyleProperty::BorderRadius) {
        known.push("rounded".to_owned());
    }
    if has("shadow", StyleProperty::Shadow) {
        known.push("shadow".to_owned());
    }
    let scale = has("spacing", StyleProperty::PaddingTop);
    for prefix in [
        "p", "px", "py", "pt", "pb", "ps", "pe", "m", "mx", "my", "mt", "mb", "ms", "me", "gap",
        "w", "h", "size", "min-w", "min-h", "max-w", "max-h",
    ] {
        if scale {
            known.push(format!("{prefix}-4"));
        }
    }
    for name in vocabulary.tokens.keys() {
        // Not every token of a namespace has a value the property takes:
        // `--text-sm--line-height` is no font size.
        let mut token = |property, class: String| {
            if has(name, property) {
                known.push(class);
            }
        };
        if let Some(color) = name.strip_prefix("color-") {
            if is_cascade_word(color) {
                continue;
            }
            token(StyleProperty::Background, format!("bg-{color}"));
            // A size of the same name goes before the colour.
            if !vocabulary.tokens.contains_key(&format!("text-{color}")) {
                token(StyleProperty::Foreground, format!("text-{color}"));
            }
            if !is_border_width(color) && !is_border_side(color) {
                token(StyleProperty::BorderColor, format!("border-{color}"));
            }
        } else if let Some(size) = name.strip_prefix("text-") {
            token(StyleProperty::FontSize, format!("text-{size}"));
        } else if let Some(weight) = name.strip_prefix("font-weight-") {
            token(StyleProperty::FontWeight, format!("font-{weight}"));
        } else if let Some(radius) = name.strip_prefix("radius-") {
            token(StyleProperty::BorderRadius, format!("rounded-{radius}"));
        } else if let Some(shadow) = name.strip_prefix("shadow-") {
            token(StyleProperty::Shadow, format!("shadow-{shadow}"));
        } else if let Some(family) = name.strip_prefix("font-") {
            token(StyleProperty::FontFamily, format!("font-{family}"));
        }
    }
    known.extend(vocabulary.utilities.keys().cloned());
    known
}

fn unknown_class(utility: &str, vocabulary: &Vocabulary) -> String {
    let known = known_classes(vocabulary);
    format!(
        "`{utility}` is not a class in the vocabulary{}",
        nearest(utility, known.iter().map(String::as_str))
            .map(|near| format!(" — did you mean `{near}`?"))
            .unwrap_or_default()
    )
}

/// The closest candidate by edit distance, when it is close enough to be a
/// plausible typo.
#[must_use]
pub fn nearest<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (word.len() / 3).max(2);
    candidates
        .map(|candidate| (distance(word, candidate), candidate))
        .filter(|(d, _)| *d <= limit)
        .min()
        .map(|(_, c)| c)
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let current = row[j + 1];
            row[j + 1] = (previous + usize::from(ca != *cb)).min(row[j] + 1).min(current + 1);
            previous = current;
        }
    }
    row[b.len()]
}

/// Whitespace-separated words with their byte offsets.
#[allow(clippy::string_slice, reason = "every index comes from `char_indices`")]
fn words(input: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (index, character) in input.char_indices() {
        if character.is_whitespace() {
            if let Some(begin) = start.take() {
                out.push((begin, &input[begin..index]));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        out.push((begin, &input[begin..]));
    }
    out
}

#[cfg(test)]
#[allow(clippy::string_slice, reason = "tests slice at ranges the parser reported")]
mod tests {
    use super::*;

    fn resolve(classes: &str) -> Vec<String> {
        Vocabulary::defaults()
            .resolve_classes(classes)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn error(classes: &str) -> StyleError {
        Vocabulary::defaults().resolve_classes(classes).unwrap_err().remove(0)
    }

    #[test]
    fn a_custom_variant_needs_no_space_after_media() {
        let unspaced = "@custom-variant wide (@media(pointer: fine));";
        assert!(Vocabulary::with_style_file(unspaced).is_ok());
    }

    #[test]
    fn an_opacity_in_brackets_is_rounded_to_a_whole_percentage() {
        for (written, percent) in [("[0.045]", 5), ("[12.5%]", 13), ("[0.5]", 50), ("[0.004]", 0)] {
            assert_eq!(
                resolve(&format!("bg-blue-500/{written}")),
                [format!(
                    "background-color: color-mix(in oklab, var(--color-blue-500) {percent}%, transparent)"
                )]
            );
        }
    }

    #[test]
    fn every_utility_of_a_token_takes_a_variable() {
        assert_eq!(
            resolve("rounded-(--radius-lg) shadow-(--shadow-md) font-(--font-weight-bold)"),
            [
                "border-radius: var(--radius-lg)",
                "box-shadow: var(--shadow-md)",
                "font-weight: var(--font-weight-bold)"
            ]
        );
        assert_eq!(resolve("font-(family-name:--font-mono)"), ["font-family: var(--font-mono)"]);
        assert!(error("rounded-(--shadow-md)").message.contains("border-radius"));
        assert!(error("opacity-(--nope)").message.contains("not defined"));
    }

    #[test]
    fn a_shorthand_goes_on_in_the_next_line() {
        let lowered = |text: &str| Vocabulary::defaults().resolve_declarations(text).unwrap();
        assert_eq!(lowered("padding: 1rem\n\t2px"), lowered("padding: 1rem 2px"));
        assert_eq!(lowered("padding-inline: 1rem\t2px"), lowered("padding-inline: 1rem 2px"));
    }

    #[test]
    fn spacing_colour_and_type_utilities_lower_as_v4_does() {
        assert_eq!(
            resolve("p-4"),
            [
                "padding-top: calc(var(--spacing) * 4)",
                "padding-inline-end: calc(var(--spacing) * 4)",
                "padding-bottom: calc(var(--spacing) * 4)",
                "padding-inline-start: calc(var(--spacing) * 4)"
            ]
        );
        assert_eq!(resolve("bg-blue-500"), ["background-color: var(--color-blue-500)"]);
        assert_eq!(
            resolve("bg-blue-500/50"),
            ["background-color: color-mix(in oklab, var(--color-blue-500) 50%, transparent)"]
        );
        assert_eq!(
            resolve("text-sm font-bold"),
            ["font-size: var(--text-sm)", "font-weight: var(--font-weight-bold)"]
        );
        assert_eq!(resolve("text-red-600"), ["color: var(--color-red-600)"]);
        assert_eq!(resolve("-mt-2"), ["margin-top: calc(var(--spacing) * -2)"]);
        assert_eq!(resolve("w-[37px] h-full"), ["width: 37px", "height: 100%"]);
        assert_eq!(resolve("bg-[oklch(0.62_0.19_259)]").len(), 1);
        assert_eq!(
            resolve("rounded-lg shadow-md"),
            ["border-radius: var(--radius-lg)", "box-shadow: var(--shadow-md)"]
        );
        assert_eq!(resolve("opacity-50"), ["opacity: 0.5"]);
        assert_eq!(resolve("max-w-md"), ["max-width: var(--container-md)"]);
    }

    #[test]
    fn variants_become_conditions() {
        assert_eq!(resolve("hover:bg-blue-600"), ["hover:background-color: var(--color-blue-600)"]);
        assert_eq!(resolve("dark:md:text-white"), ["dark:min-[768px]:color: var(--color-white)"]);
        assert_eq!(resolve("rtl:ps-2"), ["rtl:padding-inline-start: calc(var(--spacing) * 2)"]);
    }

    #[test]
    fn an_unknown_class_is_an_error_at_its_range_naming_the_nearest() {
        let input = "p-4 bg-bleu-500";
        let problem = Vocabulary::defaults().resolve_classes(input).unwrap_err().remove(0);
        assert_eq!(&input[problem.range.clone()], "bg-bleu-500");
        assert!(problem.message.contains("did you mean `bg-blue-500`"), "{}", problem.message);
        assert!(error("hover:p-4").message.contains("visual properties"));
        assert!(error("group-hover:bg-red-500").message.contains("relational"));
        assert!(error("flex-col").message.contains("<Column>"));
        assert!(error("p-1.3").message.contains("not a class"));
    }

    #[test]
    fn declarations_lower_with_shorthands_and_tokens() {
        let vocabulary = Vocabulary::defaults();
        let lowered: Vec<String> = vocabulary
            .resolve_declarations("padding: 1rem 2px; background: var(--color-red-500)")
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            lowered,
            [
                "padding-top: 1rem",
                "padding-inline-end: 2px",
                "padding-bottom: 1rem",
                "padding-inline-start: 2px",
                "background-color: var(--color-red-500)"
            ]
        );
        let problem = vocabulary.resolve_declarations("colr: red").unwrap_err().remove(0);
        assert!(problem.message.contains("did you mean `color`"), "{}", problem.message);
        let problem =
            vocabulary.resolve_declarations("color: var(--color-nope)").unwrap_err().remove(0);
        assert!(problem.message.contains("not defined"), "{}", problem.message);
    }

    #[test]
    fn a_style_file_adds_tokens_utilities_and_variants() {
        let source = "@theme {\n  --color-*: initial;\n  --color-primary: #0a84ff;\n}\n\
                      @theme inline {\n  --color-ink: #111111;\n}\n\
                      @utility card {\n  @apply p-2 bg-primary;\n  border-radius: 8px;\n}\n\
                      @custom-variant touch (@media (pointer: coarse));\n";
        let vocabulary = Vocabulary::with_style_file(source).unwrap();
        let lowered: Vec<String> = vocabulary
            .resolve_classes("card touch:text-ink")
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(lowered.last().map(String::as_str), Some("pointer-coarse:color: #111111"));
        assert!(lowered.contains(&"background-color: var(--color-primary)".to_owned()));
        assert!(
            vocabulary.resolve_classes("bg-blue-500").is_err(),
            "the colour namespace was cleared"
        );
        let theme = vocabulary.project_theme();
        assert_eq!(theme.cleared, ["color-"]);
        assert_eq!(theme.set.len(), 2);
        assert_eq!(theme.apply(TokenTable::defaults()), vocabulary.token_table());
    }

    #[test]
    fn a_bad_style_file_reports_positions() {
        let source =
            "@theme {\n  --color-primary: nonsense;\n}\n@utility x {\n  @apply p-4 bg-nope;\n}\n";
        let errors = Vocabulary::with_style_file(source).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].line_column(source), (2, 3));
        assert_eq!(&source[errors[1].range.clone()], "bg-nope");
    }
}
