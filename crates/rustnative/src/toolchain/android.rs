//! The Android toolchain: the SDK, the NDK, a JDK, Gradle, and `adb` — found,
//! never installed behind the person's back (`rustnative doctor` names what
//! is missing and how to get it).
//!
//! | Tool | Where it is looked for |
//! |---|---|
//! | SDK | `ANDROID_HOME`, `ANDROID_SDK_ROOT`, then the per-user default (`%LOCALAPPDATA%\Android\Sdk`, `~/Android/Sdk`, `~/Library/Android/sdk`) |
//! | NDK | `ANDROID_NDK_HOME`, `ANDROID_NDK_ROOT`, then the newest under `<sdk>/ndk` |
//! | JDK | `JAVA_HOME`, the `javac` on the path, then Android Studio's bundled runtime (`jbr`): the first that is new enough |
//! | Gradle | `RUSTNATIVE_GRADLE`, `gradle` on the path, `GRADLE_HOME`, then the newest distribution a Gradle wrapper downloaded under `GRADLE_USER_HOME` (`~/.gradle`) |
//! | `adb` | `<sdk>/platform-tools` |

use std::path::{Path, PathBuf};

/// The API level the backend supports from (`minSdk`).
pub const MIN_API: u32 = 26;

/// The oldest JDK the Android Gradle plugin runs on.
pub const MIN_JDK: u32 = 17;

/// The Rust targets of the four Android ABIs, with each ABI's name and the
/// NDK's clang prefix for it.
pub const TARGETS: [(&str, &str, &str); 4] = [
    ("aarch64-linux-android", "arm64-v8a", "aarch64-linux-android"),
    ("armv7-linux-androideabi", "armeabi-v7a", "armv7a-linux-androideabi"),
    ("x86_64-linux-android", "x86_64", "x86_64-linux-android"),
    ("i686-linux-android", "x86", "i686-linux-android"),
];

/// The Rust target for an ABI name (`arm64-v8a`).
#[must_use]
pub fn target_for_abi(abi: &str) -> Option<&'static str> {
    TARGETS.iter().find(|(_, name, _)| *name == abi).map(|(target, _, _)| *target)
}

/// What was found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AndroidToolchain {
    /// The SDK.
    pub sdk: Option<PathBuf>,
    /// The NDK.
    pub ndk: Option<PathBuf>,
    /// The JDK (`JAVA_HOME`).
    pub java_home: Option<PathBuf>,
    /// Its major version, as its own `javac` says it.
    pub java_version: Option<u32>,
    /// The Gradle executable.
    pub gradle: Option<PathBuf>,
    /// `adb`.
    pub adb: Option<PathBuf>,
    /// The highest platform installed under `<sdk>/platforms`.
    pub platform: Option<u32>,
}

impl AndroidToolchain {
    /// Looks for every tool.
    #[must_use]
    pub fn detect() -> Self {
        let sdk = sdk();
        let ndk = sdk.as_deref().and_then(ndk);
        let adb = sdk
            .as_ref()
            .map(|sdk| sdk.join("platform-tools").join(exe("adb")))
            .filter(|adb| adb.is_file());
        let platform = sdk.as_deref().and_then(highest_platform);
        let (java_home, java_version) = java_home().unzip();
        Self {
            sdk,
            ndk,
            java_home,
            java_version: java_version.flatten(),
            gradle: gradle(),
            adb,
            platform,
        }
    }

    /// What a build for the Rust `targets` still needs, each with how to
    /// get it; nothing when the build can go ahead. `installed` says whether
    /// a Rust target is installed ([`target_installed`]). `rustnative
    /// doctor` and `rustnative package android` both ask here, so one cannot
    /// call ready what the other refuses.
    #[must_use]
    pub fn missing(&self, targets: &[&str], installed: impl Fn(&str) -> bool) -> Vec<String> {
        let mut missing = Vec::new();
        if self.sdk.is_none() {
            missing.push("the Android SDK (set ANDROID_HOME)".to_owned());
        } else if self.platform.is_none() {
            missing.push("an SDK platform (sdkmanager \"platforms;android-35\")".to_owned());
        }
        if self.ndk.is_none() {
            missing
                .push("the NDK (sdkmanager \"ndk;<version>\", or set ANDROID_NDK_HOME)".to_owned());
        } else {
            missing.extend(
                targets
                    .iter()
                    .filter(|target| self.linker(target).is_none())
                    .map(|target| format!("the NDK's clang for {target} (reinstall the NDK)")),
            );
        }
        match (&self.java_home, self.java_version) {
            (None, _) => missing
                .push(format!("a JDK {MIN_JDK}+ (set JAVA_HOME; Android Studio's jbr will do)")),
            (Some(home), Some(version)) if version < MIN_JDK => missing.push(format!(
                "a JDK {MIN_JDK}+ ({} is JDK {version}; set JAVA_HOME)",
                home.display()
            )),
            (Some(home), None) => missing.push(format!(
                "a JDK {MIN_JDK}+ (the javac in {} does not say its version)",
                home.display()
            )),
            _ => {}
        }
        if self.gradle.is_none() {
            missing.push("Gradle (put it on the path, or set RUSTNATIVE_GRADLE)".to_owned());
        }
        let absent: Vec<&str> =
            targets.iter().copied().filter(|target| !installed(target)).collect();
        if !absent.is_empty() {
            missing.push(format!("Rust targets (rustup target add {})", absent.join(" ")));
        }
        missing
    }

    /// The NDK's clang for `target` at the minimum API level, the linker
    /// Cargo links an Android library with.
    #[must_use]
    pub fn linker(&self, target: &str) -> Option<PathBuf> {
        let (_, _, prefix) = TARGETS.iter().find(|(name, _, _)| *name == target)?;
        let suffix = if cfg!(windows) { ".cmd" } else { "" };
        let path = self.llvm_bin()?.join(format!("{prefix}{MIN_API}-clang{suffix}"));
        path.is_file().then_some(path)
    }

    /// The NDK's prebuilt LLVM `bin` folder for this host.
    #[must_use]
    pub fn llvm_bin(&self) -> Option<PathBuf> {
        let host = if cfg!(windows) {
            "windows-x86_64"
        } else if cfg!(target_os = "macos") {
            "darwin-x86_64"
        } else {
            "linux-x86_64"
        };
        let bin = self
            .ndk
            .as_ref()?
            .join("toolchains")
            .join("llvm")
            .join("prebuilt")
            .join(host)
            .join("bin");
        bin.is_dir().then_some(bin)
    }

    /// The environment Cargo needs to build for `target`: its linker, and
    /// the C compiler and archiver for crates with C parts.
    #[must_use]
    pub fn cargo_environment(&self, target: &str) -> Vec<(String, String)> {
        let mut environment = Vec::new();
        let Some(linker) = self.linker(target) else { return environment };
        let upper = target.to_uppercase().replace('-', "_");
        let lower = target.replace('-', "_");
        let linker = linker.to_string_lossy().into_owned();
        environment.push((format!("CARGO_TARGET_{upper}_LINKER"), linker.clone()));
        environment.push((format!("CC_{lower}"), linker));
        if let Some(bin) = self.llvm_bin() {
            environment.push((
                format!("AR_{lower}"),
                bin.join(exe("llvm-ar")).to_string_lossy().into_owned(),
            ));
        }
        if let Some(ndk) = &self.ndk {
            environment.push(("ANDROID_NDK_HOME".to_owned(), ndk.to_string_lossy().into_owned()));
        }
        environment
    }
}

/// Whether the Rust toolchain in use here can build for `target`: its
/// standard library is there, whether `rustup` put it there or not.
#[must_use]
pub fn target_installed(target: &str) -> bool {
    std::process::Command::new("rustc")
        .args(["--print", "target-libdir", "--target", target])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| Path::new(String::from_utf8_lossy(&output.stdout).trim()).is_dir())
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|path| path.is_dir())
}

fn sdk() -> Option<PathBuf> {
    env_dir("ANDROID_HOME").or_else(|| env_dir("ANDROID_SDK_ROOT")).or_else(|| {
        let candidates = [
            std::env::var_os("LOCALAPPDATA")
                .map(|base| PathBuf::from(base).join("Android").join("Sdk")),
            home().map(|home| home.join("Android").join("Sdk")),
            home().map(|home| home.join("Library").join("Android").join("sdk")),
        ];
        candidates.into_iter().flatten().find(|path| path.is_dir())
    })
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// Version-ordered: `29.0.14206865` after `28.2.13676358`.
fn version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

fn newest_child(directory: &Path, keep: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| keep(path))
        .collect();
    children.sort_by_key(|path| {
        version_key(
            &path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        )
    });
    children.pop()
}

fn ndk(sdk: &Path) -> Option<PathBuf> {
    env_dir("ANDROID_NDK_HOME")
        .or_else(|| env_dir("ANDROID_NDK_ROOT"))
        .or_else(|| newest_child(&sdk.join("ndk"), |path| path.join("toolchains").is_dir()))
}

fn highest_platform(sdk: &Path) -> Option<u32> {
    std::fs::read_dir(sdk.join("platforms"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix("android-")
                .and_then(|level| level.split('.').next()?.parse().ok())
        })
        .max()
}

/// The major version in what `javac -version` prints: `javac 17.0.9` is 17,
/// and the old scheme's `javac 1.8.0_392` is 8.
fn javac_major(output: &str) -> Option<u32> {
    let version = output.split_whitespace().skip_while(|word| *word != "javac").nth(1)?;
    let mut numbers = version.split(|c: char| !c.is_ascii_digit());
    match numbers.next()?.parse().ok()? {
        1 => numbers.next()?.parse().ok(),
        major => Some(major),
    }
}

/// The first JDK that is new enough, or the first there is, with its version.
fn java_home() -> Option<(PathBuf, Option<u32>)> {
    let version = |home: &Path| {
        let output = std::process::Command::new(home.join("bin").join(exe("javac")))
            .arg("-version")
            .output()
            .ok()?;
        // JDK 8 and older print it on stderr.
        javac_major(&String::from_utf8_lossy(&output.stdout))
            .or_else(|| javac_major(&String::from_utf8_lossy(&output.stderr)))
    };
    let mut first = None;
    for home in java_homes() {
        if !home.join("bin").join(exe("javac")).is_file() {
            continue;
        }
        let version = version(&home);
        if version.is_some_and(|version| version >= MIN_JDK) {
            return Some((home, version));
        }
        first.get_or_insert((home, version));
    }
    first
}

/// Where a JDK is looked for, in order.
fn java_homes() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = env_dir("JAVA_HOME").into_iter().collect();
    candidates.extend(std::env::var_os("PATH").iter().flat_map(|path| jdks_on(path)));
    let programs = ["ProgramFiles", "ProgramW6432"].into_iter().filter_map(std::env::var_os);
    let drives = ["C:\\Program Files", "D:\\Program Files", "E:\\Program Files"];
    for root in programs.map(PathBuf::from).chain(drives.map(PathBuf::from)) {
        candidates.push(root.join("Android").join("Android Studio").join("jbr"));
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(base).join("Programs").join("Android Studio").join("jbr"));
    }
    candidates.push(PathBuf::from("/opt/android-studio/jbr"));
    candidates.push(PathBuf::from("/Applications/Android Studio.app/Contents/jbr/Contents/Home"));
    candidates
}

/// The JDKs whose `javac` is on `path`, a `PATH` variable: `<home>` of
/// `<home>/bin/javac`, through the links a distribution puts there. A home
/// becomes Gradle's `JAVA_HOME`, so it is written as Gradle reads it.
fn jdks_on(path: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter_map(|folder| crate::files::canonical(&folder.join(exe("javac"))).ok())
        .filter_map(|javac| Some(javac.parent()?.parent()?.to_path_buf()))
        .collect()
}

fn gradle() -> Option<PathBuf> {
    let script = if cfg!(windows) { "gradle.bat" } else { "gradle" };
    if let Some(explicit) =
        std::env::var_os("RUSTNATIVE_GRADLE").map(PathBuf::from).filter(|path| path.is_file())
    {
        return Some(explicit);
    }
    if let Some(on_path) = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(script))
            .find(|candidate| candidate.is_file())
    }) {
        return Some(on_path);
    }
    if let Some(home) = env_dir("GRADLE_HOME")
        .map(|home| home.join("bin").join(script))
        .filter(|path| path.is_file())
    {
        return Some(home);
    }
    let user_home =
        env_dir("GRADLE_USER_HOME").or_else(|| home().map(|home| home.join(".gradle")))?;
    // `wrapper/dists/gradle-8.10.2-all/<hash>/gradle-8.10.2/bin/gradle`.
    let dists = user_home.join("wrapper").join("dists");
    let distribution = newest_child(&dists, Path::is_dir)?;
    for hashed in std::fs::read_dir(&distribution).ok()?.flatten() {
        if let Some(unpacked) =
            newest_child(&hashed.path(), |path| path.join("bin").join(script).is_file())
        {
            return Some(unpacked.join("bin").join(script));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abis_name_their_targets() {
        assert_eq!(target_for_abi("arm64-v8a"), Some("aarch64-linux-android"));
        assert_eq!(target_for_abi("x86"), Some("i686-linux-android"));
        assert_eq!(target_for_abi("mips"), None);
    }

    // L10-F27: `gradle.bat` runs `"%JAVA_HOME%/bin/java.exe"`, which
    // `cmd.exe` does not find under a verbatim (`\\?\`) path.
    #[test]
    fn a_jdk_found_on_the_path_is_a_home_gradle_can_use() {
        let home = std::env::temp_dir().join(format!("rn-jdk-{}", std::process::id()));
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(exe("javac")), b"").unwrap();
        let path = std::env::join_paths([home.join("absent"), bin]).unwrap();
        let found = jdks_on(&path);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].file_name(), home.file_name());
        assert!(!found[0].to_string_lossy().starts_with(r"\\?\"), "{found:?}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    // L10-F27
    #[test]
    fn a_tool_is_present_only_when_the_build_can_use_it() {
        let toolchain = AndroidToolchain {
            sdk: Some(PathBuf::from("/sdk")),
            ndk: Some(PathBuf::from("/no-such-ndk")),
            java_home: Some(PathBuf::from("/jdk-11")),
            java_version: Some(11),
            gradle: Some(PathBuf::from("/gradle")),
            adb: None,
            platform: Some(35),
        };
        let targets = TARGETS.map(|(target, _, _)| target);
        let missing =
            toolchain.missing(&targets, |target| target == "armv7-linux-androideabi").join("; ");
        assert!(missing.contains("is JDK 11"), "{missing}");
        assert!(missing.contains("the NDK's clang for aarch64-linux-android"), "{missing}");
        assert!(
            missing.contains(
                "rustup target add aarch64-linux-android x86_64-linux-android i686-linux-android)"
            ),
            "one ABI's target does not stand for the others: {missing}"
        );
        let current = AndroidToolchain { java_version: Some(MIN_JDK), ..toolchain };
        assert_eq!(current.missing(&[], |_| true), Vec::<String>::new());
    }

    // L10-F27
    #[test]
    fn a_jdk_s_version_is_read_from_its_compiler() {
        assert_eq!(javac_major("javac 17.0.9\n"), Some(17));
        assert_eq!(javac_major("javac 11\n"), Some(11));
        assert_eq!(javac_major("javac 1.8.0_392"), Some(8));
        assert_eq!(javac_major("Picked up JAVA_TOOL_OPTIONS: -Xmx1g\njavac 21-ea"), Some(21));
        assert_eq!(javac_major("error: no JVM"), None);
    }

    #[test]
    fn versions_order_numerically() {
        let mut names = vec!["29.0.14206865", "28.2.13676358", "29.0.9"];
        names.sort_by_key(|name| version_key(name));
        assert_eq!(names, ["28.2.13676358", "29.0.9", "29.0.14206865"]);
    }
}
