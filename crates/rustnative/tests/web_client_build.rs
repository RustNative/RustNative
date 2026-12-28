//! `rustnative build web --mode client`, of a site with a WebAssembly subtree
//! of its own, and the folder it writes, served as a static host serves it
//! and used in a browser.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use sha2::Digest as _;

const WAIT: Duration = Duration::from_secs(20);

/// The subtree's crate.
const PARTS: &str = r#"//! What runs in the browser.

use rustnative_core::{Component, Event, Node, NodeId};

rustnative_web::wasm_subtree! {
    "taps" => Taps,
}

/// A button that counts.
pub struct Taps(u32);

impl Component for Taps {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "taps",
            [Node::label("said", format!("{} taps", self.0)), Node::button("tap", "Tap")],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("tap")) {
            self.0 += 1;
        }
    }
}
"#;

/// The page that places it, after the template's own.
const PLACED: &str = r#"
/// A page with the subtree in it.
pub struct Placed;

impl Component for Placed {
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
        Node::column("placed", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        use rustnative_web::wasm::{WasmProps, WasmSubtree};
        let props = WasmProps::new("tap-parts", "taps", ());
        context.child_with_props::<WasmSubtree<tap_parts::Taps>, _>("taps", props, WasmSubtree::new)
    }
}

fn placed() -> Page {
    Page::new::<Placed>(Head::new("Taps", "A page with a subtree, for its test."), ())
}

fn module(name: &str) -> Vec<u8> {
    let folder = std::env::var_os("RUSTNATIVE_WASM_DIR").expect("the command names the folder");
    std::fs::read(std::path::Path::new(&folder).join(format!("{name}.wasm"))).expect("built first")
}
"#;

struct Process(Child);

impl Drop for Process {
    #[expect(clippy::let_underscore_must_use, reason = "it may have ended by itself")]
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// Whether this machine compiles for the browser.
fn builds_for_the_browser() -> bool {
    let answer = Command::new("rustc")
        .current_dir(workspace())
        .args(["--print", "target-libdir", "--target", "wasm32-unknown-unknown"])
        .output()
        .unwrap();
    Path::new(String::from_utf8(answer.stdout).unwrap().trim()).is_dir()
}

fn edit(file: &Path, change: impl FnOnce(String) -> String) {
    let text = std::fs::read_to_string(file).unwrap();
    let changed = change(text.clone());
    assert_ne!(text, changed, "{}", file.display());
    std::fs::write(file, changed).unwrap();
}

/// A new web application in `parent`, with the subtree and its page.
fn project(parent: &Path) -> PathBuf {
    let status = Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(parent)
        .args(["new", "tap-site", "--web", "--framework-path"])
        .arg(workspace())
        .status()
        .unwrap();
    assert!(status.success());
    let project = parent.join("tap-site");
    // With the workspace's versions, which are on this machine.
    std::fs::copy(workspace().join("Cargo.lock"), project.join("Cargo.lock")).unwrap();
    std::fs::create_dir_all(project.join("tap-parts/src")).unwrap();
    std::fs::write(project.join("tap-parts/src/lib.rs"), PARTS).unwrap();
    let at = |name: &str| workspace().join("crates").join(name).display().to_string();
    std::fs::write(
        project.join("tap-parts/Cargo.toml"),
        format!(
            "[package]\nname = \"tap-parts\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n\n[dependencies]\n\
             rustnative-core = {{ path = {:?}, default-features = false }}\n\
             rustnative-web = {{ path = {:?} }}\n",
            at("rustnative-core"),
            at("rustnative-web")
        ),
    )
    .unwrap();
    edit(&project.join("Cargo.toml"), |text| {
        let text =
            text.replace("[dependencies]\n", "[dependencies]\ntap-parts.path = \"tap-parts\"\n");
        format!("{text}\n[workspace]\nmembers = [\"tap-parts\"]\n")
    });
    edit(&project.join("rustnative.toml"), |text| {
        text.replace("subtrees = []", "subtrees = [\"tap-parts\"]")
    });
    edit(&project.join("src/lib.rs"), |text| {
        let pages = ".page(\"/\", home).page(\"/taps\", placed).wasm_module(\"tap-parts\", module(\"tap-parts\"))";
        format!("{}{PLACED}", text.replace(".page(\"/\", home)", pages))
    });
    project
}

// The review of web-hosts-worker: the command wrote the module a second time,
// at an address without its hash, and nothing ran the command.
#[test]
fn a_static_build_runs_its_webassembly_module_in_a_browser() {
    let name = "a_static_build_runs_its_webassembly_module_in_a_browser";
    if !builds_for_the_browser() {
        rustnative_web_testing::skipped(name, "no wasm32-unknown-unknown target");
        return;
    }
    let parent = std::env::temp_dir().join(format!("rn-web-client-{}", std::process::id()));
    std::fs::create_dir_all(&parent).unwrap();
    let project = project(&parent);
    // The framework's own target folder, so its dependencies are built once.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace().join("target"), PathBuf::from);
    let built = Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(&project)
        .args(["build", "web", "--mode", "client"])
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_NET_OFFLINE", "true")
        .status()
        .unwrap();
    assert!(built.success());

    // One file, the one the page asks for.
    let folder = target.join("web/client");
    let bytes = std::fs::read(target.join("web/wasm/tap-parts.wasm")).unwrap();
    let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
    let (hash, _) = digest.split_at(16);
    let file = format!("tap-parts.{hash}.wasm");
    let modules: Vec<String> = std::fs::read_dir(folder.join("_rn/w"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(modules, [file.as_str()]);
    let html = std::fs::read_to_string(folder.join("taps/index.html")).unwrap();
    assert!(html.contains(&format!("/_rn/w/{file}")), "{html}");

    let Some(browser) = rustnative_web_testing::browser_or_skip(name) else { return };
    let mut host = Process(
        Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .args(["serve", "static"])
            .arg(&folder)
            .args(["--address", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // It says where it listens as soon as it does.
    let mut said = BufReader::new(host.0.stdout.take().unwrap()).lines();
    let origin = said.next().unwrap().unwrap();
    let origin = origin.strip_prefix("serve: ").unwrap();
    // Hosts serve it at either address, or send a browser from one to the other.
    for path in ["/taps", "/taps/"] {
        let page = browser.page().unwrap();
        page.goto(&format!("{origin}{path}")).unwrap();
        page.wait_until("document.documentElement.hasAttribute('data-rn-ready')", WAIT).unwrap();
        page.click("#i0-tap").unwrap();
        let said = "document.getElementById('i0-said').textContent === '1 taps'";
        let answered = page.wait_until(said, WAIT);
        assert!(answered.is_ok(), "{path}: {:?}", page.console());
    }
    std::fs::remove_dir_all(&parent).unwrap();
}
