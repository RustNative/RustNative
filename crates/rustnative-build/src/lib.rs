//! Build-script support for Rust Native applications: the icon, manifest,
//! and version information a Windows executable carries.
//!
//! An application's `build.rs` is one line:
//!
//! ```text
//! fn main() {
//!     rustnative_build::embed_resources();
//! }
//! ```
//!
//! which reads the project's `rustnative.toml`, writes an `.ico`, an application
//! manifest, and a `.rc` into the build directory, compiles them with the
//! Windows SDK's `rc.exe`, and tells Cargo to link the result. The
//! executable then has an icon in Explorer, a version in its properties,
//! and — the part this framework depends on rather than merely likes —
//! per-monitor DPI awareness, Common Controls v6, and the `supportedOS`
//! entries without which layered child windows (Milestone 27's opacity)
//! and themed tab controls (Milestone 30) do not behave as documented.
//!
//! # When the SDK is not there
//!
//! Resource compilation is skipped with a Cargo warning rather than
//! failing the build: an application still runs without an icon, and a
//! contributor without the SDK can still `cargo check`. `rustnative doctor` is
//! where a missing SDK is reported as a problem.
//!
//! Resources are embedded when the *target* is Windows with MSVC's linker
//! (Cargo's `CARGO_CFG_TARGET_OS`/`CARGO_CFG_TARGET_ENV`), whatever machine
//! runs the build.
//!
//! # Migration (layer-solidity U34)
//!
//! - `styles::style_file` returns `Result<Option<PathBuf>, String>`: a
//!   malformed `rustnative.toml`, or a `[style] file` that does not exist,
//!   is an error instead of the default theme. `styles::style_path` gives
//!   the expected path whether or not the file exists.
//! - `manifest::application_manifest` takes a [`manifest::Version`], and
//!   `rc::Resources::version` is one: a version Windows cannot hold
//!   (`1.70000.0`, `x.y.z`, five parts) stops the build instead of
//!   becoming zeros.
//! - `android::AndroidProject::files` returns a `Result` and checks the
//!   project (surface slots, resource-name clashes, asset-pack names and
//!   deliveries, password variable names, the version code);
//!   `AndroidProject::manifest` is no longer public.
//!   `AndroidProject::version_code` is an `Option<u32>` override, and
//!   `android::version_code` returns a `Result` under a new scheme
//!   (`major·1 000 000 + minor·1 000 + patch + 1`), never smaller than the
//!   old code for the same version. `AndroidProject::allow_backup` is new
//!   and off: the manifest no longer opts into backup.
//! - `icon::IconError::BadDirectory` is new; a PNG whose first chunk is not
//!   a 13-byte `IHDR` is `Truncated`.
//! - Every build helper panics when `CARGO_MANIFEST_DIR` or `OUT_DIR` is
//!   unset, instead of reading and writing the current directory, and
//!   `embed_assets` no longer embeds names starting with a dot (except
//!   `.well-known`).
//! - `icon::to_ico` is gone: it read a file outside the build script's
//!   watched inputs, and nothing called it. Read the file and call
//!   `icon::ico_from_bytes`.
//! - An explicit `AndroidProject::version_code` outside
//!   `1..=2_100_000_000`, the codes Google Play accepts, is refused.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

pub mod android;
pub mod assets;
pub mod icon;
pub mod manifest;
pub mod markup;
pub mod messages;
pub mod rc;
mod script;
pub mod sdk;
pub mod styles;

#[cfg(test)]
mod determinism;

use std::path::{Path, PathBuf};

use serde::Deserialize;

use script::Script;

pub use assets::embed_assets;
pub use markup::{compile_rsx, try_compile_rsx};
pub use messages::compile_messages;
pub use styles::compile_styles;

/// What `rustnative.toml` says, as much of it as resources need.
#[derive(Debug, Clone, Deserialize)]
struct Manifest {
    app: App,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct App {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    version: String,
    #[serde(default)]
    publisher: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<PathBuf>,
}

/// Why resources could not be embedded.
#[derive(Debug)]
pub enum BuildError {
    /// `rustnative.toml` is missing, unreadable, or not valid.
    Manifest(String),
    /// A file could not be written into the build directory.
    Io(std::io::Error),
    /// The icon could not be prepared.
    Icon(icon::IconError),
    /// `rc.exe` ran and failed.
    ResourceCompiler(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(message) => write!(f, "rustnative.toml: {message}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Icon(error) => write!(f, "{error}"),
            Self::ResourceCompiler(message) => write!(f, "rc.exe: {message}"),
        }
    }
}

impl std::error::Error for BuildError {}

/// Embeds the application's resources, printing a Cargo warning and
/// carrying on if the Windows SDK is not installed. A target other than
/// Windows has nothing to embed.
///
/// # Panics
///
/// Panics only if `rustnative.toml` itself is wrong — a mistake in the project
/// rather than in the machine, and one that should stop the build.
pub fn embed_resources() {
    let (os, env) = script::target();
    if !embeds_for(os.as_deref(), env.as_deref()) {
        if os.as_deref() == Some("windows") {
            script::warn(
                "resources are embedded only for MSVC targets: this build has no icon, version \
                 information, or application manifest",
            );
        }
        return;
    }
    match try_embed_resources() {
        Ok(true) => {}
        Ok(false) => script::warn(NO_RESOURCE_COMPILER),
        Err(error @ BuildError::Manifest(_)) => panic!("{error}"),
        Err(error) => script::warn(&format!("resources were not embedded: {error}")),
    }
}

/// The warning for a build without `rc.exe`. Cargo cannot watch for an SDK
/// being installed, so it says how to make the script run again.
const NO_RESOURCE_COMPILER: &str = "the Windows SDK's rc.exe was not found: this build has no \
     icon, version information, or application manifest (run `rustnative doctor`; after \
     installing the SDK, touch build.rs or run `cargo clean -p` for this package so this build \
     script runs again)";

/// Whether the target being built takes resources: Windows, linked by
/// MSVC's linker, which reads a `.res`. Decided from Cargo's
/// `CARGO_CFG_TARGET_*`, never `cfg!`, which describes the machine running
/// the build script: building for Android on Windows must not link a
/// `.res`, and building for Windows elsewhere must not skip the manifest
/// silently (L2-F10).
fn embeds_for(target_os: Option<&str>, target_env: Option<&str>) -> bool {
    target_os == Some("windows") && target_env == Some("msvc")
}

/// Embeds the resources, reporting whether `rc.exe` was found and run.
///
/// # Errors
///
/// [`BuildError`] for a bad `rustnative.toml`, a file that could not be written, an
/// unusable icon, or a failing `rc.exe`.
pub fn try_embed_resources() -> Result<bool, BuildError> {
    let script = Script::from_env().map_err(BuildError::Manifest)?;
    let resources = prepare(&script)?;

    let Some(compiler) = resource_compiler() else {
        return Ok(false);
    };
    let out = &script.out;
    let rc_script = out.join(format!("{}.rc", resources.name));
    let object = out.join(format!("{}.res", resources.name));
    let output = std::process::Command::new(compiler)
        .current_dir(out)
        .arg("/nologo")
        .arg("/fo")
        .arg(&object)
        .arg(&rc_script)
        .output()
        .map_err(BuildError::Io)?;
    if !output.status.success() {
        return Err(BuildError::ResourceCompiler(
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        ));
    }
    script::link_into_binaries(&object);
    Ok(true)
}

/// [`sdk::resource_compiler`], with `RUSTNATIVE_RC_EXE` as a rebuild
/// trigger: setting or changing it reruns the script.
fn resource_compiler() -> Option<PathBuf> {
    script::watch_env("RUSTNATIVE_RC_EXE");
    sdk::resource_compiler()
}

/// Reads `rustnative.toml` and writes the icon, manifest, and script into
/// `OUT_DIR`, ready to compile, watching every file read: the icon's
/// source, not the `.ico` written from it (L2-F11).
///
/// # Errors
///
/// [`BuildError::Manifest`], [`BuildError::Io`], or [`BuildError::Icon`].
fn prepare(script: &Script) -> Result<rc::Resources, BuildError> {
    script::watch(&script.project.join("rustnative.toml"));
    let resources = read_manifest(&script.project)?;
    if let (Some(icon), Some(source)) = (&resources.icon_file, &resources.icon_source) {
        let source = script.project.join(source);
        script::watch(&source);
        let bytes = script::read(&source)
            .map_err(|error| BuildError::Icon(icon::IconError::Unreadable(error)))?;
        let ico = icon::ico_from_bytes(&bytes).map_err(BuildError::Icon)?;
        script::write(&script.out.join(icon), &ico).map_err(BuildError::Io)?;
    }
    script::write(
        &script.out.join(&resources.manifest_file),
        rc::manifest_for(&resources).as_bytes(),
    )
    .map_err(BuildError::Io)?;
    script::write(
        &script.out.join(format!("{}.rc", resources.name)),
        rc::script(&resources).as_bytes(),
    )
    .map_err(BuildError::Io)?;
    Ok(resources)
}

/// Reads `rustnative.toml` into the resource description.
fn read_manifest(project: &Path) -> Result<rc::Resources, BuildError> {
    let path = project.join("rustnative.toml");
    let text =
        script::read_to_string(&path).map_err(|error| BuildError::Manifest(error.to_string()))?;
    let manifest: Manifest =
        toml::from_str(&text).map_err(|error| BuildError::Manifest(error.to_string()))?;
    let app = manifest.app;
    let version = manifest::Version::parse(&app.version).map_err(BuildError::Manifest)?;
    Ok(rc::Resources {
        display_name: app.display_name.clone().unwrap_or_else(|| app.name.clone()),
        company: app.publisher.clone().unwrap_or_else(|| app.name.clone()),
        description: app.description.clone().unwrap_or_else(|| app.name.clone()),
        icon_file: app.icon.as_ref().map(|_| format!("{}.ico", app.name)),
        icon_source: app.icon,
        manifest_file: format!("{}.manifest", app.name),
        version,
        name: app.name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rustnative-build-{name}-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("a scratch folder");
        directory
    }

    fn write_project(directory: &Path, icon: bool) {
        let icon_line = if icon { "icon = \"icon.png\"\n" } else { "" };
        std::fs::write(
            directory.join("rustnative.toml"),
            format!(
                "[app]\nname = \"demo\"\nid = \"com.example.demo\"\ndisplay-name = \"Demo\"\n\
                 version = \"2.3.4\"\npublisher = \"CN=Example\"\n{icon_line}"
            ),
        )
        .expect("write rustnative.toml");
        if icon {
            let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
            png.extend_from_slice(&13u32.to_be_bytes());
            png.extend_from_slice(b"IHDR");
            png.extend_from_slice(&64u32.to_be_bytes());
            png.extend_from_slice(&64u32.to_be_bytes());
            png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
            std::fs::write(directory.join("icon.png"), png).expect("write the icon");
        }
    }

    #[test]
    fn a_project_becomes_an_icon_a_manifest_and_a_script() {
        let project = scratch("prepare");
        let out = scratch("prepare-out");
        write_project(&project, true);
        let resources = prepare(&Script { project, out: out.clone() }).expect("prepared");
        assert_eq!(resources.display_name, "Demo");
        assert_eq!(resources.company, "CN=Example");

        let ico = std::fs::read(out.join("demo.ico")).expect("an icon was written");
        assert_eq!(&ico[..4], &[0, 0, 1, 0], "a real ICO header");
        let manifest = std::fs::read_to_string(out.join("demo.manifest")).expect("a manifest");
        assert!(manifest.contains("PerMonitorV2"));
        let script = std::fs::read_to_string(out.join("demo.rc")).expect("a script");
        assert!(script.contains("1 ICON \"demo.ico\""), "{script}");
        assert!(script.contains("FILEVERSION 2,3,4,0"), "{script}");
    }

    #[test]
    fn a_project_without_an_icon_still_gets_a_manifest_and_a_version() {
        let project = scratch("no-icon");
        let out = scratch("no-icon-out");
        write_project(&project, false);
        prepare(&Script { project, out: out.clone() }).expect("prepared");
        assert!(!out.join("demo.ico").exists());
        assert!(out.join("demo.manifest").is_file());
        assert!(std::fs::read_to_string(out.join("demo.rc")).unwrap().contains("VERSIONINFO"));
    }

    #[test]
    fn the_icon_source_is_watched_not_the_ico_written_from_it() {
        // L2-F11: `demo.ico` was watched, which never exists in the
        // package, so the script reran on every build and `icon.png`
        // changing rebuilt nothing.
        let project = scratch("watch");
        let out = scratch("watch-out");
        write_project(&project, true);
        let script = Script { project: project.clone(), out };
        let (prepared, trace) = script::trace::traced(|| prepare(&script));
        prepared.expect("prepared");
        assert!(trace.watched.contains(&project.join("icon.png")), "{trace:?}");
        assert!(trace.watched.iter().all(|path| path.exists()), "{trace:?}");
        assert!(trace.unwatched().is_empty(), "{trace:?}");
    }

    #[test]
    fn resources_follow_the_target_not_the_machine_building_it() {
        // L2-F10
        assert!(embeds_for(Some("windows"), Some("msvc")));
        assert!(!embeds_for(Some("android"), None), "no .res in an Android link");
        assert!(!embeds_for(Some("linux"), Some("gnu")));
        assert!(!embeds_for(Some("windows"), Some("gnu")), "GNU ld does not read a .res");
        assert!(!embeds_for(None, None), "outside a build script");
    }

    #[test]
    fn build_decisions_never_read_the_host_through_cfg() {
        // L2.18: `cfg!` in a build helper describes the machine running
        // the build script, not the target.
        let needle = concat!("cfg", "!(");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(&src).expect("src") {
            let path = entry.expect("entry").path();
            let text = std::fs::read_to_string(&path).expect("read");
            assert!(!text.contains(needle), "{} uses {needle}", path.display());
        }
    }

    #[test]
    fn choosing_another_resource_compiler_reruns_the_script() {
        let (_compiler, trace) = script::trace::traced(resource_compiler);
        assert!(trace.watched_env.contains("RUSTNATIVE_RC_EXE"), "{trace:?}");
        assert!(NO_RESOURCE_COMPILER.contains("touch build.rs"), "{NO_RESOURCE_COMPILER}");
    }

    /// What may reach the file system, the environment, or Cargo outside
    /// `script.rs`, and why.
    const BYPASSES_ALLOWED: &[(&str, &str)] = &[(
        "sdk.rs",
        "finding rc.exe inspects the machine, not the project; \
         `resource_compiler` watches RUSTNATIVE_RC_EXE",
    )];

    #[test]
    fn inputs_triggers_and_outputs_go_through_the_script_module() {
        // A read that bypasses `script` is not traced, so the trigger
        // coverage test cannot see it go unwatched.
        let needles = [
            concat!("std::", "fs"),
            concat!("read", "_dir"),
            concat!(".is_", "file()"),
            concat!(".is_", "dir()"),
            concat!("var", "_os"),
            concat!("env::", "var"),
            concat!("cargo", ":"),
        ];
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut bypasses = Vec::new();
        for entry in std::fs::read_dir(&src).expect("src") {
            let path = entry.expect("entry").path();
            let name = path.file_name().expect("name").to_string_lossy().into_owned();
            if ["script.rs", "determinism.rs"].contains(&name.as_str())
                || BYPASSES_ALLOWED.iter().any(|(file, _)| *file == name)
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read");
            // Tests may use the file system directly.
            let code = text.split(concat!("#[cfg(", "test)]\nmod tests {")).next().unwrap_or("");
            for (number, line) in code.lines().enumerate() {
                for needle in needles.iter().filter(|needle| line.contains(**needle)) {
                    bypasses.push(format!("{name}:{}: {needle}", number + 1));
                }
            }
        }
        assert!(bypasses.is_empty(), "outside script.rs:\n{}", bypasses.join("\n"));
    }

    #[test]
    fn a_version_windows_cannot_hold_stops_the_build() {
        // L2-F20: `1.70000.0` was embedded as `1.0.0.0`.
        let project = scratch("bad-version");
        write_project(&project, false);
        let text = std::fs::read_to_string(project.join("rustnative.toml")).expect("read");
        std::fs::write(project.join("rustnative.toml"), text.replace("2.3.4", "1.70000.0"))
            .expect("write");
        let error = read_manifest(&project).expect_err("refused");
        assert!(error.to_string().contains("70000"), "{error}");
    }

    #[test]
    fn a_missing_manifest_is_reported_rather_than_guessed() {
        let project = scratch("no-manifest");
        assert!(matches!(read_manifest(&project), Err(BuildError::Manifest(_))));
    }
}
