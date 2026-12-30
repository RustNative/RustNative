//! What the loops of `rustnative dev`, `rustnative dev web`, and `rustnative
//! test --watch` take for a save.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::dev::style_path;

/// Files, with when each last changed.
type Files = BTreeMap<PathBuf, SystemTime>;

/// How long after its first file a save is taken to be whole: an editor
/// writes several files one after the other, or one in pieces.
const WHOLE: Duration = Duration::from_millis(100);

/// A save.
pub(crate) struct Save {
    /// When it was seen.
    pub(crate) seen: Instant,
    /// The files that are new, changed, or gone.
    pub(crate) paths: Vec<PathBuf>,
}

/// A project's files as they were at the last save, so what is told of each
/// save is all that changed since the one before.
pub(crate) struct Watch {
    root: PathBuf,
    /// Folders of the project watched besides those of the application.
    also: &'static [&'static str],
    files: Files,
}

impl Watch {
    /// Watches the project in `root`, and its folders `also`. Made before a
    /// build, it finds what is saved while that runs.
    pub(crate) fn new(root: &Path, also: &'static [&'static str]) -> Self {
        let mut watch = Self { root: root.to_owned(), also, files: Files::new() };
        watch.files = watch.now();
        watch
    }

    fn now(&self) -> Files {
        let mut files = scan(&self.root);
        for folder in self.also {
            walk(&self.root.join(folder), &mut files);
        }
        files
    }

    /// What was saved since the last call, if anything was; waits for the
    /// rest of that save first.
    pub(crate) fn saved(&mut self) -> Option<Save> {
        self.saved_after(|| std::thread::sleep(WHOLE))
    }

    /// [`saved`](Self::saved), waiting for the rest as `whole` does.
    fn saved_after(&mut self, whole: impl FnOnce()) -> Option<Save> {
        if changed(&self.files, &self.now()).is_empty() {
            return None;
        }
        let seen = Instant::now();
        whole();
        // Told from the files that are kept: a file that is in the one and
        // not in the other would never be told of.
        let now = self.now();
        let paths = changed(&self.files, &now);
        self.files = now;
        (!paths.is_empty()).then_some(Save { seen, paths })
    }
}

/// The files the loop watches, with when each last changed: linked files
/// and folders too.
fn walk(directory: &Path, into: &mut Files) {
    walk_into(directory, into, &mut BTreeSet::new());
}

/// [`walk`], where `followed` is each folder a link has led to: a second
/// link to it is not followed, nor is one to a folder it is itself in, so a
/// circle of links ends.
fn walk_into(directory: &Path, into: &mut Files, followed: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let linked = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let found = if linked { std::fs::metadata(&path) } else { entry.metadata() };
        let Ok(found) = found else { continue };
        if !found.is_dir() {
            if let Ok(modified) = found.modified() {
                into.insert(path, modified);
            }
        } else if !linked || leads_elsewhere(directory, &path, followed) {
            walk_into(&path, into, followed);
        }
    }
}

/// Whether the link `link` in `directory` leads to a folder that is not
/// above it, and that no link has led to before.
fn leads_elsewhere(directory: &Path, link: &Path, followed: &mut BTreeSet<PathBuf>) -> bool {
    let (Ok(here), Ok(target)) =
        (crate::files::canonical(directory), crate::files::canonical(link))
    else {
        return false;
    };
    !here.starts_with(&target) && followed.insert(target)
}

pub(crate) fn scan(root: &Path) -> Files {
    let mut files = BTreeMap::new();
    for folder in ["src", "locales"] {
        walk(&root.join(folder), &mut files);
    }
    let named = ["Cargo.toml", "build.rs", crate::config::FILE_NAME].map(|file| root.join(file));
    for path in named.into_iter().chain([style_path(root)]) {
        if let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) {
            files.insert(path, modified);
        }
    }
    files
}

fn changed(before: &Files, after: &Files) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = after
        .iter()
        .filter(|(path, modified)| before.get(*path) != Some(*modified))
        .map(|(path, _)| path.clone())
        .collect();
    paths.extend(before.keys().filter(|path| !after.contains_key(*path)).cloned());
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rn-watch-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(root.join("app.css"), "").unwrap();
        root
    }

    fn save(path: &Path, at: Duration) {
        std::fs::write(path, "saved").unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + at).unwrap();
    }

    // Found in the review of the command line, 9: what the second look found
    // was told to nobody. "Save all" wrote the style file and then the Rust
    // file; the style was applied, and the Rust file never built.
    #[test]
    fn a_save_is_all_that_was_written_until_it_was_whole() {
        let root = project("whole");
        let (css, lib) = (root.join("app.css"), root.join("src/lib.rs"));
        let mut watch = Watch::new(&root, &[]);
        assert!(watch.saved_after(|| panic!("nothing was saved")).is_none());
        save(&css, Duration::from_secs(1));
        let save_one = watch.saved_after(|| save(&lib, Duration::from_secs(1))).unwrap();
        assert_eq!(save_one.paths, [css.clone(), lib.clone()]);
        assert!(watch.saved_after(|| ()).is_none(), "each save is told of once");
        // Written after the last look, it is the next save.
        save(&lib, Duration::from_secs(2));
        assert_eq!(watch.saved_after(|| ()).unwrap().paths, [lib]);
        // An editor's own file, gone again when the save is whole, is none.
        let own = root.join("src/.lib.rs.swp");
        save(&own, Duration::ZERO);
        assert!(watch.saved_after(|| std::fs::remove_file(&own).unwrap()).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    // L10-F14: a linked folder is part of the source, and a circle of links
    // ends.
    #[cfg(unix)]
    #[test]
    fn a_linked_source_folder_is_watched_and_a_circle_ends() {
        let root = std::env::temp_dir().join(format!("rn-watch-links-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(root.join("shared/a.rs"), "").unwrap();
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(root.join(to), root.join(at)).unwrap();
        };
        link("shared", "src/shared");
        link("", "src/up");
        link("src", "shared/back");
        let files = scan(&root);
        assert!(files.contains_key(&root.join("src/shared/a.rs")), "{files:?}");
        assert!(files.len() < 8, "{files:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn changes_are_what_is_new_modified_or_gone() {
        let now = SystemTime::now();
        let later = now + Duration::from_secs(1);
        let before = BTreeMap::from([(PathBuf::from("a"), now), (PathBuf::from("b"), now)]);
        let after = BTreeMap::from([(PathBuf::from("a"), later), (PathBuf::from("c"), now)]);
        let mut found = changed(&before, &after);
        found.sort();
        assert_eq!(found, [PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")]);
    }
}
