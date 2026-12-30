//! Realizing resolved styles through GTK's own CSS engine.
//!
//! Every widget GTK draws is styled by CSS, so this backend realizes a
//! node's style the way a GTK application does: display-wide
//! `GtkCssProvider`s hold a rule per distinct style, named by a hash of
//! its content (`rn-s<hash>`), and a node's widget carries that class.
//! Colours, borders, radii, shadows, fonts, and the interaction states
//! (`:hover`, `:active`, `:focus-within`, `:disabled`) are CSS; GTK paints
//! them on the real widget. Nothing is owner-drawn (2.14's fourth rule),
//! and the capability table (`rustnative_style::LINUX`) answers every
//! property from this module.
//!
//! # What is applied
//!
//! A style is applied where it *differs* from the default theme's
//! resolution for the same kind and state. The default theme stands for
//! "the host's look", so an unstyled button is GTK's own button in the
//! desktop's own theme — light, dark, or high contrast — which is the
//! fidelity Milestone 41 measures against the host's first-party
//! applications. A property a component or a custom theme sets is realized
//! exactly.
//!
//! # What is kept
//!
//! A rule lives as long as something carries its class: a class is an
//! `Rc<str>` its widget's `HostObject` holds, and a rule nothing holds is
//! dropped when its provider is next rewritten. New rules go into a
//! provider of their own, merged with the ones before it once it is as
//! large, so a rule is parsed again O(log n) times, not once per rule
//! written after it, and there are at most O(log n) providers (L6-F32).
//!
//! # Text scale
//!
//! GTK already scales its own fonts by the desktop's text-scaling factor
//! (through `gtk-xft-dpi`). A font this module sets is given in `px`, which
//! GTK does not scale, multiplied by the environment's text scale — so an
//! explicit font follows the person's setting exactly once.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use rustnative_core::{
    Color, ControlState, EdgeInsets, Margin, NodeKind, ShadowLayer, StyleOverride, Theme,
    Typography, VisualStyle,
};
use rustnative_style::family::{FontFamily, first_family};

/// One rule, and the class that names it: dead once nothing but the sheet
/// holds the class.
struct Rule {
    class: Rc<str>,
    css: String,
}

/// Rules GTK parsed together.
struct Level {
    provider: gtk::CssProvider,
    rules: Vec<Rule>,
}

/// The display-wide style sheet and the classes already written into it.
pub(crate) struct StyleSheet {
    /// Every rule GTK has, in providers each larger than the next.
    levels: Vec<Level>,
    /// Rules written since the last [`Self::flush`].
    fresh: Vec<Rule>,
    /// Every rule's class, by the hash its name is made of.
    written: HashMap<u64, Weak<str>>,
    /// The theme nodes are resolved against ([`Self::set_theme`]).
    theme: Theme,
    /// The theme whose resolutions are "the host's look": the default
    /// theme, with the host's palette.
    baseline: Theme,
    text_scale: f32,
    /// The desktop's UI font family, which `system-ui` means here.
    system_family: String,
    /// Classes computed for a node's style, so a re-render of an unchanged
    /// node does not write its rule again.
    cache: HashMap<StyleKey, Option<Weak<str>>>,
}

/// Classes remembered before the cache starts over (a style made from data
/// would otherwise grow it without bound).
const CACHE_CAP: usize = 4096;

/// What a class depends on besides the sheet's theme, baseline, and scale.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StyleKey {
    kind: NodeKind,
    style: StyleOverride,
}

impl Hash for StyleKey {
    /// `StyleOverride` has no `Hash`: this reads the parts that vary, and
    /// two styles it cannot tell apart are told apart by `Eq`.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.kind.hash(state);
        let mut part = |style: &VisualStyle| {
            style.foreground_override().hash(state);
            style.background_override().hash(state);
            style.border_override().hash(state);
            style.border_radius_override().hash(state);
            if let Some(typography) = style.typography_override() {
                (&typography.family, typography.size, typography.weight).hash(state);
            }
            if let Some(EdgeInsets { top, end, bottom, start }) = style.padding_override() {
                (top, end, bottom, start).hash(state);
            }
        };
        part(self.style.properties());
        for of in [
            ControlState::Hovered,
            ControlState::Focused,
            ControlState::Pressed,
            ControlState::Disabled,
        ] {
            if let Some(style) = self.style.states().get(of) {
                part(style);
            }
        }
    }
}

impl std::fmt::Debug for StyleSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StyleSheet").field("rules", &self.rules()).finish_non_exhaustive()
    }
}

impl StyleSheet {
    /// An empty style sheet for the default display. Its providers are
    /// installed at application priority, so its rules win over the
    /// desktop's theme.
    pub(crate) fn install() -> Self {
        Self {
            levels: Vec::new(),
            fresh: Vec::new(),
            written: HashMap::new(),
            theme: Theme::default(),
            baseline: Theme::default(),
            text_scale: 1.0,
            system_family: system_font_family(),
            cache: HashMap::new(),
        }
    }

    /// Removes this style sheet from the display.
    pub(crate) fn uninstall(&self) {
        for level in &self.levels {
            remove_provider(&level.provider);
        }
    }

    /// How many rules it holds.
    pub(crate) fn rules(&self) -> usize {
        self.fresh.len() + self.levels.iter().map(|level| level.rules.len()).sum::<usize>()
    }

    /// Sets the theme nodes are resolved against: once per render, so a
    /// lookup does not compare themes.
    pub(crate) fn set_theme(&mut self, theme: &Theme) {
        if self.theme != *theme {
            self.theme = theme.clone();
            self.cache.clear();
        }
    }

    /// Sets the theme that stands for the host's look, and reads the
    /// desktop's font again.
    pub(crate) fn set_baseline(&mut self, baseline: Theme) {
        let system_family = system_font_family();
        if self.baseline != baseline || self.system_family != system_family {
            self.baseline = baseline;
            self.system_family = system_family;
            self.cache.clear();
        }
    }

    /// Sets the text scale explicit fonts are multiplied by. Returns
    /// whether it changed (every node must then be restyled).
    pub(crate) fn set_text_scale(&mut self, scale: f32) -> bool {
        if (self.text_scale - scale).abs() < f32::EPSILON {
            return false;
        }
        self.text_scale = scale;
        self.cache.clear();
        true
    }

    /// The class realizing `override_style` on a node of `kind`, writing
    /// its rule if it is new — or `None` when the node looks exactly as the
    /// host's own widget does. The rule lives while the class is held.
    pub(crate) fn class_for(
        &mut self,
        kind: NodeKind,
        override_style: &StyleOverride,
    ) -> Option<Rc<str>> {
        let key = StyleKey { kind, style: override_style.clone() };
        match self.cache.get(&key) {
            Some(None) => return None,
            Some(Some(class)) => {
                if let Some(class) = class.upgrade() {
                    return Some(class);
                }
            }
            None => {}
        }
        let class = self.compute(kind, override_style);
        if self.cache.len() >= CACHE_CAP {
            self.cache.clear();
        }
        self.cache.insert(key, class.as_ref().map(Rc::downgrade));
        class
    }

    fn compute(&mut self, kind: NodeKind, override_style: &StyleOverride) -> Option<Rc<str>> {
        let mut body = String::new();
        for (state, selector) in [
            (ControlState::Normal, ""),
            (ControlState::Hovered, ":hover"),
            (ControlState::Focused, ":focus-within"),
            (ControlState::Pressed, ":active"),
            (ControlState::Disabled, ":disabled"),
        ] {
            let resolved = self.theme.resolve(kind, state, override_style);
            let host = self.baseline.resolve(kind, state, &StyleOverride::default());
            let declarations = self.declarations(resolved.properties(), host.properties());
            if !declarations.is_empty() {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "formatting into a `String` cannot fail"
                )]
                let _ = writeln!(body, "{{SELF}}{selector} {{ {declarations} }}");
            }
        }
        // A leaf's own padding insets its content; CSS here has no logical
        // sides, so each direction gets its own rule.
        if let Some(padding) = self
            .theme
            .resolve(kind, ControlState::Normal, override_style)
            .properties()
            .padding_override()
        {
            // As the layout counts it, held at the largest length.
            let Margin { top, end, bottom, start } = padding.into();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(
                body,
                "{{SELF}}:dir(ltr) {{ padding: {top}px {end}px {bottom}px {start}px; }}"
            );
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(
                body,
                "{{SELF}}:dir(rtl) {{ padding: {top}px {start}px {bottom}px {end}px; }}"
            );
        }
        if body.is_empty() {
            return None;
        }
        Some(self.write("rn-s", &body))
    }

    /// The class of the rule `body` (`{SELF}` stands for the class),
    /// written unless a rule for it still lives.
    fn write(&mut self, prefix: &str, body: &str) -> Rc<str> {
        let hash = fnv64(body.as_bytes());
        if let Some(class) = self.written.get(&hash).and_then(Weak::upgrade) {
            return class;
        }
        let class: Rc<str> = format!("{prefix}{hash:016x}").into();
        self.written.insert(hash, Rc::downgrade(&class));
        self.fresh.push(Rule {
            class: Rc::clone(&class),
            css: body.replace("{SELF}", &format!(".{class}")),
        });
        class
    }

    /// The CSS declarations for the properties of `style` that differ from
    /// `host`.
    fn declarations(&self, style: &VisualStyle, host: &VisualStyle) -> String {
        let mut out = String::new();
        if let Some(color) = changed(style.foreground_override(), host.foreground_override()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "color: {}; ", css_color(color));
        }
        if let Some(color) = changed(style.background_override(), host.background_override()) {
            // Themes paint buttons with gradients; a background colour
            // replaces the whole background.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "background-color: {}; background-image: none; ", css_color(color));
        }
        if let Some(color) = changed(style.border_override(), host.border_override()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "border: 1px solid {}; ", css_color(color));
        }
        if let Some(radius) = changed(style.border_radius_override(), host.border_radius_override())
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "border-radius: {radius}px; ");
        }
        if let Some(layers) = changed(style.shadow_override(), host.shadow_override()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "box-shadow: {}; ", css_shadow(layers));
        }
        if let Some(typography) = changed(style.typography_override(), host.typography_override()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(out, "{}", self.css_font(typography));
        }
        out
    }

    /// A typography as CSS font declarations, in `px` × the text scale.
    pub(crate) fn css_font(&self, typography: &Typography) -> String {
        format!(
            "font-family: {}; font-size: {}px; font-weight: {}; ",
            css_family(&typography.family, &self.system_family),
            scaled_font_size(typography.size, self.text_scale),
            typography.weight.clamp(100, 900),
        )
    }

    /// The class realizing `typography` alone (for measuring text in the
    /// font a node will be drawn in), writing its rule if it is new — or
    /// `None` when it is the host's own font, which the widget keeps.
    pub(crate) fn font_class(&mut self, typography: &Typography) -> Option<Rc<str>> {
        if typography == self.baseline.typography() {
            return None;
        }
        let body = format!("{{SELF}} {{ {} }}", self.css_font(typography));
        Some(self.write("rn-f", &body))
    }

    /// Gives GTK the rules written since the last flush, in a provider of
    /// their own with every no larger one before it merged in and every
    /// dead rule left out. One `load` per render, not one per rule.
    pub(crate) fn flush(&mut self) {
        if self.fresh.is_empty() {
            return;
        }
        let mut rules = std::mem::take(&mut self.fresh);
        while self.levels.last().is_some_and(|level| level.rules.len() <= rules.len()) {
            if let Some(level) = self.levels.pop() {
                remove_provider(&level.provider);
                rules.extend(level.rules);
            }
        }
        rules.retain(|rule| Rc::strong_count(&rule.class) > 1);
        if !rules.is_empty() {
            let css: String = rules.iter().map(|rule| rule.css.as_str()).collect();
            let provider = gtk::CssProvider::new();
            load(&provider, &css);
            if let Some(display) = gtk::gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            self.levels.push(Level { provider, rules });
        }
        self.written.retain(|_, class| class.strong_count() > 0);
    }
}

fn remove_provider(provider: &gtk::CssProvider) {
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_remove_provider_for_display(&display, provider);
    }
}

#[allow(deprecated, reason = "`load_from_data` is the loader GTK 4.14 has in every minor version")]
pub(crate) fn load(provider: &gtk::CssProvider, css: &str) {
    provider.load_from_data(css);
}

/// Applies `class` (replacing any previous framework style class) to
/// `widget`.
pub(crate) fn apply_class(widget: &gtk::Widget, class: Option<&str>) {
    for existing in widget.css_classes() {
        let existing = existing.as_str();
        if (existing.starts_with("rn-s") || existing.starts_with("rn-f")) && Some(existing) != class
        {
            widget.remove_css_class(existing);
        }
    }
    if let Some(class) = class {
        if !widget.has_css_class(class) {
            widget.add_css_class(class);
        }
    }
}

fn changed<T: PartialEq>(value: Option<T>, host: Option<T>) -> Option<T> {
    match host {
        Some(host) if value.as_ref() == Some(&host) => None,
        _ => value,
    }
}

/// A font size in pixels at `scale`, rounded half away from zero (the unit
/// mapping's one rounding rule).
pub(crate) fn scaled_font_size(size: u16, scale: f32) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a font size times a text scale: small, positive, and rounded first"
    )]
    let pixels = (f32::from(size) * scale).round().max(1.0) as u32;
    pixels
}

/// A CSS colour, with alpha.
pub(crate) fn css_color(color: Color) -> String {
    if color.alpha == 255 {
        format!("rgb({},{},{})", color.red, color.green, color.blue)
    } else {
        format!(
            "rgba({},{},{},{:.3})",
            color.red,
            color.green,
            color.blue,
            f32::from(color.alpha) / 255.0
        )
    }
}

fn css_shadow(layers: &[ShadowLayer]) -> String {
    if layers.is_empty() {
        return "none".to_owned();
    }
    layers
        .iter()
        .map(|layer| {
            format!(
                "{}{}px {}px {}px {}px {}",
                if layer.inset { "inset " } else { "" },
                layer.x,
                layer.y,
                layer.blur,
                layer.spread,
                css_color(layer.color),
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A family list's first family, with the generic families resolved the
/// way this desktop resolves them. Only a generic family is mapped; a named
/// font is quoted, though fontconfig reads the names `serif`, `sans-serif`
/// and `monospace` as its generic aliases however they were written
/// (`docs/styling.md`).
fn css_family(family: &str, system: &str) -> String {
    match first_family(family) {
        None | Some(FontFamily::Generic("system-ui" | "ui-sans-serif")) => quoted(system),
        Some(FontFamily::Generic(
            generic @ ("sans-serif" | "serif" | "monospace" | "cursive" | "fantasy"),
        )) => generic.to_owned(),
        Some(FontFamily::Generic("ui-serif")) => "serif".to_owned(),
        Some(FontFamily::Generic("ui-monospace")) => "monospace".to_owned(),
        Some(FontFamily::Generic(other)) => quoted(other),
        Some(FontFamily::Named(name)) => quoted(&name),
    }
}

/// `name` as a CSS string. A quote, a backslash, or a control character (a
/// newline ends a CSS string, and what follows it is read as rules for the
/// whole display) is in no font's name, and is left out.
fn quoted(name: &str) -> String {
    let name: String =
        name.chars().filter(|c| !matches!(c, '"' | '\\') && !c.is_control()).collect();
    format!("\"{name}\"")
}

/// The family of the desktop's UI font (`gtk-font-name`, "Cantarell 11" →
/// "Cantarell"), or `sans-serif` when GTK has none.
fn system_font_family() -> String {
    gtk::Settings::default()
        .and_then(|settings| settings.gtk_font_name())
        .map(|name| gtk::pango::FontDescription::from_string(&name))
        .and_then(|description| description.family().map(|family| family.to_string()))
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| "sans-serif".to_owned())
}

/// FNV-1a, 64 bits: a stable name for a rule's content.
pub(crate) fn fnv64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use rustnative_core::ComponentStyle;

    use super::*;

    #[test]
    fn families_resolve_through_the_desktop() {
        assert_eq!(css_family("system-ui", "Cantarell"), "\"Cantarell\"");
        assert_eq!(css_family("'Fira Sans', sans-serif", "X"), "\"Fira Sans\"");
        assert_eq!(css_family("monospace", "X"), "monospace");
        // One family parser (U31 fix round 4).
        assert_eq!(css_family(r#""A, B", serif"#, "X"), "\"A, B\"");
        assert_eq!(css_family("ui-monospace", "X"), "monospace");
    }

    // L6-F32
    #[test]
    fn a_family_name_cannot_end_its_string_and_add_a_rule() {
        let css = css_family("Evil\n} * { color: red } .x { font-family: \"y", "X");
        assert_eq!(css.matches('"').count(), 2, "{css}");
        assert!(!css.contains(char::is_control), "{css}");
        assert_eq!(css_family("A\u{c}B\\", "X"), "\"AB\"");
    }

    // L6-F32: what no node wears any more is forgotten, and what one still
    // wears is not.
    #[test]
    fn a_style_made_from_data_does_not_grow_the_sheet() {
        crate::gtk::testing::on_gtk(|| {
            let mut sheet = StyleSheet::install();
            let style = |n: u8, m: u8| {
                StyleOverride::new(VisualStyle::new().background(Color::rgb(n, m, 7)))
            };
            let worn = sheet.class_for(NodeKind::Label, &style(255, 255)).expect("a class");
            sheet.flush();
            for n in 0..20 {
                for m in 0..50 {
                    let class = sheet.class_for(NodeKind::Label, &style(n, m)).expect("a class");
                    sheet.flush();
                    drop(class);
                }
            }
            assert!(sheet.rules() < 40, "{} rules for one style in use", sheet.rules());
            assert!(sheet.levels.len() < 12, "{} providers", sheet.levels.len());
            let css: String = sheet
                .levels
                .iter()
                .flat_map(|level| &level.rules)
                .map(|r| r.css.as_str())
                .collect();
            assert!(css.contains(&*worn), "the style in use kept its rule");
            assert_eq!(sheet.class_for(NodeKind::Label, &style(255, 255)), Some(worn));
            // A dropped style that comes back is written again.
            let back = sheet.class_for(NodeKind::Label, &style(0, 0)).expect("a class");
            sheet.flush();
            let written =
                sheet.levels.iter().flat_map(|level| &level.rules).any(|r| r.class == back);
            assert!(written, "a style that came back has a rule");
            sheet.uninstall();
        });
    }

    // L6-F37: `Eq` tells apart what `Hash` does not read.
    #[test]
    fn styles_that_differ_get_different_classes() {
        crate::gtk::testing::on_gtk(|| {
            let mut sheet = StyleSheet::install();
            let px = rustnative_style::Fixed::from_int;
            let shadow = |blur| {
                let layer = ShadowLayer {
                    x: px(0),
                    y: px(1),
                    blur: px(blur),
                    spread: px(0),
                    color: Color::rgb(0, 0, 0),
                    inset: false,
                };
                StyleOverride::new(VisualStyle::new().shadow(vec![layer]))
            };
            let one = sheet.class_for(NodeKind::Label, &shadow(1));
            assert!(one.is_some());
            assert_ne!(one, sheet.class_for(NodeKind::Label, &shadow(2)));
            assert_eq!(one, sheet.class_for(NodeKind::Label, &shadow(1)));
        });
    }

    // L6-F37: the theme is no part of a key, so what a key stood for goes
    // with the theme it was resolved against.
    #[test]
    fn one_style_under_two_themes_has_two_classes() {
        crate::gtk::testing::on_gtk(|| {
            let mut sheet = StyleSheet::install();
            let style = StyleOverride::new(VisualStyle::new().border_radius(3));
            let mut under = |theme: &Theme| {
                sheet.set_theme(theme);
                sheet.class_for(NodeKind::Button, &style).expect("a class")
            };
            let plain = Theme::default();
            let red = VisualStyle::new().background(Color::rgb(200, 0, 0));
            let red = plain
                .clone()
                .with_button(ComponentStyle { normal: red, ..ComponentStyle::default() });
            let (first, second) = (under(&plain), under(&red));
            assert_ne!(first, second, "a button of the second theme is red");
            assert_eq!(under(&plain), first, "and back");
            assert_eq!(sheet.cache.len(), 1, "one key, whatever the theme");
        });
    }

    #[test]
    fn fonts_scale_once_and_round_half_away_from_zero() {
        assert_eq!(scaled_font_size(14, 1.0), 14);
        assert_eq!(scaled_font_size(14, 1.25), 18); // 17.5 rounds up
        assert_eq!(scaled_font_size(10, 0.05), 1);
    }

    #[test]
    fn colours_keep_their_alpha() {
        assert_eq!(css_color(Color::rgb(1, 2, 3)), "rgb(1,2,3)");
        assert_eq!(css_color(Color::rgba(1, 2, 3, 0)), "rgba(1,2,3,0.000)");
    }
}
