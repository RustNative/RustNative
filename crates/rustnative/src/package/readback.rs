//! The archives this crate writes, read by a program that is not it: every
//! set of files comes back as it was given (plan task 9.2, L10-F16).
//!
//! The reader is libarchive's `bsdtar`, which reads all four formats. It is
//! part of Windows (`tar.exe`), and `libarchive-tools` elsewhere.

use std::path::{Path, PathBuf};
use std::process::Command;

use proptest::prelude::*;

use super::linux::{File, deb, gzip_stored, rpm, tar, tool_or_skip};
use super::zip;

fn reader() -> Option<PathBuf> {
    if !cfg!(windows) {
        return tool_or_skip("bsdtar");
    }
    // By its path: Git puts another `tar` on `PATH`.
    let system = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows says where it is"));
    Some(system.join("System32").join("tar.exe"))
}

fn run(reader: &Path, option: &str, archive: &Path) -> Vec<u8> {
    let output = Command::new(reader).arg(option).arg(archive).output().expect("bsdtar runs");
    assert!(
        output.status.success(),
        "{option} {}: {}",
        archive.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// What `reader` finds in `bytes`: the names, in order, and everything the
/// files hold, one after another.
fn read(reader: &Path, bytes: &[u8], extension: &str) -> (Vec<String>, Vec<u8>) {
    let path = std::env::temp_dir()
        .join(format!("rustnative-readback-{}.{extension}", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let names = String::from_utf8(run(reader, "-tf", &path)).unwrap();
    let data = run(reader, "-xOf", &path);
    std::fs::remove_file(&path).unwrap();
    (names.lines().map(str::to_owned).collect(), data)
}

/// Files with distinct paths, some long enough for ustar's second field, and
/// contents on both sides of what one stored gzip block holds.
fn files() -> impl Strategy<Value = Vec<File>> {
    let folder = prop_oneof![4 => "d[a-z0-9_.-]{0,6}[a-z0-9]", 1 => "d[a-z]{70}"];
    let path = (prop::collection::vec(folder, 0..3), "f[a-z0-9_.-]{0,12}[a-z0-9]").prop_map(
        |(folders, name)| folders.into_iter().chain([name]).collect::<Vec<_>>().join("/"),
    );
    let data = prop_oneof![
        6 => prop::collection::vec(any::<u8>(), 0..1200),
        1 => (65_530_usize..65_540).prop_map(|length| vec![7; length]),
    ];
    prop::collection::btree_map(path, (data, any::<bool>()), 1..8).prop_map(|files| {
        files
            .into_iter()
            .map(|(path, (data, executable))| File { path, data, executable })
            .collect()
    })
}

/// The contents of `files`, one after another in the order of `names`.
fn contents(files: &[File], names: &[String]) -> Vec<u8> {
    let file_at = |name: &String| files.iter().find(|file| file.path == *name);
    names.iter().filter_map(file_at).flat_map(|file| file.data.clone()).collect()
}

proptest! {
    // Each case starts eight processes, so 24 unless `PROPTEST_CASES` says
    // another number, which goes before this one. 100 000 take half an hour.
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn property_another_program_reads_back_every_file(files in files()) {
        let Some(reader) = reader() else { return Ok(()) };
        // They come sorted, by the map's keys.
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();

        let entries = files
            .iter()
            .map(|file| zip::Entry { name: file.path.clone(), data: file.data.clone() })
            .collect();
        let package = zip::archive(entries).unwrap();
        let (names, data) = read(&reader, &package, "zip");
        prop_assert_eq!(&names, &paths);
        prop_assert_eq!(data, contents(&files, &paths));
        // An installed application unpacks it with the updater's own reader.
        let unpacked = rustnative_update::package::stored_entries(&package).unwrap();
        let given: Vec<_> = files.iter().map(|file| (file.path.clone(), file.data.clone())).collect();
        prop_assert_eq!(unpacked, given);

        // A tar holds the folders too.
        let archive = tar(&files, 0).unwrap();
        let (names, data) = read(&reader, &gzip_stored(&archive), "tar.gz");
        let (folders, names): (Vec<_>, Vec<_>) =
            names.into_iter().partition(|name| name.ends_with('/'));
        // Outside the macro, which takes its condition's text for a format
        // string, where a brace is a placeholder.
        let is_there = |folder: Option<&str>| folders.iter().any(|name| folder == Some(name.as_str()));
        let every_folder = paths
            .iter()
            .all(|path| path.match_indices('/').all(|(at, _)| is_there(path.get(..=at))));
        prop_assert!(every_folder, "{:?} for {:?}", folders, paths);
        prop_assert_eq!(&names, &paths);
        prop_assert_eq!(data, contents(&files, &paths));

        let (names, data) = read(&reader, &deb(&files, &files, 0).unwrap(), "deb");
        prop_assert_eq!(names, ["debian-binary", "control.tar", "data.tar"]);
        prop_assert_eq!(data, [b"2.0\n".to_vec(), archive.clone(), archive].concat());

        let metadata = rpm::Metadata {
            name: "notes",
            version: "1.2.3",
            release: "1",
            summary: "Take notes",
            packager: "Example",
            arch: "x86_64",
            requires: &[],
        };
        let (names, data) = read(&reader, &rpm::rpm(&metadata, &files, 0).unwrap(), "rpm");
        let names: Vec<String> =
            names.iter().map(|name| name.trim_start_matches("./").to_owned()).collect();
        prop_assert_eq!(&names, &paths);
        prop_assert_eq!(data, contents(&files, &paths));
    }
}
