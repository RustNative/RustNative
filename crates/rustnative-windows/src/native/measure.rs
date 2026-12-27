//! Intrinsic (content-driven) size measurement using real GDI text metrics.
//!
//! This is the Windows implementation of `rustnative_core`'s
//! [`IntrinsicMeasurer`] seam: the layout engine asks "how large does this
//! label's own content want to be?" and this answers with what the system
//! font actually measures, rather than the character-count heuristic
//! `DefaultIntrinsicMeasurer` falls back to.
//!
//! Measurement is the *only* thing here. The GDI resources that realize a
//! node's colors and font live in `super::rendering::styling`, which owns
//! their lifetime — see that subsystem's `mod.rs` for why measuring text and
//! owning brushes are separate responsibilities.

use rustnative_core::{IntrinsicMeasurer, NodeKind, Size, Typography};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, DrawTextW, GetDC, HGDIOBJ, ReleaseDC, SelectObject,
};

use super::win32::best_effort;

/// Measures text against a real device context for one window, so a label's
/// intrinsic size reflects the font that will actually draw it.
pub(crate) struct WindowsIntrinsicMeasurer {
    pub(crate) window: HWND,
    /// The text scale fonts are realized at, so text measures in the font
    /// that will draw it.
    pub(crate) text_scale: f32,
    /// The window's DPI: text is measured in the device-pixel font that will
    /// draw it and reported in logical pixels (`native::dpi`).
    pub(crate) dpi: u32,
}

thread_local! {
    /// Fonts for measuring, by family, size, weight, and scale (in
    /// thousandths): a handful for most applications, and never more than
    /// [`FONTS_KEPT`] (L6-F29).
    static FONTS: std::cell::RefCell<std::collections::HashMap<(String, u16, u16, u32), isize>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// How many measuring fonts are kept; then they are freed and made anew. An
/// application that animates a font's size asks for one after another.
const FONTS_KEPT: usize = 64;

/// What a measurement depends on: the kind (its padding and wrapping), the
/// text, the width it may take, the font, and the text scale.
type MeasureKey = (NodeKind, String, Option<i32>, Option<(String, u16, u16)>, u32);

/// Measurements are kept up to this many; then the cache starts over.
const MEASUREMENTS_KEPT: usize = 8_192;

thread_local! {
    /// Measurements already taken. Measuring is a pure function of its
    /// key — a font measures a string the same way every time — and a
    /// relayout asks for the same few hundred again (the budget scenario
    /// found each costing a device context and a `DrawTextW`, 20 ms a
    /// relayout for a form of forty rows; `PLAN.md` Milestone 42).
    static MEASUREMENTS: std::cell::RefCell<std::collections::HashMap<MeasureKey, Size>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn text_scale_milli(scale: f32) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a text scale in thousandths, small and positive"
    )]
    let milli = (scale * 1_000.0).round().max(0.0) as u32;
    milli
}

fn measuring_font(typography: &Typography, scale: f32) -> HGDIOBJ {
    let key =
        (typography.family.clone(), typography.size, typography.weight, text_scale_milli(scale));
    FONTS.with(|fonts| {
        let mut fonts = fonts.borrow_mut();
        if fonts.len() >= FONTS_KEPT && !fonts.contains_key(&key) {
            for (_, font) in fonts.drain() {
                // SAFETY: a font of this cache, selected into no device
                // context: each measurement puts the context's own back.
                let deleted = unsafe { DeleteObject(font as HGDIOBJ) } != 0;
                best_effort(deleted || font == 0, "DeleteObject(font)", "one font leaks");
            }
        }
        *fonts
            .entry(key)
            .or_insert_with(|| super::rendering::styling::create_font(typography, scale) as isize)
    }) as HGDIOBJ
}

impl IntrinsicMeasurer for WindowsIntrinsicMeasurer {
    /// Text is measured at the text scale and the DPI; nothing else changes
    /// what this measurer answers for the same node.
    fn revision(&self) -> u64 {
        (u64::from(self.dpi) << 32) | u64::from(self.text_scale.to_bits())
    }

    /// `DrawTextW`, which draws every label and button here, breaks between
    /// words and between full-width characters, and cuts off the end of a
    /// word wider than its line.
    fn breaks_inside_words(&self) -> bool {
        false
    }

    fn measure_foreign(&self, kind: &str) -> Size {
        super::foreign::preferred_size(kind).unwrap_or(Size::new(0, 0))
    }

    fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
        self.measure_styled(kind, text, max_width, None)
    }

    fn measure_styled(
        &self,
        kind: NodeKind,
        text: Option<&str>,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        let key = (
            kind,
            text.unwrap_or_default().to_owned(),
            max_width,
            typography
                .map(|typography| (typography.family.clone(), typography.size, typography.weight)),
            text_scale_milli(self.text_scale * self.dpi_scale()),
        );
        if let Some(size) = MEASUREMENTS.with(|cache| cache.borrow().get(&key).copied()) {
            return size;
        }
        let size = self.measure_uncached(kind, text, max_width, typography);
        MEASUREMENTS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= MEASUREMENTS_KEPT {
                cache.clear();
            }
            cache.insert(key, size);
        });
        size
    }
}

impl WindowsIntrinsicMeasurer {
    #[allow(clippy::cast_possible_truncation, reason = "a DPI scale, between 1 and 5")]
    fn dpi_scale(&self) -> f32 {
        crate::native::dpi::scale(self.dpi) as f32
    }

    fn measure_uncached(
        &self,
        kind: NodeKind,
        text: Option<&str>,
        max_width: Option<i32>,
        typography: Option<&Typography>,
    ) -> Size {
        const DT_WORDBREAK: u32 = 0x0000_0010;
        const DT_CALCRECT: u32 = 0x0000_0400;
        // `&` is drawn, by every control this backend creates, not read as
        // the mark of a shortcut (L6-F29).
        const DT_NOPREFIX: u32 = 0x0000_0800;

        let text = text.unwrap_or_default();
        if text.is_empty() {
            return Size::new(
                match kind {
                    NodeKind::Button => 24,
                    _ => 1,
                },
                32,
            );
        }

        // SAFETY: `self.window` is a live HWND owned by this measurer for
        // its whole lifetime; a null return (checked below) is
        // `GetDC`'s documented failure signal.
        let hdc = unsafe { GetDC(self.window) };
        if hdc.is_null() {
            return Size::new(1, 32);
        }

        // Measured in the font that will draw it — the node's own, or the
        // default the theme gives text — at the person's text scale.
        let font = measuring_font(
            &typography.cloned().unwrap_or_default(),
            self.text_scale * self.dpi_scale(),
        );
        // Measured in device pixels, at the window's DPI; reported in
        // logical ones, rounded up so nothing measured is clipped.
        let device = |value: i32| crate::native::dpi::to_device(value, self.dpi);
        let logical = |value: i32| crate::native::dpi::to_logical_ceil(value, self.dpi);
        let previous = if font.is_null() {
            std::ptr::null_mut()
        } else {
            // SAFETY: `hdc` is the live DC just obtained; `font` is a live
            // font this module keeps; the previous object is restored below.
            unsafe { SelectObject(hdc, font) }
        };

        let text_wide = super::util::wide(text);
        let padding = match kind {
            NodeKind::Button | NodeKind::TextInput => 24,
            // Each tab has its own padding; the labels arrive joined with
            // wide gaps (see the core snapshot), so a little more covers
            // the strip's own frame.
            NodeKind::TabBar => 32,
            NodeKind::Label
            | NodeKind::Control
            | NodeKind::Column
            | NodeKind::Row
            | NodeKind::Canvas
            | NodeKind::Surface => 0,
        };
        // `i32::MAX / 4` rather than `i32::MAX`: `DrawTextW` computes a
        // bounding box by adding to these bounds, so leaving three quarters
        // of the range as headroom keeps the arithmetic inside GDI from
        // overflowing on a pathologically long single line.
        let available_width =
            max_width.map_or(i32::MAX / 4, |width| device((width - padding).max(1)));
        let mut rect = RECT { left: 0, top: 0, right: available_width, bottom: i32::MAX / 4 };
        let flags = DT_CALCRECT
            | DT_NOPREFIX
            | if matches!(kind, NodeKind::Label) && max_width.is_some() { DT_WORDBREAK } else { 0 };

        // SAFETY: `hdc` was just validated non-null and is still owned by
        // this call (not yet released); `text_wide` is a NUL-terminated
        // wide buffer, matching the `-1`-length-means-NUL-terminated
        // contract; `rect` is a valid, exclusively borrowed `RECT` for
        // `DrawTextW` to write the calculated bounds into with
        // `DT_CALCRECT`.
        let measured = unsafe { DrawTextW(hdc, text_wide.as_ptr(), -1, &raw mut rect, flags) };
        if !previous.is_null() {
            // SAFETY: restores the DC's own font before it is released.
            unsafe { SelectObject(hdc, previous) };
        }
        // SAFETY: `hdc` was obtained from `GetDC(self.window)` above and
        // is released here exactly once, pairing that call as its
        // documented contract requires.
        let released = unsafe { ReleaseDC(self.window, hdc) } != 0;
        // Best effort *only* because there is nothing to report it to: a
        // genuinely failed release would leak a device context from the
        // system's small common cache, so it is asserted in debug builds
        // rather than passed over.
        best_effort(released, "ReleaseDC", "a leaked DC would exhaust the common cache");

        if measured == 0 {
            return Size::new(1, 32);
        }

        // Both `.max(1)` calls also bound the subtraction: `DrawTextW` with
        // `DT_CALCRECT` writes a normalized rectangle, so `right >= left`
        // and `bottom >= top`, and neither difference can exceed the
        // `i32::MAX / 4` bounds given above.
        let width = (logical(rect.right - rect.left) + padding).max(1);
        let height = logical(rect.bottom - rect.top).max(1);
        // `.max(1)` above guarantees both are positive, so the cast to an
        // unsigned `Size` cannot actually lose a sign — clippy's
        // `cast_sign_loss` can't see that guarantee through `.max`, so it
        // is named explicitly here rather than left for a reader to
        // re-derive.
        #[expect(clippy::cast_sign_loss, reason = "`.max(1)` above keeps both positive")]
        Size::new(width as u32, height as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::test_support::TestWindow;

    #[test]
    fn measuring_empty_text_does_not_touch_the_device_context() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let size = measurer.measure(NodeKind::Label, None, None);
        assert!(size.width > 0 && size.height > 0, "even an empty label reserves some space");
    }

    #[test]
    fn measuring_more_text_never_produces_a_narrower_result() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let short = measurer.measure(NodeKind::Label, Some("Hi"), None);
        let long = measurer.measure(
            NodeKind::Label,
            Some("This is a substantially longer piece of label text"),
            None,
        );
        assert!(
            long.width >= short.width,
            "real GDI measurement of longer text must not report a narrower box \
             (short={short:?}, long={long:?})"
        );
    }

    #[test]
    fn measuring_respects_a_max_width_constraint_for_wrapping_kinds() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let long_text = "word ".repeat(40);
        let unconstrained = measurer.measure(NodeKind::Label, Some(&long_text), None);
        let constrained = measurer.measure(NodeKind::Label, Some(&long_text), Some(80));
        assert!(
            constrained.width <= unconstrained.width,
            "constraining max_width must not report a wider result than unconstrained \
             (constrained={constrained:?}, unconstrained={unconstrained:?})"
        );
    }

    #[test]
    fn measuring_a_pathologically_long_line_stays_within_the_coordinate_domain() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let huge = "x".repeat(100_000);
        let size = measurer.measure(NodeKind::Label, Some(&huge), None);
        assert!(size.width > 0, "an enormous single line still measures to a usable width");
        assert!(size.height > 0);
    }

    // U51c second review 3: layout learns how narrow a text can be from its
    // words, a word to a line, and that no word is broken here.
    #[test]
    fn words_a_line_each_measure_as_wide_as_the_widest() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let width = |text: &str, max| measurer.measure(NodeKind::Label, Some(text), max).width;
        let widest = width("WWWWWWWW", None);
        assert!(widest > width("iiiiiiiiii", None));
        assert_eq!(width("iiiiiiiiii\nWWWWWWWW\nll", None), widest);
        assert!(!measurer.breaks_inside_words());
        assert_eq!(width("ll iiiiiiiiii WWWWWWWW", Some(1)), widest, "the word is not broken");
    }

    // U51c third review 2 and its run on Windows: layout keeps text without
    // spaces as wide as 12 of its characters, which cuts it off where
    // `DrawTextW` does not break it.
    #[test]
    fn text_without_spaces_is_never_narrower_than_it_is_drawn() {
        use rustnative_core::{LayoutEngine, Node, NodeId, TreeSnapshot};

        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let width = |text: &str, max| measurer.measure(NodeKind::Label, Some(text), max).width;
        let (mut cut, mut whole) = (Vec::new(), Vec::new());
        for (script, text) in [
            ("Chinese", "漢字"),
            ("Japanese", "ひらがなカタカナ"),
            ("half-width katakana", "ｶﾀｶﾅﾓｼﾞ"),
            ("full-width Latin", "ＡＢＣＤ"),
            ("full-width signs", "￠￡￥"),
            ("Thai", "ภาษาไทยง่ายมาก"),
            ("Lao", "ພາສາລາວງ່າຍຫຼາຍ"),
            ("Khmer", "ភាសាខ្មែរងាយស្រួល"),
            ("Burmese", "မြန်မာစာလွယ်ကူသည်"),
            ("Tibetan", "བོད་ཡིག་ནི་ལས་སླ་པོ་"),
        ] {
            let text = text.repeat(12);
            // In a row with no room for it, it is as narrow as it ever is.
            let children = [Node::label("text", &text), Node::button("open", "Open")];
            let snapshot = TreeSnapshot::from_node(&Node::row("row", children)).unwrap();
            let rects = LayoutEngine::new().layout_with(&snapshot, Size::new(40, 400), &measurer);
            let given = rects[&NodeId::from_key("text")].width;
            let drawn = width(&text, Some(given));
            if i64::from(drawn) > i64::from(given) {
                cut.push(format!("{script}: {drawn} wide in {given}"));
            }
            if i64::from(given) >= i64::from(width(&text, None)) {
                whole.push(script);
            }
        }
        assert!(
            cut.is_empty(),
            "`DrawTextW` cuts these off; `is_written_without_spaces` (layout/engine.rs) must \
             count them as whole words: {cut:#?}"
        );
        // And what it does break makes room for what is beside it.
        for script in ["Chinese", "Japanese", "Thai", "Burmese"] {
            assert!(!whole.contains(&script), "{script} is kept in one line");
        }
    }

    // U51c third review 2: a closed combo box takes the height of its font
    // and its own frame, whatever height it is given.
    #[test]
    fn a_select_is_given_the_height_the_combo_box_takes() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MoveWindow, SendMessageW, WM_SETFONT};

        use rustnative_core::Control;
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let items = vec!["one".to_owned(), "two".to_owned()];
        let select = Control::Select { options: items, selected: Some(0) };
        let mut wrong = Vec::new();
        for size in [Typography::default().size, 20, 40] {
            let typography = Typography { size, ..Typography::default() };
            let line = measurer.measure_styled(NodeKind::Label, Some("0"), None, Some(&typography));
            let given = measurer.measure_control(&select, None, Some(&typography));
            let (combo, _) = super::super::rendering::native_controls::create(&select, window.hwnd)
                .expect("a combo box");
            let font = measuring_font(&typography, 1.0);
            let (width, height) = (given.width.cast_signed(), given.height.cast_signed());
            // SAFETY: a live window of this thread, and a font the cache of
            // this module keeps.
            let moved = unsafe {
                SendMessageW(combo, WM_SETFONT, font as usize, 1);
                MoveWindow(combo, 0, 0, width, height, 1)
            };
            assert_ne!(moved, 0, "the combo box took its place");
            let rect = crate::native::util::window_rect(combo).expect("its rectangle");
            let real = rect.bottom - rect.top;
            // Never over what is below it, nor with a gap to it.
            if !(height - 2..=height).contains(&real) {
                wrong.push(format!(
                    "font {size}: given {height}, takes {real}, its line is {}",
                    line.height
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    // U51c second review 4: these were as high in every font.
    #[test]
    fn a_control_of_lines_is_as_high_as_they_are_in_its_font() {
        use rustnative_core::Control;
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let large = Typography { size: 40, ..Typography::default() };
        let line = |font| measurer.measure_styled(NodeKind::Label, Some("0"), None, font).height;
        let items = || vec!["one".to_owned(), "two".to_owned(), "three".to_owned()];
        for (control, lines) in [
            (Control::Select { options: items(), selected: None }, 1),
            (Control::ListBox { items: items(), selected: None }, 3),
            (Control::Spinner { value: 1, min: 0, max: 9 }, 1),
            (Control::MultilineText { value: String::new() }, 4),
        ] {
            let height = |font| measurer.measure_control(&control, None, font).height;
            assert!(height(Some(&large)) >= lines * line(Some(&large)), "{control:?}");
            assert!(height(None) >= lines * line(None), "{control:?}");
            assert!(height(Some(&large)) > height(None), "{control:?}");
        }
    }

    // L6-F29: `&` was measured as the mark of a shortcut, so not at all.
    #[test]
    fn an_ampersand_takes_its_place_in_a_measurement() {
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        for kind in [NodeKind::Label, NodeKind::Button] {
            let without = measurer.measure(kind, Some("SaveClose"), None);
            let with = measurer.measure(kind, Some("Save&Close"), None);
            assert!(with.width > without.width, "{kind:?}: {with:?} and {without:?}");
        }
    }

    // L6-F29: each size of text ever measured kept a font for good.
    #[test]
    fn measuring_ever_new_fonts_keeps_a_bounded_number() {
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        // SAFETY: this process's pseudo-handle and a documented flag.
        let objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let window = TestWindow::new();
        let measurer = WindowsIntrinsicMeasurer { window: window.hwnd, text_scale: 1.0, dpi: 96 };
        let before = objects();
        for size in 1..=400 {
            let typography = Typography { size, ..Typography::default() };
            measurer.measure_styled(NodeKind::Label, Some("text"), None, Some(&typography));
        }
        let kept = objects().saturating_sub(before);
        assert!(kept <= 100, "{kept} GDI objects for 400 fonts");
    }
}
