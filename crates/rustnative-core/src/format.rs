//! What a program writes for another one to read says which format it is in:
//! a number under `format`, the first field of the JSON (`docs/formats.md`).
//! [`check`] looks at it before anything else is read, so a reader of another
//! format says that, rather than which field it did not find.

use std::fmt;

/// The same for a file that a person writes.
pub use rustnative_style::schema;

/// JSON in another format than the one this program reads, or in none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherFormat {
    /// What was read ("the update manifest").
    pub what: &'static str,
    /// The format it names, if it names one.
    pub found: Option<u64>,
    /// The one this program reads.
    pub reads: u64,
}

impl fmt::Display for OtherFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { what, found, reads } = self;
        match found {
            Some(found) => write!(formatter, "{what} is in format {found}"),
            None => write!(formatter, "{what} names no format"),
        }?;
        write!(formatter, ", and this program reads format {reads}")
    }
}

impl std::error::Error for OtherFormat {}

/// Whether `json`, which is `what`, is in format `reads`.
///
/// What is not a JSON object passes: the error that decoding it gives says
/// more. One that names its format twice names none.
///
/// # Errors
///
/// It names another format, or none.
pub fn check(what: &'static str, json: &[u8], reads: u64) -> Result<(), OtherFormat> {
    #[derive(serde::Deserialize)]
    struct Head {
        format: Option<serde_json::Value>,
    }
    let found = match serde_json::from_slice::<Head>(json) {
        Ok(head) => head.format.as_ref().and_then(serde_json::Value::as_u64),
        // An object can only be refused for a second `format`.
        Err(_) if matches!(serde_json::from_slice(json), Ok(serde_json::Value::Object(_))) => None,
        Err(_) => return Ok(()),
    };
    if found == Some(reads) { Ok(()) } else { Err(OtherFormat { what, found, reads }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_format_that_is_read_passes() {
        let said = |json: &str| check("the note", json.as_bytes(), 2).map_err(|e| e.to_string());
        assert_eq!(said(r#"{"format":2,"text":1}"#), Ok(()));
        let other = "the note is in format 3, and this program reads format 2";
        assert_eq!(said(r#"{"text":1,"format":3}"#), Err(other.to_owned()));
        let none = "the note names no format, and this program reads format 2";
        for json in [
            "{}",
            r#"{"format":"2"}"#,
            r#"{"format":-2}"#,
            r#"{"format":null}"#,
            r#"{"format":2,"format":2}"#,
        ] {
            assert_eq!(said(json), Err(none.to_owned()), "{json}");
        }
    }

    #[test]
    fn what_is_no_object_is_left_to_its_decoder() {
        for json in ["", "2", "[1", r#"{"format":2"#] {
            assert_eq!(check("the note", json.as_bytes(), 2), Ok(()), "{json}");
        }
    }
}
