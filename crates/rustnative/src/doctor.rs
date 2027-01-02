//! `rustnative doctor`: what this machine can build, and what it is missing.
//!
//! Every check reports what it actually found — a version, a path — rather
//! than a tick, so a failing build can be compared against what `doctor`
//! said. `--json` prints the same findings for a script to read.

use serde::Serialize;

use crate::platform::Platform;
use crate::toolchain::{self, RustToolchain, windows_sdk::WindowsToolchain};

/// One thing that was checked.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// What was checked ("rustc", "makeappx").
    pub name: String,
    /// Whether it is usable.
    pub ok: bool,
    /// Whether this machine needs it to build its own applications: a
    /// missing one makes `rustnative doctor` fail.
    pub required: bool,
    /// What was found: a version, a path, or why not.
    pub detail: String,
}

/// Whether one platform can be built here.
#[derive(Debug, Clone, Serialize)]
pub struct PlatformReadiness {
    /// The platform.
    pub platform: String,
    /// Whether `rustnative build <platform>` would work on this machine.
    pub ready: bool,
    /// Why, or why not.
    pub detail: String,
}

/// Everything `doctor` found.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// The toolchain checks.
    pub checks: Vec<Check>,
    /// Per-platform readiness.
    pub platforms: Vec<PlatformReadiness>,
}

impl Report {
    /// Runs every check.
    #[must_use]
    pub fn gather() -> Self {
        let rust = RustToolchain::detect();
        let windows = WindowsToolchain::detect();
        let checks = vec![
            Check {
                name: "rustc".to_owned(),
                ok: rust.meets_minimum,
                required: true,
                detail: match (&rust.version, rust.meets_minimum) {
                    (Some(version), true) => version.clone(),
                    (Some(version), false) => {
                        let (major, minor) = toolchain::MINIMUM_RUST;
                        format!("{version} is older than the required {major}.{minor}")
                    }
                    (None, _) => "not found — install Rust from https://rustup.rs".to_owned(),
                },
            },
            Check {
                name: "cargo".to_owned(),
                ok: toolchain::is_available("cargo"),
                required: true,
                detail: "the build `rustnative` drives".to_owned(),
            },
            Check {
                name: "git".to_owned(),
                ok: toolchain::is_available("git"),
                required: false,
                detail: "optional: only needed to publish or fetch git dependencies".to_owned(),
            },
        ];
        // Windows' own tools exist, and are needed, on Windows alone.
        let windows_checks = [
            Check {
                name: "visual studio (c++ build tools)".to_owned(),
                ok: windows.visual_studio.is_some(),
                required: true,
                detail: windows.visual_studio.as_ref().map_or_else(
                    || {
                        "not found — install the \"Desktop development with C++\" workload"
                            .to_owned()
                    },
                    |path| path.display().to_string(),
                ),
            },
            Check {
                name: "windows sdk".to_owned(),
                ok: windows.sdk_version.is_some(),
                required: true,
                detail: windows
                    .sdk_version
                    .clone()
                    .unwrap_or_else(|| "not found — install the Windows 10/11 SDK".to_owned()),
            },
        ];
        let windows_checks =
            windows_checks.into_iter().chain(windows.tools.iter().map(|tool| Check {
                name: tool.name.to_owned(),
                ok: tool.found(),
                required: true,
                detail: tool.path.as_ref().map_or_else(
                    || "not found in the Windows SDK".to_owned(),
                    |path| path.display().to_string(),
                ),
            }));
        let checks =
            checks.into_iter().chain(windows_checks.filter(|_| cfg!(windows))).collect::<Vec<_>>();

        // Every platform the command line accepts, so none is left out here.
        let platforms = <Platform as clap::ValueEnum>::value_variants()
            .iter()
            .copied()
            .map(|platform| {
                let (ready, detail) = match platform.planned_milestone() {
                    _ if platform == Platform::Windows => {
                        if windows.can_build() {
                            let packaging = if windows.can_package() {
                                "packaging tools present"
                            } else {
                                "packaging tools missing (makeappx/signtool)"
                            };
                            (true, format!("ready — {packaging}"))
                        } else {
                            (false, "missing the MSVC build tools or the Windows SDK".to_owned())
                        }
                    }
                    _ if platform == Platform::Linux => linux_readiness(),
                    _ if platform == Platform::Macos => macos_readiness(),
                    _ if platform == Platform::Android => android_readiness(),
                    // Cargo alone builds it, and it runs in the terminal it is
                    // started from: nothing more to have.
                    _ if platform == Platform::Tui => (
                        true,
                        "ready — built with Cargo alone; runs in the terminal it is started in"
                            .to_owned(),
                    ),
                    _ if platform == Platform::Web => web_readiness(),
                    Some(milestone) => (false, format!("no backend yet — Milestone {milestone}")),
                    None => (false, "no backend yet".to_owned()),
                };
                PlatformReadiness { platform: platform.to_string(), ready, detail }
            })
            .collect();

        Self { checks, platforms }
    }

    /// Whether this machine can build its own applications: every required
    /// check passed, and on Linux and macOS, whose needs are the
    /// distribution's packages and Apple's tools, the platform is ready.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        let own = if cfg!(target_os = "linux") {
            Some(Platform::Linux.to_string())
        } else {
            cfg!(target_os = "macos").then(|| Platform::Macos.to_string())
        };
        self.is_healthy_for(own.as_deref())
    }

    fn is_healthy_for(&self, own_platform: Option<&str>) -> bool {
        self.checks.iter().all(|check| check.ok || !check.required)
            && self
                .platforms
                .iter()
                .all(|platform| platform.ready || Some(platform.platform.as_str()) != own_platform)
    }

    /// The report as a person reads it.
    #[must_use]
    pub fn to_text(&self) -> String {
        use std::fmt::Write as _;

        let mut out = format!("Toolchains ({} checked)\n", self.checks.len());
        for check in &self.checks {
            let mark = match (check.ok, check.required) {
                (true, _) => "ok  ",
                (false, true) => "MISS",
                (false, false) => "--  ",
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(out, "  [{mark}] {:<32} {}", check.name, check.detail);
        }
        out.push_str("\nPlatforms\n");
        for platform in &self.platforms {
            let mark = if platform.ready { "ok  " } else { "--  " };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = writeln!(out, "  [{mark}] {:<32} {}", platform.platform, platform.detail);
        }
        out
    }

    /// The report as a script reads it.
    ///
    /// # Errors
    ///
    /// Serialization failure, which cannot happen for this shape but is
    /// reported rather than unwrapped.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// What `rustup` can add that a `rustnative` command needs: `(what,
/// rustup arguments, why)`.
const INSTALLABLE: [(&str, [&str; 3], &str); 1] = [(
    "llvm-tools",
    ["component", "add", "llvm-tools"],
    "`rustnative build --release --pgo` merges its profiles with llvm-profdata",
)];

/// The installable pieces this toolchain lacks.
#[must_use]
pub fn missing_installable() -> Vec<(&'static str, [&'static str; 3], &'static str)> {
    let installed = std::process::Command::new("rustup")
        .args(["component", "list", "--installed"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    INSTALLABLE
        .into_iter()
        .filter(|(name, _, _)| !installed.lines().any(|line| line.starts_with(name)))
        .collect()
}

/// `rustnative doctor --install`: adds what `rustup` can add and a command
/// needs. The Windows SDK and the MSVC build tools are the person's to
/// install (`doctor` says where); device toolchains are owed with their
/// backends.
///
/// # Errors
///
/// `rustup` cannot be run, or fails.
pub fn install(dry_run: bool) -> crate::error::Result<()> {
    let missing = missing_installable();
    if missing.is_empty() {
        println!("nothing to install: every piece rustup can add is present");
        return Ok(());
    }
    for (name, arguments, why) in missing {
        println!("{name}: {why}");
        println!("  rustup {}", arguments.join(" "));
        if dry_run {
            continue;
        }
        toolchain::checked(
            "rustup",
            "install Rust through https://rustup.rs",
            std::process::Command::new("rustup").args(arguments),
        )?;
    }
    Ok(())
}

/// What building for Android needs, as the build itself checks it
/// (`AndroidToolchain::missing`), for the four ABIs a package holds unless
/// `[android] abis` names fewer.
fn android_readiness() -> (bool, String) {
    use crate::toolchain::android::{AndroidToolchain, TARGETS, target_installed};

    let toolchain = AndroidToolchain::detect();
    let missing = toolchain.missing(&TARGETS.map(|(target, _, _)| target), target_installed);
    if missing.is_empty() {
        let devices =
            if toolchain.adb.is_some() { "adb present" } else { "adb missing: nothing to run on" };
        (true, format!("ready — API {}, {devices}", toolchain.platform.unwrap_or_default()))
    } else {
        (false, format!("missing {}", missing.join("; ")))
    }
}

/// Cargo alone builds a web application; only the subtrees that opt in to
/// WebAssembly need another Rust target.
fn web_readiness() -> (bool, String) {
    let target = "wasm32-unknown-unknown";
    let detail = if crate::toolchain::android::target_installed(target) {
        "ready — built with Cargo alone; WebAssembly subtrees too".to_owned()
    } else {
        format!(
            "ready — built with Cargo alone; WebAssembly subtrees need `rustup target add {target}`"
        )
    };
    (true, detail)
}

/// Whether this machine builds the macOS backend: a Mac with Apple's command
/// line tools or Xcode, and what it can sign. Every other tool that packaging
/// runs is a part of the system.
fn macos_readiness() -> (bool, String) {
    use crate::package::macos::{ARCHITECTURES, OLDEST_SYSTEM};

    if !cfg!(target_os = "macos") {
        return (false, "build on a Mac".to_owned());
    }
    let said = |tool: &str, arguments: &[&str]| {
        let output = std::process::Command::new(tool).args(arguments).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        output.status.success().then_some(text)
    };
    let system = said("sw_vers", &["-productVersion"]).unwrap_or_default();
    let major = system.split('.').next().and_then(|major| major.parse::<u32>().ok());
    if major.is_some_and(|major| major < OLDEST_SYSTEM.0) {
        return (false, format!("macOS {system} is older than {}", OLDEST_SYSTEM.0));
    }
    let sdk = said("xcrun", &["--sdk", "macosx", "--show-sdk-version"]);
    let (Some(sdk), Some(tools)) = (sdk, said("xcode-select", &["-p"])) else {
        let detail = "Apple's SDK is missing: `xcode-select --install` installs the command line \
                      tools, and the App Store has Xcode";
        return (false, detail.to_owned());
    };
    let other = ARCHITECTURES
        .map(|architecture| format!("{architecture}-apple-darwin"))
        .into_iter()
        .find(|target| !toolchain::android::target_installed(target));
    let processors = other.map_or_else(
        || "packages for Apple's and Intel's processors".to_owned(),
        |target| format!("packages for both processors need `rustup target add {target}`"),
    );
    let identities = said("security", &["find-identity", "-v", "-p", "codesigning"]);
    let signs = if identities.is_some_and(|it| it.contains("Developer ID Application")) {
        "a Developer ID to sign with"
    } else {
        "no Developer ID: packages run here, and elsewhere past a warning"
    };
    // `notarytool` and `stapler` are in Xcode, and not in the smaller tools.
    let notary = if said("xcrun", &["--find", "stapler"]).is_some() {
        "notarization tools present"
    } else {
        "notarization needs Xcode"
    };
    (true, format!("ready — SDK {sdk} in {tools}; {processors}; {signs}; {notary}"))
}

/// Whether this machine builds the Linux backend: a Linux host with GTK
/// 4.14 or newer and libsoup 3's development files, as `pkg-config` finds
/// them, and which packages it can make. What is missing is named in the
/// distribution's own package manager (`toolchain::linux_distro`).
fn linux_readiness() -> (bool, String) {
    use crate::toolchain::linux_distro::{Distribution, Library};

    if !cfg!(target_os = "linux") {
        return (false, "build on Linux (from Windows: inside WSL)".to_owned());
    }
    let distribution = Distribution::detect().unwrap_or_else(|| Distribution::parse(""));
    let version = |library: &str| {
        std::process::Command::new("pkg-config")
            .args(["--modversion", library])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let Some(gtk) = version("gtk4") else {
        return (false, format!("GTK 4 development files missing ({})", distribution.setup_hint()));
    };
    let recent =
        gtk.split('.').take(2).map(|part| part.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>()
            >= vec![4, 14];
    if !recent {
        return (false, format!("GTK {gtk} is older than 4.14"));
    }
    if version("libsoup-3.0").is_none() {
        let hint = distribution.install_hint(Library::Soup);
        return (false, format!("libsoup 3 development files missing ({hint})"));
    }
    let native = distribution
        .family
        .map_or_else(String::new, |family| format!("{} native; ", family.native_format()));
    let appimage = if crate::package::linux::which("appimagetool").is_some() {
        "AppImage tool present"
    } else {
        "appimagetool missing for AppImages"
    };
    (
        true,
        format!(
            "ready — GTK {gtk} on {}; packages: {native}deb, rpm, pacman, tar; {appimage}",
            distribution.name
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_covers_every_platform_and_the_toolchains_that_matter() {
        let report = Report::gather();
        let names = report.checks.iter().map(|check| check.name.as_str()).collect::<Vec<_>>();
        for expected in ["rustc", "cargo"] {
            assert!(names.contains(&expected), "{expected} is checked: {names:?}");
        }
        for expected in ["windows sdk", "makeappx", "signtool"] {
            assert_eq!(names.contains(&expected), cfg!(windows), "{expected}: {names:?}");
        }
        assert_eq!(report.platforms.len(), <Platform as clap::ValueEnum>::value_variants().len());
        let windows = &report.platforms[0];
        assert_eq!(windows.platform, "windows");
        let macos = &report.platforms[1];
        assert_eq!(macos.platform, "macos");
        if !cfg!(target_os = "macos") {
            assert!(!macos.ready && macos.detail.contains("on a Mac"), "{}", macos.detail);
        }
        let linux = &report.platforms[2];
        assert_eq!(linux.platform, "linux");
        if !cfg!(target_os = "linux") {
            assert!(!linux.ready && linux.detail.contains("build on Linux"), "{}", linux.detail);
        }
        let android = &report.platforms[3];
        assert_eq!(android.platform, "android");
        assert!(
            android.ready || android.detail.starts_with("missing "),
            "Android says what is missing: {}",
            android.detail
        );
        for platform in report.platforms.iter().filter(|p| {
            !["windows", "macos", "linux", "android", "tui", "web"].contains(&p.platform.as_str())
        }) {
            assert!(!platform.ready, "{} has no backend yet", platform.platform);
            assert!(platform.detail.contains("no backend yet"));
        }
        // L10-F15: the web backend exists.
        let web = report.platforms.iter().find(|platform| platform.platform == "web").unwrap();
        assert!(web.ready && !web.detail.contains("no backend"), "{}", web.detail);
        // rustc and cargo are obviously present: they built this test.
        assert!(report.checks[0].ok && report.checks[1].ok);
    }

    // L10-F15: a complete Linux machine failed for want of the Windows SDK.
    #[test]
    fn a_machine_is_healthy_when_it_has_what_it_needs_itself() {
        let check = |name: &str, ok, required| Check {
            name: name.to_owned(),
            ok,
            required,
            detail: String::new(),
        };
        let platform = |name: &str, ready| PlatformReadiness {
            platform: name.to_owned(),
            ready,
            detail: String::new(),
        };
        let report = Report {
            checks: vec![check("cargo", true, true), check("git", false, false)],
            platforms: vec![platform("windows", false), platform("linux", true)],
        };
        assert!(report.is_healthy_for(Some("linux")));
        assert!(!report.is_healthy_for(Some("windows")), "its own platform is not ready");
        assert!(report.is_healthy_for(None));
        let broken = Report { checks: vec![check("cargo", false, true)], platforms: Vec::new() };
        assert!(!broken.is_healthy_for(None));
        let gathered = Report::gather();
        assert!(
            cfg!(windows) || gathered.checks.iter().all(|check| check.name != "windows sdk"),
            "Windows' tools are asked for on Windows"
        );
    }

    #[test]
    fn the_json_report_is_json() {
        let json = Report::gather().to_json().expect("serializable");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert!(parsed["checks"].is_array());
        assert!(parsed["platforms"].is_array());
    }
}
