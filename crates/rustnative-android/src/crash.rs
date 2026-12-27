//! Crash capture on Android (`PLAN.md` Milestone 51): the portable report of
//! `rustnative_core::crash`, kept in the package's own files directory
//! (`getFilesDir()/crashes`), where nothing else can read it.

pub use rustnative_core::crash::{CrashReport, installed, record_tree, reports};

/// Turns crash capture on for this application at `version`.
///
/// # Errors
///
/// There is no files directory (the activity has not started), or no private
/// one for the reports in it.
#[cfg(target_os = "android")]
pub fn install(version: &str) -> Result<(), rustnative_core::ServiceError> {
    let directory = crate::services::files_dir()?.join("crashes");
    rustnative_core::crash::install_in(directory, version)
        .map_err(|error| rustnative_core::ServiceError::new(error.to_string()))
}
