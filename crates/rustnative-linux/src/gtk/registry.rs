//! Every window of one run, and the work each one does: the GTK
//! counterpart of the Windows backend's `WindowRegistry` and `Runtime`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{Application, Event, NodeId, Size, WindowId, WindowPresentation};

use super::backend::{Flow, Work, post, post_later};
use super::context::HostRef;
use super::layout_widget::RnLayout;
use super::rendering::number::{self, Typed};
use super::rendering::realization::Renderer;
use super::rendering::styling::StyleSheet;
use crate::desktop::settings::{PortalTraits, SettingsPortal};
use crate::{Error, NativeContext};

thread_local! {
    /// Each open window's `GtkWindow`, for code that names a window by id
    /// (a dialog's owner) without the registry at hand.
    static GTK_WINDOWS: RefCell<HashMap<WindowId, gtk::Window>> = RefCell::new(HashMap::new());
}

/// The `GtkWindow` of window `id`, if it is open (on the GTK thread).
pub(crate) fn gtk_window(id: WindowId) -> Option<gtk::Window> {
    GTK_WINDOWS.with(|windows| windows.borrow().get(&id).cloned())
}

/// The window `widget` is in, if it is in one of this backend's
/// `GtkWindow`s (on the GTK thread): the window a panic in its virtual
/// functions is the panic of.
pub(crate) fn window_of(widget: &impl IsA<gtk::Widget>) -> Option<WindowId> {
    let root = widget.as_ref().root()?.downcast::<gtk::Window>().ok()?;
    GTK_WINDOWS
        .try_with(|windows| {
            let windows = windows.try_borrow().ok()?;
            windows.iter().find(|(_, window)| **window == root).map(|(id, _)| *id)
        })
        .ok()
        .flatten()
}

/// One top-level window's native state.
pub(crate) struct WindowRuntime {
    pub(crate) id: WindowId,
    /// The GTK window (`None` for an embedded root, which lives in a
    /// host's widget tree).
    pub(crate) window: Option<gtk::Window>,
    /// The container every root node is placed in.
    pub(crate) root: RnLayout,
    pub(crate) renderer: Renderer,
    /// The content size the tree is laid out at.
    pub(crate) size: Size,
    /// How the application was last told the window is presented.
    presentation: WindowPresentation,
    /// The window this one is modal to, if any.
    pub(crate) modal_parent: Option<WindowId>,
    /// Whether a placement may be stored that could not be read: this
    /// window's does not replace it.
    placement_unread: bool,
    /// Whether a wake is already on its way to the loop.
    wake_pending: Arc<AtomicBool>,
    /// Keyboard, pointer, and input-method state (`gtk::input`).
    pub(crate) input: super::input::InputState,
    /// Running animations (`gtk::animation`).
    pub(crate) animation: super::animation::AnimationState,
    /// Native surfaces (`gtk::surface`).
    pub(crate) surfaces: super::surface::NativeSurfaces,
    /// The window's menu bar (`gtk::menu`).
    pub(crate) menu: Option<super::menu::WindowMenu>,
    /// The virtual lists whose scrolling is watched, each by what it scrolls
    /// by: one that stops scrolling and begins again does by another.
    watched_lists: HashMap<rustnative_core::NodeId, glib::WeakRef<gtk::Adjustment>>,
    /// The inspector's overlay, while shown (`gtk::inspect`).
    pub(crate) overlay: Option<super::canvas::RnCanvas>,
}

impl WindowRuntime {
    /// The number the component has for the number field `node`.
    fn number(&self, node: NodeId) -> Option<i64> {
        match self.renderer.snapshot.get(node)?.control {
            Some(rustnative_core::Control::Spinner { value, .. }) => Some(value),
            _ => None,
        }
    }

    /// Watches each virtual list's adjustments, so scrolling one recomputes
    /// its range (inside a range, nothing more happens).
    fn watch_list_scrolling(&mut self) {
        let snapshot = &self.renderer.snapshot;
        self.watched_lists.retain(|id, _| snapshot.contains(*id));
        let window = self.id;
        // The lists themselves, not the tree: the renderer tracks each one.
        for id in self.renderer.virtual_lists.extents().keys() {
            let Some(scrolled) = self
                .renderer
                .widget(*id)
                .and_then(|widget| widget.downcast_ref::<gtk::ScrolledWindow>())
            else {
                continue;
            };
            let (across, down) = (scrolled.hadjustment(), scrolled.vadjustment());
            let watched = self.watched_lists.insert(*id, down.downgrade());
            if watched.is_some_and(|watched| watched.upgrade().as_ref() == Some(&down)) {
                continue;
            }
            for adjustment in [across, down] {
                adjustment.connect_value_changed(crate::gtk::callbacks::callback!(
                    "connect_value_changed",
                    None,
                    || (),
                    move |_| post(Work::ListScrolled(window))
                ));
            }
        }
    }
}

impl std::fmt::Debug for WindowRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowRuntime")
            .field("id", &self.id)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Whether the settings portal is being asked what the desktop's settings are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asking {
    No,
    Yes,
    /// Something changed after it was asked: its answer may be the old one,
    /// so it is asked once more.
    Again,
}

/// Every window of one run.
pub(crate) struct WindowRegistry {
    application: HostRef<Application>,
    /// The open windows: a window that closed is released and leaves the map
    /// (L6-F42).
    pub(crate) windows: HashMap<WindowId, WindowRuntime>,
    /// Whether the primary window closed, which ends the run. The
    /// application still lists it, so it is not opened again.
    primary_gone: bool,
    pub(crate) styles: Rc<RefCell<StyleSheet>>,
    /// The widget an embedded primary window's root is handed to, instead
    /// of a `GtkWindow` (`LinuxPlatform::embed`).
    embedded: bool,
    /// Where the desktop's appearance settings are read from.
    portal: SettingsPortal,
    /// What they said last.
    portal_traits: PortalTraits,
    asking: Asking,
    /// Handlers on the process-wide `GtkSettings`, removed when this run
    /// ends.
    settings_handlers: Vec<glib::SignalHandlerId>,
    /// What those settings say of themselves, where this run wrote over it.
    followed: super::host_traits::Followed,
    /// The desktop's reduced-motion setting, which every timeline follows.
    motion: rustnative_core::MotionPreference,
    /// The desktop's lifecycle sources and the idle flush (`gtk::lifecycle`).
    lifecycle: super::lifecycle::Watchers,
    /// The application's id, for its tray icon and launcher entry.
    pub(crate) app_id: Option<String>,
    /// The tray icon, while shown.
    tray: Option<crate::desktop::tray::Tray>,
    /// Whether visible-range changes are being reported (`report_ranges`).
    reporting_ranges: bool,
}

impl WindowRegistry {
    pub(crate) fn new(application: HostRef<Application>, embedded: bool) -> Self {
        let portal = SettingsPortal::connect();
        portal.connect_changed(crate::gtk::callbacks::callback!(
            "connect_changed",
            None,
            || (),
            move || post(Work::PortalChanged)
        ));
        let mut settings_handlers = Vec::new();
        if let Some(settings) = gtk::Settings::default() {
            for property in [
                "gtk-application-prefer-dark-theme",
                "gtk-theme-name",
                "gtk-xft-dpi",
                // A new font changes every measurement: both caches start over.
                "gtk-font-name",
                "gtk-enable-animations",
            ] {
                settings_handlers.push(settings.connect_notify_local(
                    Some(property),
                    crate::gtk::callbacks::callback!(
                        "connect_notify_local",
                        None,
                        || (),
                        move |_, _| {
                            post_later(Work::HostTraitsChanged);
                        }
                    ),
                ));
            }
        }
        Self {
            application,
            windows: HashMap::new(),
            primary_gone: false,
            styles: Rc::new(RefCell::new(StyleSheet::install())),
            embedded,
            portal_traits: portal.traits(),
            portal,
            asking: Asking::No,
            settings_handlers,
            followed: super::host_traits::Followed::default(),
            motion: rustnative_core::MotionPreference::Full,
            lifecycle: super::lifecycle::Watchers::start(),
            app_id: None,
            tray: None,
            reporting_ranges: false,
        }
    }

    /// The lifecycle watchers (the idle flush clears its pending source).
    pub(crate) fn lifecycle_watchers(&self) -> &super::lifecycle::Watchers {
        &self.lifecycle
    }

    /// Stops hearing of the machine's memory, which tests do not decide.
    #[cfg(test)]
    pub(crate) fn ignore_memory(&mut self) {
        self.lifecycle.ignore_memory();
    }

    pub(super) fn lifecycle_watchers_mut(&mut self) -> &mut super::lifecycle::Watchers {
        &mut self.lifecycle
    }

    /// `window`'s menu bar, for tests.
    #[cfg(test)]
    pub(crate) fn window_menu(&self, window: WindowId) -> Option<&super::menu::WindowMenu> {
        self.windows.get(&window)?.menu.as_ref()
    }

    /// Brings every window's command-bound menu items up to date.
    fn refresh_menus(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            let Some(runtime) = self.windows.get_mut(&id) else { continue };
            let Some(mut menu) = runtime.menu.take() else { continue };
            let focused = runtime.input.focused;
            menu.refresh(|command| {
                self.with_application(|application| {
                    application.command_state(id, command, focused).map(|declared| {
                        (declared.is_enabled(), declared.is_checked(), declared.shortcut_key())
                    })
                })
            });
            if let Some(runtime) = self.windows.get_mut(&id) {
                runtime.menu = Some(menu);
            }
        }
    }

    /// Applies what the application asked of its surfaces (the tray, the
    /// launcher's progress, notifications from the tray).
    fn apply_surfaces(&mut self) {
        use rustnative_core::surfaces::{NOTIFICATION, SurfaceCommand};
        let commands =
            self.with_application(|application| application.services().surfaces().take());
        let action = |action: String| {
            post(Work::Event(
                WindowId::PRIMARY,
                Event::SurfaceAction {
                    window: WindowId::PRIMARY,
                    surface: rustnative_core::capability::SurfaceKind::TrayExtra,
                    action,
                },
            ));
        };
        let app_id = self
            .app_id
            .clone()
            .unwrap_or_else(|| glib::prgname().map(|name| name.to_string()).unwrap_or_default());
        for command in commands {
            match command {
                SurfaceCommand::ShowTray { tooltip, menu } => {
                    let menu: Vec<(String, String)> =
                        menu.into_iter().map(|item| (item.id, item.label)).collect();
                    if let Some(tray) = &self.tray {
                        tray.update(&tooltip, menu);
                    } else {
                        let icon = if app_id.is_empty() {
                            "application-x-executable".to_owned()
                        } else {
                            app_id.clone()
                        };
                        // Without a tray host the icon is not shown; the
                        // capability says so up front.
                        let failed = |reason: crate::desktop::DesktopError| {
                            super::best_effort(
                                Err::<(), _>(reason),
                                "showing the tray icon",
                                "the application runs without one",
                            );
                        };
                        let refused = crate::gtk::callbacks::callback!(
                            "tray refused",
                            None,
                            || (),
                            move |reason| {
                                failed(reason);
                                post(Work::Call(Box::new(|registry| registry.tray = None)));
                            }
                        );
                        match crate::desktop::tray::Tray::show(
                            &app_id, &icon, &tooltip, menu, action, refused,
                        ) {
                            Ok(tray) => self.tray = Some(tray),
                            Err(reason) => failed(reason),
                        }
                    }
                }
                SurfaceCommand::HideTray => self.tray = None,
                SurfaceCommand::Progress(progress) => {
                    crate::desktop::tray::set_progress(&app_id, progress);
                }
                // The tray's notifications carry no buttons: one with actions
                // shows as a plain notification whose click still returns.
                SurfaceCommand::Notify { title, body }
                | SurfaceCommand::NotifyWithActions { title, body, .. } => {
                    let application =
                        glib::application_name().map(|name| name.to_string()).unwrap_or_default();
                    glib::MainContext::default().spawn_local(async move {
                        // Bound to this run: a click after it is no one's.
                        let clicked: Box<dyn Fn()> = Box::new(super::callbacks::callback!(
                            "notification click",
                            None,
                            || (),
                            move || action(NOTIFICATION.to_owned())
                        ));
                        super::best_effort(
                            crate::desktop::notifications::notify(
                                &application,
                                &title,
                                &body,
                                Some(clicked),
                            )
                            .await,
                            "showing a notification",
                            "the person does not see it",
                        );
                    });
                }
                // A jump list is the desktop entry's actions, fixed when the
                // application is packaged (`Capability::Surface(JumpList)`
                // is not advertised).
                _ => {}
            }
        }
    }

    /// Asks the portal what the desktop's settings are now, and goes on: the
    /// answer is another piece of work, however long the portal takes.
    fn ask_portal(&mut self) {
        if self.asking != Asking::No {
            self.asking = Asking::Again;
            return;
        }
        self.asking = Asking::Yes;
        self.portal.traits_later(crate::gtk::callbacks::callback!(
            "settings portal answer",
            None,
            || (),
            move |traits| {
                post(Work::Call(Box::new(move |registry| registry.portal_answered(traits))));
            }
        ));
    }

    fn portal_answered(&mut self, traits: PortalTraits) {
        self.portal_traits = traits;
        post(Work::HostTraitsChanged);
        if std::mem::replace(&mut self.asking, Asking::No) == Asking::Again {
            self.ask_portal();
        }
    }

    /// Reads the host's traits, makes GTK follow them, feeds them into the
    /// environment, and realizes whatever that changed in every window.
    pub(crate) fn refresh_host_traits(&mut self) -> Result<(), Error> {
        let traits = super::host_traits::read(&self.portal_traits, &self.followed);
        self.followed.follow(&traits);
        self.styles
            .borrow_mut()
            .set_baseline(rustnative_core::Theme::default().with_host_palette(&traits.palette));
        self.with_application(|application| super::host_traits::apply(application, &traits));
        self.motion = traits.motion;
        self.set_motion_preference(traits.motion);
        let live: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in live {
            // The desktop's theme decides the widgets' padding and fonts, so
            // every node is restyled and measured again.
            if let Some(runtime) = self.windows.get_mut(&window) {
                runtime.renderer.restyle_all();
            }
            self.render(window)?;
        }
        Ok(())
    }

    /// Runs `f` against the application. Narrow by construction: `f` reads
    /// or mutates what it needs and returns.
    pub(crate) fn with_application<R>(&self, f: impl FnOnce(&mut Application) -> R) -> R {
        // SAFETY: `application` is the borrow `run` (or the harness) holds
        // for as long as this registry exists (`backend::Backend::attach`'s
        // contract); the backend runs one work item at a time and `f` never
        // re-enters it (`gtk::context`, points 1–3).
        unsafe { self.application.with(f) }
    }

    /// Runs one work item.
    pub(crate) fn handle(&mut self, work: Work) -> Result<Flow, Error> {
        match work {
            Work::Event(window, event) => self.reported(window, event)?,
            Work::Number(window, node, typed) => self.number_typed(window, node, typed)?,
            Work::Pump(window) => self.pump(window)?,
            Work::Resume(window) => {
                self.with_application(|application| application.resume_fired_for(window));
                self.pump(window)?;
            }
            Work::Resized(window, size) => self.resized(window, size)?,
            Work::PresentationChanged(window) => self.presentation_changed(window)?,
            Work::CloseRequested(window) => self.close_requested(window)?,
            Work::Destroyed(window) => {
                // Usually this backend's own `destroy`, whose window has
                // left the map already. One that GTK destroyed by itself is
                // released here, and leaves the application's set too.
                if self.windows.contains_key(&window) {
                    self.with_application(|application| application.close_window(window));
                    self.destroy(window);
                    self.sync()?;
                }
            }
            Work::Lifecycle(lifecycle) => self.lifecycle_changed(lifecycle)?,
            Work::HostTraitsChanged => self.refresh_host_traits()?,
            Work::PortalChanged => self.ask_portal(),
            Work::Key { window, key, modifiers, pressed } => {
                self.key(window, key, modifiers, pressed)?;
            }
            Work::Composition { window, target, composition } => {
                self.composition(window, target, composition)?;
            }
            Work::Deletion { window, target, characters } => {
                self.deletion(window, target, characters)?;
            }
            Work::FocusChanged(window) => self.focus_changed(window)?,
            Work::LongPress(window) => self.long_press(window)?,
            Work::Announce(window) => {
                if let Some(runtime) = self.windows.get_mut(&window) {
                    runtime.renderer.accessibility.announce(window);
                }
            }
            Work::Frame(window) => self.animation_frame(window)?,
            Work::SurfaceAllocated(window, node) => self.surface_allocated(window, node)?,
            // Every native surface is told its new scale, as the surface
            // hand-off contract requires (`docs/interop/surface-handoff.md`);
            // GTK's own widgets and the canvas redraw at it by themselves.
            Work::ScaleChanged(window) => {
                let nodes = self
                    .windows
                    .get(&window)
                    .map(|runtime| runtime.surfaces.nodes())
                    .unwrap_or_default();
                for node in nodes {
                    self.surface_allocated(window, node)?;
                }
            }
            Work::ListScrolled(window) => {
                if let Some(runtime) = self.windows.get_mut(&window) {
                    runtime.renderer.update_visible_ranges();
                }
                self.report_ranges(window)?;
            }
            Work::ClosePanicked(window) => {
                let refused = self.with_application(|application| {
                    // A window already gone is closed: done.
                    let open = application.window_ids().contains(&window);
                    open && !application.close_window(window)
                });
                if refused {
                    // Still open and not closable (the primary): the close
                    // cannot bound the damage.
                    return Err(Error::ComponentPanicked {
                        message: "the window whose callback panicked could not be closed"
                            .to_owned(),
                    });
                }
                self.sync()?;
            }
            Work::Call(call) => call(self),
        }
        Ok(self.flow())
    }

    /// What the backend does after a piece of work: every path that lets the
    /// application run ends here, so a request to quit is taken whatever
    /// asked for it (a component's `quit`, the inspector). The primary
    /// window is then asked to close as the person would ask it, from the
    /// main loop (`backend::quit_later`).
    pub(crate) fn flow(&self) -> Flow {
        if self.primary_gone || self.windows.is_empty() {
            return Flow::Finished;
        }
        if self.with_application(Application::take_quit_request) {
            super::backend::quit_later();
        }
        super::lifecycle::save_when_due(self);
        Flow::Continue
    }

    /// Tells the whole application its process's life changed: state is
    /// flushed, every window's tree hears it, and state is flushed again
    /// (`Application::lifecycle`); then what the trees changed is realized.
    fn lifecycle_changed(&mut self, lifecycle: rustnative_core::Lifecycle) -> Result<(), Error> {
        super::best_effort(
            self.with_application(|application| application.lifecycle(lifecycle)),
            "flushing state",
            "the last changes may be lost if the process is ended",
        );
        let windows: Vec<WindowId> = self.windows.keys().copied().collect();
        for window in windows {
            self.render(window)?;
            self.after_change(window)?;
        }
        Ok(())
    }

    /// Delivers `event` to `window`'s components and realizes the result.
    pub(crate) fn dispatch(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        let handled =
            self.with_application(|application| application.dispatch_to_window(window, event));
        if handled {
            self.render(window)?;
        }
        self.after_change(window)
    }

    /// Delivers what a widget reports. By then GTK has changed the widget,
    /// and one that is read only shows again what the component says.
    fn reported(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        let target = event.target().filter(|node| self.is_read_only(window, *node));
        self.dispatch(window, event)?;
        if let (Some(node), Some(runtime)) = (target, self.windows.get(&window)) {
            runtime.renderer.show_again(node);
        }
        Ok(())
    }

    fn is_read_only(&self, window: WindowId, node: NodeId) -> bool {
        let node = self.windows.get(&window).and_then(|own| own.renderer.snapshot.get(node));
        node.is_some_and(|node| node.accessibility.is_read_only())
    }

    /// Tells the component a number that is being typed, or is done with, and
    /// has the field show what the component decided once it is.
    fn number_typed(&mut self, window: WindowId, node: NodeId, typed: Typed) -> Result<(), Error> {
        let changed = |value| Event::ValueChanged { target: node, value };
        match typed {
            Typed::Typing(value) => {
                number::while_typing((window, node), || self.dispatch(window, changed(value)))?;
                return Ok(());
            }
            Typed::Refused => {}
            Typed::Done(value, told) => {
                // GTK tells once more what `show_again` writes while it still
                // tells of the change before, though its signals are blocked
                // then: the component's own number is no news to it. Nor is the
                // one it was told while that was typed.
                let own = self.windows.get(&window).and_then(|runtime| runtime.number(node));
                if own != Some(value) && !told {
                    self.dispatch(window, changed(value))?;
                }
            }
        }
        if let Some(runtime) = self.windows.get(&window) {
            runtime.renderer.show_again(node);
        }
        Ok(())
    }

    /// What follows every change the application made.
    pub(crate) fn after_change(&mut self, window: WindowId) -> Result<(), Error> {
        self.apply_input_requests(window);
        self.apply_animation_requests(window);
        self.schedule_deferred(window);
        self.sync()
    }

    fn pump(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get(&window) {
            runtime.wake_pending.store(false, Ordering::Release);
        }
        // An inspector's requests wake the loop as a task does (`PLAN.md`
        // Milestone 44); an answered edit or overlay change is realized like
        // a task's result.
        let inspected = self.windows.get(&window).is_some_and(|runtime| {
            self.with_application(|application| super::inspect::poll(runtime, application))
        });
        if self.with_application(|application| application.pump_tasks_for(window)) || inspected {
            self.render(window)?;
        }
        if self.with_application(|application| application.pump_deferred_for(window)) {
            self.render(window)?;
        }
        self.after_change(window)
    }

    /// Asks for another pump while deferrable work remains (Milestone 54),
    /// through the window's one resume, so it never adds an idle source
    /// beside one already queued for ready tasks (R2).
    fn schedule_deferred(&self, window: WindowId) {
        self.with_application(|application| application.request_deferred_pump_for(window));
    }

    fn resized(&mut self, window: WindowId, size: Size) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        if runtime.size == size {
            return Ok(());
        }
        runtime.size = size;
        let presentation =
            runtime.window.as_ref().map_or(WindowPresentation::Normal, presentation_of);
        runtime.presentation = presentation;
        self.with_application(|application| {
            application.dispatch_to_window(window, Event::WindowResized { window, size });
            // GTK is asked with every size; the component hears a change.
            let shown =
                application.window_state(window).map(rustnative_core::WindowState::presentation);
            if shown != Some(presentation) {
                application.dispatch_to_window(
                    window,
                    Event::WindowStateChanged { window, state: presentation },
                );
            }
        });
        // Either dispatch may have re-rendered; the render lays out at the
        // new size, and an unchanged tree still needs placing again.
        self.render(window)?;
        self.relayout(window)?;
        self.after_change(window)
    }

    /// Tells `window` how it is presented now, if that is news: a window that
    /// is minimized, or comes back at the size it had, is not resized.
    fn presentation_changed(&mut self, window: WindowId) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let state = runtime.window.as_ref().map_or(WindowPresentation::Normal, presentation_of);
        if std::mem::replace(&mut runtime.presentation, state) == state {
            return Ok(());
        }
        self.dispatch(window, Event::WindowStateChanged { window, state })
    }

    fn close_requested(&mut self, window: WindowId) -> Result<(), Error> {
        self.dispatch(window, Event::WindowCloseRequested { window })?;
        if !self.with_application(|application| application.close_answered(window)) {
            return Ok(());
        }
        // The primary window's close is the application's exit; any other
        // window leaves the application's set so `sync` closes it.
        if window == WindowId::PRIMARY {
            self.destroy(window);
        } else {
            self.sync()?;
        }
        Ok(())
    }

    /// Realizes `window`'s current view.
    pub(crate) fn render(&mut self, window: WindowId) -> Result<(), Error> {
        let Some((tree, theme, direction)) = self.with_application(|application| {
            application.view_for(window).map(|tree| {
                (tree, application.theme().clone(), application.layout_direction(window))
            })
        }) else {
            return Ok(());
        };
        let text_scale = self.with_application(|application| {
            application.environment_for(window, &rustnative_core::keys::TEXT_SCALE).get()
        });
        if self.styles.borrow_mut().set_text_scale(text_scale) {
            for runtime in self.windows.values_mut() {
                runtime.renderer.restyle_all();
            }
        }
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        runtime
            .renderer
            .render(&tree, &theme, direction, &runtime.root, runtime.size)
            .map_err(|error| error.or_context(NativeContext::none().with_window(window)))?;
        runtime.follow_focus();
        super::input::pointer::prune(runtime);
        let snapshot = &runtime.renderer.snapshot;
        runtime.input.rendered(window, snapshot);
        runtime.surfaces.retain(|node| snapshot.contains(node));
        runtime.watch_list_scrolling();
        self.report_container_sizes(window)?;
        self.after_animation_change(window);
        self.report_ranges(window)?;
        if let Some(mut runtime) = self.windows.remove(&window) {
            self.with_application(|application| {
                super::inspect::sync_overlay(&mut runtime, application);
            });
            self.windows.insert(window, runtime);
        }
        rustnative_core::perf::realized();
        Ok(())
    }

    /// Reports every virtual list whose visible range changed, rendering
    /// the items each component returns. A render inside this loop queues
    /// its own change rather than nesting a dispatch; the loop picks it up.
    /// Two passes is the normal maximum (a range, then the measurement it
    /// settles at); the cap is a backstop against a component that renders
    /// a different item count than it was asked for.
    fn report_ranges(&mut self, window: WindowId) -> Result<(), Error> {
        const MAX_PASSES: usize = 8;
        if self.reporting_ranges {
            return Ok(());
        }
        self.reporting_ranges = true;
        let mut outcome = Ok(());
        for _ in 0..MAX_PASSES {
            let changes = self
                .windows
                .get_mut(&window)
                .map(|runtime| runtime.renderer.take_range_changes())
                .unwrap_or_default();
            if changes.is_empty() {
                break;
            }
            for (target, range) in changes {
                if let Err(error) =
                    self.dispatch(window, Event::VisibleRangeChanged { target, range })
                {
                    outcome = Err(error);
                    break;
                }
            }
            if outcome.is_err() {
                break;
            }
        }
        self.reporting_ranges = false;
        outcome
    }

    /// Lays `window` out again at its current size.
    pub(crate) fn relayout(&mut self, window: WindowId) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.renderer.relayout(&runtime.root, runtime.size);
        }
        self.report_container_sizes(window)?;
        self.after_animation_change(window);
        Ok(())
    }

    /// Reports the laid-out sizes of nodes a component decides by, and
    /// realizes the arrangement that follows, once.
    fn report_container_sizes(&mut self, window: WindowId) -> Result<(), Error> {
        let watched = self.with_application(|application| application.watched_nodes(window));
        if watched.is_empty() {
            return Ok(());
        }
        let Some(runtime) = self.windows.get(&window) else { return Ok(()) };
        let sizes: Vec<_> = watched
            .into_iter()
            .filter_map(|node| runtime.renderer.layout_size(node).map(|size| (node, size)))
            .collect();
        if self.with_application(|application| application.report_sizes(window, sizes)) {
            let refreshed = self.with_application(|application| {
                application.view_for(window).map(|tree| {
                    (tree, application.theme().clone(), application.layout_direction(window))
                })
            });
            if let (Some((tree, theme, direction)), Some(runtime)) =
                (refreshed, self.windows.get_mut(&window))
            {
                runtime.renderer.render(&tree, &theme, direction, &runtime.root, runtime.size)?;
            }
        }
        Ok(())
    }

    /// Brings the native windows in line with the application's set.
    pub(crate) fn sync(&mut self) -> Result<(), Error> {
        let desired = self.with_application(|application| application.window_ids());
        let closing: Vec<WindowId> =
            self.windows.keys().copied().filter(|id| !desired.contains(id)).collect();
        for id in closing {
            self.destroy(id);
        }
        for id in desired {
            let ended = id == WindowId::PRIMARY && self.primary_gone;
            if !ended && !self.windows.contains_key(&id) {
                self.create_window(id)?;
            }
        }
        self.refresh_menus();
        self.apply_surfaces();
        Ok(())
    }

    /// Tears `id`'s window down and forgets it.
    fn destroy(&mut self, id: WindowId) {
        let Some(mut runtime) = self.windows.remove(&id) else { return };
        self.primary_gone |= id == WindowId::PRIMARY;
        runtime.renderer.release();
        runtime.input.release();
        runtime.animation.release();
        runtime.surfaces.release();
        GTK_WINDOWS.with(|windows| windows.borrow_mut().remove(&id));
        let window = runtime.window.take();
        runtime.menu = None;
        if let Some(window) = window {
            // One that could not be read is the person's: this window's is a
            // default (L3-F17).
            if id == WindowId::PRIMARY && !runtime.placement_unread {
                if let Some(store) = self
                    .with_application(|application| application.services().state_store().cloned())
                {
                    super::lifecycle::save_placement(&window, store.as_ref());
                }
            }
            window.destroy();
        }
        // The parent answers again once no other window is modal to it.
        let Some(parent) = runtime.modal_parent else { return };
        if self.windows.values().any(|other| other.modal_parent == Some(parent)) {
            return;
        }
        if let Some(parent) = self.windows.get_mut(&parent) {
            parent.set_answering(true);
        }
    }

    fn create_window(&mut self, id: WindowId) -> Result<(), Error> {
        let Some((title, size, modal_parent, menu_bar, placement)) =
            self.with_application(|application| {
                application.window_for(id).map(|definition| {
                    (
                        definition.title().to_owned(),
                        definition.size(),
                        application
                            .window_state(id)
                            .and_then(rustnative_core::WindowState::modal_parent),
                        definition.menu().cloned(),
                        // The primary window opens where it was last closed.
                        (id == WindowId::PRIMARY)
                            .then(|| application.services().state_store().cloned())
                            .flatten()
                            .map(|store| super::lifecycle::saved_placement(store.as_ref())),
                    )
                })
            })
        else {
            return Ok(());
        };
        let placement = placement.transpose().map(Option::flatten);
        let placement_unread = placement.is_err();
        let placement = placement.unwrap_or_else(|error| {
            super::best_effort(
                Err::<(), _>(error),
                "reading the window's saved placement",
                "it opens at its default place, and what is saved is kept",
            );
            None
        });
        let root = RnLayout::default();
        root.on_resized(move |width, height| {
            crate::gtk::backend::guarded(
                "root resized",
                Some(id),
                || (),
                || {
                    // GTK is allocating: the tree must not change under it, so the
                    // relayout runs right after, before the frame is painted.
                    let size = Size::new(
                        u32::try_from(width.max(0)).unwrap_or(0),
                        u32::try_from(height.max(0)).unwrap_or(0),
                    );
                    post_later(Work::Resized(id, size));
                },
            );
        });
        let embedded = id == WindowId::PRIMARY && self.embedded;
        let mut menus = None;
        let window = if embedded {
            None
        } else {
            let window = gtk::Window::new();
            window.set_title(Some(&title));
            window.set_default_size(clamp_dimension(size.width), clamp_dimension(size.height));
            if let Some(placement) = placement {
                super::lifecycle::restore_placement(&window, placement);
            }
            if let Some(bar) = &menu_bar {
                // The bar above, the content filling the rest.
                let menu = super::menu::WindowMenu::build(bar, id, &window);
                let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
                content.append(menu.widget());
                root.set_vexpand(true);
                root.set_hexpand(true);
                content.append(&root);
                window.set_child(Some(&content));
                menus.replace(menu);
            } else {
                window.set_child(Some(&root));
            }
            window.connect_scale_factor_notify(crate::gtk::callbacks::callback!(
                "connect_scale_factor_notify",
                None,
                || (),
                move |_| post_later(Work::ScaleChanged(id))
            ));
            // The surface is made as the window is realized, and tells what
            // the desktop does with it.
            window.connect_realize(crate::gtk::callbacks::callback!(
                "window realize",
                None,
                || (),
                move |window| {
                    let Some(surface) = window.surface() else { return };
                    surface.connect_notify_local(
                        Some("state"),
                        crate::gtk::callbacks::callback!(
                            "surface state",
                            None,
                            || (),
                            move |_, _| post_later(Work::PresentationChanged(id))
                        ),
                    );
                }
            ));
            window.connect_close_request(crate::gtk::callbacks::callback!(
                "connect_close_request",
                None,
                || glib::Propagation::Proceed,
                move |_| {
                    post(Work::CloseRequested(id));
                    // The application decides; `sync` closes the window.
                    glib::Propagation::Stop
                }
            ));
            window.connect_destroy(crate::gtk::callbacks::callback!(
                "connect_destroy",
                None,
                || (),
                move |_| post(Work::Destroyed(id))
            ));
            if let Some(parent) = modal_parent.and_then(|parent| self.windows.get_mut(&parent)) {
                if let Some(over) = &parent.window {
                    window.set_transient_for(Some(over));
                    window.set_modal(true);
                    parent.set_answering(false);
                }
            }
            Some(window)
        };
        let wake_pending = Arc::new(AtomicBool::new(false));
        // Input is attached before the first render, so a window is never
        // shown without it.
        let input = match &window {
            Some(window) => super::input::attach(window.upcast_ref(), &root, id),
            // An embedded root hears the input that reaches it in the host.
            None => super::input::attach(root.upcast_ref(), &root, id),
        };
        let runtime = WindowRuntime {
            id,
            window,
            root,
            renderer: Renderer::new(id, Rc::clone(&self.styles)),
            size,
            presentation: WindowPresentation::Normal,
            modal_parent,
            placement_unread,
            wake_pending: Arc::clone(&wake_pending),
            input,
            animation: super::animation::AnimationState::default(),
            surfaces: super::surface::NativeSurfaces::default(),
            menu: menus,
            watched_lists: HashMap::new(),
            overlay: None,
        };
        if let Some(window) = &runtime.window {
            GTK_WINDOWS.with(|windows| windows.borrow_mut().insert(id, window.clone()));
        }
        self.windows.insert(id, runtime);
        self.set_motion_preference(self.motion);
        // A task finishing on another thread wakes this window's loop. A
        // pump that leaves tasks ready goes on at idle priority, below
        // input and redraw (L3-F22): `resume_at_idle`.
        let context = glib::MainContext::default();
        let host = rustnative_core::HostWake::new(
            move || {
                if !wake_pending.swap(true, Ordering::AcqRel) {
                    // Unbound: made on the task's thread. The next backend
                    // to run has at most a window of this id to pump.
                    context.invoke(crate::gtk::callbacks::callback!(
                        @unbound "invoke",
                        None,
                        || (),
                        move || post(Work::Pump(id))
                    ));
                }
            },
            move || resume_at_idle(id),
        );
        self.with_application(|application| {
            if let Some(scheduler) = application.scheduler_for(id) {
                scheduler.set_host(host);
            }
        });
        self.render(id)?;
        if let Some(window) = self.windows.get(&id).and_then(|runtime| runtime.window.clone()) {
            if id == WindowId::PRIMARY {
                super::app::watch_startup(&window);
            }
            // GTK focuses a window's first focusable widget when it is
            // shown; the other backends focus nothing until the first Tab,
            // so the first Tab lands on the first control everywhere
            // (U38 re-review 1, R5). Focus the render asked for stays.
            let requested = gtk::prelude::GtkWindowExt::focus(&window);
            window.present();
            if requested.is_none() {
                gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
            }
        }
        Ok(())
    }

    /// Places a native surface where GTK allocated its host, and tells the
    /// component when its size or scale changed.
    fn surface_allocated(
        &mut self,
        window: WindowId,
        node: rustnative_core::NodeId,
    ) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let (Some(gtk_window), Some(host)) =
            (runtime.window.clone(), runtime.renderer.widget(node).cloned())
        else {
            return Ok(());
        };
        let Some(change) = runtime.surfaces.place(node, &host, &gtk_window) else { return Ok(()) };
        #[allow(clippy::cast_possible_truncation, reason = "a display scale, 1 to 4")]
        let scale_factor = rustnative_core::Scalar::new(change.scale as f32);
        self.dispatch(
            window,
            Event::SurfaceResized {
                target: node,
                surface: change.surface,
                size: change.size,
                scale_factor,
            },
        )
    }

    /// Releases every window (the run is over).
    pub(crate) fn release_all(&mut self) {
        self.lifecycle.release();
        self.tray = None;
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.destroy(id);
        }
        self.styles.borrow().uninstall();
        if let Some(settings) = gtk::Settings::default() {
            for handler in self.settings_handlers.drain(..) {
                settings.disconnect(handler);
            }
        }
        // The settings are the process's, and outlive the run: the next one,
        // or an embedding host, finds them as they were.
        self.followed.undo();
    }
}

/// A window's presentation, read from GTK. One that is minimized is still
/// said to be maximized, which it is again when it comes back.
fn presentation_of(window: &gtk::Window) -> WindowPresentation {
    if window
        .surface()
        .and_downcast::<gtk::gdk::Toplevel>()
        .is_some_and(|toplevel| toplevel.state().contains(gtk::gdk::ToplevelState::MINIMIZED))
    {
        WindowPresentation::Minimized
    } else if window.is_fullscreen() {
        WindowPresentation::Fullscreen
    } else if window.is_maximized() {
        WindowPresentation::Maximized
    } else {
        WindowPresentation::Normal
    }
}

fn clamp_dimension(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// Queues a pump of `window` at idle priority, below input and redraw, so
/// everything already waiting runs first: the window's resume
/// ([`rustnative_core::HostWake`]), which deferred work shares. Called on
/// the main thread, only when no resume of the window is outstanding; the
/// pump reports it run (`Work::Resume`), so one idle source per window is
/// queued at a time (R2). An idle source cannot be refused.
fn resume_at_idle(window: WindowId) -> rustnative_core::Resumed {
    glib::idle_add_local_full(
        glib::Priority::DEFAULT_IDLE,
        crate::gtk::callbacks::callback!(
            "idle_add_local_full",
            None,
            || glib::ControlFlow::Break,
            move || {
                #[cfg(test)]
                IDLE_RESUMES.with(|resumes| resumes.set(resumes.get() + 1));
                post(Work::Resume(window));
                glib::ControlFlow::Break
            }
        ),
    );
    rustnative_core::Resumed::Queued
}

#[cfg(test)]
thread_local! {
    /// Resume sources run on this thread: the test harness takes a run of
    /// iterations that ran nothing else for a busy task's (S8).
    pub(crate) static IDLE_RESUMES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
