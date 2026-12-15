//! `rustnative package`: what a person downloads or installs.
//!
//! Two formats, for the two ways a Windows application is shipped:
//!
//! - a **portable zip** — the executable and its files, byte-for-byte
//!   reproducible with a `SHA256SUMS` beside it, for people who unzip and
//!   run;
//! - an **MSIX** — the packaged, installable, updatable form, with the
//!   application's identity, its logos, and the URL schemes it handles,
//!   signed if a certificate is given.
//!
//! What goes *into* the executable — its icon, version, and manifest — is
//! not here: that is `rustnative-build`, which the application's own
//! `build.rs` runs, so an executable carries its resources however it was
//! built, not only when it was packaged.

pub mod android;
pub mod linux;
pub mod msix;
pub mod sign;
pub mod zip;

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::toolchain::{cargo, windows_sdk::WindowsToolchain};

/// What kind of application a Linux package installs: a desktop one (the
/// GTK backend, its window, its libraries) or a terminal one (the terminal
/// backend, opened in the desktop's terminal, needing nothing but the C
/// library).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    /// A desktop application (`rustnative package linux`).
    Desktop,
    /// A terminal application (`rustnative package tui`).
    Terminal,
}

impl AppKind {
    /// The `.deb`'s `Depends:` line.
    #[must_use]
    pub const fn deb_depends(self) -> &'static str {
        match self {
            Self::Desktop => "libgtk-4-1 (>= 4.14), libsoup-3.0-0, libc6",
            Self::Terminal => "libc6",
        }
    }

    /// The RPM's requirements, in Fedora's package names.
    #[must_use]
    pub const fn rpm_requires(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Self::Desktop => &[("gtk4", Some("4.14")), ("libsoup3", None)],
            Self::Terminal => &[("glibc", None)],
        }
    }

    /// The pacman package's dependencies, in Arch's package names.
    #[must_use]
    pub const fn pacman_depends(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Self::Desktop => &[("gtk4", Some("4.14")), ("libsoup3", None), ("glibc", None)],
            Self::Terminal => &[("glibc", None)],
        }
    }
}

/// Which packages to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum Format {
    /// A reproducible portable archive with a `SHA256SUMS`.
    Zip,
    /// An installable, optionally signed MSIX package.
    Msix,
    /// A Debian package (Linux: Debian, Ubuntu, Kali, Mint).
    Deb,
    /// An RPM package (Linux: Fedora, RHEL, openSUSE).
    Rpm,
    /// A pacman package (Linux: Arch, Manjaro, EndeavourOS).
    Pacman,
    /// A tarball of the installed files (Linux).
    Tar,
    /// A self-contained AppImage (Linux; needs `appimagetool`).
    #[value(name = "appimage")]
    AppImage,
    /// An Android APK, signed with the `[android.keystore]` when declared.
    Apk,
    /// An Android application bundle (for Play), with its asset packs.
    Aab,
    /// Every format of the platform (on Linux, the AppImage only when
    /// `appimagetool` is installed).
    All,
}

impl Format {
    const fn wants_zip(self) -> bool {
        matches!(self, Self::Zip | Self::All)
    }

    const fn wants_msix(self) -> bool {
        matches!(self, Self::Msix | Self::All)
    }

    /// Whether this format is one of Windows' (`zip`, `msix`, or `all`).
    #[must_use]
    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Zip | Self::Msix | Self::All)
    }

    /// Whether this format is one of Android's (`apk`, `aab`, or `all`).
    #[must_use]
    pub const fn is_android(self) -> bool {
        matches!(self, Self::Apk | Self::Aab | Self::All)
    }

    /// Whether this format is one of Linux's (`deb`, `rpm`, `pacman`,
    /// `tar`, `appimage`, or `all`).
    #[must_use]
    pub const fn is_linux(self) -> bool {
        matches!(
            self,
            Self::Deb | Self::Rpm | Self::Pacman | Self::Tar | Self::AppImage | Self::All
        )
    }
}

/// Builds the application for Linux and packages it, returning what was
/// produced.
///
/// # Errors
///
/// The build's error, a missing `appimagetool` for an AppImage asked for
/// by name, or anything that could not be written.
pub fn package_linux(
    root: &Path,
    config: &Config,
    format: Format,
    kind: AppKind,
) -> Result<Vec<PathBuf>> {
    cargo::run(root, ["build", "--release"])?;
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let executable = target.join("release").join(&config.app.name);
    if !executable.is_file() {
        return Err(Error::Io {
            what: format!("find the built executable at {}", executable.display()),
            cause: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
        });
    }
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output)
        .map_err(|cause| Error::Io { what: "create target/package".to_owned(), cause })?;
    let icon = config.app.icon.as_ref().map(|icon| root.join(icon));
    let icon = icon.as_deref();
    let mut produced = Vec::new();
    if matches!(format, Format::Deb | Format::All) {
        produced.push(linux::build_deb(&output, &executable, icon, config, kind)?);
    }
    if matches!(format, Format::Rpm | Format::All) {
        produced.push(linux::build_rpm(&output, &executable, icon, config, kind)?);
    }
    if matches!(format, Format::Pacman | Format::All) {
        produced.push(linux::build_pacman(&output, &executable, icon, config, kind)?);
    }
    if matches!(format, Format::Tar | Format::All) {
        produced.push(linux::build_tar(&output, &executable, icon, config, kind)?);
    }
    let appimage = format == Format::AppImage
        || (format == Format::All && linux::which("appimagetool").is_some());
    if appimage {
        produced.push(linux::build_appimage(&output, &executable, icon, config, kind)?);
    }
    Ok(produced)
}

/// Builds the application and packages it, returning what was produced.
///
/// # Errors
///
/// The build's error, a missing SDK tool, or anything that could not be
/// written.
pub fn package(
    root: &Path,
    config: &Config,
    format: Format,
    signing: Option<&sign::Signing>,
) -> Result<Vec<PathBuf>> {
    if signing.is_some() {
        // Checked before the build, so a missing publisher is not found
        // after a long compile.
        sign::check_publisher(config.app.publisher.as_deref())?;
    }
    cargo::run(root, ["build", "--release"])?;

    let executable = executable_path(root, &config.app.name)?;
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output)
        .map_err(|cause| Error::Io { what: "create target/package".to_owned(), cause })?;

    let mut produced = Vec::new();
    if format.wants_zip() {
        produced.push(build_zip(&output, &executable, config)?);
    }
    if format.wants_msix() {
        produced.push(build_msix(root, &output, &executable, config, signing)?);
    }
    Ok(produced)
}

/// Where `cargo build --release` puts the executable.
fn executable_path(root: &Path, name: &str) -> Result<PathBuf> {
    // `CARGO_TARGET_DIR` moves it, which the framework's own tests rely on.
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let executable = target.join("release").join(format!("{name}.exe"));
    if executable.is_file() {
        Ok(executable)
    } else {
        Err(Error::Io {
            what: format!("find the built executable at {}", executable.display()),
            cause: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
        })
    }
}

/// Writes the portable archive and returns its path.
fn build_zip(output: &Path, executable: &Path, config: &Config) -> Result<PathBuf> {
    let name = format!("{}-{}", config.app.name, config.app.version);
    let mut entries = vec![
        zip::entry_from(executable, &format!("{}.exe", config.app.name))
            .map_err(|cause| Error::Io { what: "read the built executable".to_owned(), cause })?,
    ];
    entries.push(zip::Entry {
        name: "SHA256SUMS".to_owned(),
        data: zip::checksums(&entries).into_bytes(),
    });
    let archive = zip::archive(entries);
    let path = output.join(format!("{name}.zip"));
    std::fs::write(&path, archive)
        .map_err(|cause| Error::Io { what: format!("write {}", path.display()), cause })?;
    Ok(path)
}

/// Builds (and optionally signs) the MSIX, returning its path.
fn build_msix(
    root: &Path,
    output: &Path,
    executable: &Path,
    config: &Config,
    signing: Option<&sign::Signing>,
) -> Result<PathBuf> {
    let toolchain = WindowsToolchain::detect();
    let makeappx =
        toolchain.tool("makeappx").and_then(|tool| tool.path.clone()).ok_or_else(|| {
            Error::ToolMissing {
                tool: "makeappx",
                hint: "install the Windows SDK (run `rustnative doctor`)".to_owned(),
                cause: None,
            }
        })?;

    let layout = msix::layout_directory(output, &config.app.name);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&layout);
    let icon = config.app.icon.as_ref().map(|icon| root.join(icon));
    msix::lay_out(&layout, executable, config, icon.as_deref())?;

    let path = output.join(format!("{}-{}.msix", config.app.name, config.app.version));
    msix::pack(&makeappx, &layout, &path)?;

    if let Some(signing) = signing {
        let signtool =
            toolchain.tool("signtool").and_then(|tool| tool.path.clone()).ok_or_else(|| {
                Error::ToolMissing {
                    tool: "signtool",
                    hint: "install the Windows SDK (run `rustnative doctor`)".to_owned(),
                    cause: None,
                }
            })?;
        sign::sign(&signtool, signing, &path)?;
    }
    Ok(path)
}

/// XML-escapes `text` for the manifests this module writes.
pub(crate) fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_say_what_they_produce() {
        assert!(Format::Zip.wants_zip() && !Format::Zip.wants_msix());
        assert!(Format::Msix.wants_msix() && !Format::Msix.wants_zip());
        assert!(Format::All.wants_zip() && Format::All.wants_msix());
        for linux in [Format::Deb, Format::Rpm, Format::Pacman, Format::Tar, Format::AppImage] {
            assert!(linux.is_linux() && !linux.is_windows(), "{linux:?}");
        }
        assert!(Format::All.is_linux() && Format::All.is_windows());
    }

    #[test]
    fn xml_escaping_covers_everything_an_attribute_cannot_hold() {
        assert_eq!(escape_xml(r#"a&b<c>d"e'f"#), "a&amp;b&lt;c&gt;d&quot;e&apos;f");
    }
}
