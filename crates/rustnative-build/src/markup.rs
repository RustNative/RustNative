//! `compile_rsx()`: lowering a crate's `.rsx` files before `rustc` sees
//! them (`PLAN.md` Milestone 53).
//!
//! Every `.rsx` file under `src/` is compiled by `rustnative-markup`'s
//! `.rsx` compiler into `OUT_DIR/rsx/<same relative path>.rs`, with its
//! source map beside it (`….rs.map`). A module is then declared with
//! `rustnative_core::rsx_mod!(name);`, or, for a file in a directory,
//! `rsx_mod!(name in "screens/mail");`. Each file is recompiled only when its
//! content changes, and Cargo is told to rerun the build script per file.

use std::path::{Path, PathBuf};

use rustnative_markup::{CompileOptions, RsxError, compile};

/// One `.rsx` file that failed to compile.
#[derive(Debug)]
pub struct RsxFailure {
    /// The file.
    pub path: PathBuf,
    /// What was wrong, by position.
    pub errors: Vec<RsxError>,
}

impl std::fmt::Display for RsxFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for error in &self.errors {
            writeln!(
                f,
                "{}:{}:{}: {}",
                self.path.display(),
                error.line,
                error.column,
                error.message
            )?;
        }
        Ok(())
    }
}

/// Compiles every `.rsx` file under the crate's `src/` directory.
///
/// # Panics
///
/// When a `.rsx` file does not compile — a mistake in the project, which
/// must stop the build — with every error, by file, line, and column.
pub fn compile_rsx() {
    match try_compile_rsx() {
        Ok(_) => {}
        Err(failures) => {
            let mut message = String::from("`.rsx` files did not compile:\n");
            for failure in failures {
                message.push_str(&failure.to_string());
            }
            panic!("{message}");
        }
    }
}

/// Compiles every `.rsx` file under `src/`, returning the lowered files.
///
/// # Errors
///
/// Every file that did not compile.
pub fn try_compile_rsx() -> Result<Vec<PathBuf>, Vec<RsxFailure>> {
    let script = crate::script::Script::from_env().map_err(|error| {
        vec![RsxFailure {
            path: PathBuf::from("build script"),
            errors: vec![RsxError { line: 1, column: 1, message: error.to_string() }],
        }]
    })?;
    compile_rsx_in(&script)
}

/// [`try_compile_rsx`] for one package and output directory.
pub(crate) fn compile_rsx_in(
    script: &crate::script::Script,
) -> Result<Vec<PathBuf>, Vec<RsxFailure>> {
    let src = script.project.join("src");
    crate::script::watch(&src);
    compile_tree(&src, &script.out.join("rsx"))
}

/// Compiles every `.rsx` file under `src` into `out`, mirroring paths.
/// Separated from the environment so it can be tested.
///
/// # Errors
///
/// Every file that did not compile.
pub fn compile_tree(src: &Path, out: &Path) -> Result<Vec<PathBuf>, Vec<RsxFailure>> {
    let sources = rsx_files(src).map_err(|error| {
        vec![RsxFailure {
            path: src.to_path_buf(),
            errors: vec![RsxError { line: 1, column: 1, message: error.to_string() }],
        }]
    })?;
    let mut written = Vec::new();
    let mut failures = Vec::new();
    for source_path in sources {
        crate::script::watch(&source_path);
        let Ok(source) = crate::script::read_to_string(&source_path) else {
            failures.push(RsxFailure {
                path: source_path.clone(),
                errors: vec![RsxError { line: 1, column: 1, message: "cannot be read".to_owned() }],
            });
            continue;
        };
        let options = CompileOptions {
            source_path: source_path.clone(),
            src_root: src.to_path_buf(),
            wrapper: None,
        };
        match compile(&source, &options) {
            Ok(output) => {
                let relative =
                    source_path.strip_prefix(src).unwrap_or(&source_path).with_extension("rs");
                let target = out.join(relative);
                // A lowered file that cannot be written fails the build: the
                // previous output would otherwise compile in its place.
                if let Err(error) = write_lowered(&target, &output.code) {
                    failures.push(RsxFailure {
                        path: target,
                        errors: vec![RsxError {
                            line: 1,
                            column: 1,
                            message: format!("cannot be written: {error}"),
                        }],
                    });
                    continue;
                }
                // A stale map would point diagnostics at the wrong lines
                // (L2-RP1).
                let map_path = PathBuf::from(format!("{}.map", target.display()));
                if let Err(error) = crate::script::write(&map_path, output.map.to_json().as_bytes())
                {
                    failures.push(RsxFailure {
                        path: map_path,
                        errors: vec![RsxError {
                            line: 1,
                            column: 1,
                            message: format!("cannot be written: {error}"),
                        }],
                    });
                    continue;
                }
                written.push(target);
            }
            Err(errors) => failures.push(RsxFailure { path: source_path, errors }),
        }
    }
    remove_stale(out, src);
    if failures.is_empty() { Ok(written) } else { Err(failures) }
}

/// Removes the lowered files (and source maps) under `out` whose `.rsx`
/// source under `src` is gone, so a deleted module stops compiling rather
/// than compiling from its last output (L2-F35). Anything else in `out` is
/// left alone.
fn remove_stale(out: &Path, src: &Path) {
    for path in crate::script::outputs(out) {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let Some(stem) = name.strip_suffix(".rs.map").or_else(|| name.strip_suffix(".rs")) else {
            continue;
        };
        let relative =
            path.strip_prefix(out).unwrap_or(&path).with_file_name(format!("{stem}.rsx"));
        if !crate::script::is_file(&src.join(relative)) {
            // A file that stays is included by no module once its source
            // is gone; say so rather than fail the build.
            if let Err(error) = crate::script::remove(&path) {
                crate::script::warn(&format!("stale output was not removed: {error}"));
            }
        }
    }
}

/// Writes `code` to `target` (`script::write`: atomic, and unchanged output
/// is not rewritten, so `rustc` does not see a newer file and rebuild for
/// nothing).
fn write_lowered(target: &Path, code: &str) -> std::io::Result<()> {
    crate::script::write(target, code.as_bytes())
}

/// Every `.rsx` file under `src`, sorted; none when there is no `src`.
fn rsx_files(src: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !crate::script::is_dir(src) {
        return Ok(Vec::new());
    }
    Ok(crate::script::files(src)?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "rsx"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_of_rsx_files_is_mirrored_with_source_maps() {
        let root = std::env::temp_dir().join(format!("rustnative-rsx-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(src.join("screens")).expect("dirs");
        std::fs::write(src.join("app.rsx"), "fn f() -> Node { <Label key=\"a\" text=\"b\" /> }\n")
            .expect("write");
        std::fs::write(src.join("screens/home.rsx"), "fn g() -> u8 { 1 < 2; 3 }\n").expect("write");
        std::fs::write(src.join("plain.rs"), "fn h() {}\n").expect("write");
        let out = root.join("out");
        let written = compile_tree(&src, &out).expect("compiles");
        assert_eq!(written.len(), 2);
        let app = std::fs::read_to_string(out.join("app.rs")).expect("lowered");
        assert!(app.contains("::rustnative_core::rsx!(<Label"));
        assert!(out.join("screens/home.rs.map").exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    // L2-F35: output whose source is gone kept compiling through `rsx_mod!`.
    #[test]
    fn output_whose_source_was_deleted_is_removed() {
        let root =
            std::env::temp_dir().join(format!("rustnative-rsx-stale-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(src.join("screens")).expect("dirs");
        std::fs::write(src.join("old.rsx"), "fn g() -> u8 { 1 }\n").expect("write");
        std::fs::write(src.join("screens/gone.rsx"), "fn g() -> u8 { 1 }\n").expect("write");
        std::fs::write(src.join("kept.rsx"), "fn g() -> u8 { 1 }\n").expect("write");
        let out = root.join("out");
        compile_tree(&src, &out).expect("compiles");
        // Something a build script of the application put beside the
        // mirror is not the compiler's to remove.
        std::fs::write(out.join("notes.txt"), "mine").expect("write");
        std::fs::remove_file(src.join("old.rsx")).expect("delete");
        std::fs::remove_dir_all(src.join("screens")).expect("delete");
        compile_tree(&src, &out).expect("compiles");
        assert!(!out.join("old.rs").exists(), "a deleted source's output is removed");
        assert!(!out.join("old.rs.map").exists(), "and its source map");
        assert!(!out.join("screens/gone.rs").exists());
        assert!(out.join("kept.rs").exists());
        assert!(out.join("notes.txt").exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_lowered_file_that_cannot_be_written_fails_the_build() {
        let root =
            std::env::temp_dir().join(format!("rustnative-rsx-unwritable-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(&src).expect("dirs");
        std::fs::write(src.join("app.rsx"), "fn g() -> u8 { 1 < 2; 3 }\n").expect("write");
        // The output directory is a file, so nothing can be written below it.
        let out = root.join("out");
        std::fs::write(&out, "not a directory").expect("write");
        let failures = compile_tree(&src, &out).expect_err("an unwritable output fails");
        let text = failures[0].to_string();
        assert!(text.contains("app.rs:1:1: cannot be written"), "{text}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup of the test's scratch directory: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_source_map_that_cannot_be_written_fails_the_build() {
        // L2-RP1: the map's write was ignored, so diagnostics read the
        // previous build's map.
        let root = crate::script::tests::scratch("rsx-map");
        let src = root.join("src");
        std::fs::create_dir_all(&src).expect("dirs");
        std::fs::write(src.join("app.rsx"), "fn g() -> u8 { 1 < 2; 3 }\n").expect("write");
        // The map's path is a directory, so it cannot be written.
        let out = root.join("out");
        std::fs::create_dir_all(out.join("app.rs.map")).expect("dirs");
        let failures = compile_tree(&src, &out).expect_err("an unwritable map fails");
        let text = failures[0].to_string();
        assert!(text.contains("app.rs.map:1:1: cannot be written"), "{text}");
    }

    #[test]
    fn a_broken_file_is_reported_by_position() {
        let root = std::env::temp_dir().join(format!("rustnative-rsx-bad-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(&src).expect("dirs");
        std::fs::write(src.join("bad.rsx"), "fn f() -> Node {\n    <Screen key=\"s\" />\n}\n")
            .expect("write");
        let failures = compile_tree(&src, &root.join("out")).expect_err("no context");
        let text = failures[0].to_string();
        assert!(text.contains("bad.rsx:2:5:"), "{text}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }
}
