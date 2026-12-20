//! `classes!` and `styles!` in client logic: compiled here, at build time,
//! against the project's style file, into the set descriptors the runtime's
//! realizer takes — the same class names and rules the server's realizer
//! writes for the same class string.

use std::path::PathBuf;

use rustnative_style::{DeclarationSet, SetKind, Vocabulary};

/// The project's style file, as `rustnative-build`'s `compile_styles`
/// finds it: `rustnative.toml`'s `[style] file`, or `app.css`. A
/// configuration this reader cannot read with certainty is an error, never
/// a silent fallback to the default vocabulary, which would give the client
/// other classes than the server (L7-F17).
pub fn style_file() -> Result<Option<PathBuf>, String> {
    let Some(root) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return Ok(None);
    };
    let config = root.join("rustnative.toml");
    let configured = match std::fs::read_to_string(&config) {
        Ok(text) => configured_style(&text).map_err(|why| format!("rustnative.toml: {why}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("reading {}: {error}", config.display())),
    };
    let path = root.join(configured.as_deref().unwrap_or("app.css"));
    match (path.is_file(), configured) {
        (true, _) => Ok(Some(path)),
        (false, None) => Ok(None),
        (false, Some(_)) => Err(format!(
            "rustnative.toml's [style] file is {}, which does not exist",
            path.display()
        )),
    }
}

/// `[style] file` from `rustnative.toml`'s text, in the TOML forms a style
/// path is written in: a `[style]` table (spaces in its header allowed),
/// a basic or literal one-line string, comments. Any other way of setting
/// it (a top-level dotted key or inline table, a multi-line string) is
/// reported.
pub fn configured_style(text: &str) -> Result<Option<String>, String> {
    let mut in_style = false;
    let mut in_root = true;
    let mut found = None;
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let at = |why: &str| format!("line {}: {why}", number + 1);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let header = strip_comment(header).trim_end();
            let Some(name) = header.strip_suffix(']') else {
                return Err(at("a table header this reader cannot read"));
            };
            let name = name.trim();
            in_style = unquote_key(name) == "style";
            in_root = false;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        // At the top level, `style.file = ..` or `style = { .. }` sets it
        // too; this reader does not, so it says so.
        if in_root && unquote_key(key.split('.').next().unwrap_or("")) == "style" {
            return Err(at("write the style file as `[style]` then `file = \"…\"`"));
        }
        if !in_style || unquote_key(key) != "file" {
            continue;
        }
        let (parsed, rest) = string_value(value.trim_start())
            .ok_or_else(|| at("`file` is not a one-line string"))?;
        let rest = rest.trim_start();
        if !(rest.is_empty() || rest.starts_with('#')) {
            return Err(at("unexpected text after `file`'s value"));
        }
        if found.replace(parsed).is_some() {
            return Err(at("`file` is set twice"));
        }
    }
    Ok(found)
}

fn unquote_key(key: &str) -> &str {
    let key = key.trim();
    key.strip_prefix('"')
        .and_then(|key| key.strip_suffix('"'))
        .or_else(|| key.strip_prefix('\'').and_then(|key| key.strip_suffix('\'')))
        .unwrap_or(key)
}

fn strip_comment(text: &str) -> &str {
    text.split_once('#').map_or(text, |(before, _)| before)
}

/// A TOML basic (`"…"`, with escapes) or literal (`'…'`) one-line string
/// at the start of `text`, and the text after it.
fn string_value(text: &str) -> Option<(String, &str)> {
    if text.starts_with("\"\"\"") || text.starts_with("'''") {
        return None;
    }
    if let Some(rest) = text.strip_prefix('\'') {
        let (value, after) = rest.split_once('\'')?;
        return Some((value.to_owned(), after));
    }
    let rest = text.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, rest.get(index + 1..)?)),
            '\\' => {
                let (_, escape) = chars.next()?;
                match escape {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' | 'U' => {
                        let width = if escape == 'u' { 4 } else { 8 };
                        let hex: String =
                            (0..width).filter_map(|_| chars.next().map(|(_, c)| c)).collect();
                        if hex.len() != width {
                            return None;
                        }
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    _ => return None,
                }
            }
            ch => out.push(ch),
        }
    }
    None
}

fn vocabulary() -> Result<Vocabulary, String> {
    match style_file()? {
        None => Ok(Vocabulary::defaults()),
        Some(path) => {
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("reading {}: {error}", path.display()))?;
            Vocabulary::with_style_file(&source).map_err(|errors| {
                errors.iter().map(|error| error.message.clone()).collect::<Vec<_>>().join("\n")
            })
        }
    }
}

/// A compiled class string or declaration block.
pub struct Compiled {
    /// Its descriptor, as a JavaScript (JSON) literal.
    pub descriptor: String,
    /// Its class and rule, when it has context-free rules.
    pub rule: Option<(String, String)>,
    /// The tokens it refers to.
    pub tokens: Vec<String>,
}

/// Compiles `text` as classes (`declarations: false`) or declarations.
pub fn compile(text: &str, declarations: bool) -> Result<Compiled, String> {
    let vocabulary = vocabulary()?;
    let resolved = if declarations {
        vocabulary.resolve_declarations(text)
    } else {
        vocabulary.resolve_classes(text)
    };
    let resolved = resolved.map_err(|problems| {
        problems.iter().map(|problem| problem.message.clone()).collect::<Vec<_>>().join("; ")
    })?;
    // A macro runs once per expansion; the set lives for the compilation.
    let leaked: &'static [rustnative_style::ConditionalDeclaration] =
        Box::leak(resolved.into_boxed_slice());
    let set = DeclarationSet::from_sources(
        leaked,
        &[],
        if declarations { SetKind::Declarations } else { SetKind::Classes },
    );
    let descriptor = rustnative_style::web::set_descriptor(set);
    let rule = match (descriptor["d"].as_str(), rustnative_style::web::declaration_rules(set)) {
        (Some(class), Some(rules)) => Some((
            class.to_owned(),
            format!("@layer rn-d{{{}}}", rules.replace('&', &format!(".{class}"))),
        )),
        _ => None,
    };
    let tokens = descriptor["tokens"]
        .as_array()
        .map(|tokens| {
            tokens.iter().filter_map(|token| token.as_str().map(ToOwned::to_owned)).collect()
        })
        .unwrap_or_default();
    Ok(Compiled { descriptor: descriptor.to_string(), rule, tokens })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::configured_style;

    #[test]
    fn the_style_file_is_read_in_every_form_toml_writes_it() {
        // L7-F17: spaces in the header, single quotes, and an inline
        // comment made the hand reader fall back to the default vocabulary.
        for text in [
            "[style]\nfile = \"theme.css\"\n",
            "[ style ]\nfile = \"theme.css\"\n",
            "[style] # the look\nfile = 'theme.css'\n",
            "[style]\nfile = \"theme.css\" # beside the crate\n",
            "[style]\n\"file\" = \"the\\u006De.css\"\n",
            "[package]\nfile = \"no.css\"\n[style]\nfile = \"theme.css\"\n",
        ] {
            assert_eq!(configured_style(text).unwrap().as_deref(), Some("theme.css"), "{text}");
        }
        assert_eq!(configured_style("[package]\nname = \"x\"\n").unwrap(), None);
    }

    #[test]
    fn a_style_setting_it_cannot_read_is_an_error_not_the_default() {
        // L7-F17: never a silent fallback.
        for text in [
            "style.file = \"theme.css\"\n",
            "style = { file = \"theme.css\" }\n",
            "[style]\nfile = \"\"\"theme.css\"\"\"\n",
            "[style]\nfile = theme.css\n",
            "[style]\nfile = \"theme.css\" extra\n",
            "[style]\nfile = \"a.css\"\nfile = \"b.css\"\n",
        ] {
            assert!(configured_style(text).is_err(), "{text}");
        }
    }
}
