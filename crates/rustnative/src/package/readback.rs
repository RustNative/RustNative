//! The archives this crate writes, read by a program that is not it: every
//! set of files comes back as it was given (plan task 9.2, L10-F16).
//!
//! The reader is libarchive's `bsdtar`, which reads all five formats, and
//! pacman reads its packages through libarchive too. It is
//! part of Windows (`tar.exe`), and `libarchive-tools` elsewhere.

use std::path::{Path, PathBuf};
use std::process::Command;

use proptest::prelude::*;

use super::linux::{File, deb, gzip_stored, pacman, rpm, tar, tool_or_skip};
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
    answer(Command::new(reader).arg(option).arg(archive))
}

fn answer(command: &mut Command) -> Vec<u8> {
    let output = command.output().expect("bsdtar runs");
    assert!(output.status.success(), "{command:?}: {}", String::from_utf8_lossy(&output.stderr));
    output.stdout
}

/// What `reader` finds in `bytes`, an archive or an mtree of one, as an mtree
/// it writes itself: a line for each file and folder, sorted.
fn described(reader: &Path, bytes: &[u8], extension: &str) -> Vec<String> {
    let path = std::env::temp_dir()
        .join(format!("rustnative-described-{}.{extension}", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let mut archive = std::ffi::OsString::from("@");
    archive.push(&path);
    let options = "--options=!all,type,mode,size,uid,gid,time,sha256";
    let tree =
        answer(Command::new(reader).args(["--format=mtree", options, "-cf", "-"]).arg(archive));
    std::fs::remove_file(&path).unwrap();
    let tree = String::from_utf8(tree).unwrap();
    let mut lines: Vec<_> =
        tree.lines().filter(|line| !line.starts_with('#')).map(str::to_owned).collect();
    lines.sort();
    lines
}

/// Says what `test` left out, also in a run that shows no output of the
/// tests that pass: the gate names it at its end.
fn say(test: &str, left_out: &str) {
    use std::io::Write as _;
    writeln!(std::io::stderr(), "\nskipped {test}: {left_out}").unwrap();
}

/// Each name an mtree gives with a digest, and the digest, sorted.
fn digests<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<(&'a str, &'a str)> {
    let mut found: Vec<_> = lines
        .filter_map(|line| {
            let digest = line.split_once(" sha256digest=")?.1;
            Some((line.split(' ').next()?, digest.split(' ').next()?))
        })
        .collect();
    found.sort_unstable();
    found
}

/// The text in `bytes`, which are gzip's.
fn unzipped(bytes: &[u8]) -> String {
    let path = std::env::temp_dir().join(format!("rustnative-unzipped-{}.gz", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let text = answer(Command::new("gzip").arg("-dc").arg(&path));
    std::fs::remove_file(&path).unwrap();
    String::from_utf8(text).unwrap()
}

/// The `key = value` lines of a `.PKGINFO`, as pacman takes them apart: at
/// the first `=`, without the spaces around each side.
fn fields(info: &[u8]) -> Vec<(String, String)> {
    let info = std::str::from_utf8(info).unwrap();
    info.lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (key, value) = line.split_once('=').unwrap();
            (key.trim().to_owned(), value.trim().to_owned())
        })
        .collect()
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
    let folder = prop_oneof![4 => "d[a-z0-9_. #=-]{0,6}[a-z0-9]", 1 => "d[a-z]{70}"];
    let path = (prop::collection::vec(folder, 0..3), "f[a-z0-9_. #=-]{0,12}[a-z0-9]").prop_map(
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
    // L10-F16: pacman checks an installed package against `.MTREE`, and
    // takes what it says of the package from `.PKGINFO`.
    #[test]
    fn property_a_pacman_packages_metadata_is_what_it_holds(
        files in files(),
        description in "[!-~é][ -~é]{0,20}[!-~é]",
        time in 0_u64..4_000_000_000,
    ) {
        let Some(reader) = reader() else { return Ok(()) };
        let metadata = pacman::Metadata {
            name: "notes",
            version: "1.2.3",
            release: "4",
            description: &description,
            packager: "Example <example@example.com>",
            arch: "x86_64",
            depends: &[("gtk4".to_owned(), Some("4.14")), ("libsoup3".to_owned(), None)],
        };
        let package = pacman::package(&metadata, &files, time).unwrap();

        let (names, data) = read(&reader, &package, "pkg.tar");
        let paths: Vec<_> = files.iter().map(|file| file.path.clone()).collect();
        let held: Vec<_> = names.iter().filter(|name| !name.ends_with('/')).cloned().collect();
        prop_assert_eq!(&held[..2], [".MTREE", ".PKGINFO"], "pacman reads them first");
        prop_assert_eq!(&held[2..], &paths[..]);
        let all = contents(&files, &paths);
        prop_assert!(data.ends_with(&all));

        // The two come before the files: stored, so found by their lengths.
        let info = pacman::pkginfo(&metadata, all.len() as u64, time);
        let own = data.len() - all.len();
        prop_assert_eq!(&data[own - info.len()..own], info.as_bytes());
        let size = all.len().to_string();
        let time = time.to_string();
        let expected = [
            ("pkgname", "notes"),
            ("pkgbase", "notes"),
            ("xdata", "pkgtype=pkg"),
            ("pkgver", "1.2.3-4"),
            ("pkgdesc", description.as_str()),
            ("builddate", time.as_str()),
            ("packager", "Example <example@example.com>"),
            ("size", size.as_str()),
            ("arch", "x86_64"),
            ("license", "custom"),
            ("depend", "gtk4>=4.14"),
            ("depend", "libsoup3"),
        ];
        let expected = expected.map(|(key, value)| (key.to_owned(), value.to_owned()));
        prop_assert_eq!(fields(info.as_bytes()), expected);

        // libarchive's own account of the package, digests and all, is the
        // one the package brings along, which leaves out only itself.
        let mut found = described(&reader, &package, "pkg.tar");
        found.retain(|line| !line.starts_with("./.MTREE "));
        let mut brought = described(&reader, &data[..own - info.len()], "mtree.gz");
        if cfg!(target_os = "macos") {
            // The one of macOS (3.7.4) counts the digests of an mtree anew,
            // from files that are not there: these are read from the
            // package's own lines.
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                say(
                    "package::readback::property_a_pacman_packages_metadata_is_what_it_holds",
                    "libarchive's reading of the digests, which this system's counts anew instead",
                );
            });
            let given = unzipped(&data[..own - info.len()]);
            let given = digests(given.lines());
            prop_assert_eq!(given.len(), files.len() + 1, "each file's, and `.PKGINFO`'s");
            prop_assert_eq!(given, digests(found.iter().map(String::as_str)));
            for line in brought.iter_mut().chain(&mut found) {
                line.truncate(line.find(" sha256digest=").unwrap_or(line.len()));
            }
        }
        prop_assert_eq!(brought, found);
    }
}
