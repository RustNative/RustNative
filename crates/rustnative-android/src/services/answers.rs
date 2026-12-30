//! Answers to come from another activity: which request a request code
//! names (`REQUEST_BASE` plus a token).

use std::collections::HashMap;

/// Tokens stay below this, so a request code stays a 16-bit one.
pub(crate) const TOKENS: i32 = 0x1000;

/// `RnServices.REQUEST_BASE`: request codes are this plus a token.
const REQUEST_BASE: i32 = 0x5200;

/// `RnServices.OPENS`: in the code of a request to open a document.
const OPENS: i32 = TOKENS;

/// The token in `request`, and whether it was to open a document. `None` for
/// a code of the application's own activity or of a view in it, which every
/// result passes with ours.
pub(crate) fn token_of(request: i32) -> Option<(i32, bool)> {
    let ours = request.checked_sub(REQUEST_BASE).filter(|code| (0..OPENS + TOKENS).contains(code));
    ours.map(|code| (code % TOKENS, code & OPENS != 0))
}

/// How many runs of the application begin at tokens of their own.
const RUNS: i32 = 16;

/// The requests started and not yet answered, by token.
///
/// A token is given out again only once its request was answered or never
/// started, however many requests came between, so an answer always reaches
/// the request it answers (L6-F34).
///
/// Android may end the process while the person is at a request, and give
/// the answer to the next one. Each run counts from another place, so the
/// answer names none of the new run's requests, which nobody has answered.
#[derive(Debug)]
pub(crate) struct Answers<S> {
    waiting: HashMap<i32, S>,
    next: i32,
}

impl<S> Answers<S> {
    /// For the application's run number `run`.
    pub(crate) fn of_run(run: i32) -> Self {
        Self { waiting: HashMap::new(), next: run.rem_euclid(RUNS) * (TOKENS / RUNS) }
    }

    /// Keeps `sender` under a token no unanswered request has; `None` when
    /// every token is taken.
    pub(crate) fn ask(&mut self, sender: S) -> Option<i32> {
        let token = (0..TOKENS)
            .map(|step| (self.next + step) % TOKENS)
            .find(|token| !self.waiting.contains_key(token))?;
        self.next = (token + 1) % TOKENS;
        self.waiting.insert(token, sender);
        Some(token)
    }

    /// Takes who waits for `token`: it was answered, or never started.
    pub(crate) fn take(&mut self, token: i32) -> Option<S> {
        self.waiting.remove(&token)
    }
}

#[cfg(test)]
mod tests {
    use super::{Answers, TOKENS, token_of};

    // L6-F34: tokens wrapped at 4,096 whatever was still waiting, so a late
    // answer to an old request resolved a new one.
    #[test]
    fn a_token_is_not_given_out_again_while_its_request_waits() {
        let mut answers = Answers::of_run(0);
        let old = answers.ask("old").expect("a token");
        for _ in 0..TOKENS * 2 {
            let token = answers.ask("new").expect("a token");
            assert_ne!(token, old, "the old request still waits");
            assert_eq!(answers.take(token), Some("new"));
        }
        assert_eq!(answers.take(old), Some("old"));
        assert_eq!(answers.take(old), None, "answered once");
    }

    // A result another part of the application had asked for answered the
    // request whose token its code gave, or came as a document to open.
    #[test]
    fn only_a_code_of_ours_has_a_token() {
        assert_eq!(token_of(0x5205), Some((5, false)));
        assert_eq!(token_of(0x6205), Some((5, true)));
        assert_eq!(token_of(0x5200), Some((0, false)));
        assert_eq!(token_of(0x71ff), Some((TOKENS - 1, true)));
        for other in [0x7205, 0x8205, 0x7200, 0x51ff, 0x4205, 1, 0, -1, i32::MIN, i32::MAX] {
            assert_eq!(token_of(other), None, "{other:#x}");
        }
    }

    // Every run counted from 0: the document that the last run's request had
    // chosen answered the new run's first.
    #[test]
    fn an_answer_to_the_last_run_reaches_no_request_of_this_one() {
        for run in [1, 2, 16, i32::MAX] {
            let mut last = Answers::of_run(run - 1);
            let old: Vec<i32> = (0..200).filter_map(|_| last.ask(())).collect();
            let mut now = Answers::of_run(run);
            for _ in 0..200 {
                let token = now.ask(()).expect("a token");
                assert!(!old.contains(&token), "run {run}: {token}");
            }
        }
    }

    #[test]
    fn a_full_table_refuses_rather_than_replacing() {
        let mut answers = Answers::of_run(3);
        for request in 0..TOKENS {
            assert!(answers.ask(request).is_some());
        }
        assert_eq!(answers.ask(-1), None);
        assert!(answers.take(7).is_some());
        assert_eq!(answers.ask(-1), Some(7), "a freed token is used");
    }
}
