//! Desktop updates (`PLAN.md` Milestone 50): the Windows counterpart of an
//! over-the-air update, for applications installed from the portable
//! package (an MSIX install updates through App Installer instead —
//! `rustnative package windows --format msix --appinstaller <url>`).
//!
//! - **Signed manifests.** The manifest, its signature, and the decision
//!   about it are `rustnative_update`'s, shared with every self-updating
//!   host: an Ed25519 signature over the manifest's published bytes by the
//!   publisher's key, pinned at build (`rustnative.toml` `[update]
//!   public-key`), or by any of the [`TrustedKey`]s while a key rotates;
//!   an unsigned, tampered, expired, older, or other application's
//!   manifest is refused.
//! - **Staged rollout.** Each installation has a stable random id; it takes
//!   an update only when its bucket (0–99) is under the rollout percentage.
//! - **Side-by-side versions.** A version is unpacked into
//!   `versions/<version>/` beside the running one (a strict [`Version`] is
//!   always one path component) and verified before anything switches;
//!   every file is flushed before the rename that publishes it; activating
//!   it is an atomic rename of the `current` pointer, and the previous
//!   version is kept. Staging removes the versions older than the running
//!   one, except the one before it. A folder an interrupted update left is in no later
//!   one's way: each unpacks into one of its own, and clears the others' if
//!   it can.
//! - **Automatic rollback.** The [`Launcher`] starts the current version.
//!   A version that fails twice before reaching `interactive` (it calls
//!   [`mark_interactive`] then — Milestone 42's startup phase) is rolled
//!   back to the previous one. One that cannot be started at all is rolled
//!   back at once, and the previous one starts in its place. What was
//!   rolled back is not taken again ([`Decision::RolledBack`]), unless it
//!   ran before or another program only held its file: then its package is
//!   not what is wrong.
//! - **Pinning.** An installation can be pinned to its version.
//! - **Payloads.** A manifest may carry a model rather than the
//!   application ([`PayloadKind::Model`]), with the application versions it
//!   is compatible with (`C89`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Child;

use rustnative_core::fs::retry_sharing;
use rustnative_update::package::stored_entries;
pub use rustnative_update::{
    Decision, Installation, PayloadKind, TrustedKey, UpdateError, UpdateManifest, VerifiedManifest,
    Version, public_key,
};
use rustnative_update::{read_version_record, write_atomically};

mod folders;

fn io(error: std::io::Error) -> UpdateError {
    UpdateError::Io(error.into())
}

/// An installation's updater: the shared decision, and how Windows stages
/// and switches versions.
#[derive(Debug)]
pub struct Updater {
    installation: Installation,
}

impl Updater {
    /// The updater for application `app` installed at `root` (its
    /// `versions/` and pointers live there), running `current`, trusting
    /// `keys`.
    ///
    /// # Errors
    ///
    /// As [`Installation::new`].
    pub fn new(
        root: impl Into<PathBuf>,
        app: &str,
        keys: &[TrustedKey],
        current: &str,
    ) -> Result<Self, UpdateError> {
        Ok(Self { installation: Installation::new(root, app, keys, current)? })
    }

    /// This installation's stable rollout bucket, 0–99.
    ///
    /// # Errors
    ///
    /// The id file cannot be written.
    pub fn bucket(&self) -> Result<u8, UpdateError> {
        self.installation.bucket()
    }

    /// Pins the installation to its version (or releases the pin).
    ///
    /// # Errors
    ///
    /// The pin file cannot be written.
    pub fn pin(&self, pinned: bool) -> Result<(), UpdateError> {
        self.installation.pin(pinned)
    }

    /// Decides about a published manifest.
    ///
    /// # Errors
    ///
    /// As [`Installation::check`].
    pub fn check(&self, manifest: &[u8]) -> Result<Decision, UpdateError> {
        let decision = self.installation.check(manifest)?;
        if let Decision::Update(offered) = &decision {
            if offered.payload == PayloadKind::Application
                && rolled_back(self.installation.root())?
                    .contains(&package_line(&offered.version, &offered.sha256))
            {
                return Ok(Decision::RolledBack);
            }
        }
        Ok(decision)
    }

    /// Reads the package from `download` (stopped one byte past the signed
    /// size), verifies it against `manifest`, and unpacks it beside the
    /// running version; nothing switches yet. A model payload has no start
    /// to fail, so it is made current as soon as it is verified and
    /// unpacked (`models/<name>/current`).
    ///
    /// # Errors
    ///
    /// As [`Installation::read_package`] (another installation checked
    /// `manifest`, or the size or digest does not match), or the package
    /// cannot be unpacked.
    pub fn stage(
        &self,
        manifest: &VerifiedManifest,
        download: impl Read,
    ) -> Result<PathBuf, UpdateError> {
        let package = self.installation.read_package(manifest, download)?;
        let package = package.as_slice();
        let versions = match &manifest.payload {
            PayloadKind::Application => versions(self.installation.root()),
            PayloadKind::Model { name, .. } => self.installation.model_directory(name)?,
        };
        // L6-F7: a strict version is one path component, never `..`.
        let staged = Self::unpack(&versions, manifest, package);
        folders::clear(&versions);
        let target = staged?;
        if matches!(manifest.payload, PayloadKind::Model { .. }) {
            let before = read_version_record(&versions.join("current"), &versions)?;
            self.installation.make_model_current(manifest)?;
            // The application may be using the one before.
            folders::remove_older(&versions, &manifest.version, before.as_slice());
        } else {
            self.remove_older_versions();
        }
        Ok(target)
    }

    /// Removes the versions older than the running one that no pointer names:
    /// what `previous` names is what it can be rolled back to.
    fn remove_older_versions(&self) {
        let root = self.installation.root();
        let kept: Result<Vec<_>, _> =
            ["current", "previous"].iter().map(|pointer| read_version(root, pointer)).collect();
        match kept {
            Ok(kept) => {
                let kept: Vec<Version> = kept.into_iter().flatten().collect();
                folders::remove_older(&versions(root), self.installation.current(), &kept);
            }
            Err(error) => rustnative_core::log::error(&format!(
                "older versions stay, for it cannot be read which is needed: {error}"
            )),
        }
    }

    /// Unpacks `package`, which is `manifest`'s, as its version in
    /// `versions`, replacing one there.
    fn unpack(
        versions: &Path,
        manifest: &UpdateManifest,
        package: &[u8],
    ) -> Result<PathBuf, UpdateError> {
        let version = &manifest.version;
        let staging = folders::Folder::create(versions, version).map_err(io)?;
        for (name, contents) in stored_entries(package)? {
            // A package names files below itself only.
            if name.contains("..") || name.starts_with(['/', '\\']) || name.contains(':') {
                return Err(UpdateError::BadPackage(format!("unsafe path {name:?}")));
            }
            let path = staging.path.join(&name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            // L6-F7: flushed before the directory rename publishes it.
            write_atomically(&path, &contents)?;
        }
        if manifest.payload == PayloadKind::Application {
            let line = package_line(version, &manifest.sha256);
            write_atomically(&staging.path.join(PACKAGE), line.as_bytes())?;
        }
        staging.publish(versions, version).map_err(io)
    }

    /// Makes `version` the one the launcher starts, keeping the current one
    /// as the rollback target.
    ///
    /// # Errors
    ///
    /// The pointers cannot be written.
    pub fn activate(&self, version: &Version) -> Result<(), UpdateError> {
        activate(self.installation.root(), version)
    }
}

/// The file in a version's folder that says which package it came from, as a
/// [`package_line`].
const PACKAGE: &str = ".package";

/// The version and the digest of its package, as `rolled-back` lists them.
fn package_line(version: &Version, sha256: &str) -> String {
    format!("{version} {}", sha256.to_ascii_lowercase())
}

/// The [`package_line`]s of what was rolled back under `root`.
fn rolled_back(root: &Path) -> Result<Vec<String>, UpdateError> {
    match std::fs::read(root.join("rolled-back")) {
        Ok(text) => Ok(String::from_utf8_lossy(&text).lines().map(str::to_owned).collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(io(error)),
    }
}

/// Remembers that `version` is rolled back. It is, whether or not this can be
/// written; the worst is that it is taken once more.
fn remember_rollback(root: &Path, version: &Version) {
    let remember = || {
        // A version from before this file, or without its folder, has none.
        let package = version_directory(root, version).join(PACKAGE);
        let package = std::fs::read_to_string(package).map_err(io)?;
        let mut all = rolled_back(root)?;
        if !all.contains(&package) {
            all.push(package);
        }
        write_atomically(&root.join("rolled-back"), all.join("\n").as_bytes())
    };
    if let Err(error) = remember() {
        rustnative_core::log::error(&format!(
            "that {version} was rolled back could not be remembered: {error}"
        ));
    }
}

/// Where the versions of the installation at `root` are.
fn versions(root: &Path) -> PathBuf {
    root.join("versions")
}

/// Where `version` of the installation at `root` is.
fn version_directory(root: &Path, version: &Version) -> PathBuf {
    versions(root).join(version.as_str())
}

/// The installation `executable` runs from and its place in its version,
/// whichever that is; `None` when it is in no [`version_directory`].
pub(crate) fn installed(executable: &Path) -> Option<(PathBuf, PathBuf)> {
    executable.ancestors().skip(1).find_map(|directory| {
        let version = directory.file_name()?.to_str()?.parse::<Version>().ok()?;
        let root = directory.parent()?.parent()?;
        let place = executable.strip_prefix(directory).ok()?;
        (version_directory(root, &version) == directory)
            .then(|| (root.to_owned(), place.to_owned()))
    })
}

/// Makes `version` current under `root`, keeping the old current as
/// previous.
///
/// # Errors
///
/// The pointers cannot be written.
pub fn activate(root: &Path, version: &Version) -> Result<(), UpdateError> {
    std::fs::create_dir_all(root).map_err(io)?;
    if let Some(current) = read_version(root, "current")? {
        if current != *version {
            write_atomically(&root.join("previous"), current.as_str().as_bytes())?;
        }
    }
    forget_failures(root);
    write_atomically(&root.join("current"), version.as_str().as_bytes())
}

/// A version pointer under `root` (`current`, `previous`): `None` when it
/// does not exist, unreadable an error. One written before the strict
/// parser is migrated once, with its `versions/` directory
/// ([`read_version_record`]).
fn read_version(root: &Path, pointer: &str) -> Result<Option<Version>, UpdateError> {
    read_version_record(&root.join(pointer), &versions(root))
}

/// The launch failures counted for the current version. A count that is
/// not a number reads as none: it only decides when to roll back, so the
/// cost is one more failed launch. A read failure is an error.
fn failures(root: &Path) -> Result<u32, UpdateError> {
    match std::fs::read_to_string(root.join("failures")) {
        Ok(text) => Ok(text.trim().parse().unwrap_or(0)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(io(error)),
    }
}

/// Counts one more launch failure, and returns how many there are.
fn count_failure(root: &Path) -> Result<u32, UpdateError> {
    let failures = failures(root)?.saturating_add(1);
    set_failures(root, failures)?;
    Ok(failures)
}

/// Makes `failures` the count, which is no file while it is none. One that
/// can be neither removed nor replaced, because another process holds it
/// open, is written over.
fn set_failures(root: &Path, failures: u32) -> Result<(), UpdateError> {
    let count = root.join("failures");
    let set = match failures {
        0 => std::fs::remove_file(&count).map_err(io),
        _ => write_atomically(&count, failures.to_string().as_bytes()),
    };
    match set {
        Err(_) if failures == 0 && !count.exists() => Ok(()),
        Err(error) => std::fs::write(&count, failures.to_string()).map_err(|_| error),
        Ok(()) => Ok(()),
    }
}

/// Forgets the launch failures. What a launch or an update did is done, so a
/// count that stays is logged and does not turn it into an error. The worst
/// it does is to let one failure count for two.
fn forget_failures(root: &Path) {
    if let Err(error) = set_failures(root, 0) {
        rustnative_core::log::error(&format!(
            "the count of failed launches could not be removed: {error}"
        ));
    }
}

/// Called by the application when it reaches `interactive`: this version
/// works, and failures are forgotten. Nothing calls it for the application,
/// whose [`Launcher`] says where it is installed and which version it is:
///
/// ```no_run
/// use rustnative_windows::update;
///
/// fn started() {
///     let (Ok(root), Ok(version)) =
///         (std::env::var("RUSTNATIVE_UPDATE_ROOT"), std::env::var("RUSTNATIVE_VERSION"))
///     else {
///         return; // Not started by the launcher.
///     };
///     if let Ok(version) = version.parse() {
///         if let Err(error) = update::mark_interactive(root.as_ref(), &version) {
///             eprintln!("this version could not be marked: {error}");
///         }
///     }
/// }
/// ```
///
/// # Errors
///
/// The marker cannot be written.
pub fn mark_interactive(root: &Path, version: &Version) -> Result<(), UpdateError> {
    write_atomically(&version_directory(root, version).join(".interactive"), b"")?;
    forget_failures(root);
    Ok(())
}

/// Starts the current version's `exe` under `root` and watches it: a
/// version that fails twice before reaching `interactive`, or cannot be
/// started, is rolled back.
pub struct Launcher {
    root: PathBuf,
    exe: String,
}

/// What a launch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// It ran; its exit status's success.
    Ran {
        /// Which version: the one before the current when that could not be
        /// started, which is current from then on.
        version: Version,
        /// Whether it exited successfully or reached `interactive`.
        healthy: bool,
    },
    /// It failed twice and was rolled back to `to`, which has not run yet.
    RolledBack {
        /// The failed version.
        from: Version,
        /// The one restored.
        to: Version,
    },
}

/// Whether `version` under `root` ever ran as far as [`mark_interactive`].
fn reached_interactive(root: &Path, version: &Version) -> bool {
    version_directory(root, version).join(".interactive").exists()
}

/// Why a version's program was not started.
struct NotStarted {
    program: PathBuf,
    error: std::io::Error,
}

impl NotStarted {
    /// Whether another program holds the file, which says nothing about it.
    /// (Not where access is denied, as it is to a folder and to what is
    /// blocked: that can stay so for ever.)
    fn is_held(&self) -> bool {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        matches!(self.error.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
    }
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} cannot be started: {}", self.program.display(), self.error)
    }
}

impl Launcher {
    /// A launcher for `exe` in each version directory under `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, exe: &str) -> Self {
        Self { root: root.into(), exe: exe.to_owned() }
    }

    /// Runs the current version once, or the one before it when the current
    /// cannot be started: its program is missing, damaged or blocked. That is
    /// [`Launch::Ran`] with the older version, and not [`Launch::RolledBack`],
    /// after which nothing has run and the caller launches again. Why the
    /// newer one did not start is a line in the error log.
    ///
    /// # Errors
    ///
    /// There is no current version, or neither can be started.
    pub fn launch(&self) -> Result<Launch, UpdateError> {
        // A launcher has no console, and starts nothing else that sets this.
        rustnative_core::log::set_error_log(crate::crash::log);
        let version = read_version(&self.root, "current")?
            .ok_or_else(|| UpdateError::Io("no version is current".into()))?;
        let (version, mut program) = match self.start(&version) {
            Ok(program) => (version, program),
            Err(reason) => self.start_previous(&version, &reason)?,
        };
        let status = program.wait().map_err(io)?;
        let healthy = status.success() || reached_interactive(&self.root, &version);
        if healthy {
            forget_failures(&self.root);
            return Ok(Launch::Ran { version, healthy });
        }
        // A failure that cannot be counted is taken for the second: rolling
        // back one launch early costs less than never.
        let failures = count_failure(&self.root).unwrap_or_else(|error| {
            rustnative_core::log::error(&format!("a failed launch could not be counted: {error}"));
            2
        });
        if failures >= 2 {
            // After a rollback the two are one version, and there is none to
            // go back to.
            let previous = read_version(&self.root, "previous")?;
            if let Some(previous) = previous.filter(|previous| *previous != version) {
                remember_rollback(&self.root, &version);
                write_atomically(&self.root.join("current"), previous.as_str().as_bytes())?;
                forget_failures(&self.root);
                return Ok(Launch::RolledBack { from: version, to: previous });
            }
        }
        Ok(Launch::Ran { version, healthy })
    }

    /// Starts `version`; an error names its program and the reason.
    fn start(&self, version: &Version) -> Result<Child, NotStarted> {
        let directory = version_directory(&self.root, version);
        let program = directory.join(&self.exe);
        let mut command = std::process::Command::new(&program);
        command
            .current_dir(&directory)
            .env("RUSTNATIVE_UPDATE_ROOT", &self.root)
            .env("RUSTNATIVE_VERSION", version.as_str());
        // A virus scanner may hold a program that has just been unpacked.
        retry_sharing(|| command.spawn()).map_err(|error| NotStarted { program, error })
    }

    /// Starts the version before `version`, which cannot be started for
    /// `reason`, and makes it current. The pointers stay when it cannot be
    /// started either: then neither is better than the other.
    fn start_previous(
        &self,
        version: &Version,
        reason: &NotStarted,
    ) -> Result<(Version, Child), UpdateError> {
        let also = |more: &str| UpdateError::Io(format!("{reason}; {more}").into());
        let previous = read_version(&self.root, "previous")
            .map_err(|error| also(&format!("the version before it cannot be read: {error}")))?
            .filter(|previous| previous != version)
            .ok_or_else(|| also("there is no version before it"))?;
        let program = self.start(&previous).map_err(|other| also(&other.to_string()))?;
        rustnative_core::log::error(&format!("{reason}; version {previous} runs in its place"));
        if !reason.is_held() && !reached_interactive(&self.root, version) {
            remember_rollback(&self.root, version);
        }
        // Not after it has ended: it may have made a newer one current by then.
        let current = self.root.join("current");
        if let Err(error) = write_atomically(&current, previous.as_str().as_bytes()) {
            // It runs, and the next launch comes here again.
            rustnative_core::log::error(&format!("{previous} could not be made current: {error}"));
        }
        forget_failures(&self.root);
        Ok((previous, program))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: [u8; 32] = [42; 32];

    /// A stored ZIP of `files`, as `rustnative package` writes one, ending
    /// in an end-of-central-directory record.
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, bytes) in files {
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked here)
            let size = u32::try_from(bytes.len()).unwrap();
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(bytes);
        }
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 18]);
        out
    }

    const APP: &str = "dev.rustnative.demo";

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    fn keys() -> [TrustedKey; 1] {
        [TrustedKey::new(&public_key(&SECRET)).unwrap()]
    }

    fn manifest(version: &str, package: &[u8], rollout: u8) -> UpdateManifest {
        UpdateManifest {
            app: APP.into(),
            version: version.parse().unwrap(),
            url: format!("https://updates.example.com/demo-{version}.zip"),
            sha256: rustnative_update::sha256_hex(package),
            size: u64::try_from(package.len()).unwrap(),
            rollout,
            payload: PayloadKind::Application,
            expires: u64::MAX,
        }
    }

    /// What `updater` verifies of `manifest`.
    fn verified(updater: &Updater, manifest: &UpdateManifest) -> VerifiedManifest {
        match updater.check(&manifest.sign(&SECRET)) {
            Ok(Decision::Update(taken)) => *taken,
            other => panic!("not an update: {other:?}"),
        }
    }

    fn system(program: &str) -> Vec<u8> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        std::fs::read(Path::new(&root).join("System32").join(program)).unwrap()
    }

    #[test]
    fn an_update_is_verified_staged_switched_and_rolled_back_when_it_fails() {
        let root = std::env::temp_dir().join(format!("rustnative-update-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        // Version 1.0.0 is installed (by the 0.0.1 bootstrap) and runs (a
        // program that succeeds).
        let bootstrap = Updater::new(&root, APP, &keys(), "0.0.1").unwrap();
        let good = zip(&[("app.exe", &system("whoami.exe"))]);
        bootstrap.stage(&verified(&bootstrap, &manifest("1.0.0", &good, 100)), &good[..]).unwrap();
        activate(&root, &version("1.0.0")).unwrap();
        let updater = Updater::new(&root, APP, &keys(), "1.0.0").unwrap();
        let launcher = Launcher::new(&root, "app.exe");
        assert_eq!(
            launcher.launch().unwrap(),
            Launch::Ran { version: version("1.0.0"), healthy: true }
        );

        // A tampered manifest, a wrong package, and a pinned installation
        // are all refused.
        let broken = zip(&[("app.exe", &system("findstr.exe"))]);
        let offered = manifest("1.1.0", &broken, 100);
        let tampered = String::from_utf8(offered.sign(&SECRET))
            .unwrap()
            .replace("updates.example.com", "evil.example.com");
        assert_eq!(updater.check(tampered.as_bytes()), Err(UpdateError::BadSignature));
        assert!(matches!(
            updater.stage(&verified(&updater, &offered), &good[..]),
            Err(UpdateError::WrongSize { .. } | UpdateError::BadDigest)
        ));
        updater.pin(true).unwrap();
        assert_eq!(updater.check(&offered.sign(&SECRET)), Ok(Decision::Pinned));
        updater.pin(false).unwrap();
        let bucket = updater.bucket().unwrap();
        let mut staged_rollout = manifest("1.1.0", &broken, bucket);
        assert_eq!(
            updater.check(&staged_rollout.sign(&SECRET)),
            Ok(Decision::NotYetRolledOut),
            "a rollout below this installation's bucket skips it"
        );
        staged_rollout.rollout = bucket + 1;
        assert!(matches!(updater.check(&staged_rollout.sign(&SECRET)), Ok(Decision::Update(_))));

        // 1.1.0 is staged and activated — but it fails at start.
        let Ok(Decision::Update(taken)) = updater.check(&offered.sign(&SECRET)) else {
            panic!("offered")
        };
        updater.stage(&taken, &broken[..]).unwrap();
        updater.activate(&version("1.1.0")).unwrap();
        assert!(
            matches!(launcher.launch().unwrap(), Launch::Ran { healthy: false, .. }),
            "first failure"
        );
        assert_eq!(
            launcher.launch().unwrap(),
            Launch::RolledBack { from: version("1.1.0"), to: version("1.0.0") }
        );
        assert_eq!(
            launcher.launch().unwrap(),
            Launch::Ran { version: version("1.0.0"), healthy: true }
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_model_is_taken_only_by_the_application_versions_it_fits() {
        let root =
            std::env::temp_dir().join(format!("rustnative-update-model-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        let weights = zip(&[("weights.bin", b"model v2")]);
        let offer = |compatible: &str| {
            let mut manifest = manifest("2.0.0", &weights, 100);
            manifest.payload =
                PayloadKind::Model { name: "ranker".into(), compatible: compatible.into() };
            manifest.sign(&SECRET)
        };
        let updater = Updater::new(&root, APP, &keys(), "1.20.0").unwrap();
        assert_eq!(updater.check(&offer("1.2")), Ok(Decision::Incompatible), "1.2 is not 1.20");
        let Ok(Decision::Update(taken)) = updater.check(&offer("1.20")) else {
            panic!("fits 1.20.x")
        };
        updater.stage(&taken, &weights[..]).unwrap();
        assert_eq!(
            std::fs::read(root.join("models/ranker/2.0.0/weights.bin")).unwrap(),
            b"model v2"
        );
        assert_eq!(
            updater.check(&offer("1.20")),
            Ok(Decision::UpToDate),
            "the model is now current"
        );
        assert!(root.join("models/ranker/.lock").exists(), "made so in its turn");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_package_cannot_write_outside_its_version() {
        let root =
            std::env::temp_dir().join(format!("rustnative-update-escape-{}", std::process::id()));
        let updater = Updater::new(&root, APP, &keys(), "1.0.0").unwrap();
        for name in ["../../escaped.txt", r"\escaped.txt", "C:escaped.txt"] {
            let evil = zip(&[(name, b"x")]);
            assert!(
                matches!(
                    updater.stage(&verified(&updater, &manifest("2.0.0", &evil, 100)), &evil[..]),
                    Err(UpdateError::BadPackage(_))
                ),
                "{name}"
            );
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn staging_stops_at_the_signed_size_and_takes_only_its_own_checks() {
        // U08 review I1, M1: `stage` reads the download itself, so an
        // endless one is cut off one byte past the signed size, and a
        // manifest checked by another installation is refused.
        let root =
            std::env::temp_dir().join(format!("rustnative-update-bound-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        let package = zip(&[("a.txt", b"hello")]);
        let offered = manifest("2.0.0", &package, 100);
        let updater = Updater::new(&root, APP, &keys(), "1.0.0").unwrap();
        let taken = verified(&updater, &offered);
        let size = offered.size;
        assert_eq!(
            updater.stage(&taken, std::io::repeat(b'x')),
            Err(UpdateError::WrongSize { expected: size, found: size + 1 })
        );
        let elsewhere = Updater::new(root.join("other"), APP, &keys(), "1.0.0").unwrap();
        let older = Updater::new(&root, APP, &keys(), "0.9.0").unwrap();
        for stranger in [&elsewhere, &older] {
            assert!(matches!(
                stranger.stage(&taken, &package[..]),
                Err(UpdateError::BadManifest(_))
            ));
        }
        assert!(updater.stage(&taken, &package[..]).is_ok());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_installation_from_before_strict_versions_still_launches() {
        // U08 review I2: format version 1 wrote any string as a version;
        // `current` = `1` names `versions/1`. The launcher migrates it to
        // `1.0.0` once, rather than refusing to start.
        let root =
            std::env::temp_dir().join(format!("rustnative-update-legacy-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("versions/1")).unwrap();
        std::fs::write(root.join("versions/1/app.exe"), system("whoami.exe")).unwrap();
        std::fs::write(root.join("current"), "1").unwrap();
        let launcher = Launcher::new(&root, "app.exe");
        assert_eq!(
            launcher.launch().unwrap(),
            Launch::Ran { version: version("1.0.0"), healthy: true }
        );
        assert_eq!(std::fs::read_to_string(root.join("current")).unwrap(), "1.0.0");
        assert!(root.join("versions/1.0.0/app.exe").exists());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    // A leftover that could not be cleared stopped every later try of its
    // version, and one that could be in part was published with it.
    #[test]
    fn a_leftover_that_cannot_be_deleted_stops_no_update_and_gets_into_none() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root =
            std::env::temp_dir().join(format!("rustnative-update-leftover-{}", std::process::id()));
        let updater = Updater::new(&root, APP, &keys(), "1.0.0").unwrap();
        let package = zip(&[("a.txt", b"hello")]);
        let taken = verified(&updater, &manifest("2.0.0", &package, 100));
        // As this release leaves one, and as earlier ones did.
        let held = [".2.0.0~1-0.new", "2.0.0.staging"].map(|leftover| {
            let folder = root.join("versions").join(leftover);
            std::fs::create_dir_all(&folder).unwrap();
            let stale = folder.join("stale.txt");
            std::fs::write(&stale, b"stale").unwrap();
            std::fs::OpenOptions::new().read(true).share_mode(0).open(stale).unwrap()
        });
        let names = |folder: &Path| -> Vec<_> {
            let entries = std::fs::read_dir(folder).unwrap();
            let names = entries.map(|entry| entry.unwrap().file_name());
            names.filter(|name| name != PACKAGE).collect()
        };
        for _ in 0..2 {
            let target = updater.stage(&taken, &package[..]).unwrap();
            assert_eq!(target, root.join("versions/2.0.0"));
            assert_eq!(names(&target), ["a.txt"]);
            assert!(root.join("versions/.2.0.0~1-0.new/stale.txt").exists(), "it is held");
        }
        drop(held);
        updater.stage(&taken, &package[..]).unwrap();
        assert!(!root.join("versions/.2.0.0~1-0.new").exists(), "cleared once it can be");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Opens `path` as an indexer does: others may read and write it, and
    /// neither remove nor replace it.
    fn hold(path: &Path) -> std::fs::File {
        /// `FILE_SHARE_READ | FILE_SHARE_WRITE`, without `FILE_SHARE_DELETE`.
        const SHARED: u32 = 3;
        let mut options = std::fs::OpenOptions::new();
        std::os::windows::fs::OpenOptionsExt::share_mode(options.read(true), SHARED);
        options.open(path).unwrap()
    }

    // U51k second review 7: a held count could be cleared and not raised, so
    // the first failure of a new version was taken for its second.
    #[test]
    fn a_first_failure_is_counted_as_one_while_another_process_reads_the_count() {
        let root =
            std::env::temp_dir().join(format!("rustnative-update-held-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("failures"), "0").unwrap();
        let held = hold(&root.join("failures"));
        assert_eq!(count_failure(&root).unwrap(), 1);
        assert_eq!(count_failure(&root).unwrap(), 2);
        assert_eq!(failures(&root).unwrap(), 2);
        drop(held);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    // U51k second review 7: nothing could be updated until the count went.
    #[test]
    fn an_update_is_activated_when_the_count_stays() {
        let root =
            std::env::temp_dir().join(format!("rustnative-update-stays-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        // A directory in its place is no file to remove or write.
        std::fs::create_dir_all(root.join("failures")).unwrap();
        for text in ["1.0.0", "2.0.0"] {
            activate(&root, &version(text)).unwrap();
        }
        assert_eq!(read_version(&root, "current").unwrap(), Some(version("2.0.0")));
        assert_eq!(read_version(&root, "previous").unwrap(), Some(version("1.0.0")));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_launch_that_went_well_is_no_error_when_the_count_stays() {
        // U51 A30: the application had run and exited well, and the launcher
        // reported an error because the count would not go.
        let root =
            std::env::temp_dir().join(format!("rustnative-update-count-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("versions/1.0.0")).unwrap();
        std::fs::write(root.join("versions/1.0.0/app.exe"), system("whoami.exe")).unwrap();
        std::fs::write(root.join("current"), "1.0.0").unwrap();
        // A directory in its place is no file to remove.
        std::fs::create_dir(root.join("failures")).unwrap();
        assert!(set_failures(&root, 0).is_err());
        assert_eq!(
            Launcher::new(&root, "app.exe").launch().unwrap(),
            Launch::Ran { version: version("1.0.0"), healthy: true }
        );
        std::fs::remove_dir(root.join("failures")).unwrap();

        // Held open by another process: it cannot be removed, and holds no
        // failure all the same.
        std::fs::write(root.join("failures"), "1").unwrap();
        let held = hold(&root.join("failures"));
        assert!(std::fs::remove_file(root.join("failures")).is_err());
        set_failures(&root, 0).unwrap();
        assert_eq!(failures(&root).unwrap(), 0);
        drop(held);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    // U51k review: a count that could not be read or written made every
    // launch an error, and the broken version stayed for good.
    #[test]
    fn a_broken_version_is_rolled_back_when_its_failures_cannot_be_counted() {
        let root =
            std::env::temp_dir().join(format!("rustnative-update-stuck-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
        for version in ["1.0.0", "2.0.0"] {
            let directory = root.join("versions").join(version);
            std::fs::create_dir_all(&directory).unwrap();
            // It fails without arguments.
            std::fs::write(directory.join("app.exe"), system("findstr.exe")).unwrap();
        }
        std::fs::write(root.join("current"), "2.0.0").unwrap();
        std::fs::write(root.join("previous"), "1.0.0").unwrap();
        std::fs::create_dir(root.join("failures")).unwrap();
        let launcher = Launcher::new(&root, "app.exe");
        let (old, new) = (version("1.0.0"), version("2.0.0"));
        assert_eq!(launcher.launch().unwrap(), Launch::RolledBack { from: new, to: old.clone() });
        // Broken too, and what it would go back to is itself.
        for _ in 0..3 {
            assert_eq!(
                launcher.launch().unwrap(),
                Launch::Ran { version: old.clone(), healthy: false }
            );
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_path_like_version_does_not_parse() {
        // L6-F7: `stage` ran `remove_dir_all` on `versions/<version>`, so a
        // signed `..\..\Documents` deleted outside the installation.
        for text in [r"..\..\escaped", "../escaped", "C:escaped", "1.0.0/.."] {
            assert!(text.parse::<Version>().is_err(), "{text}");
        }
        // The manifest itself is refused (`rustnative-update`'s
        // `malformed_manifests_are_refused`), so `stage` only ever sees a
        // `Version`, which is one path component.
    }

    /// An installation of the test's own, removed when it ends: 2.0.0 is
    /// current and 1.0.0 the version before it, neither with a folder.
    struct Installed(PathBuf);

    impl Installed {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("rustnative-{name}-{}", std::process::id()));
            if root.exists() {
                std::fs::remove_dir_all(&root).unwrap();
            }
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("current"), "2.0.0").unwrap();
            std::fs::write(root.join("previous"), "1.0.0").unwrap();
            Self(root)
        }

        /// Gives `version` a folder, with `program` as its `app.exe`.
        fn unpack(&self, version: &str, program: &str) {
            let folder = self.0.join("versions").join(version);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("app.exe"), system(program)).unwrap();
        }

        fn launch(&self) -> Result<Launch, UpdateError> {
            Launcher::new(&self.0, "app.exe").launch()
        }

        fn current(&self) -> String {
            std::fs::read_to_string(self.0.join("current")).unwrap()
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            #[expect(clippy::let_underscore_must_use, reason = "best-effort cleanup")]
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Branch review U1: every launch was an error, with the version before on
    // the disk, and the application did not start again.
    #[test]
    fn a_version_that_cannot_be_started_gives_way_to_the_one_before_it_at_once() {
        let nothing = |_: &Path| {};
        let no_program = |folder: &Path| std::fs::create_dir_all(folder).unwrap();
        // Windows starts no folder.
        let no_file = |folder: &Path| std::fs::create_dir_all(folder.join("app.exe")).unwrap();
        let broken: [fn(&Path); 3] = [nothing, no_program, no_file];
        for (what, make) in ["no folder", "no program", "not a file"].into_iter().zip(broken) {
            let installed = Installed::new("update-unstartable");
            installed.unpack("1.0.0", "whoami.exe");
            make(&installed.0.join("versions/2.0.0"));
            std::fs::write(installed.0.join("failures"), "1").unwrap();
            let ran = Launch::Ran { version: version("1.0.0"), healthy: true };
            assert_eq!(installed.launch(), Ok(ran.clone()), "{what}");
            assert_eq!(installed.current(), "1.0.0", "{what}");
            assert_eq!(failures(&installed.0).unwrap(), 0, "{what}");
            assert_eq!(installed.launch(), Ok(ran), "{what}, the next time");
        }
    }

    #[test]
    fn why_a_version_did_not_start_is_said_in_the_error_log() {
        const CHILD: &str = "RUSTNATIVE_UPDATE_LOG_CHILD";
        const NAME: &str = "why_a_version_did_not_start_is_said_in_the_error_log";
        // The log is standard error's here, so a process of its own.
        if let Some(root) = std::env::var_os(CHILD) {
            Launcher::new(root, "app.exe").launch().unwrap();
            return;
        }
        let installed = Installed::new("update-said");
        installed.unpack("1.0.0", "whoami.exe");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("update::tests::{NAME}"), "--exact", "--test-threads=1"])
            .env(CHILD, &installed.0)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{said}");
        let line = said.lines().find(|line| line.contains("cannot be started: "));
        let line = line.unwrap_or_else(|| panic!("nothing was said: {said}"));
        let program = Path::new("2.0.0").join("app.exe");
        assert!(line.contains(&program.display().to_string()), "{line}");
        assert!(line.ends_with("; version 1.0.0 runs in its place"), "{line}");
    }

    #[test]
    fn when_neither_version_can_be_started_the_error_names_both() {
        let installed = Installed::new("update-neither");
        std::fs::create_dir_all(installed.0.join("versions/1.0.0/app.exe")).unwrap();
        for _ in 0..2 {
            let Err(UpdateError::Io(error)) = installed.launch() else { panic!("it started") };
            let error = error.to_string();
            let reasons: Vec<&str> = error.split("; ").collect();
            assert_eq!(reasons.len(), 2, "{error}");
            for (reason, version) in reasons.iter().zip(["2.0.0", "1.0.0"]) {
                let program = installed.0.join("versions").join(version).join("app.exe");
                let names = format!("{} cannot be started: ", program.display());
                assert!(reason.strip_prefix(&names).is_some_and(|why| !why.is_empty()), "{error}");
            }
            assert_eq!(installed.current(), "2.0.0", "neither is better");
        }
        // Mended by hand, or once a scanner has let go of it.
        installed.unpack("2.0.0", "whoami.exe");
        let ran = Launch::Ran { version: version("2.0.0"), healthy: true };
        assert_eq!(installed.launch(), Ok(ran));
    }

    #[test]
    fn a_first_version_that_cannot_be_started_says_that_there_is_none_before_it() {
        let installed = Installed::new("update-first");
        for previous in [None, Some("2.0.0")] {
            match previous {
                None => std::fs::remove_file(installed.0.join("previous")).unwrap(),
                Some(same) => std::fs::write(installed.0.join("previous"), same).unwrap(),
            }
            let Err(UpdateError::Io(error)) = installed.launch() else { panic!("it started") };
            let error = error.to_string();
            assert!(error.contains("2.0.0") && error.contains("no version before it"), "{error}");
        }
    }

    // Branch review U2: the version before found the same update again, fetched
    // it, went over to it and came back, for ever.
    #[test]
    fn what_was_rolled_back_is_not_taken_again_and_anything_else_is() {
        let crashes = zip(&[("app.exe", &system("findstr.exe"))]);
        let no_program = zip(&[("other.exe", &system("whoami.exe"))]);
        let no_file = zip(&[("app.exe/readme", b"a folder")]);
        let broken =
            [("crashes", crashes, 2), ("no program", no_program, 1), ("no file", no_file, 1)];
        for (what, package, launches) in broken {
            let installed = Installed::new("update-again");
            let root = &installed.0;
            installed.unpack("1.0.0", "whoami.exe");
            std::fs::write(root.join("current"), "1.0.0").unwrap();
            std::fs::remove_file(root.join("previous")).unwrap();
            let updater = Updater::new(root, APP, &keys(), "1.0.0").unwrap();
            let offered = manifest("2.0.0", &package, 100);
            updater.stage(&verified(&updater, &offered), &package[..]).unwrap();
            updater.activate(&version("2.0.0")).unwrap();
            for _ in 0..launches {
                installed.launch().unwrap();
            }
            assert_eq!(installed.current(), "1.0.0", "{what}: rolled back");

            assert_eq!(updater.check(&offered.sign(&SECRET)), Ok(Decision::RolledBack), "{what}");
            let mut spelled = offered.clone();
            spelled.sha256 = spelled.sha256.to_uppercase();
            assert_eq!(updater.check(&spelled.sign(&SECRET)), Ok(Decision::RolledBack), "{what}");
            let mended = zip(&[("app.exe", &system("whoami.exe"))]);
            for other in ["2.0.0", "2.0.1"] {
                verified(&updater, &manifest(other, &mended, 100));
            }

            // A second one does not make the first forgotten.
            let second = manifest("2.0.1", &package, 100);
            updater.stage(&verified(&updater, &second), &package[..]).unwrap();
            updater.activate(&version("2.0.1")).unwrap();
            for _ in 0..launches {
                installed.launch().unwrap();
            }
            for known in [&offered, &second] {
                let decision = updater.check(&known.sign(&SECRET));
                assert_eq!(decision, Ok(Decision::RolledBack), "{what}: {}", known.version);
            }
        }
    }

    // The review of U2's mend: a good package was refused for good, as its
    // program was damaged later, or held as it was first started.
    #[test]
    fn a_package_that_is_not_to_blame_for_a_rollback_is_taken_again() {
        use std::os::windows::fs::OpenOptionsExt as _;
        for what in ["it ran before", "its program is held"] {
            let installed = Installed::new("update-not-to-blame");
            let root = &installed.0;
            installed.unpack("1.0.0", "whoami.exe");
            std::fs::write(root.join("current"), "1.0.0").unwrap();
            std::fs::remove_file(root.join("previous")).unwrap();
            let updater = Updater::new(root, APP, &keys(), "1.0.0").unwrap();
            let package = zip(&[("app.exe", &system("whoami.exe"))]);
            let offered = manifest("2.0.0", &package, 100);
            updater.stage(&verified(&updater, &offered), &package[..]).unwrap();
            updater.activate(&version("2.0.0")).unwrap();
            let program = root.join("versions/2.0.0/app.exe");
            let held = if what == "it ran before" {
                mark_interactive(root, &version("2.0.0")).unwrap();
                std::fs::remove_file(&program).unwrap();
                None
            } else {
                Some(std::fs::OpenOptions::new().read(true).share_mode(0).open(&program).unwrap())
            };
            let ran = Launch::Ran { version: version("1.0.0"), healthy: true };
            assert_eq!(installed.launch(), Ok(ran), "{what}");
            assert_eq!(installed.current(), "1.0.0", "{what}: rolled back");
            drop(held);

            let again = verified(&updater, &offered);
            updater.stage(&again, &package[..]).unwrap();
            updater.activate(&version("2.0.0")).unwrap();
            let ran = Launch::Ran { version: version("2.0.0"), healthy: true };
            assert_eq!(installed.launch(), Ok(ran), "{what}: and it runs");
        }
    }

    #[test]
    fn staging_keeps_the_running_version_and_the_one_before_it() {
        let installed = Installed::new("update-older");
        let folders = |of: &str| -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(installed.0.join(of))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        for version in ["0.8.0", "0.9.0", "1.0.0", "2.0.0"] {
            installed.unpack(version, "whoami.exe");
        }
        let package = zip(&[("a.txt", b"hello")]);
        let updater = Updater::new(&installed.0, APP, &keys(), "2.0.0").unwrap();
        let stage = |version: &str| {
            let taken = verified(&updater, &manifest(version, &package, 100));
            updater.stage(&taken, &package[..]).unwrap();
        };
        // A pointer that cannot be read says nothing about what is needed.
        std::fs::remove_file(installed.0.join("previous")).unwrap();
        std::fs::create_dir(installed.0.join("previous")).unwrap();
        stage("3.0.0");
        assert_eq!(folders("versions"), ["0.8.0", "0.9.0", "1.0.0", "2.0.0", "3.0.0"]);
        std::fs::remove_dir(installed.0.join("previous")).unwrap();
        std::fs::write(installed.0.join("previous"), "0.9.0").unwrap();
        stage("3.1.0");
        assert_eq!(folders("versions"), ["0.9.0", "2.0.0", "3.0.0", "3.1.0"]);

        // Of a model, the new one and the one it replaces.
        for version in ["1.0.0", "2.0.0", "3.0.0"] {
            let mut offered = manifest(version, &package, 100);
            offered.payload = PayloadKind::Model { name: "ranker".into(), compatible: "2".into() };
            updater.stage(&verified(&updater, &offered), &package[..]).unwrap();
        }
        assert_eq!(folders("models/ranker"), [".lock", "2.0.0", "3.0.0", "current"]);
    }
}
