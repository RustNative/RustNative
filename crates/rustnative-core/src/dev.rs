//! What a development run adds (`PLAN.md` Milestone 43): `rustnative dev`
//! starts the application with `RUSTNATIVE_DEV=1`, and the application
//! then reports panics with their source position — the `.rsx` position
//! when the panicking code was lowered from markup — and finds the
//! development resources its `rustnative.toml` declares.
//!
//! ```
//! // Outside `rustnative dev` there is nothing to find.
//! assert!(rustnative_core::dev::resource("uploads").is_none() || rustnative_core::dev::is_dev());
//! ```

use std::cell::RefCell;
use std::path::PathBuf;

/// The environment variable `rustnative dev` sets.
pub const DEV_VARIABLE: &str = crate::env::DEV.name();

/// Whether this is a development run: [`DEV_VARIABLE`] is `1` in a debug
/// build (a release build is never one, `L3-F44`).
#[must_use]
pub fn is_dev() -> bool {
    crate::env::DEV.is_on()
}

/// Which build of its development run this process is, as `rustnative dev web`
/// calls it (`RUSTNATIVE_DEV_BUILD`): another for each start of the server.
/// `None` outside such a run.
#[must_use]
pub fn build() -> Option<String> {
    crate::env::DEV_BUILD.get().filter(|_| is_dev())
}

/// The folder or file `rustnative dev` provisioned for the resource `name`
/// declared in `rustnative.toml`'s `[resources]` (passed as
/// `RUSTNATIVE_RESOURCE_<NAME>`), if it did. A release build has none: it
/// never substitutes a file because of the environment (`L3-F44`).
#[must_use]
pub fn resource(name: &str) -> Option<PathBuf> {
    crate::env::resource(name).map(PathBuf::from)
}

/// Where a panic happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanicSite {
    /// What it said.
    pub message: String,
    /// The Rust file, line, and column.
    pub file: String,
    /// The line.
    pub line: u32,
    /// The column.
    pub column: u32,
    /// The `.rsx` file the Rust file was lowered from, when it was.
    pub markup: Option<String>,
    /// The column in [`Self::markup`] — the Rust column with the text
    /// lowering inserted before it on that line taken away (`L3-RP13`).
    pub markup_column: Option<u32>,
}

impl std::fmt::Display for PanicSite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (file, column) = match &self.markup {
            Some(markup) => (markup.as_str(), self.markup_column.unwrap_or(self.column)),
            None => (self.file.as_str(), self.column),
        };
        write!(f, "{}\n\nat {file}:{}:{column}", self.message, self.line)
    }
}

thread_local! {
    /// This thread's last panic: the UI thread's, read on the UI thread,
    /// is never a worker's (`L3-RP13`).
    static LAST_PANIC: RefCell<Option<PanicSite>> = const { RefCell::new(None) };
}

/// The source map `rustnative_build::compile_rsx` writes beside a lowered
/// file (`<file>.map`; `rustnative_markup::SourceMap`'s format).
#[derive(Debug, serde::Deserialize)]
struct SourceMap {
    source: String,
    #[serde(default)]
    lines: std::collections::BTreeMap<usize, Vec<(usize, isize)>>,
}

impl SourceMap {
    fn read(file: &str) -> Option<Self> {
        let map = std::fs::read_to_string(format!("{file}.map")).ok()?;
        serde_json::from_str(&map).ok()
    }

    /// The `.rsx` column of `column` on `line` of the lowered file —
    /// `rustnative_markup::SourceMap::to_source`'s rule, which a
    /// conformance test holds this to.
    fn to_source(&self, line: usize, column: usize) -> usize {
        let Some(edits) = self.lines.get(&line) else { return column };
        let mut shift: isize = 0;
        for (at, inserted) in edits {
            if column < *at {
                break;
            }
            let end = at.saturating_add_signed(*inserted);
            if *inserted > 0 && column < end {
                return at.saturating_add_signed(-shift);
            }
            shift += inserted;
        }
        column.saturating_add_signed(-shift)
    }
}

/// The `.rsx` file `file` was lowered from, read from the source map
/// `rustnative_build::compile_rsx` writes beside it (`<file>.map`). Lowering
/// keeps lines, so the line is the same.
#[must_use]
pub fn markup_source(file: &str) -> Option<String> {
    SourceMap::read(file).map(|map| map.source)
}

/// The `.rsx` file and column of `(line, column)` in lowered file `file`,
/// when it was lowered from markup: the column with what lowering inserted
/// before it on that line taken away.
#[must_use]
pub fn markup_position(file: &str, line: u32, column: u32) -> Option<(String, u32)> {
    let map = SourceMap::read(file)?;
    let line = usize::try_from(line).ok()?;
    let column = map.to_source(line, usize::try_from(column).ok()?);
    Some((map.source, u32::try_from(column).unwrap_or(u32::MAX)))
}

/// In a development run, records where each panic happens (and still
/// reports it as before), for [`take_panic`]. Does nothing otherwise.
pub fn capture_panics() {
    if is_dev() {
        install_capture();
    }
}

fn install_capture() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with a non-string payload".to_owned());
        if let Some(location) = info.location() {
            let markup = markup_position(location.file(), location.line(), location.column());
            let site = PanicSite {
                message,
                file: location.file().to_owned(),
                line: location.line(),
                column: location.column(),
                markup_column: markup.as_ref().map(|(_, column)| *column),
                markup: markup.map(|(file, _)| file),
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panic during the thread's own teardown has nowhere to be kept"
            )]
            let _ = LAST_PANIC.try_with(|last| last.replace(Some(site)));
        }
        previous(info);
    }));
}

/// The last panic [`capture_panics`] recorded on this thread, if any — so
/// the UI thread never reports a worker thread's panic as its own.
#[must_use]
pub fn take_panic() -> Option<PanicSite> {
    LAST_PANIC.with(RefCell::take)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lowered_file_names_the_markup_it_came_from() {
        let directory = std::env::temp_dir().join(format!("rustnative-dev-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let lowered = directory.join("app.rs");
        std::fs::write(
            format!("{}.map", lowered.display()),
            r#"{"source":"src/app.rsx","lines":{}}"#,
        )
        .unwrap();
        assert_eq!(markup_source(&lowered.display().to_string()).as_deref(), Some("src/app.rsx"));
        assert_eq!(markup_source("no/such/file.rs"), None);
        let site = PanicSite {
            message: "boom".into(),
            file: lowered.display().to_string(),
            line: 12,
            column: 5,
            markup: Some("src/app.rsx".into()),
            markup_column: None,
        };
        assert!(site.to_string().ends_with("at src/app.rsx:12:5"));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(directory);
    }

    // L3-RP13
    #[test]
    fn a_panic_after_an_insertion_names_the_markup_column() {
        let directory =
            std::env::temp_dir().join(format!("rustnative-dev-column-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let lowered = directory.join("app.rs").display().to_string();
        // Line 3 gained 9 characters at column 5 (`Node::new(` for `<`).
        std::fs::write(
            format!("{lowered}.map"),
            r#"{"source":"src/app.rsx","lines":{"3":[[5,9]]}}"#,
        )
        .unwrap();
        assert_eq!(markup_position(&lowered, 3, 20), Some(("src/app.rsx".into(), 11)));
        assert_eq!(markup_position(&lowered, 3, 2), Some(("src/app.rsx".into(), 2)));
        assert_eq!(markup_position(&lowered, 4, 20), Some(("src/app.rsx".into(), 20)));
        let site = PanicSite {
            message: "boom".into(),
            file: lowered.clone(),
            line: 3,
            column: 20,
            markup: Some("src/app.rsx".into()),
            markup_column: Some(11),
        };
        assert!(site.to_string().ends_with("at src/app.rsx:3:11"), "{site}");
        #[expect(clippy::let_underscore_must_use, reason = "best-effort cleanup")]
        let _ = std::fs::remove_dir_all(directory);
    }

    // L3-RP13
    #[test]
    fn a_worker_threads_panic_is_not_the_ui_threads() {
        install_capture();
        let worker = std::thread::spawn(|| {
            let caught = std::panic::catch_unwind(|| panic!("worker"));
            assert!(caught.is_err());
            take_panic().map(|site| site.message)
        });
        assert_eq!(worker.join().unwrap().as_deref(), Some("worker"), "the worker's own");
        assert_eq!(take_panic(), None, "never this thread's");
    }
}
