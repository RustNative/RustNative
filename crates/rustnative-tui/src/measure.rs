//! Text measurement in cells (`PLAN.md` 2.11 and Milestone 38): what the
//! portable [`IntrinsicMeasurer`] asks, answered by Unicode display width
//! and reported in logical pixels at the backend's cell size — so the core
//! keeps one geometry model and every measured size is a whole number of
//! cells.
//!
//! | Node | Cells |
//! |---|---|
//! | label | its text wrapped to the width offered; one line per row |
//! | button | `[ text ]`: the text and four cells of chrome, one row |
//! | text field | 20 cells of text and two of chrome (a field does not grow as it is typed into), one row |
//! | tab bar | each label with a cell either side, a cell between tabs, as [`tab_spans`] places them |
//! | check box, radio, switch | the label, wrapped as a label is, and four (`[x] `, `(*) `) or six (`[on] `) cells |
//! | link | its text, wrapped as a label is |
//! | slider, progress | 20 cells (progress: and 5 for its percentage), one row |
//! | select | the widest option and three cells (` ▾`), at least 10 |
//! | list box | the widest item and two cells, 3 to 8 rows |
//! | date picker | 10 cells (`YYYY-MM-DD`) |
//! | spinner | the widest value and four cells (`< 9 >`) |
//! | separator | one row |
//! | multi-line text | 30 cells, 5 rows |
//! | image | its pixels as logical pixels |

use rustnative_core::style::Typography;
use rustnative_core::{Control, IntrinsicMeasurer, NodeKind, Size};
use rustnative_drawlist::GridMapping;

use crate::paint::{mark_columns, tab_spans};
use crate::width::Width;

/// Measures in cells, reporting logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiMeasurer {
    mapping: GridMapping,
    width: Width,
}

/// Columns a text field shows before it scrolls.
pub const FIELD_COLUMNS: usize = 20;

impl TuiMeasurer {
    /// A measurer at `mapping`'s cell size and `width`'s rules.
    #[must_use]
    pub const fn new(mapping: GridMapping, width: Width) -> Self {
        Self { mapping, width }
    }

    fn size(&self, columns: usize, rows: usize) -> Size {
        let columns = u32::try_from(columns.min(10_000)).unwrap_or(10_000);
        let rows = u32::try_from(rows.min(10_000)).unwrap_or(10_000);
        Size::new(columns * self.mapping.unit_width(), rows * self.mapping.unit_height())
    }

    fn available(&self, max_width: Option<i32>) -> Option<usize> {
        max_width.map(|width| {
            usize::try_from(width.max(0)).unwrap_or(0) / self.mapping.unit_width() as usize
        })
    }

    fn text(&self, text: &str) -> usize {
        self.width.of(text)
    }

    /// `text` on as many lines as it takes within `available` cells, of
    /// which `beside` are taken on every line.
    fn wrapped(&self, text: &str, beside: usize, available: Option<usize>) -> Size {
        let lines = match available {
            Some(columns) => self.width.wrap(text, columns.saturating_sub(beside).max(1)),
            None => text.split('\n').map(str::to_owned).collect(),
        };
        let widest = lines.iter().map(|line| self.text(line)).max().unwrap_or(0);
        self.size(widest + beside, lines.len().max(1))
    }
}

impl IntrinsicMeasurer for TuiMeasurer {
    /// The cell size and the width rules are all that decide these answers.
    fn revision(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut hasher);
        hasher.finish()
    }

    fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
        #[cfg(test)]
        crate::fault::reach(crate::fault::Step::Measure, text);
        let text = text.unwrap_or("");
        let available = self.available(max_width);
        match kind {
            NodeKind::Label => self.wrapped(text, 0, available),
            NodeKind::Button => {
                let columns = self.text(text) + 4;
                self.size(available.map_or(columns, |limit| columns.min(limit.max(1))), 1)
            }
            NodeKind::TextInput => {
                let columns = FIELD_COLUMNS + 2;
                self.size(available.map_or(columns, |limit| columns.min(limit.max(1))), 1)
            }
            // Measured by its labels, in `measure_tabs`.
            NodeKind::TabBar
            | NodeKind::Canvas
            | NodeKind::Surface
            | NodeKind::Control
            | NodeKind::Column
            | NodeKind::Row => self.size(0, 0),
        }
    }

    /// The very spans the bar is drawn and clicked by.
    fn measure_tabs(&self, labels: &[String], _: Option<i32>, _: Option<&Typography>) -> Size {
        let end = tab_spans(labels, self.width).last().map_or(0, |(_, end)| *end);
        self.size(usize::try_from(end).unwrap_or(0), 1)
    }

    /// One column: the bar is drawn in the container's last.
    fn scroll_gutter(&self) -> i32 {
        i32::try_from(self.mapping.unit_width()).unwrap_or(0)
    }

    /// A terminal has one font.
    fn measure_control(
        &self,
        control: &Control,
        max_width: Option<i32>,
        _: Option<&Typography>,
    ) -> Size {
        if let Some(text) = control.wrapping_text() {
            return self.wrapped(text, mark_columns(control), self.available(max_width));
        }
        match control {
            Control::Slider { min, max, .. } => {
                let digits = min.to_string().len().max(max.to_string().len());
                self.size(20 + digits + 1, 1)
            }
            Control::Progress { .. } => self.size(25, 1),
            Control::Select { options, .. } => {
                let widest = options.iter().map(|option| self.text(option)).max().unwrap_or(0);
                self.size((widest + 3).max(10), 1)
            }
            Control::ListBox { items, .. } => {
                let widest = items.iter().map(|item| self.text(item)).max().unwrap_or(0);
                self.size((widest + 2).max(12), items.len().clamp(3, 8))
            }
            Control::DatePicker { .. } => self.size(10, 1),
            Control::Spinner { min, max, .. } => {
                let digits = min.to_string().len().max(max.to_string().len());
                self.size(digits + 4, 1)
            }
            Control::Separator => self.size(0, 1),
            Control::MultilineText { .. } => self.size(30, 5),
            Control::Image { image } => Size::new(image.width(), image.height()),
            _ => self.size(1, 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_whole_cells() {
        let measure = TuiMeasurer::new(GridMapping::new(8, 16), Width::default());
        assert_eq!(measure.measure(NodeKind::Label, Some("日本語 ok"), None), Size::new(9 * 8, 16));
        assert_eq!(
            measure.measure(NodeKind::Label, Some("one two three"), Some(7 * 8)),
            Size::new(7 * 8, 32)
        );
        assert_eq!(measure.measure(NodeKind::Button, Some("OK"), None), Size::new(6 * 8, 16));
        assert_eq!(
            measure.measure(NodeKind::TextInput, Some("a long typed value that is long"), None),
            measure.measure(NodeKind::TextInput, Some(""), None),
            "a field does not grow as it is typed into"
        );
        let tabs = |labels: &[&str]| {
            let labels: Vec<String> = labels.iter().map(|label| (*label).to_owned()).collect();
            measure.measure_tabs(&labels, None, None)
        };
        assert_eq!(tabs(&["One", "Two"]), Size::new(11 * 8, 16));
        // L6-F43: a label is one tab, whatever is in it.
        assert_eq!(tabs(&["a     b"]), Size::new(9 * 8, 16));
        assert_eq!(tabs(&[]), Size::new(0, 16));
        assert_eq!(
            measure.measure_control(
                &Control::Checkbox { label: "Remember".into(), checked: false },
                None,
                None
            ),
            Size::new(12 * 8, 16)
        );
        // A2 (U38): a long one wraps beside its mark.
        assert_eq!(
            measure.measure_control(
                &Control::Checkbox { label: "one two three".into(), checked: false },
                Some(11 * 8),
                None
            ),
            Size::new(11 * 8, 32)
        );
        assert_eq!(
            measure.measure_control(
                &Control::Link { text: "one two three".into() },
                Some(7 * 8),
                None
            ),
            Size::new(7 * 8, 32)
        );
        assert_eq!(
            measure.measure_control(
                &Control::ListBox { items: vec!["a".into()], selected: None },
                None,
                None
            ),
            Size::new(12 * 8, 3 * 16)
        );
    }
}
