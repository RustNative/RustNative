//! Every version of the state file format still loads (Task 3.9 step 2):
//! the files in `tests/fixtures/state/` are frozen, never edited. A format
//! change is a new version and a new fixture.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::path::PathBuf;

use rustnative_core::StateStore;
use rustnative_core::services::FileStateStore;

const KEY: &str = "main/editor#draft";

/// A store holding only `fixture`, under the name the store gives `KEY`.
fn store_with(fixture: &str) -> FileStateStore {
    let directory = std::env::temp_dir()
        .join(format!("rustnative-state-format-{fixture}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let store = FileStateStore::in_directory(&directory).unwrap();
    store.save(KEY, b"placeholder").unwrap();
    let file = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|extension| extension == "state"))
        .unwrap();
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/state").join(fixture);
    std::fs::copy(fixture, file).unwrap();
    store
}

#[test]
fn fixture_v1_still_loads() {
    let store = store_with("v1.state");
    assert_eq!(store.load(KEY).unwrap().as_deref(), Some(&b"\"Dear Ada,\""[..]));
}

/// Version 0: the Windows store's files from before the checksum.
#[test]
fn fixture_v0_still_loads() {
    let store = store_with("v0.state");
    assert_eq!(store.load(KEY).unwrap().as_deref(), Some(&b"\"Dear Ada,\""[..]));
}
