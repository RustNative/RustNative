//! Typed messages from the project's catalogues (`PLAN.md` Milestone 46).
//!
//! `compile_messages()` reads `locales/<tag>.ftl`, checks the translations
//! against the source locale, and writes `OUT_DIR/messages.rs`:
//!
//! - `catalogues()`: every locale's file, embedded and parsed once — what
//!   the application hands to `Services::with_catalogues`;
//! - one function per message, taking exactly the message's variables.
//!   Numeric selectors (plurals) take `i64`, text selectors
//!   `impl Into<String>`, and a variable that is only shown
//!   `impl Into<Arg>`: a number, which the platform's `LocaleService`
//!   writes (`1,234`), or text. A missing or extra argument is therefore a
//!   compile error, in a builder call and in a markup attribute alike.
//!
//! The source locale is `rustnative.toml`'s `[i18n] source` (default
//! `en`). The catalogues are checked by `rustnative_i18n`'s own rules —
//! the same check a running application applies to a live edit — so a
//! plural selector lacking one of its locale's CLDR categories, a
//! translation reading or selecting on a variable differently from its
//! source, or an undefined term fails the build. So do two messages (or
//! two of one message's variables) whose Rust names would be the same:
//! `inbox-count` and `inbox_count`. A message the source lacks, or one a
//! translation lacks, is a warning.
//!
//! Keywords become raw identifiers (`r#type`); `self`, `Self`, `super`, and
//! `crate`, which cannot be raw, get a trailing `_` (`self_`). A function
//! whose name or parameters are not snake case (`Hello`, `$Name`) expects
//! `non_snake_case`, so an application built with `-D warnings` compiles. A
//! translator's comment becomes the function's documentation as a `text`
//! block, so nothing in it is compiled or run as a doctest.
//!
//! The application declares the module with `rustnative_core::messages_mod!()`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rustnative_i18n::{Bundle, Catalogues};

use crate::script::Script;

/// The project's source locale: `rustnative.toml`'s `[i18n] source`
/// (default `en`).
///
/// # Errors
///
/// `rustnative.toml` does not parse, or `source` is not a string (L2.17).
fn source_locale(project: &Path) -> Result<String, String> {
    #[derive(serde::Deserialize, Default)]
    struct Config {
        #[serde(default)]
        i18n: Option<I18n>,
    }
    #[derive(serde::Deserialize)]
    struct I18n {
        source: Option<String>,
    }
    Ok(crate::script::config::<Config>(project)?
        .i18n
        .and_then(|i18n| i18n.source)
        .unwrap_or_else(|| "en".to_owned()))
}

/// Rust's strict and reserved keywords (2024 edition) that may be written
/// raw (`r#type`).
const RAW_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern", "false",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "static", "struct", "trait", "true", "type", "unsafe", "use", "where", "while",
    "abstract", "become", "box", "do", "final", "gen", "macro", "override", "priv", "try",
    "typeof", "unsized", "virtual", "yield",
];

/// A Rust identifier for message or variable `id` (`inbox-count` →
/// `inbox_count`): a keyword raw (`r#type`), and the keywords that cannot
/// be raw with a trailing `_` (`self_`).
fn function_name(id: &str) -> String {
    let name = id.replace('-', "_");
    if matches!(name.as_str(), "self" | "Self" | "super" | "crate") {
        format!("{name}_")
    } else if RAW_KEYWORDS.contains(&name.as_str()) {
        format!("r#{name}")
    } else {
        name
    }
}

/// Whether rustc's `non_snake_case` lint accepts identifier `name` (raw or
/// not): no upper-case letter, and no `__` once leading and trailing `_`
/// are set aside.
fn is_snake_case(name: &str) -> bool {
    let name = name.trim_start_matches("r#").trim_matches('_');
    !name.contains("__") && !name.chars().any(char::is_uppercase)
}

/// The source bundle's messages whose functions, or one function's
/// parameters, would have the same name.
fn name_clashes(source: &str, reference: &Bundle) -> Vec<String> {
    let mut errors = Vec::new();
    let mut functions: BTreeMap<String, &str> =
        BTreeMap::from([("catalogues".to_owned(), "the generated `catalogues()`")]);
    for (id, message) in &reference.messages {
        let name = function_name(id);
        if let Some(other) = functions.get(&name) {
            errors.push(format!(
                "{source}.ftl:{}: `{id}` becomes the same function, `{name}`, as {other}",
                message.line
            ));
        } else {
            functions.insert(name, id);
        }
        let mut parameters = BTreeMap::new();
        for variable in message.variables().keys() {
            if let Some(other) = parameters.insert(function_name(variable), variable) {
                errors.push(format!(
                    "{source}.ftl:{}: `{id}`'s `${variable}` and `${other}` become the same parameter",
                    message.line
                ));
            }
        }
    }
    errors
}

/// Checks the catalogues as `rustnative_i18n` does at run time, and the
/// names the generated module would declare; returns `(errors, warnings)`.
fn check(source: &str, bundles: &BTreeMap<String, Bundle>) -> (Vec<String>, Vec<String>) {
    let (mut errors, mut warnings) = (Vec::new(), Vec::new());
    let wanted = rustnative_i18n::normalize_locale(source);
    let Some(reference) = bundles
        .iter()
        .find(|(locale, _)| rustnative_i18n::normalize_locale(locale) == wanted)
        .map(|(_, bundle)| bundle)
    else {
        errors.push(format!("there is no locales/{source}.ftl for the source locale `{source}`"));
        return (errors, warnings);
    };
    errors.extend(name_clashes(source, reference));
    if let Err(found) = Catalogues::from_bundles(source, bundles.clone()) {
        errors.extend(found);
    }
    for (locale, bundle) in
        bundles.iter().filter(|(locale, _)| rustnative_i18n::normalize_locale(locale) != wanted)
    {
        for (id, message) in &bundle.messages {
            if !reference.messages.contains_key(id) {
                warnings.push(format!(
                    "{locale}.ftl:{}: `{id}` is not in {source}.ftl; it is never shown",
                    message.line
                ));
            }
        }
        for id in reference.messages.keys().filter(|id| !bundle.messages.contains_key(*id)) {
            warnings.push(format!("{locale}.ftl lacks `{id}`: the {source} text is shown"));
        }
    }
    (errors, warnings)
}

/// `text` as a Rust doc attribute that renders it verbatim: a `text` code
/// block fenced longer than any run of `~` it holds, so no line of it is
/// Markdown, and no code block in it is a doctest.
fn doc_attribute(text: &str) -> String {
    let longest = text.split(|character| character != '~').map(str::len).max().unwrap_or(0);
    let fence = "~".repeat(longest.max(2) + 1);
    format!("#[doc = {:?}]", format!("{fence}text\n{text}\n{fence}"))
}

/// The generated module's text.
fn generate(
    project: &Path,
    source: &str,
    files: &[(String, PathBuf)],
    bundles: &BTreeMap<String, Bundle>,
) -> String {
    let mut out =
        String::from("// Generated by rustnative_build::compile_messages from locales/*.ftl.\n\n");
    let includes: Vec<String> = files
        .iter()
        .map(|(locale, path)| {
            format!("({locale:?}, include_str!({}))", crate::script::literal(project, path))
        })
        .collect();
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = writeln!(
        out,
        "/// Every locale's catalogue, parsed once (checked when the application was built).
#[must_use]
pub fn catalogues() -> ::std::sync::Arc<::rustnative_core::i18n::Catalogues> {{
    static CATALOGUES: ::std::sync::OnceLock<::std::sync::Arc<::rustnative_core::i18n::Catalogues>> =
        ::std::sync::OnceLock::new();
    ::std::sync::Arc::clone(CATALOGUES.get_or_init(|| {{
        ::std::sync::Arc::new(
            match ::rustnative_core::i18n::Catalogues::parse({source:?}, &[{}]) {{
                ::std::result::Result::Ok(catalogues) => catalogues,
                ::std::result::Result::Err(errors) => ::std::panic::panic_any(::std::format!(
                    \"rustnative_build::compile_messages checked these catalogues: {{errors:?}}\"
                )),
            }},
        )
    }}))
}}
",
        includes.join(", ")
    );
    let wanted = rustnative_i18n::normalize_locale(source);
    let Some(reference) = bundles
        .iter()
        .find(|(locale, _)| rustnative_i18n::normalize_locale(locale) == wanted)
        .map(|(_, bundle)| bundle)
    else {
        return out;
    };
    for (id, message) in &reference.messages {
        let variables = message.variables();
        let selectors = message.selectors();
        // A plural selector takes a count; a text selector, text; a
        // variable only shown, a number (written by the host's
        // `LocaleService`) or text.
        let parameters: Vec<String> = variables
            .iter()
            .map(|(name, numeric)| {
                let parameter = function_name(name);
                match (numeric, selectors.contains_key(name)) {
                    (true, _) => format!("{parameter}: i64"),
                    (false, true) => format!("{parameter}: impl Into<String>"),
                    (false, false) => {
                        format!("{parameter}: impl Into<::rustnative_core::i18n::Arg>")
                    }
                }
            })
            .collect();
        let arguments: String = variables
            .iter()
            .map(|(name, numeric)| {
                let parameter = function_name(name);
                if !numeric && selectors.contains_key(name) {
                    format!(".arg({name:?}, {parameter}.into())")
                } else {
                    format!(".arg({name:?}, {parameter})")
                }
            })
            .collect();
        let snake = std::iter::once(id)
            .chain(variables.keys())
            .all(|name| is_snake_case(&function_name(name)));
        let lint = if snake {
            ""
        } else {
            "#[expect(non_snake_case, reason = \"the name is the catalogue's\")]\n"
        };
        let doc = match &message.comment {
            Some(comment) => doc_attribute(comment),
            None => format!("#[doc = {:?}]", format!("`{id}` in locales/{source}.ftl.")),
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(
            out,
            "{doc}
#[must_use]
{lint}pub fn {}({}) -> ::rustnative_core::i18n::Message {{
    ::rustnative_core::i18n::Message::new({id:?}){arguments}
}}
",
            function_name(id),
            parameters.join(", ")
        );
    }
    out
}

/// Reads `locales/*.ftl`, checks the translations, and writes
/// `OUT_DIR/messages.rs`. Run from a build script. Without a `locales`
/// directory or a `rustnative.toml`, Cargo reruns the script on every
/// build, since it watches both: create them (an empty `locales`
/// directory will do) to stop that.
///
/// # Panics
///
/// When a catalogue does not parse or fails a check (see the module
/// documentation) — the build fails with each problem — and when
/// `rustnative.toml` is malformed or the output cannot be written.
pub fn compile_messages() {
    if let Err(error) = Script::from_env().and_then(|script| compile_messages_in(&script)) {
        panic!("{error}");
    }
}

/// [`compile_messages`] for one package and output directory.
pub(crate) fn compile_messages_in(script: &Script) -> Result<(), String> {
    let locales = script.project.join("locales");
    crate::script::watch(&locales);
    crate::script::watch(&script.project.join("rustnative.toml"));
    let source = source_locale(&script.project)?;
    let mut files = Vec::new();
    let mut bundles = BTreeMap::new();
    let mut errors = Vec::new();
    let entries: Vec<PathBuf> = if crate::script::is_dir(&locales) {
        crate::script::files(&locales)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|path| path.parent() == Some(locales.as_path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "ftl"))
            .collect()
    } else {
        Vec::new()
    };
    for path in entries {
        let locale =
            path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let text = crate::script::read_to_string(&path).map_err(|error| error.to_string())?;
        match rustnative_i18n::parse(&text) {
            Ok(bundle) => {
                bundles.insert(locale.clone(), bundle);
            }
            Err(found) => errors.extend(
                found
                    .iter()
                    .map(|error| format!("{}:{}: {}", path.display(), error.line, error.message)),
            ),
        }
        files.push((locale, path));
    }
    let (checked, warnings) = check(&source, &bundles);
    errors.extend(checked);
    for warning in warnings {
        crate::script::warn(&warning);
    }
    if !errors.is_empty() {
        return Err(format!("the message catalogues do not compile:\n{}", errors.join("\n")));
    }
    let generated = generate(&script.project, &source, &files, &bundles);
    crate::script::write(&script.out.join("messages.rs"), generated.as_bytes())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundles(files: &[(&str, &str)]) -> BTreeMap<String, Bundle> {
        files
            .iter()
            .map(|(locale, text)| ((*locale).to_owned(), rustnative_i18n::parse(text).unwrap()))
            .collect()
    }

    #[test]
    fn each_message_becomes_a_function_of_exactly_its_variables() {
        let bundles = bundles(&[(
            "en",
            "# The inbox button.\ninbox-count = { $count ->\n    [one] One\n   *[other] { $count }\n}\ninvited = { $gender ->\n    [feminine] { $name } (her)\n   *[other] { $name }\n}\ntype = Type\n",
        )]);
        let files = vec![("en".to_owned(), PathBuf::from("/p/locales/en.ftl"))];
        let code = generate(Path::new("/p"), "en", &files, &bundles);
        assert!(
            code.contains("#[doc = \"~~~text\\nThe inbox button.\\n~~~\"]\n#[must_use]\n"),
            "{code}"
        );
        assert!(code.contains("pub fn inbox_count(count: i64)"), "{code}");
        assert!(
            code.contains(
                "pub fn invited(gender: impl Into<String>, name: impl Into<::rustnative_core::i18n::Arg>)"
            ),
            "M8: a displayed variable takes a number or text: {code}"
        );
        assert!(code.contains(".arg(\"gender\", gender.into()).arg(\"name\", name)"), "{code}");
        assert!(code.contains("pub fn r#type()"), "a keyword is escaped");
        assert!(
            code.contains(
                "include_str!(::core::concat!(::core::env!(\"CARGO_MANIFEST_DIR\"), \"/locales/en.ftl\"))"
            ),
            "{code}"
        );
    }

    #[test]
    fn a_translation_that_reads_what_its_source_never_passes_is_an_error() {
        let bundles = bundles(&[
            ("en", "hello = Hello, { $name }\nbye = Bye\n"),
            ("pl", "hello = Cześć, { $nick }\nextra = Nadmiar\n"),
        ]);
        let (errors, warnings) = check("en", &bundles);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("`$nick`"), "{errors:?}");
        assert!(warnings.iter().any(|warning| warning.contains("`extra` is not in en.ftl")));
        assert!(warnings.iter().any(|warning| warning.contains("lacks `bye`")));
        let (errors, _) = check("fr", &bundles);
        assert!(errors[0].contains("no locales/fr.ftl"));
    }

    /// A scratch folder of its own for test `name`.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!("rustnative-build-messages-{name}-{}", std::process::id()));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).unwrap();
        }
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// The catalogues `files` as the build would write them, checked: the
    /// build's errors, or the generated module in a crate of its own (with
    /// a stand-in for `rustnative_core::i18n`) and that crate's folder.
    fn build(name: &str, files: &[(&str, &str)]) -> Result<(PathBuf, PathBuf), Vec<String>> {
        let folder = scratch(name);
        let bundles = bundles(files);
        let (errors, _) = check(files[0].0, &bundles);
        if !errors.is_empty() {
            return Err(errors);
        }
        let paths: Vec<(String, PathBuf)> = files
            .iter()
            .map(|(locale, text)| {
                let path = folder.join(format!("{}.ftl", locale.replace('"', "_")));
                std::fs::write(&path, text).unwrap();
                ((*locale).to_owned(), path)
            })
            .collect();
        let code = generate(Path::new("/p"), files[0].0, &paths, &bundles)
            .replace("::rustnative_core::", "crate::");
        let stand_in = "pub mod i18n {
    #[derive(Default)]
    pub struct Catalogues;
    impl Catalogues {
        pub fn parse(_: &str, _: &[(&str, &str)]) -> Result<Self, Vec<String>> { Ok(Self) }
    }
    pub struct Arg;
    impl From<i64> for Arg { fn from(_: i64) -> Self { Self } }
    impl From<String> for Arg { fn from(_: String) -> Self { Self } }
    impl From<&str> for Arg { fn from(_: &str) -> Self { Self } }
    pub struct Message;
    impl Message {
        pub fn new(_: &str) -> Self { Self }
        pub fn arg(self, _: &str, _: impl Into<Arg>) -> Self { self }
    }
}
";
        let crate_root = folder.join("lib.rs");
        std::fs::write(&crate_root, format!("#![deny(warnings)]\n{stand_in}\n{code}")).unwrap();
        Ok((folder, crate_root))
    }

    /// Runs `tool` (`rustc`, `rustdoc`) on `crate_root`; its output when it
    /// fails.
    fn run(tool: &str, folder: &Path, crate_root: &Path, extra: &[&str]) -> Result<(), String> {
        let output = std::process::Command::new(tool)
            .args(["--edition", "2024", "--crate-type", "lib", "--crate-name", "generated"])
            .args(extra)
            .arg(crate_root)
            .current_dir(folder)
            .output()
            .unwrap_or_else(|cause| panic!("running {tool}: {cause}"));
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    fn compiles(folder: &Path, crate_root: &Path) -> Result<(), String> {
        run("rustc", folder, crate_root, &["--emit", "metadata", "--out-dir", "."])
    }

    #[test]
    fn every_message_name_becomes_a_function_rust_accepts() {
        // L2-F17: every Rust keyword, strict and reserved, as a message and
        // as a variable; `self`, `super`, `crate`, and `Self` cannot be raw.
        let keywords = [
            "as",
            "break",
            "const",
            "continue",
            "crate",
            "else",
            "enum",
            "extern",
            "false",
            "fn",
            "for",
            "if",
            "impl",
            "in",
            "let",
            "loop",
            "match",
            "mod",
            "move",
            "mut",
            "pub",
            "ref",
            "return",
            "self",
            "Self",
            "static",
            "struct",
            "super",
            "trait",
            "true",
            "type",
            "unsafe",
            "use",
            "where",
            "while",
            "async",
            "await",
            "dyn",
            "abstract",
            "become",
            "box",
            "do",
            "final",
            "macro",
            "override",
            "priv",
            "typeof",
            "unsized",
            "virtual",
            "yield",
            "try",
            "gen",
            "union",
            "macro_rules",
            "raw",
            "safe",
        ];
        let mut source = String::new();
        for keyword in keywords {
            let line = format!("{keyword} = {{ ${keyword} }} and {{ $other }}\n");
            source.push_str(&line);
        }
        let (folder, crate_root) = build("keywords", &[("en", &source)]).unwrap();
        compiles(&folder, &crate_root).unwrap();
    }

    #[test]
    fn names_that_are_not_snake_case_compile_under_deny_warnings() {
        // L2-F17 (review I3): `non_snake_case` is a warning, so an
        // application built with `-D warnings` failed inside `messages.rs`.
        // The harness allows nothing: each function says so itself, and
        // only where rustc would warn (an unneeded `expect` is a warning
        // too).
        let source = "Hello = Hi { $Name }\nSelf = Me\nself = me\nsnake = { $Name }\nUpper = { $lower }\nplain = { $x } { $count ->\n    [one] One\n   *[other] Many\n}\ndouble--dash = Dash\ntrailing- = T\n";
        let (folder, crate_root) = build("snake", &[("en", source)]).unwrap();
        let code = std::fs::read_to_string(&crate_root).unwrap();
        assert!(!code.contains("allow("), "the harness allows nothing");
        // M8: a displayed variable takes a number (shown by the host's
        // `LocaleService`) or text.
        let uses = "pub fn uses() -> [i18n::Message; 3] {\n    [snake(3), snake(\"Ada\"), plain(2, 1.5_f64.to_string())]\n}\n";
        std::fs::write(&crate_root, code + uses).unwrap();
        compiles(&folder, &crate_root).unwrap();
    }

    #[test]
    fn names_that_become_one_function_are_refused_or_compile() {
        // L2-F17: `inbox-count` and `inbox_count` are one function; so are
        // `$a-b` and `$a_b` in one message; `catalogues` is taken.
        for (case, source) in [
            ("ids", "inbox-count = A\ninbox_count = B\n"),
            ("variables", "m = { $a-b } { $a_b }\n"),
            ("catalogues", "catalogues = Catalogues\n"),
        ] {
            match build(&format!("collide-{case}"), &[("en", source)]) {
                Err(errors) => {
                    assert!(errors.iter().any(|error| error.contains("same")), "{errors:?}");
                }
                Ok((folder, crate_root)) => compiles(&folder, &crate_root).unwrap(),
            }
        }
    }

    #[test]
    fn translator_comments_and_locale_names_never_become_code() {
        // L2-F31: a code fence in a comment is not a doctest, a bare CR
        // does not end a line of the generated module, and a locale named
        // with a quote does not end its string literal.
        let en = "# Shown as:\n# ```\n# compile_error!(\"a translator's comment ran as a doctest\");\n# ```\n# and a bare\rCR.\nhello = Hello\n";
        let (folder, crate_root) =
            build("comments", &[("en", en), ("x\"y", "hello = Hallo\n")]).unwrap();
        compiles(&folder, &crate_root).unwrap();
        run("rustdoc", &folder, &crate_root, &["--test"]).unwrap();
        let code = std::fs::read_to_string(&crate_root).unwrap();
        assert!(
            !code.contains("unwrap_or_default"),
            "a catalogue that fails to parse is not silently empty"
        );
    }
}
