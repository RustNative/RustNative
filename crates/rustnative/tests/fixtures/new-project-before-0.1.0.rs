//! compiles: its root component and its previews.

use rustnative_core::preview::{Preview, PreviewMatrix};
use rustnative_core::{Component, Event, Node, NodeId, classes};

/// The application's name, as people see it.
pub const APP_NAME: &str = "compiles";
/// The application's identity: its saved state and single instance.
pub const APP_ID: &str = "com.example.compiles";

/// The application's root component: state, a view of it, and what events
/// do to it.
pub struct App {
    clicks: u32,
}

impl Component for App {
    type Props = ();
    type Message = ();

    fn new((): Self::Props) -> Self {
        Self { clicks: 0 }
    }

    fn props(&self) -> &Self::Props {
        static PROPS: () = ();
        &PROPS
    }

    fn set_props(&mut self, (): Self::Props) {}

    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("greeting", format!("Hello from {APP_NAME}"))
                    .with_class(classes!("headline")),
                Node::label("count", format!("Clicked {} times", self.clicks)),
                Node::button("click", "Click me"),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("click")) {
            self.clicks += 1;
        }
    }
}

/// The application's previews: `rustnative preview` browses them, and
/// `tests/previews.rs` makes each one a golden test.
#[must_use]
pub fn previews() -> Vec<Preview> {
    vec![Preview::component::<App>("app", ()).with_matrix(PreviewMatrix::full())]
}

/// Runs the application on the host's own backend — Win32, GTK, or
/// Android's views, chosen by `rustnative-host` — with every service that
/// host provides.
///
/// # Errors
///
/// The backend could not start the application.
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    use rustnative_core::{Application, Platform as _, Size, Window};
    let identity = rustnative_host::AppIdentity::new(APP_ID, APP_NAME);
    // `rustnative run tui` (or `--tui`): the same application in the
    // terminal it was started from, on the terminal backend.
    if rustnative_host::wants_terminal() {
        let mut platform = rustnative_host::terminal(&identity);
        let mut application = Application::with_services(
            App::new(()),
            Window::new(APP_NAME, Size::new(0, 0)),
            rustnative_host::terminal_services(&identity, &platform)?,
        );
        application.set_theme(rustnative_core::app_theme!());
        platform.run(&mut application)?;
        return Ok(());
    }
    let mut application = Application::with_services(
        App::new(()),
        Window::new(APP_NAME, Size::new(480, 320)),
        rustnative_host::services(&identity)?,
    );
    // The theme `app.css` describes, compiled by the build script.
    application.set_theme(rustnative_core::app_theme!());
    rustnative_host::run(&mut application, &identity)?;
    Ok(())
}

// The Android entry: Android loads this crate as a library and calls `run`
// when the launcher activity starts (`rustnative run android`).
#[cfg(target_os = "android")]
rustnative_android::export_main!(run);
