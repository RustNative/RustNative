//! The markup syntax in the CLI: `rustnative expand` and `rustnative fmt`,
//! over both carriers — `.rsx` files and `rsx!` calls in `.rs` files.
//!
//! Both commands link `rustnative-markup`, the same parser and lowering the
//! `rsx!` macro uses, so what `expand` prints is exactly what the compiler
//! sees and what `fmt` accepts is exactly what the compiler accepts.

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{TokenStream, TokenTree};
use quote::quote;
use rustnative_markup::format::{comments, format_markup_within};
use rustnative_markup::{CompileOptions, Markup, compile, lower, parse_markup};

use crate::error::{Error, Result};
use crate::files::Edits;

/// The private wrapper the formatter lowers `.rsx` markup into, so it can
/// tell its own wrappers from `rsx!` calls a developer wrote.
const FORMAT_MARKER: &str = "__rustnative_markup__!";

/// One markup macro call found in Rust source.
#[derive(Debug, Clone)]
pub struct MacroSite {
    /// Byte offset of the macro path's first character.
    pub start: usize,
    /// Byte offset just past its `!`.
    pub bang_end: usize,
    /// Byte offset just past the closing delimiter.
    pub end: usize,
    /// Byte offset just past the opening delimiter.
    pub body_start: usize,
    /// The macro's body.
    pub body: TokenStream,
    /// 1-based line of the call.
    pub line: usize,
    /// Whether a `macro_rules!` body has it and changes it before it is
    /// expanded: a pattern for markup (`$attribute={value}`,
    /// `$(<Label … />)*`), or an argument of another macro there. It need not
    /// be markup before the macro is used.
    pub is_pattern: bool,
}

impl MacroSite {
    /// The markup, or why a pattern cannot be read, which is no error.
    fn markup(&self) -> syn::Result<std::result::Result<Markup, syn::Error>> {
        match parse_markup(self.body.clone()) {
            Err(why) if self.is_pattern => Ok(Err(why)),
            read => read.map(Ok),
        }
    }
}

/// Where in a `macro_rules!` a group of tokens stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Within {
    /// In none.
    Nothing,
    /// In what one is replaced with.
    Body,
    /// In the arguments of another macro there.
    Arguments,
}

/// Whether a `$` is in `tokens`, at any depth.
fn has_dollar(tokens: &TokenStream) -> bool {
    let mut pending = vec![tokens.clone()];
    while let Some(stream) = pending.pop() {
        for token in stream {
            match token {
                TokenTree::Punct(punct) if punct.as_char() == '$' => return true,
                TokenTree::Group(group) => pending.push(group.stream()),
                _ => {}
            }
        }
    }
    false
}

/// Every call of a macro whose last path segment is `name` in `source`.
///
/// # Errors
///
/// The source does not tokenize.
pub fn macro_sites(source: &str, name: &str) -> Result<Vec<MacroSite>> {
    let tokens = TokenStream::from_str(source)
        .map_err(|error| Error::Usage(format!("the file does not tokenize: {error}")))?;
    let mut sites = Vec::new();
    find_sites(tokens, name, &mut sites);
    sites.sort_by_key(|site| site.start);
    Ok(sites)
}

/// Collects the calls of macro `name` in `tokens`, at any depth. A loop
/// over pending groups, not a recursion: a file nested deeper than any
/// stack is walked like any other (U32 fix round 1, M4); a call's body is
/// left to [`parse_markup`], which bounds it. What a `macro_rules!` matches
/// is no call: it stands for the very tokens a caller writes.
fn find_sites(tokens: TokenStream, name: &str, sites: &mut Vec<MacroSite>) {
    let is_punct = |token: Option<&TokenTree>, character| matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == character);
    let mut pending = vec![(tokens, Within::Nothing)];
    while let Some((stream, within)) = pending.pop() {
        let tokens: Vec<TokenTree> = stream.into_iter().collect();
        for (index, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else { continue };
            let called = (index >= 2 && is_punct(tokens.get(index - 1), '!'))
                .then(|| &tokens[index - 2])
                .and_then(|token| match token {
                    TokenTree::Ident(called) => Some(called),
                    _ => None,
                });
            if called.is_none_or(|called| called != name) {
                // `macro_rules! name { (matched) => { body } … }`.
                let defines = index >= 3
                    && is_punct(tokens.get(index - 2), '!')
                    && matches!(&tokens[index - 3], TokenTree::Ident(ident) if ident == "macro_rules");
                if defines {
                    let body = if within == Within::Arguments { within } else { Within::Body };
                    let arms: Vec<TokenTree> = group.stream().into_iter().collect();
                    for (index, arm) in arms.iter().enumerate() {
                        if let TokenTree::Group(arm) = arm {
                            let matched = is_punct(arms.get(index + 1), '=')
                                && is_punct(arms.get(index + 2), '>');
                            if !matched {
                                pending.push((arm.stream(), body));
                            }
                        }
                    }
                    continue;
                }
                let passed = called.is_some() && within != Within::Nothing;
                pending.push((group.stream(), if passed { Within::Arguments } else { within }));
                continue;
            }
            // Walk back over a leading path (`::rustnative_core::rsx!`).
            let mut first = index - 2;
            while first >= 2
                && matches!(&tokens[first - 1], TokenTree::Punct(p) if p.as_char() == ':')
                && matches!(&tokens[first - 2], TokenTree::Punct(p) if p.as_char() == ':')
            {
                if first >= 3 && matches!(&tokens[first - 3], TokenTree::Ident(_)) {
                    first -= 3;
                } else {
                    first -= 2;
                    break;
                }
            }
            let start_span = tokens[first].span();
            sites.push(MacroSite {
                start: start_span.byte_range().start,
                end: group.span_close().byte_range().end,
                bang_end: tokens[index - 1].span().byte_range().end,
                body_start: group.span_open().byte_range().end,
                is_pattern: match within {
                    Within::Nothing => false,
                    Within::Body => has_dollar(&group.stream()),
                    Within::Arguments => true,
                },
                body: group.stream(),
                line: start_span.start().line,
            });
        }
    }
}

/// Lets proc-macro2 forget the text this thread has lexed (its span
/// source map keeps every file otherwise, L2-F26). Every span made before
/// it becomes invalid, so the caller must hold none: call it between whole
/// operations, as [`format_files`] does between files.
pub fn forget_lexed_text() {
    proc_macro2::extra::invalidate_current_thread_spans();
}

/// Pretty-prints an expression.
fn pretty(expression: &TokenStream) -> String {
    let file: std::result::Result<syn::File, _> =
        syn::parse2(quote!(fn __expansion() { #expression }));
    let Ok(file) = file else { return expression.to_string() };
    let text = prettyplease::unparse(&file);
    // Drop the wrapper function's first and last lines and one level of
    // indentation.
    let lines: Vec<&str> = text.lines().collect();
    let inner = lines.get(1..lines.len().saturating_sub(1)).unwrap_or(&[]);
    inner
        .iter()
        .map(|line| line.strip_prefix("    ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What `rustnative expand <file>` prints: the builder form of every markup
/// tree in `path`, in source order. A `macro_rules!` body can hold what
/// cannot be read before the macro is used; that is said in its place, and
/// why.
///
/// # Errors
///
/// The file cannot be read, does not compile as `.rsx`, or holds markup
/// that does not lower.
pub fn expand_file(path: &Path) -> Result<String> {
    let source = read(path)?;
    let lowered_source = if is_rsx(path) { compile_rsx(path, &source, None)? } else { source };
    let mut out = String::new();
    for site in macro_sites(&lowered_source, "rsx")? {
        let shown = match site.markup() {
            Ok(Ok(markup)) => lower(&markup).map(|lowered| pretty(&lowered)),
            Ok(Err(why)) => Ok(format!("// in a macro's body, and not expanded: {why}")),
            Err(error) => Err(error),
        }
        .map_err(|error| Error::Usage(format!("{}:{}: {error}", path.display(), site.line)))?;
        let _ = write!(out, "// {}:{}\n{shown}\n\n", path.display(), site.line);
    }
    if out.is_empty() {
        let _ = writeln!(out, "// {}: no markup", path.display());
    }
    Ok(out)
}

/// The folder of the crate `path` is in: the nearest one above it with a
/// `Cargo.toml`.
#[must_use]
pub fn crate_folder(path: &Path) -> Option<&Path> {
    path.ancestors().find(|folder| folder.join("Cargo.toml").is_file())
}

/// The vocabulary the build of the crate at `project` compiles its class
/// strings with: the default theme with the project's style file over it,
/// wherever `rustnative.toml` says that is.
///
/// # Errors
///
/// The style file cannot be read or does not compile, at its position.
pub fn vocabulary(project: &Path) -> Result<rustnative_style::Vocabulary> {
    let Some(path) = rustnative_build::styles::style_file(project).map_err(Error::usage)? else {
        return Ok(rustnative_style::Vocabulary::defaults());
    };
    let source = read(&path)?;
    rustnative_style::Vocabulary::with_style_file(&source).map_err(|errors| {
        Error::Usage(
            errors
                .iter()
                .map(|error| {
                    let (line, column) = error.line_column(&source);
                    format!("{}:{line}:{column}: {}", path.display(), error.message)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })
}

/// What `rustnative expand --classes`/`--styles` prints: each declaration
/// the input lowers to, and the typed value it resolves to against the
/// project's vocabulary.
///
/// # Errors
///
/// The style file or the input does not compile.
pub fn expand_style(here: &Path, input: &str, classes: bool) -> Result<String> {
    let vocabulary = vocabulary(crate_folder(here).unwrap_or(here))?;
    let lowered = if classes {
        vocabulary.resolve_classes(input)
    } else {
        vocabulary.resolve_declarations(input)
    };
    let declarations = lowered.map_err(|errors| {
        Error::Usage(
            errors.iter().map(|error| error.message.clone()).collect::<Vec<_>>().join("\n"),
        )
    })?;
    let tokens = vocabulary.token_table();
    let mut out = String::new();
    for declaration in declarations {
        let resolved = tokens.resolve(&declaration.declaration.value);
        match resolved {
            Some(value) if value != declaration.declaration.value => {
                let _ = writeln!(out, "{declaration}  /* = {value} */");
            }
            _ => {
                let _ = writeln!(out, "{declaration}");
            }
        }
    }
    Ok(out)
}

/// Every `.rsx` file, and every `.rs` file containing `rsx!`, under `src`.
#[must_use]
pub fn project_files(src: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![src.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if is_rsx(&path)
                || (path.extension().is_some_and(|extension| extension == "rs")
                    && std::fs::read_to_string(&path).is_ok_and(|text| text.contains("rsx!")))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn is_rsx(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rsx")
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path)
        .map(|text| text.replace("\r\n", "\n"))
        .map_err(|cause| Error::Io { what: format!("read {}", path.display()), cause })
}

fn src_root(path: &Path) -> PathBuf {
    path.ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "src"))
        .map_or_else(
            || path.parent().map_or_else(PathBuf::new, Path::to_path_buf),
            Path::to_path_buf,
        )
}

fn compile_rsx(path: &Path, source: &str, wrapper: Option<&str>) -> Result<String> {
    let options = CompileOptions {
        source_path: path.to_path_buf(),
        src_root: src_root(path),
        wrapper: wrapper.map(str::to_owned),
    };
    compile(source, &options).map(|output| output.code).map_err(|errors| {
        Error::Usage(
            errors
                .iter()
                .map(|error| {
                    format!("{}:{}:{}: {}", path.display(), error.line, error.column, error.message)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })
}

/// What `rustnative fmt` does with `files`: formats each and replaces it
/// whole, or with `check` only looks whether it would change.
///
/// A file that cannot be formatted, for whatever reason, is left as it is
/// and keeps nothing from the others.
///
/// # Errors
///
/// Which files could not be formatted and why, and with `check` which would
/// change; or `rustfmt` is not there, which is no fault of any file.
pub fn format_files(files: &[PathBuf], check: bool, edits: Edits) -> Result<()> {
    format_each(files, check, edits, format_file)
}

/// [`format_files`] with the formatter `format`.
fn format_each(
    files: &[PathBuf],
    check: bool,
    edits: Edits,
    format: impl Fn(&Path) -> Result<String>,
) -> Result<()> {
    let mut failed = Vec::new();
    let mut unformatted = Vec::new();
    for file in files {
        // A panic is the formatter's own fault, and no more a reason to
        // leave the other files.
        let outcome = rustnative_core::panic::catch(true, || {
            let formatted = format(file)?;
            let current = std::fs::read_to_string(file)
                .map_err(|cause| Error::Io { what: format!("read {}", file.display()), cause })?;
            if formatted == current {
                return Ok(());
            }
            if check {
                unformatted.push(file.display().to_string());
            } else if edits.write(file, formatted)? {
                println!("Formatted {}", file.display());
            }
            Ok(())
        });
        // Nothing lexed from the file outlives its turn, so proc-macro2's
        // per-thread source map may forget it: a project of many files costs
        // one file's map, not all of them (L2-F26).
        forget_lexed_text();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error @ Error::ToolMissing { .. })) => return Err(error),
            Ok(Err(error)) => failed.push(error.to_string()),
            Err(payload) => failed.push(format!(
                "{}: the formatter panicked, which is a fault of its own: {}",
                file.display(),
                rustnative_core::panic::panic_message(&*payload)
            )),
        }
    }
    let mut said = Vec::new();
    if !failed.is_empty() {
        said.push(format!("could not be formatted, and left as it is:\n  {}", failed.join("\n  ")));
    }
    if !unformatted.is_empty() {
        said.push(format!("not formatted:\n  {}", unformatted.join("\n  ")));
    }
    if said.is_empty() { Ok(()) } else { Err(Error::Usage(said.join("\n"))) }
}

/// `error`, about the file at `path`, which it does not name.
fn in_file(path: &Path, error: Error) -> Error {
    match error {
        Error::Usage(message) => Error::Usage(format!("{}: {message}", path.display())),
        other => other,
    }
}

/// Formats one file's markup — and, for a `.rsx` file, its Rust through
/// `rustfmt` — returning the formatted text, in the file's own line
/// endings (those of its first line, as `rustfmt` decides).
///
/// Every comment in the file is in the result: the formatter carries
/// them, and a result that lost one is refused rather than returned.
///
/// An `rsx!` in the body of a `macro_rules!` that is no markup before the
/// macro is used, as it has a `$` in it or is an argument of another macro,
/// stays as it is, but for line endings where a file mixes them. One that is
/// markup is formatted like any other, and one with neither that is none is
/// an error like any other: it is expanded as it stands. In a `.rsx` file no
/// such pattern stands: its compiler reads macro bodies too and refuses the
/// file, as a build does.
///
/// # Errors
///
/// The file does not read, compile, or format, or formatting would drop
/// a comment (the error names its line).
pub fn format_file(path: &Path) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|cause| Error::Io { what: format!("read {}", path.display()), cause })?;
    format_text(path, &raw)
}

/// [`format_file`] over the text `raw` of the file at `path`.
fn format_text(path: &Path, raw: &str) -> Result<String> {
    let source = raw.replace("\r\n", "\n");
    let formatted = if is_rsx(path) {
        format_rsx(path, &source)?
    } else {
        format_macro_calls(&source, "rsx", false).map_err(|error| in_file(path, error))?
    };
    keeps_comments(path, &source, &formatted)?;
    let crlf =
        raw.split('\n').next().is_some_and(|line| line.len() < raw.len() && line.ends_with('\r'));
    Ok(if crlf { formatted.replace('\n', "\r\n") } else { formatted })
}

/// Fails, naming the line, when `formatted` lacks a comment `source` has,
/// or has one more often than `source` does.
fn keeps_comments(path: &Path, source: &str, formatted: &str) -> Result<()> {
    // Indentation inside a block comment may change; its words may not.
    let key = |text: &str| text.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    let mut kept: Vec<String> =
        comments(formatted).unwrap_or_default().iter().map(|comment| key(comment.text)).collect();
    for comment in comments(source).unwrap_or_default() {
        if let Some(index) = kept.iter().position(|text| *text == key(comment.text)) {
            kept.swap_remove(index);
        } else {
            let line = source.get(..comment.start).unwrap_or_default().matches('\n').count() + 1;
            return Err(Error::Usage(format!(
                "{}:{line}: formatting would drop the comment `{}`; the file is left as it is",
                path.display(),
                comment.text.lines().next().unwrap_or_default()
            )));
        }
    }
    if let Some(extra) = kept.first() {
        return Err(Error::Usage(format!(
            "{}: formatting would duplicate the comment `{}`; the file is left as it is",
            path.display(),
            extra.lines().next().unwrap_or_default()
        )));
    }
    Ok(())
}

/// Formats every `name!` call's body in `source`. With `unwrap`, a call is
/// replaced by its formatted markup alone (the `.rsx` formatter's private
/// wrapper, and any context it inserted, disappear).
#[allow(
    clippy::string_slice,
    reason = "a site starts and ends at token spans; the rest are `find` positions of ASCII `\\n` and `!`"
)]
fn format_macro_calls(source: &str, name: &str, unwrap: bool) -> Result<String> {
    let sites = macro_sites(source, name)?;
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for site in sites {
        let markup =
            site.markup().map_err(|error| Error::Usage(format!("line {}: {error}", site.line)))?;
        // Copied with the text up to the next one.
        let Ok(markup) = markup else { continue };
        out.push_str(&source[cursor..site.start]);
        // The line as written so far: an earlier call may end on it.
        let line = out[out.rfind('\n').map_or(0, |index| index + 1)..].to_owned();
        let indent = line.chars().take_while(|c| *c == ' ').count();
        let body = site.body_start..site.end.saturating_sub(1);
        if unwrap {
            let column = line.chars().count();
            let markup = Markup { context: None, root: markup.root };
            let text = format_markup_within(&markup, source, body, column.max(indent));
            out.push_str(&text);
            // A `//` comment at its end would swallow what follows the markup.
            let ends_in_line_comment = comments(&text).is_some_and(|all| {
                all.last().is_some_and(|last| {
                    last.text.starts_with("//") && last.end >= text.trim_end().len()
                })
            });
            if ends_in_line_comment && !source[site.end..].starts_with('\n') {
                let _ = write!(out, "\n{}", " ".repeat(indent));
            }
        } else {
            let pad = " ".repeat(indent);
            // Between the `!` and the delimiter only comments may stand.
            let mut prefix = source[site.start..site.bang_end].to_owned();
            let mut on_line_comment = false;
            for comment in comments(&source[site.bang_end..site.body_start - 1]).unwrap_or_default()
            {
                if on_line_comment {
                    prefix.push('\n');
                    prefix.push_str(&pad);
                } else {
                    prefix.push(' ');
                }
                prefix.push_str(comment.text);
                on_line_comment = comment.text.starts_with("//");
            }
            let text = format_markup_within(&markup, source, body, indent + 4);
            // The delimiter the developer chose stays: `rsx!(…)` can head
            // a method chain where `rsx! {…}` cannot (L10-F18).
            let (open, close) = match source.as_bytes().get(site.end.saturating_sub(1)) {
                Some(b')') => ("(", ")"),
                Some(b']') => ("[", "]"),
                _ => (" {", "}"),
            };
            // A `//` comment would swallow the delimiter.
            let open = if on_line_comment {
                format!("\n{pad}{}", open.trim_start())
            } else {
                open.to_owned()
            };
            let _ = write!(out, "{prefix}{open}\n{pad}    {text}\n{pad}{close}");
        }
        cursor = site.end;
    }
    out.push_str(&source[cursor..]);
    Ok(out)
}

/// Formats a `.rsx` file to its fixed point. `rustfmt` lays out the Rust
/// around markup by the markup's length as written, which the markup
/// formatter then changes (`<A></A>` becomes `<A />`), so one pass can
/// leave a layout the next pass changes.
fn format_rsx(path: &Path, source: &str) -> Result<String> {
    let mut text = format_rsx_once(path, source)?;
    for _ in 0..3 {
        let next = format_rsx_once(path, &text)?;
        if next == text {
            return Ok(text);
        }
        text = next;
    }
    Err(Error::Usage(format!(
        "{}: formatting does not settle (four passes, each different); the file is left as it is",
        path.display()
    )))
}

fn format_rsx_once(path: &Path, source: &str) -> Result<String> {
    let lowered = compile_rsx(path, source, Some(FORMAT_MARKER))?;
    let formatted_rust = rustfmt(&lowered)
        .and_then(|formatted| with_markup_of(&lowered, &formatted))
        .map_err(|error| in_file(path, error))?;
    let marker_name = FORMAT_MARKER.trim_end_matches('!');
    let mut with_markup = format_macro_calls(&formatted_rust, marker_name, true)
        .map_err(|error| in_file(path, error))?;
    // Markup inside a braced expression of other markup is copied with
    // that expression, wrapper and all: unwrap again until none is left.
    while with_markup.contains(FORMAT_MARKER) {
        let next = format_macro_calls(&with_markup, marker_name, true)
            .map_err(|error| in_file(path, error))?;
        if next == with_markup {
            return Err(Error::Usage(format!(
                "{}: the formatter could not unwrap its own markup wrapper",
                path.display()
            )));
        }
        with_markup = next;
    }
    // `rsx!` calls the developer wrote in the `.rsx` file are formatted too.
    format_macro_calls(&with_markup, "rsx", false).map_err(|error| in_file(path, error))
}

/// `formatted`, which `rustfmt` made of `source`, with every call that holds
/// markup as `source` has it. `rustfmt` cannot read such a call and moves its
/// lines, those inside a string too, which changes what the program shows.
/// The markup formatter lays the call out afterwards.
#[expect(clippy::string_slice, reason = "a call starts and ends at token spans")]
fn with_markup_of(source: &str, formatted: &str) -> Result<String> {
    let (before, after) = (outermost_calls(source)?, outermost_calls(formatted)?);
    let code = |text: &str, site: &MacroSite| -> Vec<char> {
        let body = text.get(site.body_start..site.end.saturating_sub(1)).unwrap_or_default();
        body.chars().filter(|character| !character.is_whitespace()).collect()
    };
    let paired = before.len() == after.len()
        && before.iter().zip(&after).all(|(old, new)| code(source, old) == code(formatted, new));
    if !paired {
        return Err(Error::Usage(
            "`rustfmt` changed markup, not only its layout; the file is left as it is".to_owned(),
        ));
    }
    let mut out = String::with_capacity(formatted.len());
    let mut cursor = 0;
    for (old, new) in before.iter().zip(&after) {
        out.push_str(&formatted[cursor..new.start]);
        out.push_str(&source[old.start..old.end]);
        cursor = new.end;
    }
    out.push_str(&formatted[cursor..]);
    Ok(out)
}

/// The calls in `source` that hold markup, the formatter's own and those a
/// developer wrote, without the ones inside another.
fn outermost_calls(source: &str) -> Result<Vec<MacroSite>> {
    let mut calls = macro_sites(source, FORMAT_MARKER.trim_end_matches('!'))?;
    calls.extend(macro_sites(source, "rsx")?);
    calls.sort_by_key(|call| call.start);
    let mut end = 0;
    calls.retain(|call| {
        let outermost = call.start >= end;
        end = end.max(call.end);
        outermost
    });
    Ok(calls)
}

fn rustfmt(source: &str) -> Result<String> {
    use std::io::Write as _;
    let mut command = std::process::Command::new("rustfmt");
    command
        .args(["--edition", "2024", "--emit", "stdout"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(|cause| {
        crate::toolchain::start_error("rustfmt", "rustup component add rustfmt", &command, cause)
    })?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(source.as_bytes())
            .map_err(|cause| Error::Io { what: "feed rustfmt".to_owned(), cause })?;
    }
    let output = child
        .wait_with_output()
        .map_err(|cause| Error::Io { what: "run rustfmt".to_owned(), cause })?;
    if !output.status.success() {
        return Err(Error::Usage(format!(
            "rustfmt could not format the file:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"))
}

#[cfg(test)]
mod laws;

#[cfg(test)]
mod tests {
    use super::*;
    use proc_macro2::Group;

    // L2-F26, the CLI part: `rustnative fmt` lets proc-macro2 forget each
    // file once it is formatted, so a run over a project keeps one file's
    // source map, not every file's.
    #[test]
    fn forgetting_lexed_text_clears_this_threads_source_map() {
        let earlier = TokenStream::from_str("before").expect("lexes").into_iter().next();
        let earlier = earlier.expect("one token").span();
        assert_eq!(earlier.start().line, 1);
        forget_lexed_text();
        let forgotten = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| earlier.start()));
        assert!(forgotten.is_err(), "the source map still holds the text");
        assert_eq!(
            TokenStream::from_str("after")
                .expect("lexes")
                .into_iter()
                .next()
                .map(|t| t.span().start().line),
            Some(1),
            "lexing goes on as before"
        );
    }

    // U32 fix round 1, M4: a file nested past any stack is walked, and its
    // markup goes through the bounded parser.
    #[test]
    fn markup_nested_past_the_bound_is_an_error_for_fmt_and_expand() {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                let depth = 10_000;
                let deep_rust =
                    format!("fn f() -> u8 {{ {}1{} }}\n", "(".repeat(depth), ")".repeat(depth));
                assert!(macro_sites(&deep_rust, "rsx").expect("lexes").is_empty());
                let deep_markup = format!(
                    "fn f() -> Node {{ rsx! {{ <Label key=\"l\" text={{{}1{}}} /> }} }}\n",
                    "(".repeat(depth),
                    ")".repeat(depth)
                );
                let error = format_macro_calls(&deep_markup, "rsx", false).expect_err("too deep");
                assert!(error.to_string().contains("nested too deeply"), "{error}");
            })
            .expect("spawns")
            .join()
            .expect("no overflow");
    }

    fn scratch(name: &str, contents: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rustnative-markup-{name}-{}", std::process::id()));
        let src = directory.join("src");
        std::fs::create_dir_all(&src).expect("dirs");
        let path = src.join(name);
        std::fs::write(&path, contents).expect("write");
        path
    }

    #[test]
    fn expand_prints_the_builder_form_of_both_carriers() {
        let rs =
            scratch("view.rs", "fn v() -> Node { rsx! { <Label key=\"a\" text=\"Hi\" /> } }\n");
        let expanded = expand_file(&rs).expect("expands");
        assert!(
            expanded
                .contains("::rustnative_core::Node::label_with_layout(\"a\", \"Hi\", __layout)"),
            "{expanded}"
        );

        let rsx =
            scratch("screen.rsx", "fn v() -> Node {\n    <Button key=\"b\" text=\"Go\" />\n}\n");
        let expanded = expand_file(&rsx).expect("expands");
        assert!(expanded.contains("button_with_layout(\"b\", \"Go\", __layout)"), "{expanded}");
        assert!(expanded.contains("screen.rsx:2"), "{expanded}");
    }

    // Whatever is wrong with one file, the others have their turn.
    #[test]
    fn a_file_the_formatter_panics_on_keeps_nothing_from_the_others() {
        let folder =
            std::env::temp_dir().join(format!("rustnative-fmt-each-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let files = ["a.rs", "b.rs", "c.rs"].map(|name| folder.join(name));
        for file in &files {
            std::fs::write(file, "old").unwrap();
        }
        let format = |path: &Path| {
            assert!(!path.ends_with("b.rs"), "on purpose");
            Ok("new".to_owned())
        };
        let error = format_each(&files, false, Edits::default(), format).unwrap_err().to_string();
        let texts = files.each_ref().map(|file| std::fs::read_to_string(file).unwrap());
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(texts, ["new", "old", "new"]);
        assert!(error.contains("b.rs: the formatter panicked"), "{error}");
        assert!(!error.contains("a.rs") && !error.contains("c.rs"), "{error}");
    }

    #[test]
    fn fmt_lays_out_markup_in_an_rs_file() {
        let rs = scratch(
            "long.rs",
            "fn v() -> Node {\n    rsx! { <Column key=\"root\"><Label key=\"a\" text=\"A\" /><Label key=\"b\" text=\"B\" /></Column> }\n}\n",
        );
        let formatted = format_file(&rs).expect("formats");
        assert_eq!(
            formatted,
            "fn v() -> Node {\n    rsx! {\n        <Column key=\"root\">\n            <Label key=\"a\" text=\"A\" />\n            <Label key=\"b\" text=\"B\" />\n        </Column>\n    }\n}\n"
        );
    }

    #[test]
    fn fmt_formats_an_rsx_files_rust_and_markup_together() {
        let rsx = scratch(
            "tidy.rsx",
            "fn v( ) -> Node {\n  let x=1;\n    <Column key=\"root\"><Label key=\"a\" text={x.to_string()} /></Column>\n}\n",
        );
        let formatted = format_file(&rsx).expect("formats");
        assert!(
            formatted.contains("fn v() -> Node {\n    let x = 1;\n"),
            "rustfmt ran: {formatted}"
        );
        assert!(formatted.contains("<Column key=\"root\">\n        <Label key=\"a\" text={x.to_string()} />\n    </Column>"), "{formatted}");
        assert!(!formatted.contains(FORMAT_MARKER), "the private wrapper is gone: {formatted}");
        // Formatting is idempotent.
        std::fs::write(&rsx, &formatted).expect("write");
        assert_eq!(format_file(&rsx).expect("formats again"), formatted);
    }

    /// Macros whose bodies hold what is no markup yet, laid out as no
    /// formatter would.
    const PATTERNS: [&str; 4] = [
        // U51: `249fa09`, the suite of every attribute.
        r#"macro_rules! layout {
    ($attribute:ident in $values:expr) => {
        for value in $values {
            same(&rsx!  {<Label key="n"   text="" $attribute={value}/>  /* as is */ });
        }
    };
}
"#,
        // A repetition, by another path and in other delimiters.
        r#"macro_rules! rows {
    ($($key:literal)*) => { $crate::rsx!(<Column key="c">$(<Label key=$key  text="" />)*</Column>) };
    ($($child:tt)+) => ($(rsx! [ <Row key="r">$child</Row >   ];)+);
}
"#,
        // A macro that defines one, whose name is the outer one's to choose.
        r#"macro_rules! outer {
    ($name:ident, $d:tt) => {
        macro_rules! $name { ($d element:ident) => {{ rsx! {<$d element key="e"  />} }}; }
        macro_rules! inner {
            ($d($d rest:tt)*) => { vec![{ rsx!{ <Label $d($d rest)*  /> } }] };
        }
    };
}
"#,
        // A name of its own, as `rsx!`'s is.
        "macro_rules! rsx { ($($t:tt)*) => { $crate::markup::rsx! {   $($t)*   } }; }\n",
    ];

    const UNTIDY: &str = "fn v() -> Node { rsx! { <Label key=\"a\"   text=\"A\" /> } }\n";
    const TIDY: &str = "fn v() -> Node { rsx! {\n    <Label key=\"a\" text=\"A\" />\n} }\n";

    #[test]
    fn fmt_leaves_what_is_no_markup_yet_in_a_macros_body_as_it_is() {
        for (index, pattern) in PATTERNS.into_iter().enumerate() {
            let name = format!("pattern-{index}.rs");
            let formatted = |text: &str| format_file(&scratch(&name, text)).expect("formats");
            assert_eq!(formatted(pattern), pattern);
            // The rest of the file is formatted all the same.
            let around = format!("{UNTIDY}{pattern}{UNTIDY}");
            assert_eq!(formatted(&around), format!("{TIDY}{pattern}{TIDY}"));
            let crlf = pattern.replace('\n', "\r\n");
            assert_eq!(formatted(&crlf), crlf);
        }
    }

    #[test]
    fn fmt_formats_markup_in_a_macros_body_and_changes_it_no_more() {
        let source = "macro_rules! label {
    ($text:expr, $($rest:tt)*) => {
        $crate::rsx! { <Label key=\"a\"   text={$text} /> };
        rsx! { <Label key=\"a\"   $($rest)* /> };
    };
}
";
        let formatted = format_file(&scratch("body.rs", source)).expect("formats");
        assert_eq!(
            formatted,
            "macro_rules! label {
    ($text:expr, $($rest:tt)*) => {
        $crate::rsx! {
            <Label key=\"a\" text={$text} />
        };
        rsx! { <Label key=\"a\"   $($rest)* /> };
    };
}
"
        );
        assert_eq!(format_file(&scratch("body.rs", &formatted)).expect("again"), formatted);
    }

    #[test]
    fn fmt_and_expand_refuse_what_is_no_markup_outside_a_macros_body() {
        let pattern = PATTERNS[0];
        let bad = "rsx! { <Label key=\"n\" $attribute={value} /> }";
        for (source, line) in [
            (format!("fn v() -> Node {{ {bad} }}\n"), 1),
            // Beside a macro's body, before and after it.
            (format!("{pattern}fn v() -> Node {{ {bad} }}\n"), 8),
            (format!("fn v() -> Node {{ {bad} }}\n{pattern}"), 1),
            // What a macro is given is no body of one.
            (format!("same!({{ {bad} }});\n"), 1),
            (format!("macro_rules!{{ {bad} }}\n"), 1),
        ] {
            let path = scratch("outside.rs", &source);
            let error = format_file(&path).expect_err(&source).to_string();
            assert!(error.contains(&format!("line {line}: expected an attribute")), "{error}");
            let error = expand_file(&path).expect_err(&source).to_string();
            assert!(error.contains(&format!("outside.rs:{line}: expected an attr")), "{error}");
        }
    }

    // U51k third review 8: with no `$` in it nothing of it changes before it
    // is expanded, so the mistake was a person's, and was passed over.
    #[test]
    fn fmt_and_expand_refuse_a_mistake_in_a_macros_body() {
        let bad = "rsx! { <Label key=\"n\" text=\"A\" > }";
        for (source, line) in [
            (format!("macro_rules! m {{ () => {{ {bad} }}; }}\n"), 1),
            (format!("macro_rules! m {{\n($a:expr) => {{ $a;\n{bad} }}; }}\n"), 3),
            // As often as it is wanted, and as it stands.
            (format!("macro_rules! m {{ ($($a:expr)*) => {{ $($a;\n{bad})* }}; }}\n"), 2),
            // In a macro it defines, which is no argument.
            (
                format!(
                    "macro_rules! m {{ () => {{ macro_rules! n {{ () => {{ {bad} }} }} }} }}\n"
                ),
                1,
            ),
        ] {
            let path = scratch("mistake.rs", &source);
            let error = format_file(&path).expect_err(&source).to_string();
            assert!(error.contains(&format!("line {line}: ")), "{error}");
            let error = expand_file(&path).expect_err(&source).to_string();
            assert!(error.contains(&format!("mistake.rs:{line}: ")), "{error}");
        }
    }

    #[test]
    fn fmt_leaves_what_a_macro_matches_or_passes_on_as_it_is() {
        let matched =
            "macro_rules! m { (rsx! { <Label key=\"a\"   text=\"A\"></Label> }) => {}; }\n";
        let words = "macro_rules! m { (rsx! { any words }) => {}; ($a:expr) => {}; }\n";
        let passed = "macro_rules! m { () => { other! { ({ rsx! { any words } }) } }; }\n";
        let inner = "macro_rules! m { () => { other! { macro_rules! n { () => { rsx! { any words } }; } } }; }\n";
        for source in [matched, words, passed, inner] {
            assert_eq!(format_file(&scratch("other.rs", source)).expect("formats"), source);
            expand_file(&scratch("other.rs", source)).expect(source);
        }
    }

    // U51k third review 8: every mistake was "no markup before the macro is
    // used", also of what is markup and cannot be right in any use.
    #[test]
    fn expand_names_the_mistake_in_a_macros_body_that_is_markup() {
        let twice = |text: &str| {
            let markup = format!("<Label key=\"a\" key=\"b\" text={text} />");
            format!("macro_rules! m {{ ($a:expr) => {{\nrsx! {{ {markup} }} }}; }}\n")
        };
        let expanded = expand_file(&scratch("twice.rs", &twice("{$a}"))).expect("a pattern");
        assert!(expanded.contains("twice.rs:2\n// in a macro's body, and not expanded: "));
        assert!(expanded.contains("`key`") && !expanded.contains("no markup"), "{expanded}");
        let error = expand_file(&scratch("twice.rs", &twice("\"A\""))).expect_err("a mistake");
        assert!(error.to_string().contains("twice.rs:2: "), "{error}");
        assert!(error.to_string().contains("`key`"), "{error}");
    }

    #[test]
    fn expand_says_where_a_macros_body_holds_no_markup_yet() {
        let source = format!("{}{UNTIDY}", PATTERNS[0]);
        let expanded = expand_file(&scratch("patterns.rs", &source)).expect("expands");
        let shown = "patterns.rs:4\n// in a macro's body, and not expanded: expected an attribute";
        assert!(expanded.contains(shown), "{expanded}");
        assert!(expanded.contains("patterns.rs:8\n"), "{expanded}");
        assert!(expanded.contains("label_with_layout(\"a\", \"A\""), "{expanded}");
    }

    const COMMENTED: &str = "fn v() -> Node {
    rsx! {
        // leading
        <Column key=\"root\" // after the name
            /* before gap */ gap=8>
            // first child
            <Label key=\"a\" text=\"A\" /> // trailing a

            /* block */
            <>
                // in a fragment
                <Label key=\"f\" text=\"F\" />
            </>

            if true {
                <Label key=\"b\" text=\"B\" />
                // end of then
            } else {
                // only else
            }
            {item /* inside the expression */}
            {other // after the expression
            }
            // before the close
        </Column>
        // after the root
    }
}
";

    pub(super) fn comment_texts(source: &str) -> Vec<String> {
        let mut texts: Vec<String> = rustnative_markup::format::comments(source)
            .expect("tokenizes")
            .into_iter()
            .map(|comment| comment.text.to_owned())
            .collect();
        texts.sort();
        texts
    }

    // L2-F3, L10-F1
    #[test]
    fn fmt_keeps_every_comment_in_markup() {
        let rs = scratch("commented.rs", COMMENTED);
        let formatted = format_file(&rs).expect("formats");
        assert_eq!(comment_texts(&formatted), comment_texts(COMMENTED), "{formatted}");
        assert!(formatted.contains("<Label key=\"a\" text=\"A\" /> // trailing a"), "{formatted}");
        assert!(
            formatted.contains(
                "// trailing a

"
            ),
            "the blank line stays: {formatted}"
        );
        // A blank line before an `if` child stays too (review I3).
        assert!(formatted.contains("</>\n\n            if true {"), "{formatted}");
        // A line comment after a braced expression never swallows its `}`
        // (review I2).
        assert!(formatted.contains("{other} // after the expression\n"), "{formatted}");
        std::fs::write(&rs, &formatted).expect("write");
        assert_eq!(format_file(&rs).expect("formats again"), formatted);
    }

    // The formatter is not known to lose a comment, so it is told that one is
    // lost. That `format_file` asks at all, the compiler holds: the function
    // has no other caller, and dead code is an error.
    #[test]
    fn a_result_that_lost_or_doubled_a_comment_is_refused() {
        let path = Path::new("notes.rs");
        let source = "fn v() {\n    // one\n    a();\n    /* two\n       lines */\n}\n";
        let said = |formatted: &str| {
            keeps_comments(path, source, formatted).err().map(|error| error.to_string())
        };
        assert_eq!(said(source), None);
        // Only a comment's indentation may change.
        assert_eq!(said("// one\n/* two\nlines */"), None);

        let lost = |line: u32, comment: &str| {
            Some(format!(
                "notes.rs:{line}: formatting would drop the comment `{comment}`; \
                 the file is left as it is"
            ))
        };
        assert_eq!(said("/* two\nlines */"), lost(2, "// one"));
        assert_eq!(said("// one"), lost(4, "/* two"));
        assert_eq!(said("// One\n/* two\nlines */"), lost(2, "// one"), "other words");
        assert_eq!(said("// one /* two\nlines"), lost(2, "// one"), "two made into one");

        let doubled = said("// one\n// one\n/* two\nlines */").expect("refused");
        assert!(doubled.contains("would duplicate the comment `// one`"), "{doubled}");
    }

    // L2-F3, L10-F1
    #[test]
    fn fmt_keeps_comments_in_an_rsx_file() {
        let source = "fn v() -> Node {
    // rust comment
    <Column key=\"root\">
        // markup comment
        <Label key=\"a\" text=\"A\" />
    </Column>
}
";
        let rsx = scratch("commented.rsx", source);
        let formatted = format_file(&rsx).expect("formats");
        assert_eq!(comment_texts(&formatted), comment_texts(source), "{formatted}");
        assert_eq!(formatted, source);
    }

    // `rustfmt` indented the second line of the string as it did the call's,
    // so the label showed other text than before.
    #[test]
    fn fmt_keeps_a_text_of_several_lines_in_an_rsx_file() {
        for (value, text) in [
            ("\"two\n   lines\"", "\"two\n   lines\""),
            ("r#\"two\n lines\n\n\t\"#", "r#\"two\n lines\n\n\t\"#"),
            ("\"a\" /* two\n   lines */", "/* two\n   lines */"),
            // Its last line went one column further with every pass.
            ("g(\"two\n   lines\", 1 // one\n)", "\"two\n   lines\", 1 // one\n)"),
        ] {
            for (open, close) in [("", ""), ("rsx!(in cx, ", ")")] {
                let source = format!(
                    "fn v() -> Node {{\n    let x = 1;\n  {open}<Column key=\"a\">\n        if x {{\n\
                     <Label key=\"b\"\n   text={{{value}}} />\n        }}\n    </Column>{close}\n}}\n"
                );
                let formatted = format_text(Path::new("a.rsx"), &source).expect("formats");
                assert!(formatted.contains(text), "{text:?} in\n{formatted}");
                assert!(!formatted.contains("\n   text="), "laid out:\n{formatted}");
                assert_eq!(format_text(Path::new("a.rsx"), &formatted).expect("again"), formatted);
            }
        }
    }

    // `pub mod view;` became the `include!` that a build puts in its place,
    // and that was written into the file; with a child in a `.rs` file, or a
    // `//!` above it, the file was refused.
    #[test]
    fn fmt_leaves_what_only_a_build_changes_in_an_rsx_file() {
        let folder = std::env::temp_dir().join(format!("rn-fmt-mods-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("src/screen")).expect("folders");
        std::fs::write(folder.join("src/screen/child.rs"), "").expect("a module");
        std::fs::write(folder.join("src/screen/view.rsx"), "").expect("a module");
        for head in ["pub mod view;", "mod child;", "//! A screen.", "/*! A screen. */"] {
            let path = folder.join("src/screen.rsx");
            let file = |markup: &str| format!("{head}\n\nfn v() -> Node {{\n    {markup}\n}}\n");
            std::fs::write(&path, file("<Label   key=\"a\" text=\"A\" />")).expect("write");
            let formatted = format_file(&path).unwrap_or_else(|error| panic!("{head}: {error}"));
            assert_eq!(formatted, file("<Label key=\"a\" text=\"A\" />"));
        }
        std::fs::remove_dir_all(&folder).expect("removed");
    }

    // Found by the formatter laws: the comment came to stand after the markup
    // and took the rest of the line into it, so the file was refused.
    #[test]
    fn a_comment_at_the_end_of_markup_in_an_rsx_file_takes_nothing_after_it() {
        for between in ["\n        // nothing yet\n    </Column>", "</ // nothing yet\n    Column>"]
        {
            let source =
                format!("fn v() {{\n    let x = <Column key=\"root\">{between};\n    g(x);\n}}\n");
            let rsx = scratch("ends.rsx", &source);
            let once = format_file(&rsx).expect("formats");
            assert_eq!(comment_texts(&once), comment_texts(&source), "{once}");
            assert_eq!(meaning(&rsx, &once), meaning(&rsx, &source), "{once}");
            std::fs::write(&rsx, &once).expect("write");
            assert_eq!(format_file(&rsx).expect("formats again"), once);
        }
    }

    // L10-F1
    #[test]
    fn fmt_keeps_crlf_line_endings() {
        let source = "fn v() -> Node {\r\n    rsx! { <Column key=\"root\"><Label key=\"a\" text=\"A\" /></Column> }\r\n}\r\n";
        let rs = scratch("crlf.rs", source);
        let formatted = format_file(&rs).expect("formats");
        assert!(formatted.contains("\r\n"), "{formatted:?}");
        assert_eq!(
            formatted.matches('\n').count(),
            formatted.matches("\r\n").count(),
            "{formatted:?}"
        );
        std::fs::write(&rs, &formatted).expect("write");
        assert_eq!(
            format_file(&rs).expect("formats again"),
            formatted,
            "a formatted CRLF file is unchanged"
        );
    }

    // L10-F1: the `.rsx` path goes through rustfmt; CRLF survives it.
    #[test]
    fn fmt_keeps_crlf_line_endings_in_an_rsx_file() {
        let source = "fn v() -> Node {\r\n    // note\r\n    <Column key=\"root\">\r\n        <Label key=\"a\" text=\"A\" />\r\n    </Column>\r\n}\r\n";
        let rsx = scratch("crlf.rsx", source);
        assert_eq!(format_file(&rsx).expect("formats"), source);
    }

    // Found by the formatter laws: rustfmt laid out the tuple by the
    // markup's length before `<Column …></Column>` became `<Column … />`,
    // so a second run changed the first's output.
    #[test]
    fn fmt_of_an_rsx_file_is_a_fixed_point() {
        let source = "fn cases() -> Vec<(&'static str, Node)> {\n    vec![\n        (\"transition\", <Column key=\"panel\" transition={syntax::slide()}></Column>),\n    ]\n}\n";
        let rsx = scratch("settle.rsx", source);
        let once = format_file(&rsx).expect("formats");
        std::fs::write(&rsx, &once).expect("write");
        assert_eq!(format_file(&rsx).expect("formats again"), once);
    }

    // The law's trailing-comma normalisation matches how a group prints.
    #[test]
    fn a_trailing_comma_prints_as_the_law_normalises_it() {
        let printed = |text: &str| TokenStream::from_str(text).expect("lexes").to_string();
        assert!(printed("(a, b,)").contains(" ,)"));
        assert!(printed("[a, b,]").contains(" ,]"));
        assert!(printed("S { a, b, }").contains(" , }"));
    }

    // Found by the formatter laws: the private wrapper leaked into the file.
    #[test]
    fn fmt_unwraps_markup_nested_in_an_expression() {
        let source = "fn v(extra: Option<&str>) -> Node {\n    <Column key=\"root\">\n        {extra.map(|text| <Label key=\"x\" text={text} />)}\n    </Column>\n}\n";
        let rsx = scratch("nested.rsx", source);
        let formatted = format_file(&rsx).expect("formats");
        assert_eq!(formatted, source);
    }

    // L10-F18 (4)
    #[test]
    fn fmt_keeps_the_macro_delimiter() {
        let rs = scratch(
            "chain.rs",
            "fn v() -> Node {
    rsx!(<Label key=\"a\" text=\"A\" />).with_id(1)
}
",
        );
        let formatted = format_file(&rs).expect("formats");
        assert_eq!(
            formatted,
            "fn v() -> Node {\n    rsx!(\n        <Label key=\"a\" text=\"A\" />\n    ).with_id(1)\n}\n"
        );
    }

    /// `tokens` with every `rsx!` call among them as what it lowers to (or
    /// the error it lowers to), so that its layout (`/ >` for `/>`) does not
    /// count. One that cannot be read stays: nothing may change in it.
    pub(super) fn lowered_calls(tokens: TokenStream) -> TokenStream {
        let mut out: Vec<TokenTree> = Vec::new();
        for token in tokens {
            match token {
                TokenTree::Group(group) => {
                    let call = matches!(
                        out.as_slice(),
                        [.., TokenTree::Ident(name), TokenTree::Punct(bang)]
                            if name == "rsx" && bang.as_char() == '!'
                    );
                    let inside = if call {
                        match parse_markup(group.stream()) {
                            Ok(markup) => {
                                lower(&markup).unwrap_or_else(|error| error.to_compile_error())
                            }
                            Err(_) => group.stream(),
                        }
                    } else {
                        group.stream()
                    };
                    out.push(Group::new(group.delimiter(), lowered_calls(inside)).into());
                }
                token => out.push(token),
            }
        }
        out.into_iter().collect()
    }

    /// What `text` means: its tokens, with [`lowered_calls`].
    pub(super) fn meaning(path: &Path, text: &str) -> String {
        let text = text.replace("\r\n", "\n");
        let code =
            if is_rsx(path) { compile_rsx(path, &text, None).expect("compiles") } else { text };
        // `rustfmt` adds or drops a trailing comma in a list it re-wraps.
        lowered_calls(TokenStream::from_str(&code).expect("lexes"))
            .to_string()
            .replace(" ,", ",")
            .replace(",)", ")")
            .replace(",]", "]")
            .replace(", }", " }")
    }

    // Formatter laws (Task 2.3): over every markup site in the repository,
    // formatting is idempotent, means the same (the parse lowers to the
    // same tokens), and keeps every comment.
    #[test]
    fn formatting_every_markup_site_in_the_repository_obeys_the_laws() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for top in ["examples", "crates"] {
            let mut pending = vec![root.join(top)];
            while let Some(directory) = pending.pop() {
                let Ok(entries) = std::fs::read_dir(&directory) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if path.file_name().is_some_and(|name| name != "target") {
                            pending.push(path);
                        }
                    } else if is_rsx(&path)
                        || (path.extension().is_some_and(|extension| extension == "rs")
                            && std::fs::read_to_string(&path)
                                .is_ok_and(|text| text.contains("rsx!")))
                    {
                        files.push(path);
                    }
                }
            }
        }
        let mut checked = 0;
        let mut commented = 0;
        let mut carriers = [0, 0];
        for file in &files {
            // Only the compile-fail fixtures may fail to format; any other
            // error (a dropped comment, unlexable output) is a regression.
            let shown = file.to_string_lossy().replace('\\', "/");
            let fixture = shown.contains("/tests/ui/") || shown.contains("/tests/style_ui/");
            let once = match format_file(file) {
                Ok(once) => once,
                Err(_) if fixture => continue,
                Err(error) => panic!("{}: {error}", file.display()),
            };
            let source = std::fs::read_to_string(file).expect("reads");
            let name = format!(
                "law-{checked}.{}",
                file.extension().and_then(|e| e.to_str()).unwrap_or("rs")
            );
            let copy = scratch(&name, &once);
            let twice = format_file(&copy).expect("formats its own output");
            assert_eq!(twice, once, "idempotent: {}", file.display());
            assert_eq!(
                meaning(file, &once),
                meaning(file, &source),
                "same parse: {}",
                file.display()
            );
            assert_eq!(
                comment_texts(&once),
                comment_texts(&source),
                "same comments: {}",
                file.display()
            );
            checked += 1;
            carriers[usize::from(is_rsx(file))] += 1;
            commented += usize::from(!comment_texts(&source).is_empty());
        }
        // What the laws were held to: enough files, of both kinds, and some
        // with a comment to lose.
        assert!(checked >= 20, "only {checked} of {} files formatted", files.len());
        assert!(carriers.iter().all(|seen| *seen > 0), "`.rs` and `.rsx`: {carriers:?}");
        assert!(commented > 0, "no file with a comment in it was formatted");
    }

    /// Markup with every construct, and white space at each place between two
    /// tokens where a comment may stand.
    const SPACED: &str = "fn v() -> Node {
    rsx! { < Column key = \"root\" gap = { 8 } .. { rest } >
        <> < Label key = \"f\" text = \"F\" /> </>
        if first { < Label key = \"a\" text = \"A\" /> }
        else if let Some ( x ) = second { < Label key = \"b\" text = { x } /> }
        else { < Label key = \"c\" text = \"C\" /> }
        match kind { Kind :: A => < Label key = \"d\" text = \"D\" /> ,
            Kind :: B | Kind :: C if ready => { < Label key = \"e\" text = \"E\" /> } }
        for ( index , item ) in items { < Label key = { index } text = { item } /> }
        { other }
    </ Column > }
}
";

    /// `SPACED` with `comment` at each such place in turn, and the text just
    /// before it.
    fn commented_everywhere(comment: &str) -> Vec<(String, String)> {
        let body = SPACED.find("rsx! {").expect("the markup") + "rsx! {".len();
        let end = SPACED.rfind(" }\n}").expect("its end");
        let mut found = Vec::new();
        for (at, _) in SPACED.match_indices([' ', '\n']) {
            let (before, after) = SPACED.split_at(at);
            if at >= body && at <= end && !before.ends_with([' ', '\n']) {
                found.push((before.to_owned(), format!("{before} {comment}{after}")));
            }
        }
        found
    }

    /// The laws again, with `comment` at every place one may stand.
    fn keeps_everywhere(kind: &str, comment: &str) {
        let plain = meaning(Path::new("spaced.rs"), SPACED);
        let places = commented_everywhere(comment);
        assert!(places.len() > 100, "only {} places", places.len());
        for (index, (before, source)) in places.iter().enumerate() {
            // Each text lexed is looked through for every span after it, so
            // the places took time by their square.
            forget_lexed_text();
            let path = scratch(&format!("place-{kind}.rs"), source);
            let once = format_file(&path)
                .unwrap_or_else(|error| panic!("{kind} {index}, after {before}: {error}"));
            assert_eq!(comment_texts(&once), [comment.trim_end()], "after {before}:\n{once}");
            assert_eq!(meaning(&path, &once), plain, "after {before}:\n{once}");
            std::fs::write(&path, &once).expect("write");
            assert_eq!(format_file(&path).expect("formats again"), once, "after {before}");
        }
    }

    // L10-F18, in two tests, which run side by side.
    #[test]
    fn a_block_comment_anywhere_in_markup_is_kept_and_changes_nothing() {
        keeps_everywhere("block", "/* note */");
    }

    #[test]
    fn a_line_comment_anywhere_in_markup_is_kept_and_changes_nothing() {
        keeps_everywhere("line", "// note\n");
    }

    // U51 review 1: it was moved up beside the `}`.
    #[test]
    fn a_comment_on_its_own_line_before_else_stays_on_its_own_line() {
        for comment in ["// note", "/* note */"] {
            for head in ["else {", "else if let"] {
                let source = SPACED.replace(
                    &format!("}}\n        {head}"),
                    &format!("}}\n        {comment}\n        {head}"),
                );
                assert_ne!(source, SPACED);
                let path = scratch("own-line.rs", &source);
                let formatted = format_file(&path).expect("formats");
                let lines: Vec<&str> = formatted.lines().map(str::trim).collect();
                let kept = lines.windows(3).any(|lines| {
                    lines[0] == "}" && lines[1] == comment && lines[2].starts_with(head)
                });
                assert!(kept, "{formatted}");
                std::fs::write(&path, &formatted).expect("write");
                assert_eq!(format_file(&path).expect("formats again"), formatted);
            }
        }
    }

    // L10-F18: a comment on a condition became the first line of the block.
    #[test]
    fn a_comment_between_a_keyword_and_its_block_stays_there() {
        for (comment, after) in [("/* note */", " {"), ("// note\n", "\n")] {
            for head in ["if", "first", "match", "kind", "for", "in", "items"] {
                let spaced = format!(" {head} ");
                let at = SPACED.find(&spaced).expect("the head") + spaced.len() - 1;
                let (before, rest) = SPACED.split_at(at);
                let rs = scratch("head.rs", &format!("{before} {comment}{rest}"));
                let formatted = format_file(&rs).expect("formats");
                let kept = format!("{head} {}", comment.trim_end());
                let (_, tail) =
                    formatted.split_once(&kept).unwrap_or_else(|| panic!("{kept}:\n{formatted}"));
                if matches!(head, "first" | "kind" | "items") {
                    assert!(tail.starts_with(after), "{kept}:\n{formatted}");
                }
            }
        }
    }
}
