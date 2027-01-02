//! `rustnative compliance` (`PLAN.md` Milestone 51): compliance evidence
//! generated from the build, into `target/compliance/`.
//!
//! - `sbom.cdx.json`: a `CycloneDX` 1.5 software bill of materials: every
//!   crate the application links on one platform, from `cargo tree`, with its
//!   license, and its purl if it is from crates.io. Not the crates of tests,
//!   of build scripts, or of procedural macros, and not the standard library.
//! - `licenses.md`: the crates grouped by license.
//! - `dependency-inventory.json`: name, version, source, license, license file.
//! - `privacy-manifest.json` and `permissions.md`: what `rustnative.toml`
//!   declares (URL schemes, package capabilities, development resources), the
//!   permissions the Android build puts into its manifest, and where to look
//!   for telemetry, which the project's configuration does not say.
//! - `accessibility-report.json`: the outcome of the application's
//!   accessibility tests, when it has them (the test targets named
//!   `accessibility*`, as `tests/accessibility.rs` is), with how many ran.
//!   A failure, or a suite in which nothing ran, is written to the report
//!   and fails the command: evidence of no test is not evidence.
//! - `traceability.json`: requirement ids mapped to the tests that verify
//!   them, from `// req: ID` annotations in the project's tests. An id on
//!   a function that is not a test maps to nothing.

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::platform::Platform;
use crate::project::Project;
use crate::toolchain::cargo;

fn io(what: String) -> impl FnOnce(std::io::Error) -> Error {
    move |cause| Error::Io { what, cause }
}

/// A crate the application links.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Component {
    /// Its name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Where it comes from: `crates.io`, `registry` (another one), `path`, or
    /// `git`.
    pub source: &'static str,
    /// Its license as an SPDX expression, if its manifest has one.
    pub license: Option<String>,
    /// The file with its license, if its manifest names one.
    pub license_file: Option<String>,
}

/// What `cargo metadata` calls crates.io, whichever protocol its index is read by.
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// The `source` of a [`Component`] from there.
const FROM_CRATES_IO: &str = "crates.io";

/// Where `package` (of `cargo metadata`) comes from.
fn source_of(package: &Value) -> &'static str {
    match package["source"].as_str() {
        Some(CRATES_IO) => FROM_CRATES_IO,
        Some(source) if source.starts_with("git+") => "git",
        Some(_) => "registry",
        None => "path",
    }
}

/// `license` as an SPDX expression: Cargo still takes the older
/// `MIT/Apache-2.0`, where `/` stands for `OR`.
fn expression(license: &str) -> String {
    license.split('/').map(str::trim).collect::<Vec<_>>().join(" OR ")
}

/// The crates `tree` lists (`cargo tree --prefix none -f '{p}'` output), with
/// what `metadata` says of each. The package `application` is not a part of
/// itself.
///
/// # Errors
///
/// [`Error::Failed`] for a line that names no package of `metadata`, which
/// would otherwise be left out without a word.
pub fn components(metadata: &Value, tree: &str, application: &Value) -> Result<Vec<Component>> {
    let packages = metadata["packages"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut components = std::collections::BTreeSet::new();
    for line in tree.lines().map(str::trim).filter(|line| !line.is_empty()) {
        // `name v1.2.3 (where it is, unless it is crates.io) (*)`
        let shown = line.strip_suffix(" (*)").unwrap_or(line);
        let mut parts = shown.splitn(3, ' ');
        let (name, version) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let version = version.strip_prefix('v').unwrap_or(version);
        let source = match parts.next() {
            None => FROM_CRATES_IO,
            Some(place) if place.starts_with("(registry ") => "registry",
            Some(place) if place.contains("://") && place.contains('#') => "git",
            Some(_) => "path",
        };
        let package = packages
            .iter()
            .find(|package| {
                (package["name"].as_str(), package["version"].as_str(), source_of(package))
                    == (Some(name), Some(version), source)
            })
            .ok_or_else(|| {
                Error::Failed(format!("cargo metadata does not know what cargo tree names: {line}"))
            })?;
        if package["id"] != application["id"] {
            components.insert(Component {
                name: name.to_owned(),
                version: version.to_owned(),
                source,
                license: package["license"].as_str().map(expression),
                license_file: package["license_file"].as_str().map(str::to_owned),
            });
        }
    }
    Ok(components.into_iter().collect())
}

/// What `platform` is built for: the Rust targets of the application, none
/// for the one Cargo builds for by default, and whether the project's
/// WebAssembly subtrees ship with it.
fn shipped(platform: Option<Platform>, config: &Config) -> Result<(Vec<&'static str>, bool)> {
    Ok(match platform {
        None | Some(Platform::Web) => (Vec::new(), true),
        Some(Platform::Tui) => (Vec::new(), false),
        Some(Platform::Windows) if cfg!(windows) => (Vec::new(), false),
        Some(Platform::Windows) => (vec!["x86_64-pc-windows-msvc"], false),
        Some(Platform::Linux) if cfg!(target_os = "linux") => (Vec::new(), false),
        Some(Platform::Linux) => (vec!["x86_64-unknown-linux-gnu"], false),
        // Whatever this machine is: both processors' are the same crates.
        Some(Platform::Macos) => (vec!["aarch64-apple-darwin", "x86_64-apple-darwin"], false),
        Some(Platform::Android) => (crate::package::android::targets(config, &[])?, false),
        Some(platform) => {
            let milestone = platform.planned_milestone();
            return Err(Error::NoBackend { platform, milestone });
        }
    })
}

/// The crates `package` links on `targets`, as `cargo tree` lists them: its
/// normal dependencies and theirs. A build script's crates and a procedural
/// macro run on the machine that builds, and those of the tests nowhere else.
fn linked(root: &Path, package: &str, targets: &[&str]) -> Result<String> {
    let mut command = cargo::command();
    command.current_dir(root).args(["tree", "--locked", "--edges", "normal,no-proc-macro"]);
    command.args(["--prefix", "none", "--format", "{p}", "--package", package]);
    for target in targets {
        command.args(["--target", target]);
    }
    let output = command
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|cause| cargo::start_error(&command, cause))?;
    if !output.status.success() {
        return Err(Error::ToolFailed { tool: "cargo", code: output.status.code() });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The `CycloneDX` 1.5 document. `built_for` says which build's crates these
/// are.
#[must_use]
pub fn sbom(application: &str, version: &str, built_for: &str, components: &[Component]) -> Value {
    let component = |component: &Component| {
        let mut value = json!({
            "type": "library",
            "name": component.name,
            "version": component.version,
        });
        // The purl of another crate would name a stranger's on crates.io.
        if component.source == FROM_CRATES_IO {
            value["purl"] = json!(format!("pkg:cargo/{}@{}", component.name, component.version));
        }
        if let Some(license) = &component.license {
            value["licenses"] = json!([{ "expression": license }]);
        }
        value
    };
    json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": { "type": "application", "name": application, "version": version },
            "tools": [{ "vendor": "Rust Native", "name": "rustnative compliance" }],
            "properties": [{ "name": "rustnative:built-for", "value": built_for }],
        },
        "components": components.iter().map(component).collect::<Vec<_>>(),
    })
}

/// `licenses.md`.
#[must_use]
pub fn licenses(built_for: &str, components: &[Component]) -> String {
    let mut by_license: BTreeMap<Option<&str>, Vec<&Component>> = BTreeMap::new();
    for component in components {
        by_license.entry(component.license.as_deref()).or_default().push(component);
    }
    let mut text = format!(
        "# Licenses\n\nGenerated by `rustnative compliance`: the crates the application links, built for\n{built_for}.\n",
    );
    for (license, crates) in by_license {
        let license = license.unwrap_or("No license expression in the crate's manifest");
        let _ = write!(text, "\n## {license}\n\n");
        for component in crates {
            let _ = write!(text, "- {} {}", component.name, component.version);
            if let Some(file) = &component.license_file {
                let _ = write!(text, ", with its license in its file `{file}`");
            }
            text.push('\n');
        }
    }
    text
}

/// What the project declares, and the permissions its Android manifest asks
/// for: with `[android]` in `rustnative.toml`, or when the evidence is for it.
fn privacy(config: &Config, android: bool, components: &[Component]) -> Result<Value> {
    let app = &config.app;
    let mut privacy = json!({
        "application": app.id,
        "url_schemes": app.url_schemes,
        "development_resources": config.resources.keys().collect::<Vec<_>>(),
        "package_capabilities": config.package.capabilities,
        "telemetry": {
            "status": "not known: rustnative.toml does not say",
            "look": if components.iter().any(|component| component.name == "rustnative-observe") {
                "the application links rustnative-observe: where its code makes a `Telemetry`, calls \
                 `set_consent`, and names an exporter (docs/telemetry-policy.md)"
            } else {
                "the application does not link rustnative-observe, the framework's telemetry: what \
                 its own code and the crates in sbom.cdx.json send"
            },
        },
    });
    if android || config.android.is_some() {
        let options = crate::package::android::Options::default();
        let project = crate::package::android::describe(config, "", &options)?;
        privacy["android_permissions"] = json!(project.manifest_permissions());
        privacy["android_share_types"] = json!(project.share_types);
    }
    Ok(privacy)
}

/// `permissions.md`, from what [`privacy`] says.
fn permissions(privacy: &Value) -> String {
    let mut text = String::from(
        "# Permissions\n\nWhat `rustnative.toml` declares, and what the Android build adds to it.\n\n",
    );
    for (key, before, after) in [
        ("package_capabilities", "MSIX package capability `", "`"),
        ("android_permissions", "Android permission `", "`"),
        ("android_share_types", "takes `", "` that other Android applications share"),
        ("url_schemes", "handles `", ":` links"),
        (
            "development_resources",
            "`",
            "`, a resource of `rustnative dev`; a release build has none",
        ),
    ] {
        for value in privacy[key].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let _ = writeln!(text, "- {before}{value}{after}");
        }
    }
    text
}

/// Requirement ids → the tests annotated with them (`// req: X-L3-8`
/// before a test function). An id no test carries is kept, with none.
#[must_use]
pub fn traceability(sources: &[(String, String)]) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (file, text) in sources {
        let mut pending: Vec<String> = Vec::new();
        let mut is_test = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(attribute) = trimmed.strip_prefix("#[") {
                is_test |= names_a_test(attribute);
            }
            if let Some(ids) = trimmed.strip_prefix("// req:") {
                pending.extend(
                    ids.split(',').map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()),
                );
            } else if let Some(name) = function_name(trimmed) {
                for id in pending.drain(..) {
                    let tests = map.entry(id).or_default();
                    if is_test {
                        tests.push(format!("{file}::{name}"));
                    }
                }
                is_test = false;
            }
        }
        for id in pending {
            map.entry(id).or_default();
        }
    }
    map
}

/// Whether an attribute (what follows `#[`) makes a function a test:
/// `test`, or a runtime's own, like `tokio::test(…)`.
fn names_a_test(attribute: &str) -> bool {
    let path = attribute.split(['(', ']', ' ']).next().unwrap_or_default();
    path.rsplit("::").next() == Some("test")
}

/// The name of the function whose signature starts on `line`.
fn function_name(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    loop {
        match words.next()? {
            "fn" => break,
            "async" | "const" | "unsafe" | "pub" => {}
            word if word.starts_with("pub(") => {}
            _ => return None,
        }
    }
    words.next()?.split(['(', '<']).next().filter(|name| !name.is_empty())
}

/// The project's accessibility suites: its integration test targets named
/// `accessibility*`. A target is what `cargo test --test` runs whole; the
/// name of a file or a folder above it says nothing about what runs.
#[must_use]
pub fn accessibility_suites(package: &Value) -> Vec<String> {
    package["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|target| {
            target["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "test"))
        })
        .filter_map(|target| target["name"].as_str())
        .filter(|name| name.starts_with("accessibility"))
        .map(str::to_owned)
        .collect()
}

/// How many tests ran, and how many of them failed, from the summary lines
/// (`test result: ok. 3 passed; 1 failed; …`) in a test run's output.
#[must_use]
pub fn tests_run(output: &str) -> (usize, usize) {
    let count = |line: &str, what: &str| -> usize {
        line.split([';', '.'])
            .find_map(|part| part.trim().strip_suffix(what)?.trim().parse().ok())
            .unwrap_or(0)
    };
    output.lines().filter(|line| line.starts_with("test result: ")).fold(
        (0, 0),
        |(run, failed), line| {
            let broken = count(line, "failed");
            (run + count(line, "passed") + broken, failed + broken)
        },
    )
}

/// What a run of the accessibility `suites` showed: the report, and whether
/// it is evidence that they pass. `succeeded` is the test command's own exit.
#[must_use]
pub fn accessibility_report(suites: &[String], succeeded: bool, output: &str) -> (Value, bool) {
    let (run, failed) = tests_run(output);
    let status = match (succeeded && failed == 0, run) {
        (true, 0) => "no test ran",
        (true, _) => "passed",
        (false, _) => "failed",
    };
    let report = json!({ "status": status, "suites": suites, "run": run, "failed": failed });
    (report, status == "passed")
}

/// The Rust files under `directory` of the project at `root`, each by its
/// path in the project.
fn rust_files(root: &Path, directory: &str) -> Result<Vec<(String, String)>> {
    crate::files::with_extension(&root.join(directory), "rs")?
        .into_iter()
        .map(|path| {
            let name = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            let text = std::fs::read_to_string(&path).map_err(io(format!("read {name}")))?;
            Ok((name.replace('\\', "/"), text))
        })
        .collect()
}

/// Writes the evidence for the project containing `here`, with the crates of
/// the build for `platform`.
///
/// # Errors
///
/// `platform` has no backend, Cargo fails, a file cannot be read or written,
/// or the accessibility tests failed or did not run (once every file is
/// written).
pub fn run(here: &Path, platform: Option<Platform>) -> Result<()> {
    let project = Project::find(here)?;
    let config = &project.config;
    let (targets, web) = shipped(platform, config)?;
    let metadata = cargo::metadata(&project.root, &["--locked"])?;
    let package = cargo::own_package(&metadata, &project.root)
        .ok_or_else(|| Error::Failed("this project's package is not in cargo metadata".into()))?;
    let mut tree = linked(&project.root, package["id"].as_str().unwrap_or_default(), &targets)?;
    let mut built_for = if targets.is_empty() {
        let (system, processor) = (std::env::consts::OS, std::env::consts::ARCH);
        format!("the target Cargo builds for by default on {system} {processor}")
    } else {
        targets.join(", ")
    };
    let subtrees = config.web.as_ref().filter(|_| web).map(|web| &web.subtrees);
    for subtree in subtrees.into_iter().flatten() {
        tree.push_str(&linked(&project.root, subtree, &["wasm32-unknown-unknown"])?);
        let _ = write!(built_for, ", with the subtree {subtree} for wasm32-unknown-unknown");
    }
    let components = components(&metadata, &tree, package)?;
    println!("compliance: {} crates, built for {built_for}", components.len());
    let out = project.root.join("target").join("compliance");
    std::fs::create_dir_all(&out).map_err(io(format!("create {}", out.display())))?;
    let write = |name: &str, contents: String| -> Result<()> {
        let path = out.join(name);
        crate::files::write(&path, contents)?;
        println!("compliance: wrote {}", path.display());
        Ok(())
    };
    let app = &config.app;
    write(
        "sbom.cdx.json",
        serde_json::to_string_pretty(&sbom(&app.name, &app.version, &built_for, &components))
            .unwrap_or_default(),
    )?;
    write("licenses.md", licenses(&built_for, &components))?;
    let inventory: Vec<Value> = components
        .iter()
        .map(|component| json!({ "name": component.name, "version": component.version, "source": component.source, "license": component.license, "license_file": component.license_file }))
        .collect();
    write(
        "dependency-inventory.json",
        serde_json::to_string_pretty(&inventory).unwrap_or_default(),
    )?;

    let privacy = privacy(config, platform == Some(Platform::Android), &components)?;
    write("privacy-manifest.json", serde_json::to_string_pretty(&privacy).unwrap_or_default())?;
    write("permissions.md", permissions(&privacy))?;

    let mut sources = rust_files(&project.root, "tests")?;
    sources.extend(rust_files(&project.root, "src")?);
    let suites = accessibility_suites(package);
    let (report, evidence) = if suites.is_empty() {
        (json!({ "status": "no accessibility tests in this project", "suites": [] }), true)
    } else {
        let mut command = cargo::command();
        command.current_dir(&project.root).args(["test", "--no-fail-fast"]);
        for suite in &suites {
            command.args(["--test", suite]);
        }
        command.stderr(std::process::Stdio::inherit());
        let output = command.output().map_err(|cause| cargo::start_error(&command, cause))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let (report, evidence) = accessibility_report(&suites, output.status.success(), &text);
        if !evidence {
            eprintln!("{}", text.trim_end());
        }
        (report, evidence)
    };
    write("accessibility-report.json", serde_json::to_string_pretty(&report).unwrap_or_default())?;
    write(
        "traceability.json",
        serde_json::to_string_pretty(&traceability(&sources)).unwrap_or_default(),
    )?;
    if evidence {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "the accessibility tests are not evidence: {}",
            report["status"].as_str().unwrap_or_default()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_map_to_the_tests_that_carry_them() {
        let sources = vec![(
            "tests/a.rs".to_owned(),
            "// req: X-L3-8, C68-1\n#[test]\nfn grants_are_enforced() {}\nfn helper() {}\n"
                .to_owned(),
        )];
        let map = traceability(&sources);
        assert_eq!(map["X-L3-8"], ["tests/a.rs::grants_are_enforced"]);
        assert_eq!(map["C68-1"], ["tests/a.rs::grants_are_enforced"]);
        assert!(!map.values().flatten().any(|test| test.ends_with("helper")));
    }

    // L10-F24
    #[test]
    fn a_requirement_on_a_function_that_is_no_test_maps_to_nothing() {
        let text = "#[test]\nfn first() {}\n// req: A-1\nfn helper() {}\n\
                    // req: A-2\n#[tokio::test(flavor = \"current_thread\")]\n#[ignore]\n\
                    pub(crate) async fn second() {}\n// req: A-3\n";
        let map = traceability(&[("tests/a.rs".to_owned(), text.to_owned())]);
        assert_eq!(map["A-1"], [""; 0], "a helper verifies nothing");
        assert_eq!(map["A-2"], ["tests/a.rs::second"]);
        assert_eq!(map["A-3"], [""; 0], "nothing follows it");
    }

    // L10-F24: suites are targets run whole, not a filter on test names.
    #[test]
    fn a_suite_is_a_test_target_and_not_a_path_that_mentions_one() {
        let package = json!({ "targets": [
            { "kind": ["lib"], "name": "accessibility", "src_path": "/work/accessibility/src/lib.rs" },
            { "kind": ["test"], "name": "accessibility", "src_path": "/work/accessibility/tests/accessibility.rs" },
            { "kind": ["test"], "name": "billing", "src_path": "/work/accessibility/tests/billing.rs" },
        ] });
        assert_eq!(accessibility_suites(&package), ["accessibility"]);
    }

    // L10-F24, L10.15
    #[test]
    fn a_report_says_passed_only_when_tests_ran_and_none_failed() {
        let suites = ["accessibility".to_owned()];
        let report = |ok: bool, output: &str| accessibility_report(&suites, ok, output);
        let none = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s\n";
        let (value, evidence) = report(true, none);
        assert_eq!((value["status"].as_str(), evidence), (Some("no test ran"), false));
        let mixed = "test result: ok. 2 passed; 0 failed; 0 ignored\ntest result: FAILED. 3 passed; 1 failed; 0 ignored\n";
        let (value, evidence) = report(false, mixed);
        assert_eq!((value["status"].as_str(), evidence), (Some("failed"), false));
        assert_eq!((value["run"].as_u64(), value["failed"].as_u64()), (Some(6), Some(1)));
        let (value, evidence) = report(true, "test result: ok. 2 passed; 0 failed; 1 ignored\n");
        assert_eq!((value["status"].as_str(), evidence), (Some("passed"), true));
        assert!(!report(false, "").1, "a build failure prints no summary");
    }

    #[test]
    fn the_sbom_is_cyclonedx_with_purls() {
        let index = "registry+https://github.com/rust-lang/crates.io-index";
        let git = "git+https://example.com/forked?branch=main#0123abc";
        let metadata = json!({ "packages": [
            { "id": "app", "name": "app", "version": "0.1.0", "license": null, "source": null },
            { "id": "1", "name": "serde", "version": "1.0.200", "license": "MIT OR Apache-2.0", "source": index },
            { "id": "2", "name": "old", "version": "0.3.0", "license": "MIT/Apache-2.0", "source": index },
            { "id": "3", "name": "own", "version": "0.1.0", "license": null, "license_file": "LICENSE.txt", "source": null },
            { "id": "4", "name": "own", "version": "0.1.0", "license": "ISC", "source": git },
            { "id": "5", "name": "tester", "version": "2.0.0", "license": "MIT", "source": index },
            { "id": "6", "name": "serde", "version": "1.0.200", "license": null, "source": "registry+https://example.com/index" },
        ] });
        let tree = "app v0.1.0 (/work/app)\nserde v1.0.200\nold v0.3.0\nserde v1.0.200 (*)\n\
                    own v0.1.0 (/work/my own)\nown v0.1.0 (https://example.com/forked?branch=main#0123abc)\n\
                    serde v1.0.200 (registry `ours`)\n";
        let app = &metadata["packages"][0];
        let found = components(&metadata, tree, app).unwrap();
        let names: Vec<_> = found.iter().map(|one| (one.name.as_str(), one.source)).collect();
        assert_eq!(
            names,
            [
                ("old", "crates.io"),
                ("own", "git"),
                ("own", "path"),
                ("serde", "crates.io"),
                ("serde", "registry"),
            ]
        );
        let document = sbom("app", "0.1.0", "x86_64-pc-windows-msvc", &found);
        assert_eq!(document["specVersion"], "1.5");
        // A purl without more names a crate of crates.io, so no other has one.
        let purls: Vec<_> = (0..5).map(|at| document["components"][at]["purl"].as_str()).collect();
        let theirs = Some("pkg:cargo/serde@1.0.200");
        assert_eq!(purls, [Some("pkg:cargo/old@0.3.0"), None, None, theirs, None]);
        // `/` is no SPDX operator, and no license is no expression.
        let license = |at: usize| &document["components"][at]["licenses"];
        assert_eq!(license(0)[0]["expression"], "MIT OR Apache-2.0");
        assert!(license(2).is_null(), "{}", license(2));
        let text = licenses("x86_64-pc-windows-msvc", &found);
        assert!(text.contains("## MIT OR Apache-2.0\n\n- old 0.3.0\n- serde 1.0.200\n"), "{text}");
        let none = "## No license expression in the crate's manifest\n\n\
                    - own 0.1.0, with its license in its file `LICENSE.txt`\n- serde 1.0.200\n";
        assert!(text.contains(none), "{text}");
        let unknown = components(&metadata, "ghost v1.0.0\n", app).unwrap_err().to_string();
        assert!(unknown.contains("ghost v1.0.0"), "{unknown}");
    }
}
