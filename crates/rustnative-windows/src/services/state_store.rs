//! Persisted component state on disk, under the user's local app-data
//! folder: `%LOCALAPPDATA%\<app-id>\state\`, in the crash-safe format of
//! `rustnative_core::services::FileStateStore`.
//!
//! That engine is shared with the Linux, Android, and terminal backends: one
//! file per key named by a hash of the key and holding the key itself and a
//! checksum, written with `rustnative_core::fs::write_atomic` (on Windows,
//! `std::fs::rename` over the old file, then `FlushFileBuffers` on the new
//! one), with the previous value kept for a disk that tears a write, and
//! damaged files moved to `quarantine\`. Files this store wrote before the
//! checksum existed (format version 0) are still read.

use std::path::{Path, PathBuf};

use rustnative_core::{ServiceError, StateChange, StateStore};

/// A [`StateStore`] that keeps each key in its own crash-safe file.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
///
/// use rustnative_core::Services;
/// use rustnative_windows::FileStateStore;
///
/// let store = FileStateStore::for_app("com.example.notes")?;
/// let services = Services::default().with_state_store(Arc::new(store));
/// # Ok::<(), rustnative_core::ServiceError>(())
/// ```
#[derive(Debug, Clone)]
pub struct FileStateStore(rustnative_core::services::FileStateStore);

impl FileStateStore {
    /// The store for application `app_id`, in
    /// `%LOCALAPPDATA%\<app-id>\state\`.
    ///
    /// `app_id` is a reverse domain name (`com.example.notes`), held to the
    /// same rule as `rustnative.toml`'s `app.id` and `AppIdentity`
    /// ([`rustnative_core::app_id::check`]), so it is one plain folder name.
    ///
    /// # Errors
    ///
    /// `app_id` is no such name, `LOCALAPPDATA` is not set, or the folder
    /// could not be created.
    pub fn for_app(app_id: &str) -> Result<Self, ServiceError> {
        let app_id = rustnative_core::app_id::checked(app_id)
            .map_err(|error| ServiceError::new(error.to_string()))?;
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| ServiceError::new("LOCALAPPDATA is not set"))?;
        Self::in_directory(Path::new(&base).join(app_id).join("state"))
    }

    /// A store in `directory`, created if it does not exist.
    ///
    /// # Errors
    ///
    /// The folder could not be created or listed.
    pub fn in_directory(directory: impl Into<PathBuf>) -> Result<Self, ServiceError> {
        rustnative_core::services::FileStateStore::in_directory(directory).map(Self)
    }

    /// The folder this store writes to.
    #[must_use]
    pub fn directory(&self) -> &Path {
        self.0.directory()
    }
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

    /// A fresh, empty folder under the system temp directory.
    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rust-native-state-{name}-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        directory
    }

    #[test]
    fn a_saved_value_loads_back_and_removing_it_forgets_it() {
        let store = FileStateStore::in_directory(scratch("round-trip")).unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap(), None);
        store.save("app::Root/list#scroll", b"120").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap().as_deref(), Some(&b"120"[..]));
        store.save("app::Root/list#scroll", b"240").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap().as_deref(), Some(&b"240"[..]));
        store.remove("app::Root/list#scroll").unwrap();
        assert_eq!(store.load("app::Root/list#scroll").unwrap(), None);
        store.remove("app::Root/list#scroll").unwrap();
    }

    // L3-F18: the store beneath reports it, and so must this one.
    #[test]
    fn a_save_lost_to_a_damaged_file_is_reported() {
        let store = FileStateStore::in_directory(scratch("torn")).unwrap();
        store.save("key", b"first").unwrap();
        store.save("key", b"second").unwrap();
        for entry in std::fs::read_dir(store.directory()).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "state") {
                std::fs::write(path, b"torn").unwrap();
            }
        }
        let mut lost = Vec::new();
        let loaded = store.load_reporting("key", &mut |error| lost.push(error.to_string()));
        assert_eq!(loaded.unwrap().as_deref(), Some(&b"first"[..]), "the save before it");
        assert_eq!(lost.len(), 1, "{lost:?}");
    }

    #[test]
    fn long_keys_with_any_characters_are_stored() {
        let store = FileStateStore::in_directory(scratch("long")).unwrap();
        let key = format!("{}/<:\"|?*>\u{2713}", "segment/".repeat(80));
        store.save(&key, b"ok").unwrap();
        assert_eq!(store.load(&key).unwrap().as_deref(), Some(&b"ok"[..]));
    }

    #[test]
    fn unusable_application_ids_are_refused() {
        // L5-F1: what the host refuses, a direct call refuses too.
        for id in ["", "..", "a/b", "a\\b", "c:", "what?", "notes", "con.example", "com.example."] {
            assert!(FileStateStore::for_app(id).is_err(), "{id:?} must be refused");
        }
    }
}
