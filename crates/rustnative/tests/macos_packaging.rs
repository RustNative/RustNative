//! What `rustnative package macos`, `run macos` and `package tui` make of a
//! project on a Mac, read back with the system's own tools.
//!
//! The project is a program that prints where it runs: what is packaged is not
//! the matter here, and nothing comes to the screen.
#![cfg(target_os = "macos")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helper functions in an integration test are test code too: a failed expectation is the test failing"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

const TOML: &str = r#"
[app]
name = "where-am-i"
id = "com.example.where_am_i"
display-name = "Ada's \"Best\" <Café> & More/Less"
version = "1.2.3"
description = "Says where it's run"
icon = "icon.png"
url-schemes = ["whereami"]

[macos]
category = "public.app-category.utilities"
sandbox = true

[macos.usage]
camera = "To scan <things> & more"

[macos.entitlements]
"com.apple.security.network.client" = true

[macos.info-plist]
LSUIElement = true
CFBundleDocumentTypes = [{ CFBundleTypeName = "Note", LSItemContentTypes = ["public.plain-text"] }]
"#;

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rn-macos-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("locales")).unwrap();
        let write = |file: &str, text: &str| std::fs::write(root.join(file), text).unwrap();
        write("rustnative.toml", TOML);
        write(
            "Cargo.toml",
            "[package]\nname = \"where-am-i\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\n[workspace]\n",
        );
        write(
            "src/main.rs",
            "fn main() { println!(\"here: {}\", std::env::current_exe().unwrap().display()); }",
        );
        write("locales/en.ftl", "a = a\n");
        write("locales/fr.ftl", "a = a\n");
        // A picture of 64 by 64 pixels, from one that every Mac has.
        said(Command::new("sips").args(["-s", "format", "png", "-z", "64", "64"]).args([
            "/System/Library/CoreServices/CoreTypes.bundle/Contents/Resources/GenericApplicationIcon.icns",
            "--out",
        ]).arg(root.join("icon.png")));
        Self(root)
    }

    fn rustnative(&self, arguments: &[&str]) -> String {
        said(
            Command::new(env!("CARGO_BIN_EXE_rustnative"))
                .current_dir(&self.0)
                .env_remove("CARGO_TARGET_DIR")
                .args(arguments),
        )
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("{} is left: {error}", self.0.display());
        }
    }
}

/// What `command` printed, which has to end well.
fn said(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let text = [output.stdout, output.stderr].map(|it| String::from_utf8_lossy(&it).into_owned());
    assert!(output.status.success(), "{command:?}:\n{}", text.concat());
    text.concat()
}

/// The value at `key` of a property list, as `plutil` reads it.
fn value(file: &Path, key: &str) -> String {
    said(Command::new("plutil").args(["-extract", key, "raw", "-o", "-"]).arg(file))
        .trim()
        .to_owned()
}

#[test]
fn a_package_is_a_signed_bundle_for_both_processors() {
    let project = Project::new("package");
    let printed = project.rustnative(&["package", "macos"]);
    let folder = project.0.join("target/package");
    let bundle = folder.join("Ada's \"Best\" <Cafe\u{301}> & More-Less.app");
    assert_eq!(printed.matches("Packaged ").count(), 4, "{printed}");
    let mut left: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            bundle.file_name().unwrap().to_str().unwrap(),
            "where-am-i-1.2.3.dmg",
            "where-am-i-1.2.3.pkg",
            "where-am-i-1.2.3.zip",
        ],
        "and nothing that was needed on the way"
    );

    // What the system knows of it.
    let info = bundle.join("Contents/Info.plist");
    for (key, expected) in [
        ("CFBundleDisplayName", "Ada's \"Best\" <Café> & More/Less"),
        ("CFBundleIdentifier", "com.example.where-am-i"),
        ("CFBundleExecutable", "where-am-i"),
        ("CFBundleShortVersionString", "1.2.3"),
        ("CFBundleURLTypes.0.CFBundleURLSchemes.0", "whereami"),
        ("CFBundleLocalizations.1", "fr"),
        ("CFBundleDocumentTypes.0.LSItemContentTypes.0", "public.plain-text"),
        ("LSApplicationCategoryType", "public.app-category.utilities"),
        ("LSMinimumSystemVersion", "14.0"),
        ("LSUIElement", "true"),
        ("NSCameraUsageDescription", "To scan <things> & more"),
    ] {
        assert_eq!(value(&info, key), expected, "{key}");
    }
    assert!(!std::fs::read_to_string(&info).unwrap().contains("NSMicrophone"));
    let icon = bundle.join("Contents/Resources/AppIcon.icns");
    let sizes = said(Command::new("sips").args(["-g", "pixelWidth"]).arg(&icon));
    assert!(sizes.contains("pixelWidth: 64") || sizes.contains("pixelWidth: 32"), "{sizes}");

    // Both processors, the oldest system, and a signature over all of it.
    let executable = bundle.join("Contents/MacOS/where-am-i");
    let processors = said(Command::new("lipo").arg("-archs").arg(&executable));
    assert!(processors.contains("arm64") && processors.contains("x86_64"), "{processors}");
    let build = said(Command::new("vtool").arg("-show-build").arg(&executable));
    assert_eq!(build.matches("minos 14.0").count(), 2, "{build}");
    said(
        Command::new("codesign").args(["--verify", "--strict", "--all-architectures"]).arg(&bundle),
    );
    let signed = said(Command::new("codesign").args(["-d", "-v"]).arg(&bundle));
    assert!(signed.contains("runtime") && signed.contains("Info.plist entries"), "{signed}");
    let allowed =
        said(Command::new("codesign").args(["-d", "--entitlements", "-", "--xml"]).arg(&bundle));
    for name in ["app-sandbox", "network.client", "device.camera"] {
        assert!(allowed.contains(&format!("com.apple.security.{name}")), "{name}: {allowed}");
    }
    assert!(!allowed.contains("get-task-allow"), "no debugger elsewhere: {allowed}");

    // What was produced from it holds the same.
    let out = project.0.join("out");
    said(
        Command::new("ditto").args(["-x", "-k"]).arg(folder.join("where-am-i-1.2.3.zip")).arg(&out),
    );
    said(Command::new("codesign").arg("--verify").arg(out.join(bundle.file_name().unwrap())));
    let mounted = project.0.join("mounted");
    said(
        Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
            .arg(&mounted)
            .arg(folder.join("where-am-i-1.2.3.dmg")),
    );
    let link = std::fs::read_link(mounted.join("Applications"));
    let verified = Command::new("codesign")
        .arg("--verify")
        .arg(mounted.join(bundle.file_name().unwrap()))
        .status();
    said(Command::new("hdiutil").arg("detach").arg(&mounted));
    assert_eq!(link.unwrap(), Path::new("/Applications"));
    assert!(verified.unwrap().success());
    let files = said(
        Command::new("pkgutil").arg("--payload-files").arg(folder.join("where-am-i-1.2.3.pkg")),
    );
    assert!(files.contains("Contents/MacOS/where-am-i"), "{files}");
}

#[test]
fn a_program_runs_from_its_bundle_and_prints_here() {
    let project = Project::new("run");
    // The sandbox would make a folder for this program in the person's
    // library.
    std::fs::write(project.0.join("rustnative.toml"), TOML.replace("sandbox = true", "")).unwrap();
    let printed = project.rustnative(&["run", "macos"]);
    let expected =
        "rustnative-run/Ada's \"Best\" <Cafe\u{301}> & More-Less.app/Contents/MacOS/where-am-i";
    assert!(printed.contains(expected), "{printed}");
}

#[test]
fn a_terminal_program_is_an_archive_with_its_formula() {
    let project = Project::new("tui");
    let printed = project.rustnative(&["package", "tui", "--homebrew", "https://example.com/get/"]);
    assert_eq!(printed.matches("Packaged ").count(), 2, "{printed}");
    let folder = project.0.join("target/package");
    let archive = folder.join("where-am-i-1.2.3-macos.tar.gz");
    let formula = std::fs::read_to_string(folder.join("where-am-i.rb")).unwrap();
    let sum = said(Command::new("shasum").args(["-a", "256"]).arg(&archive));
    for line in [
        "class WhereAmI < Formula",
        r"desc 'Says where it\'s run'",
        "url 'https://example.com/get/where-am-i-1.2.3-macos.tar.gz'",
        &format!("sha256 '{}'", sum.split(' ').next().unwrap()),
        "exec \"#{libexec}/where-am-i\" --tui \"$@\"",
    ] {
        assert!(formula.contains(line), "{line}: {formula}");
    }
    said(Command::new("ruby").arg("-c").arg(folder.join("where-am-i.rb")));
    let out = project.0.join("out");
    std::fs::create_dir(&out).unwrap();
    said(Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&out));
    assert!(said(&mut Command::new(out.join("where-am-i"))).starts_with("here: "));
}

#[test]
fn an_identity_that_is_not_there_is_named_before_the_build() {
    let project = Project::new("identity");
    let refused = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rustnative"))
            .current_dir(&project.0)
            .args(["package", "macos", "--sign"])
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let error = refused(&["Developer ID Application: Nobody (NOBODY0000)"]);
    assert!(error.contains("no valid identity `Developer ID Application: Nobody"), "{error}");
    let error = refused(&["Apple Distribution: Nobody", "--notarize", "profile"]);
    assert!(error.contains("Apple notarizes what a `Developer ID"), "{error}");
    assert!(!project.0.join("target").exists(), "nothing was built");
}
