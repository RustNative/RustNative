//! What each rule means, in one place for the server and the browser.
//!
//! This file stays inside the client subset (`docs/web/client-subset.md`):
//! `tests/forms_client.rs` translates it to JavaScript and holds the result
//! to what [`Schema::check`](super::Schema::check) answers. Every function
//! takes text that is already trimmed.

const DOT: &str = ".";

/// The whole number `text` is, if it is one.
///
/// The one rule the browser answers differently: a JavaScript number holds
/// whole numbers exactly only to ±(2^53 - 1). Past that, a native client and
/// the server read what an `i64` holds, and the translated rule panics
/// (`attempt to parse with overflow`), which stops the island, rather than
/// round the number. Give an identifier that large a text field.
pub fn whole_number(text: &str) -> Option<i64> {
    text.parse::<i64>().ok()
}

/// What a checkbox's `text` says; an unchecked one sends nothing.
pub fn yes_or_no(text: &str) -> Option<bool> {
    match text {
        "true" | "on" | "1" => Some(true),
        "" | "false" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Whether `text` has fewer than `min` characters.
pub fn too_short(text: &str, min: usize) -> bool {
    text.chars().count() < min
}

/// Whether `text` has more than `max` characters.
pub fn too_long(text: &str, max: usize) -> bool {
    text.chars().count() > max
}

/// Whether `number` is not between `low` and `high`, both included.
pub fn outside(number: i64, low: i64, high: i64) -> bool {
    number < low || number > high
}

/// Whether `text` is something before an `@`, a domain with a dot inside
/// after it, and no white space.
pub fn looks_like_email(text: &str) -> bool {
    let at = text.chars().position(|c| c == '@').unwrap_or(0);
    let domain: String = text.chars().skip(at + 1).collect();
    at > 0
        && domain.contains(DOT)
        && !domain.starts_with(DOT)
        && !domain.ends_with(DOT)
        && text.split_whitespace().count() == 1
}
