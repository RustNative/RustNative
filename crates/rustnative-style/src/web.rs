//! The declaration vocabulary as CSS: what a browser applies for a
//! declaration set, shared by the Web backend's realizer (`rustnative_web`)
//! and the client-subset translator (`rustnative_webgen`), which compiles
//! `classes!` in client logic to the same class names and rules at build
//! time.
//!
//! A class is named by the hash of its rule: [`class_name`], `cyrb53` over
//! the text's UTF-16 code units — the browser runtime's `rn.className`
//! computes the same name for the same text.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::family::{families_css, parse_families};
use crate::model::{
    Condition, ConditionalDeclaration, DeclarationSet, Direction, Keyword, Pointer, Scheme, State,
    StyleProperty, StyleValue,
};

/// `cyrb53` of `text`'s UTF-16 code units: a 53-bit value, exact as a
/// JavaScript number.
///
/// ```
/// use rustnative_style::web::cyrb53;
///
/// assert_eq!(cyrb53(""), 3_338_908_027_751_811);
/// ```
#[must_use]
pub fn cyrb53(text: &str) -> u64 {
    let mut h1: u32 = 0xdead_beef;
    let mut h2: u32 = 0x41c6_ce57;
    for unit in text.encode_utf16() {
        let unit = u32::from(unit);
        h1 = (h1 ^ unit).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ unit).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507);
    h1 ^= (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507);
    h2 ^= (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    (u64::from(h2 & 0x001f_ffff) << 32) | u64::from(h1)
}

/// `prefix` followed by `cyrb53(text)` in base 36 — JavaScript's
/// `prefix + hash.toString(36)`.
#[must_use]
pub fn class_name(prefix: &str, text: &str) -> String {
    let mut value = cyrb53(text);
    let mut digits = Vec::new();
    loop {
        let digit = u8::try_from(value % 36).unwrap_or(0);
        digits.push(if digit < 10 { b'0' + digit } else { b'a' + digit - 10 });
        value /= 36;
        if value == 0 {
            break;
        }
    }
    digits.reverse();
    let mut name = String::with_capacity(prefix.len() + digits.len());
    name.push_str(prefix);
    name.extend(digits.into_iter().map(char::from));
    name
}
/// `text` as a quoted CSS string (`U26`): `"` and `\` are escaped, and so
/// are control characters, `<`, `>`, and `&` (as `\hex `), so the string
/// cannot end, cannot carry a line break, cannot close a `<style>`
/// element, and holds no `&` for a rule template to substitute.
#[must_use]
pub fn css_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() || matches!(c, '<' | '>' | '&') => push_escaped(&mut out, c),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A `font-family` value from a family list as written (`L7-F2`, fix
/// round 4): the list is read by [`parse_families`] — so a quoted name
/// keeps its commas and loses its quotes, and escapes are decoded — and
/// each family written by
/// [`FontFamily::css`](crate::family::FontFamily::css): a generic family as
/// its keyword, every other name as a [`css_string`], so no name can end
/// the declaration or the rule. Text that is not a family list (only a
/// value built by hand can be one; the parsers refuse it) is written as one
/// quoted name.
///
/// ```
/// use rustnative_style::web::font_families;
///
/// assert_eq!(font_families("Inter, Segoe UI, sans-serif"), "\"Inter\",\"Segoe UI\",sans-serif");
/// assert_eq!(font_families(r#""Inter", serif"#), "\"Inter\",serif");
/// assert_eq!(font_families(r#""A, B""#), "\"A, B\"");
/// assert_eq!(font_families(r"It\'s, \46 oo"), "\"It's\",\"Foo\"");
/// assert_eq!(font_families("a; } * {"), "\"a; } * {\"");
/// ```
#[must_use]
pub fn font_families(list: &str) -> String {
    match parse_families(list) {
        Ok(families) => families_css(&families),
        Err(_) => css_string(list.trim()),
    }
}

/// The custom property that holds token `name`, as CSS: `--` and the name,
/// with every character that is no part of a CSS name escaped (as `\hex `),
/// so that a name from data is one name.
///
/// ```
/// use rustnative_style::web::custom_property;
///
/// assert_eq!(custom_property("color-blue-500"), "--color-blue-500");
/// assert_eq!(custom_property("spacing-1.5"), r"--spacing-1\2e 5");
/// assert_eq!(custom_property("a}b"), r"--a\7d b");
/// ```
#[must_use]
pub fn custom_property(name: &str) -> String {
    let mut out = String::from("--");
    for c in name.chars() {
        let part_of_a_name = c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_')
            || !(c.is_ascii() || c.is_control() || c.is_whitespace());
        if part_of_a_name {
            out.push(c);
        } else {
            push_escaped(&mut out, c);
        }
    }
    out
}

/// Appends `c` as a CSS escape: `\hex `, its space part of it.
fn push_escaped(out: &mut String, c: char) {
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = write!(out, "\\{:x} ", u32::from(c));
}

/// Whether `value` can be written as a declaration's value as it is
/// (`L1-F16`): no control character, none of `;`, `{`, `}`, `<`, `>`, or
/// `\`, no comment, and balanced quotes and parentheses — so it cannot end
/// its declaration or rule, or hide in a comment.
#[must_use]
pub fn is_inert_value(value: &str) -> bool {
    let even = |quote: char| value.chars().filter(|&c| c == quote).count() % 2 == 0;
    !value.chars().any(|c| c.is_control() || matches!(c, ';' | '{' | '}' | '<' | '>' | '\\'))
        && !value.contains("/*")
        && !value.contains("*/")
        && even('"')
        && even('\'')
        && value.matches('(').count() == value.matches(')').count()
}

/// A font size as CSS text, and what each one is written with: no smaller than
/// what the element asks for (`--rn-least`), which only a page's base rules
/// for the text controls of an iPhone do.
#[must_use]
pub fn font_size(size: &str) -> String {
    format!("max(var(--rn-least,0px),{size})")
}

/// A value as CSS text: tokens stay `var(--…)` references for the
/// browser to resolve, so a theme change is one re-resolution here too.
/// What holds text stays one value (`StyleValue`'s `Display`, `L1-F17`).
#[must_use]
pub fn value_css(property: StyleProperty, value: &StyleValue) -> String {
    match (property, value) {
        // The vocabulary's `overflow-scroll` and `overflow-auto` both mean
        // "reachable by scrolling"; the typed mapping writes `auto`.
        (StyleProperty::Overflow, StyleValue::Keyword(Keyword::Scroll)) => "auto".to_owned(),
        (StyleProperty::FontWeight, StyleValue::Number(weight)) => weight.to_string(),
        (StyleProperty::FontSize, size) => font_size(&size.to_string()),
        _ => value.to_string(),
    }
}

/// The media query and the selector suffix a condition becomes.
#[must_use]
pub fn condition_css(condition: &Condition) -> (Vec<String>, String) {
    let mut media = Vec::new();
    match condition.scheme {
        Some(Scheme::Dark) => media.push("(prefers-color-scheme: dark)".to_owned()),
        Some(Scheme::Light) => media.push("(prefers-color-scheme: light)".to_owned()),
        None => {}
    }
    if let Some(width) = condition.min_width {
        media.push(format!("(min-width: {width}px)"));
    }
    match condition.reduced_motion {
        Some(true) => media.push("(prefers-reduced-motion: reduce)".to_owned()),
        Some(false) => media.push("(prefers-reduced-motion: no-preference)".to_owned()),
        None => {}
    }
    match condition.pointer {
        Some(Pointer::Coarse) => media.push("(pointer: coarse)".to_owned()),
        Some(Pointer::Fine) => media.push("(pointer: fine)".to_owned()),
        None => {}
    }
    // A direction adds no specificity (`:where`), so it orders like a
    // media query: by `Condition::precedence`, not over it (`L1-F2`). A
    // state keeps its specificity, as a state style replaces the node's own
    // on every backend.
    let mut selector = String::new();
    match condition.direction {
        Some(Direction::Rtl) => selector.push_str(":where(:dir(rtl))"),
        Some(Direction::Ltr) => selector.push_str(":where(:dir(ltr))"),
        None => {}
    }
    match condition.state {
        Some(State::Hover) => selector.push_str(":hover"),
        Some(State::Focus) => selector.push_str(":focus"),
        Some(State::FocusVisible) => selector.push_str(":focus-visible"),
        Some(State::Active) => selector.push_str(":active"),
        Some(State::Disabled) => selector.push_str(":is(:disabled,[aria-disabled=true])"),
        None => {}
    }
    (media, selector)
}

/// What a container's overflow declares: for itself, and for its children.
///
/// Beside `overflow`, both say what a row too narrow may take
/// (`rustnative_web::css::BASE_CSS`): of itself, all of it where it scrolls
/// along that row (`--rn-min-x`), and of its children nothing while it
/// scrolls (`--rn-room`). A column too low takes from what scrolls
/// (`--rn-scrolls`). The rest is what the base rules begin with.
#[must_use]
pub const fn overflow_css(overflow: Keyword) -> (&'static str, &'static str) {
    match overflow {
        Keyword::Scroll => {
            ("overflow:auto;--rn-min-x:var(--rn-scroll-x);--rn-scrolls:1;", "--rn-room:0;")
        }
        Keyword::Clip => ("overflow:hidden;--rn-min-x:min-content;--rn-scrolls:0;", "--rn-room:1;"),
        _ => ("overflow:visible;--rn-min-x:min-content;--rn-scrolls:0;", "--rn-room:1;"),
    }
}

/// Whether a property's CSS depends on the node's parent (its main axis,
/// its alignment, what it offers) or on the node's kind (its display): those
/// go in the node's own class (`rustnative_web::css::node_rules`), everything else in the set's.
#[must_use]
pub const fn is_contextual(property: StyleProperty) -> bool {
    matches!(
        property,
        StyleProperty::Width
            | StyleProperty::Height
            | StyleProperty::MaxWidth
            | StyleProperty::MaxHeight
            | StyleProperty::AlignSelf
            | StyleProperty::Display
    )
}

/// Groups declarations by condition, in the order they apply
/// ([`Condition::precedence`], the order every backend applies them in),
/// keeping source order within each group (a later one of a property
/// wins).
pub fn grouped<'a>(
    declarations: impl Iterator<Item = &'a ConditionalDeclaration>,
) -> Vec<(Condition, Vec<&'a ConditionalDeclaration>)> {
    let mut groups: Vec<(Condition, Vec<&ConditionalDeclaration>)> = Vec::new();
    for declaration in declarations {
        match groups.iter_mut().find(|(condition, _)| *condition == declaration.condition) {
            Some((_, group)) => group.push(declaration),
            None => groups.push((declaration.condition, vec![declaration])),
        }
    }
    // Distinct conditions have distinct keys, so this is the stable sort
    // `DeclarationSet::applied` does (`L1-F1`).
    groups.sort_by_key(|(condition, _)| condition.precedence());
    groups
}

/// Every condition that holds when some of `conditions` hold together: the
/// given ones (first appearance first) and each consistent conjunction of
/// them, ordered so that a condition comes after every condition it
/// strictly implies (by how many parts it sets, then its minimum width).
///
/// Whatever the environment, the last of these that holds is the
/// conjunction of every one of `conditions` that holds — so a rule per
/// condition, stating everything that holds under it, gives the browser
/// the same answer the native resolver computes from the declarations
/// directly (`L1-F1`). The browser runtime's `conjunctions` is the same
/// function.
#[must_use]
pub fn conjunctions(conditions: impl IntoIterator<Item = Condition>) -> Vec<Condition> {
    let mut out: Vec<Condition> = Vec::new();
    for condition in conditions {
        if !out.contains(&condition) {
            out.push(condition);
        }
    }
    let mut index = 0;
    while index < out.len() {
        for other in 0..index {
            if let Some(both) = out[index].and(out[other]) {
                if !out.contains(&both) {
                    out.push(both);
                }
            }
        }
        index += 1;
    }
    out.sort_by_key(|condition| (parts(condition), condition.min_width.unwrap_or(0)));
    out
}

/// How many parts of `condition` are set.
fn parts(condition: &Condition) -> usize {
    [
        condition.state.is_some(),
        condition.scheme.is_some(),
        condition.min_width.is_some(),
        condition.direction.is_some(),
        condition.reduced_motion.is_some(),
        condition.pointer.is_some(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
}

/// The rule text `template` stands for, for class `class` in cascade layer
/// `rn-<layer>`: what a page's sheet, a client module, and the browser
/// runtime's `rn.Sheet` all insert.
///
/// In a template `&` stands for the class only where a selector starts: at
/// the beginning, or after a `{` or a `}`. Anywhere else it is part of a
/// value (`url("/a?b=1&c=2")`) and stays as written: no value holds a brace
/// ([`is_inert_value`]), so none can put an `&` where a selector starts
/// (`L7-F17`).
///
/// ```
/// use rustnative_style::web::rule_css;
///
/// assert_eq!(
///     rule_css("d", "d1", "&:hover{background:url(\"a?b&c\");}"),
///     "@layer rn-d{.d1:hover{background:url(\"a?b&c\");}}"
/// );
/// ```
#[must_use]
pub fn rule_css(layer: &str, class: &str, template: &str) -> String {
    let mut out = format!("@layer rn-{layer}{{");
    let mut selector = true;
    for character in template.chars() {
        if selector && character == '&' {
            out.push('.');
            out.push_str(class);
        } else {
            out.push(character);
        }
        selector = matches!(character, '{' | '}');
    }
    out.push('}');
    out
}

/// Appends one condition's rule: & (the class) with selector, inside
/// media when it has any.
pub fn wrap(rules: &mut String, media: &[String], selector: &str, body: &str) {
    if media.is_empty() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(rules, "&{selector}{{{body}}}");
    } else {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(rules, "@media {}{{&{selector}{{{body}}}}}", media.join(" and "));
    }
}

/// A declaration set's context-free declarations as rule text (`&` for the
/// class), or `None` when it has none. The `classes!` macro computes the
/// same text at build time for the client modules it writes.
///
/// A node with several sets gets one class whose text is each set's, in
/// the order the sets were added ([`node_declaration_rules`]), so a later
/// set wins as it does natively — never the order of class names in the
/// style sheet.
#[must_use]
pub fn declaration_rules(set: DeclarationSet) -> Option<String> {
    let mut rules = String::new();
    for (condition, group) in grouped(
        set.declarations()
            .iter()
            .filter(|declaration| !is_contextual(declaration.declaration.property)),
    ) {
        let (media, selector) = condition_css(&condition);
        let mut body = String::new();
        let mut children = "";
        for declaration in group {
            let property = declaration.declaration.property;
            if let (StyleProperty::Overflow, StyleValue::Keyword(overflow)) =
                (property, &declaration.declaration.value)
            {
                let (own, theirs) = overflow_css(*overflow);
                body.push_str(own);
                children = theirs;
                continue;
            }
            let value = value_css(property, &declaration.declaration.value);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(body, "{}:{value};", property.css_name());
        }
        wrap(&mut rules, &media, &selector, &body);
        if !children.is_empty() {
            wrap(&mut rules, &media, &format!("{selector}>*"), children);
        }
    }
    (!rules.is_empty()).then_some(rules)
}

/// A node's sets' context-free rules as one class's text: each set's
/// [`declaration_rules`], in the order the sets were added, or `None` when
/// none has any. For one set it is that set's text, so its class name is
/// the one the set's descriptor carries.
#[must_use]
pub fn node_declaration_rules(sets: &[DeclarationSet]) -> Option<String> {
    let rules: String = sets.iter().filter_map(|set| declaration_rules(*set)).collect();
    (!rules.is_empty()).then_some(rules)
}

/// Whether `other` holds whenever `condition` does: each part `other` sets
/// is set the same way in `condition`, except a minimum width, which holds
/// under any larger one.
#[must_use]
pub fn implies(condition: &Condition, other: &Condition) -> bool {
    fn same<T: PartialEq>(a: Option<&T>, b: Option<&T>) -> bool {
        b.is_none() || a == b
    }
    same(condition.state.as_ref(), other.state.as_ref())
        && same(condition.scheme.as_ref(), other.scheme.as_ref())
        && same(condition.direction.as_ref(), other.direction.as_ref())
        && same(condition.reduced_motion.as_ref(), other.reduced_motion.as_ref())
        && same(condition.pointer.as_ref(), other.pointer.as_ref())
        && match (condition.min_width, other.min_width) {
            (_, None) => true,
            (Some(width), Some(needed)) => width >= needed,
            (None, Some(_)) => false,
        }
}

/// What a width or height declaration's value says, if it is a size.
#[must_use]
pub fn size_value(value: &StyleValue) -> Option<SizeValue> {
    match value {
        StyleValue::Keyword(Keyword::Auto) => Some(SizeValue::Auto),
        StyleValue::Keyword(Keyword::Fill) => Some(SizeValue::Fill),
        StyleValue::Length(_)
        | StyleValue::Computed(_)
        | StyleValue::Token(_)
        | StyleValue::Scaled(..) => Some(SizeValue::Length(value.to_string())),
        _ => None,
    }
}

/// A contextual size value: what a width or height declaration says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SizeValue {
    /// `auto`: the size the content asks for.
    Auto,
    /// Fill what the parent offers.
    Fill,
    /// A CSS length.
    Length(String),
}

/// A condition as the runtime reads it: its parts (the runtime's
/// `conditionCss` writes its media query and selector, as
/// [`condition_css`] does).
#[must_use]
pub fn condition_json(condition: &Condition) -> serde_json::Value {
    serde_json::json!({
        "state": condition.state.map(State::variant),
        "scheme": condition.scheme.map(|scheme| match scheme { Scheme::Dark => "dark", Scheme::Light => "light" }),
        "min": condition.min_width,
        "dir": condition.direction.map(|direction| match direction { Direction::Rtl => "rtl", Direction::Ltr => "ltr" }),
        "motion": condition.reduced_motion,
        "pointer": condition.pointer.map(|pointer| match pointer { Pointer::Fine => "fine", Pointer::Coarse => "coarse" }),
    })
}

/// What the browser's runtime needs to know about a declaration set to
/// style a node it renders itself: the set's class and rules (which do not
/// depend on the node), its tokens, and its contextual declarations (width,
/// height, maxima, self-alignment, display), with their conditions, from which the
/// runtime's `rn.nodeRules` computes the node's own class exactly as
/// `rustnative_web::css::node_rules` does.
#[must_use]
pub fn set_descriptor(set: DeclarationSet) -> serde_json::Value {
    let rules = declaration_rules(set);
    let class = rules.as_deref().map(|rules| class_name("d", rules));
    let tokens: BTreeSet<&str> = set
        .declarations()
        .iter()
        .filter_map(|declaration| declaration.declaration.value.token())
        .collect();
    // In the order they apply: the runtime folds them in this order.
    let contextual: Vec<serde_json::Value> = set
        .applied()
        .into_iter()
        .map(|(_, declaration)| declaration)
        .filter(|declaration| is_contextual(declaration.declaration.property))
        .map(|declaration| {
            let value = &declaration.declaration.value;
            let value = match (declaration.declaration.property, value) {
                (StyleProperty::Display, StyleValue::Keyword(Keyword::Hidden)) => {
                    serde_json::json!({ "t": "hidden" })
                }
                (StyleProperty::Display, StyleValue::Keyword(Keyword::Shown)) => {
                    serde_json::json!({ "t": "shown" })
                }
                (StyleProperty::AlignSelf, StyleValue::Keyword(keyword)) => serde_json::json!({
                    "t": match keyword {
                        Keyword::Start => "start",
                        Keyword::Center => "center",
                        Keyword::End => "end",
                        Keyword::Stretch => "stretch",
                        Keyword::Auto => "auto",
                        _ => "none",
                    }
                }),
                (
                    StyleProperty::Width
                    | StyleProperty::Height
                    | StyleProperty::MaxWidth
                    | StyleProperty::MaxHeight,
                    _,
                ) => match size_value(value) {
                    Some(SizeValue::Auto) => serde_json::json!({ "t": "auto" }),
                    Some(SizeValue::Fill) => serde_json::json!({ "t": "fill" }),
                    Some(SizeValue::Length(css)) => serde_json::json!({ "t": "len", "css": css }),
                    None => serde_json::json!({ "t": "none" }),
                },
                _ => serde_json::json!({ "t": "none" }),
            };
            serde_json::json!({
                "p": declaration.declaration.property.css_name(),
                "v": value,
                "c": condition_json(&declaration.condition),
            })
        })
        .collect();
    serde_json::json!({ "d": class, "rules": rules, "tokens": tokens, "ctx": contextual })
}
