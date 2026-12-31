//! The component library (`PLAN.md` Milestone 48): what applications are
//! built from, above the native primitives.
//!
//! - [`behaviour`]: the headless behaviour layer — focus, keyboard, and
//!   selection for lists, tabs, menus, trees, grids, comboboxes, and date
//!   entry, independent of appearance (`C19`);
//! - [`widgets`]: the composite components, each a component usable as a
//!   builder call and as a markup element, bound to its parent through
//!   stores and commands;
//! - [`chart`]: line, area, bar, scatter, and pie charts on the draw-list
//!   path, each with an accessible data table;
//! - [`idioms`]: the per-host idiom table (`C23`) and the text components
//!   show themselves ([`Strings`]), which an application translates;
//! - the role tokens every style is written against, and
//!   [`with_roles`] to supply them.
//!
//! The guide is `docs/components.md`; the tokens are `docs/tokens.md`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod behaviour;
pub mod chart;
pub mod idioms;
mod keyboard;
pub mod widgets;

pub use chart::{Chart, ChartKind, ChartProps, Series};
pub use idioms::{IDIOMS, Idioms, STRINGS, Strings};
pub use widgets::*;

use rustnative_core::{Color, StyleValue, TokenTable};

/// The library's role tokens with their default values
/// (`components.css`), as a theme.
#[must_use]
pub fn role_theme() -> rustnative_core::Theme {
    include!(concat!(env!("OUT_DIR"), "/app_theme.rs"))
}

/// The names of the role tokens the library's styles use.
pub const ROLES: [&str; 8] = [
    "color-accent",
    "color-on-accent",
    "color-danger",
    "color-on-danger",
    "color-surface",
    "color-on-surface",
    "color-muted",
    "color-border",
];

/// The fills, each with the text that is drawn on it.
const PAIRS: [(&str, &str); 3] = [
    ("color-accent", "color-on-accent"),
    ("color-danger", "color-on-danger"),
    ("color-surface", "color-on-surface"),
];

/// `theme` with every role token it does not define added at its default
/// value — so an application's own token set wins where it says something,
/// and the library still resolves everywhere else. The default accent,
/// surface, text, border, and muted roles follow the host's colors
/// (`docs/tokens.md`); danger is a brand value.
///
/// A fill and its text stay together: where the application defines one of
/// the two and does not have it follow the host, the other does not follow
/// the host either. It has its default color, or black or white where that
/// cannot be read beside the application's.
#[must_use]
pub fn with_roles(theme: rustnative_core::Theme) -> rustnative_core::Theme {
    let defaults = role_theme();
    let fixed = |role: &str| {
        theme.tokens().get(role).is_some()
            && !theme.host_roles().iter().any(|(name, _)| name.as_ref() == role)
    };
    let mut tokens = theme.tokens().clone();
    let (mut following, mut kept) = (Vec::new(), Vec::new());
    for role in ROLES {
        if theme.tokens().get(role).is_some() {
            continue;
        }
        let Some(value) = defaults.tokens().get(role) else { continue };
        // Muted text is drawn on the surface as well, and is not its pair.
        let beside = PAIRS
            .iter()
            .find_map(|(fill, text)| match role {
                _ if role == *fill => Some(*text),
                _ if role == *text => Some(*fill),
                _ => None,
            })
            .or_else(|| (role == "color-muted").then_some("color-surface"));
        if let Some(beside) = beside.filter(|beside| fixed(beside) || kept.contains(beside)) {
            let own = color(&tokens, value);
            let beside = tokens.get(beside).and_then(|value| color(&tokens, value));
            let read = own.zip(beside).map(|(own, beside)| readable(own, beside));
            tokens.insert(role, read.map_or_else(|| value.clone(), StyleValue::Color));
            kept.push(role);
        } else {
            tokens.insert(role, value.clone());
            following.push(role);
        }
    }
    // A default role that follows the host keeps following it.
    let mut theme = theme.with_tokens(tokens);
    for (name, host) in defaults.host_roles() {
        if following.contains(&name.as_ref()) {
            theme = theme.with_host_role(name.clone(), *host);
        }
    }
    theme
}

/// The color `value` comes to, through the tokens it names.
fn color(tokens: &TokenTable, value: &StyleValue) -> Option<Color> {
    let mut value = value;
    // As many steps as a theme needs, and an end where two name each other.
    for _ in 0..8 {
        match value {
            StyleValue::Color(color) => return Some(*color),
            StyleValue::Token(name) => value = tokens.get(name)?,
            _ => return None,
        }
    }
    None
}

/// `color`, or, where it cannot be read beside `other` (WCAG's 4.5 to 1),
/// black or white, one of which can.
fn readable(color: Color, other: Color) -> Color {
    let (a, b) = (chart::luminance(color), chart::luminance(other));
    if (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5 {
        color
    } else if b > 0.179 {
        Color::rgb(0, 0, 0)
    } else {
        Color::rgb(255, 255, 255)
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::{Color, HostPalette, StyleValue, Theme};

    use super::with_roles;

    // An accent of the application's kept the host's `on-accent`: white text on
    // yellow where the host's own accent is dark.
    #[test]
    fn a_fill_and_its_text_follow_the_host_together_or_not_at_all() {
        let yellow = Color::rgb(0xff, 0xd6, 0x00);
        let (black, white) = (Color::rgb(0, 0, 0), Color::rgb(255, 255, 255));
        let host = HostPalette {
            accent: Color::rgb(0x10, 0x20, 0x90),
            on_accent: white,
            surface: Color::rgb(0x20, 0x20, 0x20),
            on_surface: white,
            muted: Color::rgb(0xc5, 0xc5, 0xc5),
            ..HostPalette::default()
        };
        let shown = |given: &[(&'static str, StyleValue)], role: &str| {
            let theme = given.iter().fold(Theme::default(), |theme, (name, value)| {
                theme.with_token(*name, value.clone())
            });
            with_roles(theme).with_host_palette(&host).tokens().get(role).cloned()
        };
        let is = StyleValue::Color;
        assert_eq!(shown(&[], "color-on-accent"), Some(is(white)), "the host's, both");
        let brand = [("color-accent", is(yellow))];
        assert_eq!(shown(&brand, "color-accent"), Some(is(yellow)));
        assert_eq!(shown(&brand, "color-on-accent"), Some(is(black)), "white cannot be read");
        // By a name, as a token set writes it.
        let named = [
            ("color-brand", is(Color::rgb(0x80, 0, 0))),
            ("color-accent", StyleValue::Token("color-brand".into())),
        ];
        assert_eq!(shown(&named, "color-on-accent"), Some(is(white)));
        // The text alone: its fill is the library's own, not the host's.
        let text = [("color-on-surface", is(black))];
        assert_eq!(shown(&text, "color-surface"), Some(is(white)));
        assert_eq!(shown(&text, "color-muted"), Some(is(Color::rgb(0x61, 0x61, 0x61))));
        // The library's gray on a white surface, not the dark host's light one.
        let surface = [("color-surface", is(white))];
        assert_eq!(shown(&surface, "color-muted"), Some(is(Color::rgb(0x61, 0x61, 0x61))));
        assert_eq!(shown(&surface, "color-on-surface"), Some(is(Color::rgb(0x1b, 0x1b, 0x1b))));
    }

    #[test]
    fn a_fill_that_follows_the_host_keeps_its_text_following() {
        use rustnative_core::HostRole;
        let theme = Theme::default()
            .with_token("color-accent", StyleValue::Color(Color::rgb(0, 0, 0)))
            .with_host_role("color-accent", HostRole::Accent);
        let text = with_roles(theme).host_roles().iter().any(|(name, _)| name == "color-on-accent");
        assert!(text);
    }
}
