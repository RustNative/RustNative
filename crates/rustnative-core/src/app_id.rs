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

use std::error::Error;
use std::fmt;

/// The longest id: a folder name on every file system the backends use,
/// and short enough for the longest name built from it — the Windows
/// single-instance listener's window class, `RustNative.DeepLink.<id>`, an
/// atom of at most 255 characters (`GlobalAddAtomW` refuses 256), so 235.
pub const MAX_LEN: usize = 235;

/// What is wrong with an application id: a predicate, for a message that
/// names the id before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AppIdError {
    /// It is longer than [`MAX_LEN`] bytes.
    TooLong,
    /// It has fewer than two parts, or an empty one.
    NotReverseDomain,
    /// A part does not start with a letter, or holds a character that an id
    /// does not.
    BadPart,
    /// It starts with a name Windows reserves for a device.
    DeviceName,
}

impl fmt::Display for AppIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(f, "is longer than {MAX_LEN} bytes"),
            Self::NotReverseDomain => {
                f.write_str("is not a reverse domain name like `com.example.app`")
            }
            Self::BadPart => f.write_str(
                "has a part that does not start with a letter or holds a character other than \
                 ASCII letters, digits, `-`, and `_`",
            ),
            Self::DeviceName => f.write_str(
                "starts with a name Windows reserves for a device (`con`, `nul`, `com1`, …)",
            ),
        }
    }
}

impl Error for AppIdError {}

/// Whether `id` is a reverse domain name an application can be keyed by:
/// at most [`MAX_LEN`] bytes, two or more `.`-separated parts, each a
/// letter followed by ASCII letters, digits, `-`, or `_`, and not starting
/// with a name Windows reads as a device (`con`, `nul`, `com1`, …).
///
/// # Errors
///
/// What is wrong with `id`.
pub fn check(id: &str) -> Result<(), AppIdError> {
    if id.len() > MAX_LEN {
        return Err(AppIdError::TooLong);
    }
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
        return Err(AppIdError::NotReverseDomain);
    }
    if !parts.iter().all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic())
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    }) {
        return Err(AppIdError::BadPart);
    }
    if crate::crash::is_device_name(id) {
        return Err(AppIdError::DeviceName);
    }
    Ok(())
}

/// An application id that [`check`] refused. Why, an [`AppIdError`], is its
/// [`source`](Error::source).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidAppId {
    id: String,
    reason: AppIdError,
}

impl fmt::Display for InvalidAppId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "the application id {:?} {}", self.id, self.reason)
    }
}

impl Error for InvalidAppId {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.reason)
    }
}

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

    // ERR-1
    #[test]
    fn a_refused_id_says_which_rule_it_breaks() {
        for (id, error, said) in [
            ("a.".to_owned() + &"b".repeat(MAX_LEN), AppIdError::TooLong, "235 bytes"),
            ("notes".to_owned(), AppIdError::NotReverseDomain, "reverse domain name"),
            ("com.1example".to_owned(), AppIdError::BadPart, "start with a letter"),
            ("con.example".to_owned(), AppIdError::DeviceName, "a device"),
        ] {
            assert_eq!(check(&id), Err(error), "{id:?}");
            assert!(error.to_string().contains(said), "{error}");
        }
    }

    // L5-F1: every accepted id is one folder name under any base.
    #[test]
    fn every_accepted_id_stays_inside_its_base() {
        let base = std::path::Path::new("base");
        let alphabet = ['a', 'Z', '0', '.', '-', '_', '/', '\\', ':', ' ', '\u{e9}'];
        let mut seed = 0x2545_f491_u32;
        for _ in 0..if cfg!(miri) { 1_000 } else { 20_000 } {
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
