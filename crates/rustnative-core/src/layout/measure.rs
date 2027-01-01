//! Platform-supplied intrinsic (content-driven) measurement.
//!
//! See `crate::layout::engine`'s module doc for why this file's `i32`/
//! `usize`/`u32` casts are allowed at the module level: every cast here is
//! likewise preceded by an explicit `.min`/`.max` establishing the value is
//! in range, which this module's own
//! `measurement_never_panics_on_pathologically_large_input` test exercises
//! directly.
#![expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    reason = "every cast is preceded by a `.min`/`.max` establishing its range, as the module docs say"
)]

use crate::geometry::Size;
use crate::node::NodeKind;

/// Supplies platform-specific intrinsic measurements for leaf nodes (how
/// large a label/button/text-input's own content wants to be, independent of
/// the space a parent container happens to offer it).
pub trait IntrinsicMeasurer {
    /// Returns the natural size a node of `kind` with `text` content wants,
    /// wrapping within `max_width` if given.
    ///
    /// A line break in the text (`\n`) starts a new line, and the width is
    /// that of the widest line. Layout measures the words of a text that way,
    /// one to a line, to learn how narrow the text can be.
    fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size;

    /// [`Self::measure`] in the font the node will be drawn in, where the
    /// node's resolved style names one — what a host measuring with real
    /// font metrics needs, so a node never measures in one font and draws
    /// in another.
    fn measure_styled(
        &self,
        kind: NodeKind,
        text: Option<&str>,
        max_width: Option<i32>,
        typography: Option<&crate::style::Typography>,
    ) -> Size {
        let _ = typography;
        self.measure(kind, text, max_width)
    }

    /// Whether the host breaks a word that is wider than the line it is on.
    /// Where it does not, the end of such a word is cut off, so layout keeps
    /// text that wraps as wide as its widest word, however long that is.
    /// Where it does (the default), a very long word is broken.
    ///
    /// Either way, writing without spaces between its words (Chinese,
    /// Japanese, Thai) is expected to be broken somewhere in a long run.
    fn breaks_inside_words(&self) -> bool {
        true
    }

    /// The natural size of a native control (Milestone 48): its text's
    /// size plus the control's own chrome. A control without text of its
    /// own is as high as the lines it shows, measured in its font. A backend
    /// with real metrics measures the text; the chrome here is the
    /// conventional desktop size of each control.
    ///
    /// The text beside a check box and that of a link wraps within
    /// `max_width` if given ([`Control::wrapping_text`]); every other
    /// control has one size. `typography` is the font the control will be
    /// drawn in where its style names one, as for [`Self::measure_styled`].
    ///
    /// [`Control::wrapping_text`]: crate::Control::wrapping_text
    fn measure_control(
        &self,
        control: &crate::control::Control,
        max_width: Option<i32>,
        typography: Option<&crate::style::Typography>,
    ) -> Size {
        use crate::control::Control;
        let line =
            |text: &str| self.measure_styled(NodeKind::Label, Some(text), None, typography).width;
        // As wide as the longest text it can show, and what is beside that.
        let shows = |longest: &str, beside: u32, usual: u32| {
            line(longest).saturating_add(beside).max(usual)
        };
        let text = |text: &str, chrome: u32, height: u32| {
            let inner = max_width.map(|width| width.saturating_sub(chrome as i32).max(1));
            let measured = self.measure_styled(NodeKind::Label, Some(text), inner, typography);
            Size::new(measured.width.saturating_add(chrome), measured.height.max(height))
        };
        // The conventional height is that of a control in the usual font. A
        // larger one takes what its lines do, within the control's frame.
        let rows = |rows: u32, frame: u32, usual: u32| {
            let line = self.measure_styled(NodeKind::Label, Some("0"), None, typography).height;
            line.saturating_mul(rows).saturating_add(frame).max(usual)
        };
        match control {
            Control::Checkbox { label, .. }
            | Control::Radio { label, .. }
            | Control::Toggle { label, .. } => text(label, 24, 20),
            Control::Slider { .. } => Size::new(160, 28),
            Control::Progress { .. } => Size::new(160, 16),
            Control::Select { options, .. } => {
                let widest = options.iter().map(|option| line(option));
                // Windows' own is 8 higher than its line, whatever it is given.
                Size::new(widest.max().unwrap_or(0).saturating_add(32).max(80), rows(1, 8, 26))
            }
            Control::ListBox { items, .. } => {
                let widest = items.iter().map(|item| line(item));
                let shown = u32::try_from(items.len().clamp(3, 8)).unwrap_or(8);
                let height = rows(shown, 4, shown * 18 + 4);
                Size::new(widest.max().unwrap_or(0).saturating_add(24).max(120), height)
            }
            // No short date of a language in figures is longer than this one
            // (Hungarian); its calendar button is beside it.
            Control::DatePicker { .. } => {
                Size::new(shows("0000. 00. 00.", 36, 140), rows(1, 6, 26))
            }
            // Of its values, one of the ends is the longest.
            Control::Spinner { min, max, .. } => {
                Size::new(shows(&format!("{min}\n{max}"), 28, 96), rows(1, 6, 26))
            }
            Control::Separator => Size::new(0, 2),
            Control::Link { text: link } => text(link, 0, 18),
            Control::MultilineText { .. } => Size::new(240, rows(4, 4, 80)),
            Control::Image { image } => Size::new(image.width(), image.height()),
        }
    }

    /// A number that changes whenever this measurer's answers may change —
    /// a text scale, a DPI, a font set. A layout cache measured with one
    /// revision lays out from scratch under another (see
    /// [`crate::LayoutEngine::relayout`]), so a host never has to remember
    /// to clear it. Measurers whose answers never change keep the default.
    fn revision(&self) -> u64 {
        0
    }

    /// The natural size of a tab bar showing `labels`, one tab each. A host
    /// that draws the tabs one by one measures them one by one; the default
    /// measures the labels as one line, five spaces between.
    fn measure_tabs(
        &self,
        labels: &[String],
        max_width: Option<i32>,
        typography: Option<&crate::style::Typography>,
    ) -> Size {
        let line = labels.join("     ");
        self.measure_styled(NodeKind::TabBar, Some(&line), max_width, typography)
    }

    /// The width a scrolling column gives up at its end edge for the host's
    /// scroll bar, on a host that draws the bar inside the container: the
    /// content is laid out beside it, never under it. Taken whether the
    /// content overflows or not, so a list does not reflow as it grows past
    /// its viewport; a row that scrolls gives it up only while its content
    /// is higher than it. 0 (the default) where the bar floats over the
    /// content or stands outside it.
    fn scroll_gutter(&self) -> u32 {
        0
    }

    /// The natural size of a foreign object of the given factory `kind`
    /// ([`crate::Node::foreign`]): what the backend's factory reports, or
    /// nothing (the layout must size it) when this measurer knows none.
    fn measure_foreign(&self, kind: &str) -> Size {
        let _ = kind;
        Size::new(0, 0)
    }
}

/// A platform-independent measurement heuristic used by tests and any
/// backend that has not yet supplied its own native text metrics.
#[derive(Debug, Default)]
pub struct DefaultIntrinsicMeasurer;

impl IntrinsicMeasurer for DefaultIntrinsicMeasurer {
    fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
        // Every arithmetic step here is saturating: this measurer sits
        // directly on data an application can make arbitrarily large (an
        // enormous string, `LayoutStyle::constraints` set to `i32::MAX`),
        // and layout must degrade to a clamped value rather than panic
        // (debug builds) or silently wrap (release builds) on such input —
        // see the standards audit's P1.19 finding.
        let chrome = match kind {
            NodeKind::Button | NodeKind::TextInput => 24,
            NodeKind::TabBar => 48,
            NodeKind::Label
            | NodeKind::Control
            | NodeKind::Column
            | NodeKind::Row
            | NodeKind::Canvas
            | NodeKind::Surface => 0,
        };
        let intrinsic_width = |line: &str| {
            let characters = line.chars().count().min(i32::MAX as usize) as i32;
            characters.saturating_mul(8).saturating_add(chrome).max(1)
        };
        let lines = || text.unwrap_or_default().split('\n').map(intrinsic_width);
        let widest = lines().max().unwrap_or(1);
        let available_width = max_width.unwrap_or(widest).max(1);
        let lines = lines().fold(0_i32, |lines, width| {
            let more = width
                .saturating_add(available_width.saturating_sub(1))
                .saturating_div(available_width)
                .max(1);
            lines.saturating_add(more)
        });

        Size::new(widest.min(available_width) as u32, lines.saturating_mul(32) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measurement_never_panics_on_pathologically_large_input() {
        let measurer = DefaultIntrinsicMeasurer;
        let huge_text = "x".repeat(if cfg!(miri) { 2_000 } else { 1_000_000 });
        let size = measurer.measure(NodeKind::Label, Some(&huge_text), Some(i32::MAX));
        assert!(size.width > 0);
        assert!(size.height > 0);

        let size = measurer.measure(NodeKind::Label, Some(&huge_text), Some(1));
        assert!(size.width > 0);
        assert!(size.height > 0);
    }

    // U51c second review 3
    #[test]
    fn a_line_break_starts_a_line_and_the_widest_one_is_the_width() {
        let measure =
            |max| DefaultIntrinsicMeasurer.measure(NodeKind::Label, Some("a word\n\nor"), max);
        assert_eq!(measure(None), Size::new(6 * 8, 3 * 32));
        assert_eq!(measure(Some(4 * 8)), Size::new(4 * 8, 4 * 32));
    }

    /// A line is as high as its font of 14 is large, and a half of it more;
    /// a character is half as wide as its font is large.
    struct Lines;

    impl IntrinsicMeasurer for Lines {
        fn measure(&self, _: NodeKind, text: Option<&str>, _: Option<i32>) -> Size {
            let lines = text.unwrap_or_default().split('\n');
            let widest = lines.map(|line| line.chars().count()).max().unwrap_or(0);
            Size::new(u32::try_from(widest).unwrap() * 7, 21)
        }
        fn measure_styled(
            &self,
            kind: NodeKind,
            text: Option<&str>,
            max_width: Option<i32>,
            typography: Option<&crate::style::Typography>,
        ) -> Size {
            let usual = self.measure(kind, text, max_width);
            typography.map_or(usual, |font| {
                let size = u32::from(font.size);
                Size::new(usual.width / 7 * size / 2, size * 3 / 2)
            })
        }
    }

    // U51c second review 4: they were as high in every font, and cut off a
    // large one.
    #[test]
    fn a_control_is_as_high_as_its_lines_in_the_font_it_is_drawn_in() {
        use crate::Control;
        let items = |count: usize| vec![String::from("item"); count];
        let height = |control: &Control, size: Option<u16>| {
            let font = size.map(|size| crate::style::Typography {
                size,
                ..crate::style::Typography::default()
            });
            Lines.measure_control(control, None, font.as_ref()).height
        };
        let date = crate::CalendarDate::new(2026, 10, 24).expect("a date");
        for (control, usual, large) in [
            (Control::Select { options: items(2), selected: None }, 21 + 8, 60 + 8),
            (Control::DatePicker { date }, 27, 60 + 6),
            (Control::Spinner { value: 1, min: 0, max: 9 }, 27, 60 + 6),
            (Control::ListBox { items: items(5), selected: None }, 5 * 21 + 4, 5 * 60 + 4),
            (Control::MultilineText { value: String::new() }, 4 * 21 + 4, 4 * 60 + 4),
        ] {
            assert_eq!(height(&control, None), usual, "{control:?}");
            assert_eq!(height(&control, Some(40)), large, "{control:?}");
        }
    }

    // U51c third review 1: they were as wide in every font, and cut off a
    // date or a number in a large one.
    #[test]
    fn a_date_picker_and_a_spinner_are_as_wide_as_the_longest_they_can_show() {
        use crate::Control;
        let large = crate::style::Typography { size: 40, ..crate::style::Typography::default() };
        let width = |control: &Control, font| Lines.measure_control(control, None, font).width;
        let date = Control::DatePicker { date: crate::CalendarDate::default() };
        assert_eq!(width(&date, None), 140);
        assert_eq!(width(&date, Some(&large)), "2026. 10. 24.".len() as u32 * 20 + 36);
        let spinner = |min, max| Control::Spinner { value: 1, min, max };
        assert_eq!(width(&spinner(0, 9), None), 96);
        assert_eq!(width(&spinner(0, 9), Some(&large)), 96);
        assert_eq!(width(&spinner(0, 1_000_000), Some(&large)), 7 * 20 + 28);
        assert_eq!(width(&spinner(-10_000, 9), Some(&large)), 6 * 20 + 28);
        assert_eq!(width(&spinner(i64::MIN, 0), None), 20 * 7 + 28);
    }
}
