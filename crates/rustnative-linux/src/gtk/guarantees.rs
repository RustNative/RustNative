//! The Milestone 41 guarantees on the Linux backend (`docs/guarantees.md`):
//! the shared suites from `rustnative-conformance`, run through the GTK
//! harness.
//!
//! Input enters through the platform's own event path (U38 re-review 1,
//! R4): keys and the pointer are real X events sent with XTest (`xdotool`)
//! on the private X server (`tools/linux-session.sh xvfb`), so they reach
//! the window's key and pointer controllers exactly as a person's do; a
//! resize is the X window's own, a paste is what another X client holds as
//! the CLIPBOARD and a real Ctrl+V, and the system's sleep is a signal from
//! logind's name on the private system bus; the
//! close is GTK's own (`close-request`); Invoke goes through AT-SPI from
//! another connection, as a screen reader performs it
//! (`accessibility_integration.rs`). `click`, `type_text` and `scroll` call
//! the widgets, one step past their controllers. What cannot enter that way
//! stays a declared gap (`rustnative_conformance::gaps`). The composition
//! suites are the exception, and say so: their steps enter where the
//! backend's own input method hands them over, below an installed one
//! (`OWED.md`); in a `GtkEntry` GTK's own input method composes real key
//! presses, from a compose file of the tests' own.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use rustnative_conformance::host::{ConformanceHost, Driver, Means, Offer, Unsupported};
use rustnative_core::{
    AccessibleAction, Application, Command, CommandId, Component, ComponentContext, Composition,
    Control, Event, ImageData, KeyCode, KeyModifiers, LayoutStyle, Lifecycle, MenuBar, MenuItem,
    MotionPreference, Node, NodeId, Rect, Shortcut, Size, SizeMode, Window, WindowId, classes,
};

use super::atspi_reader::{self, Answer, Request};
use super::backend::{Work, post};
use super::callbacks::callback;
use super::lifecycle_integration::{logind, prepare};
use super::testing::{Harness, on_gtk, pump_for, pump_until, wait_frames};
use crate::desktop::fake_bus::FakeService;

/// The GTK harness as a conformance host.
struct LinuxHost;

pub(super) struct LinuxDriver<'a> {
    pub(super) harness: &'a Harness,
    pub(super) logind: Option<&'a FakeService>,
}

impl Driver for LinuxDriver<'_> {
    // With the mouse where there is one of our own to move: the button takes
    // the keyboard, as under a person's, and then says that it was clicked.
    fn click(&mut self, key: &str) {
        if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() == Ok("1") {
            self.click_at(&self.harness.expect(key), [0.5, 0.5]);
        } else {
            self.harness.click(key);
        }
    }

    fn type_text(&mut self, key: &str, text: &str) {
        // One insertion per character at the caret, as keystrokes arrive:
        // GTK's entry inserts it and emits `changed`, as for a keystroke.
        let entry = self.harness.expect_as::<gtk::Entry>(key);
        // Typing goes to the field that has the keyboard.
        entry.grab_focus();
        for character in text.chars() {
            let mut position = entry.position();
            entry.insert_text(&character.to_string(), &mut position);
            entry.set_position(position);
            self.harness.pump();
        }
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        let scrolled = self.harness.expect_as::<gtk::ScrolledWindow>(key);
        let adjustment = scrolled.vadjustment();
        adjustment.set_value(adjustment.value() + f64::from(dy));
        self.harness.pump();
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        // Read back from the widget: an adjustment clamps silently, so the
        // value it holds is what scrolling achieved (L4-F17).
        let value = self.harness.expect_as::<gtk::ScrolledWindow>(key).vadjustment().value();
        #[allow(clippy::cast_possible_truncation, reason = "a scroll offset in pixels, rounded")]
        let offset = value.round() as i32;
        offset
    }

    fn advance(&mut self, duration: Duration) {
        pump_for(duration);
        // A window that was never shown has no frame clock, so its frame is
        // run here as the tick callback runs it, on the real clock.
        self.harness
            .with_registry(|registry| {
                let animates = |runtime: &super::registry::WindowRuntime| {
                    runtime.animation.timeline.is_active()
                };
                if registry.windows.get(&WindowId::PRIMARY).is_some_and(animates) {
                    return registry.animation_frame(WindowId::PRIMARY);
                }
                Ok(())
            })
            .expect("a frame");
        self.harness.pump();
    }

    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        self.harness.with_registry(|registry| {
            registry.set_motion_preference(motion);
            registry.with_application(|application| application.set_motion_preference(motion));
        });
        Ok(())
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        let widget = self.harness.expect(key);
        let parent = widget.parent().ok_or(Unsupported)?;
        let layout =
            parent.downcast::<super::layout_widget::RnLayout>().map_err(|_| Unsupported)?;
        Ok(layout.placement(&widget).ok_or(Unsupported)?.y)
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        let window = self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?;
        // What GTK gave the widget, not what the layout asked for it.
        let bounds = self.harness.expect(key).compute_bounds(&window).ok_or(Unsupported)?;
        #[expect(clippy::cast_possible_truncation, reason = "whole pixels of a small window")]
        let whole = |value: f32| value.round() as i32;
        Ok(Rect::new(
            whole(bounds.x()),
            whole(bounds.y()),
            whole(bounds.width()),
            whole(bounds.height()),
        ))
    }

    fn realized_objects(&self) -> usize {
        self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .map_or(0, |runtime| runtime.renderer.registry.len())
        })
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let chord = chord(key, modifiers)?;
        self.keyboard_to_window();
        xdotool(&["key", &chord]);
        self.settle();
        Ok(())
    }

    // The server's own repeats, 660 ms after the press: a second press of a key
    // that is down it sends to nobody. It repeats until the key is let go, so
    // the window hears no more than three of them.
    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let chord = chord(key, modifiers)?;
        self.keyboard_to_window();
        let presses = Rc::new(Cell::new(0));
        // The one added last hears a key first.
        let counts = gtk::EventControllerKey::new();
        counts.set_propagation_phase(gtk::PropagationPhase::Capture);
        let heard = Rc::clone(&presses);
        counts.connect_key_pressed(callback!(
            "held key counter",
            None,
            || glib::Propagation::Proceed,
            move |controller, _, _, _| {
                let event = controller
                    .current_event()
                    .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok());
                if event.is_some_and(|event| event.is_modifier()) {
                    return glib::Propagation::Proceed;
                }
                heard.set(heard.get() + 1);
                if heard.get() > 4 { glib::Propagation::Stop } else { glib::Propagation::Proceed }
            }
        ));
        let window = self.window();
        window.add_controller(counts.clone());
        xdotool(&["keydown", &chord]);
        pump_until("the key's third repeat", Duration::from_secs(10), || presses.get() >= 4);
        xdotool(&["keyup", &chord]);
        self.settle();
        window.remove_controller(&counts);
        // A control of GTK's that a key presses answers no other for 250 ms.
        if matches!(key, KeyCode::Enter | KeyCode::Space) {
            pump_for(Duration::from_millis(270));
        }
        Ok(())
    }

    fn open_list(&mut self, key: &str) -> Result<(), Unsupported> {
        self.opens_list(key);
        Ok(())
    }

    fn list_is_open(&self, key: &str) -> Result<bool, Unsupported> {
        Ok(self.shows_list(key))
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        let window = self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?;
        // The focus may be a part of a node's widget (an entry's text), so
        // walk up to the first widget that realizes a node.
        let mut widget = gtk::prelude::GtkWindowExt::focus(&window);
        while let Some(current) = widget {
            let key = self.harness.with_registry(|registry| {
                let renderer = &registry.windows.get(&WindowId::PRIMARY)?.renderer;
                renderer
                    .snapshot
                    .nodes()
                    .find(|node| renderer.widget(node.id) == Some(&current))
                    .and_then(|node| node.id.local_key())
            });
            if key.is_some() {
                return Ok(key);
            }
            widget = current.parent();
        }
        Ok(None)
    }

    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        let window = self.window();
        let surface = window.surface().ok_or(Unsupported)?;
        let (width, height) = self
            .harness
            .with_registry(|registry| registry.windows[&WindowId::PRIMARY].root.allocated_size());
        // What the X window has around the content: a title bar, and the
        // shadow, when GTK draws them.
        let dimension = |asked: u32, whole: i32, content: i32| {
            (i32::try_from(asked).unwrap_or(i32::MAX).saturating_add(whole - content)).to_string()
        };
        let (width, height) = (
            dimension(size.width, surface.width(), width),
            dimension(size.height, surface.height(), height),
        );
        xdotool(&["windowsize", &self.xid(), &width, &height]);
        // The content's own size: GTK hears of the window's and lays out a
        // frame or more later.
        let asked = (size.width, size.height);
        pump_until("the window's new size", Duration::from_secs(10), || {
            let (width, height) = self.harness.with_registry(|registry| {
                registry.windows[&WindowId::PRIMARY].root.allocated_size()
            });
            (u32::try_from(width), u32::try_from(height)) == (Ok(asked.0), Ok(asked.1))
        });
        self.settle();
        Ok(())
    }

    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        let logind = self.logind.ok_or(Unsupported)?;
        let soon = Duration::from_secs(10);
        let sleeping = match lifecycle {
            Lifecycle::Suspending => true,
            Lifecycle::Resuming => false,
            _ => return Err(Unsupported),
        };
        // The backend holds logind's lock while it is awake, so the lock
        // says when it has heard the last signal, and handled this one.
        pump_until("the inhibitor lock", soon, || logind.locks_held() == usize::from(sleeping));
        prepare(logind, "PrepareForSleep", sleeping);
        pump_until("the backend to answer", soon, || logind.locks_held() == usize::from(!sleeping));
        self.harness.pump();
        Ok(())
    }

    // Copied by another client, and the keys a person presses.
    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        self.copied_elsewhere(text)?;
        self.caret_in(key);
        xdotool(&["key", "ctrl+v"]);
        self.settle();
        Ok(())
    }

    // GTK's own close: the window emits `close-request`, as for its close
    // button.
    fn request_close(&mut self) -> Result<bool, Unsupported> {
        self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?.close();
        self.harness.pump();
        Ok(self.harness.gtk_window(WindowId::PRIMARY).is_none())
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let (x, y) = self.at(key, 10.0, 10.0);
        self.pointer_to(1.0, 1.0);
        self.pointer_to(x, y);
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let (x, y) = self.at(key, 10.0, 10.0);
        self.pointer_to(x, y);
        xdotool(&["mousedown", "1"]);
        self.settle();
        self.pointer_to(x + f64::from(dx), y + f64::from(dy));
        xdotool(&["mouseup", "1"]);
        self.settle();
        Ok(())
    }

    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        let composed = self.composed(key, preedit, commit);
        assert!(composed.iter().any(|shown| shown == preedit), "the field composed: {composed:?}");
        Ok(())
    }

    // What the backend's own input method says enters here, named by the node
    // it is for (`input::input_method`).
    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        let target = Some(NodeId::from_key(key));
        post(Work::Composition { window: WindowId::PRIMARY, target, composition: step });
        self.harness.pump();
        Ok(())
    }

    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        if !matches!(action, AccessibleAction::Invoke) {
            return Err(Unsupported);
        }
        let window = self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?;
        let title = window.title().map(|title| title.to_string()).unwrap_or_default();
        // A button's accessible name is its label; GTK names its action "Click".
        let name = self.harness.expect_as::<gtk::Button>(key).label().map_or_else(
            || panic!("`{key}` has no label to find it by"),
            |label| label.to_string(),
        );
        let tree = atspi_reader::window(&title);
        let target = tree.named(&name).unwrap_or_else(|| panic!("no accessible `{name}`"));
        let Answer::Actions(actions) = atspi_reader::ask(Request::Actions {
            bus: target.bus.clone(),
            path: target.path.clone(),
        }) else {
            unreachable!("an actions request answers actions")
        };
        let index = actions
            .iter()
            .position(|action| {
                action.eq_ignore_ascii_case("click") || action.eq_ignore_ascii_case("activate")
            })
            .unwrap_or_else(|| panic!("`{key}` offers no click or activate action: {actions:?}"));
        let Answer::Done(done) = atspi_reader::ask(Request::DoAction {
            bus: target.bus.clone(),
            path: target.path.clone(),
            index: i32::try_from(index).unwrap_or(0),
        }) else {
            unreachable!("an action request answers whether it ran")
        };
        assert!(done, "the action on `{key}` ran");
        // GtkButton's activate shows the press for 250 ms (ACTIVATE_TIMEOUT)
        // before it emits `clicked`, so wait past that before reading.
        pump_for(Duration::from_millis(500));
        self.harness.pump();
        Ok(())
    }

    // At the widget itself, which emits its signals and takes insertions
    // while it is insensitive or hidden. A key is the keyboard's: it goes to
    // the widget if GTK gives it the focus, and otherwise to no widget.
    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let Some(widget) = self.harness.widget(WindowId::PRIMARY, key) else { return Ok(()) };
        match input {
            Offer::Click => self.harness.click(key),
            Offer::Key(character) => {
                self.keyboard_to_window();
                if !widget.grab_focus() {
                    gtk::prelude::GtkWindowExt::set_focus(&self.window(), gtk::Widget::NONE);
                }
                xdotool(&["key", &character.to_string()]);
                self.settle();
            }
            Offer::Text(character) => {
                let entry = self.harness.expect_as::<gtk::Entry>(key);
                let mut position = entry.position();
                entry.insert_text(&character.to_string(), &mut position);
                self.harness.pump();
            }
            Offer::Invoke => {
                let title = self.window().title().map(|title| title.to_string());
                let tree = atspi_reader::window(&title.unwrap_or_default());
                let name = self.harness.expect_as::<gtk::Button>(key).label();
                // A hidden widget is not in the tree.
                let Some(target) = tree.named(&name.unwrap_or_default()) else { return Ok(()) };
                let (bus, path) = (target.bus.clone(), target.path.clone());
                // The one action of a button; whether GTK ran it is its answer.
                drop(atspi_reader::ask(Request::DoAction { bus, path, index: 0 }));
                // See `accessibility_action`.
                pump_for(Duration::from_millis(500));
                self.harness.pump();
            }
        }
        Ok(())
    }

    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        let node = self.node(key);
        let editable = matches!(node.control, None | Some(Control::MultilineText { .. }));
        match means {
            Means::Keyboard => self.by_keys(key),
            Means::Pointer => self.by_pointer(key),
            Means::Assistive => self.by_a_client(key),
            Means::Paste if editable => self.paste(key, "c"),
            Means::InputMethod if editable => {
                let composed = self.composed(key, "k", "c");
                // Otherwise it was typed, by keys like any other.
                assert!(
                    composed.iter().any(|shown| shown == "k") || node.accessibility.is_read_only(),
                    "`{key}` composed: {composed:?}"
                );
                Ok(())
            }
            Means::Paste | Means::InputMethod => Err(Unsupported),
        }
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        Ok(self.shows(key))
    }

    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        self.copies(key)
    }

    fn told_read_only(&self, key: &str) -> Result<bool, Unsupported> {
        Ok(self.is_told_read_only(key))
    }
}

impl LinuxDriver<'_> {
    /// Has another X client, a second connection to the server, copy `text`,
    /// so that what is on the clipboard crosses it as between two programs.
    pub(super) fn copied_elsewhere(&self, text: &str) -> Result<gtk::gdk::Display, Unsupported> {
        thread_local! {
            static OTHER: Option<gtk::gdk::Display> = gtk::gdk::Display::open(None);
        }
        let other = OTHER.with(Clone::clone).ok_or(Unsupported)?;
        other.clipboard().set_text(text);
        let clipboard = self.window().clipboard();
        pump_until("the other client's copy", Duration::from_secs(5), || {
            !clipboard.is_local()
                && clipboard.formats().contain_mime_type("text/plain;charset=utf-8")
        });
        self.settle();
        Ok(other)
    }

    pub(super) fn window(&self) -> gtk::Window {
        self.harness.gtk_window(WindowId::PRIMARY).expect("the primary window")
    }

    /// The window's X window id.
    fn xid(&self) -> String {
        let surface = self.window().surface().and_downcast::<gdk4_x11::X11Surface>();
        surface.expect("an X11 surface (the private X server)").xid().to_string()
    }

    /// A point `dx`, `dy` inside `key`'s widget, in the X window's
    /// coordinates (past any client-side decoration).
    fn at(&self, key: &str, dx: f32, dy: f32) -> (f64, f64) {
        let window = self.window();
        let point = self
            .harness
            .expect(key)
            .compute_point(&window, &gtk::graphene::Point::new(dx, dy))
            .unwrap_or_else(|| panic!("`{key}` is in the window's tree"));
        let (left, top) = window.surface_transform();
        (f64::from(point.x()) + left, f64::from(point.y()) + top)
    }

    /// Moves the real pointer to (`x`, `y`) in the window.
    fn pointer_to(&self, x: f64, y: f64) {
        #[allow(clippy::cast_possible_truncation, reason = "a pixel inside the window")]
        let (x, y) = (x.round() as i32, y.round() as i32);
        xdotool(&["mousemove", "--window", &self.xid(), &x.to_string(), &y.to_string()]);
        self.settle();
    }

    /// With no window manager, X keyboard focus follows the pointer: put it
    /// over the window (on its edge, clear of the controls).
    pub(super) fn keyboard_to_window(&self) {
        self.window().present();
        self.pointer_to(1.0, 1.0);
    }

    /// Lets what `xdotool` sent arrive and the backend handle it. No time is
    /// waited for: `xdotool` ends once the server has taken its input, so
    /// this connection's next answer comes after every event of it; what GTK
    /// leaves to a frame (a size, a pointer's crossing) has had two.
    pub(super) fn settle(&self) {
        let window = self.window();
        gtk::prelude::WidgetExt::display(&window).sync();
        self.harness.pump();
        wait_frames(&window, 2);
        self.harness.pump();
    }
}

/// `key` with `modifiers`, as `xdotool` names it.
fn chord(key: KeyCode, modifiers: KeyModifiers) -> Result<String, Unsupported> {
    let name = match key {
        KeyCode::Tab => "Tab".to_owned(),
        KeyCode::Space => "space".to_owned(),
        KeyCode::Function(number) => format!("F{number}"),
        KeyCode::Enter => "Return".to_owned(),
        KeyCode::Escape => "Escape".to_owned(),
        KeyCode::ArrowDown => "Down".to_owned(),
        KeyCode::ArrowUp => "Up".to_owned(),
        KeyCode::ArrowLeft => "Left".to_owned(),
        KeyCode::ArrowRight => "Right".to_owned(),
        KeyCode::Character(character) => character.to_ascii_lowercase().to_string(),
        _ => return Err(Unsupported),
    };
    let mut chord = String::new();
    for (held, prefix) in [
        (modifiers.ctrl, "ctrl+"),
        (modifiers.shift, "shift+"),
        (modifiers.alt, "alt+"),
        (modifiers.meta, "super+"),
    ] {
        if held {
            chord.push_str(prefix);
        }
    }
    chord.push_str(&name);
    Ok(chord)
}

/// Runs `xdotool` with `args` (XTest input on the private X server).
pub(super) fn xdotool(args: &[&str]) {
    let status = std::process::Command::new("xdotool").args(args).status();
    assert!(
        status.is_ok_and(|status| status.success()),
        "xdotool {args:?} (tools/linux-session.sh installs it)"
    );
}

impl ConformanceHost for LinuxHost {
    fn name(&self) -> &'static str {
        "linux"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let logind = logind();
        let mut application = Application::new(root(), window);
        // SAFETY: `application` is declared before the harness and outlives
        // it.
        let harness = unsafe { Harness::attach(&mut application) };
        script(&mut LinuxDriver { harness: &harness, logind: logind.as_ref() });
    }
}

#[test]
fn the_shared_guarantee_suites_hold_on_linux() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip(
            "the drivers send real input through XTest, on a private X server \
             (tools/linux-session.sh xvfb)",
        );
        return;
    }
    on_gtk(|| rustnative_conformance::suites::all(&mut LinuxHost));
}

/// A field, and a command with the shortcut Escape.
struct Escapes(Rc<RefCell<Vec<String>>>);

impl Component for Escapes {
    type Props = Rc<RefCell<Vec<String>>>;
    type Message = ();
    fn new(heard: Self::Props) -> Self {
        Self(heard)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, heard: Self::Props) {
        self.0 = heard;
    }
    fn view(&self) -> Node {
        Node::column("root", [Node::text_input("field", "")])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { .. } => self.0.borrow_mut().push("command".to_owned()),
            Event::KeyDown { key, .. } => self.0.borrow_mut().push(format!("{key:?}")),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let escape = Shortcut::new(KeyCode::Escape, KeyModifiers::default());
        context.command(Command::new(CommandId::new("test.close"), "Close").shortcut(escape));
        self.view()
    }
}

// The window saw a key before the input method did, so Escape closed the dialog
// a word was being composed in, and the word stayed.
#[test]
fn escape_ends_what_is_composed_before_it_runs_a_command() {
    if std::env::var("RUSTNATIVE_PRIVATE_X").as_deref() != Ok("1") {
        crate::skip::skip("the keys are sent through XTest, on a private X server");
        return;
    }
    on_gtk(|| {
        let heard = Rc::new(RefCell::new(Vec::new()));
        let window = Window::new("Escapes", Size::new(320, 240));
        let mut application = Application::new(Escapes::new(Rc::clone(&heard)), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let mut driver = LinuxDriver { harness: &harness, logind: None };
        let composed = driver.composes("field", "nihon", "日本");
        assert!(composed.iter().any(|shown| shown == "nihon"), "it composes: {composed:?}");
        heard.borrow_mut().clear();
        let mut escape = || {
            driver.press(KeyCode::Escape, KeyModifiers::default()).expect("Escape");
            heard.take()
        };
        assert_eq!(escape(), [""; 0], "the input method's");
        assert_eq!(escape(), ["command"], "nothing is composed any more");
    });
}

/// A styled subtree, with a picture and a native surface, that a button
/// shows and hides.
struct Churn {
    showing: bool,
    image: ImageData,
}

impl Component for Churn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        let image = ImageData::rgba(2, 2, vec![128_u8; 16], false).expect("four pixels");
        Self { showing: false, image }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("toggle", "Toggle")];
        if self.showing {
            children.push(
                Node::column(
                    "panel",
                    (0..10)
                        .flat_map(|index| {
                            [
                                Node::label(format!("label-{index}"), format!("Item {index}"))
                                    .with_class(classes!(
                                        "font-bold text-sm bg-sky-100 text-sky-900"
                                    )),
                                Node::button(format!("button-{index}"), "Go"),
                                Node::text_input(format!("field-{index}"), "text"),
                                Node::text_input(format!("secret-{index}"), "text").masked(true),
                            ]
                        })
                        .chain([
                            Node::control("picture", Control::Image { image: self.image.clone() }),
                            Node::control("busy", Control::Progress { percent: None }),
                            Node::native_surface(
                                "scene",
                                LayoutStyle::new()
                                    .width(SizeMode::Fixed(40))
                                    .height(SizeMode::Fixed(20)),
                            ),
                        ]),
                )
                .with_class(classes!("bg-white border-sky-300 rounded-lg")),
            );
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("toggle")) {
            self.showing = !self.showing;
        }
    }
}

const COUNTING: &str = "RUSTNATIVE_GTK_COUNTING";

/// This process's open descriptors, and the live instances of the types the
/// subtree is made of (0 for each on a GLib built without its counters).
fn host_resources() -> Vec<i32> {
    use gtk::glib::translate::IntoGlib as _;
    let descriptors = std::fs::read_dir("/proc/self/fd").expect("/proc").count();
    let mut counts = vec![i32::try_from(descriptors).unwrap_or(i32::MAX)];
    for name in [
        "RnLayout",
        "RnList",
        "GtkLabel",
        "GtkButton",
        "GtkEntry",
        "GtkPasswordEntry",
        "GtkText",
        "GtkEntryBuffer",
        "RnSecretBuffer",
        "GtkPicture",
        "GtkProgressBar",
        "GtkWindow",
        "GtkPopoverMenuBar",
        "GdkMemoryTexture",
        "GtkCssProvider",
    ] {
        counts.push(gtk::glib::Type::from_name(name).map_or(0, |kind| {
            // SAFETY: a registered type; the call only reads its counter.
            unsafe { gtk::glib::gobject_ffi::g_type_get_instance_count(kind.into_glib()) }
        }));
    }
    counts
}

/// Runs in a process of its own ([`COUNTING`]): descriptors are the
/// process's, and the other tests open some.
#[test]
fn child_counts_what_mounting_leaves() {
    if std::env::var_os(COUNTING).is_none() {
        return;
    }
    on_gtk(|| {
        let mut application =
            Application::new(Churn::new(()), Window::new("Churn", Size::new(320, 640)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let mut shown = Vec::new();
        let mut cycles = |count| {
            for _ in 0..count {
                harness.click("toggle");
                let mut widgets = vec![harness.expect("panel")];
                while let Some(widget) = widgets.pop() {
                    shown.push(widget.downgrade());
                    let next = std::iter::successors(widget.first_child(), WidgetExt::next_sibling);
                    widgets.extend(next);
                }
                harness.click("toggle");
                // A window of its own, with a menu bar.
                let second = harness.with_registry(|registry| {
                    let menu = MenuBar::new([MenuItem::submenu(
                        "file",
                        "File",
                        [MenuItem::action("open", "Open")],
                    )]);
                    let window = Window::new("Second", Size::new(120, 80)).with_menu(menu);
                    let id = registry.with_application(|application| {
                        application.open_window(Churn::new(()), window, None)
                    });
                    registry.sync().expect("opened");
                    shown.push(
                        registry.windows[&id].root.clone().upcast::<gtk::Widget>().downgrade(),
                    );
                    id
                });
                harness.pump();
                super::backend::post(super::backend::Work::CloseRequested(second));
                harness.pump();
            }
            pump_for(Duration::from_millis(200));
            harness.pump();
            host_resources()
        };
        // What GTK makes at first use, and what is kept by design, is made
        // by now.
        let before = cycles(10);
        let after = cycles(100);
        let alive = shown.iter().filter(|widget| widget.upgrade().is_some()).count();
        assert!(shown.len() > 110 * 30, "the walk saw the subtree: {}", shown.len());
        assert_eq!(alive, 0, "of {} widgets", shown.len());
        assert!(
            after.iter().zip(&before).all(|(after, before)| after <= before),
            "descriptors and instances: {before:?} before, {after:?} after 100 cycles"
        );
    });
}

// Plan 6.3, and U43 review T4: windows, menus, pictures and native surfaces
// too. An application that starts and ends is the other tests' every case.
#[test]
fn widgets_objects_and_descriptors_return_to_baseline() {
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args(["gtk::guarantees::child_counts_what_mounting_leaves", "--exact"])
        .env(COUNTING, "1")
        // Read once, as GObject starts.
        .env("GOBJECT_DEBUG", "instance-count");
    let output = super::testing::alone_on_the_display(child);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success() && said.contains("1 passed"), "{said}");
}
