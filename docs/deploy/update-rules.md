# Update rules by host

`PLAN.md` Milestone 50. Each host decides whether an application may update
itself, and how. This page states each host's rule, so the rule is known
before anyone relies on it.

| Host | Self-update | How RustNative updates |
|---|---|---|
| Windows, portable package (ZIP) | Permitted | `rustnative_windows::update`: `rustnative_update`'s signed manifests (Ed25519 over the published bytes, key pinned at build, application id checked, expiring), staged rollout by installation bucket, side-by-side version directories, and a launcher that rolls back a version failing twice before `interactive`, which the application reports itself (`update::mark_interactive`; `docs/deploy.md`) |
| Windows, MSIX installed from a web page or share | Permitted, through App Installer | `rustnative package windows --format msix --appinstaller <url>` writes the `.appinstaller` file that App Installer checks on launch |
| Windows, Microsoft Store | **Forbidden**: the Store updates Store applications | The Store's own update; the updater must not run (`Updater` is not constructed for a Store build) |
| macOS, outside the Mac App Store (Developer ID) | Permitted: a notarized application may replace itself | Owed with Milestone 33: the same signed manifests and staged rollout as Windows, the new bundle verified against the manifest and notarized, swapped atomically beside the running one |
| macOS, Mac App Store | **Forbidden**: the store updates store applications | The store's own update; data and models only (`PayloadKind::Model`) |
| Linux, distribution packages (`.deb`, `.rpm`, pacman) | **Not the application's**: the package manager owns installed files | The distribution's repository or the publisher's own; `rustnative package linux` writes the packages, and the application never writes into its installation |
| Linux, AppImage | Permitted, by replacing the AppImage file | Owed: the signed manifest and staged rollout of Windows over the single AppImage file (the AppImage update information format is the host's convention for it) |
| Linux, Flatpak | **Not the application's**: the Flatpak repository updates it | The repository's own update |
| Server (long-lived) | Not applicable: the operator deploys | `rustnative deploy`: immutable revisions, percentage traffic, rollback |
| Web, static and edge | Not applicable: a deploy is a new revision | `rustnative deploy` (static hosts and edge modules are revisions like any other); a page from an older build that calls the server is told to reload (`x-rn-fn-version`), and an offline-capable application's new service worker waits until the application offers the update and `rn.applyUpdate()` activates it with the islands' state kept (`docs/web/offline.md`) |
| Terminal applications | As the operating system they run on: the row of how the binary was installed applies | `rustnative package tui` writes the host's own formats (`docs/tui.md`, "Packaging"): a distribution package (`.deb`, `.rpm`, pacman) is the package manager's and never updates itself; a standalone binary (the Windows ZIP, the tarball, the AppImage) follows its host's standalone row above — `rustnative_update`'s signed manifests where that row is realized, owed where it is owed; a Homebrew formula on macOS is Homebrew's (with Milestone 33) |
| iOS | **Forbidden**: executable code arrives only through the App Store (App Store Review Guideline 2.5.2) | Data and models only (`PayloadKind::Model`); owed with Milestone 36 |
| iPadOS | **Forbidden**, under the same rule as iOS: an iPad application is distributed through the same store, often in the same universal bundle | Data and models only (`PayloadKind::Model`), one manifest for both targets of a universal bundle; owed with Milestone 70 |
| Android, from Google Play | **Forbidden** for code: Play updates the application, and its policy forbids updating code any other way | Play's own update (in-app update prompts are Play's API, not this updater); `rustnative_android::update::AndroidUpdater::install` refuses (`UpdateError::Forbidden`, decided from the installing package; when Android does not say who that is, it refuses as well, with the reason); model and data payloads allowed (`stage_model`) |
| Android, sideloaded | Permitted, through the system package installer, with the person's confirmation | `AndroidUpdater`: the same signed manifests and staged rollout as Windows; the APK verified against the manifest's SHA-256, then committed to a `PackageInstaller` session — Android shows its confirmation and checks the new APK is signed with the same key; the application declares `REQUEST_INSTALL_PACKAGES` |
| Embedded firmware | Permitted with an A/B or bootloader-verified scheme | Owed with Milestone 37 (`C81`) |

Every self-updating row shares one manifest format, verifier, and decision
(`rustnative_update`; `docs/deploy.md`); a backend holds only how its host
installs a staged version.

## Model and data payloads

An update can carry a model or a data file instead of the application
(`C89`). Its manifest names the application versions the payload works
with, and the payload is verified and staged the same way as an
application update. On hosts that forbid code updates, this is the only
kind of update allowed.

## What a manifest must pass

`rustnative_update::Installation::check` is the verifier, and only it makes
a `VerifiedManifest`; a host stages or installs nothing else. In order:

1. **Signature.** Ed25519 over the manifest's published bytes, by one of the
   installation's `TrustedKey`s that is not retired at the time of the
   check (`TrustedKey::not_after`). To rotate a key, ship a release that
   trusts the old key and the new one, retire the old one with `not_after`,
   and sign with the new one from then on. To revoke a key, ship a release
   that no longer lists it. `not_after` is for planned rotation only: it is
   checked against the system clock, so setting the clock back un-retires
   a key as it un-expires a manifest. A compromised key must be removed
   from the list, not retired.
2. **Fields.** `version` is Semantic Versioning 2.0.0, parsed strictly
   (`v1.0.0`, `1.2`, `1.2.x`, `01.0.0`, and a number past 64 bits are
   refused, never read as some other version); `sha256` is 64 hex digits;
   `rollout` is at most 100; a model's `name` is one safe directory name
   (letters, digits, `-`, `_`, `.`, not starting or ending with `.`, and
   not a Windows device name such as `CON`, `nul.bin`, or `COM1`) and its
   `compatible` is one to three numbers; `size` is present. Each failure is
   `UpdateError::BadManifest`.
3. **Application and expiry**, as before.
4. **No downgrade.** A version older than the one installed (the running
   application, or the model's `current`) is `UpdateError::Downgrade`, so a
   validly signed old release cannot bring back its bugs. The same version
   is `UpToDate`; build metadata (`+…`) never makes a version newer. For a
   model the newest version that lies in its folder, `models/<name>`, is a
   floor as well: `current` can be lost, or name an older version when an
   update was interrupted before it was written, and then lowers nothing.
   That newest version itself is an update again, which writes `current`.
   The floor is looked at again when the package has been read, since a
   newer version can be staged while an older one downloads, and a last time
   by `Installation::make_model_current`, which every host ends with: it
   writes `current` in the same turn, under a lock on `models/<name>/.lock`,
   so of two that are staged at once the newer one stays.
   A folder that cannot be read is an error. (An application needs no
   record for this: its floor is the version it was built as.)
5. **Pin and rollout.** A pin names the version it holds and lapses once
   another version runs. A rollout bucket comes from a random installation
   id kept on disk; an id file that cannot be parsed is replaced with a
   fresh one, never read as bucket 0 (and an id that is not text at all is
   replaced the same way).

Every update record (`installation-id`, `pinned`, `current`, `previous`,
staged files) is written with `rustnative_core::fs::write_atomic`: a unique
temporary file, flushed, renamed. Any failure to read a record other than
its absence is an error, never a default.

The package is bounded by the signed `size`: every host stages through
`Installation::read_package` (Windows `Updater::stage`, Android
`stage_model` and `install` take the download as a reader), which stops
reading one byte past it and checks the length and then the SHA-256. It
also refuses a `VerifiedManifest` checked by another installation (other
records, or another running version), so the floor and the application id
checked are the ones staged against. The signed manifest begins with its
format, `"format":3`; one of another format, or of none (versions 1 and 2),
is refused before the rest of it is read
(`crates/rustnative-update/tests/fixtures/manifest/`).

**Records written before version 2.** The format version 1 updater and CLI
took any string as a version, so an installation may hold a model `current`
of `2`, or a Windows `current`/`previous` of `1.2` naming `versions/1.2`.
`rustnative_update::read_version_record` reads such a pointer once with
`Version::from_legacy` (one to three numbers, an optional `v`, padded with
zeros: `2` is `2.0.0`; text with no version in it is
`0.0.0-legacy.x<hex>`, below every real version), renames the directory or
file it names to the strict version, and rewrites the pointer. Model updates
and the launcher keep working; a legacy name with characters a model name
may not have (a space, say) keeps its old directory, and the launcher then
reports it missing until the application is reinstalled.

## Compared with TUF

The Update Framework (TUF) defends against key compromise, freeze,
rollback, mix-and-match, and endless-data attacks with separate roles
(root, targets, snapshot, timestamp), each with its own keys and a
threshold of signatures. RustNative's channel covers:

| TUF defence | Here |
|---|---|
| Arbitrary software (unsigned or tampered package) | Ed25519 over the manifest's bytes, and the package's SHA-256 and size in the signed manifest |
| Rollback | The installed version is the floor (`Downgrade`); for a model also the newest one in its folder, so a lost `current` lowers nothing |
| Endless data | The signed `size` stops the download |
| Freeze | `expires`, against the system clock |
| Key rotation and revocation | A list of trusted keys, each with an optional retirement time; rotation and revocation ship in a release |
| Wrong target (mix-and-match) | One manifest names one package for one application id |

What remains, and is not claimed: **threshold signatures and role
separation**. One key signs everything, so one stolen key signs a release
until a client update retires it, and a lost key can only be replaced by a
release signed with it (or by reinstalling). There is no timestamp role, so
freeze protection is only as good as the clock: a clock set back makes an
expired manifest acceptable again (and a retired key trusted again), and the installation does not remember
the newest time it has seen. And there is no root of trust that can be
updated without shipping code.
