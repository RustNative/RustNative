//! When a changed value goes to its store while the application goes on.
//!
//! One rule for every backend, kept with each value that waits:
//!
//! - A new or changed value is saved [`SAVE_DELAY`] after its first change
//!   that is not saved yet, whatever any other value does. Later changes and
//!   other events do not put it off, so a person who types without a pause
//!   loses no more than that.
//! - A value the store refused is tried again after a pause that doubles with
//!   every refusal in a row, up to 48 s. Only the store's own answer for that
//!   value counts, and one that it takes starts again from nothing. The pause
//!   starts when the application hears the answer of a save made on a thread,
//!   which is up to [`SAVE_DELAY`] after the store gave it.
//!
//! A backend owns a timer and nothing else of this:
//! [`crate::Application::save_when_due`].

use std::time::Duration;

/// How long a changed value may wait to be saved while the application goes
/// on ([`crate::Application::save_when_due`]).
pub const SAVE_DELAY: Duration = Duration::from_millis(1500);

/// The pause after `refused` refusals in a row.
fn pause(refused: u32) -> Duration {
    SAVE_DELAY * (1 << refused.min(5))
}

/// A value that is not known to be in the store.
///
/// Its time to be saved is decided the next time someone who knows the time
/// asks for it ([`Self::due`]), and from then on only comes nearer, until it
/// was tried.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Waiting {
    /// How many times in a row the store refused it.
    refused: u32,
    /// Whether it changed since the store last refused it.
    changed: bool,
    due: Option<Duration>,
}

impl Waiting {
    /// It has another value now.
    pub(super) fn change(&mut self) {
        self.changed = true;
    }

    /// The store was asked, and refused it.
    pub(super) fn refuse(self) -> Self {
        Self { refused: self.refused.saturating_add(1), changed: false, due: None }
    }

    /// The store was to be asked, and was not: its time is over.
    pub(super) fn put_back(self) -> Self {
        Self { due: None, ..self }
    }

    /// Changed again while the store was asked for the value `asked` had.
    pub(super) fn after(self, asked: Self) -> Self {
        Self { refused: asked.refused, ..self }
    }

    /// When it is to be saved, on the clock `now` was read from.
    pub(super) fn due(&mut self, now: Duration) -> Duration {
        let pause = if self.changed { SAVE_DELAY } else { pause(self.refused) };
        let latest = now.saturating_add(pause);
        let due = self.due.map_or(latest, |due| due.min(latest));
        self.due = Some(due);
        due
    }

    /// Whether a save made now takes it along: when its time has come, and
    /// before that unless the store refused it.
    pub(super) fn goes_along(mut self, now: Duration) -> bool {
        self.refused == 0 || self.due(now) <= now
    }
}
