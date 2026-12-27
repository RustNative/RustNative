//! Secrets on the local machine: where a process keeps the files only its
//! own user may read, and how a presented token is compared.
//!
//! The inspection server publishes its token in a file, and the
//! development agent writes the executables it is sent before running
//! them. The files are [`crate::fs`]'s private ones, named here too: see
//! its "Private files".

use subtle::ConstantTimeEq as _;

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
}
