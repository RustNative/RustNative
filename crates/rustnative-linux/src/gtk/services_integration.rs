//! The services against the real GTK thread and fake freedesktop services
//! on the test's private bus (Phase 6).

use std::future::Future;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{
    ClipboardService, FileDialogKind, FileDialogRequest, FileDialogService, SystemService,
};

use super::testing::on_gtk;
use crate::desktop::fake_bus::{FakeService, Object};

/// Runs `future` on another thread (as a component's task would run) while
/// this — the GTK — thread keeps its main context going, and returns what
/// it produced.
fn drive<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
    let (reply, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the receiver may have hung up, and then no one is waiting for the answer"
        )]
        let _ = reply.send(runtime.block_on(future));
    });
    let context = glib::MainContext::default();
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(value) = answer.try_recv() {
            return value;
        }
        assert!(Instant::now() < until, "the service did not answer");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn the_clipboard_round_trips_through_gdk() {
    if !crate::skip::clipboard_or_skip() {
        return;
    }
    on_gtk(|| {
        drive(async { crate::LinuxClipboard.write_text("from a task".into()).await })
            .expect("written");
        let read = drive(async { crate::LinuxClipboard.read_text().await }).expect("read");
        // Not `assert_eq!`: it prints what was read, perhaps the user's own.
        assert!(read.as_deref() == Some("from a task"), "another text");
    });
}

mod silent {
    use std::future::Future;
    use std::pin::Pin;

    use gtk::subclass::prelude::*;
    use gtk::{gdk, gio, glib};

    /// Text that its owner promises and never hands over.
    #[derive(Default)]
    pub(super) struct Silent;

    #[glib::object_subclass]
    impl ObjectSubclass for Silent {
        const NAME: &'static str = "RnTestSilentClipboard";
        type Type = Owner;
        type ParentType = gdk::ContentProvider;
    }

    impl ObjectImpl for Silent {}

    impl ContentProviderImpl for Silent {
        fn formats(&self) -> gdk::ContentFormats {
            gdk::ContentFormats::new(&["text/plain;charset=utf-8"])
        }

        fn write_mime_type_future(
            &self,
            _: &str,
            _: &gio::OutputStream,
            _: glib::Priority,
        ) -> Pin<Box<dyn Future<Output = Result<(), glib::Error>> + 'static>> {
            Box::pin(std::future::pending())
        }
    }

    glib::wrapper! {
        pub(super) struct Owner(ObjectSubclass<Silent>) @extends gdk::ContentProvider;
    }
}

// Review A15: the clipboard's owner is another client (a display connection
// of its own), and hangs.
#[test]
fn a_clipboard_whose_owner_never_answers_fails_to_read() {
    // On Wayland only a client with the keyboard may offer a selection.
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("needs the private X server (tools/linux-session.sh xvfb)");
        return;
    }
    on_gtk(|| {
        let other = gtk::gdk::Display::open(None).expect("a second display connection");
        let owner: silent::Owner = glib::Object::new();
        other.clipboard().set_content(Some(&owner)).expect("offered");
        let ours = gtk::gdk::Display::default().expect("a display").clipboard();
        super::testing::pump_until("the other client's offer", Duration::from_secs(5), || {
            !ours.is_local() && ours.formats().contain_mime_type("text/plain;charset=utf-8")
        });
        let read = drive(async { crate::LinuxClipboard.read_text().await });
        assert!(read.is_err_and(|error| error.to_string().contains("does not answer")));
        other.clipboard().set_content(None::<&gtk::gdk::ContentProvider>).expect("taken back");
        other.close();
    });
}

/// A notification server that says it can do `capabilities`.
fn notification_server(
    calls: Arc<Mutex<u32>>,
    capabilities: &'static [&'static str],
) -> FakeService {
    let xml = r#"<node><interface name="org.freedesktop.Notifications">
        <method name="Notify">
          <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
          <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
          <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
        </method>
        <method name="GetCapabilities"><arg type="as" direction="out"/></method>
        <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
        </interface></node>"#;
    FakeService::start(
        "org.freedesktop.Notifications",
        vec![Object {
            path: "/org/freedesktop/Notifications".into(),
            xml: xml.into(),
            handler: Arc::new(move |method, _| {
                if method == "GetCapabilities" {
                    return Ok((capabilities.to_vec(),).to_variant());
                }
                let mut count = calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                *count += 1;
                Ok((40_u32 + *count,).to_variant())
            }),
        }],
    )
}

/// The conformance suites' host: the real services on the GTK thread, a
/// notification server of the test's own, and a folder of its own, removed
/// with it.
struct Desktop {
    server: FakeService,
    directory: std::path::PathBuf,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.directory);
        if !std::thread::panicking() {
            removed.expect("the folder is removed");
        }
    }
}

/// The suites [`Desktop`] never runs.
const LEFT_OUT: [(&str, &str); 5] = [
    ("storage", "the backend implements no `StorageService`: an application brings its own"),
    (
        "secure_storage",
        "`services::secure_storage::tests::a_secret_round_trips_through_the_keyring_and_is_deleted` \
         runs it, with a keyring daemon of its own",
    ),
    ("work", "the backend implements no `WorkScheduler`"),
    (
        "http",
        "`services::http::tests::the_client_keeps_the_conformance_suites_http_promises` runs it, \
         with a server of its own",
    ),
    ("share", "the backend implements no `ShareService`"),
];

impl rustnative_conformance::services::ServiceHost for Desktop {
    fn services(&self) -> rustnative_core::Services {
        rustnative_core::Services::default()
            .with_clipboard(Arc::new(crate::LinuxClipboard))
            .with_system(Arc::new(crate::LinuxSystem::named("Notes")))
            .with_state_store(Arc::new(
                crate::FileStateStore::in_directory(self.directory.join("state")).expect("a store"),
            ))
            .with_documents(Arc::new(rustnative_core::services::FileDocuments))
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        glib::MainContext::default().block_on(future)
    }

    fn document_location(&self) -> Option<String> {
        // As a file dialog answers: a path, with a space and beyond ASCII.
        Some(self.directory.join("Entwürfe – 1.txt").display().to_string())
    }

    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        let text = |call: &crate::desktop::fake_bus::Call, at| {
            call.parameters.child_value(at).get::<String>().unwrap_or_default()
        };
        let calls = self.server.calls_to("Notify");
        Some(calls.iter().map(|call| (text(call, 3), text(call, 4))).collect())
    }
}

// Task 6.2; Task 3.10 step 2
#[test]
fn the_services_keep_the_conformance_suites_promises() {
    let mut left_out = LEFT_OUT.to_vec();
    if !crate::skip::clipboard_or_skip() {
        left_out.push(("clipboard", "it would overwrite the display's clipboard"));
    }
    on_gtk(move || {
        let directory =
            std::env::temp_dir().join(format!("rustnative-services-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a folder");
        let server = notification_server(Arc::default(), &["body"]);
        rustnative_conformance::services::all(&Desktop { server, directory }, &left_out);
    });
}

#[test]
fn a_notification_reaches_the_notification_server_and_its_click_comes_back() {
    on_gtk(|| {
        let server = notification_server(Arc::default(), &["body", "body-markup"]);
        drive(async {
            crate::LinuxSystem::named("Notes")
                .notify("Saved".into(), "<b>All</b> changes & more".into())
                .await
        })
        .expect("delivered");
        let notify = server.calls_to("Notify");
        let call = notify.first().expect("one Notify call");
        let (application, _, _, title, body, _, _, _) = call
            .parameters
            .get::<(
                String,
                u32,
                String,
                String,
                String,
                Vec<String>,
                std::collections::HashMap<String, glib::Variant>,
                i32,
            )>()
            .expect("the Notify signature");
        assert_eq!(
            (application.as_str(), title.as_str(), body.as_str()),
            // L6-F32: the server renders markup, and is given none.
            ("Notes", "Saved", "&lt;b&gt;All&lt;/b&gt; changes &amp; more")
        );

        // A notification with a click handler offers the default action,
        // and the server's ActionInvoked reaches the handler.
        let clicked = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = std::rc::Rc::clone(&clicked);
        let delivered = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = std::rc::Rc::clone(&delivered);
        glib::MainContext::default().spawn_local(async move {
            let on_click: Box<dyn Fn()> = Box::new(move || seen.set(true));
            *result.borrow_mut() = Some(
                crate::desktop::notifications::notify("Notes", "Click me", "", Some(on_click))
                    .await,
            );
        });
        super::testing::pump_until("the second notification", Duration::from_secs(5), || {
            delivered.borrow().is_some()
        });
        let Some(Ok(crate::desktop::notifications::Delivered::Server(id))) =
            delivered.borrow().clone()
        else {
            panic!("delivered to the server: {:?}", delivered.borrow())
        };
        // The subscription's match rule reaches the bus asynchronously, so
        // the server keeps reporting the click until it lands.
        let until = Instant::now() + Duration::from_secs(5);
        while !clicked.get() {
            assert!(Instant::now() < until, "the click never arrived");
            server.emit(
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "ActionInvoked",
                (id, "default").to_variant(),
            );
            super::testing::pump_for(Duration::from_millis(100));
        }
    });
}

#[test]
fn a_url_opens_through_the_openuri_portal() {
    on_gtk(|| {
        let xml = r#"<node><interface name="org.freedesktop.portal.OpenURI">
            <method name="OpenURI"><arg type="s" direction="in"/><arg type="s" direction="in"/>
            <arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
            </interface></node>"#;
        let portal = FakeService::start(
            "org.freedesktop.portal.Desktop",
            vec![Object {
                path: "/org/freedesktop/portal/desktop".into(),
                xml: xml.into(),
                handler: Arc::new(|_, _| {
                    Ok((glib::variant::ObjectPath::try_from(
                        "/org/freedesktop/portal/desktop/request/1/t",
                    )
                    .expect("a path"),)
                        .to_variant())
                }),
            }],
        );
        drive(async {
            crate::LinuxSystem::default().open_url("https://example.com/docs".into()).await
        })
        .expect("opened");
        let call = portal.calls_to("OpenURI").first().cloned().expect("the portal was asked");
        let (_, uri, _) = call
            .parameters
            .get::<(String, String, std::collections::HashMap<String, glib::Variant>)>()
            .expect("args");
        assert_eq!(uri, "https://example.com/docs");
        for refused in ["file:///etc/passwd", "javascript:alert(1)", "mailt€x"] {
            let error =
                drive(async move { crate::LinuxSystem::default().open_url(refused.into()).await })
                    .expect_err("refused");
            assert!(
                error.to_string().contains("not opened") || error.to_string().contains("scheme")
            );
        }
        assert_eq!(portal.calls_to("OpenURI").len(), 1, "a refused URL never reached the portal");
    });
}

#[test]
#[allow(
    deprecated,
    reason = "driving GTK's own chooser dialog as a person would, through its FileChooser interface"
)]
fn a_file_dialog_returns_what_the_person_chose_and_none_when_dismissed() {
    on_gtk(|| {
        let chosen = std::env::temp_dir().join("rustnative-dialog-choice.txt");
        std::fs::write(&chosen, b"x").expect("a file to choose");
        for accept in [true, false] {
            let request = FileDialogRequest {
                kind: FileDialogKind::OpenFile,
                title: Some("Pick one".into()),
                filters: vec![("Text".into(), vec!["txt".into()])],
                owner: None,
            };
            let (reply, answer) = mpsc::channel();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime");
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the receiver may have hung up, and then no one is waiting for the answer"
                )]
                let _ = reply.send(runtime.block_on(crate::LinuxFileDialogs.show(request)));
            });
            let mut dialog = None;
            super::testing::pump_until("GTK's chooser", Duration::from_secs(10), || {
                dialog = gtk::Window::list_toplevels()
                    .into_iter()
                    .find_map(|window| window.downcast::<gtk::FileChooserDialog>().ok())
                    .filter(gtk::prelude::WidgetExt::is_visible);
                dialog.is_some()
            });
            let dialog = dialog.expect("the dialog");
            assert_eq!(dialog.title().as_deref(), Some("Pick one"));
            let response = if accept {
                dialog.set_file(&gtk::gio::File::for_path(&chosen)).expect("selectable");
                // The chooser selects the file once its folder has loaded,
                // and ignores an Accept with nothing selected.
                super::testing::pump_until("the selection", Duration::from_secs(10), || {
                    dialog.file().and_then(|file| file.path()).as_deref() == Some(chosen.as_path())
                });
                gtk::ResponseType::Accept
            } else {
                gtk::ResponseType::Cancel
            };
            dialog.response(response);
            let context = glib::MainContext::default();
            let until = Instant::now() + Duration::from_secs(10);
            let result = loop {
                if let Ok(result) = answer.try_recv() {
                    break result;
                }
                assert!(Instant::now() < until, "the dialog did not answer");
                context.iteration(false);
            };
            let expected = accept.then(|| chosen.to_string_lossy().into_owned());
            assert_eq!(result.expect("no failure"), expected);
        }
    });
}
