//! Persistence in the data layer: versioned state, documents, tables,
//! background work, and the image caches (L8-F1, F2, F3, F6, F9, F10).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use rustnative_core::{
    AppError, Component, ComponentContext, ComponentTree, Event, HttpRequest, HttpResponse,
    HttpService, ManualExecutor, MemoryStateStore, Node, Scheduler, ServiceError, Services,
    StateChange, StateStore, Theme,
};
use rustnative_data::document::{DocumentController, DocumentError, ExternalChange, TextDocument};
use rustnative_data::{
    BackgroundWork, Constraints, FixedConditions, ImageLoader, Migrations, Owner, PortableDecoder,
    QueryClient, QueryKey, QueryState, VersionedStore,
};
use serde_json::{Value, json};

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir()
        .join(format!("rustnative-data-persistence-{}", std::process::id()))
        .join(name);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

// ---------------------------------------------------------------------
// VersionedStore (L8-F6)
// ---------------------------------------------------------------------

fn two_versions() -> Migrations {
    Migrations::new().step(
        2,
        |v| Ok(json!({ "count": v, "unit": "items" })),
        |v| Ok(v["count"].clone()),
    )
}

fn three_versions() -> Migrations {
    two_versions().step(3, |v| Ok(json!({ "items": [v] })), |v| Ok(v["items"][0].clone()))
}

#[test]
fn a_rolled_back_version_never_writes_over_a_newer_versions_value() {
    // L8-F6 (a): v3 wrote it; the person rolled back to v2.
    let raw = Arc::new(MemoryStateStore::new());
    VersionedStore::new(raw.clone(), three_versions())
        .save("state", br#"{"items":["precious"]}"#)
        .unwrap();
    let before = raw.load("state").unwrap();

    let older = VersionedStore::new(raw.clone(), two_versions());
    assert!(older.load("state").is_err(), "not ours to read");
    assert!(
        older.save("state", br#"{"count":0,"unit":"items"}"#).is_err(),
        "not ours to overwrite either"
    );
    assert_eq!(raw.load("state").unwrap(), before, "the newer value is untouched");

    // Going forward again finds it intact.
    let newer = VersionedStore::new(raw, three_versions());
    let loaded: Value = serde_json::from_slice(&newer.load("state").unwrap().unwrap()).unwrap();
    assert_eq!(loaded, json!({ "items": ["precious"] }));
}

#[test]
fn a_value_that_is_not_json_is_refused_not_stored_as_null() {
    // L8-F6 (b): GTK's window placement is the text `800 600 0`.
    let raw = Arc::new(MemoryStateStore::new());
    let store = VersionedStore::new(raw.clone(), two_versions());
    assert!(store.save("placement", b"800 600 0").is_err());
    assert_eq!(raw.load("placement").unwrap(), None, "nothing was written");
}

#[test]
fn an_unversioned_value_that_is_not_json_is_not_read_as_null() {
    // L8-F6 (c): written before versioning, and not JSON.
    let raw = Arc::new(MemoryStateStore::new());
    raw.save("placement", b"800 600 0").unwrap();

    // With migrations to run, it cannot be migrated: an error, not `null`.
    let store = VersionedStore::new(raw.clone(), two_versions());
    assert!(store.load("placement").is_err());
    let dry = two_versions().dry_run(&*raw, &["placement"], 2);
    assert!(dry[0].outcome.is_err(), "{dry:?}");

    // With none, there is nothing to migrate: the bytes come back as they are.
    let unversioned = VersionedStore::new(raw, Migrations::new());
    assert_eq!(unversioned.load("placement").unwrap().unwrap(), b"800 600 0");
}

// ERR-1
#[test]
fn a_step_that_fails_keeps_its_own_error() {
    let raw = Arc::new(MemoryStateStore::new());
    raw.save("count", b"-1").unwrap();
    let unsigned = Migrations::new().step(
        2,
        |v| Ok(json!(u32::try_from(v.as_i64().unwrap_or_default())?)),
        Ok,
    );
    let error = unsigned.migrate(json!(-1), 1, 2).unwrap_err();
    assert!(error.error.as_error().is::<std::num::TryFromIntError>(), "{error:?}");
    // And through the store: the service's error, the migration's, the step's.
    let error = VersionedStore::new(raw, unsigned).load("count").unwrap_err();
    let step = error.source().and_then(Error::source);
    assert!(step.is_some_and(<dyn Error>::is::<std::num::TryFromIntError>), "{error:?}");
}

// ERR-1
#[test]
fn a_file_that_is_not_the_document_says_why_and_not_what_it_holds() {
    let path = std::env::temp_dir().join(format!("rn-not-text-{}.txt", std::process::id()));
    std::fs::write(&path, b"planted \xff").unwrap();
    let opened = DocumentController::<TextDocument>::open(&path);
    std::fs::remove_file(&path).unwrap();
    let Err(error) = opened else { panic!("it is not UTF-8") };
    let cause = error.source().unwrap();
    assert!(cause.is::<std::str::Utf8Error>(), "{error:?}");
    assert_eq!(error.to_string(), format!("not a readable document: {cause}"));
    // `FromUtf8Error` holds the bytes, and shows them.
    assert!(!format!("{error:?}").contains("112, 108, 97"), "{error:?}");
}

#[test]
fn what_this_version_cannot_read_is_neither_replaced_nor_removed() {
    // L8-F6 (E1): `save` took bytes it could not read for nothing stored.
    let cannot =
        |v: Value| if v == json!("bad") { Err(AppError::from("no such count")) } else { Ok(v) };
    let versions = || Migrations::new().step(2, cannot, Ok);
    for (why, stored) in [
        ("not JSON, from before versioning", &b"800 600 0"[..]),
        ("a step fails on it", &br#""bad""#[..]),
        ("from a newer version", &br#"{"$version":3,"value":1}"#[..]),
        ("from no version there is", &br#"{"$version":0,"value":1}"#[..]),
    ] {
        let raw = Arc::new(MemoryStateStore::new());
        raw.save("k", stored).unwrap();
        let store = VersionedStore::new(raw.clone(), versions());
        assert!(store.load("k").is_err(), "{why}");
        assert!(store.save("k", b"0").is_err(), "{why}: save");
        assert!(store.update("k", &mut |_| StateChange::Remove).is_err(), "{why}: update");
        assert!(store.remove("k").is_err(), "{why}: remove");
        assert_eq!(raw.load("k").unwrap().as_deref(), Some(stored), "{why}: as it was");

        // The way out keeps it.
        store.quarantine("k").unwrap();
        assert_eq!(raw.quarantined("k").as_deref(), Some(stored), "{why}: set aside");
        store.save("k", b"0").unwrap();
        store.remove("k").unwrap();
        assert_eq!(raw.load("k").unwrap(), None, "{why}: a value it can read is removed");
    }
}

#[test]
fn the_frozen_store_formats_still_load() {
    // tests/fixtures/versioned-store: v1 is a value saved before versioning,
    // v2 the envelope this version writes.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/versioned-store");
    let raw = Arc::new(MemoryStateStore::new());
    raw.save("v1", &std::fs::read(fixtures.join("v1.json")).unwrap()).unwrap();
    raw.save("v2", &std::fs::read(fixtures.join("v2.json")).unwrap()).unwrap();
    let store = VersionedStore::new(raw, two_versions());
    for key in ["v1", "v2"] {
        let loaded: Value = serde_json::from_slice(&store.load(key).unwrap().unwrap()).unwrap();
        assert_eq!(loaded, json!({ "count": 41, "unit": "items" }), "{key}");
    }
}

#[test]
fn a_value_stored_by_any_version_reaches_the_latest_schema() {
    // L8.6: one fixture for each version of the schema; a new `step`
    // without its fixture fails here.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/versioned-store");
    let latest = json!({ "items": [{ "count": 41, "unit": "items" }] });
    for version in 1..=three_versions().latest() {
        let raw = Arc::new(MemoryStateStore::new());
        let stored = std::fs::read(fixtures.join(format!("v{version}.json"))).unwrap();
        raw.save("state", &stored).unwrap();
        let store = VersionedStore::new(raw.clone(), three_versions());
        let loaded = store.load("state").unwrap().unwrap();
        let value: Value = serde_json::from_slice(&loaded).unwrap();
        assert_eq!(value, latest, "from version {version}");

        // Saved again, it is the latest version's, and goes back down to
        // what this version wrote.
        store.save("state", &loaded).unwrap();
        let newest = std::fs::read(fixtures.join("v3.json")).unwrap();
        assert_eq!(raw.load("state").unwrap().unwrap(), newest);
        let down = three_versions().migrate(value, 3, version).unwrap();
        let stored: Value = serde_json::from_slice(&stored).unwrap();
        assert_eq!(&down, stored.get("value").unwrap_or(&stored), "back to version {version}");
    }
}

// ---------------------------------------------------------------------
// Documents (L8-F9)
// ---------------------------------------------------------------------

fn written_elsewhere(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
}

#[test]
fn autosave_never_overwrites_a_change_made_outside_the_application() {
    // L8-F9
    let path = scratch("autosave").join("notes.txt");
    std::fs::write(&path, "first").unwrap();
    let mut document =
        DocumentController::<TextDocument>::open(&path).unwrap().autosave_after(Duration::ZERO);
    document.edit(TextDocument("mine".into()));
    written_elsewhere(&path, "theirs");

    assert!(document.autosave(Instant::now() + Duration::from_secs(1)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");
    assert!(document.is_dirty(), "the edit is still unsaved, not lost");
}

#[test]
fn save_refuses_a_conflict_and_save_as_the_same_path_keeps_ours() {
    // L8-F9: the same shape through the Save command.
    let path = scratch("save-conflict").join("notes.txt");
    std::fs::write(&path, "first").unwrap();
    let mut document = DocumentController::<TextDocument>::open(&path).unwrap();
    document.edit(TextDocument("mine".into()));
    written_elsewhere(&path, "theirs");

    let refused = document.save();
    assert!(
        matches!(refused, Err(DocumentError::Conflict(ExternalChange::Modified))),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");

    // The person chose to keep theirs over the other program's.
    document.save_as(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    assert_eq!(document.external_change(), ExternalChange::None);
    let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(leftovers, 1, "no staging file is left behind");
}

// ---------------------------------------------------------------------
// Background work (L8-F10)
// ---------------------------------------------------------------------

struct Host;
impl Component for Host {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("host", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(context.background()));
        self.view()
    }
}

/// The pictures the root shows: a URL and its `fit`.
type Shown = Vec<(&'static str, Option<(u32, u32)>)>;

thread_local! {
    static BACKGROUND: RefCell<Option<rustnative_core::Background>> = const { RefCell::new(None) };
    static LOADER: RefCell<Option<ImageLoader>> = const { RefCell::new(None) };
    static SHOWN: RefCell<Shown> = const { RefCell::new(Vec::new()) };
}

fn scheduler(executor: &ManualExecutor) -> Scheduler {
    Scheduler::with_executor(Arc::new(executor.clone()))
}

#[test]
fn background_work_forgets_old_job_names() {
    // L8-F10: `started` used to keep every name for ever.
    let executor = ManualExecutor::new();
    let _tree = ComponentTree::with_scheduler(
        Host,
        Services::default(),
        Theme::default(),
        scheduler(&executor),
    );
    let background = BACKGROUND.with(|slot| slot.borrow().clone().unwrap());
    let conditions = Arc::new(FixedConditions::new(true, true));
    let work = BackgroundWork::new(&background, conditions, Duration::from_secs(1));
    for index in 0..1000 {
        work.schedule(format!("job {index}"), Constraints::default(), || async {});
    }
    executor.run_until_stalled();
    let started = work.started();
    assert!(started.len() <= BackgroundWork::STARTED_KEPT, "{}", started.len());
    assert_eq!(started.last().map(String::as_str), Some("job 999"), "the newest are kept");
}

// ---------------------------------------------------------------------
// Images (L8-F1, F2, F3)
// ---------------------------------------------------------------------

/// A `width`×`height` binary PPM, every pixel `shade`.
fn ppm(width: u32, height: u32, shade: u8) -> Vec<u8> {
    let mut bytes = format!("P6 {width} {height} 255\n").into_bytes();
    bytes.extend(std::iter::repeat_n(shade, (width * height * 3) as usize));
    bytes
}

/// Serves `https://img/<shade>` as a 2×2 image of that shade, and
/// `https://img/wide` as an 8193×1 one.
#[derive(Default)]
struct Images {
    fetched: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl HttpService for Images {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        self.fetched.lock().push(request.url().to_owned());
        if request.url().contains("/refused/") {
            return Ok(HttpResponse::new(403, vec![], vec![]));
        }
        let name = request.url().rsplit('/').next().unwrap();
        let body = if name == "wide" { ppm(8193, 1, 9) } else { ppm(2, 2, name.parse().unwrap()) };
        // `https://img/no-store/7`, say.
        let policy = ["no-store", "private"].into_iter().find(|told| request.url().contains(told));
        let headers =
            policy.map(|told| ("cache-control".to_owned(), format!("max-age=60, {told}")));
        Ok(HttpResponse::new(200, headers.into_iter().collect(), body))
    }
}

struct Root;
impl Component for Root {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = SHOWN.with(|shown| shown.borrow().clone());
        let children = shown
            .into_iter()
            .map(|props| context.child_with_props::<Picture, _>(props.0, props, Picture::new))
            .collect::<Vec<_>>();
        Node::column("root", children)
    }
}

struct Picture {
    props: (&'static str, Option<(u32, u32)>),
}
impl Component for Picture {
    type Props = (&'static str, Option<(u32, u32)>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::label("image", "")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let loader = LOADER.with(|loader| loader.borrow().clone().unwrap());
        let text = match loader.use_image(context, self.props.0, self.props.1) {
            QueryState::Success(image) | QueryState::Refreshing(image) => {
                format!("{}x{} {}", image.width(), image.height(), image.pixels()[0])
            }
            QueryState::Failure(error) => format!("failed: {error}"),
            QueryState::Loading | QueryState::Empty => "loading".to_owned(),
        };
        Node::label("image", text)
    }
}

struct Screen {
    executor: ManualExecutor,
    tree: ComponentTree,
    client: QueryClient,
    http: Arc<Images>,
}

impl Screen {
    fn new(configure: impl FnOnce(ImageLoader) -> ImageLoader) -> Self {
        let client = QueryClient::with_seed(3);
        let http = Arc::new(Images::default());
        let loader =
            configure(ImageLoader::new(client.clone(), http.clone(), Arc::new(PortableDecoder)));
        LOADER.with(|slot| *slot.borrow_mut() = Some(loader));
        SHOWN.with(|slot| slot.borrow_mut().clear());
        let executor = ManualExecutor::new();
        let tree = ComponentTree::with_scheduler(
            Root,
            Services::default(),
            Theme::default(),
            scheduler(&executor),
        );
        Self { executor, tree, client, http }
    }

    fn show(&mut self, shown: &[(&'static str, Option<(u32, u32)>)]) -> Vec<String> {
        SHOWN.with(|slot| *slot.borrow_mut() = shown.to_vec());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error`, which the test does not inspect"
        )]
        let _ = self.tree.render();
        for _ in 0..20 {
            self.executor.run_until_stalled();
            self.tree.pump_tasks();
        }
        let mut found = Vec::new();
        self.tree.view().visit(&mut |node, _, _| {
            if let Node::Label(label) = node {
                found.push(label.text().to_owned());
            }
        });
        found
    }

    fn fetches(&self) -> usize {
        self.http.fetched.lock().len()
    }
}

fn cache_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    files.sort();
    files
}

#[test]
fn a_refused_image_is_named_by_its_host_alone() {
    // A signed URL carries its token, in the query or in the path.
    let mut screen = Screen::new(|loader| loader);
    let shown = screen.show(&[("https://img/refused/zq-1?token=zq-2#zq-3", None)]);
    assert_eq!(shown, ["failed: img answered 403 for an image"]);
}

#[test]
fn a_truncated_disk_cache_entry_is_fetched_again_not_failed_for_ever() {
    // L8-F1
    let disk = scratch("truncated");
    let mut first = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(first.show(&[("https://img/7", None)]), ["2x2 7"]);
    for file in cache_files(&disk) {
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap(); // a crash mid-write
    }

    let mut next_run = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(next_run.show(&[("https://img/7", None)]), ["2x2 7"]);
    assert_eq!(next_run.fetches(), 1, "fetched again");
    let mut third_run = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(third_run.show(&[("https://img/7", None)]), ["2x2 7"]);
    assert_eq!(third_run.fetches(), 0, "and the cache is whole again");
}

// L8-F2: what a killed process was writing stayed for ever, outside the
// budget.
#[test]
fn a_disk_cache_sweeps_what_a_killed_write_left() {
    let disk = scratch("abandoned");
    let (abandoned, being_written) =
        (disk.join(".0123456789abcdef.77-0.tmp"), disk.join(".fedcba9876543210.78-0.tmp"));
    std::fs::write(&abandoned, vec![0; 4096]).unwrap();
    let file = std::fs::File::options().write(true).open(&abandoned).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
    std::fs::write(&being_written, b"another process").unwrap();
    let mut screen = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(screen.show(&[("https://img/7", None)]), ["2x2 7"]);
    assert!(!abandoned.exists(), "swept");
    assert!(being_written.exists(), "a fresh one belongs to a write");
    assert_eq!(cache_files(&disk).len(), 2, "and the image is cached");
}

#[test]
fn a_disk_cache_entry_is_only_ever_served_for_its_own_url() {
    // L8-F3: a colliding name holds another URL's bytes.
    let disk = scratch("collision");
    let mut first = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(first.show(&[("https://img/1", None), ("https://img/2", None)]), ["2x2 1", "2x2 2"]);
    let files = cache_files(&disk);
    assert_eq!(files.len(), 2);
    let (one, two) = (std::fs::read(&files[0]).unwrap(), std::fs::read(&files[1]).unwrap());
    std::fs::write(&files[0], two).unwrap();
    std::fs::write(&files[1], one).unwrap();

    let mut next_run = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(
        next_run.show(&[("https://img/1", None), ("https://img/2", None)]),
        ["2x2 1", "2x2 2"]
    );
    assert_eq!(next_run.fetches(), 2, "neither entry was taken for the other URL");
}

fn person(name: &str) -> Owner {
    Owner::Principal(name.into())
}

/// Shows one picture as `owner` in a run of its own, and how often it was
/// fetched for that.
fn fetched_in_a_run(disk: &Path, owner: Option<Owner>, url: &'static str) -> usize {
    let mut run = Screen::new(|loader| loader.with_disk_cache(disk));
    if let Some(owner) = owner {
        run.client.set_owner(owner);
    }
    assert_eq!(run.show(&[(url, None)]), ["2x2 7"]);
    run.fetches()
}

// A signed out, B signed in, and `/me/avatar.png` was A's picture from the
// disk.
#[test]
fn a_picture_on_the_disk_is_only_for_the_owner_who_fetched_it() {
    let disk = scratch("owners");
    let me = "https://img/me/7";
    assert_eq!(fetched_in_a_run(&disk, Some(person("ann")), me), 1);
    for other in [Some(person("bob")), Some(Owner::SignedOut), None] {
        assert_eq!(fetched_in_a_run(&disk, other.clone(), me), 1, "{other:?} sees ann's");
        assert_eq!(fetched_in_a_run(&disk, other.clone(), me), 0, "{other:?}'s own was kept");
    }
    assert_eq!(fetched_in_a_run(&disk, Some(person("ann")), me), 0, "ann's own is still there");
}

#[test]
fn naming_another_owner_removes_the_previous_ones_pictures_from_memory_and_disk() {
    let disk = scratch("another-owner");
    let me = "https://img/me/7";
    assert_eq!(fetched_in_a_run(&disk, Some(person("bob")), me), 1);
    let of_bob = cache_files(&disk);

    let mut screen = Screen::new(|loader| loader.with_disk_cache(&disk));
    screen.client.set_owner(person("ann"));
    screen.show(&[(me, None), ("https://img/2", None)]);
    assert_eq!((screen.fetches(), cache_files(&disk).len()), (2, 3));
    screen.client.set_owner(person("bob"));
    assert_eq!(cache_files(&disk), of_bob, "ann's went, and bob's stayed");
    assert_eq!(screen.show(&[(me, None)]), ["2x2 7"]);
    assert_eq!(screen.fetches(), 2, "bob's own, from the disk");
    screen.client.set_owner(person("ann"));
    screen.show(&[(me, None)]);
    assert_eq!(screen.fetches(), 3, "nothing of ann's was kept, in memory either");
}

// Nobody can say whose these are.
#[test]
fn what_was_fetched_before_an_owner_was_named_goes_once_one_is() {
    let disk = scratch("nobodys");
    let me = "https://img/me/7";
    assert_eq!(fetched_in_a_run(&disk, None, me), 1);
    assert_eq!(fetched_in_a_run(&disk, None, me), 0, "an application without accounts");
    // As a version that recorded no owner named its files.
    std::fs::write(disk.join("0123456789abcdef"), b"RNIMG1\n").unwrap();
    drop({
        let run = Screen::new(|loader| loader.with_disk_cache(&disk));
        run.client.set_owner(person("ann"));
        run
    });
    assert_eq!(cache_files(&disk), Vec::<PathBuf>::new());
}

#[test]
fn a_picture_marked_no_store_is_not_written_to_the_disk() {
    let disk = scratch("no-store");
    for (url, fetches) in [("https://img/no-store/7", 1), ("https://img/private/7", 0)] {
        assert_eq!(fetched_in_a_run(&disk, None, url), 1);
        assert_eq!(fetched_in_a_run(&disk, None, url), fetches, "{url} in the next run");
    }
    assert_eq!(cache_files(&disk).len(), 1);
}

#[cfg(unix)]
#[test]
fn a_picture_on_the_disk_is_readable_by_its_user_alone() {
    use std::os::unix::fs::PermissionsExt as _;
    let disk = scratch("private-files");
    fetched_in_a_run(&disk, None, "https://img/7");
    let mode = std::fs::metadata(&cache_files(&disk)[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_cleared_loader_has_no_picture_in_memory_or_on_the_disk() {
    let disk = scratch("cleared");
    fetched_in_a_run(&disk, Some(person("bob")), "https://img/7");
    let mut screen = Screen::new(|loader| loader.with_disk_cache(&disk));
    screen.show(&[("https://img/1", None)]);
    screen.show(&[("https://img/2", None)]);
    let loader = LOADER.with(|slot| slot.borrow().clone().unwrap());
    loader.clear();
    assert_eq!(cache_files(&disk), Vec::<PathBuf>::new(), "bob's too");
    assert!(!screen.client.contains(&QueryKey::new(["image", "https://img/1", "full"])));
    assert_eq!(screen.show(&[("https://img/2", None)]), ["2x2 2"]);
    assert_eq!(screen.fetches(), 3, "the one on screen was fetched again");
    screen.show(&[("https://img/1", None)]);
    assert_eq!(screen.fetches(), 4);
}

#[test]
fn the_disk_cache_stays_within_its_byte_budget() {
    // L8-F2: the disk cache used to grow without limit.
    let disk = scratch("disk-budget");
    let entry = {
        let mut probe = Screen::new(|loader| loader.with_disk_cache(&disk));
        probe.show(&[("https://img/0", None)]);
        std::fs::metadata(&cache_files(&disk)[0]).unwrap().len()
    };
    let mut screen = Screen::new(|loader| loader.with_disk_cache(&disk).disk_budget(entry * 2));
    for shade in ["https://img/1", "https://img/2", "https://img/3", "https://img/4"] {
        screen.show(&[(shade, None)]);
    }
    let total: u64 =
        cache_files(&disk).iter().map(|file| std::fs::metadata(file).unwrap().len()).sum();
    assert!(total <= entry * 2, "{total} bytes on disk, budget {}", entry * 2);
}

#[test]
fn decoded_images_nobody_shows_are_evicted_past_the_memory_budget() {
    // L8-F2: memory used to be bounded by time alone. Each image is 16
    // bytes of pixels; the budget holds one.
    let mut screen =
        Screen::new(|loader| loader.memory_budget(20).retain_time(Duration::from_secs(3600)));
    let key = |url: &str| QueryKey::new(["image", url, "full"]);
    screen.show(&[("https://img/1", None)]);
    screen.show(&[("https://img/2", None)]);
    assert!(!screen.client.contains(&key("https://img/1")), "evicted long before its hour");
    assert!(screen.client.contains(&key("https://img/2")));
    // One that is shown is never evicted, whatever the budget.
    screen.show(&[("https://img/2", None), ("https://img/3", None)]);
    assert!(screen.client.contains(&key("https://img/2")));
    assert!(screen.client.contains(&key("https://img/3")));
}

#[test]
fn an_image_is_never_decoded_beyond_the_largest_side() {
    // L8-F2: a decompression bomb with no `fit` was decoded at full size.
    let mut screen = Screen::new(|loader| loader);
    let shown = screen.show(&[("https://img/wide", None)]);
    assert_eq!(shown, [format!("{}x1 9", ImageLoader::MAX_SIDE)]);
}

// ---------------------------------------------------------------------
// Tables (L8-F7, the table half) and batches (L8-F10)
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Note {
    id: u32,
}

impl rustnative_data::Row for Note {
    fn id(&self) -> String {
        self.id.to_string()
    }
}

/// A tree, and its background, for what needs one and runs nothing on it.
fn background() -> (ComponentTree, rustnative_core::Background) {
    let tree = ComponentTree::with_scheduler(
        Host,
        Services::default(),
        Theme::default(),
        scheduler(&ManualExecutor::new()),
    );
    let background = BACKGROUND.with(|slot| slot.borrow().clone().unwrap());
    (tree, background)
}

#[test]
fn a_stored_table_that_no_longer_decodes_is_set_aside_not_overwritten() {
    // L8-F7: the next save used to write the empty table over it.
    let raw = Arc::new(MemoryStateStore::new());
    raw.save("notes", br#"{"1":{"title":"old shape"}}"#).unwrap();
    let (_tree, background) = background();
    let table =
        rustnative_data::LocalTable::<Note>::persisted("notes", raw.clone(), "notes", &background)
            .unwrap();
    assert!(table.is_empty());
    table.upsert(Note { id: 2 });
    assert_eq!(raw.quarantined("notes").unwrap(), br#"{"1":{"title":"old shape"}}"#);
}

#[test]
fn a_batch_never_sends_more_than_its_maximum_of_keys() {
    // L8-F10: every pending key used to go out in one request.
    let executor = ManualExecutor::new();
    let mut tree = ComponentTree::with_scheduler(
        Host,
        Services::default(),
        Theme::default(),
        scheduler(&executor),
    );
    let background = BACKGROUND.with(|slot| slot.borrow().clone().unwrap());
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&sizes);
    let loader = rustnative_data::BatchLoader::new(&background, move |keys: Vec<u32>| {
        seen.lock().push(keys.len());
        async move { Ok(keys.into_iter().map(|key| (key, key * 2)).collect()) }
    });
    let answers = Arc::new(Mutex::new(Vec::new()));
    for key in 0..250 {
        let loading = loader.load(key);
        let answers = Arc::clone(&answers);
        background.spawn_local(async move {
            let value = loading.await.unwrap();
            answers.lock().push(value);
        });
    }
    for _ in 0..20 {
        executor.run_until_stalled();
        tree.pump_tasks();
    }
    assert_eq!(answers.lock().len(), 250, "every key answered");
    let sizes = sizes.lock().clone();
    assert!(
        sizes.iter().all(|&size| size <= rustnative_data::BatchLoader::<u32, u32>::MAX_BATCH),
        "{sizes:?}"
    );
    assert_eq!(sizes.iter().sum::<usize>(), 250);
}

/// A store whose reads fail, as a file locked by a scanner does.
struct Locked(MemoryStateStore);

impl StateStore for Locked {
    fn load(&self, _: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        Err(ServiceError::new("locked"))
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.0.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.0.remove(key)
    }
    fn update(
        &self,
        _: &str,
        _: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        Err(ServiceError::new("locked"))
    }
}

#[test]
fn a_dry_run_names_what_the_store_could_not_read() {
    // It was left out, as one is under which nothing is stored.
    let dry = two_versions().dry_run(&Locked(MemoryStateStore::new()), &["counter"], 2);
    let [counter] = &dry[..] else { panic!("nothing is said of it: {dry:?}") };
    assert_eq!((counter.key.as_str(), counter.from), ("counter", None));
    let why = counter.outcome.as_ref().unwrap_err().to_string();
    assert!(why.contains("the stored value could not be read: locked"), "{why}");
}

#[test]
fn two_tables_under_one_key_keep_each_others_rows() {
    // U46 (H2, the same shape): each saved the table it remembered over the
    // other's.
    let store = Arc::new(MemoryStateStore::new());
    let (_tree, background) = background();
    let open = || {
        rustnative_data::LocalTable::<Note>::persisted("notes", store.clone(), "notes", &background)
            .unwrap()
    };
    let (one, two) = (open(), open());
    one.upsert(Note { id: 1 });
    one.upsert(Note { id: 2 });
    one.flush().unwrap();
    two.upsert(Note { id: 3 });
    two.flush().unwrap();
    one.remove("1");
    one.flush().unwrap();
    let rows = open();
    let kept = ["1", "2", "3"].map(|id| rows.get(id).is_some());
    assert_eq!(kept, [false, true, true]);
}

#[test]
fn a_versioned_store_updates_in_one_step_and_never_over_a_newer_version() {
    // U46 (H2): shown the migrated value, and stored with its version.
    let inner = Arc::new(MemoryStateStore::new());
    let store = VersionedStore::new(inner.clone(), two_versions());
    inner.save("k", b"4").unwrap();
    store
        .update("k", &mut |stored| {
            let mut value: Value = serde_json::from_slice(stored.unwrap()).unwrap();
            assert_eq!(value, json!({ "count": 4, "unit": "items" }));
            value["count"] = json!(5);
            StateChange::Save(serde_json::to_vec(&value).unwrap())
        })
        .unwrap();
    let raw: Value = serde_json::from_slice(&inner.load("k").unwrap().unwrap()).unwrap();
    assert_eq!(raw, json!({ "$version": 2, "value": { "count": 5, "unit": "items" } }));
    let newer = br#"{"$version":9,"value":{}}"#;
    inner.save("k", newer).unwrap();
    assert!(store.update("k", &mut |_| panic!("cannot be shown")).is_err());
    assert!(store.save("k", b"{}").is_err());
    assert_eq!(inner.load("k").unwrap().as_deref(), Some(&newer[..]));
}

#[test]
fn a_table_whose_store_cannot_be_read_is_never_made_to_be_saved_over() {
    // L8-F7: a failed read used to start empty, and the next save made it
    // permanent.
    let store = Arc::new(Locked(MemoryStateStore::new()));
    store.0.save("notes", br#"{"1":{"id":1}}"#).unwrap();
    let (_tree, background) = background();
    let table = rustnative_data::LocalTable::<Note>::persisted(
        "notes",
        store.clone(),
        "notes",
        &background,
    );
    assert!(table.is_err());
    assert_eq!(store.0.load("notes").unwrap().unwrap(), br#"{"1":{"id":1}}"#);
}

// ---------------------------------------------------------------------
// Review round 1
// ---------------------------------------------------------------------

#[test]
fn opaque_bytes_pass_through_untouched_while_there_is_nothing_to_migrate() {
    // L8-F6: with no steps, `800 600 0` round-trips instead of being refused.
    let raw = Arc::new(MemoryStateStore::new());
    let store = VersionedStore::new(raw.clone(), Migrations::new());
    store.save("placement", b"800 600 0").unwrap();
    assert_eq!(raw.load("placement").unwrap().unwrap(), b"800 600 0", "stored as it is");
    assert_eq!(store.load("placement").unwrap().unwrap(), b"800 600 0");
}

/// A decoder that records the `fit` it is asked for, and knows the
/// declared size only when told to.
struct Recording {
    dimensions: bool,
    fits: Mutex<Vec<Option<(u32, u32)>>>,
}

impl rustnative_data::ImageDecoder for Recording {
    fn decode(
        &self,
        bytes: &[u8],
        fit: Option<(u32, u32)>,
    ) -> Result<rustnative_core::ImageData, AppError> {
        self.fits.lock().push(fit);
        rustnative_data::ImageDecoder::decode(&PortableDecoder, &ppm(2, 2, 5)[..], fit)
            .map_err(|error| format!("{error} ({} bytes)", bytes.len()).into())
    }

    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        if self.dimensions {
            rustnative_data::ImageDecoder::dimensions(&PortableDecoder, bytes)
        } else {
            None
        }
    }
}

/// Declares 100 000 × 100 000 in a few bytes.
struct Bomb;
#[async_trait::async_trait]
impl HttpService for Bomb {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, ServiceError> {
        Ok(HttpResponse::new(200, vec![], b"P6 100000 100000 255\n".to_vec()))
    }
}

#[test]
fn no_decoder_is_ever_asked_for_more_than_max_pixels() {
    // L8-F2: 8192 a side alone still allowed 256 MiB for one image.
    for dimensions in [false, true] {
        let client = QueryClient::with_seed(3);
        let decoder = Arc::new(Recording { dimensions, fits: Mutex::new(Vec::new()) });
        let loader = ImageLoader::new(client, Arc::new(Bomb), decoder.clone());
        LOADER.with(|slot| *slot.borrow_mut() = Some(loader));
        let executor = ManualExecutor::new();
        let mut tree = ComponentTree::with_scheduler(
            Root,
            Services::default(),
            Theme::default(),
            scheduler(&executor),
        );
        SHOWN.with(|slot| *slot.borrow_mut() = vec![("https://img/bomb", None)]);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a render error is kept in the tree's `last_render_error`, which the test does not inspect"
        )]
        let _ = tree.render();
        for _ in 0..20 {
            executor.run_until_stalled();
            tree.pump_tasks();
        }
        let fits = decoder.fits.lock().clone();
        assert_eq!(fits.len(), 1, "{fits:?}");
        let (width, height) = fits[0].unwrap();
        assert!(
            u64::from(width) * u64::from(height) <= ImageLoader::MAX_PIXELS,
            "dimensions known: {dimensions}, fit {width}x{height}"
        );
    }
}

#[test]
fn images_the_retention_timer_dropped_do_not_count_toward_the_budget() {
    // Review round 1: a stale record made a live image be evicted early.
    // The budget holds two 16-byte images.
    let mut screen =
        Screen::new(|loader| loader.memory_budget(40).retain_time(Duration::from_secs(1)));
    let key = |url: &str| QueryKey::new(["image", url, "full"]);
    screen.show(&[("https://img/1", None)]);
    screen.show(&[]);
    screen.executor.advance(Duration::from_secs(2));
    screen.show(&[]);
    assert!(!screen.client.contains(&key("https://img/1")), "retention dropped it");
    screen.show(&[("https://img/2", None)]);
    screen.show(&[("https://img/3", None)]);
    assert!(screen.client.contains(&key("https://img/2")), "two images fit the budget");
}

#[test]
fn a_disk_entry_in_the_old_format_is_fetched_again_and_replaced() {
    // L8-F3 migration: entries without the URL record are a miss.
    let disk = scratch("old-format");
    let mut first = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(first.show(&[("https://img/7", None)]), ["2x2 7"]);
    for file in cache_files(&disk) {
        std::fs::write(&file, ppm(2, 2, 99)).unwrap(); // the old format: bytes alone
    }
    let mut next_run = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(next_run.show(&[("https://img/7", None)]), ["2x2 7"]);
    assert_eq!(next_run.fetches(), 1);
    let mut third_run = Screen::new(|loader| loader.with_disk_cache(&disk));
    assert_eq!(third_run.show(&[("https://img/7", None)]), ["2x2 7"]);
    assert_eq!(third_run.fetches(), 0, "replaced in the new format");
}

// ---------------------------------------------------------------------
// Review round 2
// ---------------------------------------------------------------------

#[test]
fn subsampling_keeps_the_decoded_bitmap_within_max_pixels() {
    // L8-F2: Android's sample loop stopped while *both* sides were at least
    // the box, so a 65 536 × 4 096 image was decoded at full size.
    use rustnative_data::fitted;
    use rustnative_data::image::subsample;
    let max = ImageLoader::MAX_PIXELS;
    let within = |width: u32, height: u32, sample: u32| {
        u64::from(width.div_ceil(sample)) * u64::from(height.div_ceil(sample)) <= max
    };
    for (width, height, fit) in [
        (65_536, 4_096, (4_096, 4_096)),
        (100_000, 100_000, (4_096, 4_096)),
        (1_000_000, 8_191, (4_096, 4_096)),
        (100_000, 100_000, (100_000, 100_000)),
    ] {
        let target = fitted(width, height, Some(fit));
        let sample = subsample(width, height, target, max);
        assert!(within(width, height, sample), "{width}x{height} by {sample}");
    }
    // Quality: never below the target when the limit allows it.
    let sample = subsample(4_000, 3_000, (1_000, 750), max);
    assert_eq!(sample, 4);
    assert_eq!(subsample(4, 2, (4, 2), max), 1);
}
