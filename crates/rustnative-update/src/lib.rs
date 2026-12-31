//! The signed update manifest every self-updating host shares (`PLAN.md`
//! Milestone 50; `docs/deploy/update-rules.md`): its format, its verifier,
//! and the update decision — rollout bucket, pinning, payload
//! compatibility, version order. Each backend keeps only how its host
//! installs a staged version (`rustnative_windows::update`,
//! `rustnative_android::update`).
//!
//! A published manifest is an envelope:
//!
//! ```json
//! {"manifest": "{\"app\":\"dev.example.notes\",\"version\":\"1.1.0\",…}", "signature": "<hex>"}
//! ```
//!
//! The signature is Ed25519 over the `manifest` string's bytes exactly as
//! published, and is checked before those bytes are parsed. Nothing is
//! re-serialized to be verified, so a field added by a later publisher is
//! carried by the signature and ignored by an older reader rather than
//! breaking it. The signature must be one of the installation's
//! [`TrustedKey`]s that is not retired at the time of the check, so a
//! publisher rotates a key by shipping a release that trusts both, and
//! retires the old one with a `not_after` time.
//!
//! A verified manifest is then refused when it names another application,
//! has expired (a stale manifest served forever, a freeze attack, stops
//! being believed at its `expires` time), or offers a version older than
//! the one installed ([`UpdateError::Downgrade`]: a validly signed old
//! release is not a way back to its bugs). Versions are Semantic
//! Versioning 2.0.0, parsed strictly ([`Version`]): anything else is a
//! malformed manifest, never a guess. Only the verifier makes a
//! [`VerifiedManifest`], and only a verified manifest's package can be
//! checked and staged; its `size` is signed, so a download stops at it.
//!
//! # Format versions
//!
//! Version 3 (this one) begins with `"format": 3`, which is signed too.
//! Another number, or none, is refused before the rest is read: version 1
//! had no `size`, so a download had no bound, and version 2 did not say what
//! it was.
//!
//! The records an installation keeps (a model's `current`, and on Windows
//! the `current` and `previous` pointers and the `versions/<version>`
//! directories) were written before version 2 with any string as a version
//! (`2`, `1.2`, `v1.3.0`). [`read_version_record`] reads such a record once
//! leniently ([`Version::from_legacy`]: `2` is `2.0.0`, and text with no
//! version in it sorts below every real one), renames the entry it names to
//! match, and rewrites it strictly, so an installation from before the
//! strict parser keeps updating and launching.
//!
//! # Migration (2026-12, typed errors)
//!
//! [`UpdateError::Io`] holds a `rustnative_core::AppError` instead of a
//! `String`: it prints the same, and the system's own error is its source.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use rustnative_core::fs::{FileLock, try_lock};
use rustnative_core::{AppError, ServiceError};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

pub mod package;

/// A Semantic Versioning 2.0.0 version (`1.2.3`, `1.3.0-beta.1`,
/// `1.3.0+build.7`), parsed strictly: three numbers without leading zeros
/// that fit in 64 bits, then optional dot-separated pre-release and build
/// identifiers of ASCII letters, digits, and `-`. Anything else (`v1.0.0`,
/// `1.2`, `1.2.x`, `01.0.0`) is refused, so a version is also always a
/// single, safe path component.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    text: String,
    numbers: [u64; 3],
    pre: Vec<Identifier>,
}

/// A pre-release identifier: numeric ones compare as numbers and before
/// alphanumeric ones, which compare in ASCII order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Identifier {
    /// Digits without a leading zero, of any length.
    Numeric(String),
    Alphanumeric(String),
}

impl Ord for Identifier {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            // No leading zeros, so the longer number is the larger.
            (Self::Numeric(a), Self::Numeric(b)) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
            (Self::Numeric(_), Self::Alphanumeric(_)) => Ordering::Less,
            (Self::Alphanumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alphanumeric(a), Self::Alphanumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for Identifier {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Version {
    /// Semantic Versioning precedence: numbers compared numerically, a
    /// release after its pre-releases (`1.3.0-beta.2` < `1.3.0`),
    /// pre-release identifiers in order, and build metadata ignored (so
    /// `1.0.0+a` and `1.0.0+b` are [`Ordering::Equal`]).
    #[must_use]
    pub fn precedence(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                // A shorter list before a longer one it prefixes.
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }

    /// The version as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// A version recorded before the strict parser (format version 1 took
    /// any string): a strict version as itself; one to three numbers, after
    /// an optional `v`, padded with zeros and keeping a valid pre-release or
    /// build suffix (`2` is `2.0.0`, `v1.2-beta` is `1.2.0-beta`); anything
    /// else `0.0.0-legacy.x<hex of the text>`, below every real version, so
    /// any signed version replaces it. Never use it for a manifest.
    #[must_use]
    #[allow(
        clippy::expect_used,
        clippy::missing_panics_doc,
        reason = "`0.0.0-legacy.x` and hex digits are always a version"
    )]
    pub fn from_legacy(text: &str) -> Self {
        let text = text.trim();
        Self::lenient(text).unwrap_or_else(|| {
            format!("0.0.0-legacy.x{}", hex(text.as_bytes())).parse().expect("a version")
        })
    }

    /// The version `text` names, read as [`Self::from_legacy`] reads one;
    /// `None` when there is none in it.
    fn lenient(text: &str) -> Option<Self> {
        if let Ok(version) = text.parse() {
            return Some(version);
        }
        let bare = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let end = bare.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(bare.len());
        let (head, tail) = bare.split_at(end);
        let numbers: Option<Vec<u64>> = head.split('.').map(|part| part.parse().ok()).collect();
        let mut numbers = numbers.filter(|numbers| (1..=3).contains(&numbers.len()))?;
        numbers.resize(3, 0);
        format!("{}.{}.{}{tail}", numbers[0], numbers[1], numbers[2]).parse().ok()
    }
}

impl std::str::FromStr for Version {
    type Err = UpdateError;

    fn from_str(text: &str) -> Result<Self, UpdateError> {
        let bad = || UpdateError::BadVersion(text.to_owned());
        let (rest, build) = text.split_once('+').map_or((text, None), |(r, b)| (r, Some(b)));
        let (core, pre) = rest.split_once('-').map_or((rest, None), |(c, p)| (c, Some(p)));
        let mut parts = core.split('.').map(|part| number(part)?.parse::<u64>().ok());
        let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad());
        };
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => pre.split('.').map(identifier).collect::<Option<_>>().ok_or_else(bad)?,
        };
        if build.is_some_and(|build| !build.split('.').all(is_identifier)) {
            return Err(bad());
        }
        Ok(Self { text: text.to_owned(), numbers: [major, minor, patch], pre })
    }
}

/// A non-empty run of ASCII letters, digits, and `-`.
fn is_identifier(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// `part` if it is digits with no leading zero (`0` itself is allowed).
fn number(part: &str) -> Option<&str> {
    let digits = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (digits && (part == "0" || !part.starts_with('0'))).then_some(part)
}

fn identifier(part: &str) -> Option<Identifier> {
    if !is_identifier(part) {
        None
    } else if part.bytes().all(|byte| byte.is_ascii_digit()) {
        number(part).map(|digits| Identifier::Numeric(digits.to_owned()))
    } else {
        Some(Identifier::Alphanumeric(part.to_owned()))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// What an update carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PayloadKind {
    /// A new version of the application.
    Application,
    /// A model or data file for the application.
    Model {
        /// Its name: 1–64 ASCII letters, digits, `-`, `_`, or `.`, not
        /// starting with `.` (it names a directory).
        name: String,
        /// The application versions it works with: one to three numbers
        /// (`1.2`: every `1.2.x`).
        compatible: String,
    },
}

/// A description of an update, as signed by its publisher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    /// The application's id; an installation of any other refuses it.
    pub app: String,
    /// The version offered.
    pub version: Version,
    /// Where its package is.
    pub url: String,
    /// The package's SHA-256, hex.
    pub sha256: String,
    /// The package's length in bytes; a download stops here.
    pub size: u64,
    /// The share of installations offered it, 0–100.
    pub rollout: u8,
    /// What it carries.
    pub payload: PayloadKind,
    /// When it stops being believed, in seconds since the Unix epoch.
    pub expires: u64,
}

/// The published form: the manifest's exact bytes and a detached
/// signature over them.
#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    manifest: String,
    signature: String,
}

/// The format of the signed manifest: 1 had no `size` and 2 no `format`.
const MANIFEST_FORMAT: u64 = 3;

/// The text that is signed: a manifest and its format.
#[derive(Serialize)]
struct Signed<'a> {
    format: u64,
    #[serde(flatten)]
    manifest: &'a UpdateManifest,
}

impl UpdateManifest {
    /// The published envelope for this manifest, signed with the
    /// publisher's 32-byte secret key (what `rustnative update manifest`
    /// prints).
    #[must_use]
    #[allow(
        clippy::expect_used,
        clippy::missing_panics_doc,
        reason = "a struct of strings and integers always serializes to JSON"
    )]
    pub fn sign(&self, secret: &[u8; 32]) -> Vec<u8> {
        let signed = Signed { format: MANIFEST_FORMAT, manifest: self };
        let manifest = serde_json::to_string(&signed).expect("a manifest serializes");
        let signature = hex(&SigningKey::from_bytes(secret).sign(manifest.as_bytes()).to_bytes());
        serde_json::to_vec_pretty(&Envelope { manifest, signature })
            .expect("an envelope serializes")
    }

    /// What a parsed manifest must also satisfy before it is believed.
    fn validate(&self) -> Result<(), UpdateError> {
        let bad = |why: &str| Err(UpdateError::BadManifest(why.to_owned()));
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return bad("sha256 is not 64 hex digits");
        }
        if self.rollout > 100 {
            return bad("rollout is over 100");
        }
        if let PayloadKind::Model { name, compatible } = &self.payload {
            if !is_single_name(name) {
                return bad("the model name is not a single safe name");
            }
            compatible_numbers(compatible)?;
        }
        Ok(())
    }
}

/// A manifest whose signature, application, and expiry the installation
/// has checked. Only [`Installation::check`] makes one, so only a verified
/// manifest's package can be checked ([`Self::verify_package`]) and staged.
/// It remembers the installation (records and running version) that
/// checked it, and [`Installation::read_package`] refuses it anywhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedManifest {
    manifest: UpdateManifest,
    root: PathBuf,
    current: Version,
}

impl std::ops::Deref for VerifiedManifest {
    type Target = UpdateManifest;

    fn deref(&self) -> &UpdateManifest {
        &self.manifest
    }
}

impl VerifiedManifest {
    /// Whether `bytes` are the package this manifest describes: its signed
    /// size, then its SHA-256.
    ///
    /// # Errors
    ///
    /// [`UpdateError::WrongSize`] or [`UpdateError::BadDigest`] when they
    /// are not.
    pub fn verify_package(&self, bytes: &[u8]) -> Result<(), UpdateError> {
        let found = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if found != self.size {
            return Err(UpdateError::WrongSize { expected: self.size, found });
        }
        if hex(&sha2::Sha256::digest(bytes)) == self.sha256.to_ascii_lowercase() {
            Ok(())
        } else {
            Err(UpdateError::BadDigest)
        }
    }

    /// Reads the package from a download, stopping one byte past its signed
    /// size however much more the source sends, and verifies it.
    ///
    /// # Errors
    ///
    /// The read fails ([`UpdateError::Io`]), or the bytes are not the
    /// package (as [`Self::verify_package`]).
    pub fn read_package(&self, download: impl Read) -> Result<Vec<u8>, UpdateError> {
        let mut bytes = Vec::new();
        download.take(self.size.saturating_add(1)).read_to_end(&mut bytes).map_err(io)?;
        self.verify_package(&bytes)?;
        Ok(bytes)
    }
}

/// A publisher key an installation trusts, until an optional retirement
/// time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    key: VerifyingKey,
    not_after: Option<u64>,
}

impl TrustedKey {
    /// The Ed25519 public key `public_key` (hex, as `rustnative update
    /// keygen` prints it), trusted with no end.
    ///
    /// # Errors
    ///
    /// [`UpdateError::BadSignature`]: it is not an Ed25519 public key.
    pub fn new(public_key: &str) -> Result<Self, UpdateError> {
        let bytes: [u8; 32] = unhex(public_key)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(UpdateError::BadSignature)?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| UpdateError::BadSignature)?;
        Ok(Self { key, not_after: None })
    }

    /// This key, retired at `not_after` (seconds since the Unix epoch): a
    /// check at or after then does not accept its signatures.
    #[must_use]
    pub fn not_after(self, not_after: u64) -> Self {
        Self { not_after: Some(not_after), ..self }
    }

    fn trusted_at(&self, now: u64) -> bool {
        self.not_after.is_none_or(|retired| now < retired)
    }
}

/// The public key for a secret key, hex (to put in `rustnative.toml`).
#[must_use]
pub fn public_key(secret: &[u8; 32]) -> String {
    hex(SigningKey::from_bytes(secret).verifying_key().as_bytes())
}

/// A package's SHA-256, hex, as a manifest names it.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&sha2::Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// Whether `name` is one safe path component: 1–64 ASCII letters, digits,
/// `-`, `_`, or `.`, not starting with `.` (so never `.` or `..`), not
/// ending with `.` (Windows drops it, so `ranker.` is `ranker`), and not a
/// Windows device name before its first `.` (`CON`, `nul.bin`, `COM1`).
fn is_single_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let named = |names: &[&str]| names.iter().any(|device| stem.eq_ignore_ascii_case(device));
    let port = stem.len() == 4
        && stem
            .get(..3)
            .is_some_and(|prefix| ["COM", "LPT"].iter().any(|p| prefix.eq_ignore_ascii_case(p)))
        && stem.as_bytes()[3].is_ascii_digit();
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && !named(&["CON", "PRN", "AUX", "NUL"])
        && !port
}

/// A model's `compatible` field: one to three version numbers.
fn compatible_numbers(compatible: &str) -> Result<Vec<u64>, UpdateError> {
    let numbers: Option<Vec<u64>> =
        compatible.split('.').map(|part| number(part)?.parse().ok()).collect();
    numbers.filter(|numbers| (1..=3).contains(&numbers.len())).ok_or_else(|| {
        UpdateError::BadManifest(format!("compatible {compatible:?} is not one to three numbers"))
    })
}

/// Why an update was not taken or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpdateError {
    /// The manifest's signature is not a trusted, unretired key's (or a
    /// key to trust is not a key).
    BadSignature,
    /// The package's digest does not match the manifest.
    BadDigest,
    /// The package's length is not the manifest's signed size.
    WrongSize {
        /// The signed size.
        expected: u64,
        /// The bytes received (a download is cut off one past `expected`).
        found: u64,
    },
    /// The manifest could not be read, or a field of it is malformed.
    BadManifest(String),
    /// A version is not a Semantic Versioning 2.0.0 version.
    BadVersion(String),
    /// The manifest is for another application.
    WrongApplication {
        /// This installation's application.
        expected: String,
        /// The one the manifest names.
        found: String,
    },
    /// The manifest is past its `expires` time.
    Expired,
    /// The manifest offers a version older than the one installed.
    Downgrade {
        /// The version installed.
        installed: String,
        /// The older one offered.
        offered: String,
    },
    /// The package is not a readable archive.
    BadPackage(String),
    /// This installation may not update its own code (on Android, it came
    /// from Google Play, which updates it).
    Forbidden,
    /// A file could not be read or written, or the installer refused: what
    /// the system said is its source.
    Io(AppError),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadSignature => formatter.write_str("the update is not signed by the publisher"),
            Self::BadDigest => formatter.write_str("the package does not match its manifest"),
            Self::WrongSize { expected, found } if found > expected => write!(
                formatter,
                "the package is longer than the {expected} bytes its manifest signs"
            ),
            Self::WrongSize { expected, found } => write!(
                formatter,
                "the package is {found} bytes, not the {expected} its manifest signs"
            ),
            Self::BadManifest(why) => write!(formatter, "the manifest is unreadable: {why}"),
            Self::BadVersion(text) => {
                write!(formatter, "{text:?} is not a Semantic Versioning 2.0.0 version")
            }
            Self::WrongApplication { expected, found } => {
                write!(formatter, "the update is for {found}, not {expected}")
            }
            Self::Expired => formatter.write_str("the update manifest has expired"),
            Self::Downgrade { installed, offered } => write!(
                formatter,
                "the update offers {offered}, older than the installed {installed}"
            ),
            Self::BadPackage(why) => write!(formatter, "the package is unreadable: {why}"),
            Self::Forbidden => formatter.write_str(
                "this installation is updated by its store: an application may not update its own code",
            ),
            Self::Io(why) => write!(formatter, "{why}"),
        }
    }
}

impl std::error::Error for UpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error.as_error()),
            Self::BadSignature
            | Self::BadDigest
            | Self::WrongSize { .. }
            | Self::BadManifest(_)
            | Self::BadVersion(_)
            | Self::WrongApplication { .. }
            | Self::Expired
            | Self::Downgrade { .. }
            | Self::BadPackage(_)
            | Self::Forbidden => None,
        }
    }
}

fn io(error: std::io::Error) -> UpdateError {
    UpdateError::Io(error.into())
}

/// [`io`], naming the file.
fn io_at(path: &Path, error: std::io::Error) -> UpdateError {
    let said = format!("{}: {error}", path.display());
    UpdateError::Io(ServiceError::new(said).with_source(error).into())
}

/// Replaces the file at `path` with `contents` through
/// `rustnative_core::fs::write_atomic`: flushed, renamed, never half
/// written, and safe beside a second writer.
///
/// # Errors
///
/// The file cannot be written, flushed, or renamed.
pub fn write_atomically(path: &Path, contents: &[u8]) -> Result<(), UpdateError> {
    rustnative_core::fs::write_atomic(path, contents).map_err(io)
}

/// Reads an update record: `None` when it does not exist, and any other
/// failure an error rather than a default.
fn read_record(path: &Path) -> Result<Option<String>, UpdateError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(path, error)),
    }
}

/// Reads a version pointer (a model's `current`; on Windows `current` and
/// `previous`) naming an entry of `versions`: `None` when it does not
/// exist, and a read failure an error. A pointer written before format
/// version 2 that is not a strict version is read once with
/// [`Version::from_legacy`]: the entry it names is renamed to the strict
/// version (when it is a safe name, exists, and the new name is free) and
/// the pointer is rewritten, so it is strict from then on.
///
/// # Errors
///
/// The pointer cannot be read, or the migration cannot be written.
pub fn read_version_record(
    pointer: &Path,
    versions: &Path,
) -> Result<Option<Version>, UpdateError> {
    let Some(text) = read_record(pointer)? else { return Ok(None) };
    if let Ok(version) = text.parse() {
        return Ok(Some(version));
    }
    let version = Version::from_legacy(&text);
    let (legacy, strict) = (versions.join(&text), versions.join(version.as_str()));
    if is_single_name(&text) && legacy.exists() && !strict.exists() {
        std::fs::rename(&legacy, &strict).map_err(io)?;
    }
    write_atomically(pointer, version.as_str().as_bytes())?;
    Ok(Some(version))
}

/// Waits for the turn to change what is current in `models`, a model's folder;
/// it ends when the lock is dropped. `None` where the file system has no locks.
/// Whoever has it reads a folder and writes one small file, so ten seconds are
/// a fault, not a queue. `try_lock` is `rustnative_core::fs::try_lock`.
fn turn(
    models: &Path,
    try_lock: impl Fn(&Path) -> std::io::Result<Option<FileLock>>,
) -> Result<Option<FileLock>, UpdateError> {
    std::fs::create_dir_all(models).map_err(io)?;
    for _ in 0..1000 {
        match try_lock(&models.join(".lock")) {
            Ok(Some(turn)) => return Ok(Some(turn)),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => return Ok(None),
            Err(error) => return Err(io(error)),
        }
    }
    Err(UpdateError::Io(format!("{}: another update does not end", models.display()).into()))
}

/// The newest version that lies in `versions`, a model's folder: `None` when
/// there is no such folder or no version in it. What is not a version there
/// (`current`, a temporary file, a partial download) is passed over by its
/// name; a folder that cannot be read is an error, not an empty one.
fn newest_in(versions: &Path) -> Result<Option<Version>, UpdateError> {
    let unread = |error| io_at(versions, error);
    let entries = match std::fs::read_dir(versions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unread(error)),
    };
    let mut newest: Option<Version> = None;
    for entry in entries {
        let name = entry.map_err(unread)?.file_name();
        // A version of before the strict parser counts too (`2`, `v1.3`).
        let Some(version) = name.to_str().and_then(Version::lenient) else { continue };
        if newest.as_ref().is_none_or(|newest| version.precedence(newest) == Ordering::Greater) {
            newest = Some(version);
        }
    }
    Ok(newest)
}

/// What to do about a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// The version offered is the one installed.
    UpToDate,
    /// Newer, but this installation's bucket is not in the rollout yet.
    NotYetRolledOut,
    /// The installation is pinned to its version.
    Pinned,
    /// A model or data payload for application versions other than this
    /// one; it is never activated.
    Incompatible,
    /// This version, from this very package, was rolled back here: it is
    /// not taken again. Another package of it, or another version, is.
    RolledBack,
    /// Take it.
    Update(Box<VerifiedManifest>),
}

/// A rollout bucket, 0–99, for an installation id.
fn bucket_of(id: u64) -> u8 {
    u8::try_from(id % 100).unwrap_or(0)
}

/// A fresh installation id. It only spreads installations over the
/// rollout, so it need not be secret: `RandomState`'s keys are seeded from
/// the operating system's randomness.
fn fresh_id() -> u64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

/// One installation's update records and decisions: the publisher keys it
/// trusts, its application id and running version, and a directory for its
/// rollout bucket, pin, and installed models.
#[derive(Debug)]
pub struct Installation {
    keys: Vec<TrustedKey>,
    root: PathBuf,
    app: String,
    current: Version,
}

impl Installation {
    /// The installation of application `app` at `root`, running
    /// `current`, trusting `keys`.
    ///
    /// # Errors
    ///
    /// [`UpdateError::BadVersion`] when `current` is not a Semantic
    /// Versioning version, or [`UpdateError::BadSignature`] when no key is
    /// trusted.
    pub fn new(
        root: impl Into<PathBuf>,
        app: &str,
        keys: &[TrustedKey],
        current: &str,
    ) -> Result<Self, UpdateError> {
        if keys.is_empty() {
            return Err(UpdateError::BadSignature);
        }
        Ok(Self {
            keys: keys.to_vec(),
            root: root.into(),
            app: app.to_owned(),
            current: current.parse()?,
        })
    }

    /// Where the records live.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The running version.
    #[must_use]
    pub fn current(&self) -> &Version {
        &self.current
    }

    /// This installation's stable rollout bucket, 0–99 (chosen at random
    /// the first time and kept). An id file that is not a number is
    /// replaced with a fresh one, rather than read as bucket 0, which would
    /// put the installation first in every rollout.
    ///
    /// # Errors
    ///
    /// The id file cannot be read or written.
    pub fn bucket(&self) -> Result<u8, UpdateError> {
        let path = self.root.join("installation-id");
        // Text that is not a number, or not text at all, is replaced.
        let id = match std::fs::read(&path) {
            Ok(bytes) => std::str::from_utf8(&bytes).ok().and_then(|text| text.trim().parse().ok()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(io_at(&path, error)),
        };
        if let Some(id) = id {
            return Ok(bucket_of(id));
        }
        let id = fresh_id();
        std::fs::create_dir_all(&self.root).map_err(io)?;
        write_atomically(&path, id.to_string().as_bytes())?;
        Ok(bucket_of(id))
    }

    /// Pins the installation to its running version (or releases the
    /// pin). A pin holds only while that version runs: once the person
    /// updates some other way, it lapses.
    ///
    /// # Errors
    ///
    /// The pin file cannot be written or removed.
    pub fn pin(&self, pinned: bool) -> Result<(), UpdateError> {
        let path = self.root.join("pinned");
        if pinned {
            std::fs::create_dir_all(&self.root).map_err(io)?;
            write_atomically(&path, self.current.as_str().as_bytes())
        } else {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io(error)),
                _ => Ok(()),
            }
        }
    }

    fn pinned(&self) -> Result<bool, UpdateError> {
        Ok(read_record(&self.root.join("pinned"))?.is_some_and(|pin| pin == self.current.as_str()))
    }

    /// The directory a model's versions are kept in, `models/<name>`.
    ///
    /// # Errors
    ///
    /// [`UpdateError::BadManifest`]: `name` is not a single safe name
    /// ([`PayloadKind::Model`]), so it could leave `models/`.
    pub fn model_directory(&self, name: &str) -> Result<PathBuf, UpdateError> {
        if !is_single_name(name) {
            return Err(UpdateError::BadManifest(format!(
                "model name {name:?} is not a safe name"
            )));
        }
        Ok(self.root.join("models").join(name))
    }

    /// Decides about a published manifest, now.
    ///
    /// # Errors
    ///
    /// A malformed, unsigned, expired, other application's, or older
    /// manifest, or an update record that cannot be read.
    pub fn check(&self, envelope: &[u8]) -> Result<Decision, UpdateError> {
        self.check_at(envelope, SystemTime::now())
    }

    /// Decides about a published manifest at time `now`.
    ///
    /// # Errors
    ///
    /// As [`Self::check`].
    pub fn check_at(&self, envelope: &[u8], now: SystemTime) -> Result<Decision, UpdateError> {
        let now = now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        let manifest = self.verify(envelope, now)?;
        if let PayloadKind::Model { compatible, .. } = &manifest.payload {
            // `1.2` matches `1.2.0` and every `1.2.x`, never `1.20.0`.
            let numbers = compatible_numbers(compatible)?;
            if !self.current.numbers.starts_with(&numbers) {
                return Ok(Decision::Incompatible);
            }
        }
        let installed = self.refuse_downgrade(&manifest)?;
        if installed.is_some_and(|it| manifest.version.precedence(&it) == Ordering::Equal) {
            return Ok(Decision::UpToDate);
        }
        if self.pinned()? {
            return Ok(Decision::Pinned);
        }
        if self.bucket()? >= manifest.rollout {
            return Ok(Decision::NotYetRolledOut);
        }
        Ok(Decision::Update(Box::new(manifest)))
    }

    /// The version a payload would replace: the running one for the
    /// application, a model's `current` for a model (`None`: none of it is
    /// recorded as installed). The floor is [`Self::refuse_downgrade`]'s.
    fn installed(&self, payload: &PayloadKind) -> Result<Option<Version>, UpdateError> {
        match payload {
            PayloadKind::Application => Ok(Some(self.current.clone())),
            PayloadKind::Model { name, .. } => {
                let models = self.model_directory(name)?;
                read_version_record(&models.join("current"), &models)
            }
        }
    }

    /// Refuses a manifest older than the installed version or, for a model,
    /// than the newest one that lies in its folder: `current` can be lost,
    /// or still name an older one after an interrupted update, and is then
    /// no floor. Returns the installed version.
    fn refuse_downgrade(&self, manifest: &UpdateManifest) -> Result<Option<Version>, UpdateError> {
        let installed = self.installed(&manifest.payload)?;
        let kept = match &manifest.payload {
            PayloadKind::Application => None,
            PayloadKind::Model { name, .. } => newest_in(&self.model_directory(name)?)?,
        };
        let floor = installed.iter().chain(&kept).max_by(|a, b| a.precedence(b));
        match floor {
            Some(floor) if manifest.version.precedence(floor) == Ordering::Less => {
                Err(UpdateError::Downgrade {
                    installed: floor.as_str().to_owned(),
                    offered: manifest.version.as_str().to_owned(),
                })
            }
            _ => Ok(installed),
        }
    }

    /// Reads a verified manifest's package from `download` for staging:
    /// stopped one byte past its signed size, then checked for size and
    /// SHA-256 ([`VerifiedManifest::read_package`]). Every host stages
    /// through this, so none stages unbounded or unchecked bytes.
    ///
    /// # Errors
    ///
    /// [`UpdateError::BadManifest`] when another installation (other
    /// records, or another running version) checked `manifest`,
    /// [`UpdateError::Downgrade`] when a newer version came since, also
    /// while `download` was read, or the package is not the manifest's.
    pub fn read_package(
        &self,
        manifest: &VerifiedManifest,
        download: impl Read,
    ) -> Result<Vec<u8>, UpdateError> {
        self.checked_here(manifest)?;
        // Before, so that nothing is downloaded to be refused; and after,
        // because a download can take minutes.
        self.refuse_downgrade(manifest)?;
        let package = manifest.read_package(download)?;
        self.refuse_downgrade(manifest)?;
        Ok(package)
    }

    /// Makes the model that `manifest` offers the current one: the last step
    /// of every host that stages one, when it lies in
    /// [`Self::model_directory`] under its version.
    ///
    /// The floor is looked at once more, and `current` written, while no one
    /// else does either, in this process or another: of two that are staged at
    /// the same time the newer one stays (L5-F6). Only where the file system
    /// has no locks is that left to chance.
    ///
    /// # Errors
    ///
    /// As [`Self::read_package`] of the manifest, it is not a model's, or
    /// `current` cannot be written.
    pub fn make_model_current(&self, manifest: &VerifiedManifest) -> Result<(), UpdateError> {
        self.checked_here(manifest)?;
        let PayloadKind::Model { name, .. } = &manifest.payload else {
            return Err(UpdateError::BadManifest("not a model payload".to_owned()));
        };
        let models = self.model_directory(name)?;
        let _turn = turn(&models, try_lock)?;
        self.refuse_downgrade(manifest)?;
        write_atomically(&models.join("current"), manifest.version.as_str().as_bytes())
    }

    /// Refuses a manifest that another installation checked.
    fn checked_here(&self, manifest: &VerifiedManifest) -> Result<(), UpdateError> {
        if manifest.root == self.root
            && manifest.current == self.current
            && manifest.app == self.app
        {
            return Ok(());
        }
        Err(UpdateError::BadManifest("the manifest was checked by another installation".to_owned()))
    }

    /// The verifier: the signature over the envelope's exact bytes by a key
    /// trusted at `now`, then the parsed manifest's fields, application,
    /// and expiry.
    fn verify(&self, envelope: &[u8], now: u64) -> Result<VerifiedManifest, UpdateError> {
        let envelope: Envelope = serde_json::from_slice(envelope)
            .map_err(|error| UpdateError::BadManifest(error.to_string()))?;
        let signature = unhex(&envelope.signature)
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
            .ok_or(UpdateError::BadSignature)?;
        let signed = self.keys.iter().any(|trusted| {
            trusted.trusted_at(now)
                && trusted.key.verify(envelope.manifest.as_bytes(), &signature).is_ok()
        });
        if !signed {
            return Err(UpdateError::BadSignature);
        }
        let signed = envelope.manifest.as_bytes();
        rustnative_core::format::check("the update manifest", signed, MANIFEST_FORMAT)
            .map_err(|error| UpdateError::BadManifest(error.to_string()))?;
        let manifest: UpdateManifest = serde_json::from_str(&envelope.manifest)
            .map_err(|error| UpdateError::BadManifest(error.to_string()))?;
        manifest.validate()?;
        if manifest.app != self.app {
            return Err(UpdateError::WrongApplication {
                expected: self.app.clone(),
                found: manifest.app,
            });
        }
        if now >= manifest.expires {
            return Err(UpdateError::Expired);
        }
        Ok(VerifiedManifest { manifest, root: self.root.clone(), current: self.current.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_longer_number_in_a_pre_release_is_the_larger() {
        let number = |digits: &str| Identifier::Numeric(digits.to_owned());
        assert!(number("9") < number("10") && number("10") < Identifier::Alphanumeric("1a".into()));
    }

    // Without locks an update goes on; a lock that fails is no such disk.
    #[test]
    fn only_a_disk_without_locks_gives_no_turn() {
        use std::io::ErrorKind::{PermissionDenied, Unsupported};
        let models = std::env::temp_dir();
        assert!(matches!(turn(&models, |_| Err(Unsupported.into())), Ok(None)));
        let failed = turn(&models, |_| Err(PermissionDenied.into()));
        assert!(matches!(failed, Err(UpdateError::Io(_))));
    }

    #[test]
    fn fresh_ids_spread_evenly_over_the_buckets() {
        // L5-F10: a chi-squared test of the id generator and the bucket
        // mapping together. With 99 degrees of freedom, 160 is past the
        // 0.01 % tail, so an even spread fails it about once in 10 000 runs.
        const SAMPLES: u32 = 20_000;
        let mut counts = [0u32; 100];
        for _ in 0..SAMPLES {
            counts[usize::from(bucket_of(fresh_id()))] += 1;
        }
        let expected = f64::from(SAMPLES) / 100.0;
        let chi_squared: f64 =
            counts.iter().map(|&count| (f64::from(count) - expected).powi(2) / expected).sum();
        assert!(chi_squared < 160.0, "chi-squared {chi_squared:.1}: {counts:?}");
    }
}
