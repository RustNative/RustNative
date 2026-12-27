//! The number of a stored or sent form (`docs/formats.md`), read before
//! anything else of it.

use serde_json::Value;

/// Refuses `what` when its `format` is not `known`; `without` says what to
/// do about one that has no number at all.
///
/// # Errors
///
/// What is wrong, with both numbers. It holds nothing else of `what`.
pub(crate) fn check(
    format: Option<&Value>,
    known: u64,
    what: &str,
    without: &str,
) -> Result<(), String> {
    match format.and_then(Value::as_u64) {
        Some(found) if found == known => Ok(()),
        Some(found) => {
            Err(format!("{what} has format {found}, and this version reads format {known} only"))
        }
        None => Err(format!(
            "{what} has no format number, and this version reads format {known} only: {without}"
        )),
    }
}
