//! `classes!` and `styles!` in client logic: compiled here, at build time,
//! against the project's style file, into the set descriptors the runtime's
//! realizer takes — the same class names and rules the server's realizer
//! writes for the same class string.

use std::path::{Path, PathBuf};

use rustnative_style::{DeclarationSet, SetKind, Vocabulary};

/// The project's style file, as `rustnative-build`'s `compile_styles` and
/// `rustnative-macros`' `classes!` find it: `rustnative.toml`'s `[style]
/// file`, or `app.css`.
pub(crate) fn style_file() -> Result<Option<PathBuf>, String> {
    let Some(root) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return Ok(None);
    };
    style_file_in(&root)
}

/// `style_file` for the crate at `root`, read with the `toml` crate as
/// `rustnative-macros`' `project_in` reads it, so the client compiles
/// against the stylesheet the server does (L7-F17): a file that does not
/// parse, a `style` that is not a table, a `file` that is not a string, or
/// one naming no file is an error, never a fall back to the default
/// vocabulary.
pub(crate) fn style_file_in(root: &Path) -> Result<Option<PathBuf>, String> {
    let manifest = root.join("rustnative.toml");
    let style = match std::fs::read_to_string(&manifest) {
        Ok(text) => {
            let mut table = text
                .parse::<toml::Table>()
                .map_err(|error| format!("{} does not parse: {error}", manifest.display()))?;
            rustnative_style::schema::check("rustnative.toml", table.get("schema"))
                .map_err(|error| error.to_string())?;
            match table.remove("style") {
                None => toml::Table::new(),
                Some(toml::Value::Table(style)) => style,
                Some(_) => {
                    return Err(format!("`style` in {} must be a table", manifest.display()));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(error) => return Err(format!("reading {}: {error}", manifest.display())),
    };
    match style.get("file") {
        Some(toml::Value::String(file)) => {
            let path = root.join(file);
            if path.is_file() {
                Ok(Some(path))
            } else {
                Err(format!(
                    "`[style] file` in {} names `{file}`, which is not a file",
                    manifest.display()
                ))
            }
        }
        Some(_) => Err(format!("`[style] file` in {} must be a string", manifest.display())),
        None => Ok(Some(root.join("app.css")).filter(|path| path.is_file())),
    }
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
pub(crate) fn compile(text: &str, declarations: bool) -> Result<Compiled, String> {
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
        (Some(class), Some(rules)) => {
            Some((class.to_owned(), rustnative_style::web::rule_css("d", class, &rules)))
        }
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
