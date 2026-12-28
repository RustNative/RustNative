//! [`TuiPlatform`]: the terminal backend behind the ordinary [`Platform`]
//! seam.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use rustnative_core::app_id::InvalidAppId;
use rustnative_core::{Application, Platform, PlatformCapabilities, RunError, SystemClock};
use rustnative_drawlist::GridMapping;

use crate::color::DetectInput;
use crate::probe::TerminalProfile;
use crate::services::Channel;
use crate::session::{Session, SessionError, TuiConfig, capabilities_for};

/// Why a terminal application stopped. New reasons may be added, so a
/// `match` on it needs a wildcard arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum TuiError {
    /// There is no terminal, or it refused raw mode, or it went away.
    Terminal(std::io::Error),
    /// A component panicked under the terminating policy.
    ComponentPanicked(String),
    /// The terminal was given back, but the final state flush failed: what
    /// the application last saved did not reach its store.
    State(rustnative_core::ServiceError),
    /// What the application rendered cannot be realized: two of its nodes
    /// share an identity, or it nests too deep.
    Tree(rustnative_core::TreeError),
}

impl fmt::Display for TuiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Terminal(error) => write!(f, "terminal: {error}"),
            Self::ComponentPanicked(message) => write!(f, "a component panicked: {message}"),
            Self::State(error) => write!(f, "the final state was not saved: {error}"),
            Self::Tree(error) => write!(f, "the rendered tree cannot be realized: {error}"),
        }
    }
}

impl std::error::Error for TuiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Terminal(error) => Some(error),
            Self::State(error) => Some(error),
            Self::Tree(error) => Some(error),
            Self::ComponentPanicked(_) => None,
        }
    }
}

impl From<rustnative_core::RunError<Self>> for TuiError {
    fn from(error: rustnative_core::RunError<Self>) -> Self {
        error.into_error()
    }
}

/// Runs an [`Application`] in the terminal the process was started in.
///
/// ```no_run
/// use rustnative_core::{Application, Component, Event, Node, Platform, Size, Window};
/// use rustnative_tui::TuiPlatform;
/// # struct Hello;
/// # impl Component for Hello {
/// #     type Props = ();
/// #     type Message = ();
/// #     fn new((): ()) -> Self { Self }
/// #     fn props(&self) -> &() { &() }
/// #     fn set_props(&mut self, (): ()) {}
/// #     fn view(&self) -> Node { Node::label("hello", "Hello, terminal") }
/// #     fn update(&mut self, _event: Event) {}
/// # }
///
/// let channel = rustnative_tui::Channel::new();
/// let services = rustnative_tui::services("com.example.hello", "Hello", &channel)?;
/// let application = Application::with_services(Hello, Window::new("Hello", Size::new(0, 0)), services);
/// TuiPlatform::new().with_channel(channel).run(application)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// The window's size is the terminal's: a terminal application is laid out
/// in whatever the terminal has, and follows it as it is resized.
#[derive(Debug, Clone)]
pub struct TuiPlatform {
    config: TuiConfig,
    channel: Arc<Channel>,
    app_id: Option<String>,
}

impl Default for TuiPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl TuiPlatform {
    /// The terminal backend with the defaults and the environment's
    /// overrides (`TuiConfig::from_env`).
    #[must_use]
    pub fn new() -> Self {
        Self { config: TuiConfig::from_env(), channel: Channel::new(), app_id: None }
    }

    /// The same signature as every backend's.
    ///
    /// # Errors
    ///
    /// `app_id` is not a reverse domain name of ASCII letters, digits, `-`,
    /// and `_` ([`rustnative_core::app_id::check`]).
    pub fn with_app_id(mut self, app_id: impl Into<String>) -> Result<Self, InvalidAppId> {
        self.app_id = Some(rustnative_core::app_id::checked(app_id)?);
        Ok(self)
    }

    /// The application id, if one was set.
    #[must_use]
    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// Lays out with cells of `width` × `height` logical pixels instead of
    /// 8 × 16 (`rustnative_style::TUI_UNITS`).
    #[must_use]
    pub const fn with_cell_size(mut self, width: u32, height: u32) -> Self {
        self.config.mapping = GridMapping::new(width, height);
        self
    }

    /// Replaces the whole configuration.
    #[must_use]
    pub const fn with_config(mut self, config: TuiConfig) -> Self {
        self.config = config;
        self
    }

    /// Uses `channel` — the one the services were built over
    /// ([`crate::services()`]) — so the clipboard and notifications reach
    /// this terminal.
    #[must_use]
    pub fn with_channel(mut self, channel: Arc<Channel>) -> Self {
        self.channel = channel;
        self
    }

    /// The services' channel.
    #[must_use]
    pub fn channel(&self) -> &Arc<Channel> {
        &self.channel
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> TuiConfig {
        self.config
    }
}

impl Platform for TuiPlatform {
    type Error = TuiError;

    fn run(&mut self, mut application: Application) -> Result<(), RunError<Self::Error>> {
        rustnative_core::log::set_error_log(crate::guard::log);
        let terminal = match crate::term::open() {
            Ok(terminal) => terminal,
            Err(error) => return Err(RunError::refused(application, TuiError::Terminal(error))),
        };
        // Another host may have shown it: here nothing has the focus yet.
        for window in application.window_ids() {
            application.adopt_focus(window, None);
        }
        let mut session = Session::new(
            terminal,
            application,
            Arc::new(SystemClock),
            self.config,
            Arc::clone(&self.channel),
        );
        // The session answers a panic by the application's policy itself.
        // One it cannot (in the answer, say) ends the run like any other
        // failure: state saved, the terminal given back.
        let ran = rustnative_core::panic::catch(false, || {
            session.start();
            while !session.is_finished() {
                session.step(None);
            }
        });
        if let Err(payload) = ran {
            session.fail(SessionError::ComponentPanicked(rustnative_core::panic::panic_message(
                &*payload,
            )));
        }
        let flushed = session.finish();
        let failure = session.take_failure();
        // The terminal first: what the application says as it goes is seen.
        let Session { app, terminal, .. } = session;
        drop(terminal);
        drop(app);
        let failure = match failure {
            None => return Ok(flushed.map_err(TuiError::State)?),
            Some(SessionError::Io(error)) => TuiError::Terminal(error),
            Some(SessionError::ComponentPanicked(message)) => TuiError::ComponentPanicked(message),
            Some(SessionError::Tree(error)) => TuiError::Tree(error),
        };
        // The run already failed for another reason, which is returned; the
        // lost state is said here, on the terminal now given back.
        if let Err(error) = flushed {
            rustnative_core::log::error(&format!(
                "rustnative-tui: the final state was not saved: {error}"
            ));
        }
        Err(failure.into())
    }

    /// What this terminal is known to realize before it is asked: the
    /// environment's answer. A running session advertises what the
    /// terminal itself answered (`keys::CAPABILITIES`).
    fn capabilities(&self) -> PlatformCapabilities {
        let windows_vt = cfg!(windows);
        let profile = TerminalProfile::from_environment(
            &DetectInput::from_process(windows_vt),
            String::new(),
        );
        capabilities_for(&profile)
    }

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::TUI
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::TUI_UNITS)
    }

    fn native_extension(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F56
    #[test]
    fn an_id_the_host_refuses_is_refused_here_too() {
        for id in ["", "notes", "../x.y", r"C:\x.y", "con.example", "a/b.c"] {
            let error = TuiPlatform::new().with_app_id(id).unwrap_err();
            assert!(error.to_string().contains(&format!("{id:?}")), "{error}");
        }
        let platform = TuiPlatform::new().with_app_id("com.example.notes").unwrap();
        assert_eq!(platform.app_id(), Some("com.example.notes"));
    }
}
