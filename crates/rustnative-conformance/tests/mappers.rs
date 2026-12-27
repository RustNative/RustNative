//! A mapper cannot be registered where it would never run (L6-F23), on any
//! backend: one that a thread keeps for itself is registered with the
//! application's proof of that thread (`UiThread`), and one that every
//! thread may run is kept for the whole process.

#![allow(clippy::unwrap_used, reason = "a failed expectation is the test failing")]

use std::path::Path;

#[test]
fn a_mapper_cannot_be_registered_where_it_would_never_run() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut backends = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let folder = entry.unwrap().path();
        let Ok(source) = std::fs::read_to_string(folder.join("src/mappers.rs")) else { continue };
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        let signature = source
            .split_once("pub fn register_mapper(")
            .and_then(|(_, rest)| rest.split_once(") {"))
            .map(|(signature, _)| signature)
            .unwrap();
        let reaches = if source.contains("thread_local!") {
            signature.contains(": &UiThread,")
        } else {
            source.contains("static MAPPERS: RwLock<") && signature.contains("Send + Sync")
        };
        assert!(reaches, "{name}: a mapper registered on another thread is never run");
        backends.push(name);
    }
    backends.sort();
    let expected =
        ["rustnative-android", "rustnative-linux", "rustnative-web", "rustnative-windows"];
    assert_eq!(backends, expected);
}
