//! The platforms `rustnative` knows about, and which of them can be built today.
//!
//! Every platform on the roadmap is *recognized*, and the ones without a
//! backend fail with the milestone that will bring them rather than with
//! "unknown platform" — or, worse, by quietly building for Windows.

use std::fmt;

use clap::ValueEnum;

/// A target platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lower")]
pub enum Platform {
    /// Win32 desktop.
    Windows,
    /// macOS desktop: `AppKit` (Milestone 33).
    Macos,
    /// Linux desktops: GTK 4 on Wayland or X11 (Milestone 34).
    Linux,
    /// Android (Milestone 35).
    Android,
    /// iOS (Milestone 36).
    Ios,
    /// iPadOS, a target of its own beside iOS (Milestone 70).
    Ipados,
    /// Embedded Linux, direct to the display or in a graphical session
    /// (Milestone 37).
    #[value(name = "embedded-linux")]
    EmbeddedLinux,
    /// Embedded RTOS and bare-metal targets (Milestone 37).
    Embedded,
    /// Terminal applications: the terminal's cell grid as the host, on
    /// Windows, Linux, and macOS terminals, locally, over SSH, or on a serial
    /// line (Milestone 38).
    Tui,
    /// The browser: Rust on the server, HTML/CSS and compile-time generated
    /// JavaScript in the browser, with WebAssembly for subtrees that opt in
    /// (see PLAN.md's web roadmap).
    Web,
}

impl Platform {
    /// The backend crate that realizes this platform, if one exists.
    #[must_use]
    pub const fn backend(self) -> Option<&'static str> {
        match self {
            Self::Windows => Some("rustnative-windows"),
            Self::Macos => Some("rustnative-macos"),
            Self::Linux => Some("rustnative-linux"),
            Self::Android => Some("rustnative-android"),
            Self::Tui => Some("rustnative-tui"),
            Self::Web => Some("rustnative-web"),
            _ => None,
        }
    }

    /// The milestone that brings this platform's backend, for the ones that
    /// do not have one yet.
    #[must_use]
    pub const fn planned_milestone(self) -> Option<u32> {
        match self {
            // The web target has a roadmap section rather than a numbered
            // milestone, so it names none either.
            Self::Windows | Self::Macos | Self::Linux | Self::Android | Self::Tui | Self::Web => {
                None
            }
            Self::Ios => Some(36),
            Self::EmbeddedLinux | Self::Embedded => Some(37),
            Self::Ipados => Some(70),
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Ipados => "ipados",
            Self::EmbeddedLinux => "embedded-linux",
            Self::Embedded => "embedded",
            Self::Tui => "tui",
            Self::Web => "web",
        };
        f.write_str(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_platforms_have_backends_and_every_other_names_its_milestone() {
        assert_eq!(Platform::Windows.backend(), Some("rustnative-windows"));
        assert_eq!(Platform::Tui.backend(), Some("rustnative-tui"));
        assert_eq!(Platform::Tui.planned_milestone(), None);
        assert_eq!(Platform::Linux.backend(), Some("rustnative-linux"));
        assert_eq!(Platform::Android.backend(), Some("rustnative-android"));
        assert_eq!(Platform::Macos.backend(), Some("rustnative-macos"));
        assert_eq!(Platform::Macos.planned_milestone(), None);
        assert_eq!(Platform::Android.planned_milestone(), None);
        for platform in
            [Platform::Ios, Platform::Ipados, Platform::EmbeddedLinux, Platform::Embedded]
        {
            assert!(platform.backend().is_none(), "{platform} has no backend yet");
            assert!(platform.planned_milestone().is_some(), "{platform} names its milestone");
            assert_eq!(
                Platform::from_str(&platform.to_string(), true).ok(),
                Some(platform),
                "{platform} is spelled the same on the command line"
            );
        }
    }
}
