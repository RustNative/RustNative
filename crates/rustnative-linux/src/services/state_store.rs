//! Persisted component state on disk, under the XDG state directory:
//! `$XDG_STATE_HOME/<app-id>/state/` (by default `~/.local/state/…`), in the
//! crash-safe format of `rustnative_core::services::FileStateStore`.

use std::path::{Path, PathBuf};

use rustnative_core::{ServiceError, StateChange, StateStore};

/// A [`StateStore`] that keeps each key in its own crash-safe file.
///
/// ```no_run
/// use std::sync::Arc;
///
/// use rustnative_core::Services;
/// use rustnative_linux::FileStateStore;
///
/// let store = FileStateStore::for_app("com.example.Notes")?;
/// let services = Services::default().with_state_store(Arc::new(store));
/// # Ok::<(), rustnative_core::ServiceError>(())
/// ```
#[derive(Debug, Clone)]
pub struct FileStateStore(rustnative_core::services::FileStateStore);

impl FileStateStore {
    /// The store for application `app_id`, in `$XDG_STATE_HOME/<app-id>/state`
    /// (`~/.local/state/<app-id>/state` when the variable is unset).
    ///
    /// `app_id` is a reverse domain name (`com.example.Notes`), held to the
    /// same rule as `rustnative.toml`'s `app.id` and `AppIdentity`
    /// ([`rustnative_core::app_id::check`]), so it is one plain directory
    /// name.
    ///
    /// # Errors
    ///
    /// `app_id` is no such name, no home directory is known, or the
    /// directory could not be created.
    pub fn for_app(app_id: &str) -> Result<Self, ServiceError> {
        let app_id = rustnative_core::app_id::checked(app_id)
            .map_err(|error| ServiceError::new(error.to_string()))?;
        let base = state_home(|name| std::env::var_os(name))
            .ok_or_else(|| ServiceError::new("neither XDG_STATE_HOME nor HOME is set"))?;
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

/// `$XDG_STATE_HOME`, or `$HOME/.local/state` per the XDG Base Directory
/// specification (a relative `XDG_STATE_HOME` is invalid and ignored).
fn state_home(variable: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    variable("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| variable("HOME").map(|home| PathBuf::from(home).join(".local").join("state")))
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
            std::env::temp_dir().join(format!("rustnative-state-{}", std::process::id()));
        let files = Files(FileStateStore::in_directory(&directory).expect("a store"));
        let outcome = rustnative_conformance::services::state_store(&files);
        std::fs::remove_dir_all(&directory).expect("cleaned up");
        assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
    }

    // L3-F18: the store beneath reports it, and so must this one.
    #[test]
    fn a_save_lost_to_a_damaged_file_is_reported() {
        let directory =
            std::env::temp_dir().join(format!("rustnative-state-torn-{}", std::process::id()));
        let store = FileStateStore::in_directory(&directory).expect("a store");
        store.save("key", b"first").expect("the store's files");
        store.save("key", b"second").expect("the store's files");
        for entry in std::fs::read_dir(store.directory()).expect("the store's files") {
            let path = entry.expect("the store's files").path();
            if path.extension().is_some_and(|extension| extension == "state") {
                std::fs::write(path, b"torn").expect("the store's files");
            }
        }
        let mut lost = Vec::new();
        let loaded = store.load_reporting("key", &mut |error| lost.push(error.to_string()));
        std::fs::remove_dir_all(&directory).expect("cleaned up");
        assert_eq!(
            loaded.expect("the store's files").as_deref(),
            Some(&b"first"[..]),
            "the save before it"
        );
        assert_eq!(lost.len(), 1, "{lost:?}");
    }

    #[test]
    fn the_state_home_follows_the_xdg_specification() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).into())
            }
        };
        assert_eq!(
            state_home(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])),
            Some(PathBuf::from("/s"))
        );
        assert_eq!(
            state_home(env(&[("XDG_STATE_HOME", "relative"), ("HOME", "/h")])),
            Some(PathBuf::from("/h/.local/state"))
        );
        assert_eq!(state_home(env(&[])), None);
        // L5-F1: what the host refuses, a direct call refuses too.
        for id in ["", "..", "a/b", "notes", "con.example", "com.example."] {
            assert!(FileStateStore::for_app(id).is_err(), "{id:?} must be refused");
        }
    }
}
