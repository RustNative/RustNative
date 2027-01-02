//! macOS packages (Milestone 33): what a person puts into their
//! Applications folder.
//!
//! - an **application bundle** (`<Name>.app`): the executable for Apple's and
//!   for Intel's processors in one file, `Info.plist` from `rustnative.toml`,
//!   the icon, and a signature over all of it;
//! - a **disk image** (`.dmg`) with the bundle and a link to Applications;
//! - an **installer package** (`.pkg`), which is also what the Mac App Store
//!   takes;
//! - a **zip** of the bundle, which an update is delivered as.
//!
//! Without `--sign` the signature names nobody (`codesign --sign -`): the
//! bundle runs on the machine that made it, and elsewhere only past a warning.
//! With `--sign "Developer ID Application: …"` and `--notarize <profile>` the
//! bundle is signed for the hardened runtime, sent to Apple to be notarized,
//! and the ticket stapled to everything that is produced.
//!
//! [`develop`] makes the bundle that `rustnative run macos` and `rustnative
//! dev macos` start: the system gives notifications, the questions of a
//! permission, the icon and the name only to a program in a bundle.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use super::{Format, escape_xml};
use crate::config::{Config, Macos};
use crate::error::{Error, Result};
use crate::toolchain::{self, cargo};

/// What each permission needs: its name in `[macos.usage]`, the key of its
/// reason in `Info.plist`, and the entitlement without which the hardened
/// runtime and the sandbox refuse it.
const PERMISSIONS: [(&str, &str, &str); 6] = [
    ("camera", "NSCameraUsageDescription", "com.apple.security.device.camera"),
    ("microphone", "NSMicrophoneUsageDescription", "com.apple.security.device.audio-input"),
    (
        "location",
        "NSLocationWhenInUseUsageDescription",
        "com.apple.security.personal-information.location",
    ),
    (
        "contacts",
        "NSContactsUsageDescription",
        "com.apple.security.personal-information.addressbook",
    ),
    (
        "photos",
        "NSPhotoLibraryUsageDescription",
        "com.apple.security.personal-information.photos-library",
    ),
    ("bluetooth", "NSBluetoothAlwaysUsageDescription", "com.apple.security.device.bluetooth"),
];

/// The permissions that `[macos.usage]` can give a reason for.
pub(crate) fn permissions() -> impl Iterator<Item = &'static str> {
    PERMISSIONS.iter().map(|(name, _, _)| *name)
}

/// The processors an application is built for, as Rust names them.
pub(crate) const ARCHITECTURES: [&str; 2] = ["aarch64", "x86_64"];

/// The oldest system the backend runs on.
pub(crate) const OLDEST_SYSTEM: (u32, u32) = (14, 0);

/// Who signs, and whether Apple is asked to notarize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signing {
    /// The identity in the keychain (`Developer ID Application: …`).
    pub identity: String,
    /// The keychain profile that `xcrun notarytool store-credentials` made.
    pub notarize: Option<String>,
}

const DEVELOPER_ID: &str = "Developer ID Application";

impl Signing {
    /// The identity that signs an installer package: the same holder's, of
    /// the kind that goes with the application's.
    fn installer(&self) -> Option<String> {
        [
            (DEVELOPER_ID, "Developer ID Installer"),
            ("Apple Distribution", "3rd Party Mac Developer Installer"),
            ("3rd Party Mac Developer Application", "3rd Party Mac Developer Installer"),
        ]
        .into_iter()
        .find_map(|(application, installer)| {
            self.identity.strip_prefix(application).map(|holder| format!("{installer}{holder}"))
        })
    }

    /// Looks for the identity in the keychain: before the build, so what is
    /// missing is not found after a long compile.
    ///
    /// # Errors
    ///
    /// [`Error::Usage`] if it is not there, or `--notarize` goes with an
    /// identity that Apple does not notarize for.
    fn check(&self) -> Result<()> {
        if self.notarize.is_some() && !self.identity.starts_with(DEVELOPER_ID) {
            return Err(Error::Usage(format!(
                "Apple notarizes what a `{DEVELOPER_ID}: …` identity signed, and --sign names `{}`",
                self.identity
            )));
        }
        let mut security = Command::new("security");
        security.args(["find-identity", "-v", "-p", "codesigning"]);
        if said("security", &mut security)?.contains(&self.identity) {
            return Ok(());
        }
        Err(Error::Usage(format!(
            "the keychain has no valid identity `{}` to sign with: `security find-identity -v -p \
             codesigning` lists what it has",
            self.identity
        )))
    }
}

/// How to get the tools that are not a part of the system.
const TOOLS: &str = "install Xcode's command line tools: `xcode-select --install`";

/// Runs `command`, which runs `tool`, and returns what it printed. What it
/// prints of its work is shown if it fails.
fn said(tool: &'static str, command: &mut Command) -> Result<String> {
    let output =
        command.output().map_err(|cause| toolchain::start_error(tool, TOOLS, command, cause))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(text);
    }
    eprint!("{text}{}", String::from_utf8_lossy(&output.stderr));
    Err(Error::ToolFailed { tool, code: output.status.code() })
}

fn quietly(tool: &'static str, command: &mut Command) -> Result<()> {
    said(tool, command).map(|_| ())
}

fn io(what: String) -> impl FnOnce(std::io::Error) -> Error {
    move |cause| Error::Io { what, cause }
}

/// The bundle's identifier: `[macos] bundle-id`, or `app.id`, whose `_` no
/// identifier of Apple's may hold, with a `-` for each.
#[must_use]
pub fn bundle_identifier(config: &Config) -> String {
    let own = config.macos.as_ref().and_then(|macos| macos.bundle_id.clone());
    own.unwrap_or_else(|| config.app.id.replace('_', "-"))
}

/// The name of the bundle's folder, without what a path cannot hold.
///
/// An accent is a character of its own in it, as in every name that Finder
/// gives: of a bundle named otherwise `productbuild` makes a package with
/// nothing in it, and ends well.
fn folder_name(config: &Config) -> Result<String> {
    let name = config.app.display_name.trim().replace(['/', ':'], "-");
    let name = format!("{}.app", name.trim_start_matches('.'));
    if name.is_ascii() {
        return Ok(name);
    }
    let mut iconv = Command::new("iconv");
    iconv.args(["-f", "UTF-8", "-t", "UTF-8-MAC"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child =
        iconv.spawn().map_err(|cause| toolchain::start_error("iconv", TOOLS, &iconv, cause))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(name.as_bytes()).map_err(io("name the bundle".to_owned()))?;
    }
    let output = child.wait_with_output().map_err(io("name the bundle".to_owned()))?;
    if !output.status.success() {
        return Err(Error::ToolFailed { tool: "iconv", code: output.status.code() });
    }
    String::from_utf8(output.stdout)
        .map_err(|cause| Error::Failed(format!("the name of the bundle: {cause}")))
}

/// `value` in a property list's own elements.
fn plist_value(out: &mut String, value: &Value, depth: usize) {
    let indent = "\t".repeat(depth);
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = match value {
        Value::Bool(true) => writeln!(out, "{indent}<true/>"),
        Value::Bool(false) => writeln!(out, "{indent}<false/>"),
        Value::Number(number) if number.is_f64() => {
            writeln!(out, "{indent}<real>{number}</real>")
        }
        Value::Number(number) => writeln!(out, "{indent}<integer>{number}</integer>"),
        Value::String(text) => writeln!(out, "{indent}<string>{}</string>", escape_xml(text)),
        Value::Array(values) => {
            out.extend([indent.as_str(), "<array>\n"]);
            for value in values {
                plist_value(out, value, depth + 1);
            }
            writeln!(out, "{indent}</array>")
        }
        Value::Object(fields) => {
            out.extend([indent.as_str(), "<dict>\n"]);
            for (key, value) in fields {
                out.extend([indent.as_str(), "\t<key>", &escape_xml(key), "</key>\n"]);
                plist_value(out, value, depth + 1);
            }
            writeln!(out, "{indent}</dict>")
        }
        // TOML has no such value.
        Value::Null => Ok(()),
    };
}

/// A property list of `fields`.
fn plist(fields: BTreeMap<String, Value>) -> String {
    let mut out = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n".to_owned();
    plist_value(&mut out, &Value::Object(fields.into_iter().collect()), 0);
    out.push_str("</plist>\n");
    out
}

/// `Info.plist`: what the system knows of the application before it runs.
/// `[macos.info-plist]` adds to it, and has the last word. `languages` are
/// those the application has messages in.
#[must_use]
pub fn info_plist(config: &Config, languages: &[String], has_icon: bool) -> String {
    let (app, default) = (&config.app, Macos::default());
    let macos = config.macos.as_ref().unwrap_or(&default);
    let identifier = bundle_identifier(config);
    let (major, minor) = OLDEST_SYSTEM;
    let oldest = macos.minimum_system.clone().unwrap_or_else(|| format!("{major}.{minor}"));
    let mut fields: BTreeMap<String, Value> = [
        ("CFBundleDevelopmentRegion", config.i18n.source.as_str().into()),
        ("CFBundleDisplayName", app.display_name.as_str().into()),
        ("CFBundleExecutable", app.name.as_str().into()),
        ("CFBundleIdentifier", identifier.as_str().into()),
        ("CFBundleInfoDictionaryVersion", "6.0".into()),
        ("CFBundleName", app.display_name.as_str().into()),
        ("CFBundlePackageType", "APPL".into()),
        ("CFBundleShortVersionString", app.version.as_str().into()),
        ("CFBundleSupportedPlatforms", vec!["MacOSX"].into()),
        ("CFBundleVersion", app.version.as_str().into()),
        ("LSMinimumSystemVersion", oldest.into()),
        ("NSHighResolutionCapable", true.into()),
        ("NSPrincipalClass", "NSApplication".into()),
    ]
    .map(|(key, value): (&str, Value)| (key.to_owned(), value))
    .into();
    let mut add = |key: &str, value: Value| fields.insert(key.to_owned(), value);
    if has_icon {
        add("CFBundleIconFile", ICON.into());
    }
    if !languages.is_empty() {
        add("CFBundleLocalizations", languages.to_vec().into());
    }
    if let Some(category) = &macos.category {
        add("LSApplicationCategoryType", category.as_str().into());
    }
    if !app.url_schemes.is_empty() {
        let schemes = serde_json::json!([{
            "CFBundleTypeRole": "Viewer",
            "CFBundleURLName": identifier,
            "CFBundleURLSchemes": app.url_schemes,
        }]);
        add("CFBundleURLTypes", schemes);
    }
    for (name, key, _) in PERMISSIONS {
        if let Some(reason) = macos.usage.get(name) {
            add(key, reason.as_str().into());
        }
    }
    fields.extend(macos.info_plist.clone());
    plist(fields)
}

/// What a bundle is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Other people's machines.
    Ship,
    /// `rustnative run`: as it is shipped, and a debugger may look into it.
    Run,
    /// `rustnative dev`: likewise, and outside the sandbox, which would keep
    /// the loop and the application apart.
    Develop,
}

/// What the application asks the system to allow it.
#[must_use]
pub fn entitlements(config: &Config, purpose: Purpose) -> String {
    let default = Macos::default();
    let macos = config.macos.as_ref().unwrap_or(&default);
    let mut fields = BTreeMap::new();
    if macos.sandbox && purpose != Purpose::Develop {
        fields.insert("com.apple.security.app-sandbox".to_owned(), true.into());
    }
    if purpose != Purpose::Ship {
        fields.insert("com.apple.security.get-task-allow".to_owned(), true.into());
    }
    for (name, _, entitlement) in PERMISSIONS {
        if macos.usage.contains_key(name) {
            fields.insert(entitlement.to_owned(), true.into());
        }
    }
    fields.extend(macos.entitlements.clone());
    plist(fields)
}

/// The icon's name in the bundle.
const ICON: &str = "AppIcon.icns";

/// The sizes an icon of macOS has, in points; each once more at twice as many
/// pixels.
const ICON_SIZES: [u32; 5] = [16, 32, 128, 256, 512];

/// Writes the icon at `icon` to `to` in Apple's format: itself if it is one,
/// and otherwise each size that the picture is large enough for.
fn write_icon(icon: &Path, to: &Path) -> Result<()> {
    if icon.extension().is_some_and(|extension| extension == "icns") {
        return crate::files::copy(icon, to);
    }
    let sides = said(
        "sips",
        Command::new("sips").args(["-g", "pixelWidth", "-g", "pixelHeight"]).arg(icon),
    )?;
    let sides: Vec<u32> = sides
        .lines()
        .filter_map(|line| line.trim().strip_prefix("pixel")?.split_once(": ")?.1.parse().ok())
        .collect();
    let &[width, height] = sides.as_slice() else {
        return Err(Error::Usage(format!(
            "app.icon {} is not a picture that macOS reads",
            icon.display()
        )));
    };
    if width != height || width < ICON_SIZES[0] {
        return Err(Error::Usage(format!(
            "app.icon {} is {width} by {height} pixels: an icon is a square of at least 16",
            icon.display()
        )));
    }
    let set = to.with_extension("iconset");
    crate::error::clear_directory(&set)?;
    std::fs::create_dir_all(&set).map_err(io(format!("create {}", set.display())))?;
    for points in ICON_SIZES {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let pixels = points * scale;
            if pixels > width {
                continue;
            }
            let side = pixels.to_string();
            quietly(
                "sips",
                Command::new("sips")
                    .args(["-s", "format", "png", "-z", &side, &side])
                    .arg(icon)
                    .arg("--out")
                    .arg(set.join(format!("icon_{points}x{points}{suffix}.png"))),
            )?;
        }
    }
    quietly("iconutil", Command::new("iconutil").args(["-c", "icns", "-o"]).arg(to).arg(&set))?;
    crate::error::clear_directory(&set)
}

/// The languages the project in `root` has messages in.
fn languages(root: &Path) -> Result<Vec<String>> {
    let files = crate::files::with_extension(&root.join("locales"), "ftl")?;
    let names = files.iter().filter_map(|path| path.file_stem()?.to_str().map(str::to_owned));
    Ok(names.collect())
}

/// Lays out the bundle `bundle` of the project in `root`, around the
/// executable at `executable`. It is not signed yet.
///
/// # Errors
///
/// A file that cannot be read or written, or an icon that is none.
pub fn lay_out(bundle: &Path, root: &Path, executable: &Path, config: &Config) -> Result<()> {
    crate::error::clear_directory(bundle)?;
    let contents = bundle.join("Contents");
    for folder in ["MacOS", "Resources"] {
        let folder = contents.join(folder);
        std::fs::create_dir_all(&folder).map_err(io(format!("create {}", folder.display())))?;
    }
    crate::files::copy(executable, &contents.join("MacOS").join(&config.app.name))?;
    if let Some(icon) = &config.app.icon {
        write_icon(icon, &contents.join("Resources").join(ICON))?;
    }
    let info = info_plist(config, &languages(root)?, config.app.icon.is_some());
    crate::files::write(&contents.join("Info.plist"), info)?;
    crate::files::write(&contents.join("PkgInfo"), "APPL????")
}

/// Signs `bundle`: as `signing` says, or as nobody.
fn sign(bundle: &Path, config: &Config, purpose: Purpose, signing: Option<&Signing>) -> Result<()> {
    let allowed = bundle.with_extension("entitlements");
    crate::files::write(&allowed, entitlements(config, purpose))?;
    let mut codesign = Command::new("codesign");
    codesign.args(["--force", "--sign", signing.map_or("-", |signing| &signing.identity)]);
    if signing.is_some() {
        // The signature outlasts the certificate, and notarizing asks for it.
        codesign.arg("--timestamp");
    }
    if purpose == Purpose::Ship {
        codesign.args(["--options", "runtime"]);
    }
    let signed = quietly("codesign", codesign.arg("--entitlements").arg(&allowed).arg(bundle));
    std::fs::remove_file(&allowed).map_err(io(format!("remove {}", allowed.display())))?;
    signed
}

/// Makes the bundle that `rustnative run` and `rustnative dev` start, in
/// `folder`, and returns the executable in it. Started from there, the
/// program is the bundle's, and its output still comes to this terminal.
///
/// # Errors
///
/// As [`lay_out`], or a failure to sign.
pub fn develop(
    folder: &Path,
    root: &Path,
    executable: &Path,
    config: &Config,
    purpose: Purpose,
) -> Result<PathBuf> {
    let bundle = folder.join(folder_name(config)?);
    lay_out(&bundle, root, executable, config)?;
    sign(&bundle, config, purpose, None)?;
    Ok(bundle.join("Contents").join("MacOS").join(&config.app.name))
}

/// Builds the project in `root` and runs it from its bundle.
///
/// # Errors
///
/// The build's error, as [`develop`], or [`Error::ToolFailed`] if the
/// application ends badly.
pub fn run(root: &Path, config: &Config, release: bool) -> Result<()> {
    let mut arguments = vec!["build".to_owned()];
    if release {
        arguments.push("--release".to_owned());
    }
    crate::diagnostics::run_cargo(root, &arguments, &[])?;
    let folder = cargo::target_dir(root)?.join(if release { "release" } else { "debug" });
    let built = folder.join(&config.app.name);
    let executable = develop(&folder.join("rustnative-run"), root, &built, config, Purpose::Run)?;
    toolchain::checked("the application", "", &mut Command::new(executable))
}

/// Builds the executable for every processor the application is for, and
/// puts them into one file in `folder`.
fn build(folder: &Path, root: &Path, config: &Config) -> Result<PathBuf> {
    let default = Macos::default();
    let macos = config.macos.as_ref().unwrap_or(&default);
    let targets: Vec<String> = ARCHITECTURES
        .iter()
        .filter(|it| macos.architectures.is_empty() || macos.architectures.iter().any(|a| a == *it))
        .map(|architecture| format!("{architecture}-apple-darwin"))
        .collect();
    if let Some(missing) =
        targets.iter().find(|target| !toolchain::android::target_installed(target))
    {
        return Err(Error::ToolMissing {
            tool: "a Rust target",
            hint: format!(
                "the application is for Apple's and for Intel's processors: `rustup target add \
                 {missing}`, or name one alone in `[macos] architectures`"
            ),
            cause: None,
        });
    }
    let (major, minor) = OLDEST_SYSTEM;
    let oldest = macos.minimum_system.clone().unwrap_or_else(|| format!("{major}.{minor}"));
    let mut command = cargo::command();
    command.current_dir(root).args(["build", "--release"]);
    command.env("MACOSX_DEPLOYMENT_TARGET", oldest);
    for target in &targets {
        command.args(["--target", target]);
    }
    cargo::status(&mut command)?;
    let output = cargo::target_dir(root)?;
    let built: Vec<PathBuf> = targets
        .iter()
        .map(|target| output.join(target).join("release").join(&config.app.name))
        .collect();
    let whole = folder.join(&config.app.name);
    quietly("lipo", Command::new("lipo").arg("-create").args(&built).arg("-output").arg(&whole))?;
    Ok(whole)
}

/// Has Apple notarize `file`, and waits for the answer.
fn notarize(file: &Path, profile: &str) -> Result<()> {
    println!("notarize: {} is with Apple, which takes some minutes", file.display());
    let mut submit = Command::new("xcrun");
    submit.args(["notarytool", "submit", "--wait", "--output-format", "json"]);
    submit.args(["--keychain-profile", profile]).arg(file);
    let answer = said("notarytool", &mut submit)?;
    refused(&answer, profile).map_or(Ok(()), |why| Err(Error::Failed(why)))
}

/// Why Apple did not notarize, if `answer` of `notarytool` says so: it ends
/// well for a refusal too.
fn refused(answer: &str, profile: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    let status = answer["status"].as_str().unwrap_or("unknown");
    let id = answer["id"].as_str().unwrap_or("<id>");
    (status != "Accepted").then(|| {
        format!(
            "Apple did not notarize it ({status}): `xcrun notarytool log {id} --keychain-profile \
             {profile}` says why"
        )
    })
}

/// Puts the ticket of what was notarized onto `file`, so that a machine
/// without a network can read it.
fn staple(file: &Path) -> Result<()> {
    quietly("stapler", Command::new("xcrun").args(["stapler", "staple"]).arg(file))
}

/// The bundle in a zip that keeps what is executable.
fn zip(bundle: &Path, to: &Path) -> Result<()> {
    crate::files::produce(to, |partial| {
        quietly(
            "ditto",
            Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(bundle).arg(partial),
        )
    })
}

/// A disk image with the bundle and a link to the Applications folder, which
/// a person drags the one to the other in.
fn image(bundle: &Path, to: &Path, config: &Config, signing: Option<&Signing>) -> Result<()> {
    let folder = bundle.with_extension("dmg-layout");
    crate::error::clear_directory(&folder)?;
    let name = bundle.file_name().unwrap_or_else(|| OsStr::new("Application.app"));
    std::fs::create_dir_all(&folder).map_err(io(format!("create {}", folder.display())))?;
    quietly("ditto", Command::new("ditto").arg(bundle).arg(folder.join(name)))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("/Applications", folder.join("Applications"))
        .map_err(io("link to Applications".to_owned()))?;
    crate::files::produce(to, |partial| {
        let mut hdiutil = Command::new("hdiutil");
        hdiutil.args(["create", "-quiet", "-ov", "-fs", "HFS+", "-format", "UDZO", "-volname"]);
        quietly(
            "hdiutil",
            hdiutil.arg(&config.app.display_name).arg("-srcfolder").arg(&folder).arg(partial),
        )?;
        let Some(signing) = signing else { return Ok(()) };
        let mut codesign = Command::new("codesign");
        codesign.args(["--timestamp", "--sign", &signing.identity]).arg(partial);
        quietly("codesign", &mut codesign)
    })?;
    crate::error::clear_directory(&folder)
}

/// An installer package that puts the bundle into Applications.
fn installer(bundle: &Path, to: &Path, signing: Option<&Signing>) -> Result<()> {
    crate::files::produce(to, |partial| {
        let mut productbuild = Command::new("productbuild");
        productbuild.arg("--component").arg(bundle).arg("/Applications");
        if let Some(signing) = signing {
            let identity = signing.installer().ok_or_else(|| {
                Error::Usage(format!(
                    "no installer identity goes with `{}`: a .pkg is signed beside a `{DEVELOPER_ID}: \
                     …` or an `Apple Distribution: …` identity",
                    signing.identity
                ))
            })?;
            productbuild.args(["--timestamp", "--sign", &identity]);
        }
        quietly("productbuild", productbuild.arg(partial))
    })
}

/// Builds the project in `root` and packages it, returning what was
/// produced.
///
/// # Errors
///
/// The build's error, a tool that is missing or fails, an identity that the
/// keychain does not have, a refusal of Apple's, or anything that cannot be
/// written.
pub fn package(
    root: &Path,
    config: &Config,
    format: Format,
    signing: Option<&Signing>,
) -> Result<Vec<PathBuf>> {
    if let Some(signing) = signing {
        signing.check()?;
    }
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output).map_err(io("create target/package".to_owned()))?;
    let executable = build(&output, root, config)?;
    let bundle = output.join(folder_name(config)?);
    lay_out(&bundle, root, &executable, config)?;
    std::fs::remove_file(&executable).map_err(io(format!("remove {}", executable.display())))?;
    sign(&bundle, config, Purpose::Ship, signing)?;

    let named = |extension: &str| {
        output.join(format!("{}-{}.{extension}", config.app.name, config.app.version))
    };
    let profile = signing.and_then(|signing| signing.notarize.as_deref());
    if let Some(profile) = profile {
        // A bundle is a folder, and Apple takes files.
        let sent = named("notarize.zip");
        zip(&bundle, &sent)?;
        notarize(&sent, profile)?;
        std::fs::remove_file(&sent).map_err(io(format!("remove {}", sent.display())))?;
        staple(&bundle)?;
    }
    let wants = |one: Format| format == one || format == Format::All;
    let mut produced = vec![bundle.clone()];
    if wants(Format::Zip) {
        let path = named("zip");
        zip(&bundle, &path)?;
        produced.push(path);
    }
    for (kind, extension) in [(Format::Dmg, "dmg"), (Format::Pkg, "pkg")] {
        if !wants(kind) {
            continue;
        }
        let path = named(extension);
        if kind == Format::Dmg {
            image(&bundle, &path, config, signing)?;
        } else {
            installer(&bundle, &path, signing)?;
        }
        if let Some(profile) = profile {
            notarize(&path, profile)?;
            staple(&path)?;
        }
        produced.push(path);
    }
    Ok(produced)
}

/// A terminal application for Homebrew: an archive with the executable, and
/// the formula that installs it from `url`, the folder where the archive will
/// be found.
///
/// # Errors
///
/// As [`package`].
pub fn package_terminal(root: &Path, config: &Config, url: Option<&str>) -> Result<Vec<PathBuf>> {
    let app = &config.app;
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output).map_err(io("create target/package".to_owned()))?;
    let executable = build(&output, root, config)?;
    quietly(
        "codesign",
        Command::new("codesign").args(["--force", "--sign", "-"]).arg(&executable),
    )?;
    let data = std::fs::read(&executable)
        .map_err(io(format!("read the built executable {}", executable.display())))?;
    std::fs::remove_file(&executable).map_err(io(format!("remove {}", executable.display())))?;
    let file = super::linux::File { path: app.name.clone(), data, executable: true };
    let archive = super::linux::gzip_stored(&super::linux::tar(&[file], 0)?);
    let name = format!("{}-{}-macos.tar.gz", app.name, app.version);
    let path = output.join(&name);
    let mut produced = vec![path.clone()];
    if let Some(url) = url {
        let formula = output.join(format!("{}.rb", app.name));
        let address = format!("{}/{name}", url.trim_end_matches('/'));
        crate::files::write(
            &formula,
            self::formula(config, &address, &super::zip::hash_of(&archive)),
        )?;
        produced.push(formula);
    }
    crate::files::write(&path, archive)?;
    Ok(produced)
}

/// `text` in a string of Ruby's that reads nothing in it.
fn ruby(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The Homebrew formula of the application whose archive is at `address`. The
/// command is a script, as in a Linux package: the executable may hold a
/// desktop backend too, and is told to start in the terminal.
fn formula(config: &Config, address: &str, sha256: &str) -> String {
    let app = &config.app;
    // `rn-notes` is the class `RnNotes`.
    let class: String = app
        .name
        .split(['-', '_'])
        .filter_map(|part| {
            let mut characters = part.chars();
            characters
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + characters.as_str())
        })
        .collect();
    let description = app.description.as_deref().unwrap_or(&app.display_name);
    format!(
        "class {class} < Formula\n  desc {description}\n  homepage {homepage}\n  url {url}\n  sha256 {sha256}\n  version {version}\n\n  depends_on :macos\n\n  def install\n    libexec.install {name}\n    (bin/{name}).write <<~SH\n      #!/bin/sh\n      exec \"#{{libexec}}/{file}\" --tui \"$@\"\n    SH\n  end\nend\n",
        description = ruby(description),
        homepage = ruby(address.rsplit_once('/').map_or(address, |(folder, _)| folder)),
        url = ruby(address),
        sha256 = ruby(sha256),
        version = ruby(&app.version),
        name = ruby(&app.name),
        file = app.name,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apples_refusal_is_a_failure_although_its_tool_ends_well() {
        assert_eq!(refused(r#"{"id":"1-2","status":"Accepted"}"#, "me"), None);
        let why = refused(r#"{"id":"1-2","status":"Invalid"}"#, "me").unwrap();
        assert!(why.contains("Invalid") && why.contains("log 1-2 --keychain-profile me"), "{why}");
        assert!(refused("", "me").is_some(), "no answer is no ticket");
    }

    #[test]
    fn an_installer_is_signed_by_the_identity_of_its_kind() {
        let installer =
            |identity: &str| Signing { identity: identity.to_owned(), notarize: None }.installer();
        let of = |identity: &str| installer(identity).unwrap_or_default();
        assert_eq!(of("Developer ID Application: A (1)"), "Developer ID Installer: A (1)");
        assert_eq!(of("Apple Distribution: A (1)"), "3rd Party Mac Developer Installer: A (1)");
        assert_eq!(installer("Apple Development: A (1)"), None);
    }

    #[test]
    fn the_sandbox_and_a_debugger_go_by_what_the_bundle_is_for() {
        let mut config = Config::template("notes");
        config.macos = Some(Macos { sandbox: true, ..Macos::default() });
        let has = |purpose| {
            let text = entitlements(&config, purpose);
            (text.contains("app-sandbox"), text.contains("get-task-allow"))
        };
        assert_eq!(has(Purpose::Ship), (true, false));
        assert_eq!(has(Purpose::Run), (true, true));
        assert_eq!(has(Purpose::Develop), (false, true));
    }

    #[test]
    fn a_bundles_folder_is_one_folder() {
        let mut config = Config::template("notes");
        config.app.display_name = "../a:b".to_owned();
        assert_eq!(folder_name(&config).unwrap(), "-a-b.app");
    }
}
