//! Persisted component state on disk, where the system keeps what belongs to
//! an application: `~/Library/Application Support/<app-id>/state`, in the
//! crash-safe format of `rustnative_core::services::FileStateStore`. An
//! application in a sandbox has a `Library` of its own there.

use std::path::{Path, PathBuf};

use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask};
use rustnative_core::{ServiceError, StateChange, StateStore};

/// A [`StateStore`] that keeps each key in its own crash-safe file.
#[derive(Debug, Clone)]
pub struct FileStateStore(rustnative_core::services::FileStateStore);

impl FileStateStore {
    /// The store for application `app_id`, in its own folder of the person's
    /// `Application Support`.
    ///
    /// # Errors
    ///
    /// `app_id` is not a reverse domain name
    /// ([`rustnative_core::app_id::check`]), the person has no such folder, or
    /// it could not be created.
    pub fn for_app(app_id: &str) -> Result<Self, ServiceError> {
        let app_id = rustnative_core::app_id::checked(app_id).map_err(ServiceError::from_error)?;
        let base = support().ok_or_else(|| {
            ServiceError::new("the system names no Application Support folder for this person")
        })?;
        Self::in_directory(base.join(app_id).join("state"))
    }

    /// A store in `directory`, created if it does not exist.
    ///
    /// # Errors
    ///
    /// The directory could not be created or listed.
    pub fn in_directory(directory: impl Into<PathBuf>) -> Result<Self, ServiceError> {
        rustnative_core::services::FileStateStore::in_directory(directory).map(Self)
    }

    /// The directory this store writes to.
    #[must_use]
    pub fn directory(&self) -> &Path {
        self.0.directory()
    }
}

/// The person's `Application Support`.
fn support() -> Option<PathBuf> {
    let urls = NSFileManager::defaultManager().URLsForDirectory_inDomains(
        NSSearchPathDirectory::ApplicationSupportDirectory,
        NSSearchPathDomainMask::UserDomainMask,
    );
    let path = PathBuf::from(urls.firstObject()?.path()?.to_string());
    path.is_absolute().then_some(path)
}

impl StateStore for FileStateStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.load(key)
    }

    fn load_reporting(
        &self,
        key: &str,
        report: &mut dyn FnMut(ServiceError),
    ) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.load_reporting(key, report)
    }

    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.0.save(key, value)
    }

    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.0.remove(key)
    }

    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.0.update(key, change)
    }

    fn quarantine(&self, key: &str) -> Result<(), ServiceError> {
        self.0.quarantine(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_store_keeps_the_conformance_suites_promises() {
        struct Files(FileStateStore);
        impl rustnative_conformance::services::ServiceHost for Files {
            fn services(&self) -> rustnative_core::Services {
                rustnative_core::Services::default()
                    .with_state_store(std::sync::Arc::new(self.0.clone()))
            }
        }
        let directory =
            std::env::temp_dir().join(format!("rustnative-apple-state-{}", std::process::id()));
        let files = Files(FileStateStore::in_directory(&directory).expect("a store"));
        let outcome = rustnative_conformance::services::state_store(&files);
        std::fs::remove_dir_all(&directory).expect("cleaned up");
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
    }

    // It is not created: the folder is the person's own.
    #[test]
    fn an_applications_state_is_in_its_own_folder_of_application_support() {
        let base = support().expect("a folder");
        assert!(base.ends_with("Library/Application Support"), "{}", base.display());
        for refused in ["", "notes", "../x.y", "a/b.c"] {
            FileStateStore::for_app(refused).expect_err(refused);
        }
    }
}
