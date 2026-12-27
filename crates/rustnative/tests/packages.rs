//! Capability packages, feature kits, and codemods from the command line
//! (`PLAN.md` Milestone 52): `add` checks a package before adding it,
//! `search` reads the index, `generate kit` writes the kits, and `upgrade`
//! carries a project across a breaking change.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project(name: &str, cargo: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("rustnative-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("rustnative.toml"),
        "[app]\nname = \"demo\"\nid = \"dev.rustnative.demo\"\ndisplay-name = \"Demo\"\nversion = \"0.1.0\"\n\n[style]\ntargets = [\"windows\"]\n",
    )
    .unwrap();
    std::fs::write(root.join("Cargo.toml"), cargo).unwrap();
    std::fs::write(root.join("src/lib.rs"), "//! Demo.\n").unwrap();
    root
}

fn run(root: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rustnative"))
        .current_dir(root)
        .args(arguments)
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const CARGO: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nrustnative-core = \"0.1\"\n";

#[test]
fn a_package_is_checked_before_it_is_added() {
    let root = project("add", CARGO);
    let battery = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/package-battery");
    let added = run(&root, &["add", battery.to_str().unwrap()]);
    assert!(added.status.success(), "{}", text(&added));
    let cargo = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("package-battery = { path ="), "{cargo}");
    assert!(
        text(&run(&root, &["add", battery.to_str().unwrap()])).contains("already a dependency")
    );

    // A package with no Windows code is refused, with the reason.
    let foreign = root.join("foreign");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(
        foreign.join("Cargo.toml"),
        "[package]\nname = \"android-only\"\nversion = \"1.0.0\"\n\n[package.metadata.rustnative]\ncontract = \"X\"\nbackends = [\"android\"]\nframework = \"0.1\"\n",
    )
    .unwrap();
    let refused = run(&root, &["add", foreign.to_str().unwrap()]);
    assert!(
        !refused.status.success() && text(&refused).contains("no code for the windows backend"),
        "{}",
        text(&refused)
    );

    let found = run(&root, &["search", "battery"]);
    assert!(text(&found).contains("package-battery 0.1.0"), "{}", text(&found));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_kit_listing_that_cannot_be_read_is_not_written_over() {
    // L10-F23
    let root = project("kit-unread", &format!("{CARGO}rustnative-server = \"0.1\"\n"));
    std::fs::create_dir_all(root.join("src/kits")).unwrap();
    let listing = b"// caf\xe9\npub mod own;\n";
    std::fs::write(root.join("src/kits/mod.rs"), listing).unwrap();
    assert!(!run(&root, &["generate", "kit", "auth"]).status.success());
    assert_eq!(std::fs::read(root.join("src/kits/mod.rs")).unwrap(), listing);
    assert!(!root.join("src/kits/auth.rs").exists(), "nothing was written");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn kits_are_written_in_order_on_the_server_model() {
    let plain = project("kit-plain", CARGO);
    assert!(
        text(&run(&plain, &["generate", "kit", "auth"])).contains("rustnative-server"),
        "needs the server model"
    );
    let root = project("kits", &format!("{CARGO}rustnative-server = \"0.1\"\n"));
    assert!(
        text(&run(&root, &["generate", "kit", "admin"])).contains("kit auth"),
        "admin builds on auth"
    );
    assert!(
        text(&run(&root, &["generate", "kit", "commerce"])).contains("kit auth"),
        "commerce sells to the signed-in account, so it builds on auth (L10-F7)"
    );
    assert!(run(&root, &["generate", "kit", "auth"]).status.success());
    assert!(run(&root, &["generate", "kit", "admin"]).status.success());
    assert!(run(&root, &["generate", "kit", "commerce"]).status.success());
    let listing = std::fs::read_to_string(root.join("src/kits/mod.rs")).unwrap();
    assert!(listing.contains("pub mod auth;\npub mod admin;\npub mod commerce;"), "{listing}");
    assert!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap().contains("pub mod kits;"));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(plain);
}

#[test]
fn upgrade_rewrites_in_place_and_reports_the_rest() {
    let root = project("upgrade", CARGO);
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codemod-corpus");
    std::fs::copy(corpus.join("struct-literals/input.rs"), root.join("src/insets.rs")).unwrap();
    std::fs::copy(corpus.join("leave-alone/input.rs"), root.join("src/other.rs")).unwrap();

    let dry = run(&root, &["upgrade", "--from", "0.0", "--dry-run"]);
    assert!(text(&dry).contains("(dry run)"), "{}", text(&dry));
    assert_eq!(
        std::fs::read_to_string(root.join("src/insets.rs")).unwrap(),
        std::fs::read_to_string(corpus.join("struct-literals/input.rs")).unwrap(),
        "a dry run writes nothing"
    );
    let upgraded = run(&root, &["upgrade", "--from", "0.0"]);
    assert!(upgraded.status.success(), "{}", text(&upgraded));
    assert_eq!(
        std::fs::read_to_string(root.join("src/insets.rs")).unwrap(),
        std::fs::read_to_string(corpus.join("struct-literals/expected.rs")).unwrap()
    );
    assert!(text(&upgraded).contains("by hand"), "uncertain places are reported");
    assert!(text(&run(&root, &["upgrade", "--from", "0.1"])).contains("nothing to do"));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

/// L10.12: what a codemod writes is checked by the compiler, against the
/// type as it is after the change, wherever the codemod left nothing for a
/// person to do.
#[test]
fn an_upgraded_file_compiles_unless_something_was_left_by_hand() {
    const CORE: &str = "#[derive(Clone, Debug, PartialEq)] pub struct EdgeInsets { pub top: i32, pub start: i32, pub bottom: i32, pub end: i32 }
        impl EdgeInsets { pub fn all(all: i32) -> Self { Self { top: all, start: all, bottom: all, end: all } } }
        #[derive(Default)] pub struct LayoutStyle(Option<EdgeInsets>);
        impl LayoutStyle { pub fn with_padding(self, padding: EdgeInsets) -> Self { Self(Some(padding)) } }";
    let root = project("codemod-compiles", CARGO);
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compile = |name: &str, file: &Path, with: &[&str]| {
        let output = Command::new(&rustc)
            .current_dir(&root)
            .args(["--edition", "2024", "--crate-type", "lib", "--emit", "metadata"])
            .args(with)
            .args(["--crate-name", name, "-A", "warnings"])
            .arg(file)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}: {}", file.display(), text(&output));
    };
    std::fs::write(root.join("core.rs"), CORE).unwrap();
    compile("rustnative_core", Path::new("core.rs"), &[]);
    let core = ["--extern", "rustnative_core=librustnative_core.rmeta"];
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/codemod-corpus");
    let mut compiled = 0;
    for case in std::fs::read_dir(corpus).unwrap().flatten() {
        if !case.path().join("manual.txt").exists() {
            compile("upgraded", &case.path().join("expected.rs"), &core);
            compiled += 1;
        }
    }
    assert!(compiled >= 3, "{compiled} cases compiled");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

// OWED Task 1.9
#[test]
fn an_index_and_a_package_of_a_later_schema_are_refused_for_that() {
    let root = project("later-schema", CARGO);
    let index = root.join("index.json");
    let index_path = index.to_str().unwrap().to_owned();
    let package = root.join("later-package");
    std::fs::create_dir_all(&package).unwrap();
    let write = |schema: &str| {
        // Neither holds a field this version knows.
        std::fs::write(&index, format!(r#"{{ "schema": {schema}, "crates": [] }}"#)).unwrap();
        let cargo = format!(
            "[package]\nname = \"later-package\"\n[package.metadata.rustnative]\nschema = {schema}\n"
        );
        std::fs::write(package.join("Cargo.toml"), cargo).unwrap();
    };
    let asked = || {
        let search = run(&root, &["search", "battery", "--index", &index_path]);
        [search, run(&root, &["add", package.to_str().unwrap()])]
    };
    write("2");
    for refused in asked() {
        let said = text(&refused);
        assert!(!refused.status.success(), "{said}");
        assert!(said.contains("schema 2") && said.contains("reads schema 1"), "{said}");
    }
    // Of this one, it is the field that is missing.
    write("1");
    for refused in asked() {
        let said = text(&refused);
        assert!(!refused.status.success() && said.contains("missing field"), "{said}");
    }
    assert_eq!(std::fs::read_to_string(root.join("Cargo.toml")).unwrap(), CARGO);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(root);
}

/// The version 1 package formats (`docs/formats.md`), frozen in
/// `tests/fixtures/packages/v1/`: a crate's `[package.metadata.rustnative]`
/// and the package index still read.
#[test]
fn package_metadata_and_index_v1_still_read() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/packages/v1");
    let index = fixtures.join("index.json");
    let index = index.to_str().unwrap();

    let found = run(&fixtures, &["search", "frozen", "--index", index]);
    let listed = text(&found);
    assert!(found.status.success(), "{listed}");
    assert!(listed.contains("frozen-package 1.2.3"), "{listed}");
    assert!(listed.contains("frozen-without-grants 0.1.0"), "{listed}");

    let root = project("frozen-metadata", CARGO);
    let package = fixtures.join("frozen-package");
    let added = run(&root, &["add", package.to_str().unwrap()]);
    assert!(added.status.success(), "{}", text(&added));
    let cargo = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("frozen-package = { path ="), "{cargo}");

    let from_index = project("frozen-index", CARGO);
    let added = run(&from_index, &["add", "frozen-without-grants", "--index", index]);
    assert!(added.status.success(), "{}", text(&added));
    let cargo = std::fs::read_to_string(from_index.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("frozen-without-grants = \"0.1.0\""), "{cargo}");
    for root in [root, from_index] {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(root);
    }
}
