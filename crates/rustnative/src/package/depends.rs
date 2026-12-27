//! What a Linux package depends on, derived from the executable it installs
//! ([`super::elf`]) and named as each distribution family names it.
//!
//! An RPM requires the libraries themselves (`libgtk-4.so.1()(64bit)`),
//! which every RPM distribution's packages provide, so only a version floor
//! has to name a package. A `.deb` and a pacman package name packages, from [`PACKAGES`].

use super::elf::Needs;

/// A shared library's package: `(soname, Debian, Arch, oldest version)`.
type Package = (&'static str, &'static str, &'static str, Option<&'static str>);

/// The packages of the libraries a Rust Native application links, itself or
/// through the crates it is commonly built with. Debian's 64-bit-time
/// renames (`libglib2.0-0t64`) provide the names here.
const PACKAGES: [Package; 32] = [
    ("libc.so.6", "libc6", "glibc", None),
    ("libm.so.6", "libc6", "glibc", None),
    ("libdl.so.2", "libc6", "glibc", None),
    ("libpthread.so.0", "libc6", "glibc", None),
    ("librt.so.1", "libc6", "glibc", None),
    ("libgcc_s.so.1", "libgcc-s1", "gcc-libs", None),
    ("libstdc++.so.6", "libstdc++6", "gcc-libs", None),
    // The floor `rustnative-linux` is written against (`gtk4`'s `v4_14`).
    ("libgtk-4.so.1", "libgtk-4-1", "gtk4", Some("4.14")),
    ("libsoup-3.0.so.0", "libsoup-3.0-0", "libsoup3", None),
    ("libglib-2.0.so.0", "libglib2.0-0", "glib2", None),
    ("libgobject-2.0.so.0", "libglib2.0-0", "glib2", None),
    ("libgio-2.0.so.0", "libglib2.0-0", "glib2", None),
    ("libgmodule-2.0.so.0", "libglib2.0-0", "glib2", None),
    ("libcairo.so.2", "libcairo2", "cairo", None),
    ("libcairo-gobject.so.2", "libcairo-gobject2", "cairo", None),
    ("libpango-1.0.so.0", "libpango-1.0-0", "pango", None),
    ("libpangocairo-1.0.so.0", "libpangocairo-1.0-0", "pango", None),
    ("libgdk_pixbuf-2.0.so.0", "libgdk-pixbuf-2.0-0", "gdk-pixbuf2", None),
    ("libgraphene-1.0.so.0", "libgraphene-1.0-0", "graphene", None),
    ("libharfbuzz.so.0", "libharfbuzz0b", "harfbuzz", None),
    ("libfontconfig.so.1", "libfontconfig1", "fontconfig", None),
    ("libfreetype.so.6", "libfreetype6", "freetype2", None),
    ("libX11.so.6", "libx11-6", "libx11", None),
    ("libxkbcommon.so.0", "libxkbcommon0", "libxkbcommon", None),
    ("libwayland-client.so.0", "libwayland-client0", "wayland", None),
    ("libssl.so.3", "libssl3", "openssl", None),
    ("libcrypto.so.3", "libssl3", "openssl", None),
    ("libz.so.1", "zlib1g", "zlib", None),
    ("libsqlite3.so.0", "libsqlite3-0", "sqlite", None),
    ("libdbus-1.so.3", "libdbus-1-3", "dbus", None),
    ("libudev.so.1", "libudev1", "systemd-libs", None),
    ("libasound.so.2", "libasound2", "alsa-lib", None),
];

/// A dependency: its name, and the oldest version that will do.
pub type Dependency = (String, Option<&'static str>);

/// The dynamic loader is the C library's, and needs no line of its own.
fn is_loader(library: &str) -> bool {
    library.starts_with("ld-linux") || library.starts_with("ld64")
}

fn named(needs: &Needs, name: impl Fn(&Package) -> &'static str) -> Vec<Dependency> {
    let mut found: Vec<Dependency> = Vec::new();
    for library in &needs.libraries {
        if let Some(package) = PACKAGES.iter().find(|(soname, ..)| soname == library) {
            let name = name(package);
            if !found.iter().any(|(known, _)| known == name) {
                found.push((name.to_owned(), package.3));
            }
        }
    }
    found
}

/// The Debian packages the executable needs.
#[must_use]
pub fn debian(needs: &Needs) -> Vec<Dependency> {
    named(needs, |package| package.1)
}

/// The Arch packages the executable needs.
#[must_use]
pub fn arch(needs: &Needs) -> Vec<Dependency> {
    named(needs, |package| package.2)
}

/// The RPM requirements: each library, by its soname, as `rpmbuild` itself
/// derives them, and Fedora's GTK package for the version the soname does
/// not say.
#[must_use]
pub fn rpm(needs: &Needs) -> Vec<Dependency> {
    let suffix = if needs.is_64 { "()(64bit)" } else { "" };
    let libraries = needs.libraries.iter().filter(|library| !is_loader(library));
    // GTK is `gtk4` to Fedora as it is to Arch.
    let floors = arch(needs).into_iter().filter(|(_, oldest)| oldest.is_some());
    libraries.map(|library| (format!("{library}{suffix}"), None)).chain(floors).collect()
}

/// The libraries no Debian or Arch package is known for: the package cannot
/// ask for them, so whoever makes it is told.
#[must_use]
pub fn unknown(needs: &Needs) -> Vec<&str> {
    needs
        .libraries
        .iter()
        .map(String::as_str)
        .filter(|library| !is_loader(library))
        .filter(|library| !PACKAGES.iter().any(|(soname, ..)| soname == library))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn needs(libraries: &[&str]) -> Needs {
        super::super::elf::needs(&super::super::elf::sample(libraries)).unwrap()
    }

    // L10-F20
    #[test]
    fn dependencies_follow_what_the_binary_links() {
        let gtk = needs(&["libgtk-4.so.1", "libsoup-3.0.so.0", "libc.so.6", "libm.so.6"]);
        let owned = |list: &[(&str, Option<&'static str>)]| -> Vec<Dependency> {
            list.iter().map(|(name, version)| ((*name).to_owned(), *version)).collect()
        };
        assert_eq!(
            debian(&gtk),
            owned(&[("libgtk-4-1", Some("4.14")), ("libsoup-3.0-0", None), ("libc6", None)])
        );
        assert_eq!(
            arch(&gtk),
            owned(&[("gtk4", Some("4.14")), ("libsoup3", None), ("glibc", None)])
        );
        assert_eq!(rpm(&gtk)[0], ("libgtk-4.so.1()(64bit)".to_owned(), None));
        assert_eq!(rpm(&gtk).last(), Some(&("gtk4".to_owned(), Some("4.14"))));
        let plain = needs(&["libc.so.6", "ld-linux-x86-64.so.2"]);
        assert_eq!(debian(&plain), owned(&[("libc6", None)]));
        assert_eq!(rpm(&plain), owned(&[("libc.so.6()(64bit)", None)]));
        assert_eq!(unknown(&plain), Vec::<&str>::new());
        assert_eq!(unknown(&needs(&["libc.so.6", "libexotic.so.9"])), ["libexotic.so.9"]);
    }
}
