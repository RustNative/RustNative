//! `rustnative i18n`: the translator's workflow (`PLAN.md` Milestone 46).
//!
//! It reads both syntaxes the same way: `.rs` files and `.rsx` files, and
//! builder calls and markup (including markup inside `rsx!`) alike.
//!
//! - `extract` finds every message the code uses (`messages::name(…)`,
//!   `Message::new("id")`) and adds the missing ones to the source locale's
//!   catalogue. Each new entry is placed with a context comment naming
//!   where it is used. Messages the code never uses are reported.
//! - `merge` brings every translation up to the source. It adds what a
//!   translation lacks, as the source text marked `# needs-translation`,
//!   with the terms that text uses, and reports what a translation has that
//!   the source no longer does.
//! - `show <id>` lists where a message is used and which locales translate
//!   it.
//! - `lint` reports text written as a literal where a message belongs
//!   ([`crate::literals`] says where that is). It exits non-zero when there
//!   are any, for CI. `[i18n] allow` lists literals that stay (a brand name,
//!   a symbol).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use rustnative_i18n::{Bundle, Element};

use crate::error::{Error, Result};
use crate::files::{Edits, read_if_there, with_extension};
use crate::literals::shown_in;
use crate::project::Project;
use crate::rust_source::Source;

/// What to do.
#[derive(Debug, Subcommand)]
pub enum I18nCommand {
    /// Add the messages the code uses to the source catalogue.
    Extract,
    /// Bring every translation up to the source catalogue.
    Merge,
    /// Where a message is used, and which locales translate it.
    Show {
        /// The message's identifier.
        id: String,
    },
    /// Report literal text where a message belongs.
    Lint,
}

/// One use of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Use {
    file: PathBuf,
    line: usize,
}

fn sources(root: &Path) -> Result<Vec<PathBuf>> {
    let src = root.join("src");
    let mut files = with_extension(&src, "rs")?;
    files.extend(with_extension(&src, "rsx")?);
    files.sort();
    Ok(files)
}

#[allow(clippy::string_slice, reason = "callers pass where a `find` matched")]
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

/// Message identifiers used in `text`: `messages::fn_name(` (the
/// identifier, underscores as the catalogue writes them resolved by the
/// caller) and `Message::new("id")`.
#[allow(
    clippy::string_slice,
    reason = "every index is a `find` position, or a marker's length past one"
)]
fn uses_in(text: &str) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for (marker, quoted) in [("messages::", false), ("Message::new(\"", true)] {
        let mut from = 0;
        while let Some(at) = text[from..].find(marker) {
            let mut start = from + at + marker.len();
            // A keyword message is called by its raw name (`r#type`).
            if !quoted && text[start..].starts_with("r#") {
                start += 2;
            }
            let end = start
                + text[start..]
                    .find(
                        |c: char| {
                            if quoted { c == '"' } else { !(c.is_alphanumeric() || c == '_') }
                        },
                    )
                    .unwrap_or(text.len() - start);
            let name = text[start..end].to_owned();
            let called = quoted || text[end..].starts_with('(');
            if called && !name.is_empty() && name != "catalogues" {
                found.push((name, line_of(text, start)));
            }
            from = end;
        }
    }
    found
}

/// The catalogue identifier a use names: as written, or with `_` as `-`
/// (a generated function's name), or without the `_` a keyword that
/// cannot be raw is given (`self_`), when that is what the catalogue has.
fn identifier(name: &str, known: &BTreeSet<String>) -> String {
    let keyword =
        name.strip_suffix('_').filter(|bare| matches!(*bare, "self" | "Self" | "super" | "crate"));
    for candidate in [Some(name), keyword].into_iter().flatten() {
        if known.contains(candidate) {
            return candidate.to_owned();
        }
        let dashed = candidate.replace('_', "-");
        if known.contains(&dashed) {
            return dashed;
        }
    }
    name.to_owned()
}

fn catalogue_path(root: &Path, locale: &str) -> PathBuf {
    root.join("locales").join(format!("{locale}.ftl"))
}

fn read(path: &Path) -> Result<String> {
    Ok(read_if_there(path)?.unwrap_or_default())
}

/// The byte-order mark Notepad writes at the start of a UTF-8 file.
const MARK: &str = "\u{feff}";

/// A catalogue's text without its byte-order mark, and the mark if it had
/// one. The parser skips a leading mark, so taking it off here gives every
/// line slice of the text (`entry_text`) the lines the parser read; the
/// mark is put back only at the start of the file `append` writes.
fn read_catalogue(path: &Path) -> Result<(&'static str, String)> {
    let text = read(path)?;
    Ok(match text.strip_prefix(MARK) {
        Some(rest) => (MARK, rest.to_owned()),
        None => ("", text),
    })
}

fn parse(path: &Path, text: &str) -> Result<rustnative_i18n::Bundle> {
    rustnative_i18n::parse(text).map_err(|errors| {
        Error::Usage(
            errors
                .iter()
                .map(|error| format!("{}:{error}", path.display()))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })
}

/// Every use of every message, by identifier.
fn all_uses(root: &Path, known: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<Use>>> {
    let mut uses: BTreeMap<String, Vec<Use>> = BTreeMap::new();
    for file in sources(root)? {
        let text = read(&file)?;
        for (name, line) in uses_in(&text) {
            let relative = file.strip_prefix(root).unwrap_or(&file).to_path_buf();
            uses.entry(identifier(&name, known)).or_default().push(Use { file: relative, line });
        }
    }
    Ok(uses)
}

/// Message `id`'s entry as written in `text` (its lines, comment excluded):
/// the lines the parser read for it, so this keeps no copy of its rules.
fn entry_text(text: &str, message: &rustnative_i18n::Message) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines.get(message.line - 1..message.end_line).unwrap_or_default().join("\n")
}

/// Writes `text` with `addition` after it, behind the file's own `mark`.
fn append(path: &Path, mark: &str, text: &str, addition: &str, edits: Edits) -> Result<bool> {
    let mut out = text.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(addition.trim_end());
    out.push('\n');
    out.insert_str(0, mark);
    edits.write_in_folder(path, out)
}

/// The locales with a catalogue.
fn locales(root: &Path) -> Result<Vec<String>> {
    let folder = root.join("locales");
    let files = with_extension(&folder, "ftl")?;
    Ok(files
        .iter()
        .filter(|path| path.parent() == Some(&*folder))
        .filter_map(|path| path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .collect())
}

/// Adds to `terms` every term `pattern` uses that `has` lacks, and the ones
/// those use in turn, as `bundle` defines them.
fn terms_of(pattern: &[Element], bundle: &Bundle, has: &Bundle, terms: &mut BTreeSet<String>) {
    for element in pattern {
        match element {
            Element::Term(name) if !has.terms.contains_key(name) => {
                if let Some(value) = bundle.terms.get(name) {
                    if terms.insert(name.clone()) {
                        terms_of(value, bundle, has, terms);
                    }
                }
            }
            Element::Select { variants, .. } => {
                for variant in variants {
                    terms_of(&variant.pattern, bundle, has, terms);
                }
            }
            _ => {}
        }
    }
}

/// Term `name`'s entry as written in `text`. The parser keeps no lines for
/// a term, so what is found is checked to read as `value`.
fn term_text(text: &str, name: &str, value: &[Element]) -> Result<String> {
    let mut entry = String::new();
    for line in text.lines() {
        let starts = line
            .strip_prefix('-')
            .and_then(|line| line.split_once('='))
            .is_some_and(|(id, _)| id.trim() == name);
        let continues =
            !entry.is_empty() && (line.trim().is_empty() || line.starts_with([' ', '\t']));
        if starts || continues {
            entry.push_str(line);
            entry.push('\n');
        } else if !entry.is_empty() {
            break;
        }
    }
    let entry = entry.trim_end();
    let reads = rustnative_i18n::parse(entry).is_ok_and(|read| {
        read.terms.len() == 1 && read.terms.get(name).is_some_and(|found| found == value)
    });
    if reads {
        Ok(entry.to_owned())
    } else {
        Err(Error::Failed(format!("the term `-{name}` could not be copied: add it by hand")))
    }
}

/// Literal text where a message belongs: `(file, line, text)`. A file that
/// cannot be read as Rust is an error, not a file without literals.
fn literals(root: &Path, allow: &[String]) -> Result<Vec<(PathBuf, usize, String)>> {
    let mut files = Vec::new();
    for file in sources(root)? {
        let relative = file.strip_prefix(root).unwrap_or(&file).to_path_buf();
        let refused = |line: usize, why: String| {
            Error::Usage(format!("{}:{line}: {why}", relative.display()))
        };
        let source = Source::read(&read(&file)?, &file, &root.join("src"))
            .map_err(|(line, why)| refused(line, why))?;
        let parsed = syn::parse_file(&source.code)
            .map_err(|error| refused(error.span().start().line, error.to_string()))?;
        files.push((relative, parsed));
    }
    Ok(shown_in(&files, allow)
        .into_iter()
        .map(|(file, literal)| (file, literal.line, literal.text))
        .collect())
}

/// Runs `command` for the project around `here`.
///
/// # Errors
///
/// A catalogue does not parse, a file cannot be written, or (`lint`)
/// literals were found.
pub fn run(here: &Path, command: &I18nCommand, edits: Edits) -> Result<()> {
    let project = Project::find(here)?;
    let root = &project.root;
    let source = project.config.i18n.source.clone();
    let source_path = catalogue_path(root, &source);
    let (source_mark, source_text) = read_catalogue(&source_path)?;
    let bundle = parse(&source_path, &source_text)?;
    let known: BTreeSet<String> = bundle.messages.keys().cloned().collect();
    match command {
        I18nCommand::Extract => {
            let uses = all_uses(root, &known)?;
            let mut added = String::new();
            for (id, places) in uses.iter().filter(|(id, _)| !known.contains(*id)) {
                let first = &places[0];
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "formatting into a `String` cannot fail"
                )]
                let _ = write!(
                    added,
                    "# Used in {}:{}. Write the text.\n{id} = {id}\n\n",
                    first.file.display(),
                    first.line
                );
                println!("extract: {} needs `{id}`", source_path.display());
            }
            if !added.is_empty() && append(&source_path, source_mark, &source_text, &added, edits)?
            {
                println!("extract: wrote {}", source_path.display());
            }
            for id in known.iter().filter(|id| !uses.contains_key(*id)) {
                println!("extract: `{id}` is never used");
            }
            Ok(())
        }
        I18nCommand::Merge => {
            for locale in locales(root)?.into_iter().filter(|locale| *locale != source) {
                let path = catalogue_path(root, &locale);
                let (mark, text) = read_catalogue(&path)?;
                let translation = parse(&path, &text)?;
                let mut added = String::new();
                let mut terms = BTreeSet::new();
                // What an earlier merge copied may lack them too.
                for message in translation.messages.values() {
                    terms_of(&message.pattern, &bundle, &translation, &mut terms);
                }
                for (id, message) in
                    bundle.messages.iter().filter(|(id, _)| !translation.messages.contains_key(*id))
                {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "formatting into a `String` cannot fail"
                    )]
                    let _ = write!(
                        added,
                        "# needs-translation\n{}\n\n",
                        entry_text(&source_text, message)
                    );
                    terms_of(&message.pattern, &bundle, &translation, &mut terms);
                    println!("merge: {locale} needs `{id}`");
                }
                // A copied message shows a term by name, so the term comes
                // with it (L10-F26).
                for name in &terms {
                    let value = bundle.terms.get(name).map(Vec::as_slice).unwrap_or_default();
                    added.push_str("# needs-translation\n");
                    added.push_str(&term_text(&source_text, name, value)?);
                    added.push_str("\n\n");
                    println!("merge: {locale} needs `-{name}`");
                }
                if !added.is_empty() && append(&path, mark, &text, &added, edits)? {
                    println!("merge: wrote {}", path.display());
                }
                for (id, message) in
                    translation.messages.iter().filter(|(id, _)| !known.contains(*id))
                {
                    println!(
                        "merge: {locale}.ftl:{}: `{id}` is no longer in {source}.ftl",
                        message.line
                    );
                }
            }
            Ok(())
        }
        I18nCommand::Show { id } => {
            let uses = all_uses(root, &known)?;
            match uses.get(id) {
                Some(places) => {
                    for place in places {
                        println!("{}:{}", place.file.display(), place.line);
                    }
                }
                None => println!("`{id}` is not used in src/"),
            }
            for locale in locales(root)? {
                let path = catalogue_path(root, &locale);
                let translation = parse(&path, &read_catalogue(&path)?.1)?;
                let state =
                    if translation.messages.contains_key(id) { "translated" } else { "missing" };
                println!("{locale}: {state}");
            }
            Ok(())
        }
        I18nCommand::Lint => {
            let found = literals(root, &project.config.i18n.allow)?;
            for (file, line, text) in &found {
                println!(
                    "{}:{line}: \"{text}\" is written as a literal; show a message instead",
                    file.display()
                );
            }
            if found.is_empty() {
                println!("lint: no untranslated literals");
                Ok(())
            } else {
                Err(Error::Usage(format!("{} untranslated literal(s)", found.len())))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_are_found_in_both_spellings_of_a_message() {
        let text = "let a = messages::inbox_count(3);\nlet b = Message::new(\"hello-world\");\nlet c = messages::catalogues();\n";
        let found = uses_in(text);
        assert_eq!(found, [("inbox_count".to_owned(), 1), ("hello-world".to_owned(), 2)]);
        let known = BTreeSet::from(["inbox-count".to_owned()]);
        assert_eq!(identifier("inbox_count", &known), "inbox-count");
        assert_eq!(identifier("unknown_one", &known), "unknown_one");
        let keyword = BTreeSet::from(["self".to_owned()]);
        assert_eq!(identifier("self_", &keyword), "self", "L2-F17: `self` becomes `self_`");
    }

    #[test]
    fn a_keyword_message_is_found_by_its_raw_name() {
        // Review M11: `type = …` is called as `messages::r#type()`.
        let text = "let a = messages::r#type();\nlet b = messages::r#match(1);\n";
        assert_eq!(uses_in(text), [("type".to_owned(), 1), ("match".to_owned(), 2)]);
    }

    #[test]
    fn an_entry_is_copied_with_its_selector() {
        let text = "# c\ninbox = { $n ->\n    [one] One\n   *[other] Many\n}\nnext = Next\n";
        let bundle = rustnative_i18n::parse(text).unwrap();
        assert_eq!(
            entry_text(text, &bundle.messages["inbox"]),
            "inbox = { $n ->\n    [one] One\n   *[other] Many\n}"
        );
        assert_eq!(entry_text(text, &bundle.messages["next"]), "next = Next");
        let text = "gap = { $n ->\n    [one] One\n\n   *[other] Many\n}\n\nnext = Next\n";
        let bundle = rustnative_i18n::parse(text).unwrap();
        assert_eq!(
            entry_text(text, &bundle.messages["gap"]),
            "gap = { $n ->\n    [one] One\n\n   *[other] Many\n}",
            "a blank line inside a message is part of it"
        );
    }
}
