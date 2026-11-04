//! The accept loop is one implementation kept in two crates (the sync
//! crate cannot depend on the server crate without `server`): the two
//! copies must be the same file, byte for byte (L9-F46).

#[test]
fn the_sync_and_server_accept_loops_are_the_same_file() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let ours = std::fs::read_to_string(here.join("src/listen.rs")).unwrap_or_default();
    let Ok(theirs) = std::fs::read_to_string(here.join("../rustnative-server/src/listen.rs"))
    else {
        return; // Built outside the workspace (a published crate).
    };
    assert!(
        ours == theirs,
        "crates/rustnative-sync/src/listen.rs and crates/rustnative-server/src/listen.rs differ; \
         change both together"
    );
}
