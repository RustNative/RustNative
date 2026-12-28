//! Secrets on the local machine: a value that is not printed ([`Secret`]),
//! where a process keeps the files only its own user may read, and how a
//! presented token is compared.
//!
//! The inspection server publishes its token in a file, and the
//! development agent writes the executables it is sent before running
//! them. The files are [`crate::fs`]'s private ones, named here too: see
//! its "Private files".

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroize;

/// What stands for a value that is not shown, in what is printed or recorded.
pub(crate) const REDACTED: &str = "[redacted]";

/// A value that must not be logged: `Debug` and `Display` print
/// `[redacted]`, and reading it is an explicit [`Secret::expose`]. It is
/// overwritten with zeros when it is dropped, and so is each clone of it.
///
/// **Only what is in here is cleared.** Any other copy is not: one made of what
/// `expose` gave, the text it was read from, the frame or header it is sent in,
/// and what the allocator, the transport or a swapped page keeps of those.
///
/// `rustnative_server::config` exports it too, where it was until 2026-12.
///
/// Migration, 2026-12: `T` must be [`Zeroize`] (byte arrays, `String`, and
/// `Vec<u8>` are), and there is no `==`, whose time tells how much of a
/// guess was right; compare with [`constant_time_eq`].
///
/// ```compile_fail,E0369
/// use rustnative_core::secret::Secret;
/// let same = Secret::new([1u8; 32]) == Secret::new([1u8; 32]);
/// ```
#[derive(Clone, Default)]
pub struct Secret<T: Zeroize>(T);

impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> Secret<T> {
    /// Wraps `value`.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The value, for the one place that needs it.
    pub const fn expose(&self) -> &T {
        &self.0
    }

    /// The value, to be written in place: one made elsewhere and moved in
    /// leaves a copy that nothing clears.
    pub const fn expose_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

impl<T: Zeroize> fmt::Display for Secret<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

impl<'de, T: Zeroize + Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The error for a value of the wrong type quotes it. serde's for no
        // value at all has only the setting's name, which says what to set.
        T::deserialize(deserializer).map(Self).map_err(|error| {
            if error.to_string().starts_with("missing field `") {
                error
            } else {
                serde::de::Error::custom("a secret that cannot be read as its type")
            }
        })
    }
}

/// Serializes as `"[redacted]"`, so a configuration dump cannot leak it.
impl<T: Zeroize> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(REDACTED)
    }
}

pub use crate::fs::{
    check_private_directory, create_private_executable, create_private_file, private_directory,
    user_directory,
};

/// Whether `left` and `right` are equal, compared without leaking where
/// the first difference is. The length is not secret: slices of different
/// lengths compare unequal at once.
///
/// ```
/// use rustnative_core::secret::constant_time_eq;
///
/// assert!(constant_time_eq(b"token", b"token"));
/// assert!(!constant_time_eq(b"token", b"tokem"));
/// assert!(!constant_time_eq(b"token", b"tok"));
/// ```
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.ct_eq(right).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_and_unequal_tokens() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"0123abcd", b"0123abcd"));
        assert!(!constant_time_eq(b"0123abcd", b"0123abce"));
        assert!(!constant_time_eq(b"0123abcd", b"0123abc"));
    }

    #[test]
    fn a_dropped_secret_is_cleared() {
        struct Watched<'a>(&'a std::cell::Cell<bool>);
        impl Zeroize for Watched<'_> {
            fn zeroize(&mut self) {
                self.0.set(true);
            }
        }
        let cleared = std::cell::Cell::new(false);
        drop(Secret::new(Watched(&cleared)));
        assert!(cleared.get());
    }

    #[test]
    fn a_secret_is_not_printed() {
        let secret = Secret::new("hunter2".to_owned());
        let printed = format!("{secret:?} {secret} {}", serde_json::to_string(&secret).unwrap());
        assert_eq!(printed, "[redacted] [redacted] \"[redacted]\"");
        assert_eq!(secret.expose(), "hunter2");
    }
}
