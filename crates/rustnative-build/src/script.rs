//! What a build script is given, and what it tells Cargo.
//!
//! Every generator in this crate reads its inputs, names its rebuild
//! triggers, talks to Cargo, and writes its outputs through this module —
//! `bypass.rs` walks the other files for a way around it — so that:
//!
//! - a missing `CARGO_MANIFEST_DIR` or `OUT_DIR` is an error, never the
//!   current directory (L2-RP2);
//! - an output that cannot be written fails the build, and an interrupted
//!   write never leaves a truncated file behind: the previous output, or a
//!   half of the new one, would otherwise compile silently (L2-F21, L2-RP1);
//! - unchanged output keeps its timestamp, so `rustc` does not rebuild for
//!   nothing;
//! - in this crate's tests, every file read and every trigger printed is
//!   recorded, so a test can check that the triggers cover the inputs.

use std::path::{Path, PathBuf};

use crate::BuildError;

/// The package a build script builds, and where its outputs go.
#[derive(Debug, Clone)]
pub(crate) struct Script {
    /// `CARGO_MANIFEST_DIR`.
    pub(crate) project: PathBuf,
    /// `OUT_DIR`.
    pub(crate) out: PathBuf,
}

impl Script {
    /// The package and output directory Cargo gives a build script.
    pub(crate) fn from_env() -> Result<Self, BuildError> {
        Ok(Self { project: variable("CARGO_MANIFEST_DIR")?, out: variable("OUT_DIR")? })
    }
}

fn variable(name: &'static str) -> Result<PathBuf, BuildError> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(BuildError::NotABuildScript(name))
}

/// Tells Cargo to rerun the build script when `path` changes — or appears.
pub(crate) fn watch(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    #[cfg(test)]
    trace::record(|trace| trace.watched.insert(path.to_path_buf()));
}

/// Tells Cargo to rerun the build script when the environment variable
/// `name` changes.
pub(crate) fn watch_env(name: &str) {
    println!("cargo:rerun-if-env-changed={name}");
    #[cfg(test)]
    trace::record(|trace| trace.watched_env.insert(name.to_owned()));
}

/// A warning Cargo shows with the build's output.
pub(crate) fn warn(message: &str) {
    println!("cargo:warning={message}");
}

/// Links `object` into the package's binaries.
pub(crate) fn link_into_binaries(object: &Path) {
    println!("cargo:rustc-link-arg-bins={}", object.display());
}

/// Makes MSVC's linker write a digest where an executable's time stamp was,
/// so linking the same objects again gives the same file. Cargo removes the
/// last link's `.pdb` before it links; `link.exe` would update it in place,
/// and its identity goes into the executable. Not `rustc-link-arg-bins`: Cargo
/// refuses that in a package without a binary.
pub(crate) fn link_reproducibly() {
    println!("cargo:rustc-link-arg=/Brepro");
}

/// The Rust expression a generated file names `path` with, for
/// `include_str!` and `include_bytes!`: from the package's own directory,
/// so the file says nothing about the machine that built it (L2-F25). Only
/// a path outside the package is written in full.
pub(crate) fn literal(project: &Path, path: &Path) -> String {
    match path.strip_prefix(project) {
        Ok(relative) => {
            let relative = relative.components().fold(String::new(), |text, component| {
                text + "/" + &component.as_os_str().to_string_lossy()
            });
            format!("::core::concat!(::core::env!(\"CARGO_MANIFEST_DIR\"), {relative:?})")
        }
        Err(_) => format!("{:?}", path.to_string_lossy()),
    }
}

/// The operating system and environment of the target being built
/// (`CARGO_CFG_TARGET_OS`, `CARGO_CFG_TARGET_ENV`), never the machine
/// running the build script; `None` outside a build script.
pub(crate) fn target() -> (Option<String>, Option<String>) {
    let os = std::env::var("CARGO_CFG_TARGET_OS").ok();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").ok();
    (os, env)
}

/// Whether `path` is a directory: an input, like [`is_file`].
pub(crate) fn is_dir(path: &Path) -> bool {
    #[cfg(test)]
    trace::record(|trace| trace.read.insert(path.to_path_buf()));
    path.is_dir()
}

/// Whether `path` is a file: an input, since its appearing changes the
/// output.
pub(crate) fn is_file(path: &Path) -> bool {
    #[cfg(test)]
    trace::record(|trace| trace.read.insert(path.to_path_buf()));
    path.is_file()
}

/// Reads an input.
pub(crate) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(test)]
    trace::record(|trace| trace.read.insert(path.to_path_buf()));
    std::fs::read(path).map_err(|error| context("reading", path, &error))
}

/// Reads a text input.
pub(crate) fn read_to_string(path: &Path) -> std::io::Result<String> {
    #[cfg(test)]
    trace::record(|trace| trace.read.insert(path.to_path_buf()));
    std::fs::read_to_string(path).map_err(|error| context("reading", path, &error))
}

/// The project's `rustnative.toml` as `T`. A project without one gets
/// `T::default()`; one that does not parse is an error, never the default
/// (L2-F8). Not watched here: the CLI reads it too, and a build script
/// watches what it reads.
pub(crate) fn config<T: serde::de::DeserializeOwned + Default>(
    project: &Path,
) -> Result<T, BuildError> {
    let path = project.join("rustnative.toml");
    if !is_file(&path) {
        return Ok(T::default());
    }
    let text = read_to_string(&path).map_err(BuildError::ManifestUnreadable)?;
    parsed(&text).map_err(|cause| BuildError::Manifest { path, cause })
}

/// `text`, a `rustnative.toml`, as `T`: its `schema` is looked at first.
pub(crate) fn parsed<T: serde::de::DeserializeOwned>(
    text: &str,
) -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
    // What is no TOML at all is said by the second reading, with its place.
    if let Ok(table) = text.parse::<toml::Table>() {
        rustnative_style::schema::check("rustnative.toml", table.get("schema"))?;
    }
    Ok(toml::from_str(text)?)
}

/// Every file under `directory`, sorted, skipping names that start with a
/// dot (`.env`, `.DS_Store`) except `.well-known`, which App Links and
/// `apple-app-site-association` must be served from. Symbolic links are
/// followed, but a directory that contains itself is an error rather than
/// an endless walk (L2-F22).
pub(crate) fn files(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    walk(directory, &mut Vec::new(), &mut found)?;
    Ok(found)
}

fn walk(
    directory: &Path,
    ancestors: &mut Vec<PathBuf>,
    found: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    #[cfg(test)]
    trace::record(|trace| trace.read.insert(directory.to_path_buf()));
    let canonical =
        std::fs::canonicalize(directory).map_err(|error| context("reading", directory, &error))?;
    if ancestors.contains(&canonical) {
        return Err(std::io::Error::other(format!(
            "{} is a link to a directory that contains it",
            directory.display()
        )));
    }
    let mut entries = std::fs::read_dir(directory)
        .map_err(|error| context("reading", directory, &error))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| context("reading", directory, &error))?;
    entries.sort();
    ancestors.push(canonical);
    for path in entries {
        let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
        if name.starts_with('.') && name != ".well-known" {
            continue;
        }
        if path.is_dir() {
            walk(&path, ancestors, found)?;
        } else {
            found.push(path);
        }
    }
    ancestors.pop();
    Ok(())
}

/// Writes an output: its directory is created, unchanged content is not
/// rewritten, and new content replaces the old in one rename, so a reader
/// sees the old file or the new one, never a part.
pub(crate) fn write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| context("writing", path, &error))?;
    }
    if std::fs::read(path).is_ok_and(|old| old == contents) {
        return Ok(());
    }
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written =
        std::fs::write(&temporary, contents).and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup of a temporary file; the write's own error is reported"
        )]
        let _ = std::fs::remove_file(&temporary);
        return Err(context("writing", path, &error));
    }
    Ok(())
}

/// Every file under an output directory, none when it does not exist.
/// Outputs are not inputs, so the walk is not traced, and links are not
/// followed (a link loop is not walked).
pub(crate) fn outputs(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            } else {
                found.push(entry.path());
            }
        }
    }
    found
}

/// Removes an output.
pub(crate) fn remove(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).map_err(|error| context("removing", path, &error))
}

fn context(doing: &str, path: &Path, error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("{doing} {}: {error}", path.display()))
}

/// What a generator read and what it told Cargo to watch, recorded on the
/// current thread (tests only).
#[cfg(test)]
pub(crate) mod trace {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    /// The files and directories read, and the paths watched.
    #[derive(Debug, Default)]
    pub(crate) struct Trace {
        pub(crate) read: BTreeSet<PathBuf>,
        pub(crate) watched: BTreeSet<PathBuf>,
        /// The environment variables watched.
        pub(crate) watched_env: BTreeSet<String>,
    }

    impl Trace {
        /// Every input read that no trigger covers: a trigger on a
        /// directory covers everything under it, as Cargo scans it.
        pub(crate) fn unwatched(&self) -> Vec<&PathBuf> {
            self.read
                .iter()
                .filter(|read| !self.watched.iter().any(|watched| read.starts_with(watched)))
                .collect()
        }
    }

    thread_local! {
        static CURRENT: RefCell<Option<Trace>> = const { RefCell::new(None) };
    }

    pub(super) fn record(change: impl FnOnce(&mut Trace) -> bool) {
        CURRENT.with(|current| {
            if let Some(trace) = current.borrow_mut().as_mut() {
                change(trace);
            }
        });
    }

    /// Runs `body`, returning its result and what it read and watched.
    pub(crate) fn traced<T>(body: impl FnOnce() -> T) -> (T, Trace) {
        CURRENT.with(|current| *current.borrow_mut() = Some(Trace::default()));
        let result = body();
        let trace = CURRENT.with(|current| current.borrow_mut().take()).unwrap_or_default();
        (result, trace)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_missing_build_directory_is_an_error_not_the_current_directory() {
        // L2-RP2. Read through `variable`, not `from_env`, so the test
        // needs no change to the process environment.
        let error = variable("RUSTNATIVE_BUILD_TEST_NEVER_SET").expect_err("unset");
        assert!(
            error.to_string().contains("RUSTNATIVE_BUILD_TEST_NEVER_SET is not set"),
            "{error}"
        );
    }

    #[test]
    fn an_output_that_cannot_be_written_is_an_error() {
        // L2-F21: the output's directory is a file.
        let root = scratch("unwritable");
        std::fs::write(root.join("out"), "a file").expect("write");
        let error = write(&root.join("out").join("theme.rs"), b"code").expect_err("unwritable");
        assert!(error.to_string().contains("writing"), "{error}");
    }

    #[test]
    fn a_write_replaces_the_old_file_and_leaves_nothing_beside_it() {
        let root = scratch("replace");
        let target = root.join("deep").join("theme.rs");
        write(&target, b"old").expect("first");
        write(&target, b"new").expect("second");
        assert_eq!(std::fs::read(&target).expect("read"), b"new");
        let names: Vec<_> = std::fs::read_dir(target.parent().expect("parent"))
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, ["theme.rs"], "no temporary file is left behind");
    }

    #[test]
    fn dotfiles_are_not_walked() {
        let root = scratch("dotfiles");
        std::fs::create_dir_all(root.join(".git")).expect("dir");
        std::fs::write(root.join(".git").join("config"), "x").expect("write");
        std::fs::write(root.join(".env"), "SECRET=1").expect("write");
        std::fs::write(root.join("app.js"), "x").expect("write");
        assert_eq!(files(&root).expect("walk"), [root.join("app.js")]);
    }

    #[test]
    fn well_known_is_walked_though_it_starts_with_a_dot() {
        // App Links and `apple-app-site-association` are served from
        // `/.well-known/`.
        let root = scratch("well-known");
        std::fs::create_dir_all(root.join(".well-known")).expect("dir");
        std::fs::write(root.join(".well-known").join("assetlinks.json"), "[]").expect("write");
        std::fs::write(root.join(".env"), "SECRET=1").expect("write");
        assert_eq!(files(&root).expect("walk"), [root.join(".well-known").join("assetlinks.json")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_looping_directory_link_is_an_error_and_a_plain_one_is_followed() {
        // L2-F22: a link to an ancestor, or two directories linking to
        // each other, walked forever.
        use std::os::unix::fs::symlink;

        let root = scratch("loop-self");
        std::fs::create_dir_all(root.join("a")).expect("dir");
        std::fs::write(root.join("a").join("x.txt"), "x").expect("write");
        symlink("..", root.join("a").join("up")).expect("link");
        let error = files(&root).expect_err("a link to its own ancestor");
        assert!(error.to_string().contains("contains it"), "{error}");

        let root = scratch("loop-mutual");
        std::fs::create_dir_all(root.join("p")).expect("dir");
        std::fs::create_dir_all(root.join("q")).expect("dir");
        symlink("../q", root.join("p").join("toq")).expect("link");
        symlink("../p", root.join("q").join("top")).expect("link");
        let error = files(&root).expect_err("two directories linking to each other");
        assert!(error.to_string().contains("contains it"), "{error}");

        let root = scratch("loop-none");
        std::fs::create_dir_all(root.join("real")).expect("dir");
        std::fs::write(root.join("real").join("one.txt"), "1").expect("write");
        symlink("real", root.join("alias")).expect("link");
        let found = files(&root).expect("a link that does not loop is followed");
        assert_eq!(found, [root.join("alias").join("one.txt"), root.join("real").join("one.txt")]);
    }

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir()
            .join(format!("rustnative-build-script-{name}-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("a scratch folder");
        directory
    }
}
