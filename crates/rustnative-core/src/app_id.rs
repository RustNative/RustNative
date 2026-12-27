//! The application id's grammar, checked in one place: `rustnative.toml`'s
//! `app.id` (the CLI), `rustnative_host::AppIdentity` (the running
//! application), and what takes an id directly — each platform's
//! `with_app_id`, `FileStateStore::for_app` of the desktop backends, and the
//! terminal's `state_directory` — all call [`check`]. So a project the CLI
//! accepts never fails to start, and an id the application runs with is
//! always a single plain folder name: it names the state and crash folders,
//! the stored secrets, and the single-instance key (L5-F1, L6-F56).
//!
//! Not checked is the id an application itself gives to the secure stores'
//! `new`, which take any text, and to `crash::install`, which takes any plain
//! folder name. `rustnative_host` gives them an identity's id.

/// The longest id: a folder name on every file system the backends use,
/// and short enough for the longest name built from it — the Windows
/// single-instance listener's window class, `RustNative.DeepLink.<id>`, an
/// atom of at most 255 characters (`GlobalAddAtomW` refuses 256), so 235.
pub const MAX_LEN: usize = 235;

/// Whether `id` is a reverse domain name an application can be keyed by:
/// at most [`MAX_LEN`] bytes, two or more `.`-separated parts, each a
/// letter followed by ASCII letters, digits, `-`, or `_`, and not starting
/// with a name Windows reads as a device (`con`, `nul`, `com1`, …).
///
/// # Errors
///
/// What is wrong with `id`, for a message that names it.
pub fn check(id: &str) -> Result<(), &'static str> {
    if id.len() > MAX_LEN {
        return Err("is longer than 235 bytes");
    }
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
        return Err("is not a reverse domain name like `com.example.app`");
    }
    if !parts.iter().all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic())
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    }) {
        return Err("has a part that does not start with a letter or holds a character other \
                    than ASCII letters, digits, `-`, and `_`");
    }
    if crate::crash::is_device_name(id) {
        return Err("starts with a name Windows reserves for a device (`con`, `nul`, `com1`, …)");
    }
    Ok(())
}

/// An application id that [`check`] refused, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidAppId {
    id: String,
    reason: &'static str,
}

impl std::fmt::Display for InvalidAppId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the application id {:?} {}", self.id, self.reason)
    }
}

impl std::error::Error for InvalidAppId {}

/// `id`, if [`check`] accepts it: how everything that is given an
/// application id takes it.
///
/// # Errors
///
/// `id` is no reverse domain name an application can be keyed by.
pub fn checked(id: impl Into<String>) -> Result<String, InvalidAppId> {
    let id = id.into();
    match check(&id) {
        Ok(()) => Ok(id),
        Err(reason) => Err(InvalidAppId { id, reason }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L5-F1
    #[test]
    fn an_id_is_a_plain_reverse_domain_name() {
        for id in [
            "",
            ".",
            "..",
            "notes",
            "../x.y",
            "com..example",
            ".com.example",
            "com.example.",
            r"C:\x.y",
            "a/b.c",
            "com.example.my app",
            "com.1example",
            "con.example",
            "NUL.app",
            "com1.example",
            "com.example.caf\u{e9}",
        ] {
            assert!(check(id).is_err(), "{id:?}");
        }
        assert!(check(&format!("a.{}", "b".repeat(MAX_LEN - 1))).is_err());
        assert_eq!(check(&format!("a.{}", "b".repeat(MAX_LEN - 2))), Ok(()));
        for id in ["com.example.notes", "RustNative.DataDemo", "dev.rustnative.i18n-demo", "a.b_c"]
        {
            assert_eq!(check(id), Ok(()), "{id:?}");
        }
    }

    // L5-F1: every accepted id is one folder name under any base.
    #[test]
    fn every_accepted_id_stays_inside_its_base() {
        let base = std::path::Path::new("base");
        let alphabet = ['a', 'Z', '0', '.', '-', '_', '/', '\\', ':', ' ', '\u{e9}'];
        let mut seed = 0x2545_f491_u32;
        for _ in 0..20_000 {
            let length = 1 + (seed % 12) as usize;
            let id: String = (0..length)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    alphabet[seed as usize % alphabet.len()]
                })
                .collect();
            if check(&id).is_ok() {
                let folder = crate::crash::directory_in(base, &id).expect("a crash folder");
                assert_eq!(folder.parent().and_then(std::path::Path::parent), Some(base), "{id:?}");
            }
        }
    }
}
