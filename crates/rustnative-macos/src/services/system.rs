//! Opening links, notifications, the device's conditions, and the pages of
//! the system's settings.

use block2::RcBlock;
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_core_foundation::CFString;
use objc2_foundation::{NSError, NSString, NSURL};
use rustnative_apple::services::notifications::{self, Notice};
use rustnative_apple::services::{ApplePermissions, network};
use rustnative_core::{Permission, ServiceError, SystemService, UrlPolicy};
use rustnative_data::Conditions;
use tokio::sync::oneshot;

/// The system's handlers of links, and its notification center. A link
/// reaches a handler only once the [`UrlPolicy`] allows it (by default
/// `http`, `https`, and `mailto`).
#[derive(Debug, Default, Clone)]
pub struct MacosSystem {
    url_policy: UrlPolicy,
}

impl MacosSystem {
    /// This service, opening the links that `policy` allows.
    #[must_use]
    pub fn with_url_policy(mut self, policy: UrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }
}

/// `url` as the system takes it. What may not stand in one is written in the
/// way that may.
fn parsed(url: &str) -> Result<objc2::rc::Retained<NSURL>, ServiceError> {
    NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| ServiceError::new("the system does not take this link"))
}

/// Opens `url`, and has the error told that came of it.
fn open(url: &str) -> Result<oneshot::Receiver<Option<String>>, ServiceError> {
    let url = parsed(url)?;
    let (reply, answer) = oneshot::channel();
    let reply = std::sync::Mutex::new(Some(reply));
    let done = RcBlock::new(move |_: *mut NSRunningApplication, error: *mut NSError| {
        // SAFETY: the error that the system hands over, for this call, or
        // null.
        let error = unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string());
        let reply = reply.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(reply) = reply {
            // Refused only when nobody waits any more.
            drop(reply.send(error));
        }
    });
    NSWorkspace::sharedWorkspace().openURL_configuration_completionHandler(
        &url,
        &NSWorkspaceOpenConfiguration::configuration(),
        Some(&done),
    );
    Ok(answer)
}

#[async_trait::async_trait]
impl SystemService for MacosSystem {
    async fn open_url(&self, url: String) -> Result<(), ServiceError> {
        self.url_policy.check(&url)?;
        match open(&url)?.await {
            Ok(None) => Ok(()),
            Ok(Some(error)) => Err(ServiceError::new(format!("the link was not opened: {error}"))),
            Err(_) => Err(ServiceError::new("the system did not say whether the link opened")),
        }
    }

    async fn notify(&self, title: String, body: String) -> Result<(), ServiceError> {
        notifications::post(Notice { title, body, ..Notice::default() }).await
    }
}

/// The page of the system's settings that is about `permission`.
fn page(permission: Permission) -> Option<String> {
    let privacy = match permission {
        Permission::Camera => "Camera",
        Permission::Microphone => "Microphone",
        Permission::Location => "LocationServices",
        Permission::Contacts => "Contacts",
        Permission::Photos => "Photos",
        Permission::Bluetooth => "Bluetooth",
        Permission::Notifications => {
            return Some(
                "x-apple.systempreferences:com.apple.Notifications-Settings.extension".to_owned(),
            );
        }
        _ => return None,
    };
    Some(format!(
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_{privacy}"
    ))
}

/// The permission service, which opens the page of the system's settings that
/// a permission is on.
#[must_use]
pub const fn permissions() -> ApplePermissions {
    ApplePermissions::new(|permission| {
        page(permission)
            .and_then(|page| parsed(&page).ok())
            .is_some_and(|page| NSWorkspace::sharedWorkspace().openURL(&page))
    })
}

/// The device's conditions: the network as the Network framework sees it, and
/// what powers the Mac.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacosConditions;

impl Conditions for MacosConditions {
    fn network(&self) -> Result<bool, ServiceError> {
        network()
    }

    fn charging(&self) -> Result<bool, ServiceError> {
        #[link(name = "IOKit", kind = "framework")]
        unsafe extern "C" {
            /// What powers the Mac, by a name that is never let go of.
            fn IOPSGetProvidingPowerSourceType(
                snapshot: *const std::ffi::c_void,
            ) -> *const CFString;
        }
        // SAFETY: without a snapshot the function takes one of its own. What
        // it returns is null, or one of three constant names.
        let source = unsafe { IOPSGetProvidingPowerSourceType(std::ptr::null()).as_ref() };
        let source = source.ok_or_else(|| ServiceError::new("the system names no power source"))?;
        // (The others are a battery of the Mac's, and one between it and the
        // wall.)
        Ok(source.to_string() == "AC Power")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing is opened: each is refused before the system hears of it.
    #[test]
    fn a_link_that_the_policy_refuses_reaches_no_handler() {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let system = MacosSystem::default();
        for url in ["file:///etc/passwd", "x-apple.systempreferences:", "javascript:1", ""] {
            let std::task::Poll::Ready(refused) =
                system.open_url(url.to_owned()).as_mut().poll(&mut context)
            else {
                panic!("{url:?} is on its way");
            };
            refused.expect_err(url);
        }
    }

    #[test]
    fn a_link_is_taken_as_people_write_it() {
        for (url, taken) in [
            ("https://example.com/a?b=c#d", "https://example.com/a?b=c#d"),
            ("https://example.com/é b", "https://example.com/%C3%A9%20b"),
            ("mailto:a@example.com?subject=x%20y", "mailto:a@example.com?subject=x%20y"),
        ] {
            let parsed = parsed(url).expect(url).absoluteString().expect("a whole link");
            assert_eq!(parsed.to_string(), taken);
        }
    }

    #[test]
    fn every_permission_has_its_page() {
        for permission in [
            Permission::Camera,
            Permission::Microphone,
            Permission::Location,
            Permission::Contacts,
            Permission::Photos,
            Permission::Bluetooth,
            Permission::Notifications,
        ] {
            parsed(&page(permission).expect("a page")).expect("a link");
        }
    }

    // The same as `pmset -g batt` says.
    #[test]
    fn the_power_source_is_the_systems() {
        let said = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "batt"])
            .output()
            .expect("the system's tool");
        let said = String::from_utf8_lossy(&said.stdout).contains("'AC Power'");
        assert_eq!(MacosConditions.charging(), Ok(said));
        MacosConditions.network().expect("an answer");
    }
}
