//! A request's path in the [WAGI shape](super::wagi), and the actor it
//! names: read here only, so that whoever routes by an actor's id, asks who
//! may message it, locks it, or stores for it means the same one.

use std::ffi::OsString;

/// The path of this run's request: [`sent`], from the environment.
#[must_use]
pub fn requested() -> String {
    sent(|name| std::env::var_os(name))
}

/// The path as the client sent it, percent-encoded, from the host's
/// variables: `X_RAW_PATH_INFO`, or else `PATH_INFO` or `X_RELATIVE_PATH`,
/// which a host has decoded and which are encoded again here (a `?` in them
/// is a character of the path). An empty variable is one that is not set.
///
/// A host that gives only the decoded path has lost which `/` were sent as
/// `%2F`; they separate segments.
#[must_use]
pub fn sent(variable: impl Fn(&str) -> Option<OsString>) -> String {
    let given = |name: &str| variable(name).filter(|value| !value.is_empty());
    let path = given("X_RAW_PATH_INFO")
        .and_then(|raw| raw.into_string().ok())
        .or_else(|| {
            let decoded = given("PATH_INFO").or_else(|| given("X_RELATIVE_PATH"))?;
            Some(encoded(decoded.as_encoded_bytes()))
        })
        .unwrap_or_default();
    if path.starts_with('/') { path } else { format!("/{path}") }
}

/// `path` with every byte a URI's path cannot hold as it is written `%XX`.
fn encoded(path: &[u8]) -> String {
    let mut out = String::with_capacity(path.len());
    for &byte in path {
        if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            for digit in [byte >> 4, byte & 15] {
                out.push(char::from(b"0123456789ABCDEF"[usize::from(digit)]));
            }
        }
    }
    out
}

/// `text` with its `%XX` escapes read, once; `None` for a `%` that starts
/// no escape, and for escapes that spell something other than UTF-8.
#[must_use]
pub fn decoded(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut out = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            u8::try_from(digit()? * 16 + digit()?).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(out).ok()
}

/// What a path says of actors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorPath {
    /// It is not under the actors' prefix.
    Elsewhere,
    /// It names no actor there can be: the id is empty, not UTF-8 or not an
    /// escape, or holds a `/` (the separator of the storage keys) or a
    /// control character.
    Refused,
    /// It names this actor.
    Actor {
        /// The actor's id, decoded.
        id: String,
        /// What is asked of it, when it is not to take a message.
        action: Option<String>,
    },
}

/// The actor that `path`, as [`sent`] gives it, names under `prefix`
/// (`/actors/`, not encoded). The path is split before anything in it is
/// decoded, so every spelling of an id is one actor.
#[must_use]
pub fn actor(path: &str, prefix: &str) -> ActorPath {
    let prefix = encoded(prefix.trim_end_matches('/').as_bytes());
    let Some(rest) = path.strip_prefix(&prefix).and_then(|rest| rest.strip_prefix('/')) else {
        return ActorPath::Elsewhere;
    };
    let mut segments = rest.split('/');
    let id = segments.next().and_then(decoded).filter(|id| {
        !id.is_empty() && !id.chars().any(|character| character == '/' || character.is_control())
    });
    let Some(id) = id else { return ActorPath::Refused };
    let action = segments
        .find(|segment| !segment.is_empty())
        .map(|segment| decoded(segment).unwrap_or_else(|| segment.to_owned()));
    ActorPath::Actor { id, action }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(variables: &[(&str, &str)]) -> String {
        sent(|name| {
            variables.iter().find(|(given, _)| *given == name).map(|(_, value)| value.into())
        })
    }

    // U49 W2: decoded text is not a URI's path until it is encoded again.
    #[test]
    fn a_path_is_the_one_sent_whichever_variable_the_host_gives() {
        for (decoded, encoded) in [
            ("/notes/7", "/notes/7"),
            ("/a?b", "/a%3Fb"),
            ("/a#b", "/a%23b"),
            ("/a%25", "/a%2525"),
            ("/a b", "/a%20b"),
            ("/café", "/caf%C3%A9"),
            ("/ada@example.com", "/ada@example.com"),
        ] {
            assert_eq!(from(&[("PATH_INFO", decoded)]), encoded);
            assert_eq!(from(&[("X_RAW_PATH_INFO", ""), ("PATH_INFO", decoded)]), encoded);
            assert_eq!(from(&[("X_RELATIVE_PATH", decoded.trim_start_matches('/'))]), encoded);
            assert_eq!(from(&[("X_RAW_PATH_INFO", encoded), ("PATH_INFO", decoded)]), encoded);
            assert_eq!(encoded.parse::<http::Uri>().unwrap().path(), encoded);
        }
        assert_eq!(from(&[]), "/");
    }

    // U49 W1
    #[test]
    fn every_spelling_of_an_id_is_one_actor() {
        let named = |id: &str, action: Option<&str>| ActorPath::Actor {
            id: id.to_owned(),
            action: action.map(str::to_owned),
        };
        for (path, expected) in [
            ("/actors/a@b", named("a@b", None)),
            ("/actors/a%40b", named("a@b", None)),
            ("/actors/%61%40b/", named("a@b", None)),
            ("/actors/caf%C3%A9/alarm", named("café", Some("alarm"))),
            ("/actors/caf%c3%a9", named("café", None)),
            // Decoded once: this id has a `%` in it, and no `/`.
            ("/actors/a%252Fb", named("a%2Fb", None)),
            ("/actors/a%2Fb", ActorPath::Refused),
            ("/actors/", ActorPath::Refused),
            ("/actors//alarm", ActorPath::Refused),
            ("/actors/a%", ActorPath::Refused),
            ("/actors/a%4", ActorPath::Refused),
            ("/actors/a%+1", ActorPath::Refused),
            ("/actors/%FF", ActorPath::Refused),
            ("/actors/a%00", ActorPath::Refused),
            ("/actors/a%0Ab", ActorPath::Refused),
            ("/actors/a%C2%85", ActorPath::Refused),
            ("/actors", ActorPath::Elsewhere),
            ("/actorsa/b", ActorPath::Elsewhere),
            ("/notes/a", ActorPath::Elsewhere),
        ] {
            assert_eq!(actor(path, "/actors/"), expected, "{path}");
            assert_eq!(actor(path, "/actors"), expected, "{path}");
        }
        assert_eq!(actor("/caf%C3%A9/a", "/café/"), named("a", None));
    }
}
