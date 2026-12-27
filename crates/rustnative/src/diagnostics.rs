//! Compiler diagnostics reported where the developer wrote the code.
//!
//! `rustnative build`, `check`, and `test` run Cargo with structured
//! diagnostics and rewrite every position that falls in a lowered `.rsx`
//! file — markup errors and ordinary Rust errors alike — back through the
//! source map written beside it, so the location, the quoted line, and the
//! caret all point into the `.rsx` file (`PLAN.md` Milestone 53). Plain
//! `cargo build` still works and reports the lowered file, whose map names
//! its source; the CLI is the documented way to build a `.rsx` project.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rustnative_markup::SourceMap;

use crate::error::{Error, Result};
use crate::toolchain::cargo;

/// A lowered file's source map, found beside it (`<file>.map`).
fn map_for(lowered: &Path) -> Option<SourceMap> {
    let map_path = PathBuf::from(format!("{}.map", lowered.display()));
    SourceMap::from_json(&std::fs::read_to_string(map_path).ok()?)
}

/// Rewrites one rendered diagnostic so every location in a lowered `.rsx`
/// file points into the `.rsx` file instead. `root` resolves relative paths.
#[must_use]
pub fn remap_rendered(rendered: &str, root: &Path) -> String {
    let mut out = Vec::new();
    // The map and source lines of the location block being rewritten.
    let mut current: Option<(SourceMap, Vec<String>)> = None;
    // The snippet line just rewritten, whose annotations follow.
    let mut last_line_number: Option<usize> = None;
    for line in rendered.lines() {
        if let Some((prefix, path, line_number, column)) = parse_location(line) {
            let lowered = resolve(root, &path);
            if let Some(map) = map_for(&lowered) {
                let (source_line, source_column) = map.to_source(line_number, column);
                let source_text = std::fs::read_to_string(&map.source)
                    .unwrap_or_default()
                    .replace("\r\n", "\n")
                    .lines()
                    .map(str::to_owned)
                    .collect();
                out.push(format!(
                    "{prefix}{}:{source_line}:{source_column}",
                    display_path(&map.source, root)
                ));
                current = Some((map, source_text));
                continue;
            }
            current = None;
            out.push(line.to_owned());
            continue;
        }
        let Some((map, source_lines)) = &current else {
            out.push(line.to_owned());
            continue;
        };
        if let Some((gutter, number, _lowered_text)) = parse_code_line(line) {
            if let Some(source) = source_lines.get(number.saturating_sub(1)) {
                last_line_number = Some(number);
                out.push(format!("{gutter}{number} | {source}"));
                continue;
            }
        }
        if let (Some(number), Some((gutter, markers))) = (last_line_number, parse_annotation(line))
        {
            // Carets are in lowered columns; map the first one and move the
            // whole annotation by the same amount.
            let caret = markers.chars().take_while(|c| *c == ' ').count() + 1;
            let (_, source_caret) = map.to_source(number, caret);
            let rest = markers.trim_start();
            out.push(format!("{gutter}| {}{rest}", " ".repeat(source_caret.saturating_sub(1))));
            continue;
        }
        out.push(line.to_owned());
    }
    let mut text = out.join("\n");
    if rendered.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn resolve(root: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() { path } else { root.join(path) }
}

fn display_path(source: &str, root: &Path) -> String {
    let source = PathBuf::from(source);
    source
        .strip_prefix(root)
        .map_or_else(|_| source.display().to_string(), |relative| relative.display().to_string())
}

/// ` --> path:line:col` or `  ::: path:line:col`.
fn parse_location(line: &str) -> Option<(String, String, usize, usize)> {
    let marker =
        line.find("--> ").map(|at| at + 4).or_else(|| line.find("::: ").map(|at| at + 4))?;
    let (prefix, location) = line.split_at(marker);
    let mut parts = location.rsplitn(3, ':');
    let column = parts.next()?.trim().parse().ok()?;
    let line_number = parts.next()?.parse().ok()?;
    let path = parts.next()?.to_owned();
    Some((prefix.to_owned(), path, line_number, column))
}

/// `12 |     code` → (gutter before the number, 12, code).
fn parse_code_line(line: &str) -> Option<(String, usize, String)> {
    let bar = line.find(" | ").or_else(|| line.strip_suffix(" |").map(str::len))?;
    let (head, tail) = line.split_at(bar);
    let number: usize = head.trim().parse().ok()?;
    let gutter = head.strip_suffix(head.trim_start()).unwrap_or_default().to_owned();
    Some((gutter, number, tail.get(3..).unwrap_or("").to_owned()))
}

/// `   |     ^^^ label` → (gutter up to the bar, markers after `| `).
fn parse_annotation(line: &str) -> Option<(String, String)> {
    let bar = line.find('|')?;
    let (head, tail) = line.split_at(bar);
    if !head.trim().is_empty() {
        return None;
    }
    let markers = tail.get(2..).unwrap_or("");
    markers.trim_start().starts_with(['^', '-']).then(|| (head.to_owned(), markers.to_owned()))
}

/// Runs `cargo <arguments>` in `directory` with structured diagnostics and
/// the extra environment `env`, printing each diagnostic remapped, and
/// passing through everything else (test output, the program `cargo run`
/// started, Cargo's own progress on stderr).
///
/// # Errors
///
/// [`Error::ToolMissing`] if Cargo is missing, [`Error::ToolFailed`] if it
/// fails.
pub fn run_cargo(directory: &Path, arguments: &[String], env: &[(&str, &str)]) -> Result<()> {
    // `--message-format` goes before any `--` separating test arguments.
    let mut with_format = Vec::new();
    let mut inserted = false;
    for argument in arguments {
        if argument == "--" && !inserted {
            with_format.push("--message-format=json".to_owned());
            inserted = true;
        }
        with_format.push(argument.clone());
    }
    if !inserted {
        with_format.push("--message-format=json".to_owned());
    }
    let mut command = cargo::command();
    command
        .current_dir(directory)
        .args(&with_format)
        .envs(env.iter().copied())
        .stdout(Stdio::piped());
    let mut child = command.spawn().map_err(|cause| cargo::start_error(&command, cause))?;
    if let Some(stdout) = child.stdout.take() {
        let mut output = CargoOutput::default();
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        // Bytes, not text: a program may print anything, and a line that is
        // not UTF-8 must neither end the output nor be dropped.
        while reader
            .read_until(b'\n', &mut line)
            .map_err(|cause| Error::Io { what: "read cargo's output".to_owned(), cause })?
            > 0
        {
            match output.classify(&line) {
                Line::Diagnostic(rendered) => eprint!("{}", remap_rendered(&rendered, directory)),
                Line::CargoOnly => {}
                Line::Program => pass_through(&line),
            }
            line.clear();
        }
    }
    let status =
        child.wait().map_err(|cause| Error::Io { what: "wait for cargo".to_owned(), cause })?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::ToolFailed { tool: "cargo", code: status.code() })
    }
}

/// Writes a program's own bytes to standard output, as they came.
fn pass_through(line: &[u8]) {
    let mut out = std::io::stdout().lock();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a reader that went away (`| head`) does not stop the build; cargo's exit code still counts"
    )]
    let _ = out.write_all(line).and_then(|()| out.flush());
}

/// What one line of Cargo's standard output is.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// A compiler message, rendered.
    Diagnostic(String),
    /// Cargo's own report about the build, which nobody asked to see.
    CargoOnly,
    /// Anything else: what a test or the application printed.
    Program,
}

/// Reads Cargo's standard output, which with `--message-format=json` is
/// Cargo's messages, then, once it says the build finished, whatever the
/// program it runs prints. A program's output may be JSON too, so only a
/// message in Cargo's own shape, before that point, is Cargo's.
#[derive(Debug, Default)]
struct CargoOutput {
    finished: bool,
}

impl CargoOutput {
    fn classify(&mut self, line: &[u8]) -> Line {
        if self.finished {
            return Line::Program;
        }
        let Ok(message) = serde_json::from_slice::<serde_json::Value>(line) else {
            return Line::Program;
        };
        let from_a_package = message.get("package_id").is_some_and(serde_json::Value::is_string);
        match message.get("reason").and_then(serde_json::Value::as_str) {
            Some("build-finished")
                if message.get("success").is_some_and(serde_json::Value::is_boolean) =>
            {
                self.finished = true;
                Line::CargoOnly
            }
            Some("compiler-message") if from_a_package => {
                match message.pointer("/message/rendered").and_then(serde_json::Value::as_str) {
                    Some(rendered) => Line::Diagnostic(rendered.to_owned()),
                    None => Line::CargoOnly,
                }
            }
            Some("compiler-artifact" | "build-script-executed") if from_a_package => {
                Line::CargoOnly
            }
            _ => Line::Program,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diagnostic_in_a_lowered_file_is_reported_in_the_rsx_file() {
        let root = std::env::temp_dir().join(format!("rustnative-diag-{}", std::process::id()));
        let src = root.join("src");
        let out = root.join("target/out/rsx");
        std::fs::create_dir_all(&src).expect("dirs");
        std::fs::create_dir_all(&out).expect("dirs");
        let source = "fn f() -> Node {\n    <Column key=\"a\" gap={\"x\"}></Column>\n}\n";
        std::fs::write(src.join("app.rsx"), source).expect("write");
        let output = rustnative_markup::compile(
            source,
            &rustnative_markup::CompileOptions {
                source_path: src.join("app.rsx"),
                src_root: src.clone(),
                wrapper: None,
            },
        )
        .expect("compiles");
        std::fs::write(out.join("app.rs"), &output.code).expect("write");
        std::fs::write(out.join("app.rs.map"), output.map.to_json()).expect("write");

        // The `"x"` sits 24 characters further right in the lowered line.
        let lowered_line = output.code.lines().nth(1).expect("line 2");
        let lowered_column = lowered_line.find("\"x\"").expect("value") + 1;
        let source_column =
            source.lines().nth(1).expect("line 2").find("\"x\"").expect("value") + 1;
        let rendered = format!(
            "error[E0308]: mismatched types\n --> target/out/rsx/app.rs:2:{lowered_column}\n  |\n2 | {lowered_line}\n  | {}^^^ expected `i32`\n",
            " ".repeat(lowered_column - 1)
        );
        let remapped = remap_rendered(&rendered, &root);
        assert!(
            remapped
                .contains(&format!("src{}app.rsx:2:{source_column}", std::path::MAIN_SEPARATOR)),
            "{remapped}"
        );
        assert!(remapped.contains("2 |     <Column key=\"a\" gap={\"x\"}></Column>"), "{remapped}");
        assert!(
            remapped.contains(&format!("  | {}^^^ expected `i32`", " ".repeat(source_column - 1))),
            "{remapped}"
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    // L10-F25
    #[test]
    fn a_program_s_json_lines_are_its_output_not_cargo_s() {
        let mut output = CargoOutput::default();
        let artifact = br#"{"reason":"compiler-artifact","package_id":"p 0.1.0","fresh":true}"#;
        assert_eq!(output.classify(artifact), Line::CargoOnly);
        let message =
            br#"{"reason":"compiler-message","package_id":"p","message":{"rendered":"error: x"}}"#;
        assert_eq!(output.classify(message), Line::Diagnostic("error: x".to_owned()));
        // A build script or a wrapper may print between Cargo's messages.
        let printed: [&[u8]; 5] = [
            br#"{"error":"card_declined"}"#,
            br#"{"event":"ready","port":8080}"#,
            br#"{"reason":"card_declined"}"#,
            b"7",
            b"caf\xe9 is not UTF-8\n",
        ];
        for line in printed {
            assert_eq!(output.classify(line), Line::Program, "{}", String::from_utf8_lossy(line));
        }
        assert_eq!(
            output.classify(br#"{"reason":"build-finished","success":true}"#),
            Line::CargoOnly
        );
        // From here on every line is the program's, Cargo's shape or not.
        assert_eq!(output.classify(artifact), Line::Program);
        for line in printed {
            assert_eq!(output.classify(line), Line::Program);
        }
    }

    #[test]
    fn a_diagnostic_elsewhere_is_left_alone() {
        let rendered = "error: oops\n --> src/main.rs:3:5\n  |\n3 | let x = y;\n  |     ^\n";
        assert_eq!(remap_rendered(rendered, Path::new(".")), rendered);
    }
}
