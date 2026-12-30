//! What the loops of `rustnative dev`, `rustnative dev web`, and `rustnative
//! test --watch` take for a save.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::dev::style_path;
use crate::project::Project;
use crate::toolchain::cargo;

/// Files, with when each last changed and how long it was: two saves in one
/// tick of the file system's clock, which may be a second, differ in that.
type Files = BTreeMap<PathBuf, (SystemTime, u64)>;

/// How long after its first file a save is taken to be whole: an editor
/// writes several files one after the other, or one in pieces.
const WHOLE: Duration = Duration::from_millis(100);

/// A save.
pub(crate) struct Save {
    /// When it was seen.
    pub(crate) seen: Instant,
    /// The files that are new, changed, or gone.
    pub(crate) paths: Vec<PathBuf>,
    /// Whether one of them is of another package than the project's own,
    /// whose style and translations the running application does not take.
    pub(crate) elsewhere: bool,
}

/// What a loop builds, and so what it watches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Builds {
    /// The application.
    Application,
    /// Its tests too: `tests/`, and what only the tests depend on.
    Tests,
}

/// A project's files as they were at the last save, so what is told of each
/// save is all that changed since the one before.
pub(crate) struct Watch {
    builds: Builds,
    subtrees: Vec<String>,
    /// The project's own folder, then those of the packages built with it
    /// that are on this machine to be edited.
    packages: Vec<(PathBuf, Files)>,
    /// Whether Cargo could say which packages those are.
    known: bool,
}

impl Watch {
    /// Watches `project`, and the packages it is built with. Made before a
    /// build, it finds what is saved while that runs.
    pub(crate) fn new(project: &Project, builds: Builds) -> Self {
        let subtrees = project.config.web.as_ref().map(|web| web.subtrees.clone());
        let mut watch = Self {
            builds,
            subtrees: subtrees.unwrap_or_default(),
            packages: vec![(project.root.clone(), Files::new())],
            known: false,
        };
        // Cargo says for itself what it cannot read, and the build after
        // this ends for the same reason.
        watch.find_packages(std::process::Stdio::inherit());
        watch.packages = watch.now();
        watch
    }

    fn root(&self) -> &Path {
        &self.packages[0].0
    }

    /// The packages Cargo names now. One that was there before keeps its
    /// files, so nothing saved in it is missed; a new one starts with those
    /// it has, which the build after this reads.
    fn find_packages(&mut self, messages: std::process::Stdio) {
        let metadata = cargo::metadata_saying(self.root(), &[], messages);
        self.known = metadata.is_ok();
        let Ok(metadata) = metadata else { return };
        let mut found = vec![self.packages.swap_remove(0)];
        for folder in edited_here(&metadata, &found[0].0, &self.subtrees, self.builds) {
            let known = self.packages.iter().position(|(known, _)| *known == folder);
            found.push(if let Some(at) = known {
                self.packages.swap_remove(at)
            } else {
                let files = scan(&folder);
                (folder, files)
            });
        }
        self.packages = found;
    }

    fn now(&self) -> Vec<(PathBuf, Files)> {
        let mut now: Vec<_> =
            self.packages.iter().map(|(folder, _)| (folder.clone(), scan(folder))).collect();
        if self.builds == Builds::Tests {
            walk(&self.root().join("tests"), &mut now[0].1);
        }
        // The workspace's, which has its members' versions, paths, patches
        // and profiles, is above them. Each one there, for Cargo does not
        // name it while it cannot read it.
        for above in self.root().ancestors().skip(1) {
            note(above.join("Cargo.toml"), &mut now[0].1);
        }
        now
    }

    /// The files of `now` that are not as they were: the project's own, and
    /// the other packages'.
    fn changed(&self, now: &[(PathBuf, Files)]) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut each =
            self.packages.iter().zip(now).map(|((_, before), (_, after))| changed(before, after));
        (each.next().unwrap_or_default(), each.flatten().collect())
    }

    /// What was saved since the last call, if anything was; waits for the
    /// rest of that save first.
    pub(crate) fn saved(&mut self) -> Option<Save> {
        self.saved_after(|| std::thread::sleep(WHOLE))
    }

    /// [`saved`](Self::saved), waiting for the rest as `whole` does.
    fn saved_after(&mut self, whole: impl FnOnce()) -> Option<Save> {
        if self.changed(&self.now()) == Default::default() {
            return None;
        }
        let seen = Instant::now();
        whole();
        // Told from the files that are kept: a file that is in the one and
        // not in the other would never be told of.
        let now = self.now();
        let (mut paths, others) = self.changed(&now);
        self.packages = now;
        let elsewhere = !others.is_empty();
        paths.extend(others);
        if !self.known || paths.iter().any(|path| path.ends_with("Cargo.toml")) {
            // In the terminal the application has by now, the build says
            // what is wrong.
            self.find_packages(std::process::Stdio::null());
        }
        (!paths.is_empty()).then_some(Save { seen, paths, elsewhere })
    }
}

/// The folders of the packages that `metadata` builds into the project in
/// `root` and its `subtrees`, and that are edited here: those in a folder
/// of this machine, not in a registry or a repository Cargo fetched. The
/// project's own is not among them.
fn edited_here(metadata: &Value, root: &Path, subtrees: &[String], builds: Builds) -> Vec<PathBuf> {
    let packages: BTreeMap<&str, &Value> = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["source"].is_null())
        .filter_map(|package| Some((package["id"].as_str()?, package)))
        .collect();
    let nodes: BTreeMap<&str, &Value> = metadata["resolve"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| Some((node["id"].as_str()?, &node["deps"])))
        .collect();
    let own = cargo::own_package(metadata, root).and_then(|own| own["id"].as_str());
    let named = packages.iter().filter(|(_, package)| {
        package["name"].as_str().is_some_and(|name| subtrees.iter().any(|subtree| subtree == name))
    });
    let mut left: Vec<&str> = named.map(|(id, _)| *id).chain(own).collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = left.pop() {
        // A package that was fetched depends on none that is edited here.
        if !packages.contains_key(id) || !seen.insert(id) {
            continue;
        }
        let deps = nodes.get(id).and_then(|deps| deps.as_array()).into_iter().flatten();
        left.extend(deps.filter_map(|dep| {
            let built = dep["dep_kinds"]
                .as_array()?
                .iter()
                .any(|kind| kind["kind"] != "dev" || (builds == Builds::Tests && Some(id) == own));
            if built { dep["pkg"].as_str() } else { None }
        }));
    }
    seen.into_iter()
        .filter(|id| Some(*id) != own)
        .filter_map(|id| packages[id]["manifest_path"].as_str())
        .filter_map(|manifest| Path::new(manifest).parent().map(Path::to_owned))
        .collect()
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
                into.insert(path, (modified, found.len()));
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
        note(path, &mut files);
    }
    files
}

/// Adds the file `path`, if it is there.
fn note(path: PathBuf, into: &mut Files) {
    let Ok(found) = std::fs::metadata(&path) else { return };
    if let Ok(modified) = found.modified() {
        into.insert(path, (modified, found.len()));
    }
}

fn changed(before: &Files, after: &Files) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = after
        .iter()
        .filter(|(path, as_it_is)| before.get(*path) != Some(*as_it_is))
        .map(|(path, _)| path.clone())
        .collect();
    paths.extend(before.keys().filter(|path| !after.contains_key(*path)).cloned());
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package with nothing to fetch.
    fn package(folder: &Path, name: &str, more: &str) {
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::write(folder.join("src/lib.rs"), "").unwrap();
        manifest(folder, name, more);
    }

    fn manifest(folder: &Path, name: &str, more: &str) {
        let toml = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{more}");
        std::fs::write(folder.join("Cargo.toml"), toml).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rn-watch-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // As Cargo writes it (macOS's temporary folder is behind a link).
        crate::files::canonical(&root).unwrap()
    }

    fn project(root: &Path, subtrees: &[&str]) -> Project {
        let mut config = crate::config::Config::template("notes");
        config.web = Some(crate::web::WebConfig {
            subtrees: subtrees.iter().map(|name| (*name).to_owned()).collect(),
            ..crate::web::WebConfig::default()
        });
        Project { root: root.to_owned(), config }
    }

    /// `path` saved, `at` seconds from now: a file system may keep whole
    /// seconds only.
    fn save(path: &Path, at: u64) {
        let mut text = std::fs::read_to_string(path).unwrap_or_default();
        text.push('\n');
        std::fs::write(path, text).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(at)).unwrap();
    }

    // Found in the review of the command line, 9: what the second look found
    // was told to nobody. "Save all" wrote the style file and then the Rust
    // file; the style was applied, and the Rust file never built.
    #[test]
    fn a_save_is_all_that_was_written_until_it_was_whole() {
        let root = scratch("whole");
        package(&root, "notes", "[workspace]\n");
        std::fs::write(root.join("app.css"), "").unwrap();
        let (css, lib) = (root.join("app.css"), root.join("src/lib.rs"));
        let mut watch = Watch::new(&project(&root, &[]), Builds::Application);
        assert!(watch.saved_after(|| panic!("nothing was saved")).is_none());
        save(&css, 10);
        let save_one = watch.saved_after(|| save(&lib, 10)).unwrap();
        assert_eq!(save_one.paths, [css.clone(), lib.clone()]);
        assert!(!save_one.elsewhere);
        assert!(watch.saved_after(|| ()).is_none(), "each save is told of once");
        // Written after the last look, it is the next save.
        save(&lib, 20);
        assert_eq!(watch.saved_after(|| ()).unwrap().paths, std::slice::from_ref(&lib));
        // So it is in the same tick of the file system's clock.
        let tick = SystemTime::now() + Duration::from_secs(30);
        let in_that_tick = |text: &str| {
            std::fs::write(&lib, text).unwrap();
            let file = std::fs::File::options().write(true).open(&lib).unwrap();
            file.set_modified(tick).unwrap();
        };
        in_that_tick("mod a;");
        assert!(watch.saved_after(|| ()).is_some());
        in_that_tick("mod a; mod b;");
        assert_eq!(watch.saved_after(|| ()).unwrap().paths, [root.join("src/lib.rs")]);
        // An editor's own file, gone again when the save is whole, is none.
        let own = root.join("src/.lib.rs.swp");
        save(&own, 0);
        assert!(watch.saved_after(|| std::fs::remove_file(&own).unwrap()).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Found in the review of the command line, 10: a save in a WebAssembly
    // subtree, or in any package the application takes by its path, built
    // nothing.
    #[test]
    fn a_save_in_any_package_that_is_built_is_seen() {
        let root = scratch("packages");
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"3\"\nmembers = [\"app\", \"canvas\", \"unrelated\"]\nexclude = [\"shapes\", \"later\"]\n",
        )
        .unwrap();
        let by_path =
            |table: &str, name: &str| format!("[{table}]\n{name} = {{ path = \"../{name}\" }}\n");
        let app = root.join("app");
        let needs = by_path("dependencies", "model") + &by_path("dev-dependencies", "samples");
        package(&app, "notes", &needs);
        package(&root.join("model"), "model", &by_path("build-dependencies", "tables"));
        package(&root.join("tables"), "tables", "");
        package(&root.join("samples"), "samples", "");
        // A subtree the application only names, with one outside the workspace.
        package(&root.join("canvas"), "canvas", &by_path("dependencies", "shapes"));
        package(&root.join("shapes"), "shapes", "[workspace]\n");
        package(&root.join("unrelated"), "unrelated", "");
        package(&root.join("later"), "later", "[workspace]\n");

        let project = project(&app, &["canvas"]);
        let mut watch = Watch::new(&project, Builds::Application);
        let mut at = 0;
        let mut saved = |watch: &mut Watch, file: &Path| {
            at += 10;
            save(file, at);
            watch.saved_after(|| ()).map(|save| {
                assert_eq!(save.paths, [file]);
                save.elsewhere
            })
        };
        assert_eq!(saved(&mut watch, &app.join("src/lib.rs")), Some(false));
        for built in ["model", "tables", "canvas", "shapes"] {
            let file = root.join(built).join("src/lib.rs");
            assert_eq!(saved(&mut watch, &file), Some(true), "{built}");
        }
        for not in ["samples", "unrelated", "later"] {
            assert_eq!(saved(&mut watch, &root.join(not).join("src/lib.rs")), None, "{not}");
        }
        // One it takes from now on.
        manifest(&root.join("model"), "model", &by_path("dependencies", "later"));
        assert_eq!(saved(&mut watch, &root.join("model/Cargo.toml")), Some(true));
        assert_eq!(saved(&mut watch, &root.join("later/src/lib.rs")), Some(true));
        assert_eq!(saved(&mut watch, &root.join("tables/src/lib.rs")), None, "and one it left");
        // A `Cargo.toml` that cannot be read changes nothing until it can.
        let toml = root.join("model/Cargo.toml");
        let good = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, "[package").unwrap();
        assert_eq!(saved(&mut watch, &toml), Some(true));
        assert_eq!(saved(&mut watch, &root.join("later/src/lib.rs")), Some(true));
        std::fs::write(&toml, good.replace("later", "tables")).unwrap();
        assert_eq!(saved(&mut watch, &toml), Some(true));
        assert_eq!(saved(&mut watch, &root.join("tables/src/lib.rs")), Some(true));

        // The review of the mend: a path that stands in the workspace's own
        // `Cargo.toml` led to another folder, and neither was seen.
        let workspace = root.join("Cargo.toml");
        let members = std::fs::read_to_string(&workspace).unwrap();
        let shared = |folder: &str| {
            let to = format!("[workspace.dependencies]\nshared = {{ path = \"{folder}\" }}\n");
            std::fs::write(&workspace, format!("{members}{to}")).unwrap();
        };
        for folder in ["one", "two"] {
            package(&root.join(folder), "shared", "");
        }
        shared("one");
        manifest(&app, "notes", &(needs + "[dependencies.shared]\nworkspace = true\n"));
        let mut watch = Watch::new(&project, Builds::Application);
        assert_eq!(saved(&mut watch, &root.join("one/src/lib.rs")), Some(true));
        assert_eq!(saved(&mut watch, &root.join("two/src/lib.rs")), None);
        shared("two");
        assert_eq!(saved(&mut watch, &workspace), Some(false));
        assert_eq!(saved(&mut watch, &root.join("one/src/lib.rs")), None, "the one it left");
        assert_eq!(saved(&mut watch, &root.join("two/src/lib.rs")), Some(true));

        std::fs::create_dir_all(app.join("tests")).unwrap();
        let mut watch = Watch::new(&project, Builds::Tests);
        assert_eq!(saved(&mut watch, &app.join("tests/page.rs")), Some(false));
        assert_eq!(saved(&mut watch, &root.join("samples/src/lib.rs")), Some(true));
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
        let now = (SystemTime::now(), 7);
        let later = (now.0 + Duration::from_secs(1), 7);
        let before = BTreeMap::from([(PathBuf::from("a"), now), (PathBuf::from("b"), now)]);
        let after = BTreeMap::from([(PathBuf::from("a"), later), (PathBuf::from("c"), now)]);
        let mut found = changed(&before, &after);
        found.sort();
        assert_eq!(found, [PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")]);
    }
}
