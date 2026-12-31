//! Opening a URL with the person's chosen handler: the OpenURI portal
//! (`org.freedesktop.portal.OpenURI`) where one is on the bus — the only
//! way out of a sandbox, and what a desktop with portals routes through —
//! and GIO's default handler for the URL's type otherwise. Either opens any
//! scheme an installed application claims, so a URL goes to them only once
//! a [`UrlPolicy`] allows it.

use std::collections::HashMap;

use gio::prelude::*;
use rustnative_core::UrlPolicy;

use super::DesktopError;
use super::held::refused;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

/// How long a portal has to answer.
pub(crate) const LIMIT_MS: i32 = 10_000;

/// How a URL was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
pub async fn open(url: &str, policy: &UrlPolicy) -> Result<Opened, DesktopError> {
    open_with(url, policy, LIMIT_MS, default_handler).await
}

/// GIO's default handler for `url`: the program that opens it.
pub(crate) async fn default_handler(url: String) -> Result<(), glib::Error> {
    gio::AppInfo::launch_default_for_uri_future(&url, gio::AppLaunchContext::NONE).await
}

/// [`open`], giving a portal `limit_ms` to answer, and what none takes to
/// `handler`: a test launches no program.
pub(crate) async fn open_with<F>(
    url: &str,
    policy: &UrlPolicy,
    limit_ms: i32,
    handler: impl FnOnce(String) -> F,
) -> Result<Opened, DesktopError>
where
    F: Future<Output = Result<(), glib::Error>>,
{
    policy.check(url).map_err(DesktopError::Policy)?;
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
            Err(cause) => return Err(DesktopError::MaybeOpened(cause)),
        }
    }
    handler(url.to_owned()).await.map(|()| Opened::DefaultHandler).map_err(DesktopError::NotOpened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::fake_bus::{FakeService, Object, hold};

    /// A portal that answers every request to open something with `error`.
    fn portal(error: impl Fn() -> String + Send + Sync + 'static) -> FakeService {
        let xml = r#"<node><interface name="org.freedesktop.portal.OpenURI">
            <method name="OpenURI"><arg type="s" direction="in"/><arg type="s" direction="in"/>
              <arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
            </interface></node>"#;
        FakeService::start(
            PORTAL,
            vec![Object {
                path: PATH.into(),
                xml: xml.into(),
                handler: std::sync::Arc::new(move |_, _| Err(error())),
            }],
        )
    }

    // U45 review R14: only a refusal was tested, so a handler that was never
    // called would have passed.
    #[test]
    fn a_url_the_policy_allows_and_no_portal_takes_reaches_the_default_handler() {
        crate::gtk::testing::on_gtk(|| {
            // One that refuses, so that no portal of the desktop is asked.
            let portal = portal(|| "not here".to_owned());
            let policy = UrlPolicy::default();
            let mut opened = Vec::new();
            let mut open = |url: &str, answer: Result<(), glib::Error>| {
                let handler = |url| {
                    opened.push(url);
                    std::future::ready(answer)
                };
                let opening = open_with(url, &policy, 5_000, handler);
                glib::MainContext::default().block_on(opening)
            };
            for link in ["https://example.com/a?b=c&d", "mailto:someone@example.com"] {
                assert_eq!(open(link, Ok(())), Ok(Opened::DefaultHandler));
            }
            open("file:///etc/passwd", Ok(())).expect_err("the policy refuses it");
            let none = glib::Error::new(gio::IOErrorEnum::NotSupported, "no browser");
            let failed =
                open("https://example.com/?code=zq-1", Err(none)).expect_err("its failure is ours");
            assert!(failed.to_string().contains("no browser"), "{failed}");
            assert!(!format!("{failed} {failed:?}").contains("zq-1"), "{failed:?}");
            assert_eq!(
                opened,
                [
                    "https://example.com/a?b=c&d",
                    "mailto:someone@example.com",
                    "https://example.com/?code=zq-1"
                ]
            );
            assert_eq!(portal.calls_to("OpenURI").len(), 3, "the portal comes first");
        });
    }

    // Review A16
    #[test]
    fn a_portal_that_does_not_answer_is_not_followed_by_a_second_handler() {
        crate::gtk::testing::on_gtk(|| {
            let portal = portal(|| {
                hold();
                "too late".to_owned()
            });
            let link = "https://example.com/?code=zq-1";
            let handler = |_| -> std::future::Ready<Result<(), glib::Error>> {
                panic!("the portal may open it yet")
            };
            let opened = glib::MainContext::default()
                .block_on(open_with(link, &UrlPolicy::default(), 200, handler))
                .expect_err("nobody said that it opened");
            assert!(matches!(opened, DesktopError::MaybeOpened(_)), "{opened}");
            assert!(!format!("{opened} {opened:?}").contains("zq-1"), "{opened:?}");
            assert_eq!(portal.calls_to("OpenURI").len(), 1);
        });
    }
}
