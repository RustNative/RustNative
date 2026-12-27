//! Opening a URL with the person's chosen handler: the OpenURI portal
//! (`org.freedesktop.portal.OpenURI`) where one is on the bus — the only
//! way out of a sandbox, and what a desktop with portals routes through —
//! and GIO's default handler for the URL's type otherwise. Either opens any
//! scheme an installed application claims, so a URL goes to them only once
//! a [`UrlPolicy`] allows it.

use std::collections::HashMap;

use gio::prelude::*;
use rustnative_core::UrlPolicy;

use super::held::refused;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

/// How a URL was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// Through the OpenURI portal.
    Portal,
    /// Through GIO's default handler.
    DefaultHandler,
}

/// Opens `url`, if `policy` allows it.
///
/// # Errors
///
/// `policy` refuses `url`, neither the portal nor a default handler could
/// open it, or the portal did not say whether it did.
pub async fn open(url: &str, policy: &UrlPolicy) -> Result<Opened, String> {
    open_within(url, policy, 10_000).await
}

async fn open_within(url: &str, policy: &UrlPolicy, limit_ms: i32) -> Result<Opened, String> {
    policy.check(url).map_err(|refused| refused.to_string())?;
    if let Ok(connection) = gio::bus_get_future(gio::BusType::Session).await {
        let options: HashMap<String, glib::Variant> = HashMap::new();
        let opened = connection
            .call_future(
                Some(PORTAL),
                PATH,
                "org.freedesktop.portal.OpenURI",
                "OpenURI",
                Some(&("", url, options).to_variant()),
                None,
                // A portal that is not running is not started for this: the
                // default handler below is the answer then.
                gio::DBusCallFlags::NO_AUTO_START,
                limit_ms,
            )
            .await;
        match opened {
            Ok(_) => return Ok(Opened::Portal),
            Err(error) if refused(&error) => {}
            // It may open the link yet, and a second handler would open it
            // twice (review A16).
            Err(error) => return Err(format!("the portal did not answer for {url}: {error}")),
        }
    }
    gio::AppInfo::launch_default_for_uri_future(url, gio::AppLaunchContext::NONE)
        .await
        .map(|()| Opened::DefaultHandler)
        .map_err(|error| format!("no handler opened {url}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::fake_bus::{FakeService, Object};

    // Review A16
    #[test]
    fn a_portal_that_does_not_answer_is_not_followed_by_a_second_handler() {
        crate::gtk::testing::on_gtk(|| {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let held = std::sync::Mutex::new(held);
            let xml = r#"<node><interface name="org.freedesktop.portal.OpenURI">
                <method name="OpenURI"><arg type="s" direction="in"/><arg type="s" direction="in"/>
                  <arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                </interface></node>"#;
            let portal = FakeService::start(
                PORTAL,
                vec![Object {
                    path: PATH.into(),
                    xml: xml.into(),
                    handler: std::sync::Arc::new(move |_, _| {
                        drop(held.lock().map(|held| held.recv()));
                        Err("too late".to_owned())
                    }),
                }],
            );
            let link = "https://example.com/";
            let opened = glib::MainContext::default()
                .block_on(open_within(link, &UrlPolicy::default(), 200))
                .expect_err("nobody said that it opened");
            assert!(opened.contains("did not answer"), "{opened}");
            assert_eq!(portal.calls_to("OpenURI").len(), 1);
            drop(release);
        });
    }
}
