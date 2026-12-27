//! Answers to come from another activity: which request a request code
//! names (`REQUEST_BASE` plus a token).

use std::collections::HashMap;

/// Tokens stay below this, so a request code stays a 16-bit one.
pub(crate) const TOKENS: i32 = 0x1000;

/// The requests started and not yet answered, by token.
///
/// A token is given out again only once its request was answered or never
/// started, however many requests came between, so an answer always reaches
/// the request it answers (L6-F34).
#[derive(Debug)]
pub(crate) struct Answers<S> {
    waiting: HashMap<i32, S>,
    next: i32,
}

impl<S> Default for Answers<S> {
    fn default() -> Self {
        Self { waiting: HashMap::new(), next: 0 }
    }
}

impl<S> Answers<S> {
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
    use super::{Answers, TOKENS};

    // L6-F34: tokens wrapped at 4,096 whatever was still waiting, so a late
    // answer to an old request resolved a new one.
    #[test]
    fn a_token_is_not_given_out_again_while_its_request_waits() {
        let mut answers = Answers::default();
        let old = answers.ask("old").expect("a token");
        for _ in 0..TOKENS * 2 {
            let token = answers.ask("new").expect("a token");
            assert_ne!(token, old, "the old request still waits");
            assert_eq!(answers.take(token), Some("new"));
        }
        assert_eq!(answers.take(old), Some("old"));
        assert_eq!(answers.take(old), None, "answered once");
    }

    #[test]
    fn a_full_table_refuses_rather_than_replacing() {
        let mut answers = Answers::default();
        for request in 0..TOKENS {
            assert!(answers.ask(request).is_some());
        }
        assert_eq!(answers.ask(-1), None);
        assert_eq!(answers.take(7), Some(7));
        assert_eq!(answers.ask(-1), Some(7), "a freed token is used");
    }
}
