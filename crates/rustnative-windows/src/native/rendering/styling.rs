//! A node's resolved visual style, realized as owned GDI resources.
//!
//! Two things live here, both concerned with the same question — "what GDI
//! objects does painting this node need, and who frees them?":
//!
//! - [`ControlStyle`], the per-node bundle of colors, brush, and font. Its
//!   brush and font are shared with every other style that uses the same
//!   ones ([`GdiPool`]) and freed with the last of them, so a style change
//!   or a node removal cannot leak one.
//! - [`StyleCache`], the renderer's map from node to realized style, plus
//!   the transient interaction state (hover/press/focus) that feeds style
//!   resolution.
//! - [`dc_brush`], which container windows paint their own background and
//!   border with, creating no GDI object at all.

use std::collections::HashMap;
use std::hash::Hash;
use std::rc::{Rc, Weak};

#[cfg(test)]
use rustnative_core::VisualStyle;
use rustnative_core::{
    Color, ControlState, Locale, NodeId, ResolvedStyle, StyleOverride, Theme, Typography,
};
use rustnative_style::family::{FontFamily, first_family};
use windows_sys::Win32::Foundation::{COLORREF, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    CreateFontIndirectW, CreateSolidBrush, DC_BRUSH, DEFAULT_CHARSET, DEFAULT_PITCH,
    DEFAULT_QUALITY, DeleteObject, FF_DONTCARE, GetStockObject, GetSysColor, HBRUSH, HDC, HFONT,
    HGDIOBJ, LOGFONTW, OUT_DEFAULT_PRECIS, SetDCBrushColor,
};

use crate::native::win32::{best_effort, informational};

/// Cached GDI resources realizing one node's fully resolved `VisualStyle`.
///
/// Kept alive for as long as the node exists so `WM_CTLCOLOR*` handlers can
/// hand back a stable brush on every repaint, and explicitly torn down
/// (never left as a bare GDI handle leak) when the node's style changes or
/// the node is removed.
#[derive(Debug)]
pub(crate) struct ControlStyle {
    pub(crate) foreground: COLORREF,
    pub(crate) background: COLORREF,
    pub(crate) background_brush: HBRUSH,
    pub(crate) font: HFONT,
    /// The resolved border colour, if one is set — drawn by a container
    /// (`rendering::shape`), not by a native control.
    pub(crate) border: Option<COLORREF>,
    /// The resolved corner radius — a container's window region.
    pub(crate) radius: u16,
    /// Keeps the shared brush and font alive while this style is realized.
    _shared: Vec<Rc<Shared>>,
}

/// A GDI object shared by every realized style that uses it, deleted when
/// the last of them lets go.
#[derive(Debug)]
pub(crate) struct Shared(HGDIOBJ);

impl Drop for Shared {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a GDI object this value exclusively owns (every user
            // holds it through the one `Rc`), deleted once.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// Fonts and brushes by what they are, so forty labels in one font share
/// one `HFONT` rather than creating forty — which cost a third of a
/// millisecond and a GDI handle per control at startup (`PLAN.md`
/// Milestone 42's startup budget).
#[derive(Debug, Default)]
pub(crate) struct GdiPool {
    fonts: HashMap<(String, u16, u16, u32), Weak<Shared>>,
    brushes: HashMap<COLORREF, Weak<Shared>>,
}

impl GdiPool {
    fn shared<K: Eq + Hash>(
        objects: &mut HashMap<K, Weak<Shared>>,
        key: K,
        create: impl FnOnce() -> HGDIOBJ,
    ) -> Rc<Shared> {
        if let Some(shared) = objects.get(&key).and_then(Weak::upgrade) {
            return shared;
        }
        objects.retain(|_, object| object.strong_count() > 0);
        let shared = Rc::new(Shared(create()));
        // A failed creation is not remembered: the next style tries again.
        if !shared.0.is_null() {
            objects.insert(key, Rc::downgrade(&shared));
        }
        shared
    }

    fn brush(&mut self, color: COLORREF) -> Rc<Shared> {
        // SAFETY: `CreateSolidBrush` takes a plain `COLORREF` and no
        // pointers; a null return (handle exhaustion) is not remembered.
        Self::shared(&mut self.brushes, color, || unsafe { CreateSolidBrush(color) } as HGDIOBJ)
    }

    fn font(&mut self, typography: &Typography, scale: f32) -> Rc<Shared> {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a text scale in thousandths, small and positive"
        )]
        let milli = (scale * 1_000.0).round().max(0.0) as u32;
        let key = (typography.family.clone(), typography.size, typography.weight, milli);
        Self::shared(&mut self.fonts, key, || create_font(typography, scale) as HGDIOBJ)
    }
}

impl ControlStyle {
    /// Realizes a node's already theme-resolved style as GDI resources.
    ///
    /// Taking a [`ResolvedStyle`] rather than a bare `VisualStyle` is the
    /// point: holding one is proof that theme resolution happened, so this
    /// function cannot be handed a raw application override by mistake and
    /// paint a control with every themed property missing (standards audit
    /// P2.28). Any component still unset after resolution — which only
    /// happens for a snapshot that skipped theming entirely — falls back to
    /// the corresponding system color, so a control is never left unpainted.
    pub(crate) fn resolve(
        resolved: &ResolvedStyle,
        kind: rustnative_core::NodeKind,
        host: HostSettings,
        pool: &mut GdiPool,
    ) -> Self {
        let style = resolved.properties();
        // SAFETY: `GetSysColor` takes a documented system-color index
        // constant and no pointer arguments; it cannot fail (an
        // unrecognized index simply returns black).
        let foreground = style
            .foreground_override()
            .map_or_else(|| unsafe { GetSysColor(COLOR_WINDOWTEXT) }, color_ref);
        // SAFETY: same as above.
        let background = style
            .background_override()
            .map_or_else(|| unsafe { GetSysColor(COLOR_WINDOW) }, color_ref);
        // High contrast: the system's colours for the control's role, over
        // anything the theme or the application chose — what the system's
        // own controls do.
        let (foreground, background) = if host.high_contrast {
            let (text, back) = match kind {
                rustnative_core::NodeKind::Button | rustnative_core::NodeKind::TabBar => {
                    (COLOR_BTNTEXT, COLOR_BTNFACE)
                }
                _ => (COLOR_WINDOWTEXT, COLOR_WINDOW),
            };
            // SAFETY: `GetSysColor` takes a documented index and no
            // pointers.
            unsafe { (GetSysColor(text), GetSysColor(back)) }
        } else {
            (foreground, background)
        };
        let brush = pool.brush(background);
        let font =
            style.typography_override().map(|typography| pool.font(typography, host.text_scale));
        let border = style.border_override().map(color_ref);
        let radius = style.border_radius_override().unwrap_or(0);

        Self {
            foreground,
            background,
            background_brush: brush.0 as HBRUSH,
            font: font.as_ref().map_or(std::ptr::null_mut(), |font| font.0 as HFONT),
            border,
            radius,
            _shared: std::iter::once(brush).chain(font).collect(),
        }
    }
}

fn color_ref(color: Color) -> COLORREF {
    u32::from(color.red) | u32::from(color.green) << 8 | u32::from(color.blue) << 16
}

/// The face GDI is asked for: the generic families (`system-ui`, `serif`,
/// `monospace`, as style resolution names them) map to the Windows faces
/// that stand for them — the approximation `rustnative_style::WINDOWS`
/// records for `font-family`. Only a generic family is mapped: a named
/// font, `"serif"` included, is the face name GDI is given.
pub(crate) fn face_name(family: &str) -> String {
    match first_family(family) {
        None | Some(FontFamily::Generic("system-ui" | "sans-serif" | "ui-sans-serif")) => {
            "Segoe UI".to_owned()
        }
        Some(FontFamily::Generic("serif" | "ui-serif")) => "Cambria".to_owned(),
        Some(FontFamily::Generic("monospace" | "ui-monospace")) => "Consolas".to_owned(),
        Some(FontFamily::Generic(other)) => other.to_owned(),
        Some(FontFamily::Named(name)) => name,
    }
}

/// A typography's pixel height at `scale`, rounded half away from zero.
pub(crate) fn scaled_height(typography: &Typography, scale: f32) -> i32 {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a font size times a text scale, far inside i32's range"
    )]
    let height = (f32::from(typography.size) * scale).round() as i32;
    height.max(1)
}

pub(crate) fn create_font(typography: &Typography, scale: f32) -> HFONT {
    let mut face_name = [0u16; 32];
    let encoded: Vec<u16> = self::face_name(&typography.family).encode_utf16().take(31).collect();
    face_name[..encoded.len()].copy_from_slice(&encoded);

    // A negative `lfHeight` asks GDI for a character height rather than a
    // cell height, which is what the framework's `Typography::size` is
    // meant to represent; `scale` carries the text scale and the window's
    // DPI scale, so the height is in device pixels.
    let logfont = LOGFONTW {
        lfHeight: -scaled_height(typography, scale),
        lfWidth: 0,
        lfEscapement: 0,
        lfOrientation: 0,
        lfWeight: i32::from(typography.weight),
        lfItalic: 0,
        lfUnderline: 0,
        lfStrikeOut: 0,
        lfCharSet: DEFAULT_CHARSET,
        lfOutPrecision: OUT_DEFAULT_PRECIS,
        lfClipPrecision: CLIP_DEFAULT_PRECIS,
        lfQuality: DEFAULT_QUALITY,
        lfPitchAndFamily: DEFAULT_PITCH | FF_DONTCARE,
        lfFaceName: face_name,
    };

    // SAFETY: `logfont` is a fully initialized `LOGFONTW`, exclusively
    // borrowed for the duration of this call; `lfFaceName` is a
    // fixed-size array already null-terminated by construction
    // (`face_name` starts zeroed and only `encoded.len()` of its 32
    // slots, at most 31, are overwritten above).
    unsafe { CreateFontIndirectW(&raw const logfont) }
}

/// The renderer's realized styles, plus the transient interaction state
/// that selects which `ControlState` variant of a node's style applies.
///
/// Interaction state is deliberately *not* part of the declarative tree:
/// hovering a button must repaint it without rerendering the component that
/// produced it. Keeping both halves here means the "which style does this
/// node currently show?" question has exactly one owner.
#[derive(Debug, Default)]
pub(crate) struct StyleCache {
    realized: HashMap<NodeId, ControlStyle>,
    interaction: HashMap<NodeId, ControlState>,
    theme: Theme,
    host: HostSettings,
    locale: Locale,
    /// The window's DPI: fonts are realized at their logical size times
    /// its scale (`native::dpi`), so text fills the room layout made.
    dpi: u32,
    pool: GdiPool,
}

/// The system settings every realized style follows without application
/// code (Milestone 41's fidelity guarantees).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HostSettings {
    /// High contrast is on: controls take the system's colours.
    pub(crate) high_contrast: bool,
    /// The person's text scale: every font is this much larger.
    pub(crate) text_scale: f32,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self { high_contrast: false, text_scale: 1.0 }
    }
}

impl StyleCache {
    /// The realized style for `id`, if one has been applied.
    ///
    /// Read from the `WM_CTLCOLOR*` handler on every repaint, which is why
    /// the realized brush and colors are kept rather than re-resolved.
    pub(crate) fn get(&self, id: NodeId) -> Option<&ControlStyle> {
        self.realized.get(&id)
    }

    /// Replaces the theme every subsequent resolution is based on.
    pub(crate) fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// The text scale fonts are realized at.
    pub(crate) fn text_scale(&self) -> f32 {
        self.host.text_scale
    }

    /// Records the language text is drawn for; returns whether it changed.
    pub(crate) fn set_locale(&mut self, locale: Locale) -> bool {
        let changed = self.locale != locale;
        self.locale = locale;
        changed
    }

    /// The language text is drawn for.
    pub(crate) const fn locale(&self) -> &Locale {
        &self.locale
    }

    /// Records the window's DPI; returns whether it changed (every realized
    /// font must then be realized again).
    pub(crate) fn set_dpi(&mut self, dpi: u32) -> bool {
        let changed = self.dpi != dpi;
        self.dpi = dpi;
        changed
    }

    /// Records the system settings styles follow; returns whether they
    /// changed (every realized style must then be realized again).
    pub(crate) fn set_host_settings(&mut self, host: HostSettings) -> bool {
        let changed = self.host != host;
        self.host = host;
        changed
    }

    /// Resolves and stores `id`'s style for the given node kind, override,
    /// and disabled flag, returning the realized resources.
    ///
    /// Also returns the style this one replaces. The control still names
    /// its font until it is sent the new one, so the caller drops the old
    /// style only then: dropping it frees the font (L6-F27).
    pub(crate) fn realize(
        &mut self,
        id: NodeId,
        kind: rustnative_core::NodeKind,
        style_override: &StyleOverride,
        disabled: bool,
    ) -> (&ControlStyle, Option<ControlStyle>) {
        let state = if disabled {
            ControlState::Disabled
        } else {
            self.interaction.get(&id).copied().unwrap_or(ControlState::Normal)
        };
        // Fonts at the person's text scale and the window's DPI.
        #[allow(clippy::cast_possible_truncation, reason = "a DPI scale, between 1 and 5")]
        let dpi_scale = crate::native::dpi::scale(self.dpi) as f32;
        let host = HostSettings { text_scale: self.host.text_scale * dpi_scale, ..self.host };
        let resolved = ControlStyle::resolve(
            &self.theme.resolve(kind, state, style_override),
            kind,
            host,
            &mut self.pool,
        );
        let retired = self.realized.insert(id, resolved);
        (&self.realized[&id], retired)
    }

    /// Records `id`'s live interaction state, returning whether it changed
    /// (and therefore whether the node needs restyling).
    pub(crate) fn set_interaction(&mut self, id: NodeId, state: ControlState) -> bool {
        let previous = self.interaction.get(&id).copied().unwrap_or(ControlState::Normal);
        if previous == state {
            return false;
        }
        if state == ControlState::Normal {
            self.interaction.remove(&id);
        } else {
            self.interaction.insert(id, state);
        }
        true
    }

    /// Forgets `id`, returning the style its control still uses, to be
    /// dropped once the control is destroyed or given another.
    #[must_use]
    pub(crate) fn forget(&mut self, id: NodeId) -> Option<ControlStyle> {
        self.interaction.remove(&id);
        self.realized.remove(&id)
    }

    /// Drops interaction state for every node no longer in the tree.
    ///
    /// Realized styles are pruned by `forget` on the removal path instead,
    /// since a `TreeOp::Remove` names the node explicitly; interaction
    /// state can also be left behind by a node that vanished without one
    /// (a whole subtree replaced at once), so it is swept here.
    pub(crate) fn retain_interaction(&mut self, keep: impl Fn(NodeId) -> bool) {
        self.interaction.retain(|id, _| keep(*id));
    }
}

/// The system's own brush that paints with whatever colour its device
/// context names, set to `color` in `hdc`.
///
/// Containers paint through this rather than through brushes of their own:
/// a brush kept per colour grows with every colour ever painted, and each
/// frame of a colour transition, each cell of a heat map, is a new one
/// (L6-F26). There is nothing here to keep, share, or free.
pub(crate) fn dc_brush(hdc: HDC, color: COLORREF) -> HBRUSH {
    // SAFETY: `hdc` is a device context the caller is painting into, or a
    // dead one, which the call refuses; a stock object needs no freeing.
    unsafe {
        informational(SetDCBrushColor(hdc, color));
        GetStockObject(DC_BRUSH)
    }
}

/// Makes `hwnd` translucent, or fully opaque again.
///
/// Opacity is realized as a layered window, which is what lets a node fade
/// *with its content* — including native controls inside it — rather than
/// by painting over anything. Layered **child** windows need the
/// application to declare Windows 8 or later support in its manifest
/// (Milestone 32 embeds one; this crate's own tests embed one through
/// `build.rs`). Without that declaration Windows refuses the style, which
/// is why this is best effort: the node stays opaque, and nothing else
/// about it changes.
pub(crate) fn set_opacity(hwnd: HWND, opacity: f32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
        WS_EX_LAYERED,
    };

    // SAFETY: `hwnd` is a live window owned by this renderer's registry;
    // `GWL_EXSTYLE` is a documented, always-valid index.
    let current = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    // `WS_EX_LAYERED` is a single fixed style bit, far below `isize::MAX`.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "`WS_EX_LAYERED` is a fixed style bit well below `isize::MAX`"
    )]
    let layered = WS_EX_LAYERED as isize;
    let opaque = opacity >= 1.0;
    let next = if opaque { current & !layered } else { current | layered };
    if next != current {
        // SAFETY: as above; only the documented `WS_EX_LAYERED` bit is
        // toggled, and `SetWindowLongPtrW` returns the previous value
        // rather than a status.
        informational(unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next) });
    }
    if opaque {
        return;
    }
    // 0..=255, the range `LWA_ALPHA` takes.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0.0..=1.0 and scaled, so always within u8"
    )]
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    // SAFETY: `hwnd` carries `WS_EX_LAYERED` (set just above); a zero color
    // key is unused with `LWA_ALPHA`.
    let applied = unsafe { SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) } != 0;
    best_effort(applied, "SetLayeredWindowAttributes", "the node stays opaque");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_style_drop_frees_every_gdi_handle_it_created() {
        // Two earlier attempts to verify this synchronously both turned
        // out to be unreliable instruments rather than evidence of a real
        // leak: comparing `GetGuiResources(GR_GDIOBJECTS)` before/after
        // (it didn't move even right after a single create), and reading
        // `GetObjectType` on a handle immediately after `DeleteObject`
        // (a from-scratch standalone binary — see
        // `examples/gdi-font-diagnostic` — showed it reporting a brush as
        // still "valid" right after a `DeleteObject` call that itself
        // reported success, even though that same brush read back as
        // freed, by the identical check, inside `cargo test`'s process).
        // `DeleteObject`'s own return value was the one signal that never
        // once contradicted itself: success, every handle, every trial,
        // every environment.
        //
        // So this stops reading Windows' internal handle state back out
        // immediately after freeing it, and instead runs past the point
        // where a real per-call leak becomes physically undeniable:
        // Windows' default per-process GDI object quota
        // (`GDIProcessHandleQuota`) is 10,000 handles. If
        // `ControlStyle::drop` actually leaked a handle per style,
        // `CreateSolidBrush`/`CreateFontIndirectW` would start returning
        // null well before this loop finishes — a signal with no caching
        // or timing ambiguity, since a null pointer isn't a stale read.
        const ITERATIONS: u32 = 12_000;
        for i in 0..ITERATIONS {
            let style =
                ResolvedStyle::new(
                    VisualStyle::default().background(Color::rgb(10, 20, 30)).typography(
                        Typography { family: "Segoe UI".to_owned(), size: 14, weight: 700 },
                    ),
                    ControlState::Normal,
                );
            let resolved = ControlStyle::resolve(
                &style,
                rustnative_core::NodeKind::Label,
                HostSettings::default(),
                &mut GdiPool::default(),
            );
            assert!(
                !resolved.background_brush.is_null(),
                "brush creation failed on iteration {i} of {ITERATIONS} — consistent with a \
                 real per-call handle leak exhausting the process's GDI quota"
            );
            assert!(
                !resolved.font.is_null(),
                "font creation failed on iteration {i} of {ITERATIONS} — consistent with a \
                 real per-call handle leak exhausting the process's GDI quota"
            );
            drop(resolved);
        }
    }

    #[test]
    fn styles_share_one_font_and_brush_and_free_them_with_the_last() {
        let mut pool = GdiPool::default();
        let style = ResolvedStyle::new(
            VisualStyle::default().background(Color::rgb(1, 2, 3)).typography(Typography {
                family: "Segoe UI".to_owned(),
                size: 14,
                weight: 400,
            }),
            ControlState::Normal,
        );
        let resolve = |pool: &mut GdiPool| {
            let label = rustnative_core::NodeKind::Label;
            ControlStyle::resolve(&style, label, HostSettings::default(), pool)
        };
        let (first, second) = (resolve(&mut pool), resolve(&mut pool));
        assert_eq!(first.font, second.font);
        assert_eq!(first.background_brush, second.background_brush);
        let live =
            |pool: &GdiPool| pool.fonts.values().filter(|font| font.strong_count() > 0).count();
        drop(first);
        assert_eq!(live(&pool), 1, "still used by the second style");
        drop(second);
        assert_eq!(live(&pool), 0, "freed with the last style that used it");
    }

    #[test]
    fn control_style_resolve_falls_back_to_system_colors_when_unset() {
        let style = ResolvedStyle::new(VisualStyle::default(), ControlState::Normal);
        let resolved = ControlStyle::resolve(
            &style,
            rustnative_core::NodeKind::Label,
            HostSettings::default(),
            &mut GdiPool::default(),
        );
        // No typography override was set, so no font handle should have
        // been created — the renderer falls back to the control's
        // default system font instead.
        assert!(resolved.font.is_null());
        assert!(!resolved.background_brush.is_null());
    }

    // L6-F26: one brush per colour, kept for good, ran the process out of
    // GDI objects; so the colours are what this varies.
    #[test]
    fn painting_ever_new_colours_creates_no_gdi_objects() {
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, GetDCBrushColor};
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        let _exclusive = crate::native::harness::exclusive();
        // SAFETY: a memory device context, deleted below.
        let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        // SAFETY: the current process's pseudo-handle; no pointers.
        let objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let before = objects();
        for color in 0..2_000 {
            assert!(!dc_brush(hdc, color).is_null());
            // SAFETY: the live context above.
            assert_eq!(unsafe { GetDCBrushColor(hdc) }, color, "painted in the colour asked for");
        }
        // Other tests create and free a few at the same time.
        let grown = objects().saturating_sub(before);
        assert!(grown < 1_000, "{grown} more GDI objects after 2000 colours");
        // SAFETY: created above; deleted once.
        unsafe { DeleteDC(hdc) };
    }

    #[test]
    fn interaction_state_reports_only_real_transitions() {
        let mut cache = StyleCache::default();
        let id = NodeId::from_key("button");
        assert!(!cache.set_interaction(id, ControlState::Normal), "Normal is the default");
        assert!(cache.set_interaction(id, ControlState::Hovered));
        assert!(!cache.set_interaction(id, ControlState::Hovered), "no change, no restyle");
        assert!(cache.set_interaction(id, ControlState::Normal), "back to default is a change");
    }
}

#[cfg(test)]
mod face_name_tests {
    use super::face_name;

    // U31 fix round 4: one family parser; only a generic family is mapped.
    #[test]
    fn only_a_generic_family_is_mapped_to_a_windows_face() {
        assert_eq!(face_name("serif"), "Cambria");
        assert_eq!(face_name("ui-monospace, Consolas"), "Consolas");
        assert_eq!(face_name(r#""serif""#), "serif");
        assert_eq!(face_name(r#""A, B", serif"#), "A, B");
        assert_eq!(face_name(r"It\'s"), "It's");
        assert_eq!(face_name(""), "Segoe UI");
    }
}
