//! `rustnative compliance` on a project whose dependencies are all beside it,
//! so that Cargo needs neither the network nor its cache.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// Writes the crate `name` into the folder `at`.
fn package(at: &Path, name: &str, manifest: &str) {
    std::fs::create_dir_all(at.join("src")).unwrap();
    let text = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    std::fs::write(at.join("Cargo.toml"), text + manifest).unwrap();
    std::fs::write(at.join("src/lib.rs"), "").unwrap();
}

/// An application with a crate of each kind, in a folder of its own.
fn application(name: &str, table: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("rustnative-evidence-{name}-{}", std::process::id()));
    if root.exists() {
        std::fs::remove_dir_all(&root).unwrap();
    }
    package(
        &root,
        "notes",
        "build = \"build.rs\"\n[workspace]\nmembers = [\"page\"]\n[dependencies]\nlinked = { path = \"linked\" }\n\
         maker = { path = \"maker\" }\n[target.'cfg(windows)'.dependencies]\nfor-windows = { path = \"for-windows\" }\n\
         [target.'cfg(target_os = \"android\")'.dependencies]\nfor-android = { path = \"for-android\" }\n\
         [build-dependencies]\nbuilder = { path = \"builder\" }\n[dev-dependencies]\ntester = { path = \"tester\" }\n",
    );
    std::fs::write(root.join("build.rs"), "fn main() {}\n").unwrap();
    package(
        &root.join("linked"),
        "linked",
        "license = \"MIT/Apache-2.0\"\n[dependencies]\nbelow = { path = \"../below\" }\n",
    );
    package(
        &root.join("maker"),
        "maker",
        "[lib]\nproc-macro = true\n[dependencies]\nmaker-part = { path = \"../maker-part\" }\n",
    );
    package(&root.join("page"), "page", "[dependencies]\nfor-page = { path = \"../for-page\" }\n");
    // `for-windows` keeps its license in a file.
    for name in
        ["below", "maker-part", "for-windows", "for-android", "for-page", "builder", "tester"]
    {
        let more = if name == "for-windows" { "license-file = \"TERMS.txt\"\n" } else { "" };
        package(&root.join(name), name, more);
    }
    let app = "[app]\nname = \"notes\"\nid = \"dev.rustnative.notes\"\ndisplay-name = \"Notes\"\nversion = \"1.0.0\"\n";
    std::fs::write(root.join("rustnative.toml"), format!("{app}{table}")).unwrap();
    let mut lock = Command::new(env!("CARGO"));
    lock.current_dir(&root).args(["generate-lockfile", "--offline"]);
    assert!(lock.status().unwrap().success());
    root
}

/// Runs `rustnative compliance <arguments>`; the text of the file `name` it
/// wrote.
fn evidence(root: &Path, arguments: &[&str]) -> impl Fn(&str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(root)
        .arg("compliance")
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let folder = root.join("target/compliance");
    move |name| std::fs::read_to_string(folder.join(name)).unwrap()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// The names in the evidence's list of crates, which every file agrees on.
fn crates(read: &impl Fn(&str) -> String) -> Vec<String> {
    let names = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|one| one["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let listed = names(&json(&read("sbom.cdx.json"))["components"]);
    assert_eq!(listed, names(&json(&read("dependency-inventory.json"))));
    let licenses = read("licenses.md");
    for name in &listed {
        assert!(licenses.contains(&format!("- {name} 0.1.0")), "{name}: {licenses}");
    }
    assert_eq!(licenses.matches("\n- ").count(), listed.len(), "{licenses}");
    listed
}

// Review of the command line, 8: it listed the crates of tests, of build
// scripts and of other systems, and the application as a part of itself.
#[test]
fn the_evidence_lists_only_the_crates_of_the_platforms_build() {
    let root = application("crates", "");
    let read = evidence(&root, &["windows"]);
    assert_eq!(crates(&read), ["below", "for-windows", "linked"]);
    let inventory = json(&read("dependency-inventory.json"));
    assert_eq!(inventory[1]["license_file"], "TERMS.txt");
    assert!(
        read("licenses.md")
            .contains("- for-windows 0.1.0, with its license in its file `TERMS.txt`")
    );
    assert!(!read("sbom.cdx.json").contains("purl"), "none of them is from crates.io");
    assert_eq!(crates(&evidence(&root, &["android"])), ["below", "for-android", "linked"]);
    let read = evidence(&root, &["linux"]);
    assert_eq!(crates(&read), ["below", "linked"]);
    let sbom = json(&read("sbom.cdx.json"));
    assert_eq!(sbom["components"][1]["licenses"][0]["expression"], "MIT OR Apache-2.0");
    assert!(sbom["components"][0]["licenses"].is_null(), "no license is not an expression: {sbom}");
    let here = crates(&evidence(&root, &[]));
    assert_eq!(here.contains(&"for-windows".to_owned()), cfg!(windows), "this machine's: {here:?}");

    // A WebAssembly subtree is shipped too, with the server that serves it.
    let table = std::fs::read_to_string(root.join("rustnative.toml")).unwrap();
    std::fs::write(root.join("rustnative.toml"), table + "[web]\nsubtrees = [\"page\"]\n").unwrap();
    let web = crates(&evidence(&root, &["web"]));
    assert!(
        ["for-page", "linked", "page"].iter().all(|name| web.iter().any(|one| one == name)),
        "{web:?}"
    );
    assert_eq!(crates(&evidence(&root, &["android"])), ["below", "for-android", "linked"]);
    std::fs::remove_dir_all(&root).unwrap();
}

// Review of the command line, 8: `[android]` was not read, and "off unless the
// person consents" was said of every application's telemetry.
#[test]
fn the_evidence_says_of_permissions_and_telemetry_only_what_the_project_says() {
    let root = application(
        "permissions",
        "[resources.data]\nkind = \"directory\"\n[package]\ncapabilities = [\"webcam\"]\n\
         [android]\npermissions = [\"android.permission.CAMERA\"]\nshare-types = [\"text/plain\"]\n\
         [[android.tiles]]\nid = \"quick\"\nlabel = \"Quick\"\n",
    );
    let read = evidence(&root, &[]);
    let privacy = json(&read("privacy-manifest.json"));
    // Two of them are the host library's: `the_manifest_declares_what_the_project_says`
    // in rustnative-build holds that these are the manifest's.
    let asked = ["ACCESS_NETWORK_STATE", "CAMERA", "POST_NOTIFICATIONS"];
    let asked = asked.map(|name| format!("android.permission.{name}"));
    assert_eq!(privacy["android_permissions"], serde_json::json!(asked));
    let text = read("permissions.md");
    for line in [
        "- MSIX package capability `webcam`",
        "- Android permission `android.permission.CAMERA`",
        "- takes `text/plain` that other Android applications share",
        "- `data`, a resource of `rustnative dev`; a release build has none",
    ] {
        assert!(text.lines().any(|one| one == line), "{line}:\n{text}");
    }
    let telemetry = &privacy["telemetry"];
    assert!(telemetry["status"].as_str().unwrap().starts_with("not known"), "{telemetry}");
    assert!(telemetry["look"].as_str().unwrap().contains("does not link"), "{telemetry}");
    std::fs::remove_dir_all(&root).unwrap();

    // Without `[android]`, nothing is said of Android unless it is asked for.
    let root = application("no-android", "");
    let privacy = |arguments: &[&str]| json(&evidence(&root, arguments)("privacy-manifest.json"));
    assert!(privacy(&[])["android_permissions"].is_null());
    let host = serde_json::json!(["android.permission.ACCESS_NETWORK_STATE"]);
    assert_eq!(privacy(&["android"])["android_permissions"], host);
    std::fs::remove_dir_all(&root).unwrap();
}
