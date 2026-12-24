//! The Milestone 41 guarantees on the Linux backend (`docs/guarantees.md`):
//! the shared suites from `rustnative-conformance`, run through the GTK
//! harness.
//!
//! Input enters where GDK's own events enter the backend, as in
//! `input_integration.rs`: keys through the shortcut entry point and then
//! to the focused node, Tab through GTK's own focus traversal (what its Tab
//! binding calls), pointer samples through the window's pointer route, and
//! Invoke through AT-SPI from another connection, as a screen reader
//! performs it (`accessibility_integration.rs`).

use std::time::Duration;

use gtk::prelude::*;
use rustnative_conformance::host::{ConformanceHost, Driver, Unsupported};
use rustnative_core::{
    AccessibleAction, Application, Component, KeyCode, KeyModifiers, Lifecycle, PointerButton,
    PointerButtons, PointerKind, PointerPhase, Window, WindowId,
};

use super::atspi_reader::{self, Answer, Request};
use super::backend::{Work, answer, post};
use super::input::pointer::{MOUSE, Raw};
use super::testing::{Harness, on_gtk, pump_for};

/// The GTK harness as a conformance host.
struct LinuxHost;

struct LinuxDriver<'a> {
    harness: &'a Harness,
    /// Whether the window has been presented for keyboard traversal yet.
    presented: bool,
}

impl Driver for LinuxDriver<'_> {
    fn click(&mut self, key: &str) {
        self.harness.click(key);
    }

    fn type_text(&mut self, key: &str, text: &str) {
        // One insertion per character at the caret, as keystrokes arrive:
        // GTK's entry inserts it and emits `changed`, as for a keystroke.
        let entry = self.harness.expect_as::<gtk::Entry>(key);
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
        self.harness.pump();
    }

    fn realized_objects(&self) -> usize {
        self.harness.with_registry(|registry| {
            registry
                .windows
                .get(&WindowId::PRIMARY)
                .map_or(0, |runtime| runtime.renderer.registry.len())
        })
    }

    // U38 fix round 1 (review H1): the drivers below reuse the input and
    // accessibility tests' entry points.

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let window = self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?;
        if key == KeyCode::Tab {
            if !self.presented {
                // GTK gives a presented window an initial focus (its first
                // focusable widget); the suites start from no focus, as the
                // other hosts do, so the first Tab lands on the first control.
                window.present();
                self.harness.pump();
                gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
                self.presented = true;
            }
            let direction = if modifiers.shift {
                gtk::DirectionType::TabBackward
            } else {
                gtk::DirectionType::TabForward
            };
            window.child_focus(direction);
            self.harness.pump();
            return Ok(());
        }
        // GDK reports a letter with Ctrl held as its upper-case key.
        let key = match key {
            KeyCode::Character(character) => KeyCode::Character(character.to_ascii_uppercase()),
            other => other,
        };
        let taken = answer(WindowId::PRIMARY, |registry| {
            registry.shortcut(WindowId::PRIMARY, key, modifiers)
        });
        if taken != Some(true) {
            post(Work::Key { window: WindowId::PRIMARY, key, modifiers, pressed: true });
        }
        self.harness.pump();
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

    // logind's `PrepareForSleep` enters the backend through
    // `lifecycle::report`, which this calls as the signal handler does.
    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        if !matches!(lifecycle, Lifecycle::Suspending | Lifecycle::Resuming) {
            return Err(Unsupported);
        }
        super::lifecycle::report(lifecycle);
        self.harness.pump();
        Ok(())
    }

    // GTK's own close: the window emits `close-request`, as for its close
    // button.
    fn request_close(&mut self) -> Result<(), Unsupported> {
        self.harness.gtk_window(WindowId::PRIMARY).ok_or(Unsupported)?.close();
        self.harness.pump();
        Ok(())
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let (x, y) = self.origin(key);
        self.route(sample(PointerPhase::Move, x + 10.0, y + 10.0, None, PointerButtons::none()));
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let (x, y) = self.origin(key);
        let (to_x, to_y) = (x + 10.0 + f64::from(dx), y + 10.0 + f64::from(dy));
        let primary = PointerButtons::none().with(PointerButton::Primary);
        self.route(sample(PointerPhase::Move, x + 10.0, y + 10.0, None, PointerButtons::none()));
        self.route(sample(
            PointerPhase::Down,
            x + 10.0,
            y + 10.0,
            Some(PointerButton::Primary),
            primary,
        ));
        self.route(sample(PointerPhase::Move, to_x, to_y, None, primary));
        self.route(sample(
            PointerPhase::Up,
            to_x,
            to_y,
            Some(PointerButton::Primary),
            PointerButtons::none(),
        ));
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
    /// Where `key`'s widget starts, in the window root's coordinates.
    fn origin(&self, key: &str) -> (f64, f64) {
        let widget = self.harness.expect(key);
        let root = self
            .harness
            .with_registry(|registry| registry.windows[&WindowId::PRIMARY].root.clone());
        let point = widget
            .compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0))
            .unwrap_or_else(|| panic!("`{key}` is in the window's tree"));
        (f64::from(point.x()), f64::from(point.y()))
    }

    fn route(&self, raw: Raw) {
        answer(WindowId::PRIMARY, |registry| registry.pointer(WindowId::PRIMARY, raw));
        self.harness.pump();
    }
}

fn sample(
    phase: PointerPhase,
    x: f64,
    y: f64,
    button: Option<PointerButton>,
    buttons: PointerButtons,
) -> Raw {
    Raw::Sample {
        phase,
        pointer: MOUSE,
        sequence: None,
        kind: PointerKind::Mouse,
        x,
        y,
        button,
        buttons,
        modifiers: KeyModifiers::default(),
        pressure: None,
        tilt: None,
        rotation: None,
    }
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
        script(&mut LinuxDriver { harness: &harness, presented: false });
    }
}

#[test]
fn the_shared_guarantee_suites_hold_on_linux() {
    on_gtk(|| rustnative_conformance::suites::all(&mut LinuxHost));
}
