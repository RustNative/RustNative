//! Running Cargo.
//!
//! `rustnative` orchestrates the native toolchains rather than replacing them, and
//! Cargo is the first of them: `rustnative build windows` *is* `cargo build`, with
//! the project's own manifest and whatever Cargo already knows about the
//! host's linker. Output is inherited, so what a person sees is Cargo's own
//! progress and diagnostics, not a paraphrase.
//!
//! Which Cargo runs, what a failure to start it means, and where it puts
//! its output are each decided here and nowhere else.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};

/// How to get Cargo.
pub const HINT: &str = "install Rust from https://rustup.rs";

/// The Cargo to run: the one that invoked `rustnative` if there was one (so
/// `cargo run -p rustnative-cli -- build` uses the same toolchain), otherwise
/// whatever is on the path.
#[must_use]
pub fn command() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// Keeps the environment `variables` that hold the secrets of a later step
/// from `build`: the build script of every dependency could read them.
pub fn without<'a>(build: &mut Command, variables: impl IntoIterator<Item = &'a String>) {
    for variable in variables {
        build.env_remove(variable);
    }
}

/// Runs `cargo <arguments>` in `directory`, with its output inherited.
///
/// # Errors
///
/// As [`status`].
pub fn run<I, S>(directory: &Path, arguments: I) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    status(command().current_dir(directory).args(arguments))
}

/// Runs a prepared Cargo `command`, with its output inherited.
///
/// # Errors
///
/// [`Error::ToolMissing`] if Cargo is not on the path, [`Error::Io`] if it
/// could not be started for another reason, or [`Error::ToolFailed`] if it
/// exits non-zero.
pub fn status(command: &mut Command) -> Result<()> {
    super::checked("cargo", HINT, command)
}

/// What a failure to start a Cargo `command` was.
#[must_use]
pub fn start_error(command: &Command, cause: std::io::Error) -> Error {
    super::start_error("cargo", HINT, command, cause)
}

/// `cargo metadata <arguments>` of the project in `directory`.
///
/// # Errors
///
/// As [`status`], or [`Error::Failed`] if the answer is not JSON.
pub fn metadata(directory: &Path, arguments: &[&str]) -> Result<serde_json::Value> {
    metadata_saying(directory, arguments, std::process::Stdio::inherit())
}

/// [`metadata`], with what Cargo says of its work and its errors sent to
/// `messages`.
///
/// # Errors
///
/// As [`metadata`].
pub fn metadata_saying(
    directory: &Path,
    arguments: &[&str],
    messages: std::process::Stdio,
) -> Result<serde_json::Value> {
    let mut command = command();
    command
        .current_dir(directory)
        .args(["metadata", "--format-version", "1"])
        .args(arguments)
        .stderr(messages);
    let output = command.output().map_err(|cause| start_error(&command, cause))?;
    if !output.status.success() {
        return Err(Error::ToolFailed { tool: "cargo", code: output.status.code() });
    }
    serde_json::from_slice(&output.stdout).map_err(|cause| {
        let why = rustnative_core::log::json_error(&cause);
        Error::Failed(format!("cargo metadata's answer: {why}"))
    })
}

/// Where Cargo puts the build of the package in `directory`: what Cargo
/// itself says, which is how a workspace, `CARGO_TARGET_DIR`, and
/// `build.target-dir` in a Cargo configuration are all honoured. Guessing
/// `target` instead would measure, package, or run an older build.
///
/// # Errors
///
/// As [`metadata`], or [`Error::Failed`] if Cargo's answer names no folder.
pub fn target_dir(directory: &Path) -> Result<PathBuf> {
    target_directory(&metadata(directory, &["--no-deps"])?)
}

/// `target_directory` in `cargo metadata`'s answer.
///
/// # Errors
///
/// [`Error::Failed`] if it names no folder.
pub fn target_directory(metadata: &serde_json::Value) -> Result<PathBuf> {
    metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| Error::Failed("cargo metadata names no target directory".to_owned()))
}

/// The package of `metadata` whose manifest is `directory`'s own.
#[must_use]
pub fn own_package<'a>(
    metadata: &'a serde_json::Value,
    directory: &Path,
) -> Option<&'a serde_json::Value> {
    let own = crate::files::canonical(&directory.join("Cargo.toml")).ok()?;
    metadata["packages"].as_array()?.iter().find(|package| {
        package["manifest_path"]
            .as_str()
            .and_then(|path| crate::files::canonical(Path::new(path)).ok())
            .is_some_and(|path| path == own)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // L10-F19 (5)
    #[test]
    fn a_missing_working_folder_is_not_reported_as_a_missing_cargo() {
        let nowhere = std::env::temp_dir().join(format!("rn-no-folder-{}", std::process::id()));
        let error = run(&nowhere, ["--version"]).unwrap_err();
        assert!(matches!(error, Error::Io { .. }), "{error:?}");
        assert!(error.to_string().contains("rn-no-folder"), "{error}");
        let absent = std::io::Error::from(std::io::ErrorKind::NotFound);
        let mut here = Command::new("cargo");
        here.current_dir(std::env::temp_dir());
        assert!(matches!(start_error(&here, absent), Error::ToolMissing { .. }));
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(start_error(&here, denied), Error::Io { .. }));
    }

    // L10-F19 (4), U21
    #[test]
    fn the_target_folder_is_the_one_cargo_names() {
        let named = serde_json::json!({ "packages": [], "target_directory": "/shared/target" });
        assert_eq!(target_directory(&named).unwrap(), PathBuf::from("/shared/target"));
        assert!(target_directory(&serde_json::json!({})).is_err());
        let found = target_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        // This test binary is itself in it: <target>/<profile>/deps/….
        assert!(std::env::current_exe().unwrap().starts_with(&found), "{}", found.display());
    }
}
