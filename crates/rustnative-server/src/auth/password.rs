//! Password hashing with Argon2id (the OWASP recommendation), in the PHC
//! string format, so parameters can be raised later without breaking the
//! hashes already stored.
//!
//! ```
//! use rustnative_server::auth::password::{hash, verify};
//!
//! let stored = hash("correct horse battery staple").unwrap();
//! assert!(stored.starts_with("$argon2id$"));
//! assert!(verify("correct horse battery staple", &stored));
//! assert!(!verify("Tr0ub4dor&3", &stored));
//! ```

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use rustnative_core::AppError;

/// Why a password was not hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PasswordError {
    /// The system has no randomness for the salt.
    NoRandomness(AppError),
    /// Argon2 does not take the password (one longer than 4 GiB).
    Unusable(AppError),
}

impl std::fmt::Display for PasswordError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRandomness(error) | Self::Unusable(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for PasswordError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoRandomness(error) | Self::Unusable(error) => Some(error.as_error()),
        }
    }
}

/// Hashes `password` with a fresh random salt.
///
/// # Errors
///
/// The system has no randomness, or the password is unusable (for example
/// longer than Argon2 accepts).
pub fn hash(password: &str) -> Result<String, PasswordError> {
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt).map_err(|error| PasswordError::NoRandomness(error.into()))?;
    let unusable = |error: argon2::password_hash::Error| PasswordError::Unusable(error.into());
    let salt = SaltString::encode_b64(&salt).map_err(unusable)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(unusable)
}

/// Whether `password` matches `stored` (constant-time).
#[must_use]
pub fn verify(password: &str, stored: &str) -> bool {
    PasswordHash::new(stored)
        .is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}
