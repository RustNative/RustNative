//! `PermissionService` on Linux.
//!
//! An application running unsandboxed (a distribution package, a tarball,
//! an AppImage) is not gated by the desktop at all: it has every resource
//! the person's account has, and every permission is `Granted`.
//!
//! Inside a sandbox (Flatpak, Snap) the portals gate two resources at use,
//! asking the person: the camera (the Camera portal's `AccessCamera`) and
//! the location (the Location portal's session). Their state is
//! `NotAsked` until a request in this run is answered — the portal's
//! permission store is not readable from inside the sandbox. Every other
//! resource is a static permission of the sandbox's manifest, granted at
//! install time.
//!
//! | Permission | Unsandboxed | Sandboxed |
//! |---|---|---|
//! | Camera | `Granted` | Camera portal, asked on request |
//! | Location | `Granted` | Location portal, asked on request |
//! | Microphone, Notifications, Contacts, Photos, Bluetooth | `Granted` | `Granted` (the manifest's) |

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rustnative_core::{Permission, PermissionService, PermissionState, ServiceError};

use super::on_gtk;
use crate::desktop::portal::{self, Response};

/// Linux's permission service.
#[derive(Debug, Clone)]
pub struct LinuxPermissions {
    sandboxed: bool,
    /// The answers given in this run.
    answers: Arc<Mutex<HashMap<Permission, PermissionState>>>,
}

impl Default for LinuxPermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxPermissions {
    /// The service, for this process's sandbox (or none).
    #[must_use]
    pub fn new() -> Self {
        Self::with_sandbox(portal::sandboxed())
    }

    fn with_sandbox(sandboxed: bool) -> Self {
        Self { sandboxed, answers: Arc::default() }
    }

    fn gated(&self, permission: Permission) -> bool {
        self.sandboxed && matches!(permission, Permission::Camera | Permission::Location)
    }
}

/// Asks the portal for `permission`.
async fn ask(permission: Permission) -> Result<Response, String> {
    use gio::prelude::*;
    let options = |token: &str| {
        let mut options: HashMap<String, glib::Variant> = HashMap::new();
        options.insert("handle_token".into(), token.to_variant());
        options
    };
    match permission {
        Permission::Camera => {
            portal::request("org.freedesktop.portal.Camera", "AccessCamera", |token| {
                (options(token),).to_variant()
            })
            .await
        }
        Permission::Location => {
            let connection = gio::bus_get_future(gio::BusType::Session)
                .await
                .map_err(|error| error.to_string())?;
            // Asking is the point: the session is closed however this ends,
            // by a caller that goes away while the person is asked too.
            let (session, _open) = portal::open_session(
                &connection,
                "org.freedesktop.portal.Location",
                "CreateSession",
            )
            .await?;
            let session = glib::variant::ObjectPath::try_from(session)
                .map_err(|_| "the Location portal's session has no path")?;
            portal::request("org.freedesktop.portal.Location", "Start", |token| {
                (session, "", options(token)).to_variant()
            })
            .await
        }
        _ => Ok(Response::Granted(HashMap::new())),
    }
}

#[async_trait::async_trait]
impl PermissionService for LinuxPermissions {
    fn state(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        if !self.gated(permission) {
            return Ok(PermissionState::Granted);
        }
        let answers = self.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(answers.get(&permission).copied().unwrap_or(PermissionState::NotAsked))
    }

    async fn request(&self, permission: Permission) -> Result<PermissionState, ServiceError> {
        if !self.gated(permission) {
            return Ok(PermissionState::Granted);
        }
        let response =
            on_gtk(move || async move { ask(permission).await.map_err(ServiceError::new) }).await?;
        let state = match response {
            Response::Granted(_) => PermissionState::Granted,
            Response::Denied => PermissionState::Denied,
            Response::Ended => PermissionState::NotAsked,
        };
        self.answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(permission, state);
        Ok(state)
    }

    fn open_settings(&self, permission: Permission) -> bool {
        // The desktop's own settings: GNOME Settings' panels, or Plasma's
        // modules; another desktop has no page to name.
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase();
        let (program, page) = if desktop.contains("GNOME") || desktop.contains("UNITY") {
            let panel = match permission {
                Permission::Camera => "camera",
                Permission::Microphone => "microphone",
                Permission::Location => "location",
                Permission::Notifications => "notifications",
                Permission::Bluetooth => "bluetooth",
                _ => "applications",
            };
            ("gnome-control-center", panel)
        } else if desktop.contains("KDE") {
            let module = match permission {
                Permission::Notifications => "kcm_notifications",
                Permission::Bluetooth => "kcm_bluetooth",
                _ => "kcm_app-permissions",
            };
            ("systemsettings", module)
        } else {
            return false;
        };
        std::process::Command::new(program).arg(page).spawn().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Permission; 7] = [
        Permission::Camera,
        Permission::Microphone,
        Permission::Location,
        Permission::Notifications,
        Permission::Contacts,
        Permission::Photos,
        Permission::Bluetooth,
    ];

    #[test]
    fn an_unsandboxed_application_is_not_gated() {
        let service = LinuxPermissions::with_sandbox(false);
        for permission in ALL {
            assert_eq!(
                service.state(permission).expect("answered"),
                PermissionState::Granted,
                "{permission:?}"
            );
        }
        let sandboxed = LinuxPermissions::with_sandbox(true);
        assert_eq!(
            sandboxed.state(Permission::Camera).expect("answered"),
            PermissionState::NotAsked
        );
        assert_eq!(
            sandboxed.state(Permission::Microphone).expect("answered"),
            PermissionState::Granted
        );
    }

    // Review A6
    #[test]
    fn a_location_request_nobody_waits_for_closes_its_dialog_and_its_session() {
        use crate::desktop::fake_bus::{FakeService, Object};
        use crate::gtk::testing::{pump_for, pump_until};
        use gio::prelude::*;
        use std::time::Duration;
        const SESSION: &str = "/org/freedesktop/portal/desktop/session/elsewhere/1";
        const DIALOG: &str = "/org/freedesktop/portal/desktop/request/elsewhere/1";
        crate::gtk::testing::on_gtk(|| {
            let location = r#"<node><interface name="org.freedesktop.portal.Location">
                <method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                <method name="Start"><arg type="o" direction="in"/><arg type="s" direction="in"/>
                  <arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                </interface></node>"#;
            let closes = |interface: &str| {
                format!(
                    r#"<node><interface name="{interface}"><method name="Close"/></interface></node>"#
                )
            };
            let object = |path: &str, xml: String| Object {
                path: path.into(),
                xml,
                handler: Arc::new(|method, _| {
                    let made = match method {
                        "CreateSession" => SESSION,
                        "Start" => DIALOG,
                        _ => return Ok(().to_variant()),
                    };
                    let made = glib::variant::ObjectPath::try_from(made).map_err(|_| "a path")?;
                    Ok((made,).to_variant())
                }),
            };
            let portal = FakeService::start(
                portal::PORTAL,
                vec![
                    object(portal::PATH, location.into()),
                    object(SESSION, closes("org.freedesktop.portal.Session")),
                    object(DIALOG, closes("org.freedesktop.portal.Request")),
                ],
            );
            let asking = glib::MainContext::default().spawn_local(async {
                drop(ask(Permission::Location).await);
            });
            let soon = Duration::from_secs(5);
            pump_until("the dialog", soon, || !portal.calls_to("Start").is_empty());
            pump_for(Duration::from_millis(200));
            assert!(portal.calls_to("Close").is_empty(), "the person is being asked");
            crate::gtk::testing::give_up(asking);
            pump_until("both to close", soon, || {
                let paths: Vec<String> =
                    portal.calls_to("Close").into_iter().map(|call| call.path).collect();
                paths == [DIALOG, SESSION]
            });
        });
    }

    #[test]
    fn a_sandboxed_camera_request_asks_the_portal_and_remembers_the_answer() {
        use crate::desktop::fake_bus::{FakeService, Object};
        use gio::prelude::*;
        crate::gtk::testing::on_gtk(|| {
            let xml = r#"<node><interface name="org.freedesktop.portal.Camera">
                <method name="AccessCamera"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                </interface></node>"#;
            let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                .expect("a session bus");
            let client = connection.clone();
            let portal = FakeService::start(
                portal::PORTAL,
                vec![Object {
                    path: portal::PATH.into(),
                    xml: xml.into(),
                    handler: Arc::new(move |_, parameters| {
                        let (options,) = parameters
                            .get::<(HashMap<String, glib::Variant>,)>()
                            .ok_or("options")?;
                        let token = options
                            .get("handle_token")
                            .and_then(glib::Variant::get::<String>)
                            .ok_or("a token")?;
                        let path = portal::request_path(&client, &token);
                        Ok((glib::variant::ObjectPath::try_from(path).map_err(|_| "a path")?,)
                            .to_variant())
                    }),
                }],
            );
            let service = LinuxPermissions::with_sandbox(true);
            let asking = service.clone();
            let (reply, answer) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let runtime =
                    tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(runtime.block_on(asking.request(Permission::Camera)));
            });
            let mut call = None;
            crate::gtk::testing::pump_until(
                "the portal call",
                std::time::Duration::from_secs(5),
                || {
                    call = portal.calls_to("AccessCamera").pop();
                    call.is_some()
                },
            );
            let (options,) = call
                .expect("called")
                .parameters
                .get::<(HashMap<String, glib::Variant>,)>()
                .expect("options");
            let token = options
                .get("handle_token")
                .and_then(glib::Variant::get::<String>)
                .expect("a token");
            let results: HashMap<String, glib::Variant> = HashMap::new();
            portal.emit(
                &portal::request_path(&connection, &token),
                "org.freedesktop.portal.Request",
                "Response",
                (1_u32, results).to_variant(),
            );
            let mut state = None;
            crate::gtk::testing::pump_until(
                "the answer",
                std::time::Duration::from_secs(5),
                || {
                    state = answer.try_recv().ok();
                    state.is_some()
                },
            );
            assert_eq!(state.expect("answered").expect("no failure"), PermissionState::Denied);
            assert_eq!(
                service.state(Permission::Camera).expect("answered"),
                PermissionState::Denied,
                "remembered"
            );
        });
    }
}
