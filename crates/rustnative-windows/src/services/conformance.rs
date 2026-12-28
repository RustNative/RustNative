//! The shared service suites (`rustnative_conformance::services`) against this
//! backend's real services (Task 3.10 step 2), in a folder and under a name of
//! the test's own.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use rustnative_conformance::services::{self, Outcome, ServiceHost};
use rustnative_core::Services;
use rustnative_core::product::SecureStorage as _;
use rustnative_core::services::FileDocuments;

use super::clipboard::WindowsClipboard;
use super::secure_storage::WindowsSecureStorage;
use super::state_store::FileStateStore;

/// The suites this backend's test does not run.
const LEFT_OUT: [(&str, &str); 6] = [
    ("storage", "the backend implements no `StorageService`: an application brings its own"),
    (
        "clipboard",
        "the person's own; `the_clipboard_keeps_the_conformance_suites_promises` runs it in a \
         window station of its own",
    ),
    ("work", "the backend implements no `WorkScheduler`"),
    (
        "http",
        "`services::http::tests::the_client_keeps_the_conformance_suites_http_promises` runs it, \
         with a server of its own",
    ),
    (
        "notifications",
        "they are shown in the person's notification centre, and Windows gives a test none of \
         its own",
    ),
    ("share", "the backend implements no `ShareService`"),
];

/// The real services, writing where nobody else reads.
struct Desktop {
    directory: PathBuf,
    secrets: WindowsSecureStorage,
}

impl Desktop {
    fn new(name: &str) -> Self {
        let own = format!("dev.rustnative.services-{name}-{}", std::process::id());
        let directory = std::env::temp_dir().join(&own);
        std::fs::create_dir_all(&directory).unwrap();
        Self { directory, secrets: WindowsSecureStorage::new(&own) }
    }
}

impl Drop for Desktop {
    /// Also when a suite failed: a credential outlives the process.
    fn drop(&mut self) {
        let gone = self.secrets.delete("rustnative.conformance.token");
        let removed = std::fs::remove_dir_all(&self.directory);
        if !std::thread::panicking() {
            gone.expect("the credential is removed");
            removed.expect("the folder is removed");
        }
    }
}

impl ServiceHost for Desktop {
    fn services(&self) -> Services {
        let store = FileStateStore::in_directory(self.directory.join("state")).unwrap();
        Services::default()
            .with_clipboard(Arc::new(WindowsClipboard))
            .with_secure_storage(Arc::new(self.secrets.clone()))
            .with_state_store(Arc::new(store))
            .with_documents(Arc::new(FileDocuments))
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    fn document_location(&self) -> Option<String> {
        // As a file dialog answers: a path, with a space and beyond ASCII.
        Some(self.directory.join("Entwürfe – 1.txt").display().to_string())
    }
}

#[test]
fn the_services_keep_the_conformance_suites_promises() {
    services::all(&Desktop::new("all"), &LEFT_OUT);
}

#[test]
#[ignore = "opens the clipboard, on a desktop its user's own: run it in a window station of its own; CI runs it with --ignored"]
fn the_clipboard_keeps_the_conformance_suites_promises() {
    let _clipboard = super::clipboard::test_lock();
    // Its message-only window is a USER object (`harness::exclusive`).
    let _exclusive = crate::native::harness::exclusive();
    assert_eq!(services::clipboard(&Desktop::new("clipboard")), Outcome::Passed);
}
