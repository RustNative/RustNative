//! Procedural macros for Rust Native.
//!
//! A thin shell over `rustnative-markup` and `rustnative-style`: the macros
//! here parse and lower with those crates and report their errors with
//! native spans, so a diagnostic points at the attribute, element, or class
//! string in the `.rs` file with no remapping. Use them through
//! `rustnative-core`, which re-exports them.
//!
//! # Migration (layer solidity, U51)
//!
//! `[style] targets` in `rustnative.toml` that is empty, or names only targets
//! with no backend yet (`macos`, `ios`, `ipados`, `embedded`), is an error: it
//! checked no style at all. Add a target that has one (`windows`, `linux`,
//! `android`, `web`, `headless`, `tui`), or leave `targets` out to check the
//! native backend of the operating system compiled for.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::{quote, quote_spanned};
use rustnative_style::{ANDROID, LINUX, MACOS, StyleSupport, StyleValue, Vocabulary, WINDOWS};

/// The markup syntax, delimited, inside any `.rs` file (`PLAN.md` 2.9).
///
/// Evaluates to a `rustnative_core::Node`. A tree containing component
/// elements names its context first: `rsx! { in context, <Screen key="s" /> }`.
/// See `rustnative-core`'s documentation for the grammar, and a `.rsx` file
/// for the same grammar with no wrapper.
///
/// # Evaluation order
///
/// Every attribute value and braced child is evaluated exactly once, in
/// the order written, before the node is built (since U32; before, the
/// layout attributes ran first, then the constructor's arguments, then the
/// modifiers). A closure that is only part of a value (`Some(|x| …)`,
/// `Box::new(|x| …)`) is evaluated before the builder sees it, so it no
/// longer takes its parameter types from the attribute: annotate them
/// (`Some(|x: u32| …)`). A closure that is the whole value is passed in
/// place and still infers.
///
/// # Nesting
///
/// Markup nests within a budget of `rustnative_markup::MAX_DEPTH`: each
/// element, fragment, and `if`/`match`/`for` level costs 1, and each
/// bracket of the Rust inside markup costs
/// `rustnative_markup::parse::RUST_GROUP_COST`. The Rust itself is kept as
/// written for rustc to parse; where a condition, guard, or pattern ends is
/// found by the macro, and past its first 8 tokens each token costs a level.
/// Past the budget, the markup is the error "markup is nested too deeply"
/// (since U32), never a stack overflow in the compiler.
#[proc_macro]
pub fn rsx(input: TokenStream) -> TokenStream {
    match rustnative_markup::expand(input.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Utility classes (Tailwind CSS v4's vocabulary), compiled: evaluates to a
/// `rustnative_core::style::DeclarationSet`. See `rustnative-core`'s
/// documentation.
#[proc_macro]
pub fn classes(input: TokenStream) -> TokenStream {
    style_macro(input.into(), Kind::Classes).into()
}

/// A declaration block (`padding: 1rem; color: var(--color-red-500)`),
/// compiled: evaluates to a `rustnative_core::style::DeclarationSet`.
#[proc_macro]
pub fn styles(input: TokenStream) -> TokenStream {
    style_macro(input.into(), Kind::Declarations).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Classes,
    Declarations,
}

fn error(span: Span, message: &str) -> proc_macro2::TokenStream {
    quote_spanned!(span=> ::core::compile_error!(#message))
}

/// What `rustnative.toml` says about styles, read once per macro call.
#[derive(Debug, Default, PartialEq, Eq)]
struct Project {
    /// The project's style file: `[style] file`, else `app.css` beside the
    /// manifest if there is one.
    style_file: Option<PathBuf>,
    /// The backends the project declares it is realized on (`[style]
    /// targets`), or `None` when it declares none.
    targets: Option<Vec<String>>,
}

/// The crate's `rustnative.toml`, as the macros use it. Every problem is
/// an error the build reports, never a silent default (L2-F8): a file that
/// does not parse, a `[style]` that is not a table, a `targets` that is not
/// a list of names, or a `file` that does not exist would otherwise check
/// styles against the wrong backends or the default vocabulary.
fn project() -> Result<Project, String> {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| Ok(Project::default()), |root| project_in(Path::new(&root)))
}

/// [`project`] for the crate whose manifest is in `root`.
fn project_in(root: &Path) -> Result<Project, String> {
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
    let style_file = match style.get("file") {
        Some(toml::Value::String(file)) => {
            let path = root.join(file);
            if !path.is_file() {
                return Err(format!(
                    "`[style] file` in {} names `{file}`, which is not a file",
                    manifest.display()
                ));
            }
            Some(path)
        }
        Some(_) => {
            return Err(format!("`[style] file` in {} must be a string", manifest.display()));
        }
        None => Some(root.join("app.css")).filter(|path| path.is_file()),
    };
    let targets = match style.get("targets") {
        None => None,
        Some(toml::Value::Array(items)) => Some(
            items
                .iter()
                .map(|item| match item.as_str() {
                    Some(name) if !name.is_empty() => Ok(name.to_ascii_lowercase()),
                    _ => Err(format!(
                        "`[style] targets` in {} must list target names (strings), not `{item}`",
                        manifest.display()
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(other) => {
            return Err(format!(
                "`[style] targets` in {} must be a list of target names, not `{other}`",
                manifest.display()
            ));
        }
    };
    Ok(Project { style_file, targets })
}

/// Targets with a shipped backend and capability table.
const SHIPPED_TARGETS: &[&str] =
    &["windows", "linux", "macos", "android", "web", "headless", "tui"];

/// Targets on the roadmap with no backend yet: accepted in `[style]
/// targets` beside a shipped one, and checked once their tables exist.
const PLANNED_TARGETS: &[&str] = &["ios", "ipados", "embedded"];

/// One backend a style is checked against: its table, the operating system
/// whose `cfg` the error is emitted under (`None`: unconditionally, for a
/// declared target), and the table's constant name for the message.
type CheckedTarget = (rustnative_style::StyleCapabilities, Option<&'static str>, String);

/// The backends to check a style against, given the project's declared
/// targets: exactly those (the planned ones have no table yet), or — when
/// none are declared — the native backend of the OS compiled for. Never an
/// empty list: a style checked against nothing would pass whatever it says.
fn checked_targets(declared: Option<&[String]>) -> Result<Vec<CheckedTarget>, String> {
    let Some(declared) = declared else {
        return Ok(vec![
            (WINDOWS, Some("windows"), "WINDOWS".to_owned()),
            (LINUX, Some("linux"), "LINUX".to_owned()),
            (MACOS, Some("macos"), "MACOS".to_owned()),
            (ANDROID, Some("android"), "ANDROID".to_owned()),
        ]);
    };
    if let Some(unknown) = declared
        .iter()
        .find(|target| table_for(target).is_none() && !PLANNED_TARGETS.contains(&target.as_str()))
    {
        return Err(format!(
            "`[style] targets` in rustnative.toml names `{unknown}`, which is not a target; \
             the targets are {}",
            SHIPPED_TARGETS.iter().chain(PLANNED_TARGETS).copied().collect::<Vec<_>>().join(", ")
        ));
    }
    let checked: Vec<CheckedTarget> = declared
        .iter()
        .filter_map(|target| table_for(target).map(|table| (table, target)))
        // The constant is named for the target (`TUI` for `tui`), not for
        // the backend's display name ("terminal").
        .map(|(table, target)| (table, None, target.to_ascii_uppercase()))
        .collect();
    if checked.is_empty() {
        return Err(format!(
            "`[style] targets` in rustnative.toml names no backend that exists yet, so no style \
             would be checked: add one of {}, or leave `targets` out to check the native backend \
             of the operating system compiled for",
            SHIPPED_TARGETS.join(", ")
        ));
    }
    Ok(checked)
}

/// The capability table of the backend named `target`, if one is shipped.
fn table_for(target: &str) -> Option<rustnative_style::StyleCapabilities> {
    match target {
        "windows" => Some(WINDOWS),
        "linux" => Some(LINUX),
        "macos" => Some(MACOS),
        "android" => Some(ANDROID),
        "web" => Some(rustnative_style::WEB),
        "headless" => Some(rustnative_style::HEADLESS),
        "tui" => Some(rustnative_style::TUI),
        _ => None,
    }
}

type Loaded = Arc<Result<Vocabulary, String>>;

/// The vocabulary for a style file (`None`: the defaults), loaded once per
/// file *content*: a long-lived macro server (rust-analyzer) reads the file
/// on each call and sees every edit, even two within the file system's
/// timestamp resolution (L2-RP3), and a call shares the loaded vocabulary
/// rather than copying it (L2-F24).
fn vocabulary(path: Option<&Path>) -> Loaded {
    static DEFAULTS: LazyLock<Loaded> = LazyLock::new(|| Arc::new(Ok(Vocabulary::defaults())));
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (String, Loaded)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let Some(path) = path else { return Arc::clone(&DEFAULTS) };
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(cause) => return Arc::new(Err(format!("reading {}: {cause}", path.display()))),
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((cached, vocabulary)) = cache.get(path)
        && *cached == source
    {
        return Arc::clone(vocabulary);
    }
    let loaded = Vocabulary::with_style_file(&source).map_err(|errors| {
        let problems: Vec<String> = errors
            .iter()
            .map(|problem| {
                let (line, column) = problem.line_column(&source);
                format!("{}:{line}:{column}: {}", path.display(), problem.message)
            })
            .collect();
        problems.join("\n")
    });
    let loaded = Arc::new(loaded);
    cache.insert(path.to_path_buf(), (source, Arc::clone(&loaded)));
    loaded
}

/// `const _: &str = include_str!(…);` naming `path`, so a change to it
/// rebuilds what used the macro: relative to the crate's manifest when it
/// is inside it, so the expansion carries no build-machine path (L2-F25).
fn tracked(path: &Path) -> proc_macro2::TokenStream {
    let root = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let relative = root.as_deref().and_then(|root| path.strip_prefix(root).ok()).map(|relative| {
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    });
    if let Some(relative) = relative {
        let relative = format!("/{relative}");
        quote!(
            const _: &str = ::core::include_str!(
                ::core::concat!(::core::env!("CARGO_MANIFEST_DIR"), #relative)
            );
        )
    } else {
        let path = path.display().to_string();
        quote!(
            const _: &str = ::core::include_str!(#path);
        )
    }
}

fn style_macro(input: proc_macro2::TokenStream, kind: Kind) -> proc_macro2::TokenStream {
    let name = if kind == Kind::Classes { "classes" } else { "styles" };
    let Ok(literal) = syn::parse2::<syn::LitStr>(input.clone()) else {
        let span = input.into_iter().next().map_or_else(Span::call_site, |token| token.span());
        return error(
            span,
            &format!(
                "`{name}!` takes one string literal: a class name is resolved where it is written, so a \
                 computed one would style nothing silently — choose between literal strings with `if`"
            ),
        );
    };
    let span = literal.span();
    let project = match project() {
        Ok(project) => project,
        Err(message) => return error(span, &message),
    };
    let loaded = vocabulary(project.style_file.as_deref());
    let vocabulary = match &*loaded {
        Ok(vocabulary) => vocabulary,
        Err(message) => {
            return error(span, &format!("the project's style file does not compile:\n{message}"));
        }
    };
    let text = literal.value();
    let resolved = match kind {
        Kind::Classes => vocabulary.resolve_classes_sourced(&text),
        Kind::Declarations => vocabulary.resolve_declarations_sourced(&text),
    };
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(problems) => {
            // `Literal::subspan` is unstable, so every problem points at the
            // string; each names the class (or declaration) it is about.
            // Several are one block, the last its value (fix round 3: side
            // by side they were not an expression, and buried the messages
            // under parse errors). A single one is the expression itself, as
            // before, so nothing else is reported about the code around it.
            let mut errors: Vec<_> =
                problems.iter().map(|problem| error(span, &problem.message)).collect();
            let last = errors.pop().unwrap_or_default();
            return quote_spanned!(span=> { #(#errors;)* #last });
        }
    };
    // Each declaration's provenance: the class (or declaration) it came
    // from, for the inspector (`PLAN.md` Milestone 44, `C18-2`) — one per
    // declaration by construction, from the same split that lowered it
    // (`L1-F15`).
    // The resolver's ranges are of this text, at character boundaries.
    let sources: Vec<String> = resolved
        .iter()
        .map(|(_, range)| text.get(range.clone()).unwrap_or_default().to_owned())
        .collect();
    let declarations: Vec<_> = resolved.into_iter().map(|(declaration, _)| declaration).collect();
    // Which backends to check against. A project that declares its targets
    // (`[style] targets` in `rustnative.toml`) is checked against exactly
    // those, whatever machine compiles it — a server-rendered web project
    // built on Windows is a web project, not a Windows one. A project that
    // declares none is checked against the native backend of the operating
    // system it is compiled for: the error is emitted under that OS's
    // `cfg`, which the *application's* build evaluates.
    let targets = match checked_targets(project.targets.as_deref()) {
        Ok(targets) => targets,
        Err(message) => return error(span, &message),
    };
    let unavailable = declarations.iter().zip(&sources).flat_map(|(declaration, piece)| {
        let targets = &targets;
        {
            let property = declaration.declaration.property;
            // "No shadow" is realized by every backend.
            let nothing = matches!(&declaration.declaration.value, StyleValue::Shadow(layers) if layers.is_empty());
            targets.iter().filter_map(move |(table, os, name)| match table.support(property) {
                StyleSupport::Unavailable(reason) if !nothing => {
                    let message = format!(
                        "`{piece}` sets `{property}`, which the {} backend cannot realize: {reason} \
                         (its capability table, `rustnative_style::{name}`)",
                        table.backend
                    );
                    Some(if let Some(os) = os {
                        quote_spanned!(span=> #[cfg(target_os = #os)] ::core::compile_error!(#message);)
                    } else {
                        quote_spanned!(span=> ::core::compile_error!(#message);)
                    })
                }
                _ => None,
            })
        }
    });
    let unavailable: Vec<_> = unavailable.collect();
    let tracking = project.style_file.as_deref().map(tracked);
    // The declared targets decide what fails to build, so a change to them
    // must rebuild what uses the macro.
    let manifest_tracking = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|root| PathBuf::from(root).join("rustnative.toml"))
        .filter(|path| path.is_file())
        .map(|path| tracked(&path));
    let prelude = quote_spanned!(span=> #tracking #manifest_tracking #(#unavailable)*);
    rustnative_style::tokens::declaration_set(
        &declarations,
        &sources,
        matches!(kind, Kind::Declarations),
        &quote!(::rustnative_core),
        &prelude,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch crate root holding `files`.
    fn crate_with(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("rustnative-macros-{name}-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&root));
        std::fs::create_dir_all(&root).expect("dirs");
        for (file, text) in files {
            std::fs::write(root.join(file), text).expect("write");
        }
        root
    }

    // L2-F8: each of these fell back, silently, to the compiling OS's
    // backends or to the default vocabulary.
    #[test]
    fn a_broken_manifest_is_an_error_not_a_default() {
        for (case, manifest, needle) in [
            ("unparsable", "[style\ntargets = [", "does not parse"),
            ("not-a-table", "style = 3", "must be a table"),
            ("targets-not-a-list", "[style]\ntargets = \"tui\"", "must be a list"),
            ("target-not-a-name", "[style]\ntargets = [\"tui\", 3]", "target names"),
            ("empty-name", "[style]\ntargets = [\"\"]", "target names"),
            ("missing-file", "[style]\nfile = \"missing.css\"", "`missing.css`"),
            ("file-not-a-string", "[style]\nfile = 1", "must be a string"),
            ("later-schema", "schema = 2\nstyle = 3", "schema 2"),
        ] {
            let root = crate_with(case, &[("rustnative.toml", manifest)]);
            let error = project_in(&root).expect_err(case);
            assert!(error.contains(needle), "{case}: {error}");
            drop(std::fs::remove_dir_all(&root));
        }
        let root = crate_with(
            "valid",
            &[("rustnative.toml", "[style]\ntargets = [\"TUI\"]"), ("app.css", "")],
        );
        assert_eq!(
            project_in(&root),
            Ok(Project {
                style_file: Some(root.join("app.css")),
                targets: Some(vec!["tui".into()])
            })
        );
        drop(std::fs::remove_dir_all(&root));
        let root = crate_with("none", &[]);
        assert_eq!(project_in(&root), Ok(Project::default()));
        drop(std::fs::remove_dir_all(&root));
    }

    // L2-RP3: the cache was keyed by modification time, so two edits
    // within the timestamp's resolution left the first one in force.
    #[test]
    fn an_edit_to_the_style_file_is_seen_even_at_the_same_timestamp() {
        let first = "@utility card {\n  border-radius: 8px;\n}\n";
        let root = crate_with("edit", &[("app.css", first)]);
        let path = root.join("app.css");
        let stamp = std::fs::metadata(&path).and_then(|meta| meta.modified()).expect("mtime");
        let resolves = |class: &str| {
            let loaded = vocabulary(Some(&path));
            (*loaded).as_ref().is_ok_and(|vocabulary| vocabulary.resolve_classes(class).is_ok())
        };
        assert!(resolves("card") && !resolves("panel"));
        std::fs::write(&path, "@utility panel {\n  border-radius: 4px;\n}\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(stamp))
            .expect("same timestamp");
        assert!(resolves("panel") && !resolves("card"), "the edit is seen");
        drop(std::fs::remove_dir_all(&root));
    }

    // L2-F24: each call copied the vocabulary, and read it anew before that.
    #[test]
    fn a_style_file_is_compiled_once_for_every_call_that_finds_it_unchanged() {
        assert!(Arc::ptr_eq(&vocabulary(None), &vocabulary(None)), "the defaults");
        let root = crate_with("once", &[("app.css", "@utility card {\n  opacity: 0.5;\n}\n")]);
        let path = root.join("app.css");
        let first = vocabulary(Some(&path));
        for _ in 0..3 {
            assert!(Arc::ptr_eq(&first, &vocabulary(Some(&path))), "one vocabulary, shared");
        }
        // One that does not compile is not compiled again either.
        std::fs::write(&path, "@utility card {\n").expect("write");
        let broken = vocabulary(Some(&path));
        assert!(broken.is_err() && Arc::ptr_eq(&broken, &vocabulary(Some(&path))));
        drop(std::fs::remove_dir_all(&root));
    }

    // L2-F9: the text was split again, at every `;`, to ask the capability
    // tables, so what followed a quoted one was asked about under the wrong
    // text or not at all.
    #[test]
    fn a_property_a_backend_refuses_is_refused_after_a_quoted_semicolon() {
        let errors = |text: &str| -> Vec<String> {
            let code = style_macro(quote!(#text), Kind::Declarations).to_string();
            let errors = code.split("compile_error ! (").skip(1);
            errors.map(|error| error.split(") ;").next().unwrap_or_default().to_owned()).collect()
        };
        let shadow = "box-shadow: var(--shadow-md)";
        // This crate declares no targets: Windows is the one that refuses it.
        for text in [shadow.to_owned(), format!("font-family: \"A;B\", serif; {shadow}")] {
            let errors = errors(&text);
            assert_eq!(errors.len(), 1, "{text}: {errors:?}");
            let expected = format!("`{shadow}` sets `box-shadow`, which the Windows backend");
            assert!(errors[0].contains(&expected), "{text}: {errors:?}");
        }
        assert_eq!(errors("font-family: \"A; box-shadow: none\", serif"), [""; 0]);
    }

    fn names(targets: &[CheckedTarget]) -> Vec<(&'static str, Option<&'static str>)> {
        targets.iter().map(|(table, os, _)| (table.backend, *os)).collect()
    }

    #[test]
    fn a_declared_web_project_is_checked_against_the_web_alone_on_any_machine() {
        let declared = vec!["web".to_owned()];
        let targets = checked_targets(Some(&declared)).unwrap();
        assert_eq!(names(&targets), [("Web", None)]);
        // The Web realizes shadows, so nothing fails — even compiled on
        // Windows, whose table would refuse them.
        assert!(matches!(
            targets[0].0.support(rustnative_style::StyleProperty::Shadow),
            StyleSupport::Realized
        ));
    }

    #[test]
    fn declared_native_targets_fail_wherever_the_project_compiles() {
        let declared = vec!["windows".to_owned(), "android".to_owned(), "ipados".to_owned()];
        let targets = checked_targets(Some(&declared)).unwrap();
        assert_eq!(
            names(&targets),
            [("Windows", None), ("Android", None)],
            "ipados has no table yet"
        );
    }

    // L2-F33: each of these was checked against no backend at all.
    #[test]
    fn targets_that_check_nothing_are_refused() {
        for declared in
            [vec![], vec!["embedded".to_owned()], vec!["ios".to_owned(), "ipados".into()]]
        {
            let message = checked_targets(Some(&declared)).unwrap_err();
            assert!(message.contains("no style would be checked"), "{declared:?}: {message}");
        }
    }

    #[test]
    fn without_declared_targets_the_compiled_for_os_is_checked() {
        let targets = checked_targets(None).unwrap();
        assert_eq!(
            names(&targets),
            [
                ("Windows", Some("windows")),
                ("Linux", Some("linux")),
                ("macOS", Some("macos")),
                ("Android", Some("android")),
            ]
        );
    }

    #[test]
    fn a_declared_terminal_target_refuses_what_a_cell_cannot_show() {
        let declared = vec!["tui".to_owned()];
        let targets = checked_targets(Some(&declared)).unwrap();
        assert_eq!(names(&targets), [("terminal", None)]);
        assert_eq!(targets[0].2, "TUI", "the message names `rustnative_style::TUI`");
        for property in [
            rustnative_style::StyleProperty::Shadow,
            rustnative_style::StyleProperty::BorderRadius,
            rustnative_style::StyleProperty::FontSize,
        ] {
            assert!(matches!(targets[0].0.support(property), StyleSupport::Unavailable(_)));
        }
    }

    #[test]
    fn an_unknown_target_is_refused_by_name() {
        let declared = vec!["mars".to_owned()];
        let message = checked_targets(Some(&declared)).unwrap_err();
        assert!(message.contains("`mars`") && message.contains("windows"), "{message}");
    }
}
