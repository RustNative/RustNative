//! Folds a node's declarations into its typed properties (`PLAN.md` 2.14):
//! tokens through the theme's table, conditions against the environment,
//! lengths to logical pixels by the one rounding rule.
//!
//! Resolution runs on every render's output and again whenever the theme
//! or the environment changes — always from the component's unresolved
//! output, so it is a pure function of (declarations, theme, environment)
//! and a condition that stops holding simply stops contributing. Its
//! output is ordinary typed properties, diffed like any other, which is
//! why a scheme or token switch reaches the native objects that already
//! exist rather than new ones.

use rustnative_style::family::{self, FontFamily};
use rustnative_style::{ConditionEnv, Keyword, State, StyleProperty, StyleValue, ValueKind};

use super::Node;
use crate::geometry::{Alignment, Constraints, EdgeInsets, Margin, Overflow, SizeMode};
use crate::input::Scalar;
use crate::style::{ControlState, Theme, Typography, VisualStyle};

/// What a node's declarations are resolved against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ResolveEnv {
    /// What the conditions read.
    pub(crate) condition: ConditionEnv,
    /// One `rem` in logical pixels: 16 × the text scale.
    pub(crate) rem_px: f64,
}

/// Resolves `node`'s own declarations in place (its children are the
/// caller's: the runtime resolves each component's output alone, see
/// `ComponentTree::resolved_output`).
pub(crate) fn resolve_node(node: &mut Node, theme: &Theme, env: &ResolveEnv) {
    crate::perf::visit(1);
    if !node.declarations().is_empty() {
        apply(node, theme, env);
    }
}

const fn control_state(state: State) -> ControlState {
    match state {
        State::Hover => ControlState::Hovered,
        // Keyboard focus is focus on hosts that do not tell the two apart.
        State::Focus | State::FocusVisible => ControlState::Focused,
        State::Active => ControlState::Pressed,
        State::Disabled => ControlState::Disabled,
    }
}

fn apply(node: &mut Node, theme: &Theme, env: &ResolveEnv) -> bool {
    let sets = node.declarations().to_vec();
    let mut reads = false;
    for set in sets {
        // In the order every backend applies them (`L1-F1`): a later one
        // wins where both hold, whichever order they were written in.
        for (_, declaration) in set.applied() {
            reads |= declaration.condition.reads_environment();
            if !declaration.condition.holds_in(&env.condition) {
                continue;
            }
            // A token the current theme does not define contributes
            // nothing: the node keeps what it would have without the
            // declaration (the build already checked the name against the
            // theme it was compiled with).
            let property = declaration.declaration.property;
            let Some(value) = used(theme, property, &declaration.declaration.value) else {
                continue;
            };
            match declaration.condition.state.map(control_state) {
                Some(state) => {
                    let em = em_px(node.visual_style(), theme);
                    if let Some(style) = node.state_styles_mut().get_or_insert(state) {
                        apply_visual(style, property, &value, theme, env.rem_px, em);
                    }
                }
                None => apply_normal(node, property, &value, theme, env.rem_px),
            }
        }
    }
    reads
}

fn em_px(style: &VisualStyle, theme: &Theme) -> f64 {
    f64::from(
        style.typography_override().map_or(theme.typography().size, |typography| typography.size),
    )
}

/// What a declaration of `property` as `value` comes to under `theme`, or
/// `None` where it is ignored: a token the theme does not define or defines
/// as something else, and a negative length. Only a margin can be negative:
/// for every other property it is invalid CSS, so its declaration is
/// ignored, as a browser ignores it (L0-F4, L4-F9), also one that would
/// round to 0; a `calc()` that came to one is 0. The inspector explains a
/// style by this too, so it cannot show another value than the node has.
pub(crate) fn used(
    theme: &Theme,
    property: StyleProperty,
    value: &StyleValue,
) -> Option<StyleValue> {
    let value = theme.tokens().resolve_for(property, value)?;
    let length = match &value {
        StyleValue::Length(length) => property.is_signed() || !length.is_negative(),
        StyleValue::Number(number) => number.milli() == 0,
        _ => false,
    };
    let is_taken = match property.kind() {
        ValueKind::Color => matches!(value, StyleValue::Color(_)),
        ValueKind::Length => length,
        ValueKind::Size => {
            length || matches!(value, StyleValue::Keyword(Keyword::Auto | Keyword::Fill))
        }
        ValueKind::Weight | ValueKind::Ratio => matches!(value, StyleValue::Number(_)),
        ValueKind::Family => matches!(value, StyleValue::Family(_)),
        ValueKind::Shadow => matches!(value, StyleValue::Shadow(_)),
        ValueKind::Alignment
        | ValueKind::SelfAlignment
        | ValueKind::Overflow
        | ValueKind::Display => matches!(value, StyleValue::Keyword(_)),
    };
    is_taken.then_some(value)
}

/// `value`, one that is [`used`], in logical pixels.
fn px(value: &StyleValue, rem_px: f64, em_px: f64) -> Option<i32> {
    match value {
        StyleValue::Length(length) => Some(length.to_px(rem_px, em_px)),
        StyleValue::Number(number) if number.milli() == 0 => Some(0),
        _ => None,
    }
}

fn clamp_u16(value: i32) -> u16 {
    u16::try_from(value.clamp(0, i32::from(u16::MAX))).unwrap_or(u16::MAX)
}

/// The first family of a CSS family list, as a one-family list, read by
/// the one family parser (`rustnative_style::family`, U31 fix round 4) — so
/// a quoted name keeps its commas and an escape is decoded — with the
/// generic families named the way the backends look them up. A named font
/// stays quoted (`"A, B"`, `"serif"`), so the backends, which read a
/// typography's family with the same parser, see the whole name and look
/// it up literally (`docs/styling.md`, Migration notes, names the two
/// platform APIs that cannot).
fn first_family(list: &str) -> String {
    match family::first_family(list) {
        Some(FontFamily::Generic(generic)) => match generic {
            "ui-sans-serif" | "system-ui" | "sans-serif" => "system-ui",
            "ui-serif" | "serif" => "serif",
            "ui-monospace" | "monospace" => "monospace",
            other => other,
        }
        .to_owned(),
        Some(FontFamily::Named(name)) if name.eq_ignore_ascii_case("-apple-system") => {
            "system-ui".to_owned()
        }
        Some(named @ FontFamily::Named(_)) => named.css(),
        None => "system-ui".to_owned(),
    }
}

fn apply_visual(
    style: &mut VisualStyle,
    property: StyleProperty,
    value: &StyleValue,
    theme: &Theme,
    rem_px: f64,
    em_px: f64,
) {
    let current = std::mem::take(style);
    let typography =
        || current.typography_override().cloned().unwrap_or_else(|| theme.typography().clone());
    *style = match (property, value) {
        (StyleProperty::Foreground, StyleValue::Color(color)) => current.foreground(*color),
        (StyleProperty::Background, StyleValue::Color(color)) => current.background(*color),
        (StyleProperty::BorderColor, StyleValue::Color(color)) => current.border(*color),
        (StyleProperty::BorderRadius, _) => match px(value, rem_px, em_px) {
            Some(radius) => current.border_radius(clamp_u16(radius)),
            None => current,
        },
        // A font size is specified at the default text size: the backend
        // scales every font — declared or themed — by the person's text
        // scale, so scaling it here too would scale it twice.
        (StyleProperty::FontSize, _) => match px(value, 16.0, em_px) {
            Some(size) => {
                let typography = Typography { size: clamp_u16(size), ..typography() };
                current.typography(typography)
            }
            None => current,
        },
        (StyleProperty::FontWeight, StyleValue::Number(weight)) => {
            let weight = clamp_u16(weight.milli() / 1_000);
            let typography = Typography { weight, ..typography() };
            current.typography(typography)
        }
        (StyleProperty::FontFamily, StyleValue::Family(family)) => {
            let typography = Typography { family: first_family(family), ..typography() };
            current.typography(typography)
        }
        (StyleProperty::Shadow, StyleValue::Shadow(layers)) => current.shadow(layers.to_vec()),
        _ => current,
    };
}

fn pad(padding: &mut EdgeInsets, property: StyleProperty, value: u32) {
    match property {
        StyleProperty::PaddingTop => padding.top = value,
        StyleProperty::PaddingEnd => padding.end = value,
        StyleProperty::PaddingBottom => padding.bottom = value,
        StyleProperty::PaddingStart => padding.start = value,
        _ => {}
    }
}

fn space(margin: &mut Margin, property: StyleProperty, value: i32) {
    match property {
        StyleProperty::MarginTop => margin.top = value,
        StyleProperty::MarginEnd => margin.end = value,
        StyleProperty::MarginBottom => margin.bottom = value,
        StyleProperty::MarginStart => margin.start = value,
        _ => {}
    }
}

const fn alignment(keyword: Keyword) -> Option<Alignment> {
    match keyword {
        Keyword::Start => Some(Alignment::Start),
        Keyword::Center => Some(Alignment::Center),
        Keyword::End => Some(Alignment::End),
        Keyword::Stretch => Some(Alignment::Stretch),
        _ => None,
    }
}

fn size(value: &StyleValue, length: Option<i32>) -> Option<SizeMode> {
    match value {
        StyleValue::Keyword(Keyword::Auto) => Some(SizeMode::Auto),
        StyleValue::Keyword(Keyword::Fill) => Some(SizeMode::Fill),
        _ => length.and_then(|px| u32::try_from(px).ok()).map(SizeMode::Fixed),
    }
}

fn apply_normal(
    node: &mut Node,
    property: StyleProperty,
    value: &StyleValue,
    theme: &Theme,
    rem_px: f64,
) {
    let em = em_px(node.visual_style(), theme);
    if property.is_visual() {
        apply_visual(node.visual_style_mut(), property, value, theme, rem_px, em);
        return;
    }
    let length = px(value, rem_px, em);
    match property {
        StyleProperty::PaddingTop
        | StyleProperty::PaddingEnd
        | StyleProperty::PaddingBottom
        | StyleProperty::PaddingStart => {
            // A negative one is no declaration, as in a browser.
            let Some(length) = length.and_then(|px| u32::try_from(px).ok()) else { return };
            if matches!(node, Node::Column(_) | Node::Row(_)) {
                node.with_container_fields(|padding, _, _, _| pad(padding, property, length));
            } else {
                // A leaf's padding is its visual style's (the host's own
                // content inset, when it has one).
                let style = node.visual_style_mut();
                let mut padding = style.padding_override().unwrap_or_default();
                pad(&mut padding, property, length);
                *style = std::mem::take(style).padding(padding);
            }
        }
        StyleProperty::MarginTop
        | StyleProperty::MarginEnd
        | StyleProperty::MarginBottom
        | StyleProperty::MarginStart => {
            if let Some(length) = length {
                space(&mut node.layout_mut().margin, property, length);
            }
        }
        StyleProperty::Width | StyleProperty::Height => {
            if let Some(mode) = size(value, length) {
                let layout = node.layout_mut();
                if property == StyleProperty::Width {
                    layout.width = mode;
                } else {
                    layout.height = mode;
                }
            }
        }
        StyleProperty::MinWidth
        | StyleProperty::MinHeight
        | StyleProperty::MaxWidth
        | StyleProperty::MaxHeight => {
            if let Some(length) = length.and_then(|px| u32::try_from(px).ok()) {
                let layout = node.layout_mut();
                let constraints: Constraints = layout.constraints;
                layout.constraints = match property {
                    StyleProperty::MinWidth => constraints.with_min_width(length),
                    StyleProperty::MinHeight => constraints.with_min_height(length),
                    StyleProperty::MaxWidth => constraints.with_max_width(length),
                    _ => constraints.with_max_height(length),
                };
            }
        }
        StyleProperty::Gap => {
            if let Some(length) = length.and_then(|px| u32::try_from(px).ok()) {
                node.with_container_fields(|_, gap, _, _| *gap = length);
            }
        }
        StyleProperty::AlignItems => {
            if let StyleValue::Keyword(keyword) = value {
                if let Some(alignment) = alignment(*keyword) {
                    node.with_container_fields(|_, _, align_items, _| *align_items = alignment);
                }
            }
        }
        StyleProperty::AlignSelf => {
            if let StyleValue::Keyword(keyword) = value {
                node.layout_mut().align_self = alignment(*keyword);
            }
        }
        StyleProperty::Overflow => {
            let overflow = match value {
                StyleValue::Keyword(Keyword::Visible) => Overflow::Visible,
                StyleValue::Keyword(Keyword::Clip) => Overflow::Clip,
                StyleValue::Keyword(Keyword::Scroll) => Overflow::Scroll,
                _ => return,
            };
            node.with_container_fields(|_, _, _, target| *target = overflow);
        }
        StyleProperty::Opacity => {
            if let StyleValue::Number(ratio) = value {
                let milli = u16::try_from(ratio.milli().clamp(0, 1_000)).unwrap_or(1_000);
                *node.opacity_mut() = Scalar::new(f32::from(milli) / 1_000.0);
            }
        }
        StyleProperty::Display => match value {
            StyleValue::Keyword(Keyword::Hidden) => *node.hidden_mut() = true,
            StyleValue::Keyword(Keyword::Shown) => *node.hidden_mut() = false,
            _ => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::decl::{Fixed, Length};

    fn default_px(length: Length) -> i32 {
        length.to_px(16.0, 16.0)
    }

    #[test]
    fn families_pick_the_first_and_name_the_generics() {
        assert_eq!(first_family("ui-sans-serif, system-ui, sans-serif"), "system-ui");
        assert_eq!(first_family("'Inter', sans-serif"), "\"Inter\"");
        assert_eq!(first_family("ui-monospace, Consolas"), "monospace");
    }

    #[test]
    fn a_rem_follows_the_text_scale_and_rounds_half_away_from_zero() {
        assert_eq!(default_px(Length::Rem(Fixed::from_milli(1_500))), 24);
        assert_eq!(Length::Rem(Fixed::ONE).to_px(16.0 * 1.5, 16.0), 24);
        assert_eq!(Length::Px(Fixed::from_milli(2_500)).to_px(16.0, 16.0), 3);
    }
}
