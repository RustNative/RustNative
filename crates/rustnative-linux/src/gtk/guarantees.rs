//! The Milestone 41 guarantees on the Linux backend (`docs/guarantees.md`):
//! the shared suites from `rustnative-conformance`, run through the GTK
//! harness.
//!
//! Input enters through the platform's own event path (U38 re-review 1,
//! R4): keys and the pointer are real X events sent with XTest (`xdotool`)
//! on the private X server (`tools/linux-session.sh xvfb`), so they reach
//! the window's key and pointer controllers exactly as a person's do; the
//! close is GTK's own (`close-request`); Invoke goes through AT-SPI from
//! another connection, as a screen reader performs it
//! (`accessibility_integration.rs`). What cannot enter that way stays a
//! declared gap (`rustnative_conformance::gaps`). The composition suites are
//! the exception, and say so: their steps enter where the backend's own
//! input method hands them over, below an installed one (`OWED.md`).

use std::time::Duration;

use gtk::prelude::*;
use rustnative_conformance::host::{ConformanceHost, Driver, Unsupported};
use rustnative_core::{
    AccessibleAction, Application, Component, Composition, KeyCode, KeyModifiers, MotionPreference,
    NodeId, Window, WindowId,
};

use super::atspi_reader::{self, Answer, Request};
use super::backend::{Work, post};
use super::testing::{Harness, on_gtk, pump_for};

/// The GTK harness as a conformance host.
struct LinuxHost;

struct LinuxDriver<'a> {
    harness: &'a Harness,
}

impl Driver for LinuxDriver<'_> {
    fn click(&mut self, key: &str) {
        self.harness.click(key);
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

    fn realized_objects(&self) -> usize {
        self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .map_or(0, |runtime| runtime.renderer.registry.len())
        })
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let name = match key {
            KeyCode::Tab => "Tab".to_owned(),
            KeyCode::Enter => "Return".to_owned(),
            KeyCode::Escape => "Escape".to_owned(),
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
        self.keyboard_to_window();
        xdotool(&["key", &chord]);
        self.settle();
        Ok(())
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

    // GTK's own close: the window emits `close-request`, as for its close
    // button.
    fn request_close(&mut self) -> Result<(), Unsupported> {
        self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?.close();
        self.harness.pump();
        Ok(())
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
}

impl LinuxDriver<'_> {
    fn window(&self) -> gtk::Window {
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
    fn keyboard_to_window(&self) {
        self.window().present();
        self.pointer_to(1.0, 1.0);
    }

    /// Lets the X server deliver what was sent and the backend handle it.
    fn settle(&self) {
        pump_for(Duration::from_millis(100));
        self.harness.pump();
    }
}

/// Runs `xdotool` with `args` (XTest input on the private X server).
fn xdotool(args: &[&str]) {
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
        let mut application = Application::new(root(), window);
        // SAFETY: `application` is declared before the harness and outlives
        // it.
        let harness = unsafe { Harness::attach(&mut application) };
        script(&mut LinuxDriver { harness: &harness });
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
