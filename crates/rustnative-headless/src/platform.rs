//! [`HeadlessPlatform`]: the headless backend behind the ordinary
//! [`Platform`] seam.

use std::any::Any;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use rustnative_core::{
    Application, Capability, Platform, PlatformCapabilities, RunError, UnsupportedPlatform,
    WindowId,
};

use crate::measure::HeadlessMeasurer;
use crate::tree::HeadlessTree;

/// Runs an [`Application`] with no host: realizes every window into a
/// [`HeadlessTree`], pumps its tasks, and returns once the application has
/// been quiet for the idle timeout.
///
/// Use [`crate::HeadlessApp`] to *drive* an application; use this where
/// code is written against [`Platform`] and should run unchanged with no
/// display — a CI smoke test, a server rendering a tree to inspect it.
///
/// ```
/// use rustnative_core::{Application, Node, Platform, Size, Window, Component, Event};
/// use rustnative_headless::HeadlessPlatform;
///
/// struct Hello;
/// impl Component for Hello {
///     type Props = ();
///     type Message = ();
///     fn new((): ()) -> Self { Self }
///     fn props(&self) -> &() { &() }
///     fn set_props(&mut self, (): ()) {}
///     fn view(&self) -> Node { Node::label("hello", "Hello") }
///     fn update(&mut self, _event: Event) {}
/// }
///
/// let application = Application::new(Hello::new(()), Window::new("Hello", Size::new(200, 100)));
/// let mut platform = HeadlessPlatform::new();
/// platform.run(application)?;
/// let tree = platform.realized(rustnative_core::WindowId::PRIMARY).expect("realized");
/// assert!(tree.describe().contains("\"Hello\""));
///
/// // The view, in markup:
/// assert_eq!(rustnative_core::rsx! { <Label key="hello" text="Hello" /> }, Hello.view());
/// # Ok::<(), rustnative_core::UnsupportedPlatform>(())
/// ```
#[derive(Debug)]
pub struct HeadlessPlatform {
    idle_timeout: Duration,
    measurer: HeadlessMeasurer,
    trees: HashMap<WindowId, HeadlessTree>,
}

impl Default for HeadlessPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadlessPlatform {
    /// A headless platform that returns after 100 ms without a change
    /// delivered, ready tasks or not (R4): a task that yields for longer
    /// than that without changing anything is cut off.
    #[must_use]
    pub fn new() -> Self {
        Self {
            idle_timeout: Duration::from_millis(100),
            measurer: HeadlessMeasurer::new(),
            trees: HashMap::new(),
        }
    }

    /// Returns after `timeout` without a change delivered instead.
    #[must_use]
    pub const fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout;
        self
    }

    /// The realized model of window `id` after the last run.
    #[must_use]
    pub fn realized(&self, id: WindowId) -> Option<&HeadlessTree> {
        self.trees.get(&id)
    }

    fn realize(&mut self, application: &Application) {
        let ids = application.window_ids();
        self.trees.retain(|id, _| ids.contains(id));
        for id in ids {
            if let (Some(view), Some(state)) =
                (application.view_for(id), application.window_state(id))
            {
                self.trees.entry(id).or_default().realize(
                    &view,
                    application.theme(),
                    state.size(),
                    self.measurer,
                    application.layout_direction(id),
                    application.environment_for(id, &rustnative_core::keys::SAFE_AREA),
                );
            }
        }
    }
}

/// What the headless model realizes: windows and their state, persisted
/// state, deep links, the lifecycle, right-to-left mirroring
/// (`tests/portable_surface.rs`), and command shortcuts (through
/// `HeadlessApp::press`) — and nothing it only records.
pub(crate) fn headless_capabilities() -> PlatformCapabilities {
    PlatformCapabilities::new([
        Capability::MultipleWindows,
        Capability::WindowManagement,
        Capability::StatePersistence,
        Capability::DeepLinks,
        Capability::Lifecycle,
        Capability::RightToLeft,
        Capability::CommandShortcuts,
    ])
}

impl Platform for HeadlessPlatform {
    type Error = UnsupportedPlatform;

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::HEADLESS
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::HEADLESS_UNITS)
    }

    fn run(&mut self, mut application: Application) -> Result<(), RunError<Self::Error>> {
        let _ = application.enable_inspection_from_env();
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        self.realize(&application);
        // Quiet means no change delivered, ready tasks or not: a pump runs
        // passes within a budget (L3-F22), so a task still ready after it
        // is pumped again at once (M5), but a task that keeps waking itself
        // and changes nothing does not hold the run open past the timeout
        // (R4), as `HeadlessApp::settle`'s busy rule does not.
        let mut quiet_since = Instant::now();
        while quiet_since.elapsed() < self.idle_timeout {
            let inspected = application.poll_inspection(&crate::HeadlessInspect::new(&self.trees));
            if application.pump_tasks() || inspected {
                self.realize(&application);
                quiet_since = Instant::now();
            } else if !application.has_ready_tasks() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.realize(&application);
        Ok(())
    }

    /// What this backend genuinely realizes in its model — and nothing it
    /// only records. Draw lists, for instance, are kept but never
    /// rasterized, so [`Capability::CustomDrawing`] is not claimed.
    fn capabilities(&self) -> PlatformCapabilities {
        headless_capabilities()
    }

    fn native_extension(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wakes itself forever and changes nothing.
    struct Spinner;

    impl rustnative_core::Component for Spinner {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> rustnative_core::Node {
            rustnative_core::Node::label("spinner", "spinning")
        }
        fn update(&mut self, _event: rustnative_core::Event) {}
        fn render(
            &mut self,
            context: &mut rustnative_core::ComponentContext<'_, ()>,
        ) -> rustnative_core::Node {
            context.spawn_local(std::future::poll_fn(|cx| {
                cx.waker().wake_by_ref();
                std::task::Poll::<()>::Pending
            }));
            self.view()
        }
    }

    /// R4: a run ends once nothing has changed for the idle timeout, even
    /// with a task that keeps waking itself; it used to run forever.
    #[test]
    fn a_run_with_a_task_that_wakes_itself_ends_at_the_idle_timeout() {
        use rustnative_core::Component as _;
        let application = Application::new(
            Spinner::new(()),
            rustnative_core::Window::new("spinning", rustnative_core::Size::new(100, 100)),
        );
        let (done, finished) = std::sync::mpsc::channel();
        let started = Instant::now();
        // A run that never ends must fail, not hang the test binary.
        let watchdog = std::thread::spawn(move || {
            if finished.recv_timeout(Duration::from_secs(20)).is_err() {
                // Straight to stderr: the test's captured output dies with
                // the abort.
                std::io::Write::write_all(
                    &mut std::io::stderr(),
                    b"the run did not end within 20 s with a task waking itself\n",
                )
                .ok();
                std::process::abort();
            }
        });
        HeadlessPlatform::new()
            .with_idle_timeout(Duration::from_millis(50))
            .run(application)
            .expect("a headless run");
        let _sent = done.send(());
        assert!(started.elapsed() < Duration::from_secs(20));
        watchdog.join().expect("the watchdog");
    }

    #[test]
    fn capabilities_only_advertise_what_the_model_realizes() {
        let capabilities = HeadlessPlatform::new().capabilities();
        for unrealized in [
            Capability::CustomDrawing,
            Capability::NativeSurfaces,
            Capability::Clipboard,
            Capability::Menus,
            Capability::Animations,
            Capability::FileDialogs,
            // There is no display server: nothing is placed or decorated.
            Capability::WindowPlacement,
            Capability::ServerSideDecorations,
            Capability::GlobalMenuBar,
        ] {
            assert!(
                !capabilities.supports(unrealized),
                "{unrealized:?} is not realized headlessly"
            );
        }
    }
}
