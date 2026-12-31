//! One refusal per `UpdateError` variant the shared crate can produce, and
//! the decisions around them (L5-F5, L5-F6, L5-F8, L5-F9, L5-F10).
//! `BadPackage` is the hosts' (`rustnative-windows` `update` tests);
//! `Forbidden` needs an Android device installed from Google Play.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signer as _, SigningKey};
use rustnative_update::{
    Decision, Installation, PayloadKind, TrustedKey, UpdateError, UpdateManifest, VerifiedManifest,
    Version, public_key, sha256_hex,
};

const SECRET: [u8; 32] = [7; 32];
const NEXT: [u8; 32] = [8; 32];
const NOW: u64 = 1_800_000_000;
const APP: &str = "dev.example.notes";

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn manifest(version: &str) -> UpdateManifest {
    UpdateManifest {
        app: APP.into(),
        version: version.parse().unwrap(),
        url: "https://example.com/notes.zip".into(),
        sha256: sha256_hex(b"package"),
        size: 7,
        rollout: 100,
        payload: PayloadKind::Application,
        expires: NOW + 3600,
    }
}

fn model(version: &str, name: &str, compatible: &str) -> UpdateManifest {
    let mut model = manifest(version);
    model.payload = PayloadKind::Model { name: name.into(), compatible: compatible.into() };
    model
}

/// Signs `manifest` after `edit` changes its JSON, for fields the typed
/// manifest cannot hold.
fn signed_with(manifest: &UpdateManifest, edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
    let mut json = serde_json::to_value(manifest).unwrap();
    json["format"] = 3.into();
    edit(&mut json);
    let text = json.to_string();
    let signature = SigningKey::from_bytes(&SECRET).sign(text.as_bytes()).to_bytes();
    let signature = signature.iter().fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(out, "{byte:02x}");
        out
    });
    serde_json::to_vec(&serde_json::json!({ "manifest": text, "signature": signature })).unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("rustnative-update-{name}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    directory
}

fn key(secret: &[u8; 32]) -> TrustedKey {
    TrustedKey::new(&public_key(secret)).unwrap()
}

fn installation(name: &str, current: &str) -> Installation {
    Installation::new(scratch(name), APP, &[key(&SECRET)], current).unwrap()
}

fn taken(here: &Installation, envelope: &[u8]) -> VerifiedManifest {
    match here.check_at(envelope, at(NOW)) {
        Ok(Decision::Update(manifest)) => *manifest,
        other => panic!("not an update: {other:?}"),
    }
}

#[test]
fn a_tampered_manifest_or_a_key_that_is_not_a_key_is_a_bad_signature() {
    let here = installation("tampered", "1.0.0");
    let tampered = String::from_utf8(manifest("1.1.0").sign(&SECRET))
        .unwrap()
        .replace("example.com", "evil.example");
    assert_eq!(here.check_at(tampered.as_bytes(), at(NOW)), Err(UpdateError::BadSignature));
    assert_eq!(TrustedKey::new("not hex").err(), Some(UpdateError::BadSignature));
    assert_eq!(
        Installation::new(scratch("no-keys"), APP, &[], "1.0.0").err(),
        Some(UpdateError::BadSignature),
        "an installation trusting no key could take nothing"
    );
}

#[test]
fn a_manifest_signed_by_a_retired_key_is_refused_after_its_retirement() {
    // L5-F8: the release that rotates trusts both keys, the old one until
    // its retirement.
    let retired = NOW + 60;
    let keys = [key(&SECRET).not_after(retired), key(&NEXT)];
    let here = Installation::new(scratch("rotation"), APP, &keys, "1.0.0").unwrap();
    let old = manifest("1.1.0").sign(&SECRET);
    let new = manifest("1.1.0").sign(&NEXT);
    assert!(matches!(here.check_at(&old, at(NOW)), Ok(Decision::Update(_))));
    assert!(matches!(here.check_at(&new, at(NOW)), Ok(Decision::Update(_))));
    assert_eq!(here.check_at(&old, at(retired)), Err(UpdateError::BadSignature));
    assert!(matches!(here.check_at(&new, at(retired)), Ok(Decision::Update(_))));
    // A key no longer listed (revoked) signs nothing.
    let revoked = Installation::new(scratch("revoked"), APP, &[key(&NEXT)], "1.0.0").unwrap();
    assert_eq!(revoked.check_at(&old, at(NOW)), Err(UpdateError::BadSignature));
}

#[test]
fn a_package_that_is_not_the_manifests_is_a_bad_digest() {
    let here = installation("digest", "1.0.0");
    let taken = taken(&here, &manifest("1.1.0").sign(&SECRET));
    assert_eq!(taken.verify_package(b"pickage"), Err(UpdateError::BadDigest));
    assert_eq!(taken.verify_package(b"package"), Ok(()));
}

#[test]
fn a_download_longer_than_the_signed_size_is_stopped() {
    let here = installation("size", "1.0.0");
    let taken = taken(&here, &manifest("1.1.0").sign(&SECRET));
    // An endless download is cut off one byte past the signed size.
    assert_eq!(
        taken.read_package(std::io::repeat(b'x')),
        Err(UpdateError::WrongSize { expected: 7, found: 8 })
    );
    assert_eq!(
        taken.read_package(&b"pack"[..]),
        Err(UpdateError::WrongSize { expected: 7, found: 4 })
    );
    assert_eq!(taken.read_package(&b"package"[..]).as_deref(), Ok(&b"package"[..]));
}

#[test]
fn malformed_manifests_are_refused() {
    let here = installation("malformed", "1.0.0");
    let refused = |envelope: &[u8]| {
        let result = here.check_at(envelope, at(NOW));
        assert!(matches!(result, Err(UpdateError::BadManifest(_))), "{result:?}");
    };
    refused(b"not json");
    // L5-F5: each of these used to be read as some other version.
    for version in ["v2.0.0", "1.2.x", "01.0.0", "1.0.123456789012345678901", "1.2", r"..\x"] {
        refused(&signed_with(&manifest("1.1.0"), |json| json["version"] = version.into()));
    }
    refused(&signed_with(&manifest("1.1.0"), |json| json["sha256"] = "abc".into()));
    refused(&signed_with(&manifest("1.1.0"), |json| json["rollout"] = 101.into()));
    refused(&signed_with(&manifest("1.1.0"), |json| {
        json.as_object_mut().unwrap().remove("size");
    }));
    // L5-F9: a model name is one directory below `models/`.
    // U08 review M3: nor a Windows device name, a trailing `.`, a space.
    for name in [
        "../../escaped",
        "..",
        "",
        r"a\b",
        "a/b",
        "C:x",
        ".hidden",
        "CON",
        "nul.bin",
        "com1",
        "Lpt9.x",
        "aux",
        "ranker.",
        "ranker ",
    ] {
        refused(&model("2.0.0", name, "1.0").sign(&SECRET));
    }
    for compatible in ["1.x", "+1", "01", "", "1."] {
        refused(&model("2.0.0", "ranker", compatible).sign(&SECRET));
    }
    assert!(matches!(here.model_directory("../escaped"), Err(UpdateError::BadManifest(_))));
    for name in ["ranker", "ranker.v2", "console", "com10", "nullable", "lpt"] {
        assert!(here.model_directory(name).is_ok(), "{name}");
    }
}

#[test]
fn a_refused_update_says_why() {
    let version = |text: &str| text.parse::<Version>();
    assert_eq!(version("1.3.0-beta.1+b7").unwrap().to_string(), "1.3.0-beta.1+b7");
    assert_eq!(
        version("v1").unwrap_err().to_string(),
        "\"v1\" is not a Semantic Versioning 2.0.0 version"
    );
    let size = |found| UpdateError::WrongSize { expected: 7, found }.to_string();
    assert_eq!(size(8), "the package is longer than the 7 bytes its manifest signs");
    assert_eq!(size(4), "the package is 4 bytes, not the 7 its manifest signs");
}

#[test]
fn a_running_version_that_is_not_semver_is_refused() {
    for current in ["v1.0.0", "1.0", ""] {
        assert!(
            matches!(
                Installation::new(scratch("current"), APP, &[key(&SECRET)], current),
                Err(UpdateError::BadVersion(_))
            ),
            "{current:?}"
        );
    }
}

#[test]
fn another_applications_manifest_is_refused() {
    let here = installation("other", "1.0.0");
    let mut other = manifest("1.1.0");
    other.app = "dev.example.other".into();
    assert!(matches!(
        here.check_at(&other.sign(&SECRET), at(NOW)),
        Err(UpdateError::WrongApplication { .. })
    ));
}

#[test]
fn an_expired_manifest_is_refused() {
    let here = installation("expired", "1.0.0");
    let signed = manifest("1.1.0").sign(&SECRET);
    assert_eq!(here.check_at(&signed, at(NOW + 3600)), Err(UpdateError::Expired));
}

#[test]
fn a_signed_older_version_is_refused() {
    let here = installation("downgrade", "1.2.0");
    assert_eq!(
        here.check_at(&manifest("1.1.0").sign(&SECRET), at(NOW)),
        Err(UpdateError::Downgrade { installed: "1.2.0".into(), offered: "1.1.0".into() })
    );
    assert_eq!(here.check_at(&manifest("1.2.0").sign(&SECRET), at(NOW)), Ok(Decision::UpToDate));
    assert_eq!(
        here.check_at(&manifest("1.2.0+rebuilt").sign(&SECRET), at(NOW)),
        Ok(Decision::UpToDate),
        "build metadata is not a newer version"
    );
}

#[test]
fn an_older_model_is_refused_and_a_newer_one_taken() {
    let here = installation("model-downgrade", "1.0.4");
    let directory = here.model_directory("ranker").unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("current"), "2.0.0").unwrap();
    assert!(matches!(
        here.check_at(&model("1.0.0", "ranker", "1.0").sign(&SECRET), at(NOW)),
        Err(UpdateError::Downgrade { .. })
    ));
    assert!(matches!(
        here.check_at(&model("3.0.0", "ranker", "1.0").sign(&SECRET), at(NOW)),
        Ok(Decision::Update(_))
    ));
}

#[test]
fn a_model_recorded_before_strict_versions_keeps_updating() {
    // U08 review I2: format version 1 wrote any string as a model's
    // `current` (the frozen record `fixtures/records/v1/current` is `2`).
    // It is read once as `2.0.0`, its entry renamed, and rewritten.
    let here = installation("model-legacy", "1.0.4");
    let directory = here.model_directory("ranker").unwrap();
    std::fs::create_dir_all(directory.join("2")).unwrap();
    std::fs::write(directory.join("current"), include_bytes!("fixtures/records/v1/current"))
        .unwrap();
    let offer =
        |version: &str| here.check_at(&model(version, "ranker", "1.0").sign(&SECRET), at(NOW));
    assert_eq!(offer("2.0.0"), Ok(Decision::UpToDate));
    assert!(matches!(offer("1.0.0"), Err(UpdateError::Downgrade { .. })));
    assert!(matches!(offer("3.0.0"), Ok(Decision::Update(_))));
    assert_eq!(std::fs::read_to_string(directory.join("current")).unwrap(), "2.0.0");
    assert!(directory.join("2.0.0").is_dir() && !directory.join("2").exists());
    // Text with no version in it sorts below every real version, so what lies
    // beside it is the floor.
    std::fs::write(directory.join("current"), "garbage").unwrap();
    assert!(matches!(offer("0.0.1"), Err(UpdateError::Downgrade { .. })));
    std::fs::remove_dir_all(directory.join("2.0.0")).unwrap();
    assert!(matches!(offer("0.0.1"), Ok(Decision::Update(_))));
}

#[test]
fn legacy_versions_map_to_strict_ones() {
    for (legacy, strict) in [
        ("2", "2.0.0"),
        ("1.2", "1.2.0"),
        ("v1.3.0", "1.3.0"),
        ("01.2", "1.2.0"),
        ("1.2-beta.1", "1.2.0-beta.1"),
        ("1.0.0+7", "1.0.0+7"),
        (" 3 \n", "3.0.0"),
    ] {
        assert_eq!(rustnative_update::Version::from_legacy(legacy).as_str(), strict, "{legacy:?}");
    }
    let lowest: rustnative_update::Version = "0.0.0".parse().unwrap();
    for legacy in ["garbage", "", "1..2", "1.2.3.4", "1.0 beta"] {
        let mapped = rustnative_update::Version::from_legacy(legacy);
        assert!(mapped.precedence(&lowest).is_lt(), "{legacy:?}: {mapped}");
    }
}

#[test]
fn a_model_current_read_error_is_an_error_not_version_zero() {
    // L5-F6: a `current` that cannot be read used to be "0", so any older
    // signed model became an update.
    let here = installation("model-read", "1.0.0");
    std::fs::create_dir_all(here.model_directory("ranker").unwrap().join("current")).unwrap();
    let error = here.check_at(&model("2.0.0", "ranker", "1.0").sign(&SECRET), at(NOW));
    let error = error.unwrap_err();
    assert!(matches!(error, UpdateError::Io(_)), "{error}");
    // ERR-1: what the system said is still there.
    let mut cause = std::error::Error::source(&error);
    while let Some(next) = cause.and_then(std::error::Error::source) {
        cause = Some(next);
    }
    assert!(cause.is_some_and(<dyn std::error::Error>::is::<std::io::Error>), "{error:?}");
}

#[test]
fn a_model_without_its_current_is_not_downgraded() {
    // L5-F6: with `current` gone, any older signed model was an update, though
    // the newer ones were still there.
    let here = installation("model-gone", "1.0.0");
    let directory = here.model_directory("ranker").unwrap();
    let offer = |version: &str| {
        here.check_at(&model(version, "ranker", "1.0").sign(&SECRET), at(NOW)).map(|decision| {
            let Decision::Update(taken) = decision else { panic!("{version}: {decision:?}") };
            taken
        })
    };
    // Checked before anything was installed, and staged after.
    let old = offer("1.0.0").unwrap();
    // As numbers, not as text: 10 is above 9. A model is a folder on Windows
    // and a file on Android, and neither what an interrupted update left nor
    // another file is a version.
    std::fs::create_dir_all(directory.join("9.0.0")).unwrap();
    std::fs::write(directory.join("10.0.0"), b"").unwrap();
    std::fs::create_dir(directory.join(".11.0.0~7-0.new")).unwrap();
    std::fs::write(directory.join("notes.txt"), b"").unwrap();
    let refused = |offered: &str| {
        Err(UpdateError::Downgrade { installed: "10.0.0".into(), offered: offered.into() })
    };
    assert_eq!(offer("9.5.0"), refused("9.5.0"));
    let mut download = &b"package"[..];
    assert_eq!(here.read_package(&old, &mut download), refused("1.0.0").map(|_| Vec::new()));
    assert_eq!(download, b"package", "nothing is downloaded to be refused");
    // The newest puts the record right again, and a newer one is an update.
    assert!(offer("10.0.0").is_ok() && offer("10.0.1").is_ok());
    // An older `current` lowers nothing either.
    std::fs::write(directory.join("current"), "9.0.0").unwrap();
    assert_eq!(offer("9.5.0"), refused("9.5.0"));
    assert!(offer("10.0.0").is_ok(), "an update that was interrupted before `current`");
    // One recorded before strict versions, whose record is gone, counts as well.
    std::fs::remove_file(directory.join("current")).unwrap();
    std::fs::rename(directory.join("10.0.0"), directory.join("v10")).unwrap();
    assert_eq!(offer("9.5.0"), refused("9.5.0"));
}

/// A download that takes so long that another update is staged meanwhile.
struct Slow<'a> {
    package: &'a [u8],
    meanwhile: PathBuf,
}

impl std::io::Read for Slow<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        std::fs::create_dir_all(&self.meanwhile)?;
        self.package.read(buffer)
    }
}

/// L5-F6: the floor was looked at only before the download.
#[test]
fn a_model_staged_during_a_download_is_not_downgraded() {
    let here = installation("model-meanwhile", "1.0.0");
    let old = taken(&here, &model("9.0.0", "ranker", "1.0").sign(&SECRET));
    let meanwhile = here.model_directory("ranker").unwrap().join("10.0.0");
    assert_eq!(
        here.read_package(&old, Slow { package: b"package", meanwhile }),
        Err(UpdateError::Downgrade { installed: "10.0.0".into(), offered: "9.0.0".into() })
    );
}

/// L5-F6: of two that are staged at the same time, the older could be the last
/// to write `current`. The one that waits for its turn looks after the other's.
#[test]
fn a_model_that_waited_for_a_newer_one_is_not_made_current() {
    let here = installation("model-turn", "1.0.0");
    let offer = |version: &str| taken(&here, &model(version, "ranker", "1.0").sign(&SECRET));
    let (old, new) = (offer("9.0.0"), offer("10.0.0"));
    let directory = here.model_directory("ranker").unwrap();
    std::fs::create_dir_all(directory.join("9.0.0")).unwrap();
    let turn = rustnative_core::fs::try_lock(&directory.join(".lock")).unwrap().unwrap();
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| answer.send(here.make_model_current(&old)).unwrap());
        let early = answered.recv_timeout(Duration::from_millis(200));
        assert!(early.is_err(), "it waits for its turn: {early:?}");
        std::fs::create_dir(directory.join("10.0.0")).unwrap();
        std::fs::write(directory.join("current"), "10.0.0").unwrap();
        drop(turn);
        assert_eq!(
            answered.recv().unwrap(),
            Err(UpdateError::Downgrade { installed: "10.0.0".into(), offered: "9.0.0".into() })
        );
    });
    let current = || std::fs::read_to_string(directory.join("current")).unwrap();
    assert_eq!(current(), "10.0.0");
    // And with no one before it, the newest is made current.
    std::fs::remove_file(directory.join("current")).unwrap();
    assert_eq!(here.make_model_current(&new), Ok(()));
    assert_eq!(current(), "10.0.0");
    let application = taken(&here, &manifest("1.1.0").sign(&SECRET));
    assert!(matches!(here.make_model_current(&application), Err(UpdateError::BadManifest(_))));
}

/// A folder that cannot be listed says nothing of what is in it, and a version
/// in it that cannot be opened is there all the same.
#[cfg(unix)]
#[test]
fn a_model_folder_that_cannot_be_read_lowers_nothing() {
    use std::os::unix::fs::PermissionsExt as _;
    let here = installation("model-closed", "1.0.0");
    let directory = here.model_directory("ranker").unwrap();
    std::fs::create_dir_all(directory.join("2.0.0")).unwrap();
    let mode = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let offer = || here.check_at(&model("1.0.0", "ranker", "1.0").sign(&SECRET), at(NOW));
    mode(&directory.join("2.0.0"), 0o000);
    assert!(matches!(offer(), Err(UpdateError::Downgrade { .. })));
    // To pass through, not to list.
    mode(&directory, 0o100);
    let listed = std::fs::read_dir(&directory).is_ok();
    let offered = offer();
    mode(&directory, 0o700);
    // The superuser reads it anyway.
    assert!(
        if listed {
            matches!(offered, Err(UpdateError::Downgrade { .. }))
        } else {
            matches!(offered, Err(UpdateError::Io(_)))
        },
        "{offered:?}"
    );
}

#[test]
fn a_model_fits_only_the_application_versions_it_names() {
    let here = installation("fits", "1.20.0");
    assert_eq!(
        here.check_at(&model("2.0.0", "ranker", "1.2").sign(&SECRET), at(NOW)),
        Ok(Decision::Incompatible),
        "1.2 is not 1.20"
    );
    for compatible in ["1", "1.20", "1.20.0"] {
        assert!(
            matches!(
                here.check_at(&model("2.0.0", "ranker", compatible).sign(&SECRET), at(NOW)),
                Ok(Decision::Update(_))
            ),
            "{compatible}"
        );
    }
}

#[test]
fn rollout_and_pinning_decide() {
    let here = installation("decide", "1.0.0");
    let mut held = manifest("1.1.0");
    held.rollout = 0;
    assert_eq!(here.check_at(&held.sign(&SECRET), at(NOW)), Ok(Decision::NotYetRolledOut));
    here.pin(true).unwrap();
    assert_eq!(here.check_at(&manifest("1.1.0").sign(&SECRET), at(NOW)), Ok(Decision::Pinned));
    here.pin(false).unwrap();
    here.pin(false).unwrap();
    assert!(matches!(
        here.check_at(&manifest("1.1.0").sign(&SECRET), at(NOW)),
        Ok(Decision::Update(_))
    ));
}

#[test]
fn a_pin_that_cannot_be_released_is_an_error() {
    let here = installation("stuck-pin", "1.0.0");
    // No file, so it is not removed as one.
    std::fs::create_dir_all(here.root().join("pinned")).unwrap();
    assert!(matches!(here.pin(false), Err(UpdateError::Io(_))));
}

// It would have another bucket after each time its disk failed.
#[cfg(unix)]
#[test]
fn an_installation_id_that_cannot_be_read_is_an_error_and_stays() {
    use std::os::unix::fs::PermissionsExt as _;
    let here = installation("unread-id", "1.0.0");
    std::fs::create_dir_all(here.root()).unwrap();
    let path = here.root().join("installation-id");
    std::fs::write(&path, "142").unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o000);
    // The superuser reads it anyway.
    let read = std::fs::read(&path).is_ok();
    let bucket = here.bucket();
    mode(0o600);
    assert!(if read { bucket == Ok(42) } else { matches!(bucket, Err(UpdateError::Io(_))) });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "142");
}

#[test]
fn a_pin_lapses_once_another_version_runs() {
    // L5-F10: the pin names the version it holds.
    let root = scratch("pin");
    Installation::new(&root, APP, &[key(&SECRET)], "1.0.0").unwrap().pin(true).unwrap();
    let updated = Installation::new(&root, APP, &[key(&SECRET)], "1.1.0").unwrap();
    assert!(matches!(
        updated.check_at(&manifest("1.2.0").sign(&SECRET), at(NOW)),
        Ok(Decision::Update(_))
    ));
}

#[test]
fn a_corrupt_installation_id_is_replaced_not_read_as_bucket_zero() {
    // L5-F10.
    let here = installation("corrupt-id", "1.0.0");
    std::fs::create_dir_all(here.root()).unwrap();
    std::fs::write(here.root().join("installation-id"), "garbage").unwrap();
    let bucket = here.bucket().unwrap();
    let id = std::fs::read_to_string(here.root().join("installation-id")).unwrap();
    assert_eq!(u64::from(bucket), id.trim().parse::<u64>().unwrap() % 100);
    assert_eq!(here.bucket().unwrap(), bucket, "and kept");
    // U08 review M4: nor is an id that is not text a permanent `Io`.
    std::fs::write(here.root().join("installation-id"), [0xff, 0xfe, 0x00]).unwrap();
    assert!(here.bucket().is_ok());
    assert!(std::fs::read_to_string(here.root().join("installation-id")).is_ok());
}

#[test]
fn a_package_is_read_only_by_the_installation_that_checked_it() {
    // U08 review M1: another installation, or another running version,
    // cannot stage what this one checked.
    let root = scratch("bound");
    let here = Installation::new(&root, APP, &[key(&SECRET)], "1.0.0").unwrap();
    let taken = taken(&here, &manifest("1.1.0").sign(&SECRET));
    let elsewhere =
        Installation::new(scratch("bound-other"), APP, &[key(&SECRET)], "1.0.0").unwrap();
    let older = Installation::new(&root, APP, &[key(&SECRET)], "0.9.0").unwrap();
    for stranger in [&elsewhere, &older] {
        assert!(matches!(
            stranger.read_package(&taken, &b"package"[..]),
            Err(UpdateError::BadManifest(_))
        ));
        assert!(matches!(stranger.make_model_current(&taken), Err(UpdateError::BadManifest(_))));
    }
    assert_eq!(
        here.read_package(&taken, std::io::repeat(b'x')),
        Err(UpdateError::WrongSize { expected: 7, found: 8 })
    );
    assert_eq!(here.read_package(&taken, &b"package"[..]).as_deref(), Ok(&b"package"[..]));
}

#[test]
fn a_new_field_is_signed_and_ignored() {
    let here = installation("later", "1.0.0");
    let later = signed_with(&manifest("1.1.0"), |json| json["channel"] = "beta".into());
    assert!(matches!(here.check_at(&later, at(NOW)), Ok(Decision::Update(_))));
}

#[test]
fn two_writers_of_one_record_do_not_collide() {
    // L5-F7: the fixed `*.new` temporary name let two writers rename each
    // other's file away.
    let root = scratch("writers");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("current");
    let writers: Vec<_> = (0..2)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || {
                (0..200)
                    .filter(|_| rustnative_update::write_atomically(&path, b"x").is_err())
                    .count()
            })
        })
        .collect();
    let failures: usize = writers.into_iter().map(|writer| writer.join().unwrap()).sum();
    assert_eq!(failures, 0);
}

// Task 3.9 step 1: a pointer to a version must not outlive a power cut that
// its contents do not.
#[test]
fn a_version_pointer_is_on_disk_before_the_write_returns() {
    let folder = std::env::temp_dir().join(format!("rustnative-pointer-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let steps = rustnative_core::fs::recorded(&folder, || {
        rustnative_update::write_atomically(&folder.join("current"), b"1.2.3").unwrap();
    });
    assert_eq!(steps[..3], ["write temporary", "flush temporary", "rename to current"]);
    assert_eq!(steps.len(), 4, "and the rename: {steps:?}");
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_version_3_fixture_loads_and_the_ones_before_it_are_refused() {
    let here = installation("fixtures", "1.0.0");
    let v3 = include_bytes!("fixtures/manifest/v3.json");
    let taken = taken(&here, v3);
    assert_eq!(taken.version.as_str(), "1.1.0");
    assert_eq!(taken.verify_package(b"package"), Ok(()));
    let envelope: serde_json::Value = serde_json::from_slice(v3).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&taken.sign(&SECRET)).unwrap();
    assert_eq!(written, envelope, "it writes back what it read");

    // Version 1 had no `size`, so a download had no bound; neither it nor
    // version 2 says what it is.
    for before in [
        include_bytes!("fixtures/manifest/v1.json").as_slice(),
        include_bytes!("fixtures/manifest/v2.json"),
    ] {
        match here.check_at(before, at(NOW)) {
            Err(UpdateError::BadManifest(why)) => {
                assert!(why.contains("names no format") && why.contains("reads format 3"), "{why}");
            }
            other => panic!("{other:?}"),
        }
    }
}

// OWED Task 1.9
#[test]
fn a_signed_manifest_of_a_later_format_is_refused_for_that() {
    let here = installation("later-format", "1.0.0");
    let later = signed_with(&manifest("1.1.0"), |json| {
        *json = serde_json::json!({ "format": 4, "parts": [] });
    });
    match here.check_at(&later, at(NOW)) {
        Err(UpdateError::BadManifest(why)) => {
            assert!(why.contains("in format 4") && why.contains("reads format 3"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}
