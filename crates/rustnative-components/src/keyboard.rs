//! The keyboard in a list or a tree: it is at the current row, the one an
//! arrow key goes on from. The row is the only one Tab stops at, what it does
//! on Enter and Space is its own click, and a screen reader reads that row.

use rustnative_core::InputRequests;

/// Which row, named by a `K`, has the keyboard.
#[derive(Debug)]
pub(crate) struct Keyboard<K> {
    at: Option<K>,
    /// Whether it is to come to the current row though no row has it: a host
    /// may give a button that was clicked no focus.
    comes: bool,
    /// Where it may still arrive though the current row is another by now:
    /// where it was asked to go, and where it was as it left.
    due: Vec<K>,
}

impl<K> Default for Keyboard<K> {
    fn default() -> Self {
        Self { at: None, comes: false, due: Vec::new() }
    }
}

/// How many moves can be under way: a host far away answers late.
const UNDER_WAY: usize = 16;

impl<K: PartialEq + Clone> Keyboard<K> {
    /// The person works in the list: the keyboard goes where they do.
    pub(crate) fn goes_along(&mut self) {
        self.comes = true;
    }

    /// The keyboard came to `row`. Whether the person took it there, so that
    /// it is the current row now.
    pub(crate) fn came(&mut self, row: &K, current: &K) -> bool {
        self.at = Some(row.clone());
        if row == current {
            self.due.clear();
            return false;
        }
        let due = self.due.iter().position(|due| due == row);
        match due {
            Some(due) => drop(self.due.drain(..=due)),
            None => self.due.clear(),
        }
        due.is_none()
    }

    /// The keyboard left the row it was at: from now on it is not taken along,
    /// also not to a new current row when the one it left is deleted.
    pub(crate) fn left(&mut self) {
        if let Some(row) = self.at.take() {
            self.note_due(row);
        }
    }

    /// Asks for the keyboard at the `current` row, whose node is `key`, unless
    /// it is there, or is in no row and the person elsewhere.
    pub(crate) fn follow(
        &mut self,
        input: &InputRequests,
        current: K,
        key: impl FnOnce() -> String,
    ) {
        let comes = std::mem::take(&mut self.comes);
        if self.at.as_ref() != Some(&current) && (comes || self.at.is_some()) {
            input.focus(key());
            self.note_due(current);
        }
    }

    fn note_due(&mut self, row: K) {
        if self.due.len() == UNDER_WAY {
            self.due.remove(0);
        }
        self.due.push(row);
    }
}
