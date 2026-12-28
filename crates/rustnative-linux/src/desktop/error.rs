//! Why the desktop did not do what it was asked.

use std::error::Error;
use std::fmt;
use std::time::Duration;

use rustnative_core::ServiceError;

/// What a call to the desktop's services ended with.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DesktopError {
    /// There is no session bus, or what was called on it refused.
    Bus(glib::Error),
    /// The application's own policy refuses the URL.
    Policy(ServiceError),
    /// The other side did not answer within this time.
    NoAnswer(Duration),
    /// The other side answered with something else than its interface says.
    UnexpectedAnswer,
    /// The portal left the bus before the person answered.
    PortalStopped,
    /// The portal opened no request for the person to answer.
    NoRequest {
        /// The portal's interface.
        interface: String,
        /// The method called.
        method: String,
        /// What the call ended with.
        cause: Box<DesktopError>,
    },
    /// The portal opened no session.
    NoSession {
        /// The portal's interface.
        interface: String,
        /// What the call ended with.
        cause: Box<DesktopError>,
    },
    /// There is no notification server, and the portal refused.
    NotNotified(Box<DesktopError>),
    /// Another program holds the bus name of the tray icon.
    TrayNameTaken,
    /// There is no tray host, or it refused the icon.
    NoTrayHost(glib::Error),
    /// The portal did not say whether it opened the URL.
    MaybeOpened {
        /// The URL.
        url: String,
        /// What the call ended with.
        cause: glib::Error,
    },
    /// No handler opened the URL.
    NotOpened {
        /// The URL.
        url: String,
        /// What GIO said.
        cause: glib::Error,
    },
}

impl fmt::Display for DesktopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bus(error) => write!(f, "{error}"),
            Self::Policy(error) => write!(f, "{error}"),
            Self::NoAnswer(patience) => write!(f, "no answer within {patience:?}"),
            Self::UnexpectedAnswer => f.write_str("an unexpected answer"),
            Self::PortalStopped => f.write_str("the portal stopped before the person answered"),
            Self::NoRequest { interface, method, cause } => {
                write!(f, "the portal opened no request for {interface}.{method}: {cause}")
            }
            Self::NoSession { interface, cause } => {
                write!(f, "the portal opened no session for {interface}: {cause}")
            }
            Self::NotNotified(cause) => {
                write!(f, "no notification server, and the portal refused: {cause}")
            }
            Self::TrayNameTaken => f.write_str("the tray item's bus name is taken"),
            Self::NoTrayHost(cause) => write!(f, "no tray host accepted the icon: {cause}"),
            Self::MaybeOpened { url, cause } => {
                write!(f, "the portal did not answer for {url}: {cause}")
            }
            Self::NotOpened { url, cause } => write!(f, "no handler opened {url}: {cause}"),
        }
    }
}

impl Error for DesktopError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Bus(error) | Self::NoTrayHost(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::NoRequest { cause, .. }
            | Self::NoSession { cause, .. }
            | Self::NotNotified(cause) => Some(&**cause),
            Self::MaybeOpened { cause, .. } | Self::NotOpened { cause, .. } => Some(cause),
            Self::NoAnswer(_)
            | Self::UnexpectedAnswer
            | Self::PortalStopped
            | Self::TrayNameTaken => None,
        }
    }
}

impl From<glib::Error> for DesktopError {
    fn from(error: glib::Error) -> Self {
        Self::Bus(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ERR-1
    #[test]
    fn what_the_bus_said_is_under_what_was_being_done() {
        let said = glib::Error::new(gio::IOErrorEnum::NotFound, "nobody has that name");
        let error = DesktopError::NoRequest {
            interface: "org.example.Camera".into(),
            method: "Access".into(),
            cause: Box::new(said.into()),
        };
        assert_eq!(
            error.to_string(),
            "the portal opened no request for org.example.Camera.Access: nobody has that name"
        );
        let mut cause = error.source();
        while let Some(next) = cause.and_then(Error::source) {
            cause = Some(next);
        }
        let bus = cause.and_then(|cause| cause.downcast_ref::<glib::Error>());
        assert!(bus.is_some_and(|bus| bus.matches(gio::IOErrorEnum::NotFound)), "{error:?}");
    }
}
