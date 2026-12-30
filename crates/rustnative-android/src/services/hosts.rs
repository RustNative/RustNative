//! Which host a request goes to, and what the client's pins say of it.
//! [`CertificatePins::lookup`] decides both times it is asked: by `http.rs`
//! before a connection is made, and by `RnHttp`'s verifier, through
//! `RnBridge.nativePin`, with the host that was connected to (L6-F33).
//!
//! Android's HTTP stack reads a URL its own way: it ends the host at a
//! `\`, undoes `%2E`, and maps `ａｐｉ` to `api`. So a client with pins
//! refuses a host spelled in any way two readers could read differently,
//! and what decides is the host the connection was made to.

use std::cell::RefCell;
use std::sync::Arc;

use rustnative_core::{CertificatePins, HostPins, ServiceError};

/// What `RnBridge.nativePin` answers about the certificate of the host
/// connected to. 0, which is also what a panic answers, refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum Verdict {
    /// The host is pinned and this certificate is for none of its keys, or what
    /// was connected to is not what the request names.
    Refused = 0,
    /// The host has no pins.
    Unpinned = 1,
    /// The certificate is for one of the host's pinned keys.
    Allowed = 2,
}

/// Whether `url` is `https`, and its host, when it is an `http` or `https`
/// URL whose authority has no character that readers disagree about.
fn host_of(url: &str) -> Option<(bool, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let secure = scheme.eq_ignore_ascii_case("https");
    if !secure && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // A name and a password are not part of a request here, and where they
    // end is one more thing to disagree about.
    if !authority.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'@')) {
        return None;
    }
    let (host, port) = match authority.rfind(']') {
        Some(end) => authority.split_at(end + 1),
        None => authority.split_at(authority.find(':').unwrap_or(authority.len())),
    };
    let digits = port.is_empty() || port.strip_prefix(':')?.bytes().all(|b| b.is_ascii_digit());
    digits.then_some((secure, host))
}

/// Whether the request for `url` goes to a pinned host. Asked before each
/// connection, the redirects' included.
///
/// # Errors
///
/// The client has pins, and `url`'s host is not plain or is pinned and
/// would be reached over plain HTTP.
pub(crate) fn before_connecting(pins: &CertificatePins, url: &str) -> Result<bool, ServiceError> {
    let (secure, host) = host_of(url).unwrap_or((false, ""));
    match pins.lookup(host) {
        HostPins::NotPinned => Ok(false),
        // Neither quotes the URL, which may carry a token.
        HostPins::NotPlain => Err(ServiceError::new(
            "a URL is not requested: this client has pins, and it is not the URL of a plain host \
             (an international name is written `xn--…`)",
        )),
        HostPins::Pinned(_) if !secure => Err(ServiceError::new(format!(
            "{host} is pinned, and cannot be reached over plain HTTP"
        ))),
        HostPins::Pinned(_) => Ok(true),
    }
}

/// What the request being sent may connect to.
struct Request {
    pins: Arc<CertificatePins>,
    /// What [`before_connecting`] said of it.
    pinned: bool,
}

thread_local! {
    /// The request this thread is sending. The verifier runs on the thread
    /// that connects; on any other it finds nothing here, and refuses.
    static SENDING: RefCell<Option<Request>> = const { RefCell::new(None) };
}

/// Runs `send` with [`verdict`] answering by `pins`; `pinned` is what
/// [`before_connecting`] said of the request.
pub(crate) fn held_to<R>(pins: &Arc<CertificatePins>, pinned: bool, send: impl FnOnce() -> R) -> R {
    /// Forgets the request, however `send` ends.
    struct Sent;
    impl Drop for Sent {
        fn drop(&mut self) {
            SENDING.with(|sending| sending.borrow_mut().take());
        }
    }
    SENDING.with(|sending| {
        *sending.borrow_mut() = Some(Request { pins: Arc::clone(pins), pinned });
    });
    let _sent = Sent;
    send()
}

/// Whether the request this thread is sending may go to `host`, which it
/// has connected to and which showed a certificate for the key with digest
/// `sha256`.
pub(crate) fn verdict(host: &str, sha256: &[u8]) -> Verdict {
    SENDING.with(|sending| {
        let sending = sending.borrow();
        let Some(Request { pins, pinned }) = sending.as_ref() else { return Verdict::Refused };
        match pins.lookup(host) {
            HostPins::NotPinned if !pinned => Verdict::Unpinned,
            HostPins::Pinned(digests)
                if digests.iter().any(|digest| digest.as_slice() == sha256) =>
            {
                Verdict::Allowed
            }
            // The last is a request for a pinned host that was connected to
            // another.
            HostPins::Pinned(_) | HostPins::NotPlain | HostPins::NotPinned => Verdict::Refused,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustnative_core::CertificatePins;

    use super::{Verdict, before_connecting, held_to, verdict};

    fn pins(host: &str) -> CertificatePins {
        CertificatePins::new().pin(host, [7; 32], [9; 32]).expect("a host")
    }

    // L6-F33: the pins were looked up under one reading of the URL and the
    // connection made under another, so each of these reached the pinned
    // host with no pin asked.
    #[test]
    fn no_spelling_of_a_pinned_host_goes_out_without_its_pins() {
        let pins = pins("api.example.com");
        for pinned in [
            "https://api.example.com/",
            "https://API.example.COM/a?b#c",
            "https://api.example.com.:443/",
            "HTTPS://api.example.com?x",
        ] {
            assert!(before_connecting(&pins, pinned).expect(pinned), "{pinned}");
        }
        for refused in [
            "https://api%2Eexample.com/",
            "https://api.example.com\\x/",
            "https://api.example.com\\@other.example/",
            "https://other.example\\@api.example.com/",
            "https://a@api.example.com/",
            "https://ａｐｉ.example.com/",
            "https://api。example.com/",
            "https://api.example.com../",
            "https://api.exa\tmple.com/",
            " https://api.example.com/",
            "https:/api.example.com/",
            "https:///api.example.com/",
            "https://api.example.com:4 43/",
            "url:https://api.example.com/",
            "http://api.example.com/",
        ] {
            let error = before_connecting(&pins, refused).expect_err(refused).to_string();
            assert!(!error.contains(refused), "it quotes the URL: {error}");
        }
        assert!(!before_connecting(&pins, "https://other.example/").expect("another host"));
        assert!(!before_connecting(&pins, "http://127.0.0.1:80/").expect("another host"));
    }

    #[test]
    fn a_client_without_pins_asks_nothing_of_a_url() {
        let none = CertificatePins::new();
        assert!(!before_connecting(&none, "https://bücher.example/").expect("no pins"));
        assert_eq!(
            held_to(&Arc::new(none), false, || verdict("bücher.example", &[7; 32])),
            Verdict::Unpinned
        );
    }

    #[test]
    fn a_pin_is_found_however_its_host_was_written() {
        for (pinned, url) in [
            ("Example.com.", "https://example.com/"),
            ("[::1]", "https://[0:0:0:0:0:0:0:1]:8443/"),
            ("::1", "https://[::1]/"),
        ] {
            assert!(before_connecting(&pins(pinned), url).expect(url), "{pinned}");
        }
    }

    #[test]
    fn the_host_connected_to_decides_and_not_the_one_asked_for() {
        let pins = Arc::new(pins("example.com."));
        let of = |asked: bool, host: &str, digest: &[u8]| {
            held_to(&pins, asked, || verdict(host, digest))
        };
        assert_eq!(of(true, "example.com", &[7; 32]), Verdict::Allowed);
        assert_eq!(of(true, "example.com", &[9; 32]), Verdict::Allowed, "the backup key");
        assert_eq!(of(true, "example.com", &[8; 32]), Verdict::Refused);
        assert_eq!(of(true, "example.com", &[7; 31]), Verdict::Refused);
        // Read as an unpinned host, connected to the pinned one.
        assert_eq!(of(false, "EXAMPLE.com.", &[8; 32]), Verdict::Refused);
        assert_eq!(of(true, "other.example", &[7; 32]), Verdict::Refused);
        assert_eq!(of(false, "other.example", &[8; 32]), Verdict::Unpinned);
        // Asked when nothing is being sent.
        assert_eq!(verdict("example.com", &[7; 32]), Verdict::Refused);
    }
}
