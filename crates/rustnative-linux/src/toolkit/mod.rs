//! The internal seam between the Linux backend and the native toolkit that
//! draws its widgets (`PLAN.md` Milestone 34: "the toolkit behind an
//! internal seam so a second one can be added without touching the core").
//!
//! The shared half of the backend (`crate::desktop`, the service types, the
//! platform entry point) talks to a toolkit only through [`Toolkit`]. GTK 4
//! is the one implementation today (`crate::gtk`); a second toolkit is a
//! second module implementing the same trait and a second [`ToolkitKind`]
//! variant — the core, the portable model, and the desktop services do not
//! change.

#[cfg(target_os = "linux")]
use rustnative_core::{Application, Capability, RunError};

#[cfg(target_os = "linux")]
use crate::Error;
#[cfg(target_os = "linux")]
use crate::desktop::Session;

/// A native widget toolkit the Linux backend can realize the tree with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ToolkitKind {
    /// GTK 4 (4.14 or newer): GTK widgets, Pango text, GDK input, GTK's
    /// AT-SPI2 accessibility, and `GdkFrameClock` animation.
    #[default]
    Gtk4,
}

impl ToolkitKind {
    /// The toolkit's name, as a person would write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Gtk4 => "GTK 4",
        }
    }
}

/// What a toolkit implementation provides to the shared half.
#[cfg(target_os = "linux")]
pub(crate) trait Toolkit {
    /// What [`Self::prepare`] has ready for a run, and holds until its end.
    type Ready;

    /// Everything a start can be refused for, before `application` is asked
    /// or told anything: a refused one is handed back as it was. `None` if
    /// this launch is done, as the instance that runs has its link.
    fn prepare(
        &self,
        application: &Application,
        options: &RunOptions,
    ) -> Result<Option<Self::Ready>, Error>;

    /// Runs `application` until its last window closes.
    fn run(
        &self,
        application: &mut Application,
        ready: Self::Ready,
        options: &RunOptions,
        session: &Session,
    ) -> Result<(), Error>;

    /// The capabilities this toolkit realizes in `session`, beyond the
    /// toolkit-independent ones the shared half answers itself.
    fn capabilities(&self, session: &Session) -> Vec<Capability>;
}

/// What `LinuxPlatform` hands its toolkit to run with.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Default)]
pub(crate) struct RunOptions {
    /// A URL the application was launched with (the first `scheme://…`
    /// argument), delivered as `Event::DeepLink` once its windows exist.
    pub(crate) launch_url: Option<String>,
    /// The application's id (`LinuxPlatform::with_app_id`): its desktop
    /// entry's name, its single-instance bus name, and its state's home.
    pub(crate) app_id: Option<String>,
}

/// The implementation of `kind`.
#[cfg(target_os = "linux")]
fn implementation(kind: ToolkitKind) -> impl Toolkit {
    match kind {
        ToolkitKind::Gtk4 => crate::gtk::Gtk4,
    }
}

/// Runs `application` on `kind` (what `LinuxPlatform::run` does).
#[cfg(target_os = "linux")]
pub(crate) fn run(
    kind: ToolkitKind,
    mut application: Application,
    options: &RunOptions,
    session: &Session,
) -> Result<(), RunError<Error>> {
    let toolkit = implementation(kind);
    let ready = match toolkit.prepare(&application, options) {
        Ok(Some(ready)) => ready,
        Ok(None) => return Ok(()),
        Err(error) => return Err(RunError::refused(application, error)),
    };
    application.set_environment(&rustnative_core::keys::CAPABILITIES, capabilities(kind, session));
    Ok(toolkit.run(&mut application, ready, options, session)?)
}

/// Everything the backend realizes in `session` with `kind`: the shared
/// half's answers and the toolkit's.
#[cfg(target_os = "linux")]
pub(crate) fn capabilities(
    kind: ToolkitKind,
    session: &Session,
) -> rustnative_core::PlatformCapabilities {
    rustnative_core::PlatformCapabilities::new(
        crate::desktop::capabilities(session)
            .into_iter()
            .chain(implementation(kind).capabilities(session)),
    )
}

/// The first command-line argument that is a link — how a desktop entry's
/// `%u` hands one to the application. One that is not Unicode, as a file's
/// name may be, is none (L5-F23).
#[cfg(target_os = "linux")]
pub(crate) fn launch_url(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<String> {
    arguments
        .into_iter()
        // The program name is not a candidate.
        .skip(1)
        .filter_map(|argument| argument.into_string().ok())
        .find(|argument| crate::desktop::is_link(argument))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn the_launch_url_is_the_first_url_shaped_argument() {
        use std::os::unix::ffi::OsStringExt as _;

        let arguments = ["app", "--verbose", "notes://open/42", "other://x"].map(OsString::from);
        assert_eq!(launch_url(arguments), Some("notes://open/42".to_owned()));
        assert_eq!(launch_url(["notes://not-an-argument"].map(OsString::from)), None);
        assert_eq!(launch_url(["app", "file.txt", "://empty-scheme"].map(OsString::from)), None);
        // L5-F23
        let foreign = OsString::from_vec(b"caf\xE9://x".to_vec());
        assert_eq!(launch_url(["app".into(), foreign.clone()]), None);
        assert_eq!(launch_url(["app".into(), foreign, "a://b".into()]), Some("a://b".to_owned()));
    }
}
