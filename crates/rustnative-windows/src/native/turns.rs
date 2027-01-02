//! The turns at the harness lock (`harness::exclusive`): whoever came first is
//! next, and nobody waits for good.

use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

use super::harness::com_window;

/// How often a thread that waits for its turn looks for calls into it.
const LOOK: Duration = Duration::from_millis(5);

/// Everybody who has the turn or waits for it, in the order they came. The
/// first has it.
struct Line {
    next: u64,
    all: VecDeque<(u64, String)>,
    /// Since when the first has it.
    since: Option<Instant>,
}

impl Line {
    fn join(&mut self, name: String, now: Instant) -> u64 {
        if self.all.is_empty() {
            self.since = Some(now);
        }
        self.next += 1;
        self.all.push_back((self.next, name));
        self.next
    }

    fn has_turn(&self, number: u64) -> bool {
        self.all.front().is_some_and(|first| first.0 == number)
    }

    fn pass_on(&mut self, now: Instant) {
        self.all.pop_front();
        self.since = Some(now);
    }

    /// Takes one who waits out of the line: the turn never comes to it.
    fn give_up(&mut self, number: u64) {
        self.all.retain(|one| one.0 != number);
    }

    /// How much longer the one who has the turn may keep it, or what to say of
    /// one who has had it for `longest`.
    fn left(&self, longest: Duration, now: Instant) -> Result<Duration, String> {
        let had = self.since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        if let Some(left) = longest.checked_sub(had).filter(|left| !left.is_zero()) {
            return Ok(left);
        }
        let holder = self.all.front().map_or("nobody", |first| first.1.as_str());
        Err(format!("`{holder}` has had the harness lock for {} s", had.as_secs()))
    }
}

pub(crate) struct Turns {
    line: Mutex<Line>,
    moved: Condvar,
    longest: Duration,
}

impl Turns {
    /// Turns of which each may take `longest` while others wait.
    pub(crate) const fn new(longest: Duration) -> Self {
        let line = Line { next: 0, all: VecDeque::new(), since: None };
        Self { line: Mutex::new(line), moved: Condvar::new(), longest }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a turn of this thread's. Where COM is on the thread, the
    /// calls into it are answered meanwhile: the test that has the turn may
    /// wait for the client one is from.
    ///
    /// # Panics
    ///
    /// Panics once the same thread has had the turn for too long, and names
    /// it. How many were before this one does not count.
    pub(crate) fn take(&self) {
        let com = com_window();
        let name = std::thread::current().name().unwrap_or("a thread without a name").to_owned();
        let mut line = self.line();
        let mine = line.join(name, Instant::now());
        while !line.has_turn(mine) {
            let left = match line.left(self.longest, Instant::now()) {
                Ok(left) => left,
                Err(told) => {
                    line.give_up(mine);
                    drop(line);
                    // At once as well: what a test panics with is shown when
                    // all have ended, and the one named may never.
                    drop(writeln!(std::io::stderr(), "{told}"));
                    panic!("{told}");
                }
            };
            let wait = if com.is_some() { left.min(LOOK) } else { left };
            line = self.moved.wait_timeout(line, wait).unwrap_or_else(PoisonError::into_inner).0;
            let Some(com) = com else { continue };
            drop(line);
            let mut message = MSG::default();
            // SAFETY: `message` is writable, and the window is this thread's;
            // what is for its others stays in the queue.
            unsafe {
                while PeekMessageW(&raw mut message, com, 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&raw const message);
                }
            }
            line = self.line();
        }
    }

    /// Ends this thread's turn.
    pub(crate) fn pass_on(&self) {
        self.line().pass_on(Instant::now());
        self.moved.notify_all();
    }

    /// Ends the turn of a thread that ends and never gave it back, and answers
    /// what to say of it.
    pub(crate) fn pass_on_forgotten(&self) -> String {
        let holder = self.line().all.front().map_or_else(String::new, |first| first.1.clone());
        self.pass_on();
        format!("`{holder}` ended and had not given the harness lock back; the next has it")
    }

    /// Whether a thread has its turn now.
    pub(crate) fn is_taken(&self) -> bool {
        !self.line().all.is_empty()
    }

    /// Whether the thread of this name has its turn or waits for it.
    pub(crate) fn has_in_line(&self, name: &str) -> bool {
        self.line().all.iter().any(|one| one.1 == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONGEST: Duration = Duration::from_secs(600);
    const SHORTER: Duration = Duration::from_secs(599);

    fn line(names: &[&str], now: Instant) -> Line {
        let mut line = Line { next: 0, all: VecDeque::new(), since: None };
        for name in names {
            line.join((*name).to_owned(), now);
        }
        line
    }

    // Numbers in a row would have stopped at the one that is not there.
    #[test]
    fn who_gives_up_is_passed_over_and_the_others_keep_their_order() {
        let now = Instant::now();
        let mut line = line(&["first", "second", "third", "fourth"], now);
        line.give_up(2);
        line.give_up(3);
        assert!(line.has_turn(1), "who has the turn keeps it");
        line.pass_on(now);
        assert!(line.has_turn(4), "the next one that is still there");
        line.pass_on(now);
        assert!(line.all.is_empty());
    }

    #[test]
    fn a_long_line_of_short_turns_is_too_long_for_nobody() {
        let mut now = Instant::now();
        let mut line = line(&["a test"; 10], now);
        for _ in 0..9 {
            now += SHORTER;
            assert_eq!(line.left(LONGEST, now), Ok(Duration::from_secs(1)));
            line.pass_on(now);
        }
        now += LONGEST;
        line.left(LONGEST, now).expect_err("the same one for too long");
    }

    #[test]
    fn a_turn_that_is_forgotten_goes_on_and_is_told_with_its_name() {
        static TURNS: Turns = Turns::new(LONGEST);
        let forgets = std::thread::Builder::new().name("the one that forgets".to_owned());
        forgets.spawn(|| TURNS.take()).expect("a thread").join().expect("its turn");
        let told = TURNS.pass_on_forgotten();
        assert!(told.starts_with("`the one that forgets` ended"), "{told}");
        assert!(!TURNS.is_taken(), "nobody else was in the line");
    }

    #[test]
    fn a_turn_that_does_not_end_is_told_with_its_name_and_the_next_come_after_it() {
        static TURNS: Turns = Turns::new(Duration::from_millis(50));
        let (taken, turn) = std::sync::mpsc::channel();
        let (ends, end) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::Builder::new().name("the one that hangs".to_owned());
        let holder = holder.spawn(move || {
            TURNS.take();
            taken.send(()).expect("somebody waits for it");
            end.recv().expect_err("nobody sends");
            TURNS.pass_on();
        });
        turn.recv().expect("the other's turn");
        for _ in 0..2 {
            let waits = std::thread::spawn(|| TURNS.take());
            let begun = Instant::now();
            while !waits.is_finished() {
                assert!(begun.elapsed() < Duration::from_secs(20), "it waits for good");
                std::thread::yield_now();
            }
            let told = waits.join().expect_err("no turn came");
            let told = told.downcast::<String>().expect("a text");
            assert!(
                told.starts_with("`the one that hangs` has had the harness lock for"),
                "{told}"
            );
        }
        drop(ends);
        holder.expect("a thread").join().expect("it ends late");
        assert!(!TURNS.is_taken(), "those that gave up are still in the line");
        TURNS.take();
        TURNS.pass_on();
    }
}
