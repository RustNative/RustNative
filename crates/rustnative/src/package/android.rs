//! `rustnative build|run|package android`: the application's Rust library
//! for each ABI, the Gradle project around it (`rustnative_build::android`),
//! and the APK or application bundle Gradle makes of them (`PLAN.md`
//! Milestone 35).
//!
//! ```text
//! cargo rustc --lib --crate-type cdylib --target <abi's triple>   (per ABI, the NDK's clang linking)
//!   → target/rustnative/android/<app>/app/src/main/jniLibs/<abi>/lib<name>.so
//! rustnative_build::android::AndroidProject::files()               (manifest, Gradle scripts, theme)
//!   + the backend's Java host library                             (crates/rustnative-android/java)
//! gradle assembleDebug | assembleRelease | bundleRelease
//!   → target/rustnative/android/<app>.apk | .aab
//! ```
//!
//! An application is built as a library (`crate-type = ["lib"]` is enough:
//! the `cdylib` is asked of Cargo here, so desktop builds never link one).

use std::path::{Path, PathBuf};
use std::process::Command;

use rustnative_build::android::{
    AndroidAssetPack, AndroidProject, AndroidSigning, AndroidTile, AndroidWidget,
};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::toolchain::android::{AndroidToolchain, TARGETS, target_for_abi, target_installed};
use crate::toolchain::cargo;

/// How to build.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Optimized libraries, and the release build type.
    pub release: bool,
    /// The ABIs to build (`[android] abis`, or all four when empty).
    pub abis: Vec<String>,
    /// Carry the device suite's instrumentation (`tools/android-device-test.sh`).
    pub instrumentation: bool,
    /// Extra Cargo features for the application's library.
    pub features: Vec<String>,
    /// Extra environment for the application's Cargo build.
    pub cargo_env: &'static [(&'static str, &'static str)],
}

/// What `cargo metadata` says the build needs.
struct Metadata {
    target_directory: PathBuf,
    library: String,
    java: PathBuf,
}

fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let what = what.into();
    move |cause| Error::Io { what, cause }
}

fn usage(text: impl Into<String>) -> Error {
    Error::Usage(text.into())
}

/// The toolchain, or what is missing.
///
/// # Errors
///
/// [`Error::Usage`] naming each missing tool and where it is looked for.
pub fn toolchain() -> Result<AndroidToolchain> {
    toolchain_for(&[])
}

/// [`toolchain`], able to build for the Rust `targets`.
fn toolchain_for(targets: &[&str]) -> Result<AndroidToolchain> {
    let toolchain = AndroidToolchain::detect();
    let missing = toolchain.missing(targets, target_installed);
    if missing.is_empty() {
        Ok(toolchain)
    } else {
        Err(usage(format!(
            "cannot build for Android; missing: {}. `rustnative doctor` checks again",
            missing.join("; ")
        )))
    }
}

fn metadata(root: &Path, config: &Config) -> Result<Metadata> {
    let value = cargo::metadata(root, &[])?;
    let target_directory = cargo::target_directory(&value)?;
    let packages = value["packages"].as_array().cloned().unwrap_or_default();
    let package = cargo::own_package(&value, root)
        .ok_or_else(|| usage("this project's package is not in cargo metadata"))?;
    let library = package["targets"]
        .as_array()
        .and_then(|targets| targets.iter().find(|target| target["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "lib" || kind == "cdylib" || kind == "rlib"))))
        .and_then(|target| target["name"].as_str())
        .map(|name| name.replace('-', "_"))
        .ok_or_else(|| {
            usage(format!(
                "`{}` has no library target: an Android application is built as a library (add `src/lib.rs` exporting `main` with `rustnative_host::export_main!`)",
                config.app.name
            ))
        })?;
    let java = packages
        .iter()
        .find(|package| package["name"] == "rustnative-android")
        .and_then(|package| package["manifest_path"].as_str())
        .and_then(|path| Path::new(path).parent().map(|crate_dir| crate_dir.join("java")))
        .filter(|java| java.is_dir())
        .ok_or_else(|| usage("the application does not depend on rustnative-host, which brings rustnative-android, whose Java host library the package needs"))?;
    Ok(Metadata { target_directory, library, java })
}

/// The Gradle project's folder for `config`'s application.
#[must_use]
pub fn project_dir(target_directory: &Path, config: &Config) -> PathBuf {
    target_directory.join("rustnative").join("android").join(&config.app.name)
}

/// The variable that replaces the application id for one development build:
/// a device that confirms every new package's install (`HyperOS`) takes an
/// update of one it already trusts without asking.
const APPLICATION_ID_VARIABLE: &str = "RUSTNATIVE_ANDROID_APPLICATION_ID";

/// The id as written: `[android] application-id`, or `app.id`, unless
/// `override_with` (the value of [`APPLICATION_ID_VARIABLE`]) replaces it. A
/// release's id decides which application it updates, so the variable is
/// refused there rather than silently published or silently ignored.
fn chosen_id(config: &Config, release: bool, override_with: Option<String>) -> Result<String> {
    match override_with.filter(|id| !id.is_empty()) {
        Some(id) if release => Err(usage(format!(
            "{APPLICATION_ID_VARIABLE} is set (to {id}), and it is for development builds only: \
             unset it, or set `[android] application-id` in rustnative.toml"
        ))),
        Some(id) => Ok(id),
        None => Ok(config
            .android
            .as_ref()
            .and_then(|android| android.application_id.clone())
            .unwrap_or_else(|| config.app.id.clone())),
    }
}

/// The project description `config` gives. What it cannot express (too
/// many widgets, say) is refused when its files are written
/// (`AndroidProject::files`).
///
/// # Errors
///
/// As [`application_id`].
pub fn describe(config: &Config, library: &str, options: &Options) -> Result<AndroidProject> {
    let app = &config.app;
    let android = config.android.clone().unwrap_or_default();
    let id = chosen_id(config, options.release, std::env::var(APPLICATION_ID_VARIABLE).ok())?;
    let mut project = AndroidProject::new(&id, &app.display_name, &app.version, library);
    if let Some(min) = android.min_sdk {
        project.min_sdk = min.max(crate::toolchain::android::MIN_API);
    }
    if let Some(target) = android.target_sdk {
        project.target_sdk = target;
    }
    project.url_schemes.clone_from(&app.url_schemes);
    project.share_types.clone_from(&android.share_types);
    project.permissions.clone_from(&android.permissions);
    project.launcher.clone_from(&android.launcher);
    project.version_code = android.version_code;
    project.allow_backup = android.allow_backup;
    project.widgets = android
        .widgets
        .iter()
        .map(|widget| AndroidWidget { id: widget.id.clone(), label: widget.label.clone() })
        .collect();
    project.tiles = android
        .tiles
        .iter()
        .map(|tile| AndroidTile { id: tile.id.clone(), label: tile.label.clone() })
        .collect();
    project.asset_packs = android
        .asset_packs
        .iter()
        .map(|pack| AndroidAssetPack { name: pack.name.clone(), delivery: pack.delivery.clone() })
        .collect();
    project.signing = android.keystore.as_ref().map(|keystore| AndroidSigning {
        store: keystore.store.to_string_lossy().into_owned(),
        alias: keystore.alias.clone(),
        store_password_env: keystore.store_password_env.clone(),
        key_password_env: keystore.key_password_env.clone(),
    });
    project.instrumentation = options.instrumentation;
    project.icon = app.icon.is_some();
    Ok(project)
}

/// The ABIs a build has: `asked`, or `[android] abis`, or all four.
fn abis(config: &Config, asked: &[String]) -> Vec<String> {
    let declared = config.android.as_ref().map(|android| android.abis.as_slice());
    match (asked, declared) {
        ([], Some([]) | None) => TARGETS.iter().map(|(_, abi, _)| (*abi).to_owned()).collect(),
        ([], Some(abis)) | (abis, _) => abis.to_vec(),
    }
}

/// The Rust target of each ABI a build has, in the order of [`abis`].
///
/// # Errors
///
/// [`Error::Usage`] for an ABI that Android does not have.
pub fn targets(config: &Config, asked: &[String]) -> Result<Vec<&'static str>> {
    abis(config, asked)
        .iter()
        .map(|abi| {
            target_for_abi(abi).ok_or_else(|| {
                usage(format!("unknown ABI `{abi}` (arm64-v8a, armeabi-v7a, x86_64, or x86)"))
            })
        })
        .collect()
}

/// Builds the libraries and writes the Gradle project; returns its folder.
///
/// # Errors
///
/// A missing tool, a failed Cargo build, or a file that could not be
/// written.
pub fn prepare(root: &Path, config: &Config, options: &Options) -> Result<PathBuf> {
    let abis = abis(config, &options.abis);
    let targets = targets(config, &options.abis)?;
    let toolchain = toolchain_for(&targets)?;
    let metadata = metadata(root, config)?;
    let project_dir = project_dir(&metadata.target_directory, config);
    let main = project_dir.join("app").join("src").join("main");
    // Generated outputs are rebuilt from scratch, so nothing stale survives.
    for generated in [
        main.join("java"),
        main.join("jniLibs"),
        main.join("res"),
        // What Gradle packages: a build of another variant or ABI set
        // leaves its own file here, which must not pass for this one's.
        outputs(&project_dir),
    ] {
        crate::error::clear_directory(&generated)?;
    }
    for (abi, target) in abis.iter().zip(targets) {
        println!("build: {} for {abi} ({target})", config.app.display_name);
        let mut build = library_build(root, config, options, target);
        cargo::status(build.envs(toolchain.cargo_environment(target)))?;
        let library = metadata
            .target_directory
            .join(target)
            .join(if options.release { "release" } else { "debug" })
            .join(format!("lib{}.so", metadata.library));
        let destination = main.join("jniLibs").join(abi);
        std::fs::create_dir_all(&destination)
            .map_err(io(format!("create {}", destination.display())))?;
        crate::files::copy(&library, &destination.join(format!("lib{}.so", metadata.library)))?;
    }
    let mut project = describe(config, &metadata.library, options)?;
    // The NDK's version is its directory's name (`ndk/29.0.14206865`).
    project.ndk_version = toolchain
        .ndk
        .as_ref()
        .and_then(|ndk| ndk.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| name.chars().next().is_some_and(|first| first.is_ascii_digit()));
    if !options.release {
        // A debug build can be inspected (`run android --inspect`), whose
        // server listens on the device's loopback: a socket needs INTERNET.
        project.permissions.push("android.permission.INTERNET".to_owned());
    }
    for (path, contents) in project.files().map_err(Error::usage)? {
        let path = project_dir.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io(format!("create {}", parent.display())))?;
        }
        // Unchanged files keep their timestamps, so Gradle's own up-to-date
        // checks hold.
        if std::fs::read_to_string(&path).ok().as_deref() != Some(contents.as_str()) {
            crate::files::write(&path, contents)?;
        }
    }
    crate::files::copy_tree(&metadata.java, &main.join("java"))?;
    if options.instrumentation {
        // The device suite's classes: in no other build's dex (L6-F48).
        crate::files::copy_tree(&metadata.java.with_file_name("java-test"), &main.join("java"))?;
    }
    if let Some(sources) = config.android.as_ref().and_then(|android| android.java_sources.as_ref())
    {
        crate::files::copy_tree(sources, &main.join("java"))?;
    }
    if let Some(icon) = &config.app.icon {
        let destination = main.join("res").join("mipmap-xxxhdpi");
        std::fs::create_dir_all(&destination)
            .map_err(io(format!("create {}", destination.display())))?;
        crate::files::copy(icon, &destination.join("ic_launcher.png"))?;
    }
    if let Some(android) = &config.android {
        for pack in &android.asset_packs {
            let destination = project_dir.join(&pack.name).join("src").join("main").join("assets");
            crate::files::copy_tree(&pack.path, &destination)?;
        }
    }
    if let Some(sdk) = &toolchain.sdk {
        let escaped = sdk.to_string_lossy().replace('\\', "/").replace(':', "\\:");
        crate::files::write(&project_dir.join("local.properties"), format!("sdk.dir={escaped}\n"))?;
    }
    Ok(project_dir)
}

/// The build of the application's library for the Rust `target`, without the
/// passwords of the keystore: [`gradle`] signs, and has them.
fn library_build(root: &Path, config: &Config, options: &Options, target: &str) -> Command {
    let mut build = cargo::command();
    build
        .args(["rustc", "--lib", "--crate-type", "cdylib", "--target", target, "--manifest-path"])
        .arg(root.join("Cargo.toml"));
    if options.release {
        build.arg("--release");
    }
    if !options.features.is_empty() {
        build.args(["--features", &options.features.join(",")]);
    }
    build.envs(options.cargo_env.iter().copied());
    let keystore = config.android.as_ref().and_then(|android| android.keystore.as_ref());
    let passwords = keystore.map(|it| [&it.store_password_env, &it.key_password_env]);
    cargo::without(&mut build, passwords.into_iter().flatten());
    build
}

/// Runs Gradle `tasks` in `project_dir`.
///
/// # Errors
///
/// Gradle could not run, or a task failed.
pub fn gradle(toolchain: &AndroidToolchain, project_dir: &Path, tasks: &[&str]) -> Result<()> {
    let gradle = toolchain.gradle.as_ref().ok_or_else(|| usage("Gradle was not found"))?;
    let mut command = Command::new(gradle);
    command.current_dir(project_dir).args(["--console=plain", "--warning-mode=none"]).args(tasks);
    if let Some(java) = &toolchain.java_home {
        command.env("JAVA_HOME", java);
    }
    println!("gradle: {}", tasks.join(" "));
    // Not `command.status()`: its daemon would hold our output for hours.
    let status = crate::output::status(&mut command, project_dir)
        .map_err(io(format!("run {}", gradle.display())))?;
    if status.success() { Ok(()) } else { Err(usage(format!("gradle {} failed", tasks.join(" ")))) }
}

/// Builds the APK; returns it.
///
/// # Errors
///
/// As [`prepare`] and [`gradle`].
pub fn build(root: &Path, config: &Config, options: &Options) -> Result<PathBuf> {
    let toolchain = toolchain()?;
    let project_dir = prepare(root, config, options)?;
    let (task, folder) =
        if options.release { ("assembleRelease", "release") } else { ("assembleDebug", "debug") };
    gradle(&toolchain, &project_dir, &[task])?;
    built_package(&outputs(&project_dir).join("apk").join(folder), "apk")
}

/// Where Gradle leaves its packages.
fn outputs(project_dir: &Path) -> PathBuf {
    project_dir.join("app").join("build").join("outputs")
}

/// The one package with `extension` that Gradle made in `folder`, which
/// [`prepare`] emptied first. More than one means something else writes
/// there, and which was built just now cannot be told.
fn built_package(folder: &Path, extension: &str) -> Result<PathBuf> {
    let mut found = crate::files::with_extension(folder, extension)?;
    match (found.pop(), found.len()) {
        (Some(only), 0) => Ok(only),
        (None, _) => {
            Err(Error::Failed(format!("Gradle made no .{extension} in {}", folder.display())))
        }
        (Some(_), others) => Err(Error::Failed(format!(
            "{} holds {} .{extension} files; one was expected",
            folder.display(),
            others + 1
        ))),
    }
}

/// Packages the application: a release APK, an application bundle, or both.
///
/// # Errors
///
/// As [`build`].
pub fn package(root: &Path, config: &Config, apk: bool, aab: bool) -> Result<Vec<PathBuf>> {
    let toolchain = toolchain()?;
    let options = Options { release: true, ..Options::default() };
    let project_dir = prepare(root, config, &options)?;
    let mut tasks = Vec::new();
    if apk {
        tasks.push("assembleRelease");
    }
    if aab {
        tasks.push("bundleRelease");
    }
    gradle(&toolchain, &project_dir, &tasks)?;
    let out_dir = root.join("target").join("rustnative").join("android");
    std::fs::create_dir_all(&out_dir).map_err(io(format!("create {}", out_dir.display())))?;
    let mut produced = Vec::new();
    let outputs = outputs(&project_dir);
    for (wanted, folder, extension) in [
        (apk, outputs.join("apk").join("release"), "apk"),
        (aab, outputs.join("bundle").join("release"), "aab"),
    ] {
        if !wanted {
            continue;
        }
        let made = built_package(&folder, extension)?;
        let unsigned =
            made.file_name().is_some_and(|name| name.to_string_lossy().contains("unsigned"));
        let name = format!(
            "{}-{}{}.{extension}",
            config.app.name,
            config.app.version,
            if unsigned { "-unsigned" } else { "" }
        );
        let destination = out_dir.join(name);
        crate::files::copy(&made, &destination)?;
        if unsigned {
            println!(
                "package: {} is unsigned: declare [android.keystore] in rustnative.toml to sign releases",
                destination.display()
            );
        }
        produced.push(destination);
    }
    Ok(produced)
}

/// The application id `config` gives.
///
/// # Errors
///
/// [`Error::Usage`] if `RUSTNATIVE_ANDROID_APPLICATION_ID` is set for a
/// `release`.
pub fn application_id(config: &Config, release: bool) -> Result<String> {
    let id = chosen_id(config, release, std::env::var(APPLICATION_ID_VARIABLE).ok())?;
    Ok(rustnative_build::android::application_id_from(&id))
}

/// Runs `adb` with `arguments`, returning its output.
///
/// # Errors
///
/// `adb` was not found or failed.
pub fn adb(toolchain: &AndroidToolchain, arguments: &[&str]) -> Result<String> {
    let adb = toolchain
        .adb
        .as_ref()
        .ok_or_else(|| usage("adb was not found (the SDK's platform-tools)"))?;
    let output = Command::new(adb).args(arguments).output().map_err(io("run adb"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(text)
    } else {
        Err(usage(format!("adb {} failed: {}", arguments.join(" "), text.trim())))
    }
}

/// Builds, installs, and launches the application on the attached device
/// (`ANDROID_SERIAL` picks one when several are attached).
///
/// # Errors
///
/// As [`build`], and a failed install or launch.
pub fn run(root: &Path, config: &Config, release: bool, inspect: bool) -> Result<()> {
    let toolchain = toolchain()?;
    // Only the device's own ABI: a debug library per ABI is large, and the
    // device runs one.
    let abis = adb(&toolchain, &["shell", "getprop", "ro.product.cpu.abi"])
        .map(|abi| abi.trim().to_owned())
        .ok()
        .filter(|abi| crate::toolchain::android::target_for_abi(abi).is_some())
        .into_iter()
        .collect();
    let apk = build(root, config, &Options { release, abis, ..Options::default() })?;
    install(&toolchain, &apk)?;
    let component =
        format!("{}/dev.rustnative.android.RnActivity", application_id(config, release)?);
    let mut start = vec!["shell", "am", "start", "-W", "-n", component.as_str()];
    if inspect {
        // `RnIntents.inspect`: the inspection server starts with the
        // application (`rustnative inspect --android` reaches it).
        start.extend(["--es", "dev.rustnative.inspect", "1"]);
    }
    let output = adb(&toolchain, &start)?;
    print!("{output}");
    Ok(())
}

/// Installs `apk` on the attached device.
///
/// # Errors
///
/// `adb install` failed (on some devices, the person must confirm an
/// install over USB on the device itself).
pub fn install(toolchain: &AndroidToolchain, apk: &Path) -> Result<()> {
    println!("install: {}", apk.display());
    let apk = apk.to_string_lossy().into_owned();
    adb(toolchain, &["install", "-r", "-t", &apk]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    // L10-F8: the variable decided a release's identity without a word.
    #[test]
    fn a_release_is_never_given_another_id_by_the_environment() {
        let mut config = Config::template("notes");
        let other = || Some("dev.trusted.id".to_owned());
        assert_eq!(chosen_id(&config, false, other()).unwrap(), "dev.trusted.id");
        let refused = chosen_id(&config, true, other()).unwrap_err().to_string();
        assert!(refused.contains(APPLICATION_ID_VARIABLE), "{refused}");
        assert_eq!(chosen_id(&config, true, Some(String::new())).unwrap(), config.app.id);
        config.android = Some(crate::config::Android {
            application_id: Some("com.example.own".to_owned()),
            ..crate::config::Android::default()
        });
        assert_eq!(chosen_id(&config, true, None).unwrap(), "com.example.own");
    }

    // Review of the mend of packaging, 20: the passwords of the key an
    // application is published with were there for every dependency's build
    // script.
    #[test]
    fn the_library_is_built_without_the_keystores_passwords() {
        let mut config = Config::template("notes");
        let options = Options { cargo_env: &[("RUSTNATIVE_TEST", "1")], ..Options::default() };
        let changed = |config: &Config| -> Vec<_> {
            let build = library_build(Path::new("notes"), config, &options, "x86_64-linux-android");
            assert!(build.get_args().any(|argument| argument == "x86_64-linux-android"));
            build.get_envs().map(|(name, value)| (name.to_owned(), value.is_some())).collect()
        };
        assert_eq!(changed(&config), [("RUSTNATIVE_TEST".into(), true)]);
        config.android = Some(crate::config::Android {
            keystore: Some(crate::config::AndroidKeystore {
                store: "release.jks".into(),
                alias: "release".to_owned(),
                store_password_env: "NOTES_STORE_PASSWORD".to_owned(),
                key_password_env: "NOTES_KEY_PASSWORD".to_owned(),
            }),
            ..crate::config::Android::default()
        });
        assert_eq!(
            changed(&config),
            [
                ("NOTES_KEY_PASSWORD".into(), false),
                ("NOTES_STORE_PASSWORD".into(), false),
                ("RUSTNATIVE_TEST".into(), true),
            ]
        );
    }

    // L10-F16 (4): the first file found could be an earlier build's.
    #[test]
    fn a_package_is_taken_only_when_it_is_the_one_there_is() {
        let folder = std::env::temp_dir().join(format!("rn-apk-{}", std::process::id()));
        crate::error::clear_directory(&folder).unwrap();
        assert!(built_package(&folder, "apk").is_err(), "Gradle made nothing");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("output-metadata.json"), b"{}").unwrap();
        std::fs::write(folder.join("app-release.apk"), b"new").unwrap();
        assert_eq!(built_package(&folder, "apk").unwrap(), folder.join("app-release.apk"));
        std::fs::write(folder.join("app-release-unsigned.apk"), b"stale").unwrap();
        let error = built_package(&folder, "apk").unwrap_err().to_string();
        assert!(error.contains("2 .apk files"), "{error}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
