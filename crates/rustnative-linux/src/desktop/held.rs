//! What another process gave this one and wants back: a portal's dialog or
//! session, logind's lock, the keyring's session and prompt, a bus name.
//!
//! Each is a [`Held`], which gives it back when dropped, so every way out
//! gives it back: a failure, a caller that gave up, work that was discarded
//! unrun (review A3, A5, A6). What is still on its way when the caller gives
//! up is covered too: [`ask`] hears the answer whoever waits for it.

use std::time::Duration;

use gio::prelude::*;

use super::DesktopError;

/// Something of another process's, given back when dropped.
#[must_use = "dropping it gives the thing back"]
pub(crate) struct Held(Option<Box<dyn FnOnce() + Send>>);

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Held").field(&self.0.is_some()).finish()
    }
}

/// A method of an object of a service.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Method<'a> {
    pub(crate) service: &'a str,
    pub(crate) path: &'a str,
    pub(crate) interface: &'a str,
    pub(crate) name: &'a str,
}

impl Held {
    pub(crate) fn new(give_back: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(give_back)))
    }

    /// Given back by calling `method`, whose answer nobody waits for: what
    /// is given back must not hold up whoever gives it.
    pub(crate) fn by_call(
        connection: &gio::DBusConnection,
        method: Method<'_>,
        arguments: Option<&glib::Variant>,
    ) -> Self {
        let connection = connection.clone();
        let [service, path, interface, name] =
            [method.service, method.path, method.interface, method.name].map(str::to_owned);
        let arguments = arguments.cloned();
        Self::new(move || {
            let message =
                gio::DBusMessage::new_method_call(Some(&service), &path, Some(&interface), &name);
            message.set_flags(
                gio::DBusMessageFlags::NO_REPLY_EXPECTED | gio::DBusMessageFlags::NO_AUTO_START,
            );
            if let Some(arguments) = &arguments {
                message.set_body(arguments);
            }
            crate::gtk::best_effort(
                connection.send_message(&message, gio::DBusSendMessageFlags::NONE),
                "giving something back to another process",
                "it stays until this process leaves the bus",
            );
        })
    }

    /// The well-known `name` on the bus, owned or asked for.
    pub(crate) fn name(connection: &gio::DBusConnection, name: &str) -> Self {
        let bus = Method {
            service: "org.freedesktop.DBus",
            path: "/org/freedesktop/DBus",
            interface: "org.freedesktop.DBus",
            name: "ReleaseName",
        };
        Self::by_call(connection, bus, Some(&(name,).to_variant()))
    }

    /// An object this process serves.
    pub(crate) fn object(
        connection: &gio::DBusConnection,
        registration: gio::RegistrationId,
    ) -> Self {
        let connection = connection.clone();
        Self::new(move || {
            crate::gtk::best_effort(
                connection.unregister_object(registration),
                "withdrawing an object from the session bus",
                "it answers until the process ends",
            );
        })
    }

    /// There is nothing to give back any more: the other side ended it, or
    /// it is meant to stay.
    pub(crate) fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(give_back) = self.0.take() {
            give_back();
        }
    }
}

/// Calls `method` and waits up to `patience` for its answer, of which `made`
/// makes the result: with a [`Held`] in it for whatever the call gives out.
///
/// The answer is heard however late it comes. A caller that gave up by then,
/// or whose patience ran out, is not there to take the result, which is
/// dropped, and so given back. Runs on a thread whose thread-default main
/// context is iterating.
pub(crate) async fn ask<T: 'static>(
    connection: &gio::DBusConnection,
    method: Method<'_>,
    arguments: &glib::Variant,
    patience: Duration,
    made: impl FnOnce(&glib::Variant) -> Option<T> + 'static,
) -> Result<T, DesktopError> {
    let (tell, told) = tokio::sync::oneshot::channel();
    connection.call(
        Some(method.service),
        method.path,
        method.interface,
        method.name,
        Some(arguments),
        None,
        gio::DBusCallFlags::NONE,
        // Without end: a bus call that times out forgets its answer.
        i32::MAX,
        gio::Cancellable::NONE,
        crate::gtk::callbacks::callback!(@unbound "service answer", None, || (), move |reply| {
            drop(tell.send(reply.map(|reply| made(&reply))));
        }),
    );
    match glib::future_with_timeout(patience, told).await {
        Ok(Ok(Ok(Some(made)))) => Ok(made),
        Ok(Ok(Ok(None))) => Err(DesktopError::UnexpectedAnswer),
        Ok(Ok(Err(error))) => Err(error.into()),
        Ok(Err(_)) | Err(_) => Err(DesktopError::NoAnswer(patience)),
    }
}

/// Whether `error` is the other side's own answer, so that what was asked for
/// did not happen: not a call that ran out of time or lost its peer, which
/// may have done it all the same.
pub(crate) fn refused(error: &glib::Error) -> bool {
    gio::DBusError::remote_error(error).is_some_and(|name| {
        !["NoReply", "Timeout", "TimedOut", "Disconnected"]
            .iter()
            .any(|lost| name.strip_prefix("org.freedesktop.DBus.Error.") == Some(*lost))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    // Review A3, A5, A6
    #[test]
    fn what_is_held_is_given_back_once_however_it_ends_unless_it_is_to_stay() {
        let given_back = Arc::new(AtomicU32::new(0));
        let times = || given_back.load(Ordering::SeqCst);
        let hold = || {
            let given_back = Arc::clone(&given_back);
            Held::new(move || {
                given_back.fetch_add(1, Ordering::SeqCst);
            })
        };
        drop(hold());
        assert_eq!(times(), 1);
        let taken = hold();
        let unrun: Box<dyn FnOnce()> = Box::new(move || drop(taken));
        drop(unrun);
        assert_eq!(times(), 2, "work that never ran");
        hold().keep();
        assert_eq!(times(), 2);
    }
}
