//! `compile_styles()`: the project's style file, compiled into a theme
//! (`PLAN.md` Milestone 58, "The style file").
//!
//! Reads `app.css` (or the file `rustnative.toml`'s `[style] file` names),
//! validates it — a mistake fails the build at its file, line, and column —
//! and writes `OUT_DIR/app_theme.rs`, which `rustnative_core::app_theme!()`
//! includes: the default theme with the file's tokens written over it, the
//! tokens still references so a later switch is a re-resolution.

use std::path::{Path, PathBuf};

use quote::quote;
use rustnative_style::{StyleError, Vocabulary};

use crate::BuildError;
use crate::script::{self, Script};

/// Where the project's style file is, whether or not it exists:
/// `rustnative.toml`'s `[style] file`, or `app.css`.
///
/// # Errors
///
/// `rustnative.toml` cannot be read or does not parse (L2-F8).
pub fn style_path(project: &Path) -> Result<PathBuf, BuildError> {
    Ok(project.join(configured_style(project)?.unwrap_or_else(|| PathBuf::from("app.css"))))
}

/// `rustnative.toml`'s `[style] file`.
fn configured_style(project: &Path) -> Result<Option<PathBuf>, BuildError> {
    #[derive(serde::Deserialize, Default)]
    struct Config {
        #[serde(default)]
        style: Option<Style>,
    }
    #[derive(serde::Deserialize)]
    struct Style {
        file: Option<PathBuf>,
    }
    Ok(script::config::<Config>(project)?.style.and_then(|style| style.file))
}

/// The style file for the crate at `project`: `None` when the project has
/// none, and uses the default theme.
///
/// # Errors
///
/// `rustnative.toml` does not parse, or its `[style] file` names a file
/// that does not exist — a mistake, never a silent fall back to the default
/// theme (L2-F8).
pub fn style_file(project: &Path) -> Result<Option<PathBuf>, BuildError> {
    let named = configured_style(project)?;
    let path = project.join(named.clone().unwrap_or_else(|| PathBuf::from("app.css")));
    if script::is_file(&path) {
        Ok(Some(path))
    } else if named.is_some() {
        Err(BuildError::MissingStyleFile(path))
    } else {
        Ok(None)
    }
}

/// One problem in a style file ([`BuildError::StyleFile`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StyleProblem {
    /// Its line, from 1.
    pub line: usize,
    /// Its column in characters, from 1.
    pub column: usize,
    /// What is wrong.
    pub error: StyleError,
}

impl std::fmt::Display for StyleProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.error)
    }
}

/// The Rust source of `app_theme.rs` for a style file's contents.
///
/// # Errors
///
/// Every problem in the file ([`BuildError::StyleFile`]), which its
/// `Display` writes as `path:line:column: message` lines.
pub fn theme_source(path: &Path, source: &str) -> Result<String, BuildError> {
    let vocabulary =
        Vocabulary::with_style_file(source).map_err(|errors| BuildError::StyleFile {
            path: path.to_path_buf(),
            problems: errors
                .into_iter()
                .map(|error| {
                    let (line, column) = error.line_column(source);
                    StyleProblem { line, column, error }
                })
                .collect(),
        })?;
    let tokens = rustnative_style::tokens::token_table(
        &vocabulary.project_theme(),
        &quote!(::rustnative_core),
    );
    // Tokens noted `/* host: <role> */` follow the host's color for that
    // role (`docs/tokens.md`).
    let roles =
        rustnative_style::design_tokens::host_roles(source).into_iter().map(|(name, role)| {
            let variant = quote::format_ident!(
                "{}",
                role.split('-')
                    .map(|part| {
                        let mut chars = part.chars();
                        chars
                            .next()
                            .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            );
            quote!(.with_host_role(#name, ::rustnative_core::HostRole::#variant))
        });
    Ok(quote!(::rustnative_core::Theme::default().with_tokens(#tokens) #(#roles)*).to_string())
}

/// Compiles the project's style file into `OUT_DIR/app_theme.rs`. With no
/// style file, the theme is the default one — and, since the expected file
/// and `rustnative.toml` are both watched, Cargo reruns the script on every
/// build while either is missing: add an empty `app.css` to stop that.
///
/// # Panics
///
/// When the style file does not compile — a mistake in the project, which
/// must stop the build — with every error by file, line, and column; when
/// `rustnative.toml` is malformed; or when the theme cannot be written.
pub fn compile_styles() {
    match Script::from_env().and_then(|script| compile_styles_in(&script)) {
        Ok(()) => {}
        Err(error @ BuildError::StyleFile { .. }) => {
            panic!("the style file does not compile:\n{error}");
        }
        Err(error) => panic!("{error}"),
    }
}

/// [`compile_styles`] for one package and output directory.
pub(crate) fn compile_styles_in(script: &Script) -> Result<(), BuildError> {
    script::watch(&script.project.join("rustnative.toml"));
    // The expected file is watched whether or not it exists, so creating
    // it later rebuilds the theme the `classes!` macros already read
    // (L2-F32).
    script::watch(&style_path(&script.project)?);
    let source = match style_file(&script.project)? {
        Some(path) => {
            let text = script::read_to_string(&path).map_err(BuildError::Io)?;
            theme_source(&path, &text)?
        }
        None => "::rustnative_core::Theme::default()".to_owned(),
    };
    script::write(&script.out.join("app_theme.rs"), source.as_bytes()).map_err(BuildError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_style_file_becomes_a_theme_expression() {
        let source = "@theme {\n  --color-*: initial;\n  --color-primary: #0a84ff;\n}\n";
        let theme = theme_source(Path::new("app.css"), source).unwrap();
        assert!(theme.contains("without_namespace (\"color-\")"), "{theme}");
        assert!(theme.contains("\"color-primary\""), "{theme}");
    }

    // L1-F8: a single token reset with `initial` is gone at run time too,
    // as it is from the table the build checked classes against.
    #[test]
    fn a_single_token_reset_is_removed_from_the_run_time_theme() {
        let source = "@theme {\n  --color-red-500: initial;\n}\n";
        let theme = theme_source(Path::new("app.css"), source).unwrap();
        assert!(theme.contains("without (\"color-red-500\")"), "{theme}");
    }

    #[test]
    fn host_notes_become_host_roles() {
        let source = "@theme {
  --color-accent: #0f6cbd; /* host: accent */
  --color-on-accent: #fff; /* host: on-accent */
}
";
        let theme = theme_source(Path::new("app.css"), source).unwrap();
        assert!(
            theme.contains(
                "with_host_role (\"color-accent\" , :: rustnative_core :: HostRole :: Accent)"
            ),
            "{theme}"
        );
        assert!(theme.contains("HostRole :: OnAccent"), "{theme}");
    }

    #[test]
    fn a_mistake_is_reported_at_its_position() {
        let error = theme_source(Path::new("app.css"), "\n.button { color: red; }\n").unwrap_err();
        assert!(error.to_string().starts_with("app.css:2:1:"), "{error}");
        let BuildError::StyleFile { problems, .. } = &error else { panic!("{error}") };
        assert_eq!((problems[0].line, problems[0].column), (2, 1), "{error}");
    }

    #[test]
    fn a_malformed_configuration_is_an_error_not_the_default_theme() {
        // L2-F8
        let project = crate::script::tests::scratch("styles-malformed");
        std::fs::write(project.join("rustnative.toml"), "[style\nfile = 3").expect("write");
        let error = style_file(&project).expect_err("malformed");
        assert!(error.to_string().contains("rustnative.toml"), "{error}");
        // ERR-1: with the parser's own error.
        let cause = std::error::Error::source(&error);
        assert!(cause.is_some_and(<dyn std::error::Error>::is::<toml::de::Error>), "{error:?}");
        std::fs::write(project.join("rustnative.toml"), "[style]\nfile = 3\n").expect("write");
        assert!(style_file(&project).is_err(), "a file that is not a path is an error");
    }

    #[test]
    fn a_named_style_file_that_does_not_exist_is_an_error() {
        // L2-F8
        let project = crate::script::tests::scratch("styles-missing");
        std::fs::write(project.join("rustnative.toml"), "[style]\nfile = \"theme.css\"\n")
            .expect("write");
        let error = style_file(&project).expect_err("missing");
        assert!(
            matches!(&error, BuildError::MissingStyleFile(path) if path.ends_with("theme.css"))
        );
        assert!(error.to_string().contains("theme.css"), "{error}");
    }

    #[test]
    fn without_a_style_file_its_expected_path_is_still_watched() {
        // L2-F32: creating `app.css` later must rerun the build script.
        let project = crate::script::tests::scratch("styles-absent");
        let out = project.join("out");
        let script = Script { project: project.clone(), out };
        let (result, trace) = crate::script::trace::traced(|| compile_styles_in(&script));
        result.expect("the default theme");
        assert!(trace.watched.contains(&project.join("app.css")), "{trace:?}");
        assert!(trace.unwatched().is_empty(), "{trace:?}");
    }
}
