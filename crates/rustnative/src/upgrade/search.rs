//! Looks for the changes of [`super::breaks`] in a project's files: by their
//! tokens, so that neither a comment nor how a line is broken counts.

use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, LineColumn, TokenStream, TokenTree};

use super::breaks::{Break, Look, PARTS, Part};
use crate::rust_source::Source;

/// A token of a file, a bracket among them, and where it is.
pub struct Token {
    pub text: String,
    pub at: LineColumn,
}

/// The tokens of `stream`, what is in brackets in its place among them.
pub fn flat(stream: TokenStream, into: &mut Vec<Token>) {
    for token in stream {
        let at = token.span().start();
        match token {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                into.push(Token { text: open.into(), at });
                flat(group.stream(), into);
                into.push(Token { text: close.into(), at: group.span_close().start() });
            }
            TokenTree::Ident(name) => {
                let name = name.to_string();
                into.push(Token { text: name.trim_start_matches("r#").to_owned(), at });
            }
            TokenTree::Punct(sign) => into.push(Token { text: sign.as_char().into(), at }),
            TokenTree::Literal(value) => into.push(Token { text: value.to_string(), at }),
        }
    }
}

/// What a row looks for, as tokens.
fn words(look: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = look.trim_start();
    while let Some(first) = rest.chars().next() {
        let named = |sign: char| sign.is_alphanumeric() || sign == '_';
        let length = if first == '"' {
            let mut quotes = rest.match_indices('"').skip(1);
            quotes.next().map_or(rest.len(), |(end, _)| end + 1)
        } else if named(first) {
            rest.find(|sign| !named(sign)).unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        let (word, after) = rest.split_at(length);
        words.push(word);
        rest = after.trim_start();
    }
    words
}

/// Whether `tokens` begin with `words`.
fn begins(words: &[&str], tokens: &[Token]) -> bool {
    let Some((word, rest)) = words.split_first() else { return true };
    if *word != "…" {
        return tokens
            .split_first()
            .is_some_and(|(token, after)| token.text == *word && begins(rest, after));
    }
    let mut open = 0_usize;
    let mut before = "";
    for (at, token) in tokens.iter().enumerate() {
        if open == 0 && begins(rest, &tokens[at..]) {
            return true;
        }
        match token.text.as_str() {
            "(" | "[" | "<" => open += 1,
            // The end of an arrow is none of a bracket.
            ">" if before == "-" || before == "=" => {}
            ")" | "]" | ">" if open == 0 => return false,
            ")" | "]" | ">" => open -= 1,
            ";" | "{" | "}" => return false,
            _ => {}
        }
        before = &token.text;
    }
    false
}

/// Where a text begins with `begin` and goes on with none of `but`.
fn texts(begin: &str, but: &[&str], tokens: &[Token]) -> Vec<LineColumn> {
    let texts = tokens.iter().filter(|token| {
        let text = token.text.trim_start_matches('r').trim_start_matches('#');
        let rest = text.strip_prefix('"').and_then(|text| text.strip_prefix(begin));
        rest.is_some_and(|rest| !but.iter().any(|but| rest.starts_with(but)))
    });
    texts.map(|token| token.at).collect()
}

/// Where `look` is in `tokens`.
fn places(look: &str, tokens: &[Token]) -> Vec<LineColumn> {
    let words = words(look);
    // From its first name on: that is what a person looks for.
    let named = |word: &str| word.starts_with(|sign: char| sign.is_alphanumeric() || sign == '_');
    let name = words.iter().position(|word| named(word)).unwrap_or(0);
    let from = (0..tokens.len()).filter(|at| begins(&words, &tokens[*at..]));
    from.filter_map(|at| tokens.get(at + name)).map(|token| token.at).collect()
}

/// The lines of a `Cargo.toml` that name the crate `name`.
fn dependencies(name: &str, text: &str) -> Vec<LineColumn> {
    let table = format!("dependencies.{name}]");
    let renamed = format!("package = \"{name}\"");
    let lines = text.lines().enumerate().filter(|(_, line)| {
        let line = line.trim();
        let key = line.split(['=', '.', ' ']).next().unwrap_or_default().trim_matches('"');
        (key == name && line.contains('=')) || line.ends_with(&table) || line.contains(&renamed)
    });
    lines.map(|(index, _)| LineColumn { line: index + 1, column: 0 }).collect()
}

/// A change that the text of the project shows.
pub struct Found {
    /// Its heading in `docs/migration.md`.
    pub heading: &'static str,
    /// The change.
    pub change: &'static Break,
    /// Each place once for a line: the file, its line and column (both from 1),
    /// and what is there.
    pub places: Vec<(PathBuf, usize, usize, &'static str)>,
}

/// What there is to say about a project.
#[derive(Default)]
pub struct Report {
    /// The changes that were found, in the order of the page.
    pub found: Vec<Found>,
    /// The files that could not be read, with the line and why.
    pub unread: Vec<(PathBuf, usize, String)>,
}

/// What a file has to say: its tokens, or a manifest's text.
enum Read {
    Code(Vec<Token>, Source),
    Manifest(String),
}

fn read(text: &str, path: &Path, src_root: &Path) -> Result<Read, (usize, String)> {
    if path.extension().is_some_and(|extension| extension == "toml") {
        return Ok(Read::Manifest(text.to_owned()));
    }
    let source = Source::read(text, path, src_root)?;
    let stream = source.code.parse::<TokenStream>();
    let stream = stream.map_err(|error| (error.span().start().line, error.to_string()))?;
    let mut tokens = Vec::new();
    flat(stream, &mut tokens);
    Ok(Read::Code(tokens, source))
}

/// The name in what a row looks for.
fn shown(look: &str) -> &str {
    look.trim_matches(['.', '<', '(', '{', '|', ':', ',', '"', '>', ' '])
}

/// Looks for every change in `files`: each file's path, and its text.
pub fn search<'a>(files: impl Iterator<Item = (&'a Path, &'a str)>, src_root: &Path) -> Report {
    let mut report = Report::default();
    let mut read_files = Vec::new();
    for (path, text) in files {
        match read(text, path, src_root) {
            Ok(file) => read_files.push((path, file)),
            Err((line, why)) => report.unread.push((path.to_owned(), line, why)),
        }
    }
    for Part { heading, breaks } in PARTS {
        for change in *breaks {
            let mut places = Vec::new();
            for (path, file) in &read_files {
                let mut lines = Vec::new();
                for look in change.looks {
                    let (what, at) = match (look, file) {
                        (Look::Code(look), Read::Code(tokens, _)) => {
                            (*look, self::places(look, tokens))
                        }
                        (Look::Beside(look, beside), Read::Code(tokens, _))
                            if tokens.iter().any(|token| token.text == *beside) =>
                        {
                            (*look, self::places(look, tokens))
                        }
                        (Look::Text(begin, but), Read::Code(tokens, _)) => {
                            (*begin, texts(begin, but, tokens))
                        }
                        (Look::Dependency(name), Read::Manifest(text)) => {
                            (*name, dependencies(name, text))
                        }
                        _ => continue,
                    };
                    for at in at {
                        let (line, column) = match file {
                            Read::Code(_, source) => source.position(at.line, at.column),
                            Read::Manifest(_) => (at.line, at.column),
                        };
                        lines.push((line, column + 1, shown(what)));
                    }
                }
                lines.sort_unstable();
                lines.dedup_by_key(|(line, ..)| *line);
                places.extend(
                    lines.into_iter().map(|(line, at, what)| (path.to_path_buf(), line, at, what)),
                );
            }
            if !places.is_empty() {
                report.found.push(Found { heading, change, places });
            }
        }
    }
    report
}

/// The changes that no text shows, with their headings.
pub fn unseen() -> impl Iterator<Item = (&'static str, &'static Break)> {
    let rows =
        PARTS.iter().flat_map(|part| part.breaks.iter().map(|change| (part.heading, change)));
    rows.filter(|(_, change)| change.looks.is_empty() && !change.codemod)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, text: &str) -> Vec<(usize, usize, &'static str, &'static str)> {
        let report = search([(Path::new(name), text)].into_iter(), Path::new("src"));
        assert!(report.unread.is_empty(), "{:?}", report.unread);
        let places = report.found.into_iter().flat_map(|found| {
            found.places.into_iter().map(move |(_, line, at, what)| (line, at, what, found.heading))
        });
        places.collect()
    }

    // Second pass, D2: the page that says what broke and the table that is
    // looked for in a project are one list.
    #[test]
    fn every_heading_of_the_migration_page_has_its_row() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let page = std::fs::read_to_string(root.join("docs/migration.md")).unwrap();
        let mut code = false;
        let mut headings = Vec::<(usize, &str)>::new();
        for line in page.lines() {
            code ^= line.trim_start().starts_with("```");
            let depth = line.bytes().take_while(|byte| *byte == b'#').count();
            if !code && depth > 1 {
                headings.push((depth, line.trim_start_matches('#').trim()));
            }
        }
        // One that only holds others has nothing of its own.
        let own = headings.iter().enumerate().filter(|(index, (depth, _))| {
            headings.get(index + 1).is_none_or(|(next, _)| next <= depth)
        });
        let own = own.map(|(_, (_, heading))| *heading).collect::<Vec<_>>();
        let rows = PARTS.iter().map(|part| part.heading).collect::<Vec<_>>();
        assert_eq!(rows, own);
        for part in PARTS {
            assert!(!part.breaks.is_empty(), "{}", part.heading);
        }
    }

    #[test]
    fn each_row_finds_what_it_looks_for() {
        for part in PARTS {
            for look in part.breaks.iter().flat_map(|change| change.looks) {
                let (name, text) = match look {
                    Look::Dependency(name) => {
                        ("Cargo.toml", format!("[dependencies]\n{name} = \"1\"\n"))
                    }
                    Look::Text(begin, _) => {
                        ("src/lib.rs", format!("\nconst A: &str = \"{begin}\";\n"))
                    }
                    Look::Code(code) | Look::Beside(code, _) => {
                        // Closed, so that it is Rust.
                        let mut text = words(code).join(" ").replace('…', "Map<u8, fn() -> u8>");
                        for (open, close) in [('(', ')'), ('{', '}'), ('[', ']')] {
                            let open = text.matches(open).count();
                            let shut = text.matches(close).count();
                            text.extend(std::iter::repeat_n(close, open.saturating_sub(shut)));
                            if shut > open {
                                text.insert_str(0, "#[");
                            }
                        }
                        let beside = if let Look::Beside(_, beside) = look { *beside } else { "" };
                        ("src/lib.rs", format!("use {beside};\n{text}\n"))
                    }
                };
                let places = found(name, &text);
                assert!(
                    places.iter().any(|(line, .., heading)| *line == 2 && *heading == part.heading),
                    "{}: {look:?} is not found in {text:?}: {places:?}",
                    part.heading
                );
            }
        }
    }

    #[test]
    fn what_is_found_is_named_where_it_is_and_once_for_a_line() {
        let code = "// take_reports, in a comment\nfn f() {\n    let a = \"take_reports\";\n    \
                    agent\n        .take_reports();\n    (agent.take_reports(), agent.take_reports());\n}\n";
        let heading = "Sync, MQTT and devices";
        let what = "take_reports";
        assert_eq!(found("src/lib.rs", code), [(5, 10, what, heading), (6, 12, what, heading)]);

        // In markup, also in a file of it.
        let list = "rsx! { <ListView key=\"l\" /> }";
        let list = found("src/lib.rs", &format!("fn f() -> Node {{ {list} }}"));
        assert_eq!(list, [(1, 26, "ListView", "Controls")]);
        let file = "fn f() -> Node {\n    <Column key=\"c\"><Label key=\"k\" text={next_radio()} /></Column>\n}\n";
        assert_eq!(found("src/view.rsx", file), [(2, 42, "next_radio", "Components")]);

        // A word that much else is called by counts only beside its type.
        assert_eq!(found("src/lib.rs", "fn f() { twin.report(1) }"), []);
        assert_eq!(found("src/lib.rs", "use sync::Twin; fn f() { twin.report(1) }").len(), 1);

        // Found in review: an error that is a text, and no map of texts.
        for (code, count) in [
            ("fn f() -> Result<(), String> {}", 1),
            ("fn f() -> Result<Map<String, Vec<String>>, String> {}", 1),
            ("fn f() -> Result<Box<dyn Fn(u8) -> u8>, String> {}", 1),
            ("fn f(a: Map<String, String>) {}", 0),
            ("fn f() -> Result<Map<String, String>, AppError> {}", 0),
            // An address of this machine, and what is none.
            ("const A: &str = \"http://example.com/\";", 1),
            ("fn f() { get(format!(\"http://{host}/\")) }", 1),
            ("const A: [&str; 2] = [\"http://localhost:80\", \"http://127.0.0.1:80/\"];", 0),
            ("const A: &str = \"http://www.w3.org/2000/svg\";", 0),
            ("impl<T: Clone> rustnative_core::Platform for Mine<T> {}", 1),
            ("impl<U> Policy<U> for Admins {}", 1),
            ("impl auth::Policy<User> for Admins {}", 1),
            ("impl<D> ChallengeStore for Sql<D> {}", 1),
            ("impl rustnative_sync::mqtt::Authority for Mine {}", 1),
            ("impl Authority for Mine {}", 0),
            ("fn f() { slot.take() } struct A(Application);", 0),
            ("fn f() -> Node { rsx! { <Column key=\"c\" margin={EdgeInsets::all(4)} /> } }", 1),
        ] {
            assert_eq!(found("src/lib.rs", code).len(), count, "{code}");
        }

        let manifest =
            "[dependencies]\nserde = \"1\"\nrusqlite = \"0.32\"\n\n[dev-dependencies.rusqlite]\n";
        let lines = found("Cargo.toml", manifest).into_iter().map(|(line, ..)| line);
        assert_eq!(lines.collect::<Vec<_>>(), [3, 5]);
    }

    #[test]
    fn a_file_that_is_no_rust_is_named_and_not_passed_over() {
        let files = [(PathBuf::from("src/lib.rs"), "fn f( {")];
        let files = files.iter().map(|(path, text)| (path.as_path(), *text));
        let report = search(files, Path::new("src"));
        assert_eq!(report.unread.len(), 1);
        assert_eq!(report.unread[0].0, Path::new("src/lib.rs"));
    }
}
