//! The headless behaviour layer (`PLAN.md` Milestone 48, `C19`): the focus,
//! keyboard, and selection logic of composite controls, independent of how
//! they look.
//!
//! Each behaviour is a plain state machine over key presses. The
//! composites in this crate are built on them, and so can an application's
//! own composites, a custom-drawn control, or a terminal or embedded
//! backend — none reimplements arrow-key handling.
//!
//! ```
//! use rustnative_components::behaviour::{ListSelection, Outcome};
//! use rustnative_core::{KeyCode, KeyModifiers};
//!
//! let mut list = ListSelection::multiple(4);
//! let none = KeyModifiers::default();
//! assert_eq!(list.key(KeyCode::ArrowDown, none, false), Outcome::Moved);
//! assert_eq!(list.key(KeyCode::Space, none, false), Outcome::Selected);
//! assert_eq!(list.selected(), vec![1]);
//! ```

use std::collections::BTreeSet;

use rustnative_core::{CalendarDate, KeyCode, KeyModifiers};

/// What a key press did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// Nothing: the behaviour does not handle this key here.
    Ignored,
    /// Focus moved.
    Moved,
    /// The selection changed.
    Selected,
    /// The focused item was activated (Enter).
    Activated,
    /// The value changed.
    Changed,
    /// Something opened.
    Opened,
    /// Something closed (Escape).
    Closed,
}

/// `key` as it is meant where the layout goes from right to left (`rtl`): the
/// next item is to the left there, so Left and Right change places.
fn mirrored(key: KeyCode, rtl: bool) -> KeyCode {
    match key {
        KeyCode::ArrowLeft if rtl => KeyCode::ArrowRight,
        KeyCode::ArrowRight if rtl => KeyCode::ArrowLeft,
        key => key,
    }
}

/// Whether the key that commands is held: Ctrl, or Command on Apple's systems.
const fn command(modifiers: KeyModifiers) -> bool {
    modifiers.ctrl || modifiers.meta
}

/// The next of `labels` after `from`, or the first, that begins with `letter`
/// in either case and that `usable` lets be reached, round the end.
fn beginning_with(
    letter: char,
    labels: &[impl AsRef<str>],
    from: Option<usize>,
    usable: impl Fn(usize) -> bool,
) -> Option<usize> {
    let letter = letter.to_lowercase().next()?;
    let start = from.map_or(0, |at| at + 1);
    (0..labels.len()).map(|offset| (start + offset) % labels.len()).find(|index| {
        let first = labels[*index].as_ref().chars().next();
        usable(*index) && first.and_then(|first| first.to_lowercase().next()) == Some(letter)
    })
}

fn step(focused: usize, count: usize, key: KeyCode, page: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match key {
        KeyCode::ArrowDown | KeyCode::ArrowRight => (focused + 1).min(last),
        KeyCode::ArrowUp | KeyCode::ArrowLeft => focused.saturating_sub(1),
        KeyCode::Home => 0,
        KeyCode::End => last,
        KeyCode::PageDown => (focused + page).min(last),
        KeyCode::PageUp => focused.saturating_sub(page),
        _ => return None,
    })
}

/// Focus and selection in a list: arrows move, Space selects, Shift
/// extends, Ctrl+A selects all (multiple selection). Command does what Ctrl
/// does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSelection {
    count: usize,
    focused: usize,
    anchor: usize,
    selected: BTreeSet<usize>,
    multiple: bool,
    page: usize,
}

impl ListSelection {
    /// A list of `count` items choosing one.
    #[must_use]
    pub fn single(count: usize) -> Self {
        Self { count, focused: 0, anchor: 0, selected: BTreeSet::new(), multiple: false, page: 10 }
    }

    /// A list of `count` items choosing any number.
    #[must_use]
    pub fn multiple(count: usize) -> Self {
        Self { multiple: true, ..Self::single(count) }
    }

    /// The focused item.
    #[must_use]
    pub fn focused(&self) -> usize {
        self.focused
    }

    /// The selected items, in order.
    #[must_use]
    pub fn selected(&self) -> Vec<usize> {
        self.selected.iter().copied().collect()
    }

    /// Changes the number of items, keeping focus, the Shift-extend
    /// anchor, and selection in range (L8-F14).
    pub fn set_count(&mut self, count: usize) {
        let last = count.saturating_sub(1);
        self.count = count;
        self.focused = self.focused.min(last);
        self.anchor = self.anchor.min(last);
        self.selected.retain(|index| *index < count);
    }

    /// Takes a selection made elsewhere, as by the application: `index` is
    /// selected and focused, or, with `None`, nothing is selected and the
    /// focus stays. An index past the end selects nothing.
    pub fn select(&mut self, index: Option<usize>) {
        let index = index.filter(|index| *index < self.count);
        self.selected = index.into_iter().collect();
        self.focused = index.unwrap_or(self.focused);
        self.anchor = self.focused;
    }

    /// Focuses `index`, as the keyboard came to it some other way, and leaves
    /// the selection. An index past the end changes nothing.
    pub fn focus(&mut self, index: usize) {
        if index < self.count {
            self.focused = index;
            self.anchor = index;
        }
    }

    /// Goes to the next item after the focus that begins with `letter`, whose
    /// labels are `labels`, and selects it where one item can be chosen.
    pub fn typed(&mut self, letter: char, labels: &[impl AsRef<str>]) -> Outcome {
        let labels = &labels[..self.count.min(labels.len())];
        // The focus of a single selection shows only where something is
        // selected, as for an arrow.
        let shown = self.multiple || !self.selected.is_empty();
        let from = shown.then_some(self.focused);
        let Some(next) = beginning_with(letter, labels, from, |_| true) else {
            return Outcome::Ignored;
        };
        self.focused = next;
        self.anchor = next;
        if self.multiple {
            return Outcome::Moved;
        }
        self.selected = BTreeSet::from([next]);
        Outcome::Selected
    }

    /// Selects `index` as a click would.
    pub fn click(&mut self, index: usize, modifiers: KeyModifiers) -> Outcome {
        if index >= self.count {
            return Outcome::Ignored;
        }
        self.focused = index;
        if self.multiple && command(modifiers) {
            if !self.selected.remove(&index) {
                self.selected.insert(index);
            }
        } else if self.multiple && modifiers.shift {
            self.extend_to(index);
            return Outcome::Selected;
        } else {
            self.selected = BTreeSet::from([index]);
        }
        self.anchor = index;
        Outcome::Selected
    }

    fn extend_to(&mut self, index: usize) {
        let (low, high) = (self.anchor.min(index), self.anchor.max(index));
        self.selected = (low..=high).collect();
    }

    /// Handles a key press; right-to-left layouts swap Left and Right.
    pub fn key(&mut self, key: KeyCode, modifiers: KeyModifiers, rtl: bool) -> Outcome {
        let key = mirrored(key, rtl);
        if let Some(next) = step(self.focused, self.count, key, self.page) {
            // A single selection begins at the focused item, which nothing
            // shows, not after it.
            let begins = !self.multiple && !command(modifiers) && self.selected.is_empty();
            let next = if begins && !matches!(key, KeyCode::Home | KeyCode::End) {
                self.focused
            } else {
                next
            };
            self.focused = next;
            if self.multiple && modifiers.shift {
                self.extend_to(next);
                return Outcome::Selected;
            }
            if !self.multiple && !command(modifiers) {
                // Single selection follows focus, as a list box does.
                self.selected = BTreeSet::from([next]);
                self.anchor = next;
                return Outcome::Selected;
            }
            return Outcome::Moved;
        }
        match key {
            KeyCode::Space => self.click(self.focused, modifiers),
            KeyCode::Enter => Outcome::Activated,
            KeyCode::Character('a' | 'A') if self.multiple && command(modifiers) => {
                self.selected = (0..self.count).collect();
                Outcome::Selected
            }
            _ => Outcome::Ignored,
        }
    }
}

/// Tabs with roving focus: arrows move focus, and (automatic activation)
/// select the focused tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabsBehaviour {
    count: usize,
    selected: usize,
}

impl TabsBehaviour {
    /// `count` tabs with `selected` chosen.
    #[must_use]
    pub fn new(count: usize, selected: usize) -> Self {
        Self { count, selected: selected.min(count.saturating_sub(1)) }
    }

    /// The selected tab.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Handles a key press; right-to-left layouts swap the arrows.
    pub fn key(&mut self, key: KeyCode, rtl: bool) -> Outcome {
        if matches!(key, KeyCode::ArrowUp | KeyCode::ArrowDown) {
            return Outcome::Ignored;
        }
        match step(self.selected, self.count, mirrored(key, rtl), 1) {
            Some(next) if next != self.selected => {
                self.selected = next;
                Outcome::Selected
            }
            Some(_) => Outcome::Moved,
            None => Outcome::Ignored,
        }
    }
}

/// A menu: arrows move among enabled items (wrapping), a letter jumps to the
/// next item starting with it, Enter activates, Escape closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuNav {
    labels: Vec<String>,
    enabled: Vec<bool>,
    focused: Option<usize>,
}

impl MenuNav {
    /// A menu of `labels`, each enabled or not.
    #[must_use]
    pub fn new(items: impl IntoIterator<Item = (String, bool)>) -> Self {
        let (labels, enabled) = items.into_iter().unzip();
        Self { labels, enabled, focused: None }
    }

    /// The focused item.
    #[must_use]
    pub fn focused(&self) -> Option<usize> {
        self.focused
    }

    fn next_enabled(&self, from: Option<usize>, forward: bool) -> Option<usize> {
        let count = self.labels.len();
        (1..=count)
            .map(|offset| match (from, forward) {
                (None, true) => offset - 1,
                (None, false) => count - offset,
                (Some(at), true) => (at + offset) % count,
                (Some(at), false) => (at + count - offset % count) % count,
            })
            .find(|index| self.enabled.get(*index).copied().unwrap_or(false))
    }

    /// Handles a key press.
    pub fn key(&mut self, key: KeyCode) -> Outcome {
        let next = match key {
            KeyCode::ArrowDown => self.next_enabled(self.focused, true),
            KeyCode::ArrowUp => self.next_enabled(self.focused, false),
            KeyCode::Home => self.next_enabled(None, true),
            KeyCode::End => self.next_enabled(None, false),
            KeyCode::Enter | KeyCode::Space => {
                return if self.focused.is_some() { Outcome::Activated } else { Outcome::Ignored };
            }
            KeyCode::Escape => return Outcome::Closed,
            KeyCode::Character(letter) => {
                beginning_with(letter, &self.labels, self.focused, |index| self.enabled[index])
            }
            _ => return Outcome::Ignored,
        };
        match next {
            Some(index) => {
                self.focused = Some(index);
                Outcome::Moved
            }
            None => Outcome::Ignored,
        }
    }
}

/// One item of a tree for [`TreeNav`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeItem {
    /// Its identity.
    pub id: String,
    /// Its parent's identity, `None` at the top.
    pub parent: Option<String>,
    /// Its label.
    pub label: String,
}

/// A tree: Up/Down move through the visible items, Right expands or moves
/// to the first child, Left collapses or moves to the parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeNav {
    items: Vec<TreeItem>,
    expanded: BTreeSet<String>,
    focused: Option<String>,
}

impl TreeNav {
    /// A tree of `items` (parents before their children), all collapsed.
    #[must_use]
    pub fn new(items: Vec<TreeItem>) -> Self {
        let focused = items.first().map(|item| item.id.clone());
        Self { items, expanded: BTreeSet::new(), focused }
    }

    /// The expanded items.
    #[must_use]
    pub fn expanded(&self) -> &BTreeSet<String> {
        &self.expanded
    }

    /// The focused item.
    #[must_use]
    pub fn focused(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    /// Replaces the items, keeping what is still there expanded and
    /// focused; focus on an item that is gone moves to the first item
    /// (L8-F15).
    pub fn set_items(&mut self, items: Vec<TreeItem>) {
        let ids = items.iter().map(|item| item.id.as_str()).collect::<BTreeSet<_>>();
        self.expanded.retain(|id| ids.contains(id.as_str()));
        if !self.focused.as_deref().is_some_and(|id| ids.contains(id)) {
            self.focused = items.first().map(|item| item.id.clone());
        }
        self.items = items;
    }

    /// Expands or collapses `id`; an item with no children has nothing to
    /// expand. What was focused below an item that closes hands the focus to
    /// it.
    pub fn toggle(&mut self, id: &str) {
        if self.expanded.remove(id) {
            let focused = self.focused.as_deref();
            if focused.is_some_and(|focused| self.above(focused).contains(&id)) {
                self.focused = Some(id.to_owned());
            }
        } else if self.has_children(id) {
            self.expanded.insert(id.to_owned());
        }
    }

    /// Focuses `id`, and expands what it is in so that it shows. Whether
    /// there is such an item.
    pub fn focus(&mut self, id: &str) -> bool {
        if !self.items.iter().any(|item| item.id == id) {
            return false;
        }
        let above = self.above(id).into_iter().map(str::to_owned).collect::<Vec<_>>();
        self.expanded.extend(above);
        self.focused = Some(id.to_owned());
        true
    }

    /// Handles a click on `id`: it takes the focus, as the next arrow goes on
    /// from there. An item with children opens or closes, one without is
    /// activated.
    pub fn click(&mut self, id: &str) -> Outcome {
        if !self.focus(id) {
            return Outcome::Ignored;
        }
        if !self.has_children(id) {
            return Outcome::Activated;
        }
        self.toggle(id);
        if self.expanded.contains(id) { Outcome::Opened } else { Outcome::Closed }
    }

    /// The ids of the items `id` is in, the nearest first.
    fn above(&self, id: &str) -> Vec<&str> {
        let parents = self
            .items
            .iter()
            .filter_map(|item| Some((item.id.as_str(), item.parent.as_deref()?)))
            .collect::<std::collections::HashMap<_, _>>();
        let mut above = Vec::new();
        let mut at = id;
        // Items can name each other as parents: each is gone through once.
        while let Some(parent) = parents.get(at).copied().filter(|up| !above.contains(up)) {
            above.push(parent);
            at = parent;
        }
        above
    }

    fn has_children(&self, id: &str) -> bool {
        self.items.iter().any(|item| item.parent.as_deref() == Some(id))
    }

    /// The items shown, depth-first, with their depth. Linear in the
    /// number of items (L8-F15): children are grouped by parent id once,
    /// and each group is taken at most once, so every item is pushed at
    /// most once whatever the ids repeat.
    #[must_use]
    pub fn visible(&self) -> Vec<(&TreeItem, usize)> {
        let mut children = std::collections::HashMap::<Option<&str>, Vec<usize>>::new();
        for (index, item) in self.items.iter().enumerate() {
            children.entry(item.parent.as_deref()).or_default().push(index);
        }
        let mut out = Vec::new();
        // Pushed in reverse so they pop in order.
        let mut stack = children
            .remove(&None)
            .map(|top| top.into_iter().rev().map(|index| (index, 0)).collect::<Vec<_>>())
            .unwrap_or_default();
        while let Some((index, depth)) = stack.pop() {
            let item = &self.items[index];
            out.push((item, depth));
            // Each child list is taken once: items sharing an id share one
            // list, walked under the first of them only, so a cycle or a
            // repeated id cannot multiply the walk.
            if self.expanded.contains(&item.id)
                && let Some(below) = children.remove(&Some(item.id.as_str()))
            {
                stack.extend(below.into_iter().rev().map(|child| (child, depth + 1)));
            }
        }
        out
    }

    /// Handles a key press; right-to-left layouts swap Left and Right.
    pub fn key(&mut self, key: KeyCode, rtl: bool) -> Outcome {
        let visible =
            self.visible().into_iter().map(|(item, _)| item.id.clone()).collect::<Vec<_>>();
        let Some(focused) = self.focused.clone() else { return Outcome::Ignored };
        let at = visible.iter().position(|id| *id == focused).unwrap_or(0);
        match mirrored(key, rtl) {
            KeyCode::ArrowDown | KeyCode::ArrowUp | KeyCode::Home | KeyCode::End => {
                match step(at, visible.len(), key, 1) {
                    Some(next) => {
                        self.focused = Some(visible[next].clone());
                        Outcome::Moved
                    }
                    None => Outcome::Ignored,
                }
            }
            KeyCode::ArrowRight if self.has_children(&focused) => {
                if self.expanded.insert(focused.clone()) {
                    Outcome::Opened
                } else {
                    self.focused = self
                        .items
                        .iter()
                        .find(|item| item.parent.as_deref() == Some(focused.as_str()))
                        .map(|item| item.id.clone());
                    Outcome::Moved
                }
            }
            KeyCode::ArrowLeft => {
                if self.expanded.remove(&focused) {
                    Outcome::Closed
                } else if let Some(parent) = self
                    .items
                    .iter()
                    .find(|item| item.id == focused)
                    .and_then(|item| item.parent.clone())
                {
                    self.focused = Some(parent);
                    Outcome::Moved
                } else {
                    Outcome::Ignored
                }
            }
            KeyCode::Enter => Outcome::Activated,
            _ => Outcome::Ignored,
        }
    }
}

/// A grid: arrows move by cell, Home/End along the row, Ctrl+Home/End to
/// the corners, Page Up/Down by `page` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridNav {
    rows: usize,
    columns: usize,
    row: usize,
    column: usize,
    page: usize,
}

impl GridNav {
    /// A `rows`×`columns` grid.
    #[must_use]
    pub fn new(rows: usize, columns: usize) -> Self {
        Self { rows, columns, row: 0, column: 0, page: 10 }
    }

    /// The focused cell, `(row, column)`.
    #[must_use]
    pub fn focused(&self) -> (usize, usize) {
        (self.row, self.column)
    }

    /// Handles a key press; right-to-left layouts swap Left and Right.
    pub fn key(&mut self, key: KeyCode, modifiers: KeyModifiers, rtl: bool) -> Outcome {
        let (last_row, last_column) = (self.rows.saturating_sub(1), self.columns.saturating_sub(1));
        let before = (self.row, self.column);
        match mirrored(key, rtl) {
            KeyCode::ArrowDown => self.row = (self.row + 1).min(last_row),
            KeyCode::ArrowUp => self.row = self.row.saturating_sub(1),
            KeyCode::ArrowRight => self.column = (self.column + 1).min(last_column),
            KeyCode::ArrowLeft => self.column = self.column.saturating_sub(1),
            KeyCode::Home if command(modifiers) => (self.row, self.column) = (0, 0),
            KeyCode::End if command(modifiers) => (self.row, self.column) = (last_row, last_column),
            KeyCode::Home => self.column = 0,
            KeyCode::End => self.column = last_column,
            KeyCode::PageDown => self.row = (self.row + self.page).min(last_row),
            KeyCode::PageUp => self.row = self.row.saturating_sub(self.page),
            KeyCode::Enter => return Outcome::Activated,
            _ => return Outcome::Ignored,
        }
        if (self.row, self.column) == before { Outcome::Ignored } else { Outcome::Moved }
    }
}

/// A combobox: typing filters the options, arrows move the highlight,
/// Enter chooses, Escape closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combobox {
    options: Vec<String>,
    query: String,
    highlighted: Option<usize>,
    open: bool,
    chosen: Option<usize>,
}

impl Combobox {
    /// A combobox over `options`.
    #[must_use]
    pub fn new(options: Vec<String>) -> Self {
        Self { options, query: String::new(), highlighted: None, open: false, chosen: None }
    }

    /// The options matching the query, as indices into the options.
    #[must_use]
    pub fn filtered(&self) -> Vec<usize> {
        let query = self.query.to_lowercase();
        (0..self.options.len())
            .filter(|index| self.options[*index].to_lowercase().contains(&query))
            .collect()
    }

    /// Whether the list is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The highlighted option.
    #[must_use]
    pub fn highlighted(&self) -> Option<usize> {
        self.highlighted
    }

    /// The chosen option.
    #[must_use]
    pub fn chosen(&self) -> Option<usize> {
        self.chosen
    }

    /// Replaces the query (what the field holds), opening the list.
    pub fn set_query(&mut self, query: &str) -> Outcome {
        query.clone_into(&mut self.query);
        self.open = true;
        self.highlighted = self.filtered().first().copied();
        Outcome::Opened
    }

    /// Handles a key press.
    pub fn key(&mut self, key: KeyCode) -> Outcome {
        let filtered = self.filtered();
        let at = self.highlighted.and_then(|index| filtered.iter().position(|i| *i == index));
        match key {
            KeyCode::ArrowDown | KeyCode::ArrowUp if !self.open => {
                self.open = true;
                self.highlighted = filtered.first().copied();
                Outcome::Opened
            }
            // While it is closed, Home and End are the field's: the caret's.
            KeyCode::ArrowDown | KeyCode::ArrowUp | KeyCode::Home | KeyCode::End if self.open => {
                match step(at.unwrap_or(0), filtered.len(), key, 5) {
                    Some(next) => {
                        self.highlighted = Some(filtered[next]);
                        Outcome::Moved
                    }
                    None => Outcome::Ignored,
                }
            }
            KeyCode::Enter => match self.highlighted {
                Some(index) if self.open => {
                    self.chosen = Some(index);
                    self.query.clone_from(&self.options[index]);
                    self.open = false;
                    Outcome::Selected
                }
                _ => Outcome::Ignored,
            },
            KeyCode::Escape if self.open => {
                self.open = false;
                Outcome::Closed
            }
            _ => Outcome::Ignored,
        }
    }
}

/// Which part of a date [`DateEntry`] edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSegment {
    /// The year.
    Year,
    /// The month.
    Month,
    /// The day.
    Day,
}

/// Keyboard date entry by segment: Left/Right choose the segment, Up/Down
/// change it, and the day is kept valid for the month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateEntry {
    date: CalendarDate,
    segment: DateSegment,
}

impl DateEntry {
    /// Entry starting at `date`, on the year.
    #[must_use]
    pub fn new(date: CalendarDate) -> Self {
        Self { date, segment: DateSegment::Year }
    }

    /// The date.
    #[must_use]
    pub fn date(&self) -> CalendarDate {
        self.date
    }

    /// The segment being edited.
    #[must_use]
    pub fn segment(&self) -> DateSegment {
        self.segment
    }

    fn clamp(year: i32, month: u8, day: u8) -> CalendarDate {
        (1..=day).rev().find_map(|day| CalendarDate::new(year, month, day)).unwrap_or_default()
    }

    /// Handles a key press; right-to-left layouts swap Left and Right.
    pub fn key(&mut self, key: KeyCode, rtl: bool) -> Outcome {
        let (year, month, day) = (self.date.year(), self.date.month(), self.date.day());
        let delta: i32 = match mirrored(key, rtl) {
            KeyCode::ArrowLeft => {
                self.segment = match self.segment {
                    DateSegment::Day => DateSegment::Month,
                    _ => DateSegment::Year,
                };
                return Outcome::Moved;
            }
            KeyCode::ArrowRight => {
                self.segment = match self.segment {
                    DateSegment::Year => DateSegment::Month,
                    _ => DateSegment::Day,
                };
                return Outcome::Moved;
            }
            KeyCode::ArrowUp => 1,
            KeyCode::ArrowDown => -1,
            _ => return Outcome::Ignored,
        };
        self.date = match self.segment {
            DateSegment::Year => {
                Self::clamp((year + delta).clamp(1, CalendarDate::MAX_YEAR), month, day)
            }
            DateSegment::Month => {
                let month = (i32::from(month) - 1 + delta).rem_euclid(12) + 1;
                Self::clamp(year, u8::try_from(month).unwrap_or(1), day)
            }
            DateSegment::Day => {
                let days = (28..=31)
                    .rev()
                    .find(|days| CalendarDate::new(year, month, *days).is_some())
                    .unwrap_or(28);
                let day = (i32::from(day) - 1 + delta).rem_euclid(i32::from(days)) + 1;
                Self::clamp(year, month, u8::try_from(day).unwrap_or(1))
            }
        };
        Outcome::Changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: KeyModifiers = KeyModifiers { shift: false, ctrl: false, alt: false, meta: false };
    const SHIFT: KeyModifiers = KeyModifiers { shift: true, ctrl: false, alt: false, meta: false };

    #[test]
    fn a_multiple_selection_extends_with_shift() {
        let mut list = ListSelection::multiple(5);
        list.click(1, NONE);
        list.key(KeyCode::ArrowDown, SHIFT, false);
        list.key(KeyCode::ArrowDown, SHIFT, false);
        assert_eq!(list.selected(), vec![1, 2, 3]);
        assert_eq!(list.key(KeyCode::End, NONE, false), Outcome::Moved);
        assert_eq!(list.focused(), 4);
    }

    #[test]
    fn shrinking_a_list_keeps_the_anchor_inside_it() {
        // L8-F14: Shift+arrow after a shrink extended from a row that no longer existed.
        let mut list = ListSelection::multiple(10);
        list.click(9, NONE);
        list.set_count(3);
        list.key(KeyCode::ArrowUp, SHIFT, false);
        assert_eq!(list.selected(), vec![1, 2]);
        list.set_count(0);
        assert_eq!(list.key(KeyCode::ArrowDown, SHIFT, false), Outcome::Ignored);
        assert_eq!(list.selected(), Vec::<usize>::new());
    }

    #[test]
    fn a_tree_keeps_expansion_and_focus_when_its_items_change() {
        // L8-F15 (1): replacing the items collapsed the tree and dropped focus.
        let item = |id: &str, parent: Option<&str>| TreeItem {
            id: id.into(),
            parent: parent.map(Into::into),
            label: id.into(),
        };
        let mut tree = TreeNav::new(vec![item("src", None), item("main.rs", Some("src"))]);
        tree.key(KeyCode::ArrowRight, false);
        tree.key(KeyCode::ArrowRight, false);
        assert_eq!(tree.focused(), Some("main.rs"));
        tree.set_items(vec![
            item("src", None),
            item("main.rs", Some("src")),
            item("lib.rs", Some("src")),
        ]);
        assert_eq!(tree.focused(), Some("main.rs"));
        assert_eq!(tree.visible().len(), 3, "src stays expanded");
        tree.set_items(vec![item("docs", None)]);
        assert_eq!(tree.focused(), Some("docs"), "a removed item hands focus to the first");
        assert!(tree.expanded().is_empty(), "removed items are forgotten");
    }

    #[test]
    fn a_deep_wide_tree_lists_every_item_once_and_quickly() {
        // L8-F15 (2): each visited node scanned every item.
        let items = (0..20_000)
            .map(|index| TreeItem {
                id: index.to_string(),
                parent: (index > 0).then(|| ((index - 1) / 2).to_string()),
                label: index.to_string(),
            })
            .collect::<Vec<_>>();
        let mut tree = TreeNav::new(items.clone());
        for item in &items {
            tree.expanded.insert(item.id.clone());
        }
        let started = std::time::Instant::now();
        assert_eq!(tree.visible().len(), 20_000);
        // The quadratic walk took over 2 s here; the linear one takes
        // milliseconds. The bound is loose so a loaded machine does not flake.
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn repeated_ids_show_each_item_once() {
        // Twenty items share the id "a", one at the top and nineteen under
        // "a". Walking by id fans out 19 ways at every level (19^20 rows).
        let mut items = vec![TreeItem { id: "a".into(), parent: None, label: "a".into() }];
        items.extend((0..19).map(|_| TreeItem {
            id: "a".into(),
            parent: Some("a".into()),
            label: "a".into(),
        }));
        let mut tree = TreeNav::new(items);
        tree.toggle("a");
        let started = std::time::Instant::now();
        assert_eq!(tree.visible().len(), 20);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn many_items_under_one_shared_id_walk_in_linear_time() {
        // U19 re-review: every item with the id took the shared child list
        // again, so N items under one id cost N^2 steps (and memory).
        const COUNT: usize = 20_000;
        let mut items = vec![TreeItem { id: "a".into(), parent: None, label: "a".into() }];
        items.extend((1..COUNT).map(|_| TreeItem {
            id: "a".into(),
            parent: Some("a".into()),
            label: "a".into(),
        }));
        let mut tree = TreeNav::new(items);
        tree.toggle("a");
        let started = std::time::Instant::now();
        assert_eq!(tree.visible().len(), COUNT);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn tabs_mirror_in_right_to_left_layouts() {
        let mut tabs = TabsBehaviour::new(3, 1);
        tabs.key(KeyCode::ArrowLeft, true);
        assert_eq!(tabs.selected(), 2);
    }

    // Only the tabs did: in an Arabic application Left closed the item whose
    // children are drawn towards the left, and Right moved a grid's focus left.
    #[test]
    fn left_and_right_change_places_in_right_to_left_layouts() {
        let (left, right) = (KeyCode::ArrowLeft, KeyCode::ArrowRight);
        let mut list = ListSelection::multiple(3);
        list.key(left, NONE, true);
        assert_eq!(list.focused(), 1);
        list.key(right, NONE, true);
        assert_eq!(list.focused(), 0);

        let mut grid = GridNav::new(1, 3);
        grid.key(left, NONE, true);
        assert_eq!(grid.focused(), (0, 1));

        let item = |id: &str, parent: Option<&str>| TreeItem {
            id: id.into(),
            parent: parent.map(Into::into),
            label: id.into(),
        };
        let mut tree = TreeNav::new(vec![item("src", None), item("main", Some("src"))]);
        assert_eq!(tree.key(right, true), Outcome::Ignored);
        assert_eq!(tree.key(left, true), Outcome::Opened);
        tree.key(left, true);
        assert_eq!(tree.focused(), Some("main"));
        tree.key(right, true);
        assert_eq!(tree.focused(), Some("src"));

        let mut entry = DateEntry::new(CalendarDate::default());
        entry.key(left, true);
        assert_eq!(entry.segment(), DateSegment::Month);
        entry.key(right, true);
        assert_eq!(entry.segment(), DateSegment::Year);
    }

    #[test]
    fn a_menu_skips_disabled_items_wraps_and_jumps_by_letter() {
        let mut menu =
            MenuNav::new([("Open".into(), true), ("Save".into(), false), ("Share".into(), true)]);
        menu.key(KeyCode::ArrowDown);
        menu.key(KeyCode::ArrowDown);
        assert_eq!(menu.focused(), Some(2), "Save is disabled");
        menu.key(KeyCode::ArrowDown);
        assert_eq!(menu.focused(), Some(0), "wrapped");
        menu.key(KeyCode::Character('s'));
        assert_eq!(menu.focused(), Some(2));
        assert_eq!(menu.key(KeyCode::Escape), Outcome::Closed);
    }

    #[test]
    fn a_tree_expands_descends_and_climbs() {
        let item = |id: &str, parent: Option<&str>| TreeItem {
            id: id.into(),
            parent: parent.map(Into::into),
            label: id.into(),
        };
        let mut tree = TreeNav::new(vec![
            item("src", None),
            item("main.rs", Some("src")),
            item("README", None),
        ]);
        assert_eq!(tree.visible().len(), 2);
        assert_eq!(tree.key(KeyCode::ArrowRight, false), Outcome::Opened);
        assert_eq!(tree.visible().len(), 3);
        tree.key(KeyCode::ArrowRight, false);
        assert_eq!(tree.focused(), Some("main.rs"));
        tree.key(KeyCode::ArrowLeft, false);
        assert_eq!(tree.focused(), Some("src"));
        assert_eq!(tree.key(KeyCode::ArrowLeft, false), Outcome::Closed);
    }

    // A click left the focus where it was, so the next arrow went on from
    // there; and it "opened" a file, which Left then had to close first.
    #[test]
    fn a_click_in_a_tree_moves_the_focus() {
        let item = |id: &str, parent: Option<&str>| TreeItem {
            id: id.into(),
            parent: parent.map(Into::into),
            label: id.into(),
        };
        let mut tree = TreeNav::new(vec![
            item("src", None),
            item("bin", Some("src")),
            item("main", Some("bin")),
            item("README", None),
        ]);
        assert_eq!(tree.click("README"), Outcome::Activated);
        assert!(tree.expanded().is_empty(), "it has nothing to open");
        tree.key(KeyCode::ArrowUp, false);
        assert_eq!(tree.focused(), Some("src"));

        assert!(tree.focus("main"));
        assert_eq!(tree.visible().len(), 4, "what it is in opened");
        tree.key(KeyCode::ArrowLeft, false);
        assert_eq!(tree.focused(), Some("bin"));
        tree.focus("main");
        tree.toggle("src");
        assert_eq!(tree.focused(), Some("src"), "a hidden item keeps no focus");
        assert_eq!(tree.click("src"), Outcome::Opened);
        assert_eq!(tree.click("src"), Outcome::Closed);

        assert!(!tree.focus("gone"));
        assert_eq!(tree.click("gone"), Outcome::Ignored);
    }

    #[test]
    fn items_that_are_each_others_parents_do_not_hang() {
        let item = |id: &str, parent: &str| TreeItem {
            id: id.into(),
            parent: Some(parent.into()),
            label: id.into(),
        };
        let mut tree = TreeNav::new(vec![item("a", "b"), item("b", "a")]);
        assert!(tree.focus("a"));
        tree.toggle("b");
        assert_eq!(tree.visible(), []);
    }

    #[test]
    fn a_grid_moves_by_cell_and_to_its_corners() {
        let mut grid = GridNav::new(3, 4);
        grid.key(KeyCode::ArrowRight, NONE, false);
        grid.key(KeyCode::ArrowDown, NONE, false);
        assert_eq!(grid.focused(), (1, 1));
        let ctrl = KeyModifiers { ctrl: true, ..NONE };
        grid.key(KeyCode::End, ctrl, false);
        assert_eq!(grid.focused(), (2, 3));
    }

    // Apple's systems have Command where the others have Ctrl.
    #[test]
    fn command_adds_to_a_selection_as_ctrl_does() {
        for held in [KeyModifiers { ctrl: true, ..NONE }, KeyModifiers { meta: true, ..NONE }] {
            let mut list = ListSelection::multiple(4);
            list.click(0, NONE);
            list.click(2, held);
            assert_eq!(list.selected(), [0, 2], "{held:?}");
            assert_eq!(list.key(KeyCode::Character('a'), held, false), Outcome::Selected);
            assert_eq!(list.selected(), [0, 1, 2, 3], "{held:?}");
        }
    }

    #[test]
    fn a_letter_goes_to_the_next_item_that_begins_with_it() {
        let labels = ["Apple", "Banana", "Äpfel", "Avocado"];
        let mut list = ListSelection::single(labels.len());
        assert_eq!(list.typed('a', &labels), Outcome::Selected);
        assert_eq!(list.selected(), [0]);
        list.typed('A', &labels);
        assert_eq!(list.selected(), [3]);
        list.typed('a', &labels);
        assert_eq!(list.selected(), [0], "round the end");
        list.typed('Ä', &labels);
        assert_eq!(list.selected(), [2]);
        assert_eq!(list.typed('z', &labels), Outcome::Ignored);
        let mut many = ListSelection::multiple(labels.len());
        many.click(1, NONE);
        assert_eq!(many.typed('a', &labels), Outcome::Moved);
        assert_eq!((many.focused(), many.selected()), (3, vec![1]));
    }

    #[test]
    fn a_combobox_filters_and_chooses() {
        let mut combo = Combobox::new(vec!["Apple".into(), "Apricot".into(), "Banana".into()]);
        combo.set_query("ap");
        assert_eq!(combo.filtered(), vec![0, 1]);
        combo.key(KeyCode::ArrowDown);
        assert_eq!(combo.key(KeyCode::Enter), Outcome::Selected);
        assert_eq!(combo.chosen(), Some(1));
        assert!(!combo.is_open());
        assert_eq!(combo.key(KeyCode::Home), Outcome::Ignored, "the caret's while it is closed");
        assert_eq!(combo.highlighted(), Some(1));
    }

    #[test]
    fn date_entry_keeps_the_day_valid() {
        let mut entry = DateEntry::new(CalendarDate::new(2024, 1, 31).unwrap_or_default());
        entry.key(KeyCode::ArrowRight, false);
        entry.key(KeyCode::ArrowUp, false);
        assert_eq!(entry.date(), CalendarDate::new(2024, 2, 29).unwrap_or_default());
        entry.key(KeyCode::ArrowRight, false);
        entry.key(KeyCode::ArrowUp, false);
        assert_eq!(entry.date(), CalendarDate::new(2024, 2, 1).unwrap_or_default(), "wraps");
        let last = CalendarDate::new(CalendarDate::MAX_YEAR, 1, 1).unwrap_or_default();
        let mut entry = DateEntry::new(last);
        entry.key(KeyCode::ArrowUp, false);
        assert_eq!(entry.date(), last, "stops at the last year");
    }
}
