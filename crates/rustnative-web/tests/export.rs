//! Static export and source maps (`PLAN.md` Web milestone J): a site
//! exported to files works from a static host under one policy with no
//! nonce; each route ships only what it uses; and a client module's source
//! map leads each generated line back to the Rust it came from.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::must_use_candidate,
    missing_docs,
    reason = "tests, with client logic written as an application would"
)]

use std::path::Path;

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_web::export::{Report, Site};
use rustnative_web::{Client, Head, Page};
use rustnative_web_testing::{Response, StaticServer, WAIT, browser_or_skip, skipped};

/// The client module another build has in the tally's place.
#[rustnative_web::client]
pub mod recount {
    use rustnative_core::{Event, Node};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Recount {
        pub count: i32,
    }

    impl Recount {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}

        pub fn view(&self) -> Node {
            Node::label("recount", format!("Recount: {}", self.count))
        }
    }
}

/// A page with one island of [`recount`].
struct Recounted;

impl Component for Recounted {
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
        Node::column("home", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<recount::Recount>, _>(
            "recount",
            recount::Recount { count: 2 },
            Client::new,
        );
        Node::column("home", [island])
    }
}

/// A client module that shows a long list.
#[rustnative_web::client]
pub mod shelf {
    use rustnative_core::{Event, ItemExtent, Node, VirtualListStyle};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Shelf {
        pub first: u32,
    }

    impl Shelf {
        pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}

        pub fn view(&self) -> Node {
            let book = Node::label("book", format!("Book {}", self.first)).with_item_index(0);
            Node::virtual_list("books", VirtualListStyle::new(100, ItemExtent::Fixed(20)), [book])
        }
    }
}

/// A page with one island of [`shelf`].
struct Shelved;

impl Component for Shelved {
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
        Node::column("home", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let island = context.child_with_props::<Client<shelf::Shelf>, _>(
            "shelf",
            shelf::Shelf { first: 1 },
            Client::new,
        );
        Node::column("home", [island])
    }
}

/// A field named and described by whatever nodes its props say.
#[rustnative_web::client]
pub mod field {
    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, Event, Node, NodeId, RelationTarget,
    };
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Field {
        pub label: Option<RelationTarget>,
        pub help: Option<RelationTarget>,
        pub presses: i32,
    }

    impl Field {
        pub fn update(&mut self, event: Event, _fx: &mut Effects<()>) {
            if let Event::Click { target } = event
                && target == NodeId::from_key("press")
            {
                self.presses += 1;
            }
        }

        pub fn view(&self) -> Node {
            let mut info = AccessibilityInfo::new(AccessibilityRole::TextInput);
            if let Some(label) = self.label {
                info = info.labelled_by(label);
            }
            if let Some(help) = self.help {
                info = info.described_by(help).described_by("title");
            }
            Node::column(
                "field",
                [
                    Node::label("title", format!("Pressed {}", self.presses)),
                    Node::text_input("input", "").with_accessibility(info),
                    Node::button("press", "Press"),
                ],
            )
        }
    }
}

/// A caption, under the key the island has one of its own, and the fields
/// it names: one by the caption and one, from `inner`, by a caption of a
/// component that is not the page's root.
struct Labelled {
    inner: bool,
}

impl Component for Labelled {
    type Props = bool;
    type Message = ();
    fn new(inner: bool) -> Self {
        Self { inner }
    }
    fn props(&self) -> &bool {
        &self.inner
    }
    fn set_props(&mut self, inner: bool) {
        self.inner = inner;
    }
    fn view(&self) -> Node {
        Node::column("labelled", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = field::Field {
            label: Some(context.relation_target("title")),
            help: Some(context.relation_target("help")),
            presses: 0,
        };
        let island = context.child_with_props::<Client<field::Field>, _>("in", props, Client::new);
        let name = if self.inner { "Town" } else { "Name" };
        let mut children = vec![
            Node::label("title", name),
            Node::label("help", format!("{name} as posted")),
            island,
        ];
        if !self.inner {
            children.push(context.child_with_props::<Labelled, _>("inner", true, Labelled::new));
        }
        Node::column("labelled", children)
    }
}

// An island's node could not name a label outside it: a target did not
// serialize, and an island's props must.
#[test]
fn a_label_of_the_page_names_a_field_in_an_island() {
    let folder = fresh("labelled");
    let site = Site::new().page("/", || {
        Page::new::<Labelled>(Head::new("Labelled", "Fields a page's captions name."), false)
    });
    let report = site.export(&folder).unwrap();
    let html = std::fs::read_to_string(folder.join("index.html")).unwrap();
    assert!(html.contains("aria-labelledby=\"title\""), "{html}");
    let browser = browser_or_skip("a_label_of_the_page_names_a_field_in_an_island");
    let server = StaticServer::start().unwrap();
    serve(&server, &folder, &report, "script-src 'self'");
    std::fs::remove_dir_all(&folder).unwrap();
    let Some(browser) = browser else { return };
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    let wait = std::time::Duration::from_secs(10);
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", wait).unwrap();
    // As sent, then as the browser wrote it again.
    for presses in 0..2 {
        for (island, name) in ["Name", "Town"].into_iter().enumerate() {
            page.find_accessible("textbox", name).unwrap();
            let described = format!(
                "document.getElementById('i{island}-input').getAttribute('aria-describedby').split(' ')\
                 .map((id) => document.getElementById(id).textContent).join(', ')"
            );
            assert_eq!(
                page.eval(&described).unwrap(),
                format!("{name} as posted, Pressed {presses}")
            );
            page.click(&format!("#i{island}-press")).unwrap();
            let pressed = format!(
                "document.getElementById('i{island}-title').textContent === 'Pressed {}'",
                presses + 1
            );
            page.wait_until(&pressed, wait).unwrap();
        }
    }
    let console = page.console();
    assert!(console.iter().all(|line| !line.contains("rn:mismatch")), "{console:?}");
}

#[rustnative_web::client]
pub mod tally {
    use rustnative_core::{Event, Node, NodeId};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct Tally {
        pub count: i32,
    }

    impl Tally {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            let _ = fx;
            if let Event::Click { target } = event
                && target == NodeId::from_key("bump")
            {
                self.count += 1;
            }
        }

        pub fn view(&self) -> Node {
            Node::row(
                "tally",
                [
                    Node::label("total", format!("Tally: {}", self.count)),
                    Node::button("bump", "Bump"),
                ],
            )
        }
    }
}

struct Home(bool);

impl Component for Home {
    type Props = bool;
    type Message = ();
    fn new(island: bool) -> Self {
        Self(island)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, island: bool) {
        self.0 = island;
    }
    fn view(&self) -> Node {
        Node::column("home", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut children = vec![Node::label("title", if self.0 { "Counter" } else { "About" })];
        if self.0 {
            children.push(context.child_with_props::<Client<tally::Tally>, _>(
                "tally",
                tally::Tally { count: 2 },
                Client::new,
            ));
        }
        Node::column("home", children)
    }
}

fn site() -> Site {
    let head = |title: &str| Head::new(title, "A page of the exported site in the export tests.");
    Site::new()
        .page("/", move || Page::new::<Home>(head("Counter"), true).lang("en"))
        .page("/about", move || Page::new::<Home>(head("About"), false).lang("en"))
        .origin("https://example.com")
}

fn content_type(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js") => "text/javascript",
        Some("json") => "application/json",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// A folder of this test's own, not there yet.
fn fresh(name: &str) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!("rn-export-{name}-{}", std::process::id()));
    if folder.exists() {
        std::fs::remove_dir_all(&folder).unwrap();
    }
    folder
}

fn about(path: &str) -> Site {
    Site::new().page(path, || {
        Page::new::<Home>(Head::new("About", "A page of the exported site in the tests."), false)
    })
}

// L7-F9
#[test]
fn an_export_writes_nothing_outside_its_folder() {
    let outer = fresh("contained");
    let folder = outer.join("site");
    std::fs::create_dir_all(&folder).unwrap();
    let refused = [
        about("../escaped"),
        about("/a/../../escaped"),
        about("/ok").wasm_module("../../../escaped", vec![0]),
        about("/a").page("/a/", || Page::new::<Home>(Head::new("A", "Another."), false)),
        // One file on a disk that does not tell cases apart, and the file
        // an earlier page would be replaced by silently.
        about("/a").page("/A", || Page::new::<Home>(Head::new("A", "Another."), false)),
        about("/_headers"),
        // What the export writes besides the site.
        about("/_rn/report.json"),
        about("/_rn/Export.lock"),
        // Devices, wherever the site is built.
        about("/con"),
        about("/docs/Aux.d"),
        about("/ok").wasm_module("nul", vec![0]),
    ];
    for site in refused {
        let error = site.export(&folder).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "nothing was written");
        assert_eq!(std::fs::read_dir(&outer).unwrap().count(), 1);
    }
    std::fs::remove_dir_all(outer).unwrap();
}

// L7-F9
#[test]
fn an_export_removes_what_the_last_one_wrote_and_nothing_else() {
    let folder = fresh("stale");
    about("/old/page").export(&folder).unwrap();
    std::fs::write(folder.join("CNAME"), "example.com").unwrap();
    std::fs::write(folder.join("old").join("kept.txt"), "mine").unwrap();
    assert!(folder.join("old/page/index.html").exists());
    let report = about("/new").export(&folder).unwrap();
    assert!(!folder.join("old/page").exists());
    assert!(folder.join("new/index.html").exists());
    assert!(folder.join("CNAME").exists() && folder.join("old/kept.txt").exists());
    // The report names what is there.
    let listed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(folder.join("_rn/report.json")).unwrap()).unwrap();
    assert_eq!(listed["files"], serde_json::json!(report.files));
    // A report someone changed removes nothing outside the folder.
    let outside = folder.with_extension("txt");
    std::fs::write(&outside, "mine").unwrap();
    let name = outside.file_name().unwrap().to_str().unwrap();
    std::fs::write(
        folder.join("_rn/report.json"),
        serde_json::json!({ "format": 1, "files": [format!("/../{name}")] }).to_string(),
    )
    .unwrap();
    about("/new").export(&folder).unwrap();
    assert!(outside.exists());
    std::fs::remove_file(outside).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}

// `docs/formats.md`: the next export removes by the report of the last one.
#[test]
fn report_v1_still_says_what_to_remove_and_another_one_stops_the_export() {
    let folder = fresh("report-v1");
    let frozen = include_str!("fixtures/export/report-v1.json");
    std::fs::create_dir_all(folder.join("_rn")).unwrap();
    std::fs::create_dir_all(folder.join("old")).unwrap();
    std::fs::write(folder.join("old/index.html"), "old").unwrap();
    std::fs::write(folder.join("_rn/report.json"), frozen).unwrap();
    about("/new").export(&folder).unwrap();
    assert!(!folder.join("old").exists() && folder.join("new/index.html").exists());
    let written = std::fs::read(folder.join("_rn/report.json")).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&written).unwrap();
    let frozen: serde_json::Value = serde_json::from_str(frozen).unwrap();
    let keys = |of: &serde_json::Value| -> Vec<String> {
        of.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(&written), keys(&frozen));
    assert_eq!(keys(&written["routes"][0]), keys(&frozen["routes"][0]));

    for (other, said) in [
        (r#"{ "format": 2, "pages": ["/new/index.html"] }"#, "in format 2"),
        (r#"{ "files": ["/new/index.html"] }"#, "names no format"),
    ] {
        std::fs::write(folder.join("_rn/report.json"), other).unwrap();
        let refused = about("/newer").export(&folder).unwrap_err().to_string();
        assert!(refused.contains(said) && refused.contains("empty folder"), "{refused}");
        assert!(folder.join("new/index.html").exists() && !folder.join("newer").exists());
        assert_eq!(std::fs::read_to_string(folder.join("_rn/report.json")).unwrap(), other);
    }
    // What is no report at all is none.
    std::fs::write(folder.join("_rn/report.json"), "").unwrap();
    about("/newer").export(&folder).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}

// L7-F9: a page renamed in case only is the same file on some disks.
#[test]
fn an_export_does_not_remove_a_page_it_wrote_under_another_case() {
    let folder = fresh("case");
    about("/About").export(&folder).unwrap();
    about("/about").export(&folder).unwrap();
    assert!(folder.join("about/index.html").exists());
    std::fs::remove_dir_all(folder).unwrap();
}

// L7-F9
#[test]
fn an_interrupted_export_is_cleaned_up_by_the_next() {
    let folder = fresh("interrupted");
    about("/old").export(&folder).unwrap();
    // The second page cannot be written: there is a folder in its place.
    std::fs::create_dir_all(folder.join("two/index.html")).unwrap();
    let page = || Page::new::<Home>(Head::new("Two", "The second page."), false);
    about("/one").page("/two", page).export(&folder).unwrap_err();
    assert!(folder.join("one/index.html").exists() && folder.join("old/index.html").exists());
    std::fs::remove_dir_all(folder.join("two")).unwrap();
    about("/new").export(&folder).unwrap();
    assert!(!folder.join("one").exists(), "what the interrupted export wrote");
    assert!(!folder.join("old").exists(), "and what the one before it did");
    assert!(folder.join("new/index.html").exists());
    std::fs::remove_dir_all(folder).unwrap();
}

/// A drawing with an image in it, and the image.
struct Drawing;

impl Component for Drawing {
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
        let photo =
            rustnative_core::ImageData::rgba(100, 80, vec![90; 100 * 80 * 4], false).unwrap();
        let area = rustnative_core::RectF::new(0.0, 0.0, 100.0, 80.0);
        let list = rustnative_core::DrawList::new().image(photo.clone(), area);
        let layout = rustnative_core::LayoutStyle::new();
        Node::column("both", [Node::canvas("drawing", list, layout), Node::image("photo", photo)])
    }
    fn update(&mut self, _: Event) {}
}

/// A page with a live subtree, which its host has no sessions for.
struct Held;

impl Component for Held {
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
        Node::column("held", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::live::{Live, LiveProps};
        let props = LiveProps::server("/live", ());
        Node::column(
            "held",
            [context.child_with_props::<Live<Drawing>, _>("live", props, Live::new)],
        )
    }
}

// L7-F17: a live subtree's first paint names its images as its session's
// frames do, so an export has them as files.
#[test]
fn an_exported_live_subtree_has_its_images_beside_it() {
    let folder = fresh("live-images");
    let page = || Page::new::<Held>(Head::new("Held", "A live subtree's first paint."), ());
    Site::new().page("/", page).export(&folder).unwrap();
    let html = std::fs::read_to_string(folder.join("index.html")).unwrap();
    assert!(!html.contains("data:image"), "{html}");
    let drawn = html.split("<image").nth(1).unwrap().split("href=\"/").nth(1).unwrap();
    let file = folder.join(drawn.split('"').next().unwrap());
    assert!(std::fs::read(&file).unwrap().starts_with(b"RIFF"), "{}", file.display());
    // Which image is the page's first is nothing a session could repeat.
    let photo = html.split("<img").nth(1).unwrap().split('>').next().unwrap();
    assert!(photo.contains("srcset=") && !photo.contains("fetchpriority"), "{photo}");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Makes `at` a link to the folder `target`; on Windows a junction, which
/// needs no privilege.
fn link(target: &Path, at: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

// L7-F9
#[test]
fn an_export_follows_no_link_in_its_folder() {
    let outer = fresh("links");
    let (folder, elsewhere) = (outer.join("site"), outer.join("elsewhere"));
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("index.html"), "mine").unwrap();
    let kept = || std::fs::read_to_string(elsewhere.join("index.html")).unwrap();
    about("/blog").export(&folder).unwrap();
    std::fs::remove_dir_all(folder.join("blog")).unwrap();
    link(&elsewhere, &folder.join("blog"));

    let error = about("/blog").export(&folder).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
    assert_eq!(kept(), "mine", "not written through");
    about("/new").export(&folder).unwrap();
    assert_eq!(kept(), "mine", "nor removed through");
    std::fs::remove_dir_all(outer).unwrap();
}

// L7-F9: nor to take the folder, whose lock is one of the export's own names.
#[test]
fn an_export_takes_its_folder_through_no_link() {
    let outer = fresh("lock-links");
    let (folder, elsewhere) = (outer.join("site"), outer.join("elsewhere"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let theirs = elsewhere.join("export.lock");
    std::fs::write(&theirs, "mine").unwrap();
    let refused = |what: &str| {
        let exported = about("/new").export(&folder).map(drop);
        let kept = std::fs::read_to_string(&theirs);
        assert_eq!(kept.ok().as_deref(), Some("mine"), "{what}: the file behind the link is gone");
        let error = exported.expect_err(what);
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{what}: {error}");
        assert!(!folder.join("new").exists(), "{what}: nothing is written");
    };
    let own = folder.join("_rn");
    link(&elsewhere, &own);
    refused("the lock's folder is a link");
    // What takes a link to a folder away, and not the folder.
    #[cfg(windows)]
    std::fs::remove_dir(&own).unwrap();
    #[cfg(unix)]
    std::fs::remove_file(&own).unwrap();

    std::fs::create_dir_all(&own).unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&theirs, own.join("export.lock"));
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&theirs, own.join("export.lock"));
    match made {
        Ok(()) => refused("the lock is a link"),
        // `ERROR_PRIVILEGE_NOT_HELD`: any other failure is one of the test.
        Err(error) if cfg!(windows) && error.raw_os_error() == Some(1314) => {
            skipped(
                "an_export_takes_its_folder_through_no_link",
                "a lock that is a link: this account may not make a symbolic link to a file",
            );
        }
        Err(error) => panic!("the link is not made: {error}"),
    }
    std::fs::remove_dir_all(outer).unwrap();
}

/// Serves the export `report` lists, from `folder`, under `policy`.
fn serve(server: &StaticServer, folder: &Path, report: &Report, policy: &str) {
    for file in &report.files {
        let body = std::fs::read(folder.join(file.trim_start_matches('/'))).unwrap();
        let address = file.strip_suffix("index.html").unwrap_or(file);
        server.set(
            address,
            Response::ok(content_type(file), body).header("content-security-policy", policy),
        );
    }
}

// L7-F9, plan item L7.12: an export has no version, and a page of it with no
// island no script to say one; every page says its build all the same.
#[test]
fn a_page_of_another_export_is_loaded_whole() {
    let (first, second) = (fresh("build-one"), fresh("build-two"));
    let head = || Head::new("Recount", "A page of the second export.");
    let one = site().export(&first).unwrap();
    let two = site()
        .page("/recount", move || Page::new::<Recounted>(head(), ()).lang("en"))
        .export(&second)
        .unwrap();
    let build = |folder: &Path, page: &str| {
        let html = std::fs::read_to_string(folder.join(page)).unwrap();
        let (_, rest) = html.split_once("data-rn-build=\"").unwrap();
        rest.split_once('"').unwrap().0.to_owned()
    };
    let (home, about) = ("index.html", "about/index.html");
    assert_eq!(build(&first, home), build(&first, about));
    assert_eq!(build(&second, home), build(&second, about));
    assert_ne!(build(&first, home), build(&second, home));
    assert_eq!(build(&first, home).len(), 16);

    let Some(browser) = browser_or_skip("a_page_of_another_export_is_loaded_whole") else {
        return;
    };
    let server = StaticServer::start().unwrap();
    serve(&server, &first, &one, "default-src 'self'");
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    let shows = |title: &str| {
        let shown = format!("document.querySelector('[id$=\"title\"]')?.textContent === '{title}'");
        page.wait_until(&shown, WAIT).unwrap();
    };
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    // The runtime of the page this document began with.
    page.eval("(globalThis.rn = import(document.querySelector('script[src]').src), null)").unwrap();
    page.eval("rn.then((rn) => rn.go('/about/'))").unwrap();
    shows("About");
    assert_eq!(page.eval("typeof globalThis.rn").unwrap(), "object", "one build: swapped in");
    page.eval("rn.then((rn) => rn.go('/'))").unwrap();
    shows("Counter");
    serve(&server, &second, &two, "default-src 'self'");
    page.eval("(rn.then((rn) => { rn.go('/about/'); }), null)").unwrap();
    page.wait_until("typeof globalThis.rn === 'undefined'", WAIT).unwrap();
    shows("About");
    for folder in [first, second] {
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn an_exported_site_works_from_a_static_host() {
    let folder = std::env::temp_dir().join(format!("rn-export-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&folder);
    let report = site().export(&folder).unwrap();

    // Each route ships only what it uses.
    let route = |path: &str| report.routes.iter().find(|route| route.path == path).unwrap().clone();
    assert_eq!(route("/about").script_bytes, 0, "no island, no JavaScript");
    assert!(route("/").script_bytes > rustnative_web::runtime::RUNTIME_JS.len());
    assert!(route("/").css_bytes > 0);
    for file in ["index.html", "about/index.html", "_headers", "sitemap.xml", "_rn/report.json"] {
        assert!(folder.join(file).exists(), "{file}");
    }
    let about = std::fs::read_to_string(folder.join("about/index.html")).unwrap();
    assert!(
        !about.contains("<script")
            && !about.contains("<style")
            && about.contains("<link rel=\"stylesheet\""),
        "{about}"
    );
    let headers = std::fs::read_to_string(folder.join("_headers")).unwrap();
    let policy = headers
        .lines()
        .find_map(|line| line.trim().strip_prefix("Content-Security-Policy: "))
        .unwrap()
        .to_owned();
    assert!(
        policy.contains("script-src 'self';")
            && policy.contains("style-src 'self';")
            && !policy.contains("nonce"),
        "{policy}"
    );
    // U05 review M6: the exported policy is as strict as the served one.
    for weak in
        ["'unsafe-inline'", "'unsafe-eval'", "'unsafe-hashes'", " *", "script-src 'self' data:"]
    {
        assert!(!policy.contains(weak), "{weak}: {policy}");
    }
    for part in ["object-src 'none'", "base-uri 'none'", "frame-ancestors 'none'"] {
        assert!(policy.contains(part), "{part}: {policy}");
    }
    assert!(
        std::fs::read_to_string(folder.join("sitemap.xml"))
            .unwrap()
            .contains("<loc>https://example.com/about</loc>")
    );

    // Served as a static host would, under that one policy.
    let Some(browser) = browser_or_skip("an_exported_site_works_from_a_static_host") else {
        return;
    };
    let server = StaticServer::start().unwrap();
    serve(&server, &folder, &report, &policy);
    let page = browser.page().unwrap();
    page.goto(&server.url("/")).unwrap();
    page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
    page.click("#i0-bump").unwrap();
    page.wait_until("document.getElementById('i0-total').textContent === 'Tally: 3'", WAIT)
        .unwrap();
    // A tool can ask the page: the file it loads for that is in the export.
    let realized =
        "import(document.querySelector('script[src]').src).then((rn) => rn.inspect('realized'))";
    let realized = page.eval(realized).unwrap();
    let tally = realized.as_array().unwrap().iter().find(|object| object["handle"] == "i0-tally");
    assert_eq!(tally.expect("the island's row")["key"], "tally");
    // The stylesheet applied: the row is a flex row.
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('i0-tally')).display").unwrap(),
        "flex"
    );
    let console = page.console();
    assert!(
        console
            .iter()
            .all(|line| !line.contains("Content Security Policy") && !line.contains("rn:mismatch")),
        "{console:?}"
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&folder);
}

/// A page whose one subtree the browser renders.
struct InTheBrowser;
impl Component for InTheBrowser {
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
        Node::column("page", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        let props = WasmProps::new("app", "drawing", ());
        context.child_with_props::<WasmSubtree<Drawing>, _>("drawing", props, WasmSubtree::new)
    }
}

#[test]
fn an_exported_site_has_and_counts_the_runtimes_part_for_live_subtrees() {
    use rustnative_web::runtime::{RUNTIME_JS, RUNTIME_LIVE_JS, runtime_live_url};
    let folder = fresh("live-part");
    let held = || Page::new::<Held>(Head::new("Held", "A live subtree's first paint."), ());
    let drawn = || Page::new::<InTheBrowser>(Head::new("Drawn", "A page the browser draws."), ());
    let pwa = rustnative_web::pwa::Pwa::new("Exported");
    let site = Site::new().page("/", held).page("/drawn", drawn).pwa(pwa);
    let report = site.wasm_module("app", b"module".to_vec()).export(&folder).unwrap();
    let url = runtime_live_url("/_rn/");
    let html = std::fs::read_to_string(folder.join("index.html")).unwrap();
    let part = std::fs::read_to_string(folder.join(url.trim_start_matches('/'))).unwrap();
    let worker = std::fs::read_to_string(folder.join("_rn/sw.js")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(part, RUNTIME_LIVE_JS);
    assert!(html.contains(&format!(" src=\"{url}\"")), "{html}");
    assert!(worker.contains(&url), "it is there without a connection: {worker}");
    let script_bytes =
        |path: &str| report.routes.iter().find(|route| route.path == path).unwrap().script_bytes;
    assert_eq!(script_bytes("/"), RUNTIME_JS.len() + RUNTIME_LIVE_JS.len());
    let wasm = rustnative_web::runtime::RUNTIME_WASM_JS;
    assert_eq!(script_bytes("/drawn"), RUNTIME_JS.len() + wasm.len());
}

#[test]
fn an_exported_site_has_and_counts_the_runtimes_part_for_webassembly_subtrees() {
    use rustnative_web::runtime::{RUNTIME_JS, RUNTIME_WASM_JS, runtime_wasm_url};
    let folder = fresh("wasm-part");
    let page = || Page::new::<InTheBrowser>(Head::new("Drawn", "A page the browser draws."), ());
    let pwa = rustnative_web::pwa::Pwa::new("Exported");
    let site = Site::new().page("/", page).pwa(pwa).wasm_module("app", b"module".to_vec());
    let report = site.export(&folder).unwrap();
    let url = runtime_wasm_url("/_rn/");
    let module = format!("/_rn/{}", rustnative_web::wasm::module_file("app", b"module"));
    let html = std::fs::read_to_string(folder.join("index.html")).unwrap();
    let bytes = std::fs::read(folder.join(module.trim_start_matches('/'))).unwrap();
    let headers = std::fs::read_to_string(folder.join("_headers")).unwrap();
    let part = std::fs::read_to_string(folder.join(url.trim_start_matches('/'))).unwrap();
    let manifest = std::fs::read(folder.join("manifest.webmanifest")).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    for icon in manifest["icons"].as_array().unwrap() {
        assert!(
            folder.join(icon["src"].as_str().unwrap().trim_start_matches('/')).is_file(),
            "{icon}"
        );
    }
    let worker = std::fs::read_to_string(folder.join("_rn/sw.js")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(part, RUNTIME_WASM_JS);
    assert_eq!(report.routes[0].script_bytes, RUNTIME_JS.len() + RUNTIME_WASM_JS.len());
    assert_eq!((bytes.as_slice(), report.routes[0].wasm_bytes), (&b"module"[..], 6));
    assert!(html.contains(&module), "the page names the module of its own build: {html}");
    assert!(!headers.contains("/_rn/w/"), "it is kept as every other script is: {headers}");
    for url in [url, module, rustnative_web::runtime::runtime_inspect_url("/_rn/")] {
        assert!(worker.contains(&url), "{url} is there without a connection: {worker}");
    }
}

// Review of U20c: a list that was scrolled and brought back to its start before
// the runtime had loaded. The page's head notes it, by the one script that is
// written in a page: a static host's policy allows it, and no other.
#[test]
fn an_exported_page_with_a_list_notes_its_scrolls_under_the_policy() {
    let folder = fresh("shelf");
    let head = |title: &str| Head::new(title, "A page of the exported site in the export tests.");
    let site = Site::new()
        .page("/", move || Page::new::<Shelved>(head("Shelf"), ()))
        .page("/tally", move || Page::new::<Home>(head("Tally"), true));
    let report = site.export(&folder).unwrap();
    let read = |file: &str| std::fs::read_to_string(folder.join(file)).unwrap();
    let note = format!("<script nonce=\"\">{}</script>", rustnative_web::page::NOTE_SCROLLING);
    let (shelf, tally) = (read("index.html"), read("tally/index.html"));
    let before = |what: &str| shelf.find(&note).unwrap() < shelf.find(what).unwrap();
    assert!(before("<link rel=\"stylesheet\"") && before("data-vlist"), "{shelf}");
    assert!(!tally.contains(&note), "a page with no list: {tally}");
    let headers = read("_headers");
    let policy = headers
        .lines()
        .find_map(|line| line.trim().strip_prefix("Content-Security-Policy: "))
        .unwrap()
        .to_owned();
    assert!(
        policy.contains("script-src 'self' 'sha256-") && !policy.contains("unsafe"),
        "{policy}"
    );

    let test = "an_exported_page_with_a_list_notes_its_scrolls_under_the_policy";
    if let Some(browser) = browser_or_skip(test) {
        let server = StaticServer::start().unwrap();
        serve(&server, &folder, &report, &policy);
        // With no runtime, which puts something of its own there.
        for script in report.files.iter().filter(|file| content_type(file) == "text/javascript") {
            server.set(script, Response::ok("text/javascript", ""));
        }
        let page = browser.page().unwrap();
        page.goto(&server.url("/")).unwrap();
        // It ran, so the hash is its own.
        assert_eq!(page.eval("globalThis.rnScrolled instanceof Map").unwrap(), true);
        // And nothing else that is written in a page does.
        page.eval(
            "(() => { const script = document.createElement('script'); \
               script.textContent = 'globalThis.ran = true'; document.head.append(script); })()",
        )
        .unwrap();
        assert_eq!(page.eval("globalThis.ran === undefined").unwrap(), true);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

// Found by the first run of `build web --mode client` in a browser: a static
// host serves the page at `/drawn/`, whose policy forbade its module.
#[test]
fn a_page_with_a_module_may_run_it_at_each_of_its_addresses() {
    let folder = fresh("wasm-addresses");
    let page = || Page::new::<InTheBrowser>(Head::new("Drawn", "A page the browser draws."), ());
    let module = b"module".to_vec();
    Site::new()
        .page("/", page)
        .page("/a/drawn", page)
        .wasm_module("app", module)
        .export(&folder)
        .unwrap();
    let headers = std::fs::read_to_string(folder.join("_headers")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    for address in ["/", "/a/drawn", "/a/drawn/"] {
        let rule = headers.split("\n\n").find(|rule| rule.lines().next() == Some(address));
        assert!(
            rule.is_some_and(|rule| rule.contains("'wasm-unsafe-eval'")),
            "{address}: {headers}"
        );
    }
}

// The worker lies in a folder and is the whole site's: without this a browser
// refuses it.
#[test]
fn an_exported_service_worker_is_allowed_the_whole_site() {
    let folder = fresh("worker");
    site().pwa(rustnative_web::pwa::Pwa::new("Exported")).export(&folder).unwrap();
    let headers = std::fs::read_to_string(folder.join("_headers")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let worker = headers.split("\n\n").find(|rule| rule.starts_with("/_rn/sw.js\n")).unwrap();
    assert!(worker.lines().any(|line| line == "  Service-Worker-Allowed: /"), "{worker}");
}

/// Decodes a source map's `mappings`: for each generated line, the source
/// line of its first segment.
fn decode(mappings: &str) -> Vec<Option<i64>> {
    const DIGITS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut line = 0;
    mappings
        .split(';')
        .map(|segment| {
            if segment.is_empty() {
                return None;
            }
            let mut values = Vec::new();
            let (mut value, mut shift) = (0i64, 0);
            for character in segment.split(',').next().unwrap().chars() {
                let digit = i64::try_from(DIGITS.find(character).unwrap()).unwrap();
                value += (digit & 31) << shift;
                if digit & 32 == 0 {
                    values.push(if value & 1 == 1 { -(value >> 1) } else { value >> 1 });
                    (value, shift) = (0, 0);
                } else {
                    shift += 5;
                }
            }
            line += values[2];
            Some(line)
        })
        .collect()
}

#[test]
fn a_source_map_leads_generated_lines_back_to_the_rust() {
    let module = &tally::__RUSTNATIVE_CLIENT_MODULE;
    let map: serde_json::Value = serde_json::from_str(&module.source_map()).unwrap();
    assert_eq!(map["version"], 3);
    assert!(map["sources"][0].as_str().unwrap().ends_with("tests/export.rs"), "{map}");
    let lines = decode(map["mappings"].as_str().unwrap());
    // The generated line that adds to the count comes from `self.count += 1`.
    let generated =
        module.js.lines().position(|line| line.contains("rn.add(")).expect("the addition");
    let source = include_str!("export.rs")
        .lines()
        .position(|line| line.trim() == "self.count += 1;")
        .unwrap();
    assert_eq!(lines[generated], Some(i64::try_from(source).unwrap()), "{}", module.js);
}
