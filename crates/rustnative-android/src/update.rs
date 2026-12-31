//! Updates on Android (`PLAN.md` Milestone 50; `docs/deploy/update-rules.md`).
//!
//! Who may update an Android application depends on where it came from:
//!
//! - **Installed from Google Play:** Play updates it, and Play's policy
//!   forbids an application updating its own code any other way.
//!   `AndroidUpdater::install` refuses (`UpdateError::Forbidden`); model
//!   and data payloads ([`PayloadKind::Model`]) are still allowed — they
//!   are data, not code.
//! - **Sideloaded** (an APK from the publisher's site, an enterprise
//!   channel): the application may offer its own update through the system
//!   package installer. The person confirms it in the system's dialog;
//!   Android checks the new APK is signed with the same key before
//!   replacing the application.
//!
//! The manifest, its signature, and the decision about it are
//! `rustnative_update`'s, shared with every self-updating host; this module
//! holds only how Android installs what was decided. No test installs a
//! signed update: the system's dialog needs a person (OWED.md, U44).

use std::io::Read;
use std::path::PathBuf;

use rustnative_update::write_atomically;
pub use rustnative_update::{
    Decision, Installation, PayloadKind, TrustedKey, UpdateError, UpdateManifest, VerifiedManifest,
    Version, public_key,
};

fn io(error: std::io::Error) -> UpdateError {
    UpdateError::Io(error.into())
}

/// An installation's updater.
#[derive(Debug)]
pub struct AndroidUpdater {
    installation: Installation,
}

impl AndroidUpdater {
    /// The updater for application `app` keeping its records under `root`
    /// (on a device, `AndroidUpdater::for_application`), running version
    /// `current`, trusting `keys`.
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

    /// The updater for this application (`app`, its package name), its
    /// records in `getFilesDir()/rustnative/update`.
    ///
    /// # Errors
    ///
    /// As [`Installation::new`], or there is no files directory.
    #[cfg(target_os = "android")]
    pub fn for_application(
        app: &str,
        keys: &[TrustedKey],
        current: &str,
    ) -> Result<Self, UpdateError> {
        let files = crate::services::files_dir().map_err(|error| UpdateError::Io(error.into()))?;
        Self::new(files.join("rustnative").join("update"), app, keys, current)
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

    /// Reads a model payload from `download` (stopped one byte past the
    /// signed size), verifies it against its manifest, and makes it
    /// current: `models/<name>/<version>`, returned, with
    /// `models/<name>/current` naming it.
    ///
    /// # Errors
    ///
    /// The manifest is not a model's, as [`Installation::read_package`]
    /// (another installation checked it, or the size or digest does not
    /// match), or the files cannot be written.
    pub fn stage_model(
        &self,
        manifest: &VerifiedManifest,
        download: impl Read,
    ) -> Result<PathBuf, UpdateError> {
        let PayloadKind::Model { name, .. } = &manifest.payload else {
            return Err(UpdateError::BadManifest("not a model payload".to_owned()));
        };
        let payload = self.installation.read_package(manifest, download)?;
        // L6-F34: the name and the strict version are each one component.
        let models = self.installation.model_directory(name)?;
        std::fs::create_dir_all(&models).map_err(io)?;
        let target = models.join(manifest.version.as_str());
        write_atomically(&target, &payload)?;
        self.installation.make_model_current(manifest)?;
        Ok(target)
    }

    /// Reads an application update's APK from `download` (stopped one byte
    /// past the signed size), verifies it, and installs it through the
    /// system package installer, which asks the person to confirm. The
    /// application declares `android.permission.REQUEST_INSTALL_PACKAGES`,
    /// and the person allows "install unknown apps" for it the first time.
    ///
    /// It returns when the installer has answered, so it waits for the
    /// person: call it on a thread of its own, never the main one. The
    /// question is shown while the application is in front: at once, or
    /// when the person comes back to it. A person who declines ends the
    /// wait, and one who has not answered 10 minutes after the package was
    /// handed over ends it too: the update is withdrawn, and `install`
    /// returns an error; ask again when it suits them. A question that was
    /// lost, as when the person left through the launcher, is asked again
    /// a few seconds after they are back.
    ///
    /// That error does not prove that the update was not installed: a
    /// person who confirms in the last moment may have set the system to
    /// work, which then finishes. Compare the version that runs next before
    /// offering the update again.
    ///
    /// Before it opens a session of its own, `install` ends the
    /// application's other ones that would replace the application itself,
    /// also those its own Java code, or another process of it, opened: let
    /// this alone install its updates. An update whose
    /// process ended is withdrawn when its question arrives, or by the next
    /// `install`.
    ///
    /// `Ok` means installed — and since Android ends an application it
    /// replaces, a successful update usually ends the process first
    /// (L6-F59).
    ///
    /// # Errors
    ///
    /// The installation came from Google Play ([`UpdateError::Forbidden`]),
    /// or whether it did could not be found out ([`UpdateError::Io`],
    /// saying why), as [`Installation::read_package`], or the update was not installed
    /// ([`UpdateError::Io`], saying why: declined, not confirmed in
    /// time, blocked, invalid, called on the main thread, …).
    #[cfg(target_os = "android")]
    pub fn install(
        &self,
        manifest: &VerifiedManifest,
        download: impl Read,
    ) -> Result<(), UpdateError> {
        if !matches!(manifest.payload, PayloadKind::Application) {
            return Err(UpdateError::BadManifest("not an application update".to_owned()));
        }
        if from_play()? {
            return Err(UpdateError::Forbidden);
        }
        let apk = self.installation.read_package(manifest, download)?;
        let message = crate::jni_host::call_static(
            crate::jni_host::Class::Services,
            "installPackage",
            "([B)Ljava/lang/String;",
            &[crate::jni_host::Arg::Bytes(&apk)],
        )
        .map_err(|error| UpdateError::Io(error.into()))?
        .string();
        message.map_or(Ok(()), |message| Err(UpdateError::Io(message.into())))
    }
}

/// Whether this installation came from Google Play. One whose installer
/// Android names nobody for, as for an APK installed over USB, did not.
///
/// # Errors
///
/// Android did not say who installed it: that is neither yes nor no
/// ([`UpdateError::Io`], saying why).
#[cfg(target_os = "android")]
pub fn from_play() -> Result<bool, UpdateError> {
    let installer = crate::jni_host::call_static(
        crate::jni_host::Class::Services,
        "installer",
        "()Ljava/lang/String;",
        &[],
    )
    .map_err(|error| {
        let said = format!("it is not known who installed the application: {error}");
        UpdateError::Io(rustnative_core::ServiceError::new(said).with_source(error).into())
    })?;
    Ok(installer.string().is_some_and(|installer| installer == "com.android.vending"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: [u8; 32] = [7; 32];
    const APP: &str = "dev.example";

    fn signed(version: &str, payload: PayloadKind, body: &[u8], rollout: u8) -> Vec<u8> {
        UpdateManifest {
            app: APP.into(),
            version: version.parse().expect("a version"),
            url: "https://example.com/x".into(),
            sha256: rustnative_update::sha256_hex(body),
            size: u64::try_from(body.len()).expect("a size"),
            rollout,
            payload,
            expires: u64::MAX,
        }
        .sign(&SECRET)
    }

    fn installed(name: &str, current: &str) -> AndroidUpdater {
        let directory = std::env::temp_dir()
            .join(format!("rustnative-android-update-{name}-{}", std::process::id()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
        let keys = [TrustedKey::new(&public_key(&SECRET)).expect("a key")];
        AndroidUpdater::new(directory, APP, &keys, current).expect("an updater")
    }

    #[test]
    fn a_signed_newer_manifest_is_taken_and_a_tampered_one_refused() {
        let manifest = signed("1.1.0", PayloadKind::Application, b"apk", 100);
        let updater = installed("take", "1.0.0");
        assert!(matches!(updater.check(&manifest), Ok(Decision::Update(_))));
        let tampered = String::from_utf8_lossy(&manifest).replace("1.1.0", "9.9.9");
        assert_eq!(updater.check(tampered.as_bytes()), Err(UpdateError::BadSignature));
        let zero = signed("1.1.0", PayloadKind::Application, b"apk", 0);
        assert_eq!(updater.check(&zero), Ok(Decision::NotYetRolledOut));
        assert!(
            matches!(
                installed("older", "1.2.0").check(&manifest),
                Err(UpdateError::Downgrade { .. })
            ),
            "a signed older version is refused"
        );
        updater.pin(true).expect("pinned");
        assert_eq!(updater.check(&manifest), Ok(Decision::Pinned));
    }

    #[test]
    fn a_model_is_verified_staged_and_made_current() {
        let model = PayloadKind::Model { name: "words".into(), compatible: "1.0".into() };
        let envelope = signed("3.0.0", model, b"weights", 100);
        let updater = installed("model", "1.0.4");
        let Ok(Decision::Update(manifest)) = updater.check(&envelope) else { panic!("an update") };
        assert_eq!(updater.stage_model(&manifest, &b"weightz"[..]), Err(UpdateError::BadDigest));
        // U08 review I1: an endless download stops one past the signed size.
        assert_eq!(
            updater.stage_model(&manifest, std::io::repeat(b'x')),
            Err(UpdateError::WrongSize { expected: 7, found: 8 })
        );
        let staged = updater.stage_model(&manifest, &b"weights"[..]).expect("staged");
        assert!(staged.with_file_name(".lock").exists(), "made current in its turn");
        assert_eq!(std::fs::read(staged).ok().as_deref(), Some(&b"weights"[..]));
        assert_eq!(updater.check(&envelope), Ok(Decision::UpToDate));
        assert_eq!(installed("model2", "1.1.0").check(&envelope), Ok(Decision::Incompatible));
    }
}
