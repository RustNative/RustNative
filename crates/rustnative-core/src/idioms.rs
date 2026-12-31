//! How the host lays out and dismisses things. Here, above [`crate::wire`] in
//! the module map, since a page says it on the wire; public in
//! [`crate::environment`].

/// How a host lays out and dismisses things: what differs even for the same
/// control (`C23`). The whole table for Windows is `docs/idioms/windows.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Idioms {
    /// Whether the confirming button comes before the cancelling one
    /// (Windows: OK, Cancel) or after (macOS, GNOME, Android: Cancel, OK).
    pub confirm_first: bool,
    /// Whether Escape cancels a dialog.
    pub escape_dismisses: bool,
}

impl Idioms {
    /// Windows: OK then Cancel, Escape cancels.
    #[must_use]
    pub const fn windows() -> Self {
        Self { confirm_first: true, escape_dismisses: true }
    }

    /// Apple's systems: Cancel then OK, Escape cancels.
    #[must_use]
    pub const fn macos() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// GNOME: Cancel then OK, Escape cancels.
    #[must_use]
    pub const fn gnome() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// Android: the dismissing action and then the confirming one, which is
    /// at the end; Escape cancels, as Back does.
    #[must_use]
    pub const fn android() -> Self {
        Self { confirm_first: false, escape_dismisses: true }
    }

    /// Those of `platform`, as a browser names it (`navigator.platform`,
    /// `Sec-CH-UA-Platform`): Windows' where it names none.
    ///
    /// ```
    /// use rustnative_core::Idioms;
    ///
    /// assert_eq!(Idioms::of("MacIntel"), Idioms::macos());
    /// assert_eq!(Idioms::of(""), Idioms::windows());
    /// ```
    #[must_use]
    pub fn of(platform: &str) -> Self {
        let platform = platform.to_ascii_lowercase();
        let begins = |names: &[&str]| names.iter().any(|name| platform.starts_with(name));
        if platform.is_empty() || begins(&["win"]) {
            Self::windows()
        } else if begins(&["mac", "ios", "iphone", "ipad", "ipod"]) {
            Self::macos()
        } else if begins(&["android"]) {
            Self::android()
        } else {
            // Linux, by which an Android browser may go too, and Chrome OS.
            Self::gnome()
        }
    }
}

impl Default for Idioms {
    /// Windows'.
    fn default() -> Self {
        Self::windows()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_says_which_system_it_runs_on() {
        for (first, systems) in [
            (true, ["Win32", "Windows", ""].as_slice()),
            (false, ["MacIntel", "macOS", "iPhone", "iOS", "Android", "Linux x86_64"].as_slice()),
        ] {
            for system in systems {
                assert_eq!(Idioms::of(system).confirm_first, first, "{system}");
            }
        }
    }
}
