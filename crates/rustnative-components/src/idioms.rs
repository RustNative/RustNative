//! The per-host idiom table (`PLAN.md` Milestone 48, `C23`): behaviour that
//! differs by host even for the same control — the order of a dialog's
//! buttons, how it is dismissed, where a destructive action goes. The
//! whole table for Windows is `docs/idioms/windows.md`.
//!
//! Components read the host's idioms from the environment
//! ([`IDIOMS`]), so a backend (or a test) provides another host's.

use rustnative_core::environment::EnvKey;

/// How a host lays out and dismisses things.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Idioms {
    /// Whether the confirming button comes before the cancelling one
    /// (Windows: OK, Cancel) or after (macOS, GNOME: Cancel, OK).
    pub confirm_first: bool,
    /// Whether Escape cancels a dialog.
    pub escape_dismisses: bool,
    /// Whether a destructive action is styled apart from the others.
    pub mark_destructive: bool,
}

impl Idioms {
    /// Windows: OK then Cancel, Escape cancels.
    #[must_use]
    pub const fn windows() -> Self {
        Self { confirm_first: true, escape_dismisses: true, mark_destructive: true }
    }

    /// macOS and GNOME: Cancel then OK, Escape cancels.
    #[must_use]
    pub const fn macos() -> Self {
        Self { confirm_first: false, escape_dismisses: true, mark_destructive: true }
    }
}

impl Default for Idioms {
    /// Windows' — the backend this framework ships today.
    fn default() -> Self {
        Self::windows()
    }
}

/// The environment key components read their host's idioms from.
pub static IDIOMS: EnvKey<Idioms> = EnvKey::new("rustnative.components.idioms", Idioms::default);

/// The text components show or speak themselves, as opposed to text an
/// application passes in its props (L8-F15). English by default; an
/// application that translates provides its own with
/// `ComponentContext::provide_env(&STRINGS, ..)`.
///
/// The `chart_*` templates and `percent` name their parts in braces; each part is
/// replaced by its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strings {
    /// A progress indicator whose percentage is unknown.
    pub working: String,
    /// A progress indicator's percentage: `{percent}`, a number in the host's
    /// digits. Some languages put a space, or the sign first.
    pub percent: String,
    /// A toast's dismiss button.
    pub dismiss: String,
    /// A search field's clear button.
    pub clear: String,
    /// The accessible name of a search field whose props give it none.
    pub search: String,
    /// A dialog's confirming button whose props give it no text.
    pub ok: String,
    /// A dialog's cancelling button whose props give it no text.
    pub cancel: String,
    /// The accessible name of a command palette.
    pub command_palette: String,
    /// The accessible name of a command palette's query field.
    pub command: String,
    /// What a table's header says of a column that is sorted from the least up.
    pub sorted_ascending: String,
    /// What it says of one that is sorted from the greatest down.
    pub sorted_descending: String,
    /// A chart's status line before a point is focused.
    pub chart_hint: String,
    /// A chart point with no value (missing, or not a finite number):
    /// `{series}`, `{category}`.
    pub chart_no_value: String,
    /// A chart point: `{series}`, `{category}`, `{value}`.
    pub chart_point: String,
    /// The names of the chart kinds: line, area, bar, scatter, pie.
    pub chart_kinds: [String; 5],
    /// A chart's summary: `{kind}`, `{series}`, `{categories}`, `{parts}`.
    pub chart_summary: String,
    /// One series in the summary: `{series}`, `{low}`, `{high}`.
    pub chart_range: String,
    /// A series with no finite values: `{series}`.
    pub chart_empty: String,
    /// Appended to a series' range when some of its values are missing:
    /// `{count}`.
    pub chart_missing: String,
}

impl Default for Strings {
    fn default() -> Self {
        Self {
            working: "Working…".into(),
            percent: "{percent}%".into(),
            dismiss: "Dismiss".into(),
            clear: "Clear".into(),
            search: "Search".into(),
            ok: "OK".into(),
            cancel: "Cancel".into(),
            command_palette: "Command palette".into(),
            command: "Command".into(),
            sorted_ascending: "Sorted ascending".into(),
            sorted_descending: "Sorted descending".into(),
            chart_hint: "Focus the chart and use the arrow keys to read its points.".into(),
            chart_no_value: "{series}, {category}: no value".into(),
            chart_point: "{series}, {category}: {value}".into(),
            chart_kinds: [
                "Line chart".into(),
                "Area chart".into(),
                "Bar chart".into(),
                "Scatter chart".into(),
                "Pie chart".into(),
            ],
            chart_summary: "{kind} of {series} series over {categories} categories: {parts}."
                .into(),
            chart_range: "{series} from {low} to {high}".into(),
            chart_empty: "{series} has no values".into(),
            chart_missing: ", {count} missing".into(),
        }
    }
}

/// The environment key components read their own text from.
pub static STRINGS: EnvKey<Strings> =
    EnvKey::new("rustnative.components.strings", Strings::default);

/// `template` with each `{name}` in `parts` replaced by its value, in one
/// pass: braces inside a value are not expanded again.
pub(crate) fn fill(template: &str, parts: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let part = parts
            .iter()
            .find_map(|(name, value)| Some((*value, after.strip_prefix(name)?.strip_prefix('}')?)));
        if let Some((value, tail)) = part {
            out.push_str(value);
            rest = tail;
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_template_is_filled_once() {
        let filled = super::fill(
            "{series}, {category}: {value} {x}",
            &[("series", "{value}"), ("category", "Mar"), ("value", "4")],
        );
        assert_eq!(filled, "{value}, Mar: 4 {x}");
    }
}
