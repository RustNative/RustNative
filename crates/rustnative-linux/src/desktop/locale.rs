//! The person's locale, as the POSIX environment states it.
//!
//! glibc resolves a category's locale from `LC_ALL`, then the category's
//! own variable, then `LANG`; the interface language is `LC_MESSAGES`'s.
//! What each name asks for is the core's to say ([`Locale::from_posix`]).

use rustnative_core::Locale;

/// The locale the person's interface language is in, from `variable` (an
/// environment lookup).
#[must_use]
pub fn from_environment(variable: impl Fn(&str) -> Option<String>) -> Option<Locale> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(variable)
        .find_map(|value| Locale::from_posix(&value))
}

/// This process's interface locale, or the portable default. A test states
/// its thread's instead: the variables are the whole process's.
#[must_use]
pub fn current() -> Locale {
    #[cfg(test)]
    if let Some(stated) = STATED.with_borrow(Clone::clone) {
        return from_environment(|name| (name == "LC_ALL").then(|| stated.clone()))
            .unwrap_or_default();
    }
    from_environment(|name| std::env::var(name).ok()).unwrap_or_default()
}

/// A POSIX locale name as a BCP 47 tag, or `None` for `C`/`POSIX`.
#[must_use]
pub fn bcp47(posix: &str) -> Option<String> {
    Locale::from_posix(posix).map(|locale| locale.tag().to_owned())
}

#[cfg(test)]
thread_local! {
    /// The `LC_ALL` that [`current`] reads on this thread, when stated.
    pub(crate) static STATED: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lc_all_wins_then_messages_then_lang() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(
            from_environment(env(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "fr_FR.UTF-8")])),
            Some(Locale::new("fr-FR"))
        );
        assert_eq!(
            from_environment(env(&[("LANG", "en_US.UTF-8"), ("LC_ALL", "he_IL.UTF-8")])),
            Some(Locale::new("he-IL"))
        );
        assert_eq!(from_environment(env(&[("LANG", "C.UTF-8")])), None);
    }
}
