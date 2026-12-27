//! An error that is not this framework's, kept whole on its way through it.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

/// An error of the application's own code (a job, a migration, a document
/// format), or of the system: whatever it is, with its type and its cause.
///
/// `?` turns every error into one, and so does [`From`] a `String` or a
/// `&str` where there is only something to say:
///
/// ```
/// use rustnative_core::AppError;
///
/// fn port(text: &str) -> Result<u16, AppError> {
///     let port = text.trim().parse()?;
///     if port == 0 {
///         return Err("port 0 is not a port".into());
///     }
///     Ok(port)
/// }
///
/// let error = port("eighty").unwrap_err();
/// assert_eq!(error.to_string(), "invalid digit found in string");
/// assert!(error.as_error().is::<std::num::ParseIntError>());
/// assert_eq!(port("0").unwrap_err().to_string(), "port 0 is not a port");
/// ```
///
/// Two are equal when they say the same, whatever their types are: compare
/// with [`Self::as_error`] what must be told apart.
///
/// It is not itself an [`Error`] (the language does not allow that beside
/// the conversion from every one). An error type that holds one answers
/// [`Self::as_error`] as its [`source`](Error::source).
#[derive(Clone)]
pub struct AppError(Arc<dyn Error + Send + Sync>);

impl AppError {
    /// The error itself: to ask for its cause, or to downcast it.
    #[must_use]
    pub fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
        &*self.0
    }
}

impl<E: Into<Box<dyn Error + Send + Sync>>> From<E> for AppError {
    fn from(error: E) -> Self {
        Self(Arc::from(error.into()))
    }
}

impl fmt::Debug for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl PartialEq for AppError {
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

impl Eq for AppError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceError, ServiceErrorKind};

    // ERR-1
    #[test]
    fn an_applications_error_keeps_its_type_and_its_cause() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let said = denied.to_string();
        let error = AppError::from(ServiceError::new("no notes").with_source(denied));
        assert_eq!(error.to_string(), "no notes");
        assert!(error.as_error().is::<ServiceError>());
        let cause = error.as_error().source().and_then(<dyn Error>::downcast_ref);
        assert_eq!(
            cause.map(std::io::Error::kind),
            Some(std::io::ErrorKind::PermissionDenied),
            "{error:?}"
        );
        assert_eq!(cause.map(ToString::to_string), Some(said));
        assert_eq!(AppError::from("no notes"), error, "equal by what they say");
        assert_ne!(AppError::from("other notes"), error);
    }

    // ERR-1: who asks the kind does not take a store that is not there for one
    // that lost what it had, however the error came to them.
    #[test]
    fn a_services_error_keeps_its_kind_on_its_way() {
        let absent = ServiceError::unavailable("no keyring");
        let same = ServiceError::from_error(absent.clone());
        assert_eq!(same.kind(), ServiceErrorKind::Unavailable);
        assert_eq!(same, absent, "whatever it came from");
        assert_ne!(absent, ServiceError::new("no keyring"), "another kind");
        let bus = || std::io::Error::other("no bus");
        assert_eq!(ServiceError::from_error(bus()).kind(), ServiceErrorKind::Other);
        assert_eq!(absent.with_source(bus()).kind(), ServiceErrorKind::Unavailable);
        let wrapped = ServiceError::new("no notes").with_source(same);
        assert_eq!(wrapped.kind(), ServiceErrorKind::Other, "its own kind, not its source's");
    }
}
