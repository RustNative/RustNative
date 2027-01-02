//! `rustnative package`: what a person downloads or installs.
//!
//! Two formats, for the two ways a Windows application is shipped:
//!
//! - a **portable zip** — the executable and its files, byte-for-byte
//!   reproducible with a `SHA256SUMS` inside it, for people who unzip and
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
pub mod depends;
pub mod elf;
pub mod linux;
pub mod macos;
pub mod msix;
#[cfg(test)]
mod readback;
pub mod sign;
pub mod zip;

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::toolchain::{cargo, windows_sdk::WindowsToolchain};

/// What kind of application a Linux package installs: a desktop one (the
/// GTK backend and its window) or a terminal one (the terminal backend,
/// opened in the desktop's terminal). What it needs installed is not a
/// matter of its kind but of what the executable links ([`depends`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    /// A desktop application (`rustnative package linux`).
    Desktop,
    /// A terminal application (`rustnative package tui`).
    Terminal,
}

/// Which packages to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum Format {
    /// A reproducible portable archive with a `SHA256SUMS` (Windows), or the
    /// application bundle in a zip (macOS).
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
    /// An application bundle alone (macOS).
    App,
    /// A disk image with the bundle (macOS).
    Dmg,
    /// An installer package (macOS, and its App Store).
    Pkg,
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

    /// Whether an MSIX is among what this format makes.
    pub(crate) const fn wants_msix(self) -> bool {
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

    /// Whether this format is one of macOS' (`app`, `dmg`, `pkg`, `zip`, or
    /// `all`).
    #[must_use]
    pub const fn is_macos(self) -> bool {
        matches!(self, Self::App | Self::Dmg | Self::Pkg | Self::Zip | Self::All)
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
    let executable = executable_path(root, &config.app.name)?;
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output)
        .map_err(|cause| Error::Io { what: "create target/package".to_owned(), cause })?;
    let icon = config.app.icon.as_deref();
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

/// The release build of the project in `root`, without the password of the
/// certificate.
fn release_build(root: &Path, signing: Option<&sign::Signing>) -> std::process::Command {
    let mut build = cargo::command();
    build.current_dir(root).args(["build", "--release"]);
    cargo::without(&mut build, signing.and_then(|signing| signing.password_env.as_ref()));
    build
}

/// Builds the application and packages it, returning what was produced, and
/// what the command has to end with although all of it is: see
/// [`sign::sign`].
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
) -> Result<(Vec<PathBuf>, Option<Error>)> {
    if let Some(signing) = signing {
        // Checked before the build, so what is missing is not found after a
        // long compile.
        sign::check_publisher(config.app.publisher.as_deref())?;
        sign::check(signing)?;
    }
    cargo::status(&mut release_build(root, signing))?;

    let executable = executable_path(root, &config.app.name)?;
    let output = root.join("target").join("package");
    std::fs::create_dir_all(&output)
        .map_err(|cause| Error::Io { what: "create target/package".to_owned(), cause })?;

    let (mut produced, mut left) = (Vec::new(), None);
    if format.wants_zip() {
        produced.push(build_zip(&output, &executable, config)?);
    }
    if format.wants_msix() {
        let (msix, stays) = build_msix(&output, &executable, config, signing)?;
        produced.push(msix);
        left = stays;
    }
    Ok((produced, left))
}

/// Where `cargo build --release` puts the executable.
fn executable_path(root: &Path, name: &str) -> Result<PathBuf> {
    let executable = cargo::target_dir(root)?
        .join("release")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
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
    let archive = zip::archive(entries)?;
    let path = output.join(format!("{name}.zip"));
    crate::files::write(&path, archive)?;
    Ok(path)
}

/// Builds (and optionally signs) the MSIX, returning its path and what
/// [`sign::sign`] says.
fn build_msix(
    output: &Path,
    executable: &Path,
    config: &Config,
    signing: Option<&sign::Signing>,
) -> Result<(PathBuf, Option<Error>)> {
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
    crate::error::clear_directory(&layout)?;
    msix::lay_out(&layout, executable, config, config.app.icon.as_deref())?;

    let path = output.join(format!("{}-{}.msix", config.app.name, config.app.version));
    let mut left = None;
    // Signed before it gets its name, so an unsigned package never has it.
    crate::files::produce(&path, |partial| {
        msix::pack(&makeappx, &layout, partial)?;
        if let Some(signing) = signing {
            let signtool = toolchain
                .tool("signtool")
                .and_then(|tool| tool.path.clone())
                .ok_or_else(|| Error::ToolMissing {
                    tool: "signtool",
                    hint: "install the Windows SDK (run `rustnative doctor`)".to_owned(),
                    cause: None,
                })?;
            left = sign::sign(&signtool, signing, partial)?;
        }
        Ok(())
    })?;
    Ok((path, left))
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

    // Found in the review of packaging, 20: the password of the certificate
    // was there for the build scripts of every dependency.
    #[test]
    fn the_build_is_not_given_the_certificates_password() {
        let variable = "RUSTNATIVE_TEST_PASSWORD";
        let mut signing = sign::Signing {
            certificate: PathBuf::from("certificate.pfx"),
            password_env: Some(variable.to_owned()),
            timestamp: None,
        };
        let changed = |signing: &sign::Signing| -> Vec<_> {
            let build = release_build(Path::new("notes"), Some(signing));
            assert!(build.get_args().eq(["build", "--release"]));
            build.get_envs().map(|(name, value)| (name.to_owned(), value.is_some())).collect()
        };
        assert_eq!(changed(&signing), [(variable.into(), false)]);
        signing.password_env = None;
        assert_eq!(changed(&signing), []);
    }

    // Found in the review of packaging, 3: what a name can hold means
    // something else in each of these formats.
    #[test]
    fn a_name_is_the_same_in_every_package() {
        let mut config = Config::template("notes");
        config.app.display_name = r#"Ada's "Best" \ <Café> & 50% of 100%"#.to_owned();
        let unescaped = |text: &str| {
            text.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&")
        };
        let between = |text: &str, before: &str, after: &str| {
            let (_, rest) = text.split_once(before).unwrap_or_else(|| panic!("{before} in {text}"));
            rest.split_once(after).unwrap().0.to_owned()
        };
        let msix = msix::manifest(&config).unwrap();
        for (before, after) in [("<DisplayName>", "<"), (" DisplayName=\"", "\"")] {
            assert_eq!(unescaped(&between(&msix, before, after)), config.app.display_name);
        }
        for kind in [AppKind::Desktop, AppKind::Terminal] {
            let metainfo = linux::metainfo(&config, kind, 0);
            assert_eq!(unescaped(&between(&metainfo, "<name>", "<")), config.app.display_name);
            let entry = linux::desktop_entry(&config, kind);
            let name = between(&entry, "\nName=", "\n");
            assert_eq!(name, config.app.display_name.replace('\\', r"\\"));
        }
    }

    #[test]
    fn xml_escaping_covers_everything_an_attribute_cannot_hold() {
        assert_eq!(escape_xml(r#"a&b<c>d"e'f"#), "a&amp;b&lt;c&gt;d&quot;e&apos;f");
    }
}
