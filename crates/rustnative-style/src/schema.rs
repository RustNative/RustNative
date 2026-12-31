//! The version of a file a person writes: `schema = 1`, which may be left
//! out (`docs/formats.md`). A file without it is version 1, for good.
//!
//! `rustnative.toml` is read by the command line tool, the build script, the
//! macros, the client translator and the server; each looks at this before it
//! reads anything else, so that a file of a later version is refused for what
//! it is and not for its first unknown key.

use std::fmt::{self, Display};

/// The `schema` of `rustnative.toml`, of `[package.metadata.rustnative]` and
/// of a package index.
pub const SCHEMA: u32 = 1;

/// A file of another version than this one reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherSchema {
    what: &'static str,
    found: String,
}

impl fmt::Display for OtherSchema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} is written in schema {}, and this version of Rust Native reads schema {SCHEMA}: \
             use a version that reads it",
            self.what, self.found
        )
    }
}

impl std::error::Error for OtherSchema {}

/// Whether `what`, whose `schema` is as `found`, can be read.
///
/// ```
/// use rustnative_style::schema::check;
///
/// assert!(check("rustnative.toml", None::<u32>).is_ok());
/// assert!(check("rustnative.toml", Some(1)).is_ok());
/// let refused = check("rustnative.toml", Some(2)).unwrap_err().to_string();
/// assert!(refused.contains("schema 2") && refused.contains("reads schema 1"));
/// // As it is written: text is not the number.
/// assert!(check("rustnative.toml", Some("\"1\"")).is_err());
/// ```
///
/// # Errors
///
/// It is not [`SCHEMA`].
pub fn check(what: &'static str, found: Option<impl Display>) -> Result<(), OtherSchema> {
    match found.map(|found| found.to_string()) {
        Some(found) if found != SCHEMA.to_string() => Err(OtherSchema { what, found }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_another_version_is_refused_for_what_it_is() {
        assert_eq!(check("a.toml", None::<u32>), Ok(()));
        assert_eq!(check("a.toml", Some(SCHEMA)), Ok(()));
        let refused = check("a.toml", Some(2)).map_err(|error| error.to_string());
        assert_eq!(
            refused,
            Err("a.toml is written in schema 2, and this version of Rust Native reads schema 1: \
                 use a version that reads it"
                .to_owned())
        );
    }
}
