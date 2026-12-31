//! Linux packages (Milestone 34): what a Linux desktop installs.
//!
//! - a **`.deb`** — Debian, Ubuntu, Kali, Mint, and the rest of the Debian
//!   family install it with `apt install ./app.deb`, which pulls in the
//!   GTK 4 and libsoup it depends on;
//! - an **`.rpm`** — Fedora, RHEL and its rebuilds, and openSUSE install it
//!   with `dnf install ./app.rpm` (or `zypper`), which pulls in GTK 4 and
//!   libsoup 3 the same way ([`rpm`]);
//! - a **pacman package** — Arch Linux, Manjaro, and EndeavourOS install it
//!   with `pacman -U app.pkg.tar` ([`pacman`]);
//! - a **tarball** — the same files under `<name>-<version>/`, for people
//!   who unpack and run, or a distribution's packager to start from;
//! - an **AppImage** — one self-contained file that runs on any recent
//!   distribution, built by `appimagetool` from an `AppDir`.
//!
//! Every package carries the desktop entry (`<id>.desktop`: the name the
//! launcher shows, the `%u` that hands a URL to the application, the URL
//! schemes it handles, and the window class that matches its windows to
//! it), the AppStream metadata software centres read, and the icon. What it
//! depends on is read from the executable itself ([`super::depends`]).
//!
//! A terminal application's `bin/<name>` is a one-line script that starts
//! the executable (in `lib/<name>/`) with `--tui`: the same executable may
//! hold a desktop backend too, and it has to be told, however the
//! application is started — by its desktop entry or by typing its name.
//!
//! The archives are reproducible: entries are sorted, every timestamp is
//! `SOURCE_DATE_EPOCH` (or zero), and owners are root. They are stored
//! uncompressed — `dpkg` accepts an uncompressed `data.tar`, and `pacman` an
//! uncompressed package — for the same reason the ZIP is: nothing depends on
//! a compressor's exact output. Where a format insists on gzip (the RPM
//! payload, pacman's `.MTREE`), the stream holds stored blocks
//! ([`gzip_stored`]).

pub mod pacman;
pub mod rpm;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::elf::Needs;
use super::{AppKind, depends};
use crate::config::Config;
use crate::error::{Error, Result};

/// One file in an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Its path, relative, with `/` separators.
    pub path: String,
    /// Its contents.
    pub data: Vec<u8>,
    /// Whether it is executable.
    pub executable: bool,
}

/// The time every entry carries: `SOURCE_DATE_EPOCH`, the reproducible-
/// builds convention, or the epoch.
///
/// # Errors
///
/// [`Error::Usage`] if the variable is set and is not a number: a package
/// dated 1970 is not what whoever set it asked for.
fn timestamp() -> Result<u64> {
    std::env::var_os("SOURCE_DATE_EPOCH").map_or(Ok(0), |value| timestamp_from(&value))
}

fn timestamp_from(value: &std::ffi::OsStr) -> Result<u64> {
    value.to_str().and_then(|value| value.parse().ok()).ok_or_else(|| {
        Error::Usage(format!(
            "SOURCE_DATE_EPOCH is {}, not a number of seconds",
            value.to_string_lossy()
        ))
    })
}

/// The largest number a tar header's eleven octal digits hold.
const LARGEST: u64 = 0o77_777_777_777;

/// An octal field of `width` bytes, NUL-terminated.
fn octal(value: u64, width: usize) -> Vec<u8> {
    let mut field = format!("{value:0digits$o}", digits = width - 1).into_bytes();
    field.push(0);
    field
}

/// A POSIX ustar archive of `files` (and the directories they are in),
/// sorted by path, each dated `time`.
///
/// # Errors
///
/// [`Error::Failed`] naming a path, size, or time that the format has no
/// room for: cut short, it would install as something else.
pub fn tar(files: &[File], time: u64) -> Result<Vec<u8>> {
    let mut entries: Vec<(String, Option<&File>)> = Vec::new();
    for file in files {
        // Each parent directory, once, before what is in it.
        let mut prefix = String::new();
        for part in
            file.path.split('/').collect::<Vec<_>>().split_last().map_or(&[][..], |(_, dirs)| dirs)
        {
            prefix.push_str(part);
            prefix.push('/');
            if !entries.iter().any(|(path, _)| *path == prefix) {
                entries.push((prefix.clone(), None));
            }
        }
        entries.push((file.path.clone(), Some(file)));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries.dedup_by(|left, right| left.0 == right.0);

    if time > LARGEST {
        return Err(Error::Failed(format!("a tar archive cannot be dated {time}")));
    }
    let mut out = Vec::new();
    for (path, file) in entries {
        let mut header = [0_u8; 512];
        let (name, prefix) = split_path(&path)
            .ok_or_else(|| Error::Failed(format!("{path} is too long a path for a tar archive")))?;
        if file.is_some_and(|file| file.data.len() as u64 > LARGEST) {
            return Err(Error::Failed(format!("{path} is too large for a tar archive (8 GiB)")));
        }
        header[..name.len()].copy_from_slice(name.as_bytes());
        let (mode, size, kind) = match file {
            Some(file) => {
                (if file.executable { 0o755 } else { 0o644 }, file.data.len() as u64, b'0')
            }
            None => (0o755, 0, b'5'),
        };
        header[100..108].copy_from_slice(&octal(mode, 8));
        header[108..116].copy_from_slice(&octal(0, 8));
        header[116..124].copy_from_slice(&octal(0, 8));
        header[124..136].copy_from_slice(&octal(size, 12));
        header[136..148].copy_from_slice(&octal(time, 12));
        header[156] = kind;
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        header[265..269].copy_from_slice(b"root");
        header[297..301].copy_from_slice(b"root");
        header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        // The checksum is computed with its own field as spaces.
        header[148..156].copy_from_slice(b"        ");
        let checksum: u64 = header.iter().map(|byte| u64::from(*byte)).sum();
        header[148..155].copy_from_slice(&octal(checksum, 7));
        header[155] = b' ';
        out.extend_from_slice(&header);
        if let Some(file) = file {
            out.extend_from_slice(&file.data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
    }
    // Two zero blocks end the archive.
    out.resize(out.len() + 1024, 0);
    Ok(out)
}

/// `path` as ustar holds it: a name of at most 100 bytes, after a prefix of
/// at most 155 that ends before a `/`. `None` when no `/` splits it so.
fn split_path(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some((path, ""));
    }
    path.match_indices('/')
        .filter_map(|(at, _)| Some((path.get(at + 1..)?, path.get(..at)?)))
        .find(|(name, prefix)| (1..=100).contains(&name.len()) && prefix.len() <= 155)
}

/// A gzip stream (RFC 1952) of `data` in stored deflate blocks: valid for
/// every reader, identical on every machine, and needing no compressor.
#[must_use]
pub fn gzip_stored(data: &[u8]) -> Vec<u8> {
    // No name, no time, "Unix".
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    let mut blocks = data.chunks(usize::from(u16::MAX)).peekable();
    if blocks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none()));
        let length = u16::try_from(block.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&crc32fast::hash(data).to_le_bytes());
    // ISIZE is the length modulo 2^32.
    let length = u32::try_from(data.len() as u64 & u64::from(u32::MAX)).unwrap_or(u32::MAX);
    out.extend_from_slice(&length.to_le_bytes());
    out
}

/// A `.deb`: an `ar` archive of `debian-binary`, `control.tar`, and
/// `data.tar`, in that order (`deb(5)`), each dated `time`.
///
/// # Errors
///
/// As [`tar`], or [`Error::Failed`] if the package is too large.
pub fn deb(control: &[File], data: &[File], time: u64) -> Result<Vec<u8>> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, contents) in [
        ("debian-binary", b"2.0\n".to_vec()),
        ("control.tar", tar(control, time)?),
        ("data.tar", tar(data, time)?),
    ] {
        // Ten decimal digits, and twelve for the time, which `tar` checked.
        if contents.len() as u64 > 9_999_999_999 {
            return Err(Error::Failed("a .deb holds less than 10 GB".to_owned()));
        }
        let header =
            format!("{name:<16}{time:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 100_644, contents.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&contents);
        if contents.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    Ok(out)
}

/// The Debian architecture this build is for.
#[must_use]
pub fn debian_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "i386",
        "arm" => "armhf",
        "riscv64" => "riscv64",
        other => other,
    }
}

/// The RPM name for this build's architecture.
#[must_use]
pub fn rpm_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86" => "i686",
        "arm" => "armv7hl",
        other => other,
    }
}

/// The pacman name for this build's architecture.
#[must_use]
pub fn pacman_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86" => "i686",
        "arm" => "armv7h",
        other => other,
    }
}

/// A desktop entry's string value. The specification gives a backslash,
/// a line break, and a leading space their own escapes; a raw line break
/// would start another key.
fn desktop_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, character) in text.chars().enumerate() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' if at == 0 => out.push_str("\\s"),
            other => out.push(other),
        }
    }
    out
}

/// The desktop entry (`<id>.desktop`). Its `Exec` needs no quoting: the
/// command is `app.name`, which holds only letters, digits, `-`, and `_`.
#[must_use]
pub fn desktop_entry(config: &Config, kind: AppKind) -> String {
    let app = &config.app;
    let mut entry = match kind {
        AppKind::Desktop => format!(
            "[Desktop Entry]\nType=Application\nVersion=1.5\nName={}\nExec={} %u\nIcon={}\nTerminal=false\nStartupNotify=true\nStartupWMClass={}\nCategories=Utility;\n",
            desktop_string(&app.display_name),
            app.name,
            app.id,
            app.id
        ),
        // A terminal application opens in the desktop's terminal: it has no
        // window of its own to announce or to match.
        AppKind::Terminal => format!(
            "[Desktop Entry]\nType=Application\nVersion=1.5\nName={}\nExec={} %u\nIcon={}\nTerminal=true\nCategories=Utility;ConsoleOnly;\n",
            desktop_string(&app.display_name),
            app.name,
            app.id
        ),
    };
    if let Some(description) = &app.description {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(entry, "Comment={}", desktop_string(description));
    }
    if !app.url_schemes.is_empty() {
        entry.push_str("MimeType=");
        for scheme in &app.url_schemes {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "formatting into a `String` cannot fail"
            )]
            let _ = write!(entry, "x-scheme-handler/{scheme};");
        }
        entry.push('\n');
    }
    entry
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The AppStream metadata (`<id>.metainfo.xml`) software centres read.
///
/// It carries what `appstreamcli validate` requires of a desktop
/// application — a description, and a date on each release (`time`, the
/// package's own, so the file stays reproducible) — because GNOME Software
/// and Discover leave out a component that fails validation.
#[must_use]
pub fn metainfo(config: &Config, kind: AppKind, time: u64) -> String {
    let app = &config.app;
    let summary = app.description.as_deref().unwrap_or(&app.display_name);
    // A terminal application is a console application to AppStream, found
    // by the command it provides.
    let (component, provides) = match kind {
        AppKind::Desktop => ("desktop-application", String::new()),
        AppKind::Terminal => (
            "console-application",
            format!(
                "  <provides>\n    <binary>{}</binary>\n  </provides>\n",
                xml_escape(&app.name)
            ),
        ),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<component type=\"{component}\">\n  <id>{id}</id>\n  <name>{name}</name>\n  <summary>{summary}</summary>\n  <description>\n    <p>{summary}</p>\n  </description>\n  <metadata_license>CC0-1.0</metadata_license>\n  <launchable type=\"desktop-id\">{id}.desktop</launchable>\n{provides}  <releases>\n    <release version=\"{version}\" date=\"{date}\"/>\n  </releases>\n</component>\n",
        id = xml_escape(&app.id),
        name = xml_escape(&app.display_name),
        summary = xml_escape(summary),
        version = xml_escape(&app.version),
        date = iso_date(time),
    )
}

/// `seconds` since the epoch as an ISO 8601 date (`YYYY-MM-DD`, UTC).
fn iso_date(seconds: u64) -> String {
    let (year, month, day) = civil_date(seconds);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The year, month, and day of `seconds` since the epoch, in UTC.
pub(crate) fn civil_date(seconds: u64) -> (i64, i64, i64) {
    // Howard Hinnant's days-to-civil, on days since 1970-01-01.
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX / 2) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The Debian package name: lower case, `[a-z0-9+.-]`.
fn package_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "+.-".contains(c) { c } else { '-' })
        .collect()
}

/// Who made the package, as Debian's `Maintainer` and the other formats'
/// packager are written: `Name <address>`. `app.publisher` is an X.500 name
/// for Windows (`CN=Example Ltd, O=Example`), whose `CN` is the name, unless
/// it is already written this way.
fn packager(config: &Config) -> String {
    let publisher = config.app.publisher.as_deref().unwrap_or("unknown");
    if publisher.contains('<') {
        return publisher.to_owned();
    }
    format!("{} <unknown@localhost>", super::msix::publisher_display_name(publisher))
}

/// The `control` file. Its fields are one line each; the configuration
/// refuses a line break in any of them (`Config::validate`).
#[must_use]
pub fn control(config: &Config, installed_kib: u64, needs: &Needs) -> String {
    let app = &config.app;
    let summary = app.description.as_deref().unwrap_or(&app.display_name);
    let depends = depends::debian(needs)
        .into_iter()
        .map(|(name, oldest)| match oldest {
            Some(oldest) => format!("{name} (>= {oldest})"),
            None => name,
        })
        .collect::<Vec<_>>()
        .join(", ");
    let depends = if depends.is_empty() { String::new() } else { format!("Depends: {depends}\n") };
    format!(
        "Package: {}\nVersion: {}\nArchitecture: {}\nMaintainer: {}\nInstalled-Size: {installed_kib}\n{depends}Section: misc\nPriority: optional\nDescription: {summary}\n",
        package_name(&app.name),
        app.version,
        debian_architecture(),
        packager(config),
    )
}

/// What a package is made of, read and checked once for every format.
struct Contents {
    executable: Vec<u8>,
    /// What the executable needs installed.
    needs: Needs,
    /// The icon, its folder in the hicolor theme, and its extension.
    icon: Option<(Vec<u8>, String, &'static str)>,
    /// The time every file carries.
    time: u64,
}

impl Contents {
    fn read(executable: &Path, icon: Option<&Path>) -> Result<Self> {
        let data = read(executable, "the built executable")?;
        let needs = super::elf::needs(&data).ok_or_else(|| {
            Error::Failed(format!("{} is not a Linux executable", executable.display()))
        })?;
        for library in depends::unknown(&needs) {
            eprintln!(
                "package: warning: the application links {library}, which no .deb or pacman \
                 package is known for: those packages will not ask for it"
            );
        }
        let icon = icon
            .map(|path| {
                let data = read(path, "the icon")?;
                let (folder, extension) = icon_slot(&data).ok_or_else(|| {
                    Error::Usage(format!(
                        "app.icon {} is neither a PNG nor an SVG, which are what a Linux \
                         desktop shows",
                        path.display()
                    ))
                })?;
                Ok::<_, Error>((data, folder, extension))
            })
            .transpose()?;
        Ok(Self { executable: data, needs, icon, time: timestamp()? })
    }
}

/// The files the application installs, under `prefix` (`usr/` in a
/// `.deb`, nothing in a tarball), with the icon if it has one.
fn installed_files(config: &Config, kind: AppKind, contents: &Contents, prefix: &str) -> Vec<File> {
    let app = &config.app;
    let name = &app.name;
    let program = |path: String, data: Vec<u8>| File { path, data, executable: true };
    let mut files = match kind {
        AppKind::Desktop => {
            vec![program(format!("{prefix}bin/{name}"), contents.executable.clone())]
        }
        AppKind::Terminal => vec![
            // Found from where the script is, so an unpacked tarball and an
            // AppImage run too. `name` needs no quoting (`Config::validate`).
            program(
                format!("{prefix}bin/{name}"),
                format!(
                    "#!/bin/sh\nexec \"$(dirname \"$(readlink -f \"$0\")\")/../lib/{name}/{name}\" --tui \"$@\"\n"
                )
                .into_bytes(),
            ),
            program(format!("{prefix}lib/{name}/{name}"), contents.executable.clone()),
        ],
    };
    files.extend([
        File {
            path: format!("{prefix}share/applications/{}.desktop", app.id),
            data: desktop_entry(config, kind).into_bytes(),
            executable: false,
        },
        File {
            path: format!("{prefix}share/metainfo/{}.metainfo.xml", app.id),
            data: metainfo(config, kind, contents.time).into_bytes(),
            executable: false,
        },
    ]);
    if let Some((icon, folder, extension)) = &contents.icon {
        files.push(File {
            path: format!("{prefix}share/icons/hicolor/{folder}/apps/{}.{extension}", app.id),
            data: icon.clone(),
            executable: false,
        });
    }
    files
}

/// Where an icon goes in the hicolor theme: a PNG by its width, an SVG as
/// scalable. `None` for anything else (an `.ico`, say): installed under
/// either name, no desktop could show it.
fn icon_slot(icon: &[u8]) -> Option<(String, &'static str)> {
    if icon.starts_with(b"\x89PNG\r\n\x1a\n") && icon.len() >= 24 {
        let width = u32::from_be_bytes([icon[16], icon[17], icon[18], icon[19]]);
        return Some((format!("{width}x{width}"), "png"));
    }
    // An XML declaration, comments, and a DOCTYPE may come before the root.
    let text = std::str::from_utf8(icon).ok()?;
    let starts = text.trim_start_matches('\u{feff}').trim_start().starts_with('<');
    (starts && text.contains("<svg")).then(|| ("scalable".to_owned(), "svg"))
}

fn read(path: &Path, what: &str) -> Result<Vec<u8>> {
    std::fs::read(path)
        .map_err(|cause| Error::Io { what: format!("read {what} at {}", path.display()), cause })
}

/// Builds the `.deb` and returns its path.
///
/// # Errors
///
/// The executable or icon could not be read, or the package written.
pub fn build_deb(
    output: &Path,
    executable: &Path,
    icon: Option<&Path>,
    config: &Config,
    kind: AppKind,
) -> Result<PathBuf> {
    let contents = Contents::read(executable, icon)?;
    let data = installed_files(config, kind, &contents, "./usr/");
    let installed: u64 = data.iter().map(|file| file.data.len() as u64).sum::<u64>().div_ceil(1024);
    let control_files = [File {
        path: "./control".to_owned(),
        data: control(config, installed, &contents.needs).into_bytes(),
        executable: false,
    }];
    let path = output.join(format!(
        "{}_{}_{}.deb",
        package_name(&config.app.name),
        config.app.version,
        debian_architecture()
    ));
    crate::files::write(&path, deb(&control_files, &data, contents.time)?)?;
    Ok(path)
}

/// Builds the `.rpm` and returns its path.
///
/// # Errors
///
/// As [`build_deb`].
pub fn build_rpm(
    output: &Path,
    executable: &Path,
    icon: Option<&Path>,
    config: &Config,
    kind: AppKind,
) -> Result<PathBuf> {
    let contents = Contents::read(executable, icon)?;
    let files = installed_files(config, kind, &contents, "usr/");
    let name = package_name(&config.app.name);
    let package = rpm::rpm(
        &rpm::Metadata {
            name: &name,
            version: &config.app.version,
            release: "1",
            summary: config.app.description.as_deref().unwrap_or(&config.app.display_name),
            packager: &packager(config),
            arch: rpm_architecture(),
            requires: &depends::rpm(&contents.needs),
        },
        &files,
        contents.time,
    )?;
    let path = output.join(format!("{name}-{}-1.{}.rpm", config.app.version, rpm_architecture()));
    crate::files::write(&path, &package)?;
    Ok(path)
}

/// Builds the pacman package and returns its path.
///
/// # Errors
///
/// As [`build_deb`].
pub fn build_pacman(
    output: &Path,
    executable: &Path,
    icon: Option<&Path>,
    config: &Config,
    kind: AppKind,
) -> Result<PathBuf> {
    let contents = Contents::read(executable, icon)?;
    let files = installed_files(config, kind, &contents, "usr/");
    let name = package_name(&config.app.name);
    let package = pacman::package(
        &pacman::Metadata {
            name: &name,
            version: &config.app.version,
            release: "1",
            description: config.app.description.as_deref().unwrap_or(&config.app.display_name),
            packager: &packager(config),
            arch: pacman_architecture(),
            depends: &depends::arch(&contents.needs),
        },
        &files,
        contents.time,
    )?;
    let path =
        output.join(format!("{name}-{}-1-{}.pkg.tar", config.app.version, pacman_architecture()));
    crate::files::write(&path, &package)?;
    Ok(path)
}

/// Builds the tarball and returns its path.
///
/// # Errors
///
/// As [`build_deb`].
pub fn build_tar(
    output: &Path,
    executable: &Path,
    icon: Option<&Path>,
    config: &Config,
    kind: AppKind,
) -> Result<PathBuf> {
    let contents = Contents::read(executable, icon)?;
    let root = format!("{}-{}/", config.app.name, config.app.version);
    let files = installed_files(config, kind, &contents, &root);
    let path = output.join(format!(
        "{}-{}-linux-{}.tar",
        config.app.name,
        config.app.version,
        std::env::consts::ARCH
    ));
    crate::files::write(&path, tar(&files, contents.time)?)?;
    Ok(path)
}

/// Lays out an `AppDir` and runs `appimagetool` on it, returning the
/// AppImage's path.
///
/// # Errors
///
/// `appimagetool` is not installed or failed, or a file could not be
/// written.
pub fn build_appimage(
    output: &Path,
    executable: &Path,
    icon: Option<&Path>,
    config: &Config,
    kind: AppKind,
) -> Result<PathBuf> {
    let tool = which("appimagetool").ok_or_else(|| Error::ToolMissing {
        tool: "appimagetool",
        hint:
            "download it from https://github.com/AppImage/appimagetool/releases and put it on PATH"
                .to_owned(),
        cause: None,
    })?;
    let contents = Contents::read(executable, icon)?;
    let appdir = output.join(format!("{}.AppDir", config.app.name));
    crate::error::clear_directory(&appdir)?;
    let mut files = installed_files(config, kind, &contents, "usr/");
    // The AppDir's root holds the desktop entry, the icon, and `AppRun`.
    files.push(File {
        path: format!("{}.desktop", config.app.id),
        data: desktop_entry(config, kind).into_bytes(),
        executable: false,
    });
    if let Some((icon, _, extension)) = &contents.icon {
        files.push(File {
            path: format!("{}.{extension}", config.app.id),
            data: icon.clone(),
            executable: false,
        });
    }
    files.push(File {
        path: "AppRun".to_owned(),
        data: format!(
            "#!/bin/sh\nexec \"$(dirname \"$(readlink -f \"$0\")\")/usr/bin/{}\" \"$@\"\n",
            config.app.name
        )
        .into_bytes(),
        executable: true,
    });
    for file in &files {
        let path = appdir.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|cause| Error::Io {
                what: format!("create {}", parent.display()),
                cause,
            })?;
        }
        crate::files::write(&path, &file.data)?;
        #[cfg(unix)]
        if file.executable {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).map_err(
                |cause| Error::Io { what: format!("make {} executable", path.display()), cause },
            )?;
        }
    }
    let path = output.join(format!(
        "{}-{}-{}.AppImage",
        config.app.name,
        config.app.version,
        std::env::consts::ARCH
    ));
    crate::files::produce(&path, |partial| {
        crate::toolchain::checked(
            "appimagetool",
            "put it on PATH",
            std::process::Command::new(&tool)
                .arg(&appdir)
                .arg(partial)
                .env("ARCH", std::env::consts::ARCH),
        )
    })?;
    Ok(path)
}

/// `program` on `PATH`.
#[must_use]
pub fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join(program))
        .find(|path| path.is_file())
}

/// A distribution tool a read-back test runs, or `None` (and a skip line)
/// when it is not installed (L11-F2). CI lists the tools each job installs
/// in `RUSTNATIVE_PACKAGING_REQUIRED` (space-separated); a listed tool that
/// is missing fails the test instead of skipping it.
#[cfg(test)]
pub(crate) fn tool_or_skip(program: &str) -> Option<PathBuf> {
    found_or_skip(which(program), program)
}

/// The same for a tool that was looked for elsewhere than on `PATH`, such as
/// the Windows SDK's `signtool`.
#[cfg(test)]
pub(crate) fn found_or_skip(found: Option<PathBuf>, program: &str) -> Option<PathBuf> {
    let required = std::env::var("RUSTNATIVE_PACKAGING_REQUIRED").unwrap_or_default();
    let found = tool_in(found, program, &required);
    if found.is_none() {
        say_skipped(&format!("{program} is not installed"));
    }
    found
}

/// Says that the calling test, or a part of it, is skipped, where cargo does
/// not hide it and the gate names it.
#[cfg(test)]
pub(crate) fn say_skipped(reason: &str) {
    let thread = std::thread::current();
    rustnative_web_testing::skipped(thread.name().unwrap_or("a test"), reason);
}

#[cfg(test)]
fn tool_in(found: Option<PathBuf>, program: &str, required: &str) -> Option<PathBuf> {
    assert!(
        found.is_some() || !required.split_whitespace().any(|tool| tool == program),
        "{program} is required (RUSTNATIVE_PACKAGING_REQUIRED) but is not installed"
    );
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "rpm is required")]
    fn a_required_tool_that_is_missing_fails_instead_of_skipping() {
        let _ = tool_in(None, "rpm", "dpkg-deb rpm");
    }

    #[test]
    fn a_missing_tool_skips_when_not_required() {
        assert_eq!(tool_in(None, "rpm", "dpkg-deb"), None);
        assert_eq!(tool_in(Some("/bin/rpm".into()), "rpm", "rpm"), Some("/bin/rpm".into()));
    }

    fn config() -> Config {
        let mut config = Config::template("notes");
        config.app.id = "com.example.Notes".to_owned();
        config.app.description = Some("Take notes & keep them".to_owned());
        config.app.url_schemes = vec!["notes".to_owned()];
        config
    }

    fn needs(libraries: &[&str]) -> Needs {
        super::super::elf::needs(&super::super::elf::sample(libraries)).unwrap()
    }

    #[test]
    fn a_terminal_application_opens_in_a_terminal() {
        let entry = desktop_entry(&config(), AppKind::Terminal);
        assert!(entry.contains("Terminal=true\n") && entry.contains("ConsoleOnly;"), "{entry}");
        assert!(!entry.contains("StartupWMClass"), "it has no window to match");
        let info = metainfo(&config(), AppKind::Terminal, 0);
        assert!(info.contains("<component type=\"console-application\">"));
        assert!(info.contains("<binary>notes</binary>"), "{info}");
    }

    // L10-F20, L10.13: every format, for a terminal application whose
    // executable links GTK, as the project template's does.
    #[test]
    fn a_terminal_package_asks_for_what_its_binary_links_and_starts_it_in_the_terminal() {
        let (directory, executable) = scratch("terminal");
        let control = control(&config(), 12, &needs(&["libgtk-4.so.1", "libc.so.6"]));
        assert!(control.contains("\nDepends: libgtk-4-1 (>= 4.14), libc6\n"), "{control}");
        let plain = control_line(&needs(&["libc.so.6"]));
        assert_eq!(plain.as_deref(), Some("Depends: libc6"));
        assert_eq!(control_line(&needs(&[])), None, "a static executable needs nothing");
        for (build, declared) in [
            (build_deb as Build, "libgtk-4-1 (>= 4.14)"),
            (build_pacman, "depend = gtk4>=4.14\n"),
            // A tarball declares nothing.
            (build_tar, ""),
        ] {
            let path =
                build(&directory, &executable, None, &config(), AppKind::Terminal).expect("built");
            let package = std::fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&package);
            assert!(text.contains("lib/notes/notes\" --tui \"$@\"\n"), "{}", path.display());
            assert!(text.contains(declared), "{} declares {declared}", path.display());
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }

    type Build = fn(&Path, &Path, Option<&Path>, &Config, AppKind) -> Result<PathBuf>;

    fn control_line(needs: &Needs) -> Option<String> {
        let control = control(&config(), 12, needs);
        control.lines().find(|line| line.starts_with("Depends:")).map(str::to_owned)
    }

    // L10.13: started as the desktop entry and a shell start it.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unpacked_terminal_application_is_started_with_tui() {
        let Some(tar) = tool_or_skip("tar") else { return };
        // Any executable that prints its arguments; Alpine's is a link to
        // busybox, which goes by the name it is run as. So does Ubuntu's,
        // which keeps the one that does not beside it.
        let gnu = Path::new("/usr/bin/gnuecho");
        let echo = if gnu.exists() { gnu } else { Path::new("/bin/echo") };
        let echo = std::fs::canonicalize(echo).unwrap();
        if echo.file_name().is_none_or(|name| name != "echo" && name != "gnuecho") {
            say_skipped(&format!("{} is not echo itself", echo.display()));
            return;
        }
        let (directory, _) = scratch("unpacked");
        let path = build_tar(&directory, &echo, None, &config(), AppKind::Terminal).expect("built");
        let unpacked = std::process::Command::new(tar)
            .arg("-xf")
            .arg(&path)
            .arg("-C")
            .arg(&directory)
            .status()
            .unwrap();
        assert!(unpacked.success());
        let installed = directory.join(format!("notes-{}/bin/notes", config().app.version));
        let output =
            std::process::Command::new(installed).arg("notes://a b").output().expect("starts");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "--tui notes://a b\n");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    // L10-F8, L10-F16 (3)
    #[test]
    fn no_text_can_add_a_key_to_the_desktop_entry() {
        let mut config = config();
        config.app.display_name = " Notes\nExec=evil".to_owned();
        config.app.description = Some("a\\b\r\nHidden=true".to_owned());
        let entry = desktop_entry(&config, AppKind::Desktop);
        assert_eq!(entry.lines().filter(|line| line.starts_with("Exec=")).count(), 1, "{entry}");
        assert!(entry.contains("Name=\\sNotes\\nExec=evil\n"), "{entry}");
        assert!(entry.contains("Comment=a\\\\b\\r\\nHidden=true\n"), "{entry}");
    }

    // L10-F16 (3)
    #[test]
    fn an_icon_is_installed_as_what_it_is() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&[0, 0, 1, 0, 0, 0, 1, 0]);
        assert_eq!(icon_slot(&png), Some(("256x256".to_owned(), "png")));
        let svg = b"<?xml version=\"1.0\"?>\n<!-- by hand -->\n<svg/>";
        assert_eq!(icon_slot(svg), Some(("scalable".to_owned(), "svg")));
        assert_eq!(icon_slot(b"\0\0\x01\0\x01\0"), None, "an .ico was installed as .svg");
        assert_eq!(icon_slot(b"see <svg"), None);
    }

    // Task 9.2
    #[test]
    fn a_malformed_source_date_epoch_is_refused() {
        assert_eq!(timestamp_from("1700000000".as_ref()).unwrap(), 1_700_000_000);
        for value in ["", "yesterday", "-1", "1.5"] {
            assert!(timestamp_from(value.as_ref()).is_err(), "{value:?}");
        }
    }

    // Task 9.2: the same inputs give the same bytes, in every format this
    // module writes itself, wherever and whenever they are packaged.
    #[test]
    fn every_format_is_reproducible() {
        let (first, executable) = scratch("reproducible-1");
        let (second, copy) = scratch("reproducible-2");
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        for build in [build_deb as Build, build_rpm, build_pacman, build_tar] {
            for kind in [AppKind::Desktop, AppKind::Terminal] {
                let one = build(&first, &executable, None, &config(), kind).unwrap();
                let two = build(&second, &copy, None, &config(), kind).unwrap();
                assert_eq!(one.file_name(), two.file_name());
                assert!(
                    std::fs::read(&one).unwrap() == std::fs::read(&two).unwrap(),
                    "{} differs between two builds",
                    one.display()
                );
            }
        }
        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
    }

    // Task 9.3: Ctrl+C in the middle of a package, in every format this
    // module writes itself: what is there is the whole package or none.
    #[test]
    fn killed_packaging_leaves_whole_packages() {
        const TARGET: &str = "RUSTNATIVE_TEST_KILLED_PACKAGING";
        const FORMATS: [Build; 4] = [build_deb, build_rpm, build_pacman, build_tar];
        let package = |folder: &Path, executable: &Path| {
            FORMATS.map(|build| {
                build(folder, executable, None, &config(), AppKind::Desktop).expect("built")
            })
        };
        if let Some(folder) = std::env::var_os(TARGET) {
            // The child: it packages until it is killed.
            let folder = PathBuf::from(folder);
            loop {
                package(&folder, &folder.join("notes"));
            }
        }
        let (whole, executable) = scratch("killed-whole");
        let (folder, copy) = scratch("killed");
        // Large enough that much of the time is spent writing.
        let mut program = std::fs::read(&executable).unwrap();
        program.extend((0..1_u32 << 18).flat_map(u32::to_le_bytes));
        std::fs::write(&executable, &program).unwrap();
        std::fs::write(&copy, &program).unwrap();
        let wanted = package(&whole, &executable);
        for round in 0..6 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "package::linux::tests::killed_packaging_leaves_whole_packages"])
                .env(TARGET, &folder)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let last = folder.join(wanted[3].file_name().unwrap());
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(120);
            while !last.exists() && std::time::Instant::now() < limit {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Then somewhere else in a later pass each time.
            std::thread::sleep(std::time::Duration::from_millis(300 + 71 * round));
            child.kill().unwrap();
            child.wait().unwrap();
            for path in &wanted {
                let found = std::fs::read(folder.join(path.file_name().unwrap())).unwrap();
                assert!(found == std::fs::read(path).unwrap(), "{} is not whole", path.display());
            }
        }
        std::fs::remove_dir_all(&whole).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_desktop_entry_hands_urls_to_the_application_and_names_its_windows() {
        let entry = desktop_entry(&config(), AppKind::Desktop);
        assert!(entry.starts_with("[Desktop Entry]\n"));
        for line in [
            "Exec=notes %u",
            "Icon=com.example.Notes",
            "StartupWMClass=com.example.Notes",
            "MimeType=x-scheme-handler/notes;",
        ] {
            assert!(entry.lines().any(|candidate| candidate == line), "{line} in\n{entry}");
        }
        let info = metainfo(&config(), AppKind::Desktop, 951_782_400);
        assert!(info.contains("<summary>Take notes &amp; keep them</summary>"));
        assert!(info.contains("<description>\n    <p>Take notes &amp; keep them</p>"));
        assert!(info.contains("date=\"2000-02-29\""), "{info}");
    }

    #[test]
    fn dates_are_iso_8601_in_utc() {
        assert_eq!(iso_date(0), "1970-01-01");
        assert_eq!(iso_date(951_782_400), "2000-02-29");
        assert_eq!(iso_date(1_791_158_399), "2026-10-04");
        assert_eq!(iso_date(4_102_444_800), "2100-01-01");
    }

    /// Where `desktop-file-validate` is installed, the desktop entry passes
    /// it.
    #[test]
    fn desktop_file_utils_validates_the_entry() {
        let Some(tool) = tool_or_skip("desktop-file-validate") else { return };
        let (directory, _) = scratch("desktop");
        let path = directory.join("com.example.Notes.desktop");
        std::fs::write(&path, desktop_entry(&config(), AppKind::Desktop)).expect("written");
        let output = std::process::Command::new(tool).arg(&path).output().expect("runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Where `appstreamcli` is installed, the metadata has none of the
    /// errors software centres check for before listing a component.
    #[test]
    fn appstream_itself_validates_the_metadata() {
        let Some(tool) = tool_or_skip("appstreamcli") else { return };
        let (directory, _) = scratch("metainfo");
        let path = directory.join("com.example.Notes.metainfo.xml");
        std::fs::write(&path, metainfo(&config(), AppKind::Desktop, 0)).expect("written");
        let output = std::process::Command::new(tool)
            .args(["validate", "--no-net"])
            .arg(&path)
            .output()
            .expect("appstreamcli runs");
        // An error (`E:`) is what makes a software centre drop the
        // component; a warning such as a missing homepage is the author's
        // to add, from information `rustnative.toml` does not carry.
        let report = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert!(!report.lines().any(|line| line.starts_with("E:")), "{report}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_tar_header_is_valid_ustar_and_files_are_block_aligned() {
        let file = File { path: "a/b.txt".to_owned(), data: b"hello".to_vec(), executable: false };
        let archive = tar(std::slice::from_ref(&file), 0).unwrap();
        let again = tar(&[file], 0).unwrap();
        // A directory entry, the file's header and one data block, and the end.
        assert_eq!(archive.len(), 512 + 512 + 512 + 1024);
        assert_eq!(&archive[..2], b"a/");
        assert_eq!(archive[156], b'5');
        let file = &archive[512..1024];
        assert_eq!(&file[..7], b"a/b.txt");
        assert_eq!(&file[257..263], b"ustar\0");
        let stored = u64::from_str_radix(std::str::from_utf8(&file[148..154]).expect("ascii"), 8)
            .expect("octal");
        let mut blank = file.to_vec();
        blank[148..156].copy_from_slice(b"        ");
        assert_eq!(
            stored,
            blank.iter().map(|byte| u64::from(*byte)).sum::<u64>(),
            "the header checksum"
        );
        assert_eq!(&archive[1024..1029], b"hello");
        assert_eq!(again, archive, "reproducible");
    }

    #[test]
    fn a_long_non_ascii_path_splits_at_a_slash_not_inside_a_character() {
        let folder = "é".repeat(45);
        let path = format!("a/{folder}/{folder}/x");
        let archive = tar(&[File { path, data: Vec::new(), executable: false }], 0).unwrap();
        // The entries are `a/`, `a/é…/`, `a/é…/é…/`, and the file; the third
        // one's prefix is `a/é…`.
        let prefix = format!("a/{folder}\0");
        assert_eq!(&archive[1024 + 345..1024 + 345 + prefix.len()], prefix.as_bytes());
    }

    // L10-F16: a name cut to fit would install under another path.
    #[test]
    fn a_path_ustar_cannot_hold_is_refused() {
        let long = "x".repeat(101);
        for path in [long.clone(), format!("a/{long}"), format!("{long}{long}/x")] {
            let file = File { path: path.clone(), data: Vec::new(), executable: false };
            let error = tar(&[file], 0).unwrap_err().to_string();
            assert!(error.contains("too long"), "{path}: {error}");
        }
        // Split at the last `/` that leaves both halves room, not the last
        // one the prefix has room for, which may leave a name of 101 bytes.
        let deep = format!("{}/{}/{}", "a".repeat(60), "b".repeat(60), "c".repeat(60));
        let (name, prefix) = split_path(&deep).unwrap();
        assert_eq!(format!("{prefix}/{name}"), deep);
        assert!(name.len() <= 100 && prefix.len() <= 155);
    }

    #[test]
    fn a_deb_is_an_ar_archive_of_the_three_members() {
        let package = deb(
            &[File {
                path: "./control".to_owned(),
                data: b"Package: x\n".to_vec(),
                executable: false,
            }],
            &[],
            0,
        )
        .unwrap();
        assert!(package.starts_with(b"!<arch>\ndebian-binary   "));
        let text = String::from_utf8_lossy(&package);
        let order = ["debian-binary", "control.tar", "data.tar"]
            .map(|member| text.find(member).expect(member));
        assert!(order[0] < order[1] && order[1] < order[2], "dpkg reads the members in this order");
        let control = control(&config(), 12, &needs(&["libc.so.6"]));
        assert!(control.contains("Package: notes\nVersion: "), "{control}");
        assert!(control.contains("Maintainer: Example <unknown@localhost>\n"), "{control}");
    }

    #[test]
    fn a_stored_gzip_stream_carries_the_data_its_crc_and_its_length() {
        let data = vec![7_u8; 70_000];
        let stream = gzip_stored(&data);
        assert_eq!(&stream[..3], &[0x1f, 0x8b, 8]);
        // Two blocks: 65535 bytes, not final; then the rest, final.
        assert_eq!(stream[10], 0);
        assert_eq!(&stream[11..15], &[0xff, 0xff, 0, 0]);
        let second = 10 + 5 + 65_535;
        assert_eq!(stream[second], 1);
        assert_eq!(stream.len(), second + 5 + (70_000 - 65_535) + 8);
        let tail = &stream[stream.len() - 8..];
        assert_eq!(&tail[..4], &crc32fast::hash(&data).to_le_bytes());
        assert_eq!(&tail[4..], &70_000_u32.to_le_bytes());
        // An empty stream still has its one, final, empty block.
        assert_eq!(gzip_stored(&[]).len(), 10 + 5 + 8);
    }

    /// Where `gzip` is installed (every distribution), it decompresses the
    /// stream to the data.
    #[test]
    fn gzip_itself_reads_a_stored_stream() {
        use std::io::Write as _;

        let Some(tool) = tool_or_skip("gzip") else { return };
        let data = (0..200_000_u32)
            .map(|value| u8::try_from(value % 251).expect("under 256"))
            .collect::<Vec<_>>();
        let mut child = std::process::Command::new(tool)
            .args(["-d", "-c"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("gzip runs");
        child.stdin.take().expect("stdin").write_all(&gzip_stored(&data)).expect("written");
        let output = child.wait_with_output().expect("gzip finishes");
        assert!(output.status.success());
        assert_eq!(output.stdout, data);
    }

    /// A scratch directory holding a stand-in executable.
    fn scratch(what: &str) -> (PathBuf, PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("rustnative-{what}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a temporary directory");
        let executable = directory.join("notes");
        let linked = super::super::elf::sample(&["libgtk-4.so.1", "libc.so.6"]);
        std::fs::write(&executable, linked).expect("written");
        (directory, executable)
    }

    /// Where `dpkg-deb` is installed (the Debian family), it reads the
    /// package's control file and file list.
    #[test]
    fn dpkg_itself_reads_the_deb() {
        let Some(tool) = tool_or_skip("dpkg-deb") else { return };
        let (directory, executable) = scratch("deb");
        let path =
            build_deb(&directory, &executable, None, &config(), AppKind::Desktop).expect("built");
        let run = |flag: &str| {
            let output =
                std::process::Command::new(&tool).arg(flag).arg(&path).output().expect("runs");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        assert!(run("-I").contains("Package: notes"));
        assert!(run("-c").contains("./usr/bin/notes"));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Each installed linter's errors on its own family's package, except
    /// those about what `rustnative.toml` does not say. Linux alone has them:
    /// a step that runs every ignored test on Windows had two that did nothing.
    #[cfg(target_os = "linux")]
    fn linted() -> Vec<(&'static str, Vec<String>)> {
        let linters: [(&'static str, Build, &[&str]); 3] = [
            ("lintian", build_deb, &["no-copyright-file", "no-changelog"]),
            ("rpmlint", build_rpm, &["no-changelogname-tag", "invalid-license"]),
            ("namcap", build_pacman, &["license"]),
        ];
        // A real program: a linter reads what it links and whether it is
        // stripped.
        let program = std::fs::canonicalize("/bin/ls").unwrap_or_default();
        let mut judged = Vec::new();
        for (linter, build, unsaid) in linters {
            let Some(tool) = tool_or_skip(linter) else { continue };
            let (directory, _) = scratch(linter);
            let package =
                build(&directory, &program, None, &config(), AppKind::Desktop).expect("built");
            let output = std::process::Command::new(tool).arg(&package).output().expect("runs");
            let report = String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr);
            // One that could not read the package says so in its status and
            // reports no tag at all.
            assert!(output.status.success() || report.contains("E:"), "{linter}: {report}");
            // `E: notes: a-tag`, `notes.x86_64: E: a-tag`, `notes E: a-tag`.
            let errors = report
                .lines()
                .filter(|line| line.split_whitespace().any(|word| word == "E:"))
                .filter(|line| !unsaid.iter().any(|tag| line.contains(tag)))
                .map(str::to_owned)
                .collect();
            std::fs::remove_dir_all(&directory).unwrap();
            judged.push((linter, errors));
        }
        println!("{} linters ran", judged.len());
        judged
    }

    // Task 9.2: this blocks in the `package-lint` job, and the linters'
    // verdict, below, does not yet.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs the distributions' linters: the `package-lint` job runs it"]
    fn each_linter_reads_its_package() {
        linted();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "judges by the linters' current rules: the `package-lint` job runs it"]
    fn the_distributions_linters_find_no_error() {
        for (linter, errors) in linted() {
            assert!(errors.is_empty(), "{linter}: {errors:#?}");
        }
    }

    #[test]
    fn the_rpm_and_pacman_packages_are_named_as_their_distributions_name_them() {
        let (directory, executable) = scratch("native");
        let config = config();
        let rpm =
            build_rpm(&directory, &executable, None, &config, AppKind::Desktop).expect("built");
        let expected = format!("notes-{}-1.{}.rpm", config.app.version, rpm_architecture());
        assert_eq!(rpm.file_name().and_then(|name| name.to_str()), Some(expected.as_str()));
        let pacman =
            build_pacman(&directory, &executable, None, &config, AppKind::Desktop).expect("built");
        let expected = format!("notes-{}-1-{}.pkg.tar", config.app.version, pacman_architecture());
        assert_eq!(pacman.file_name().and_then(|name| name.to_str()), Some(expected.as_str()));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&directory);
    }
}
