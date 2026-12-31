//! Every environment variable the core reads, and the one rule for which
//! of them a release build honours (`L3-F44`).
//!
//! A variable that exists for development — starting the inspector,
//! overriding feature flags, booting into the preview catalogue — is
//! [`Var::development`]: a build without `debug_assertions` ignores it, so
//! nothing a user, a parent process, or another program puts in the
//! environment changes what a released application does. The platform's
//! own directory conventions (`XDG_*`, `HOME`, `USERPROFILE`, `TMPDIR`,
//! `LOCALAPPDATA`)
//! are honoured everywhere: they say where this user's files belong.
//!
//! No other module of the core calls `std::env::var`;
//! `docs/env-vars.md` lists these and every other library's variables, and
//! a conformance test (`env_inventory.rs`) keeps the page and the source
//! in step.

use std::ffi::OsString;

/// One variable and whether a release build honours it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Var {
    name: &'static str,
    in_release: bool,
}

impl Var {
    /// A variable for development, ignored by a release build.
    const fn development(name: &'static str) -> Self {
        Self { name, in_release: false }
    }

    /// Its name.
    pub(crate) const fn name(self) -> &'static str {
        self.name
    }

    /// Whether a build with (`release`) or without debug assertions reads it.
    pub(crate) const fn honoured(self, release: bool) -> bool {
        self.in_release || !release
    }

    /// Its value, when set (as UTF-8) and honoured by this build.
    pub(crate) fn get(self) -> Option<String> {
        if self.honoured(!cfg!(debug_assertions)) { std::env::var(self.name).ok() } else { None }
    }

    /// Whether it is set to `1` in a build that honours it.
    pub(crate) fn is_on(self) -> bool {
        self.get().is_some_and(|value| value == "1")
    }
}

/// `RUSTNATIVE_INSPECT`: starts the inspection server. A release build
/// reads it only when the application enables the core's
/// `inspect-in-release` feature. It listens on loopback only; see
/// [`crate::Application::enable_inspection_from_env`].
pub(crate) const INSPECT: Var =
    Var { name: "RUSTNATIVE_INSPECT", in_release: cfg!(feature = "inspect-in-release") };
/// `RUSTNATIVE_FLAGS`: local feature-flag overrides.
pub(crate) const FLAGS: Var = Var::development("RUSTNATIVE_FLAGS");
/// `RUSTNATIVE_PREVIEW`: boots into the preview catalogue.
pub(crate) const PREVIEW: Var = Var::development("RUSTNATIVE_PREVIEW");
/// `RUSTNATIVE_DEV`: a `rustnative dev` run.
pub(crate) const DEV: Var = Var::development("RUSTNATIVE_DEV");
/// `RUSTNATIVE_DEV_BUILD`: which build of a `rustnative dev web` run this is.
pub(crate) const DEV_BUILD: Var = Var::development("RUSTNATIVE_DEV_BUILD");
/// `RUSTNATIVE_I18N_SHOW_KEYS`: every message shows its key.
pub(crate) const I18N_SHOW_KEYS: Var = Var::development("RUSTNATIVE_I18N_SHOW_KEYS");
/// `RUSTNATIVE_STARTUP_TRACE`: prints the startup phases.
pub(crate) const STARTUP_TRACE: Var = Var::development("RUSTNATIVE_STARTUP_TRACE");

/// `RUSTNATIVE_EXIT_AT`: ends the run once it is interactive. A release
/// build reads it only when it was compiled with
/// `--cfg rustnative_scripted_startup`, as `rustnative build --pgo` compiles
/// the instrumented build that it runs itself, and not the one it leaves to
/// ship (`L6-F23`; see [`crate::perf::ends_when_interactive`]).
pub(crate) const EXIT_AT: Var =
    Var { name: "RUSTNATIVE_EXIT_AT", in_release: cfg!(rustnative_scripted_startup) };

/// The prefix of a development resource's variable,
/// `RUSTNATIVE_RESOURCE_<NAME>`.
const RESOURCE_PREFIX: &str = "RUSTNATIVE_RESOURCE_";

/// The development resource `name` (`RUSTNATIVE_RESOURCE_<NAME>`, upper
/// case, `-` as `_`), in a build that honours development variables.
pub(crate) fn resource(name: &str) -> Option<OsString> {
    if !Var::development(RESOURCE_PREFIX).honoured(!cfg!(debug_assertions)) {
        return None;
    }
    std::env::var_os(format!("{RESOURCE_PREFIX}{}", name.to_ascii_uppercase().replace('-', "_")))
}

/// The platform's directory variables, which every build honours.
const PLATFORM: [&str; 7] = [
    "XDG_RUNTIME_DIR",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "HOME",
    "USERPROFILE",
    "TMPDIR",
    "LOCALAPPDATA",
];

/// Platform directory variable `name`, one of [`PLATFORM`].
pub(crate) fn platform_os(name: &'static str) -> Option<OsString> {
    debug_assert!(PLATFORM.contains(&name), "{name} is not in the core's inventory");
    std::env::var_os(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // L3-F44
    #[test]
    fn a_release_build_ignores_every_development_variable() {
        for var in [FLAGS, PREVIEW, DEV, DEV_BUILD, I18N_SHOW_KEYS, STARTUP_TRACE] {
            assert!(!var.honoured(true), "{} changes a release build", var.name());
            assert!(var.honoured(false), "{} is for development", var.name());
        }
        assert_eq!(INSPECT.honoured(true), cfg!(feature = "inspect-in-release"));
        // L6-F23: it ended a released application once it was idle.
        assert_eq!(EXIT_AT.honoured(true), cfg!(rustnative_scripted_startup));
        assert!(EXIT_AT.honoured(false));
        assert!(!Var::development(RESOURCE_PREFIX).honoured(true));
    }
}
