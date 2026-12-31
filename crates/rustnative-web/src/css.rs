//! The layout and style mapping (`PLAN.md` Web milestone C): what the
//! framework computes in Rust, what it hands to the browser's CSS, and the
//! stylesheet that carries it. `docs/web/layout-mapping.md` is the prose
//! form of this module, with every approximation named.
//!
//! # One layout engine per subtree
//!
//! The browser owns layout on this backend: the core's layout engine does
//! not run, and nothing here positions a node in pixels. What the core
//! owns instead is the *meaning* of each layout property, and this module
//! states that meaning in CSS so the browser's flexbox and grid compute
//! what the core's engine would. There are never two engines deciding the
//! same subtree.
//!
//! # Classes, not attributes
//!
//! A strict content security policy refuses `style` attributes, so every
//! style a node needs is a class whose rule is in the page's stylesheet
//! (or, for a node the runtime renders in the browser, inserted through the
//! CSS object model, which the policy allows). A class is named by the hash
//! of its rule ([`crate::hash`]), so equal rules share one class and the
//! runtime names a node's class exactly as the server did.
//!
//! In cascade order — a later layer wins:
//!
//! | Layer | Class | From |
//! |---|---|---|
//! | base | `rn-*` | fixed resets and each kind's display |
//! | theme | `rn-label` … | the theme's per-kind defaults |
//! | layout | `l…` | the node's typed layout, in its parent's context |
//! | visual | `v…` | the node's typed visual override |
//! | declarations | `d…` | the node's typed state styles, then its `classes!`/`styles!` sets, conditions as media queries and pseudo-classes |
//! | node | `n…` | a set's width, height, self-alignment, and display, which depend on the parent |

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rustnative_core::style::decl::{ConditionalDeclaration, Keyword, StyleValue};
use rustnative_core::{
    Alignment, ColumnStyle, ComponentStyle, Cursor, DeclarationSet, EdgeInsets, GridStyle,
    LayoutStyle, Margin, Overflow, RowStyle, SizeMode, StateStyles, StyleProperty, Theme, Track,
    Typography, VisualStyle,
};

use crate::hash::class_name;
use rustnative_style::web::{
    SizeValue, condition_css, conjunctions, custom_property, overflow_css, size_value, wrap,
};
pub use rustnative_style::web::{
    condition_json, declaration_rules, implies, is_contextual, node_declaration_rules,
    set_descriptor,
};

/// How a node's parent lays it out: which axis is the main one, and the
/// alignment the parent gives children that do not choose their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Flow {
    /// A column: height is the main axis.
    Column(Alignment),
    /// A row: width is the main axis.
    Row(Alignment),
    /// A grid with this many columns: the node fills its cell.
    ///
    /// Migration (2026-12): it had no number. Give the length of the grid's
    /// `columns`, by which a placement past them is brought into the grid.
    Grid(usize),
    /// The page's root: it fills the viewport.
    Root,
}

impl Flow {
    /// The runtime's form (`{t: "column", a}`, `{t: "grid", columns}`, …), which an
    /// island's page data carries so the browser lays its root out the same
    /// way.
    #[must_use]
    pub fn to_json(self) -> serde_json::Value {
        let align = |a: Alignment| serde_json::to_value(a).unwrap_or_default();
        match self {
            Self::Column(a) => serde_json::json!({ "t": "column", "a": align(a) }),
            Self::Row(a) => serde_json::json!({ "t": "row", "a": align(a) }),
            Self::Grid(columns) => serde_json::json!({ "t": "grid", "columns": columns }),
            Self::Root => serde_json::json!({ "t": "root" }),
        }
    }

    /// [`Self::to_json`]'s inverse; anything else is the root.
    #[must_use]
    pub fn from_json(value: &serde_json::Value) -> Self {
        let align = || {
            value.get("a").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default()
        };
        let columns = || {
            let columns = value.get("columns").and_then(serde_json::Value::as_u64);
            columns.and_then(|columns| usize::try_from(columns).ok())
        };
        match value.get("t").and_then(serde_json::Value::as_str) {
            Some("column") => Self::Column(align()),
            Some("row") => Self::Row(align()),
            // A page from before a deploy does not say how many.
            Some("grid") => Self::Grid(columns().unwrap_or(usize::MAX)),
            _ => Self::Root,
        }
    }
}

/// A container's own layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Container<'a> {
    /// Not a container.
    None,
    /// A column or a row.
    Linear {
        /// Padding, gap, alignment, overflow.
        padding: EdgeInsets,
        /// Gap between children.
        gap: u32,
        /// Cross-axis alignment of children.
        align_items: Alignment,
        /// Overflow.
        overflow: Overflow,
    },
    /// A grid.
    Grid(&'a GridStyle),
}

impl Container<'_> {
    /// A column's or row's style as a container.
    #[must_use]
    pub const fn column(style: ColumnStyle) -> Self {
        Self::Linear {
            padding: style.padding,
            gap: style.gap,
            align_items: style.align_items,
            overflow: style.overflow,
        }
    }

    /// A row's style as a container.
    #[must_use]
    pub const fn row(style: RowStyle) -> Self {
        Self::Linear {
            padding: style.padding,
            gap: style.gap,
            align_items: style.align_items,
            overflow: style.overflow,
        }
    }
}

const fn align_css(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Start => "flex-start",
        Alignment::Center => "center",
        Alignment::End => "flex-end",
        Alignment::Stretch => "stretch",
    }
}

fn insets(out: &mut String, property: &str, insets: impl Into<Margin>) {
    let insets = insets.into();
    if insets != Margin::all(0) {
        let _ = write!(
            out,
            "{property}-block:{}px {}px;{property}-inline:{}px {}px;",
            insets.top, insets.bottom, insets.start, insets.end
        );
    }
}

/// A node's sizes and its own maxima, typed or as its declarations leave them
/// under one condition.
struct Sizes {
    width: SizeValue,
    height: SizeValue,
    max_width: Option<String>,
    max_height: Option<String>,
}

impl Sizes {
    fn of(layout: &LayoutStyle) -> Self {
        let max = |max: Option<i32>| max.map(|max| format!("{max}px"));
        Self {
            width: size_mode_value(layout.width),
            height: size_mode_value(layout.height),
            max_width: max(layout.constraints.max_width()),
            max_height: max(layout.constraints.max_height()),
        }
    }
}

/// A node's sizes in `flow`: its flex factors, width, height, maxima, and
/// own alignment. The one place that says them, for a typed layout and for
/// each condition of its declarations (`conditional`, which also has to take
/// back a size that another rule gave). `rn.js` has the same as `sizeCss`.
///
/// Along its parent's main axis a child of its natural size gives way in a
/// row too narrow for it, or a column too low, as [`BASE_CSS`] says of its kind (`--rn-give`).
/// Across it, it is cut at what the parent offers it (`--rn-all-width`,
/// `--rn-all-height`), margins and all. That takes `max-width`, so the
/// node's own maximum goes into the size; where there is no size to hold
/// it, it stands beside the parent's whole width.
fn size_css(flow: Flow, sizes: &Sizes, own: Option<Alignment>, conditional: bool) -> String {
    let mut out = String::new();
    let auto =
        |property: &str| if conditional { format!("{property}:auto;") } else { String::new() };
    let main = |out: &mut String, property: &str, size: &SizeValue, max: Option<&String>| {
        let give = match (property, max) {
            _ if flow == Flow::Root => "0",
            ("width", Some(_)) => "var(--rn-give-most)",
            _ => "var(--rn-give)",
        };
        let _ = match size {
            SizeValue::Length(length) => write!(out, "flex:0 0 auto;{property}:{length};"),
            SizeValue::Auto if flow != Flow::Root => {
                write!(out, "flex:0 {give} auto;{}", auto(property))
            }
            // The engine gives a filling child its natural size plus an
            // equal share of what is left over: it grows from `auto`. The
            // root grows with its content, which the document then scrolls.
            SizeValue::Auto | SizeValue::Fill => {
                write!(out, "flex:1 {give} auto;{}", auto(property))
            }
        };
        if let Some(max) = max {
            let _ = write!(out, "max-{property}:{max};");
        }
        // Its content's least width would win over a width or a maximum.
        if property == "width" {
            out.push_str(match (size, max) {
                (SizeValue::Length(_), _) | (_, Some(_)) => "--rn-own-x:auto;",
                _ if conditional => "--rn-own-x:initial;",
                _ => "",
            });
        }
    };
    let cross = |out: &mut String,
                 (property, align): (&str, &str),
                 size: &SizeValue,
                 max: Option<&String>,
                 alignment: Alignment| {
        let all = match flow {
            Flow::Root => String::new(),
            _ => format!("max-{property}:var(--rn-all-{property});"),
        };
        let _ = match (size, alignment) {
            // It sits at the start where the parent stretches.
            (SizeValue::Length(length), _) => {
                let start = alignment == Alignment::Stretch;
                let place = align_css(if start { Alignment::Start } else { alignment });
                let size = max.map_or(length.clone(), |max| format!("min({length},{max})"));
                write!(out, "{property}:{size};{all}{align}:{place};")
            }
            // Stretched, it would sit at the start with room left over.
            (SizeValue::Fill, Alignment::Center | Alignment::End) if max.is_some() => {
                let max = max.map_or("none", String::as_str);
                let place = align_css(alignment);
                write!(
                    out,
                    "{property}:var(--rn-all-{property});max-{property}:{max};{align}:{place};"
                )
            }
            (SizeValue::Auto, Alignment::Start | Alignment::Center | Alignment::End) => {
                let max = max.map_or(all, |max| match property {
                    "width" => format!("max-width:min({max},100%);"),
                    // In a parent of its content's height the percentage
                    // would leave no maximum at all.
                    _ => format!("max-height:{max};"),
                });
                write!(out, "{}{align}:{};{max}", auto(property), align_css(alignment))
            }
            _ => {
                let place = match flow {
                    Flow::Grid(_) if conditional => format!("{align}:normal;"),
                    Flow::Grid(_) => String::new(),
                    _ => format!("{align}:stretch;"),
                };
                let max = max.map_or(String::new(), |max| format!("max-{property}:{max};"));
                write!(out, "{}{place}{max}", auto(property))
            }
        };
    };
    let (width, height) = (&sizes.width, &sizes.height);
    let (max_width, max_height) = (sizes.max_width.as_ref(), sizes.max_height.as_ref());
    match flow {
        Flow::Column(all) => {
            main(&mut out, "height", height, max_height);
            cross(&mut out, ("width", "align-self"), width, max_width, own.unwrap_or(all));
        }
        Flow::Row(all) => {
            main(&mut out, "width", width, max_width);
            cross(&mut out, ("height", "align-self"), height, max_height, own.unwrap_or(all));
        }
        Flow::Grid(_) => {
            cross(&mut out, ("width", "justify-self"), width, max_width, Alignment::Stretch);
            cross(&mut out, ("height", "align-self"), height, max_height, Alignment::Stretch);
        }
        // The root fills the viewport, as a native root fills its window.
        Flow::Root => {
            main(&mut out, "height", height, max_height);
            cross(&mut out, ("width", "align-self"), width, max_width, Alignment::Stretch);
        }
    }
    out
}

/// The CSS declarations that lay a node out in `flow` and, if it is one, as
/// a `container` — the text its layout class is named from. The
/// JavaScript runtime's `rn.layoutCss` produces the same text for the same
/// input (`tests/runtime.rs`).
#[must_use]
pub(crate) fn layout_css(layout: &LayoutStyle, flow: Flow, container: &Container<'_>) -> String {
    let mut out = size_css(flow, &Sizes::of(layout), layout.align_self, false);
    if let (Flow::Grid(columns), Some(placement)) = (flow, layout.grid) {
        // Within the grid (L3-F26), so the additions hold.
        let placement = placement.within(columns);
        let _ = write!(
            out,
            "grid-area:{} / {} / span {} / span {};",
            placement.row + 1,
            placement.column + 1,
            placement.row_span,
            placement.column_span
        );
    }
    insets(&mut out, "margin", layout.margin);
    let constraints = layout.constraints;
    if constraints.min_width() > 0 {
        let _ = write!(out, "min-width:{}px;", constraints.min_width());
    }
    if constraints.min_height() > 0 {
        let _ = write!(out, "min-height:{}px;", constraints.min_height());
    }
    match container {
        Container::None => {}
        Container::Linear { padding, gap, align_items, overflow } => {
            insets(&mut out, "padding", *padding);
            let _ = write!(
                out,
                "gap:{}px;align-items:{};",
                SizeMode::px(*gap),
                align_css(*align_items)
            );
            // Last, as what it says to the children is a rule of their own.
            match overflow {
                Overflow::Visible => out.push_str("overflow:visible;"),
                Overflow::Clip => out.push_str("overflow:hidden;"),
                Overflow::Scroll => {
                    let (own, children) = overflow_css(Keyword::Scroll);
                    let _ = write!(out, "{own}}}&>*{{{children}");
                }
            }
        }
        Container::Grid(grid) => {
            let tracks = |tracks: &[Track]| -> String {
                tracks
                    .iter()
                    .map(|track| match track {
                        Track::Fixed(value) => format!("{value}px"),
                        Track::Auto => "auto".to_owned(),
                        Track::Fraction(share) => format!("{share}fr"),
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            if !grid.columns.is_empty() {
                let _ = write!(out, "grid-template-columns:{};", tracks(&grid.columns));
            }
            if !grid.rows.is_empty() {
                let _ = write!(out, "grid-template-rows:{};", tracks(&grid.rows));
            }
            insets(&mut out, "padding", grid.padding);
            let _ = write!(out, "gap:{}px;", SizeMode::px(grid.gap));
        }
    }
    out
}

fn color(value: rustnative_core::Color) -> String {
    rustnative_style::model::hex(value)
}

/// A family list as CSS: `rustnative_style::web::font_families`, so no
/// name can end its declaration (`L7-F2`) and a quoted name is read as one
/// name, not split at its commas (U31 fix round 4).
fn family(name: &str) -> String {
    rustnative_style::web::font_families(name)
}

fn typography_css(out: &mut String, typography: &Typography) {
    let _ = write!(
        out,
        "font-family:{};font-size:{};font-weight:{};",
        family(&typography.family),
        rustnative_style::web::font_size(&format!("{}px", typography.size)),
        typography.weight
    );
}

/// The declarations for a visual style's set properties.
fn visual_declarations(style: &VisualStyle) -> String {
    let mut out = String::new();
    if let Some(value) = style.foreground_override() {
        let _ = write!(out, "color:{};", color(value));
    }
    if let Some(value) = style.background_override() {
        let _ = write!(out, "background-color:{};", color(value));
    }
    if let Some(value) = style.border_override() {
        let _ = write!(out, "border:1px solid {};", color(value));
    }
    if let Some(value) = style.border_radius_override() {
        let _ = write!(out, "border-radius:{value}px;");
    }
    if let Some(value) = style.typography_override() {
        typography_css(&mut out, value);
    }
    if let Some(value) = style.padding_override() {
        insets(&mut out, "padding", value);
    }
    if let Some(layers) = style.shadow_override() {
        let _ = write!(out, "box-shadow:{};", StyleValue::Shadow(layers.to_vec().into()));
    }
    out
}

const fn cursor_css(cursor: Cursor) -> &'static str {
    match cursor {
        Cursor::Default => "default",
        Cursor::Pointer => "pointer",
        Cursor::Text => "text",
        Cursor::Crosshair => "crosshair",
        Cursor::Move => "move",
        Cursor::NotAllowed => "not-allowed",
        Cursor::ResizeVertical => "ns-resize",
        Cursor::ResizeHorizontal => "ew-resize",
        Cursor::Wait => "wait",
        Cursor::Progress => "progress",
        Cursor::Help => "help",
    }
}

const STATE_SELECTORS: [(rustnative_core::ControlState, &str); 4] = [
    (rustnative_core::ControlState::Hovered, ":hover"),
    (rustnative_core::ControlState::Focused, ":focus"),
    (rustnative_core::ControlState::Pressed, ":active"),
    (rustnative_core::ControlState::Disabled, ":is(:disabled,[aria-disabled=true])"),
];

/// A node's typed visual override — its style, opacity, and cursor — as rule
/// text with `&` standing for the class, or `None` when it sets nothing.
#[must_use]
pub fn visual_rules(style: &VisualStyle, opacity: f32, cursor: Option<Cursor>) -> Option<String> {
    let mut normal = visual_declarations(style);
    if (opacity - 1.0).abs() > f32::EPSILON {
        let _ = write!(normal, "opacity:{};", fixed3(opacity));
    }
    if let Some(cursor) = cursor {
        let _ = write!(normal, "cursor:{};", cursor_css(cursor));
    }
    (!normal.is_empty()).then(|| format!("&{{{normal}}}"))
}

/// A node's typed state styles as rule text, empty when it has none. They go
/// in front of the rules of the node's sets, in the same class: a state
/// outweighs a set's stateless declarations by its selector, and a set's own
/// declaration for the same state comes after it (`L1-F1`), as natively.
#[must_use]
pub fn state_rules(states: &StateStyles) -> String {
    let mut rules = String::new();
    for (state, selector) in STATE_SELECTORS {
        if let Some(style) = states.get(state) {
            let declarations = visual_declarations(style);
            if !declarations.is_empty() {
                let _ = write!(rules, "&{selector}{{{declarations}}}");
            }
        }
    }
    rules
}

/// A number with at most three decimals and no trailing zeros — how every
/// fractional value is written, on both sides.
#[must_use]
pub fn fixed3(value: f32) -> String {
    let milli = (f64::from(value) * 1000.0).round();
    #[allow(clippy::cast_possible_truncation, reason = "an opacity or a scale, well inside i32")]
    let fixed = rustnative_style::Fixed::from_milli(milli as i32);
    fixed.to_string()
}

/// The theme's defaults for a node kind, as the rules of what it is drawn as.
/// Each of `selectors` has a state for itself: in `a,b:hover` it is only `b`'s.
fn component_rules(selectors: &[&str], style: &ComponentStyle) -> String {
    let in_state = |pseudo: &str| {
        selectors.iter().map(|one| format!("{one}{pseudo}")).collect::<Vec<_>>().join(",")
    };
    let mut rules = String::new();
    let normal = visual_declarations(&style.normal);
    if !normal.is_empty() {
        let _ = write!(rules, "{}{{{normal}}}", in_state(""));
    }
    for (state, pseudo) in STATE_SELECTORS {
        if let Some(state_style) = state_style(style, state) {
            let declarations = visual_declarations(state_style);
            if !declarations.is_empty() {
                let _ = write!(rules, "{}{{{declarations}}}", in_state(pseudo));
            }
        }
    }
    rules
}

const fn state_style(
    style: &ComponentStyle,
    state: rustnative_core::ControlState,
) -> Option<&VisualStyle> {
    match state {
        rustnative_core::ControlState::Hovered => style.hovered.as_ref(),
        rustnative_core::ControlState::Focused => style.focused.as_ref(),
        rustnative_core::ControlState::Pressed => style.pressed.as_ref(),
        rustnative_core::ControlState::Disabled => style.disabled.as_ref(),
        // The rule without a state has it.
        rustnative_core::ControlState::Normal => None,
    }
}

/// The cascade layers' order, declared first: base, theme, then the four
/// class families. A page's own unlayered CSS comes after all of them.
pub const LAYER_ORDER: &str = "@layer rn-base,rn-theme,rn-l,rn-v,rn-d,rn-n;";

/// The fixed base rules every page with framework content carries. A text box
/// is positioned for the field the browser runtime puts in it (`hiddenField`
/// in `rn.js`).
///
/// Safari on an iPhone zooms the page to a control whose text is smaller than
/// 16 px when a person taps it, and does not zoom back. So there, and only
/// Safari on an iPhone or iPad has the property asked for, a text control has
/// that size until something gives it one, and every size that anything gives
/// it is at least that (`rustnative_style::web::font_size`).
///
/// Two rules of the engine's layout are here, for every layout class to refer
/// to. **What a parent offers** (`--rn-all-width`, `--rn-all-height`) is what
/// its own size and the child's margins leave: `stretch`, which was written
/// `-moz-available` and `-webkit-fill-available` before, and `100%` in a
/// browser that has none of them. For heights the older words mean nothing in
/// the browsers that have only them. **What gives way in a row too narrow**
/// (`--rn-give`, a flex shrink factor) is what holds text that wraps, unless
/// the row scrolls, down to its content's least width; everything else keeps
/// its natural size. So does a container with a maximum of its own
/// (`--rn-give-most`): no CSS says "its content's least width, but no more
/// than that". A child with a width or a maximum of its own is held to that and
/// not to its content (`--rn-own-x`, from `size_css`). **In a column too low** a
/// column that scrolls gives way, unless the column around it scrolls too. What
/// is not as the engine has it is named in `docs/web/layout-mapping.md`.
pub const BASE_CSS: &str = "*,*::before,*::after{box-sizing:border-box}\
html,body{margin:0}\
body{display:flex;flex-direction:column;min-height:100vh}\
[hidden]{display:none!important}\
:root{--rn-all-width:100%;--rn-all-height:100%}\
@supports(max-width:-moz-available){:root{--rn-all-width:-moz-available}}\
@supports(max-width:-webkit-fill-available){:root{--rn-all-width:-webkit-fill-available}}\
@supports(max-width:stretch){:root{--rn-all-width:stretch;--rn-all-height:stretch}}\
.rn{min-width:0;min-height:0;margin:0;--rn-min-x:auto;--rn-own-x:initial;--rn-scrolls:0}\
.rn-col{display:flex;flex-direction:column;--rn-min-x:min-content;--rn-scroll-x:min-content}\
.rn-row{display:flex;flex-direction:row;--rn-min-x:min-content;--rn-scroll-x:0}\
.rn-row>*{min-width:var(--rn-own-x,var(--rn-min-x));--rn-room:1;--rn-give:0;--rn-give-most:0}\
.rn-row>:is(.rn-label,.rn-check,a,.rn-row,.rn-col:not(.rn-vlist)){--rn-give:var(--rn-room)}\
.rn-row>:is(.rn-label,.rn-check,a){--rn-give-most:var(--rn-room)}\
.rn-button,.rn-tabs,.rn-grid{--rn-min-x:max-content}\
.rn-col>*{--rn-room:1;--rn-give:0}\
.rn-col>.rn-col:not(.rn-vlist){--rn-give:calc(var(--rn-scrolls)*var(--rn-room))}\
.rn-grid{display:grid;grid-auto-rows:auto;grid-auto-flow:row dense;justify-content:start;align-content:start}\
.rn-vlist{display:flex;overflow:auto}\
.rn-spacer{flex:0 0 auto}\
.rn-tabs{display:flex;flex-direction:row}\
.rn-check{display:inline-flex;align-items:center;gap:6px}\
.rn-canvas>svg{display:block;width:100%;height:100%}\
.rn[role=textbox]{position:relative}\
.rn-virtual{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}\
[data-gestures=exclusive]{touch-action:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none}\
dialog.rn{position:static;border:0;padding:0}\
@supports (-webkit-touch-callout:none){.rn-input,:is(input,select).rn-control{--rn-least:16px;font-size:16px}}";

/// The theme's rules: its per-kind defaults, one class per kind.
#[must_use]
pub fn theme_css(theme: &Theme) -> String {
    let mut out = String::new();
    out.push_str(&component_rules(&[".rn-label"], theme.label()));
    out.push_str(&component_rules(
        &[".rn-button", ".rn-control", ".rn-tabs button"],
        theme.button(),
    ));
    out.push_str(&component_rules(&[".rn-input"], theme.text_input()));
    out.push_str(&component_rules(
        &[".rn-col", ".rn-row", ".rn-grid", ".rn-canvas", ".rn-surface"],
        theme.container(),
    ));
    out
}

/// What a node is, for the display its `display:` declarations restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum Display {
    /// A column or a row.
    Flex,
    /// A grid.
    Grid,
    /// A check box, radio, or switch with its label.
    InlineFlex,
    /// Anything else: the element's own display.
    Element,
}

impl Display {
    const fn css(self) -> &'static str {
        match self {
            Self::Flex => "flex",
            Self::Grid => "grid",
            Self::InlineFlex => "inline-flex",
            Self::Element => "revert",
        }
    }
}

fn size_mode_value(mode: SizeMode) -> SizeValue {
    match mode {
        SizeMode::Auto => SizeValue::Auto,
        SizeMode::Fill => SizeValue::Fill,
        SizeMode::Fixed(value) => SizeValue::Length(format!("{}px", SizeMode::px(value))),
    }
}

/// A node's contextual declarations — width, height, maxima, self-alignment, and
/// display from its sets — as rule text (`&` for its class), given its
/// typed layout and its parent's flow, or `None` when its sets have none.
///
/// Each condition's rule states the node's full contextual layout under
/// that condition (with every declaration that also holds there applied in
/// the order the sets apply them), because in flexbox a size means
/// something different on the main and the cross axis and a self-alignment
/// changes what a cross size does. There is a rule for every combination
/// of the declarations' conditions that can hold at once
/// ([`conjunctions`]), so where several hold the last rule is the one
/// stating all of them — what the native resolver computes (`L1-F1`).
#[must_use]
pub(crate) fn node_rules(
    layout: &LayoutStyle,
    flow: Flow,
    sets: &[DeclarationSet],
    kind: Display,
) -> Option<String> {
    let contextual: Vec<&ConditionalDeclaration> = sets
        .iter()
        .flat_map(|set| set.applied().into_iter().map(|(_, declaration)| declaration))
        .filter(|declaration| is_contextual(declaration.declaration.property))
        .collect();
    if contextual.is_empty() {
        return None;
    }
    let mut rules = String::new();
    for condition in conjunctions(contextual.iter().map(|declaration| declaration.condition)) {
        let mut sizes = Sizes::of(layout);
        let mut align_self = layout.align_self;
        let mut display = None;
        // Every declaration that holds whenever this condition does — the
        // unconditional ones, a smaller breakpoint's, this condition's own
        // — in the order they apply.
        for declaration in &contextual {
            if !implies(&condition, &declaration.condition) {
                continue;
            }
            let value = &declaration.declaration.value;
            match declaration.declaration.property {
                StyleProperty::Width => sizes.width = size_value(value).unwrap_or(sizes.width),
                StyleProperty::Height => sizes.height = size_value(value).unwrap_or(sizes.height),
                StyleProperty::MaxWidth | StyleProperty::MaxHeight => {
                    if let Some(SizeValue::Length(max)) = size_value(value) {
                        match declaration.declaration.property {
                            StyleProperty::MaxWidth => sizes.max_width = Some(max),
                            _ => sizes.max_height = Some(max),
                        }
                    }
                }
                StyleProperty::AlignSelf => {
                    align_self = match value {
                        StyleValue::Keyword(Keyword::Start) => Some(Alignment::Start),
                        StyleValue::Keyword(Keyword::Center) => Some(Alignment::Center),
                        StyleValue::Keyword(Keyword::End) => Some(Alignment::End),
                        StyleValue::Keyword(Keyword::Stretch) => Some(Alignment::Stretch),
                        StyleValue::Keyword(Keyword::Auto) => None,
                        _ => align_self,
                    };
                }
                _ => {
                    display = match value {
                        StyleValue::Keyword(Keyword::Hidden) => Some(None),
                        StyleValue::Keyword(Keyword::Shown) => Some(Some(kind)),
                        _ => display,
                    };
                }
            }
        }
        let body = size_css(flow, &sizes, align_self, true);
        let body = match display {
            Some(None) => format!("{body}display:none;"),
            Some(Some(kind)) => format!("{body}display:{};", kind.css()),
            None => body,
        };
        let (media, selector) = condition_css(&condition);
        wrap(&mut rules, &media, &selector, &body);
    }
    Some(rules)
}

/// Which layer a rule belongs to; see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub(crate) enum Layer {
    /// `l…`.
    Layout,
    /// `v…`.
    Visual,
    /// `d…`.
    Declarations,
    /// `n…`.
    Node,
}

impl Layer {
    /// The prefix of this layer's class names.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Layout => "l",
            Self::Visual => "v",
            Self::Declarations => "d",
            Self::Node => "n",
        }
    }
}

/// The rules one render needs, collected as it goes: each distinct rule
/// once, named by its hash, in cascade order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StyleSheet {
    rules: BTreeMap<Layer, BTreeMap<String, String>>,
    tokens: BTreeSet<String>,
}

impl StyleSheet {
    /// An empty sheet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `text` (rule text with `&` for the class) in `layer`, returning
    /// the class it is named by.
    pub(crate) fn add(&mut self, layer: Layer, text: &str) -> String {
        let class = class_name(layer.prefix(), text);
        self.rules
            .entry(layer)
            .or_default()
            .entry(class.clone())
            // Each family of classes is its own cascade layer, so a rule the
            // runtime inserts later keeps its place in the cascade.
            .or_insert_with(|| rustnative_style::web::rule_css(layer.prefix(), &class, text));
        class
    }

    /// Adds the layout class for `css` (declarations with no selector).
    pub fn layout(&mut self, css: &str) -> Option<String> {
        (!css.is_empty()).then(|| self.add(Layer::Layout, &format!("&{{{css}}}")))
    }

    /// Records the tokens a declaration set refers to, so the sheet
    /// defines them.
    pub fn note_tokens(&mut self, set: DeclarationSet) {
        for declaration in set.declarations() {
            if let Some(token) = declaration.declaration.value.token() {
                self.tokens.insert(token.to_owned());
            }
        }
    }

    /// Records a token name directly (a client module's tokens).
    pub fn note_token(&mut self, name: &str) {
        self.tokens.insert(name.to_owned());
    }

    /// Takes every rule and token of `other`.
    pub fn merge(&mut self, other: Self) {
        for (layer, rules) in other.rules {
            self.rules.entry(layer).or_default().extend(rules);
        }
        self.tokens.extend(other.tokens);
    }

    /// Every class this sheet has a rule for.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.rules.values().flat_map(|rules| rules.keys().map(String::as_str))
    }

    /// Whether the sheet has no rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.values().all(BTreeMap::is_empty)
    }

    /// The tokens the rules refer to, with the tokens those tokens refer
    /// to, and their values in `theme`.
    #[must_use]
    pub fn token_css(&self, theme: &Theme) -> String {
        let mut pending: Vec<String> = self.tokens.iter().cloned().collect();
        let mut seen = BTreeSet::new();
        let mut values = BTreeMap::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(value) = theme.tokens().get(&name) {
                if let Some(inner) = value.token() {
                    pending.push(inner.to_owned());
                }
                values.insert(name, value.to_string());
            }
        }
        if values.is_empty() {
            return String::new();
        }
        let mut out = String::from(":root{");
        for (name, value) in values {
            let _ = write!(out, "{}:{value};", custom_property(&name));
        }
        out.push('}');
        out
    }

    /// The whole stylesheet: the base rules, the theme's, its tokens, then
    /// every collected rule in cascade order.
    #[must_use]
    pub fn css(&self, theme: &Theme) -> String {
        let mut out = String::from(LAYER_ORDER);
        let _ = write!(
            out,
            "@layer rn-base{{{BASE_CSS}}}@layer rn-theme{{{}{}}}",
            theme_css(theme),
            self.token_css(theme)
        );
        out.push_str(&self.rules_css());
        out
    }

    /// Only the collected rules, in cascade order (what a client module or
    /// a streamed fragment carries beside the page's own sheet).
    #[must_use]
    pub fn rules_css(&self) -> String {
        let mut out = String::new();
        for rules in self.rules.values() {
            for rule in rules.values() {
                out.push_str(rule);
            }
        }
        out
    }

    /// The rules as `(class, rule text)` pairs, in cascade order, for a
    /// client module that inserts them one by one.
    #[must_use]
    pub fn entries(&self) -> Vec<(String, String)> {
        self.rules
            .values()
            .flat_map(|rules| rules.iter().map(|(class, rule)| (class.clone(), rule.clone())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustnative_core::{Constraints, GridPlacement, Node, classes};

    // L7-F17
    #[test]
    fn only_the_selectors_ampersand_becomes_the_class() {
        let mut sheet = StyleSheet::new();
        let class = sheet.add(
            Layer::Declarations,
            "&{font-family:\"Black & White\"}@media print{&:hover{x:y&z}}",
        );
        let entries = sheet.entries();
        let (_, rule) = entries.iter().find(|(name, _)| *name == class).unwrap();
        assert!(
            rule.contains(&format!(".{class}{{font-family:\"Black & White\"}}"))
                && rule.contains(&format!("{{.{class}:hover{{x:y&z}}}}")),
            "{rule}"
        );
    }

    #[test]
    fn a_column_child_fills_by_growing_from_its_natural_size() {
        let css = layout_css(
            &LayoutStyle::new().height(SizeMode::Fill),
            Flow::Column(Alignment::Stretch),
            &Container::None,
        );
        assert_eq!(css, "flex:1 var(--rn-give) auto;align-self:stretch;");
    }

    #[test]
    fn a_fixed_cross_size_is_capped_and_sits_at_the_start_under_stretch() {
        let css = layout_css(
            &LayoutStyle::new().width(SizeMode::Fixed(120)),
            Flow::Column(Alignment::Stretch),
            &Container::None,
        );
        assert_eq!(
            css,
            "flex:0 var(--rn-give) auto;width:120px;max-width:var(--rn-all-width);\
             align-self:flex-start;"
        );
    }

    #[test]
    fn a_row_child_uses_width_as_its_main_axis() {
        let css = layout_css(
            &LayoutStyle::new().width(SizeMode::Fixed(40)).height(SizeMode::Auto),
            Flow::Row(Alignment::Center),
            &Container::None,
        );
        assert_eq!(
            css,
            "flex:0 0 auto;width:40px;--rn-own-x:auto;align-self:center;max-height:var(--rn-all-height);"
        );
    }

    #[test]
    fn margins_padding_and_constraints_are_logical() {
        let css = layout_css(
            &LayoutStyle::new()
                .margin(EdgeInsets::logical(1, 2, 3, 4))
                .constraints(Constraints::new().with_min_width(10).with_max_height(90)),
            Flow::Column(Alignment::Stretch),
            &Container::column(ColumnStyle::new().padding(EdgeInsets::all(8)).gap(4)),
        );
        assert_eq!(
            css,
            "flex:0 var(--rn-give) auto;max-height:90px;align-self:stretch;margin-block:1px 3px;\
             margin-inline:4px 2px;min-width:10px;padding-block:8px 8px;padding-inline:8px 8px;gap:4px;\
             align-items:stretch;overflow:hidden;"
        );
    }

    #[test]
    fn grid_tracks_and_placements() {
        let grid = GridStyle::new([Track::Fixed(80), Track::Fraction(2), Track::Auto]).gap(6);
        let css = layout_css(
            &LayoutStyle::new().grid(GridPlacement::at(1, 2)),
            Flow::Grid(3),
            &Container::Grid(&grid),
        );
        assert_eq!(
            css,
            "grid-area:2 / 3 / span 1 / span 1;grid-template-columns:80px 2fr auto;gap:6px;"
        );
    }

    // L3-F26: a placement from data is brought into the grid as core's own
    // layout brings it; one more than the largest number is none.
    #[test]
    fn a_placement_past_the_grid_is_written_within_it() {
        let area = |placement, flow| {
            layout_css(&LayoutStyle::new().grid(placement), flow, &Container::None)
        };
        let far = GridPlacement {
            row: usize::MAX,
            column: usize::MAX,
            row_span: usize::MAX,
            column_span: usize::MAX,
        };
        assert_eq!(area(far, Flow::Grid(3)), "grid-area:10000 / 3 / span 1 / span 1;");
        assert_eq!(area(far, Flow::Grid(0)), "grid-area:10000 / 1 / span 1 / span 1;");
        let wide = GridPlacement { row: 1, column: 1, row_span: usize::MAX, column_span: 9 };
        assert_eq!(area(wide, Flow::Grid(3)), "grid-area:2 / 2 / span 9999 / span 2;");
        let none = GridPlacement { row: 0, column: 0, row_span: 0, column_span: 0 };
        assert_eq!(area(none, Flow::Grid(3)), "grid-area:1 / 1 / span 1 / span 1;");

        // The page tells the browser, and the browser a live session.
        assert_eq!(Flow::from_json(&Flow::Grid(3).to_json()), Flow::Grid(3));
        let older = Flow::from_json(&serde_json::json!({ "t": "grid" }));
        assert_eq!(area(GridPlacement::at(1, 2), older), "grid-area:2 / 3 / span 1 / span 1;");
        assert!(!area(far, older).is_empty(), "and nothing overflows");
    }

    #[test]
    fn declarations_become_rules_with_media_queries_and_pseudo_classes() {
        let rules = declaration_rules(classes!("p-4 md:p-8 hover:bg-[#ff0000] dark:text-white"))
            .expect("rules");
        assert!(rules.contains("&{padding-top:calc(var(--spacing) * 4);"), "{rules}");
        assert!(
            rules.contains("@media (min-width: 768px){&{padding-top:calc(var(--spacing) * 8)"),
            "{rules}"
        );
        assert!(rules.contains("&:hover{background-color:#ff0000;}"), "{rules}");
        assert!(rules.contains("@media (prefers-color-scheme: dark){&{color:"), "{rules}");
    }

    #[test]
    fn contextual_declarations_depend_on_the_parent() {
        let set = classes!("w-32 md:w-full hidden md:flex");
        let rules =
            node_rules(&LayoutStyle::new(), Flow::Row(Alignment::Stretch), &[set], Display::Flex)
                .expect("rules");
        // In a row, width is the main axis: a fixed width stops growing.
        assert!(
            rules.starts_with("&{flex:0 0 auto;width:calc(var(--spacing) * 32);--rn-own-x:auto;"),
            "{rules}"
        );
        assert!(rules.contains("display:none;"), "{rules}");
        assert!(
            rules.contains(
                "@media (min-width: 768px){&{flex:1 var(--rn-give) auto;width:auto;\
                 --rn-own-x:initial;"
            ),
            "{rules}"
        );
        assert!(rules.contains("display:flex;"), "{rules}");
    }

    // web-cross-size: the node's own maximum took the place of the cap, so a
    // child reached past what its parent offers.
    #[test]
    fn an_own_maximum_leaves_the_parents_in_place_under_every_condition() {
        let layout = LayoutStyle::new()
            .width(SizeMode::Fixed(500))
            .constraints(Constraints::new().with_max_width(400));
        let column = Flow::Column(Alignment::Start);
        let all = "max-width:var(--rn-all-width);align-self:flex-start;";
        let css = layout_css(&layout, column, &Container::None);
        assert_eq!(css, format!("flex:0 var(--rn-give) auto;width:min(500px,400px);{all}"));
        let set = classes!("md:w-[450px] motion-reduce:max-w-[300px] dark:w-auto");
        let rules = node_rules(&layout, column, &[set], Display::Element).expect("rules");
        let natural = "flex:0 var(--rn-give) auto;height:auto;";
        for (condition, size) in [
            ("(min-width: 768px)", format!("width:min(450px,400px);{all}")),
            ("(prefers-reduced-motion: reduce)", format!("width:min(500px,300px);{all}")),
            (
                "(min-width: 768px) and (prefers-reduced-motion: reduce)",
                format!("width:min(450px,300px);{all}"),
            ),
            (
                "(prefers-color-scheme: dark)",
                "width:auto;align-self:flex-start;max-width:min(400px,100%);".to_owned(),
            ),
        ] {
            let body = format!("@media {condition}{{&{{{natural}{size}}}}}");
            assert!(rules.contains(&body), "{body}\nin {rules}");
        }
    }

    // A column with a maximum in a centred page was at the start of the page.
    #[test]
    fn a_filling_child_with_a_maximum_goes_where_its_parent_aligns_it() {
        let layout = LayoutStyle::new()
            .width(SizeMode::Fill)
            .constraints(Constraints::new().with_max_width(400));
        let css = |align| layout_css(&layout, Flow::Column(align), &Container::None);
        let size = "flex:0 var(--rn-give) auto;width:var(--rn-all-width);max-width:400px;";
        assert_eq!(css(Alignment::Center), format!("{size}align-self:center;"));
        assert_eq!(css(Alignment::End), format!("{size}align-self:flex-end;"));
        let stretched = "flex:0 var(--rn-give) auto;align-self:stretch;max-width:400px;";
        assert_eq!(css(Alignment::Start), stretched);
        assert_eq!(css(Alignment::Stretch), stretched);
    }

    /// A style with a background of its own for each state.
    fn of_each_state() -> ComponentStyle {
        let style = |red| VisualStyle::new().background(rustnative_core::Color::rgb(red, 0, 0));
        ComponentStyle {
            normal: style(1),
            hovered: Some(style(2)),
            focused: Some(style(3)),
            pressed: Some(style(4)),
            disabled: Some(style(5)),
        }
    }

    #[test]
    fn each_state_of_a_themes_style_has_its_rule() {
        let css = theme_css(&Theme::default().with_text_input(of_each_state()));
        for (state, red) in [
            ("", 1),
            (":hover", 2),
            (":focus", 3),
            (":active", 4),
            (":is(:disabled,[aria-disabled=true])", 5),
        ] {
            let color = visual_declarations(
                &VisualStyle::new().background(rustnative_core::Color::rgb(red, 0, 0)),
            );
            assert!(css.contains(&format!(".rn-input{state}{{{color}}}")), "{state}: {css}");
        }
    }

    /// The selector lists of `css` whose parts do not all ask for the same
    /// states: `a,b:hover` is every `a`, and a `b` the pointer is over.
    fn lists_with_a_state_of_one_part(css: &str) -> Vec<&str> {
        let states = |part: &str| {
            [":hover", ":focus-visible", ":focus", ":active", ":disabled"].map(|s| part.contains(s))
        };
        css.split(['{', '}', ';'])
            .filter(|list| !list.starts_with('@'))
            .filter(|list| {
                let mut depth = 0;
                let mut parts = list.split(|c: char| {
                    depth += i32::from(c == '(') - i32::from(c == ')');
                    c == ',' && depth == 0
                });
                let first = states(parts.next().unwrap_or_default());
                parts.any(|part| states(part) != first)
            })
            .collect()
    }

    #[test]
    fn a_state_belongs_to_each_selector_of_a_list() {
        let theme = Theme::default()
            .with_label(of_each_state())
            .with_button(of_each_state())
            .with_text_input(of_each_state())
            .with_container(of_each_state());
        // Each of the four kinds has each state's rule.
        let themed = theme_css(&theme);
        for (_, pseudo) in STATE_SELECTORS {
            assert_eq!(themed.matches(&format!("{pseudo}{{")).count(), 4, "{pseudo}: {themed}");
        }
        assert!(themed.contains(".rn-button:hover,.rn-control:hover,.rn-tabs button:hover{"));

        let mut sheet = StyleSheet::new();
        let declared = classes!(
            "p-4 hover:rounded-sm focus:rounded-md focus-visible:rounded-lg active:rounded-xl \
             disabled:rounded-2xl rtl:hover:rounded-3xl md:dark:disabled:rounded-full"
        );
        sheet.add(Layer::Declarations, &declaration_rules(declared).expect("rules"));
        let node = STATE_SELECTORS.iter().fold(Node::label("l", "Text"), |node, (state, _)| {
            node.with_state_style(*state, of_each_state().normal)
        });
        sheet.add(Layer::Visual, &state_rules(node.state_styles()));
        // A size or a display takes no state: `classes!` refuses `hover:hidden`.
        let set = classes!("hidden md:block");
        let (layout, column) = (LayoutStyle::new(), Flow::Column(Alignment::Stretch));
        let rules = node_rules(&layout, column, &[set], Display::Element).expect("rules");
        sheet.add(Layer::Node, &rules);
        // The page's whole style sheet: base, theme and the four layers.
        let css = sheet.css(&theme);
        assert_eq!(css.matches(":hover{").count(), 4 + 2 + 1, "{css}");
        assert_eq!(lists_with_a_state_of_one_part(&css), Vec::<&str>::new());
        assert_eq!(
            lists_with_a_state_of_one_part("a,b:hover{x:y}a:hover,b:hover{x:y}"),
            ["a,b:hover"]
        );
    }

    #[test]
    fn a_sheet_names_equal_rules_once_and_defines_their_tokens() {
        let mut sheet = StyleSheet::new();
        let first = sheet.layout("gap:4px;").expect("class");
        let second = sheet.layout("gap:4px;").expect("class");
        assert_eq!(first, second);
        sheet.note_tokens(classes!("bg-blue-500"));
        let css = sheet.css(&Theme::default());
        assert!(css.contains(&format!(".{first}{{gap:4px;}}")));
        assert!(css.contains(":root{--color-blue-500:"), "{css}");
    }
}
