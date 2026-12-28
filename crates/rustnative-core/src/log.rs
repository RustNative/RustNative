//! Where the framework writes what went wrong and nobody asked about: a
//! failure an error boundary contained, a mistake in how the application
//! composes its components ([`crate::RenderError`]); in a development run
//! ([`crate::dev::is_dev`]) also input at a node that is disabled or hidden,
//! which nobody hears of.
//!
//! Standard error, unless the platform's own log is somewhere else and its
//! host says so with [`set_error_log`]:
//!
//! | Backend | Where |
//! |---|---|
//! | headless, GTK, a server | standard error |
//! | Windows | standard error, and the debugger's output: an application with windows usually has no standard error |
//! | terminal | standard error, once the screen the application draws on is given back |
//! | Android | `logcat` |
//! | browser | the console |
//!
//! A line names components and node keys. A key made from what a person
//! entered is then in the log: key a node by an identifier instead. A URL
//! in a line loses its credentials, query and fragment, and the person's home
//! directory is `~`. What an application says itself is otherwise written as
//! it is: the message of a panic that a boundary contained, of one that a
//! supervised task is restarted after, and of one in a cleanup, in an
//! `unmounted` or in a cancelled task, the error of a page that did not load or
//! of a store that did not save. Keep what a person typed out of those.
//!
//! What is written is one line, whatever it quotes: a line break in it is
//! written as `\n`, and every other control character as Rust writes it in a
//! literal (`\u{1b}`), so that a text from outside can neither add a line that
//! looks like the framework's own nor give a terminal orders. That holds
//! for what is written here, not for the copy of a panic's message that Rust's
//! own panic hook writes to standard error before. A backslash stays one
//! backslash. A text of several lines, such as the message of a
//! failed `assert_eq!`, is one line too; its backtrace is in the crash report
//! ([`crate::crash`]). The function given to [`set_error_log`] gets that same
//! finished line, not the text as it was.
//!
//! A mistake is written once for each window it is made in, and so is the
//! panic of a cleanup or of a cancelled task that fails nothing more: once
//! for each distinct line, so one whose text changes each time is written
//! each time. A window remembers 256 lines and then starts over, and writes
//! again what still happens. A server that holds its visitors' trees (Live)
//! writes a line once for each session.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

static WRITE: OnceLock<fn(&str)> = OnceLock::new();

/// Writes the framework's errors with `write`, one line a call and without
/// its line break, in place of standard error. For a platform backend, once, before its application
/// starts; a later call changes nothing.
pub fn set_error_log(write: fn(&str)) {
    WRITE.get_or_init(|| write);
}

/// Writes `line` to the framework's error log, as one line. For the framework's own
/// crates: an application has its own log.
pub fn error(line: &str) {
    // Windows' name for it and Unix's; a shell on Windows may set both.
    let homes = ["USERPROFILE", "HOME"].into_iter().filter_map(crate::env::platform_os);
    let line = one_line(&private(line, homes.map(PathBuf::from)));
    WRITE.get().copied().unwrap_or(standard_error)(&line);
}

/// `line` without what other programs that read the log should not learn: the
/// secrets of a URL, and the person's name in the path of their home. (Not
/// a home at the root, `/root` or Android's `/data`: no one's name.)
fn private(line: &str, homes: impl IntoIterator<Item = PathBuf>) -> String {
    let mut line = scrubbed(line);
    for home in homes {
        let named = home.parent().is_some_and(|parent| parent.parent().is_some());
        if let Some(home) = home.to_str().filter(|_| named) {
            line = line.replace(home, "~");
        }
    }
    line
}

/// `text` with its line breaks and other control characters escaped. (The two
/// separators are no control characters, but some readers break a line there.)
fn one_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            line.extend(character.escape_default());
        } else {
            line.push(character);
        }
    }
    line
}

/// `url` with its query string replaced by `?[redacted]`, its fragment
/// dropped, and any credentials before the host (`user:secret@`) removed
/// (U37 fix round 1).
pub(crate) fn without_query(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let (head, tail) = url.split_at(end);
    let head = match head.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority);
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => head.to_owned(),
    };
    if tail.starts_with('?') { format!("{head}?[redacted]") } else { head }
}

/// A text with every URL in it put through [`without_query`]: a failure names
/// the URL it failed on (a refused redirect's `Location`, an OAuth callback's
/// code and all), and the log and a recording's tape keep its text.
pub(crate) fn scrubbed(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|word| {
            if !word.contains("://") && !word.contains('?') {
                return word.to_owned();
            }
            let rest = word.trim_start_matches(|c: char| !(c.is_alphanumeric() || c == '/'));
            let before = word.get(..word.len() - rest.len()).unwrap_or_default();
            // The marks after it are the sentence's, a question's too.
            let url = rest.trim_end_matches(|c: char| c.is_whitespace() || "\"'),.:?".contains(c));
            let after = rest.get(url.len()..).unwrap_or_default();
            [before, &without_query(url), after].concat()
        })
        .collect()
}

/// Why some JSON did not decode, without what the JSON holds: serde quotes the
/// value that it could not read, which may be what a person typed. Says the
/// kind of error, where it is (for what was decoded from text), and, of
/// serde's own words, only the name of a missing or repeated field: that name
/// is the type's. (Unless a type's own `Deserialize` puts a value into that
/// same sentence.)
#[doc(hidden)]
#[must_use]
pub fn json_error(error: &serde_json::Error) -> String {
    let (class, line, column) = (error.classify(), error.line(), error.column());
    let said = error.to_string();
    let said = said.strip_suffix(&format!(" at line {line} column {column}")).unwrap_or(&said);
    let place = if line > 0 { format!(" at line {line}, column {column}") } else { String::new() };
    let field = ["missing field `", "duplicate field `"]
        .iter()
        .find_map(|start| said.strip_prefix(start)?.strip_suffix('`'));
    if field.is_some_and(|name| !name.contains('`')) {
        format!("{class:?} error{place}: {said}")
    } else {
        format!("{class:?} error{place}")
    }
}

/// Writes one line to standard error, as it is: for a backend's own log, which
/// is given a finished one. A closed one (the reader of a pipe
/// went away) loses the line and nothing else: `eprintln!` panics there.
pub fn standard_error(line: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "there is nowhere left to say that the error log cannot be written"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    // U36 N2: a signed URL reached the device's log, and the debugger's.
    #[test]
    fn a_line_keeps_no_secret_of_a_url_and_no_home_directory() {
        let home = if cfg!(windows) { r"C:\Users\ann" } else { "/home/ann" };
        let line = format!(
            "could not cache https://ann:pw@host/a.png?sig=secret#part in {home}: full\nwhy? at \"https://host/b?code=secret\"."
        );
        assert_eq!(
            private(&line, [PathBuf::from("/"), PathBuf::from(home)]),
            "could not cache https://host/a.png?[redacted] in ~: full\nwhy? at \"https://host/b?[redacted]\"."
        );
        let unnamed = ["/", "/root"].map(PathBuf::from);
        assert_eq!(private("in /root/a", unnamed), "in /root/a");
        assert_eq!(private("in /root/a", []), "in /root/a");
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(try_from = "String")]
    struct Checked;

    impl TryFrom<String> for Checked {
        type Error = String;
        fn try_from(value: String) -> Result<Self, String> {
            Err(format!("{value} is not allowed"))
        }
    }

    #[derive(Debug, serde::Deserialize)]
    enum Kind {
        Known,
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        count: u32,
        kind: Option<Kind>,
        checked: Option<Checked>,
    }

    // U46, after U36 N2: a decode error quoted what was decoded.
    #[test]
    fn a_json_error_says_where_and_never_what() {
        let row = serde_json::from_str::<Row>(r#"{"count":1,"kind":"Known"}"#).unwrap();
        assert!(matches!(row, Row { count: 1, kind: Some(Kind::Known), checked: None }));
        for (json, expected) in [
            // A wrong type, an unknown variant, a message of the type's own,
            // and a field nobody knows: each would quote the value.
            (r#"{"count":"typed"}"#, "Data error at line 1, column 16"),
            (r#"{"count":1,"kind":"typed"}"#, "Data error at line 1, column "),
            (r#"{"count":1,"checked":"typed"}"#, "Data error at line 1, column "),
            (r#"{"typed":1}"#, "Data error at line 1, column "),
            (r#"{"kind":null}"#, "Data error at line 1, column 13: missing field `count`"),
            (
                "{\"count\":1,\n\"count\":2}",
                "Data error at line 2, column 7: duplicate field `count`",
            ),
            (r#"{"count":1,"checked":"typ"#, "Eof error at line 1, column "),
            ("typed", "Syntax error at line 1, column "),
        ] {
            let said = json_error(&serde_json::from_str::<Row>(json).unwrap_err());
            assert!(said.starts_with(expected) && !said.contains("typ"), "{json}: {said}");
            assert_eq!(said.contains(": "), expected.contains(": "), "{json}: {said}");
        }
        let value = serde_json::json!({ "count": "typed" });
        let error = serde_json::from_value::<Row>(value).unwrap_err();
        assert_eq!(json_error(&error), "Data error", "decoded from a value: no place");
    }
}
