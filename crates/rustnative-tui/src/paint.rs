//! Every node kind as a drawn widget (`PLAN.md` Milestone 38, "drawn, not
//! native": a control is a drawn widget with the portable semantics,
//! identity, and events).
//!
//! The terminal's conventions, not an imitation window's: no title bars,
//! no shadows, no fake bevels. What each widget looks like:
//!
//! | Node | Drawn as |
//! |---|---|
//! | label | its text, wrapped to its width, aligned to the start edge |
//! | button | `[ text ]` — reversed while focused, faint while disabled |
//! | text field | its text (a masked one's as `•` marks), underlined across the field, scrolled to the caret |
//! | check box / radio / switch | `[x] label` / `(*) label` / `[on] label` |
//! | slider | a track `───●───` and the value |
//! | progress | `[█████░░░░░]  60%`, or a moving block while unknown |
//! | select | the choice and `▾`; open, a bordered list below it (above, if no room) |
//! | list box | one item per row, `>` marking the chosen one, the cursor reversed while focused |
//! | date picker | `YYYY-MM-DD`, the focused part reversed |
//! | spinner | `< value >` |
//! | separator | a rule `────` |
//! | link | underlined text |
//! | multi-line text | its text soft-wrapped, scrolled to the caret |
//! | image | half blocks (`▀`, two pixels per cell), or `[image]` with no colour |
//! | tab bar | ` One  Two ` — the chosen tab reversed |
//! | canvas | its draw list rasterized to cells (`rustnative_drawlist::raster`) |
//! | row / column | its background, a box-drawn border when it declares one, and scroll bars |
//!
//! Styles are realized where they differ from the default theme's
//! resolution (the default theme is "the terminal's own look"; see
//! `docs/tui.md`), with the interaction state the node is in.

use std::collections::HashMap;
use std::time::Duration;

use rustnative_core::{
    AnimatedProperty, AnimatedValue, Color, Control, ControlState, LayoutDirection, NodeId,
    NodeKind, Point, StyleOverride, Theme,
};
use rustnative_drawlist::{Edges, GridMapping, GridRect, RasterTarget, rasterize};

use crate::color::blend;
use crate::edit::{masked, reveal, visual_lines};
use crate::grid::{Attrs, CellStyle, Grid};
use crate::model::{RealizedNode, TuiModel};
use crate::width::Width;

/// Everything painting needs besides the model.
pub struct PaintContext<'a> {
    /// The application's theme.
    pub theme: &'a Theme,
    /// The theme standing for the terminal's own look.
    pub baseline: &'a Theme,
    /// The cell size.
    pub mapping: GridMapping,
    /// Width rules.
    pub width: Width,
    /// The terminal's default background, when it answered.
    pub background: Option<Color>,
    /// Time, for indeterminate progress.
    pub now: Duration,
    /// Whether motion is reduced (indeterminate progress stands still).
    pub reduced_motion: bool,
    /// Whether colour is available at all (an image needs it).
    pub has_color: bool,
    /// Animated values in force: (node, property) → value.
    pub animated: &'a dyn Fn(NodeId, AnimatedProperty) -> Option<AnimatedValue>,
}

/// Where the terminal's cursor goes after a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSpot {
    /// Its cell.
    pub x: i32,
    /// Its row.
    pub y: i32,
    /// Whether it is shown (a caret) or only placed (on a focused control,
    /// for screen readers that follow the cursor).
    pub visible: bool,
}

impl CursorSpot {
    /// This spot as what shows of its widget allows: the nearest cell of
    /// `shown`, and no caret when that is not where the caret is.
    fn within(self, shown: GridRect) -> Self {
        let (x, y) = nearest(shown, self.x, self.y);
        Self { x, y, visible: self.visible && (x, y) == (self.x, self.y) }
    }
}

/// The cell of `rect` nearest to (`x`, `y`): its first one when it is empty.
fn nearest(rect: GridRect, x: i32, y: i32) -> (i32, i32) {
    (
        x.clamp(rect.x, (rect.right() - 1).max(rect.x)),
        y.clamp(rect.y, (rect.bottom() - 1).max(rect.y)),
    )
}

/// The grid as one widget draws on it. Every write goes through `clip`, so
/// a widget cannot draw outside what shows of it, whatever rectangle it
/// computes with (L6-F62).
struct Painter<'a> {
    grid: &'a mut Grid,
    clip: GridRect,
    width: Width,
    /// The terminal's own background, when it answered.
    background: Option<Color>,
    /// The widget's opacity, its parents' included.
    opacity: f32,
}

impl<'a> Painter<'a> {
    fn new(grid: &'a mut Grid, clip: GridRect, context: &PaintContext<'_>, opacity: f32) -> Self {
        let clip = clip.intersect(&grid.bounds());
        Self { grid, clip, width: context.width, background: context.background, opacity }
    }

    /// Prints `text` on one row, each cluster [`Self::over`] its cell, and
    /// returns the columns it takes, drawn or not.
    fn print(&mut self, x: i32, y: i32, text: &str, style: CellStyle) -> i32 {
        let mut column = x;
        for grapheme in crate::width::graphemes(text) {
            let (style, clip) = match self.over(column, y, style) {
                Some(style) => (style, self.clip),
                None => (style, GridRect::new(0, 0, 0, 0)),
            };
            column += self.grid.print(column, y, grapheme, style, clip, self.width);
        }
        column - x
    }

    /// Fills `rect` with blanks in `style`, each [`Self::over`] its cell.
    fn fill(&mut self, rect: GridRect, style: CellStyle) {
        let bounds = rect.intersect(&self.clip);
        for y in bounds.y..bounds.bottom() {
            for x in bounds.x..bounds.right() {
                if let Some(style) = self.over(x, y, style) {
                    self.grid.fill(GridRect::new(x, y, 1, 1), style);
                }
            }
        }
    }

    /// `color`'s alpha once this widget's opacity is taken into it.
    fn alpha(&self, color: Color) -> u8 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "alpha × opacity in 0..=1 stays in 0..=255"
        )]
        let alpha = (f32::from(color.alpha) * self.opacity).round().clamp(0.0, 255.0) as u8;
        alpha
    }

    /// `color` as a cell can show it, which has no alpha: mixed with the
    /// background it lies on, and full where nobody knows that one. `None`
    /// is nothing to draw.
    fn mixed(&self, color: Color, beneath: Option<Color>) -> Option<Color> {
        let Color { red, green, blue, .. } = color;
        match (self.alpha(color), beneath) {
            (0, _) => None,
            (alpha, Some(beneath)) => Some(blend(Color::rgba(red, green, blue, alpha), beneath)),
            (_, None) => Some(Color::rgb(red, green, blue)),
        }
    }

    /// The background at a cell, or at the nearest one that shows of this
    /// widget: text scrolled off to the side begins on a cell that is
    /// someone else's, and lies on the same background as the rest of it.
    fn beneath(&self, x: i32, y: i32) -> Option<Color> {
        let (x, y) = nearest(self.clip, x, y);
        self.grid.get(x, y).and_then(|cell| cell.style.bg)
    }

    /// `style` over what is at a cell, whose background is kept when `style`
    /// has none, or `None` when that draws nothing: its foreground is
    /// [`Self::mixed`] with the background. The terminal's own foreground
    /// cannot be, so one that is less than half there is faint.
    fn over(&self, x: i32, y: i32, style: CellStyle) -> Option<CellStyle> {
        let style = if style.bg.is_some() { style } else { style.bg(self.beneath(x, y)) };
        let beneath = style.bg.or(self.background);
        let foreground = match style.fg {
            Some(color) => Some(self.mixed(color, beneath)?),
            None => None,
        };
        let faint = self.opacity < 0.5 && (foreground.is_none() || beneath.is_none());
        Some(style.fg(foreground).attrs(if faint { Attrs::DIM } else { Attrs::NONE }))
    }

    /// Lays `bg` over `rect`, keeping the text there.
    fn tint(&mut self, rect: GridRect, bg: Option<Color>) {
        let Some(bg) = bg else { return };
        let bounds = rect.intersect(&self.clip);
        for y in bounds.y..bounds.bottom() {
            for x in bounds.x..bounds.right() {
                let beneath = self.beneath(x, y).or(self.background);
                if beneath.is_none() && self.alpha(bg) < 128 {
                    continue;
                }
                let Some(color) = self.mixed(bg, beneath) else { continue };
                self.grid.restyle(GridRect::new(x, y, 1, 1), |style| style.bg(Some(color)));
            }
        }
    }

    /// Draws the edges of `rect` as a box.
    fn frame(&mut self, rect: GridRect, style: CellStyle) {
        if rect.width < 2 || rect.height < 2 {
            return;
        }
        let (left, top, right, bottom) = (rect.x, rect.y, rect.right() - 1, rect.bottom() - 1);
        let mut put = |x: i32, y: i32, glyph: &str| self.print(x, y, glyph, style);
        for x in left + 1..right {
            put(x, top, "─");
            put(x, bottom, "─");
        }
        for y in top + 1..bottom {
            put(left, y, "│");
            put(right, y, "│");
        }
        put(left, top, "┌");
        put(right, top, "┐");
        put(left, bottom, "└");
        put(right, bottom, "┘");
    }
}

fn changed(value: Option<Color>, host: Option<Color>) -> Option<Color> {
    if value == host { None } else { value }
}

/// A node's interaction state, as the theme resolves styles for it.
#[must_use]
pub fn state_of(model: &TuiModel, node: &RealizedNode) -> ControlState {
    if node.disabled {
        ControlState::Disabled
    } else if model.pressed() == Some(node.id) {
        ControlState::Pressed
    } else if model.focused() == Some(node.id) {
        ControlState::Focused
    } else if model.hovered() == Some(node.id) {
        ControlState::Hovered
    } else {
        ControlState::Normal
    }
}

/// The resolved style a node is drawn in, and its border colour (if it
/// declares one that differs from the host's).
fn style_of(
    model: &TuiModel,
    node: &RealizedNode,
    context: &PaintContext<'_>,
) -> (CellStyle, Option<Color>) {
    let state = state_of(model, node);
    let resolved = context.theme.resolve(node.kind, state, &node.style_override);
    let host = context.baseline.resolve(node.kind, state, &StyleOverride::default());
    let (style, host) = (resolved.properties(), host.properties());
    let mut fg = changed(style.foreground_override(), host.foreground_override());
    let mut bg = changed(style.background_override(), host.background_override());
    let border = changed(style.border_override(), host.border_override());
    if let Some(AnimatedValue::Color(color)) =
        (context.animated)(node.id, AnimatedProperty::Foreground)
    {
        fg = Some(color);
    }
    if let Some(AnimatedValue::Color(color)) =
        (context.animated)(node.id, AnimatedProperty::Background)
    {
        bg = Some(color);
    }
    let mut attrs = Attrs::NONE;
    let weight = style.typography_override().map(|t| t.weight);
    if weight != host.typography_override().map(|t| t.weight) {
        match weight {
            Some(weight) if weight >= 600 => attrs = attrs.with(Attrs::BOLD),
            Some(weight) if weight <= 300 => attrs = attrs.with(Attrs::DIM),
            _ => {}
        }
    }
    if node.disabled {
        attrs = attrs.with(Attrs::DIM);
    }
    (CellStyle { fg, bg, attrs }, border)
}

/// Paints the realized window into `grid` (cleared first) and returns where
/// the cursor goes.
pub fn paint_window(
    model: &mut TuiModel,
    grid: &mut Grid,
    context: &PaintContext<'_>,
) -> Option<CursorSpot> {
    grid.clear(CellStyle::DEFAULT);
    let mut cursor = None;
    // Only the nodes drawn on the window, which its cells bound, are
    // visited — not the tree (L3-F30); the terminal diff then writes only
    // the cells that changed.
    let ids = model.on_screen();
    let mut known = HashMap::new();
    let mut scrollers = Vec::new();
    for id in ids {
        let opacity = model.shown_opacity(id, &mut known);
        if opacity <= 0.0 {
            continue;
        }
        let Some(node) = model.get(id).cloned() else { continue };
        if node.draws_scroll_bar() {
            scrollers.push((node.clone(), opacity));
        }
        let mut to = Painter::new(grid, node.visible_cells, context, opacity);
        // On the grid, too: a node can reach past the window.
        let shown = to.clip;
        let spot = paint_node(model, &mut to, &node, context);
        if model.focused() == Some(id) {
            // A component that draws its own caret says where: the
            // terminal's cursor goes there unseen, for its input method and
            // screen readers follow it (L6-F66).
            let own = model.caret_area(id).map(|area| {
                let at = Point::new(
                    node.window_rect.x.saturating_add(area.x),
                    node.window_rect.y.saturating_add(area.y),
                );
                let (x, y) = context.mapping.point(at);
                CursorSpot { x, y, visible: false }
            });
            // A field's own caret is where typing goes.
            let spot = spot.filter(|spot| spot.visible).or(own).or(spot);
            cursor = Some(
                spot.unwrap_or(CursorSpot { x: shown.x, y: shown.y, visible: false }).within(shown),
            );
        }
    }
    // Scroll bars stand beside the content they scroll, over a border.
    for (node, opacity) in &scrollers {
        let mut to = Painter::new(grid, node.visible_cells, context, *opacity);
        draw_scrollbar(&mut to, node, context.mapping);
    }
    // An open select's list is drawn over everything else.
    if let Some(focused) = model.focused() {
        if let Some(node) = model.get(focused).cloned() {
            if model.widget(focused).open {
                if let Some(spot) = paint_popup(model, grid, &node, context) {
                    cursor = Some(spot);
                }
            }
        }
    }
    cursor
}

fn border_glyph(edges: Edges) -> &'static str {
    let (n, e, s, w) = (
        edges.has(Edges::NORTH),
        edges.has(Edges::EAST),
        edges.has(Edges::SOUTH),
        edges.has(Edges::WEST),
    );
    match (n, e, s, w) {
        (false, true, true, false) => "┌",
        (false, false, true, true) => "┐",
        (true, true, false, false) => "└",
        (true, false, false, true) => "┘",
        (true, true, true, true) => "┼",
        (true, true, true, false) => "├",
        (true, false, true, true) => "┤",
        (false, true, true, true) => "┬",
        (true, true, false, true) => "┴",
        (true | false, false, true, false) | (true, false, false, false) => "│",
        (false, true | false, false, true) | (false, true, false, false) => "─",
        (false, false, false, false) => "·",
    }
}

fn draw_scrollbar(to: &mut Painter<'_>, node: &RealizedNode, mapping: GridMapping) {
    let rows = node.cells.height;
    // Content is longer than an `i32` says, in pixels and in rows.
    let unit = u64::from(mapping.unit_height());
    let in_rows = |length: u64| ((length + unit / 2) / unit).max(u64::from(length > 0));
    let range_rows = in_rows(node.scroll_range.height);
    if rows < 2 || range_rows == 0 {
        return;
    }
    // The column its content is kept clear of, whatever shows of it.
    let column =
        if node.direction == LayoutDirection::Rtl { node.cells.x } else { node.cells.right() - 1 };
    let shown = u64::from(rows.unsigned_abs());
    let thumb = (shown * shown / (shown + range_rows)).max(1);
    let position = in_rows(node.scroll.y).min(range_rows) * (shown - thumb) / range_rows;
    for (row, y) in (0..shown).zip(node.cells.y..) {
        let (glyph, attrs) = if row >= position && row < position + thumb {
            ("█", Attrs::NONE)
        } else {
            ("│", Attrs::DIM)
        };
        to.print(column, y, glyph, CellStyle::DEFAULT.attrs(attrs));
    }
}

/// The cells a spinner's value takes (the widest of its range).
#[must_use]
pub fn spinner_digits(min: i64, max: i64) -> usize {
    min.to_string().len().max(max.to_string().len())
}

/// The columns each tab takes, relative to the bar: `(start, end)`.
#[must_use]
pub fn tab_spans(labels: &[String], width: Width) -> Vec<(i32, i32)> {
    let mut spans = Vec::new();
    let mut x = 0;
    for label in labels {
        let w = i32::try_from(width.of(label)).unwrap_or(0) + 2;
        spans.push((x, x + w));
        x += w + 1;
    }
    spans
}

/// The cells a slider's track takes, relative to its left edge: `(start,
/// length)`.
#[must_use]
pub fn slider_track(node: &RealizedNode, min: i64, max: i64) -> (i32, i32) {
    let digits = i32::try_from(min.to_string().len().max(max.to_string().len())).unwrap_or(1);
    (0, (node.cells.width - digits - 1).max(1))
}

/// A slider's value at column `column` of its track.
#[must_use]
pub fn slider_value_at(node: &RealizedNode, min: i64, max: i64, column: i32) -> i64 {
    let (_, length) = slider_track(node, min, max);
    if length <= 1 || max <= min {
        return min;
    }
    let (column, last) = (i128::from(column.clamp(0, length - 1)), i128::from(length - 1));
    moved(min, max, min, (span(min, max) * column + last / 2) / last)
}

/// How far a slider's or a spinner's numbers go. That of the widest `i64`
/// range is no `i64`.
fn span(min: i64, max: i64) -> i128 {
    i128::from(max) - i128::from(min)
}

/// `value` with `by` added, or the nearer end of `min` to `max`.
#[must_use]
pub(crate) fn moved(min: i64, max: i64, value: i64, by: i128) -> i64 {
    let next = i128::from(value).saturating_add(by).clamp(i128::from(min), i128::from(max));
    // Between two `i64`s, so it is one.
    i64::try_from(next).unwrap_or(value)
}

/// What Page Up and Page Down add to a slider or a spinner, and take away.
#[must_use]
pub(crate) fn page(min: i64, max: i64) -> i128 {
    (span(min, max) / 10).max(1)
}

/// An open select's list: its frame (with a border) and how many items it
/// shows, below the select or above it when below has no room.
#[must_use]
pub fn popup_frame(
    node: &RealizedNode,
    items: &[String],
    window: GridRect,
    width: Width,
) -> GridRect {
    let shown = i32::try_from(items.len().clamp(1, 8)).unwrap_or(8);
    let widest =
        items.iter().map(|item| i32::try_from(width.of(item)).unwrap_or(0)).max().unwrap_or(0);
    let frame_width = (widest + 4).max(node.cells.width).min(window.width);
    let height = shown + 2;
    let below = node.cells.bottom();
    let y = if below.saturating_add(height) <= window.bottom() {
        below
    } else {
        node.cells.y.saturating_sub(height).max(window.y)
    };
    let x = node.cells.x.min(window.right() - frame_width).max(window.x);
    GridRect::new(x, y, frame_width, height.min(window.height))
}

/// The first item an open select's list shows, keeping `cursor` in view.
#[must_use]
pub fn popup_first(count: usize, cursor: usize, rows: usize) -> usize {
    if rows == 0 || count <= rows { 0 } else { cursor.saturating_sub(rows - 1).min(count - rows) }
}

fn paint_popup(
    model: &TuiModel,
    grid: &mut Grid,
    node: &RealizedNode,
    context: &PaintContext<'_>,
) -> Option<CursorSpot> {
    let Some(Control::Select { options, selected }) = &node.control else { return None };
    let frame = popup_frame(node, options, grid.bounds(), context.width);
    let mut to = Painter::new(grid, frame, context, 1.0);
    to.fill(frame, CellStyle::DEFAULT.bg(context.background));
    to.frame(frame, CellStyle::DEFAULT);
    let rows = usize::try_from(frame.height - 2).unwrap_or(0);
    let cursor = model.widget(node.id).cursor.or(*selected).unwrap_or(0);
    let first = popup_first(options.len(), cursor, rows);
    let inner = GridRect::new(frame.x + 1, frame.y + 1, frame.width - 2, frame.height - 2);
    to.clip = to.clip.intersect(&inner);
    let mut spot = None;
    for (row, (index, option)) in options.iter().enumerate().skip(first).take(rows).enumerate() {
        let y = inner.y + i32::try_from(row).unwrap_or(0);
        let mut style = CellStyle::DEFAULT;
        if Some(index) == *selected {
            style = style.attrs(Attrs::BOLD);
        }
        if index == cursor {
            style = style.attrs(Attrs::REVERSE);
            to.fill(GridRect::new(inner.x, y, inner.width, 1), style);
            spot = Some(CursorSpot { x: inner.x, y, visible: false });
        }
        to.print(inner.x + 1, y, option, style);
    }
    spot
}

/// Draws `list` (in window coordinates) over everything on `grid` — the
/// inspection overlay.
pub fn paint_overlay(
    grid: &mut Grid,
    list: &rustnative_core::DrawList,
    context: &PaintContext<'_>,
) {
    let clip = grid.bounds();
    let _ = rasterize(list, clip, context.mapping, &mut Painter::new(grid, clip, context, 1.0));
}

impl RasterTarget for Painter<'_> {
    fn bounds(&self) -> GridRect {
        self.clip
    }

    fn fill(&mut self, x: i32, y: i32, color: Color) {
        if let Some(color) = self.mixed(color, self.beneath(x, y).or(self.background)) {
            Painter::fill(self, GridRect::new(x, y, 1, 1), CellStyle::DEFAULT.bg(Some(color)));
        }
    }

    fn stroke(&mut self, x: i32, y: i32, edges: Edges, color: Color) {
        self.print(x, y, border_glyph(edges), CellStyle::DEFAULT.fg(Some(color)));
    }

    fn text(&mut self, x: i32, y: i32, text: &str, _rows: f32, color: Color, clip: GridRect) {
        let whole = self.clip;
        self.clip = clip.intersect(&whole);
        self.print(x, y, text, CellStyle::DEFAULT.fg(Some(color)));
        self.clip = whole;
    }

    fn image(&mut self, x: i32, y: i32, upper: Color, lower: Color) {
        let own = self.beneath(x, y);
        let beneath = own.or(self.background);
        // A half with nothing to draw leaves the cell's background.
        let (glyph, ink, ground) = match (self.mixed(upper, beneath), self.mixed(lower, beneath)) {
            (Some(upper), Some(lower)) => ("▀", upper, Some(lower)),
            (Some(upper), None) => ("▀", upper, own),
            (None, Some(lower)) => ("▄", lower, own),
            (None, None) => return,
        };
        let style = CellStyle::DEFAULT.fg(Some(ink)).bg(ground);
        self.grid.print(x, y, glyph, style, self.clip, self.width);
    }
}

#[allow(clippy::too_many_lines, reason = "one arm per node kind")]
#[allow(clippy::similar_names, reason = "`used` and `user` are not confusable here")]
fn paint_node(
    model: &mut TuiModel,
    to: &mut Painter<'_>,
    node: &RealizedNode,
    context: &PaintContext<'_>,
) -> Option<CursorSpot> {
    #[cfg(test)]
    crate::fault::reach(crate::fault::Step::Paint, node.text.as_deref());
    let (style, border) = style_of(model, node, context);
    let rect = node.cells;
    let rtl = node.direction == LayoutDirection::Rtl;
    let focused = model.focused() == Some(node.id);
    to.tint(rect, style.bg);
    // What is drawn now lies on that.
    let style = style.bg(None);
    match node.kind {
        NodeKind::Column | NodeKind::Row | NodeKind::Canvas | NodeKind::Surface => {
            if let Some(border) = border {
                to.frame(rect, CellStyle::DEFAULT.fg(Some(border)));
            }
            if node.kind == NodeKind::Canvas {
                if let Some(list) = &node.draw_list {
                    let _ = rasterize(list, rect, context.mapping, to);
                }
            }
            None
        }
        NodeKind::Label => {
            let text = node.text.clone().unwrap_or_default();
            let columns = usize::try_from(rect.width.max(1)).unwrap_or(1);
            for (row, line) in context.width.wrap(&text, columns).iter().enumerate() {
                let y = rect.y + i32::try_from(row).unwrap_or(0);
                let used = i32::try_from(context.width.of(line)).unwrap_or(0);
                to.print(if rtl { rect.right() - used } else { rect.x }, y, line, style);
            }
            None
        }
        NodeKind::Button => {
            let text = node.text.clone().unwrap_or_default();
            let y = rect.y + (rect.height - 1) / 2;
            let inner = usize::try_from((rect.width - 4).max(0)).unwrap_or(0);
            let (label, used) = context.width.truncate(&text, inner);
            let mut look = style;
            if focused {
                look = look.attrs(Attrs::REVERSE);
            }
            if model.pressed() == Some(node.id) {
                look = look.attrs(Attrs::BOLD);
            }
            let padding = (inner - used.min(inner)) / 2;
            let content = format!(
                "[ {}{}{} ]",
                " ".repeat(padding),
                label,
                " ".repeat(inner - used.min(inner) - padding)
            );
            to.print(rect.x, y, &content, look);
            Some(CursorSpot { x: rect.x + 2, y, visible: false })
        }
        NodeKind::TextInput => {
            let mut value = model.value(node.id);
            let columns = usize::try_from(rect.width.max(1)).unwrap_or(1);
            let y = rect.y + (rect.height - 1) / 2;
            let mut widget = model.widget(node.id);
            if node.masked {
                (value, widget.edit) = masked(&value, &widget.edit);
            }
            let (caret_x, _) = reveal(
                &value,
                &mut widget.edit,
                columns.saturating_sub(1).max(1),
                1,
                false,
                context.width,
            );
            model.widget_mut(node.id).edit.scroll = widget.edit.scroll;
            let look = style.attrs(Attrs::UNDERLINE);
            to.fill(GridRect::new(rect.x, y, rect.width, 1), look);
            draw_field_line(
                to,
                rect.x,
                y,
                &value,
                0,
                value.len(),
                widget.edit.scroll,
                columns,
                &widget,
                look,
                context,
                focused,
            );
            focused.then(|| CursorSpot {
                x: rect.x + i32::try_from(caret_x).unwrap_or(0),
                y,
                visible: true,
            })
        }
        NodeKind::TabBar => {
            let tabs = node.tabs.clone()?;
            let y = rect.y + (rect.height - 1) / 2;
            let spans = tab_spans(tabs.labels(), context.width);
            let mut spot = None;
            for (index, (label, (start, _))) in tabs.labels().iter().zip(&spans).enumerate() {
                let mut look = style;
                if index == tabs.selected() {
                    look = look.attrs(Attrs::REVERSE);
                    if focused {
                        look = look.attrs(Attrs::BOLD).attrs(Attrs::UNDERLINE);
                        spot = Some(CursorSpot { x: rect.x + start, y, visible: false });
                    }
                }
                to.print(rect.x + start, y, &format!(" {label} "), look);
            }
            spot
        }
        NodeKind::Control => {
            let control = node.control.clone()?;
            paint_control(model, to, node, &control, style, focused, context)
        }
    }
}

#[allow(clippy::too_many_arguments, reason = "a line of a field and everything it is drawn with")]
fn draw_field_line(
    to: &mut Painter<'_>,
    x: i32,
    y: i32,
    value: &str,
    start: usize,
    end: usize,
    scroll_columns: usize,
    columns: usize,
    widget: &crate::model::WidgetState,
    style: CellStyle,
    context: &PaintContext<'_>,
    focused: bool,
) {
    let selection = widget.edit.selection();
    let mut column = 0_usize;
    let mut offset = start;
    for grapheme in crate::width::graphemes(value.get(start..end).unwrap_or_default()) {
        let cells = context.width.of_grapheme(grapheme);
        if column >= scroll_columns && column + cells <= scroll_columns + columns {
            let mut look = style;
            if focused && selection.contains(&offset) {
                look = look.attrs(Attrs::REVERSE);
            }
            let cell_x = x + i32::try_from(column - scroll_columns).unwrap_or(0);
            to.print(cell_x, y, grapheme, look);
        }
        column += cells;
        offset += grapheme.len();
    }
}

/// The columns `control`'s mark and the space after it take before its text.
pub(crate) const fn mark_columns(control: &Control) -> usize {
    match control {
        Control::Checkbox { .. } | Control::Radio { .. } => 4,
        Control::Toggle { .. } => 6,
        _ => 0,
    }
}

/// A control that is its text, wrapped as it was measured, with its mark, if
/// it has one, before the first line. The mark shows the focus, or else the
/// text does.
fn paint_marked(
    to: &mut Painter<'_>,
    rect: GridRect,
    control: &Control,
    text: &str,
    style: CellStyle,
    focused: bool,
    context: &PaintContext<'_>,
) -> CursorSpot {
    let mark = match control {
        Control::Checkbox { checked: true, .. } => "[x]",
        Control::Checkbox { .. } => "[ ]",
        Control::Radio { selected: true, .. } => "(*)",
        Control::Radio { .. } => "( )",
        Control::Toggle { on: true, .. } => "[on] ",
        Control::Toggle { .. } => "[off]",
        _ => "",
    };
    let beside = i32::try_from(mark_columns(control)).unwrap_or(0);
    let columns = usize::try_from((rect.width - beside).max(1)).unwrap_or(1);
    let lines = context.width.wrap(text, columns);
    let high = i32::try_from(lines.len()).unwrap_or(i32::MAX);
    let first = rect.y + (rect.height - high).max(0) / 2;
    let focus = |look: CellStyle| if focused { look.attrs(Attrs::REVERSE) } else { look };
    for (y, line) in (first..).zip(&lines) {
        let look = if mark.is_empty() { focus(style.attrs(Attrs::UNDERLINE)) } else { style };
        to.print(rect.x + beside, y, line, look);
    }
    if !mark.is_empty() {
        to.print(rect.x, first, mark, focus(style));
    }
    CursorSpot { x: rect.x + i32::from(!mark.is_empty()), y: first, visible: false }
}

#[allow(clippy::too_many_lines, reason = "one arm per control")]
fn paint_control(
    model: &mut TuiModel,
    to: &mut Painter<'_>,
    node: &RealizedNode,
    control: &Control,
    style: CellStyle,
    focused: bool,
    context: &PaintContext<'_>,
) -> Option<CursorSpot> {
    let rect = node.cells;
    if let Some(text) = control.wrapping_text() {
        return Some(paint_marked(to, rect, control, text, style, focused, context));
    }
    let y = rect.y + (rect.height - 1) / 2;
    let base = style;
    let focus = |look: CellStyle| if focused { look.attrs(Attrs::REVERSE) } else { look };
    let spot = |x: i32| Some(CursorSpot { x, y, visible: false });
    match control {
        Control::Slider { value, min, max } => {
            let (_, length) = slider_track(node, *min, *max);
            let before = span(*min, *(value.clamp(min, max)));
            let knob = before * i128::from(length - 1) / span(*min, *max).max(1);
            let knob = i32::try_from(knob).unwrap_or(0);
            for column in 0..length {
                let glyph = match column.cmp(&knob) {
                    std::cmp::Ordering::Equal => "●",
                    std::cmp::Ordering::Less => "━",
                    std::cmp::Ordering::Greater => "─",
                };
                let look = if column == knob { focus(base) } else { base };
                to.print(rect.x + column, y, glyph, look);
            }
            to.print(rect.x + length + 1, y, &value.to_string(), base);
            spot(rect.x + knob)
        }
        Control::Progress { percent } => {
            let inner = (rect.width - 7).max(1);
            to.print(rect.x, y, "[", base);
            to.print(rect.x + inner + 1, y, "]", base);
            if let Some(percent) = percent {
                let filled = i32::from(*percent).min(100) * inner / 100;
                for column in 0..inner {
                    to.print(rect.x + 1 + column, y, if column < filled { "█" } else { "░" }, base);
                }
                to.print(rect.x + inner + 2, y, &format!("{percent:>3}%"), base);
            } else {
                let block = (inner / 4).max(1);
                let position = if context.reduced_motion {
                    0
                } else {
                    let step = i32::try_from(
                        context.now.as_millis() / 100
                            % u128::try_from((inner + block).max(1)).unwrap_or(1),
                    )
                    .unwrap_or(0);
                    step - block
                };
                for column in 0..inner {
                    let lit = column >= position && column < position + block;
                    to.print(rect.x + 1 + column, y, if lit { "█" } else { " " }, base);
                }
                to.print(rect.x + inner + 2, y, "  …", base);
            }
            None
        }
        Control::Select { options, selected } => {
            let text = selected.and_then(|index| options.get(index)).cloned().unwrap_or_default();
            let look = focus(base.attrs(Attrs::UNDERLINE));
            to.fill(GridRect::new(rect.x, y, rect.width, 1), look);
            let (shown, _) = context
                .width
                .truncate(&text, usize::try_from((rect.width - 2).max(0)).unwrap_or(0));
            to.print(rect.x, y, &shown, look);
            to.print(rect.right() - 1, y, "▾", look);
            spot(rect.x)
        }
        Control::ListBox { items, selected } => {
            let rows = usize::try_from(rect.height.max(1)).unwrap_or(1);
            let widget = model.widget(node.id);
            let first = model.list_first(node.id);
            let scrollbar = items.len() > rows;
            let text_width = rect.width - 1 - i32::from(scrollbar);
            let mut cursor_spot = spot(rect.x);
            for (row, index) in (first..items.len()).take(rows).enumerate() {
                let y = rect.y + i32::try_from(row).unwrap_or(0);
                let mut look = style;
                if Some(index) == *selected {
                    look = look.attrs(Attrs::BOLD);
                }
                if focused && widget.cursor == Some(index) {
                    look = look.attrs(Attrs::REVERSE);
                    to.fill(GridRect::new(rect.x, y, text_width + 1, 1), look);
                    cursor_spot = Some(CursorSpot { x: rect.x, y, visible: false });
                }
                let marker = if Some(index) == *selected { ">" } else { " " };
                to.print(rect.x, y, marker, look);
                let (item, _) = context
                    .width
                    .truncate(&items[index], usize::try_from(text_width.max(0)).unwrap_or(0));
                to.print(rect.x + 1, y, &item, look);
            }
            if scrollbar {
                let total = i32::try_from(items.len()).unwrap_or(1);
                let rows_i = i32::try_from(rows).unwrap_or(1);
                let thumb = (rows_i * rows_i / total).max(1);
                let range = (total - rows_i).max(1);
                let position = i32::try_from(first).unwrap_or(0) * (rows_i - thumb) / range;
                for row in 0..rows_i {
                    let glyph =
                        if row >= position && row < position + thumb { "█" } else { "│" };
                    to.print(rect.right() - 1, rect.y + row, glyph, CellStyle::DEFAULT);
                }
            }
            cursor_spot
        }
        Control::DatePicker { date } => {
            let parts = [
                format!("{:04}", date.year()),
                format!("{:02}", date.month()),
                format!("{:02}", date.day()),
            ];
            let segment = usize::from(model.widget(node.id).segment.min(2));
            let mut x = rect.x;
            let mut cursor = rect.x;
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    to.print(x, y, "-", base);
                    x += 1;
                }
                let look = if focused && index == segment {
                    base.attrs(Attrs::REVERSE)
                } else {
                    base.attrs(Attrs::UNDERLINE)
                };
                if index == segment {
                    cursor = x;
                }
                to.print(x, y, part, look);
                x += i32::try_from(part.len()).unwrap_or(0);
            }
            spot(cursor)
        }
        Control::Spinner { value, min, max } => {
            let inner = spinner_digits(*min, *max);
            let text = format!("< {value:>inner$} >");
            to.print(rect.x, y, &text, focus(base));
            spot(rect.x + 2)
        }
        Control::Separator => {
            for column in 0..rect.width {
                to.print(rect.x + column, y, "─", base.attrs(Attrs::DIM));
            }
            None
        }
        Control::MultilineText { .. } => {
            let value = model.value(node.id);
            let columns = usize::try_from(rect.width.max(1)).unwrap_or(1);
            let rows = usize::try_from(rect.height.max(1)).unwrap_or(1);
            let mut widget = model.widget(node.id);
            let (caret_x, caret_y) =
                reveal(&value, &mut widget.edit, columns, rows, true, context.width);
            *model.widget_mut(node.id) = widget;
            let look = style;
            let lines = visual_lines(&value, columns, context.width, true);
            for (row, line) in lines.iter().skip(widget.edit.scroll).take(rows).enumerate() {
                let y = rect.y + i32::try_from(row).unwrap_or(0);
                draw_field_line(
                    to, rect.x, y, &value, line.start, line.end, 0, columns, &widget, look,
                    context, focused,
                );
            }
            focused.then(|| CursorSpot {
                x: rect.x + i32::try_from(caret_x).unwrap_or(0),
                y: rect.y + i32::try_from(caret_y).unwrap_or(0),
                visible: true,
            })
        }
        Control::Image { image } => {
            if context.has_color {
                let list = rustnative_core::DrawList::new().image(
                    image.clone(),
                    rustnative_core::RectF::new(
                        0.0,
                        0.0,
                        f32::from(u16::try_from(node.rect.size().width).unwrap_or(u16::MAX)),
                        f32::from(u16::try_from(node.rect.size().height).unwrap_or(u16::MAX)),
                    ),
                );
                let _ = rasterize(&list, rect, context.mapping, to);
            } else {
                let name = node.name.clone().unwrap_or_else(|| "image".to_owned());
                to.print(rect.x, y, &format!("[{name}]"), base);
            }
            None
        }
        _ => None,
    }
}
