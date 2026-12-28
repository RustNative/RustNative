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
//!   version is kept. A folder an interrupted update left is in no later
//!   one's way: each unpacks into one of its own, and clears the others' if
//!   it can.
//! - **Automatic rollback.** The [`Launcher`] starts the current version.
//!   A version that fails twice before reaching `interactive` (it calls
//!   [`mark_interactive`] then — Milestone 42's startup phase) is rolled
//!   back to the previous one.
//! - **Pinning.** An installation can be pinned to its version.
//! - **Payloads.** A manifest may carry a model rather than the
//!   application ([`PayloadKind::Model`]), with the application versions it
//!   is compatible with (`C89`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

pub use rustnative_update::{
    Decision, Installation, PayloadKind, TrustedKey, UpdateError, UpdateManifest, VerifiedManifest,
    Version, public_key,
};
use rustnative_update::{read_version_record, write_atomically};

mod folders;

#[allow(clippy::needless_pass_by_value, reason = "used as `map_err(io)`")]
fn io(error: std::io::Error) -> UpdateError {
    UpdateError::Io(error.to_string())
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
        self.installation.check(manifest)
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
        let staged = Self::unpack(&versions, &manifest.version, package);
        folders::clear(&versions);
        let target = staged?;
        if matches!(manifest.payload, PayloadKind::Model { .. }) {
            self.installation.make_model_current(manifest)?;
        }
        Ok(target)
    }

    /// Unpacks `package` as `version` in `versions`, replacing one there.
    fn unpack(versions: &Path, version: &Version, package: &[u8]) -> Result<PathBuf, UpdateError> {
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
/// works, and failures are forgotten.
///
/// # Errors
///
/// The marker cannot be written.
pub fn mark_interactive(root: &Path, version: &Version) -> Result<(), UpdateError> {
    write_atomically(&version_directory(root, version).join(".interactive"), b"")?;
    forget_failures(root);
    Ok(())
}

/// Reads the entries of a stored (uncompressed) ZIP archive — the format
/// `rustnative package` writes. The entries must run up to the central
/// directory (or the end of the archive): anything else there is refused,
/// rather than read as the end of the entries.
fn stored_entries(archive: &[u8]) -> Result<Vec<(String, Vec<u8>)>, UpdateError> {
    let bad = |why: &str| UpdateError::BadPackage(why.to_owned());
    let u16_at =
        |at: usize| archive.get(at..at + 2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
    let u32_at = |at: usize| {
        archive
            .get(at..at + 4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let mut entries = Vec::new();
    let mut at = 0usize;
    while u32_at(at) == Some(0x0403_4b50) {
        let flags = u16_at(at + 6).ok_or_else(|| bad("header"))?;
        if flags & 0x8 != 0 {
            // L6-F7: its sizes follow the data, so the header's are zero.
            return Err(bad("an entry with a data descriptor"));
        }
        let method = u16_at(at + 8).ok_or_else(|| bad("header"))?;
        if method != 0 {
            return Err(bad("only stored entries are read"));
        }
        let size = usize::try_from(u32_at(at + 18).ok_or_else(|| bad("size"))?)
            .map_err(|_| bad("size"))?;
        let name_length = usize::from(u16_at(at + 26).ok_or_else(|| bad("name"))?);
        let extra_length = usize::from(u16_at(at + 28).ok_or_else(|| bad("extra"))?);
        let name_start = at + 30;
        let data_start = name_start + name_length + extra_length;
        let name = String::from_utf8(
            archive.get(name_start..name_start + name_length).ok_or_else(|| bad("name"))?.to_vec(),
        )
        .map_err(|_| bad("name"))?;
        let data =
            archive.get(data_start..data_start + size).ok_or_else(|| bad("truncated"))?.to_vec();
        if !name.ends_with('/') {
            entries.push((name, data));
        }
        at = data_start + size;
    }
    match u32_at(at) {
        // The central directory, or the end record of an empty archive.
        Some(0x0201_4b50 | 0x0605_4b50) => Ok(entries),
        None if at == archive.len() => Ok(entries),
        _ => Err(bad("the entries do not end at the central directory")),
    }
}

/// Starts the current version's `exe` under `root` and watches it: a
/// version that fails twice before reaching `interactive` is rolled back.
pub struct Launcher {
    root: PathBuf,
    exe: String,
}

/// What a launch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// It ran; its exit status's success.
    Ran {
        /// Which version.
        version: Version,
        /// Whether it exited successfully or reached `interactive`.
        healthy: bool,
    },
    /// It failed twice and was rolled back to `to`.
    RolledBack {
        /// The failed version.
        from: Version,
        /// The one restored.
        to: Version,
    },
}

impl Launcher {
    /// A launcher for `exe` in each version directory under `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, exe: &str) -> Self {
        Self { root: root.into(), exe: exe.to_owned() }
    }

    /// Runs the current version once.
    ///
    /// # Errors
    ///
    /// There is no current version, or it cannot be started.
    pub fn launch(&self) -> Result<Launch, UpdateError> {
        let version = read_version(&self.root, "current")?
            .ok_or_else(|| UpdateError::Io("no version is current".to_owned()))?;
        let directory = version_directory(&self.root, &version);
        let status: ExitStatus = std::process::Command::new(directory.join(&self.exe))
            .current_dir(&directory)
            .env("RUSTNATIVE_UPDATE_ROOT", &self.root)
            .env("RUSTNATIVE_VERSION", version.as_str())
            .status()
            .map_err(io)?;
        let healthy = status.success() || directory.join(".interactive").exists();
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
                write_atomically(&self.root.join("current"), previous.as_str().as_bytes())?;
                forget_failures(&self.root);
                return Ok(Launch::RolledBack { from: version, to: previous });
            }
        }
        Ok(Launch::Ran { version, healthy })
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
            std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name()).collect()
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

    #[test]
    fn an_archive_the_reader_cannot_follow_is_refused() {
        // L6-F7: an entry with a data descriptor has zero sizes in its
        // header, so it read as empty and the rest of the archive was
        // silently dropped.
        let mut descriptor = Vec::new();
        descriptor.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        descriptor.extend_from_slice(&[20, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
        descriptor.extend_from_slice(&[0; 12]);
        descriptor.extend_from_slice(&5u16.to_le_bytes());
        descriptor.extend_from_slice(&0u16.to_le_bytes());
        descriptor.extend_from_slice(b"a.txt");
        descriptor.extend_from_slice(b"hello");
        assert!(matches!(stored_entries(&descriptor), Err(UpdateError::BadPackage(_))));
        let mut trailing = zip(&[("a.txt", b"hello")]);
        trailing.truncate(trailing.len() - 22);
        trailing.extend_from_slice(b"junk");
        assert!(matches!(stored_entries(&trailing), Err(UpdateError::BadPackage(_))));
        assert_eq!(
            stored_entries(&zip(&[("a.txt", b"hello")])),
            Ok(vec![("a.txt".to_owned(), b"hello".to_vec())])
        );
    }
}
