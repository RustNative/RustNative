//! The seam the guarantee suites run through (`PLAN.md` Milestone 41): one
//! suite, every backend. A backend implements [`ConformanceHost`] — the
//! headless backend here ([`HeadlessHost`]), Windows in its own test module
//! over its native harness — and each suite in [`crate::suites`] runs
//! unchanged on each.
//!
//! The driver covers every input category of the backend checklist (L4-F8):
//! pointer clicks, typing, scrolling, keys and shortcuts, focus, resizing,
//! lifecycle, closing, hovering, dragging, composition, pasting, the motion
//! preference, assistive-technology actions, and input offered to a node
//! that takes none. A category a backend's driver cannot reach
//! answers [`Unsupported`]; the suite that needs it then fails unless the
//! gap is declared in [`crate::gaps`] (and so in
//! `docs/conformance/divergences.md`), and fails again once the gap closes
//! while it is still declared.
//!
//! # What no driver changes: the text scale and the display's scale
//!
//! There is no driver method for either, by decision (L4-F8). A suite could
//! only ask that "it grew": how a font grows is the platform's own, a
//! display's scale is imposed another way on each (a thread's DPI, a
//! variable read as the toolkit starts, a view's density), and a terminal
//! has neither. Each backend has a test of its own instead, which knows by
//! how much:
//!
//! | Backend | Text scale | Display scale |
//! |---|---|---|
//! | headless | `tests/layout_conformance.rs` (1.0, 1.5, 2.0) | lays out in logical pixels only |
//! | Windows | `the_text_scale_scales_every_font_and_the_layout_follows` | `layout_is_logical_and_controls_are_scaled_at_every_scale_windows_offers` |
//! | GTK | `a_declared_font_grows_with_the_text_scale_and_the_layout_follows` | `layout_is_logical_and_surfaces_are_scaled_on_a_display_of_twice_the_scale` |
//! | Android | `font_scale_reaches_the_environment_and_remeasures` | `elements_keep_their_place_when_the_density_changes` |
//! | terminal | none: the emulator's own font, which it does not tell | none: a cell is the unit, and a larger font is a resize |

use std::time::Duration;

use rustnative_core::{
    AccessibleAction, Component, Composition, Event, KeyCode, KeyModifiers, Lifecycle,
    MotionPreference, NodeId, Point, PointerEvent, PointerKind, Rect, Size, Window,
};
use rustnative_headless::{HeadlessApp, Query};

/// A driver cannot perform this kind of input on its host yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported;

/// One input for [`Driver::offer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// A click.
    Click,
    /// A character's key, pressed and released.
    Key(char),
    /// A character typed into a field.
    Text(char),
    /// Assistive technology's Invoke.
    Invoke,
}

/// What a suite does to a running application, the way a person would, and
/// what it reads back from the host's own objects to see that each action
/// took effect (L4-F17: an oracle that checks that something did *not*
/// happen also checks that the action did happen).
pub trait Driver {
    /// Clicks the control whose key is `key`.
    fn click(&mut self, key: &str);
    /// Types `text` into the field whose key is `key`, one keystroke at a
    /// time.
    fn type_text(&mut self, key: &str, text: &str);
    /// Scrolls the container whose key is `key` by `dy` pixels.
    fn scroll(&mut self, key: &str, dy: i32);
    /// How far the container whose key is `key` is scrolled down, read back
    /// from the host's own objects, in the host's own units (the suites
    /// compare it only with itself).
    fn scroll_offset(&self, key: &str) -> i32;
    /// Lets `duration` pass, running whatever comes due.
    fn advance(&mut self, duration: Duration);
    /// How many native objects the backend has realized for the
    /// application's primary window right now.
    fn realized_objects(&self) -> usize;

    /// Presses and releases `key` with `modifiers`, delivered to whatever
    /// has focus, as a keyboard would.
    ///
    /// # Errors
    ///
    /// The driver cannot press this key on its host.
    fn press(&mut self, _key: KeyCode, _modifiers: KeyModifiers) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// The key of the node that has keyboard focus, read from the host.
    ///
    /// # Errors
    ///
    /// The driver cannot read focus on its host.
    fn focused(&self) -> Result<Option<String>, Unsupported> {
        Err(Unsupported)
    }
    /// Resizes the primary window's content area to `size` (logical
    /// pixels), as the person dragging its edge would.
    ///
    /// # Errors
    ///
    /// The driver cannot resize the window on its host.
    fn resize(&mut self, _size: Size) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Delivers `lifecycle` as the host's own lifecycle notification.
    ///
    /// # Errors
    ///
    /// The driver cannot raise lifecycle transitions on its host.
    fn lifecycle(&mut self, _lifecycle: Lifecycle) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Asks the primary window to close, as its close button does, and
    /// answers whether it closed, read from the host: a component may keep
    /// its window open ([`rustnative_core::WindowRequests::keep_open`]).
    ///
    /// # Errors
    ///
    /// The driver cannot ask the window to close on its host.
    fn request_close(&mut self) -> Result<bool, Unsupported> {
        Err(Unsupported)
    }
    /// Moves a mouse pointer onto the node whose key is `key`.
    ///
    /// # Errors
    ///
    /// The driver cannot hover on its host.
    fn hover(&mut self, _key: &str) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Presses a mouse button at the centre of the node whose key is `key`,
    /// moves it by (`dx`, `dy`), and releases it.
    ///
    /// # Errors
    ///
    /// The driver cannot drag on its host.
    fn drag(&mut self, _key: &str, _dx: i32, _dy: i32) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Composes `preedit` with an input method in the field whose key is
    /// `key`, then commits `commit`.
    ///
    /// # Errors
    ///
    /// The driver cannot drive an input method on its host.
    fn compose(&mut self, _key: &str, _preedit: &str, _commit: &str) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// The input method attached to the focusable node whose key is `key`
    /// says `step`, as the platform's own does while the node has focus, or
    /// late, after focus has left it. (Unlike [`Self::compose`], which
    /// drives a native text field.)
    ///
    /// # Errors
    ///
    /// The driver cannot drive an input method on its host.
    fn input_method(&mut self, _key: &str, _step: Composition) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Pastes `text` from the clipboard into the field whose key is `key`,
    /// at the end of what it holds.
    ///
    /// # Errors
    ///
    /// The driver cannot paste on its host.
    fn paste(&mut self, _key: &str, _text: &str) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Sets the person's motion preference, as the host's own setting
    /// changing does, whatever the machine running the test is set to.
    ///
    /// # Errors
    ///
    /// The host does not move what the animation suites watch.
    fn set_motion(&mut self, _motion: MotionPreference) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// How far down the node whose key is `key` is drawn right now, read
    /// from the host's own objects, in the host's own units (the suites
    /// compare it only with itself).
    ///
    /// # Errors
    ///
    /// The driver cannot read where a node is drawn on its host.
    fn top(&self, _key: &str) -> Result<i32, Unsupported> {
        Err(Unsupported)
    }
    /// Where the node whose key is `key` lies in its window, read from the
    /// host's own object, in the host's own units and from an origin of its
    /// own choice (the suites compare nodes of one window with each other).
    ///
    /// # Errors
    ///
    /// The driver cannot read where a node lies on its host.
    fn frame(&self, _key: &str) -> Result<Rect, Unsupported> {
        Err(Unsupported)
    }
    /// Performs `action` on the node whose key is `key`, as assistive
    /// technology does.
    ///
    /// # Errors
    ///
    /// The driver cannot perform accessibility actions on its host.
    fn accessibility_action(
        &mut self,
        _key: &str,
        _action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
    /// Offers `input` to the node whose key is `key`, whether or not the host
    /// lets a person at it: a disabled node, a hidden one. It goes in at the
    /// lowest point the driver reaches (a message to the control itself, a
    /// signal of its widget), past what the host would check first, so that
    /// what the backend and core make of it is seen. A key or a character is
    /// for the node alone: if the host refuses it the focus, no other field
    /// may be typed into. Where the host has nothing to offer it to (no
    /// object, no place on the screen) there is nothing to do, and the
    /// answer is `Ok`.
    ///
    /// # Errors
    ///
    /// The driver cannot offer this input on its host, to any node.
    fn offer(&mut self, _key: &str, _input: Offer) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}

/// A backend the suites can run on.
pub trait ConformanceHost {
    /// Its name, for failure messages and for its rows in [`crate::gaps`].
    fn name(&self) -> &'static str;

    /// Launches `root` in `window`, runs `script` against it, and tears it
    /// down.
    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static;
}

/// The headless reference backend (Milestone 45) as a conformance host.
#[derive(Debug, Default)]
pub struct HeadlessHost;

/// The headless application behind [`HeadlessHost`]'s driver; the mutant
/// hosts ([`crate::mutants`]) wrap it.
pub(crate) struct HeadlessDriver(pub(crate) HeadlessApp);

fn or_panic<T, E: std::fmt::Display>(what: &str, result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| panic!("{what}: {error}"))
}

impl HeadlessDriver {
    pub(crate) fn id(&self, key: &str) -> NodeId {
        or_panic(&format!("find `{key}`"), self.0.find(&Query::key(key))).id
    }

    /// The node whose key is `key`, hidden or not.
    pub(crate) fn realized(&self, key: &str) -> &rustnative_headless::RealizedNode {
        let node = self.0.realized().nodes().find(|node| node.key.as_deref() == Some(key));
        or_panic(key, node.ok_or("no such node is realized"))
    }

    pub(crate) fn field_value(&self, key: &str) -> String {
        let node = or_panic(&format!("find `{key}`"), self.0.find(&Query::key(key)));
        node.text
            .clone()
            .or_else(|| node.control.as_ref().and_then(rustnative_core::Control::text))
            .unwrap_or_default()
    }

    pub(crate) fn pointer(&self, key: &str) -> (NodeId, Point) {
        let node = or_panic(&format!("find `{key}`"), self.0.find(&Query::key(key)));
        let interested = self
            .0
            .realized()
            .snapshot()
            .get(node.id)
            .is_some_and(|snapshot| snapshot.input.wants_pointer());
        assert!(
            interested,
            "`{key}` takes no pointer input: no host delivers pointer events to it"
        );
        (node.id, node.center())
    }

    pub(crate) fn set_field(&mut self, key: &str, value: &str) {
        or_panic(&format!("set `{key}`"), self.0.set_text(&Query::key(key), value));
    }
}

impl Driver for HeadlessDriver {
    fn click(&mut self, key: &str) {
        or_panic(&format!("click `{key}`"), self.0.click(&Query::key(key)));
    }

    fn type_text(&mut self, key: &str, text: &str) {
        or_panic(&format!("type into `{key}`"), self.0.type_text(&Query::key(key), text));
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        or_panic(&format!("scroll `{key}`"), self.0.scroll(&Query::key(key), dy));
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        let node = or_panic(&format!("find `{key}`"), self.0.find(&Query::key(key)));
        i32::try_from(node.scroll.y).unwrap_or(i32::MAX)
    }

    fn advance(&mut self, duration: Duration) {
        self.0.advance(duration);
    }

    fn realized_objects(&self) -> usize {
        self.0.realized().nodes().count()
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        self.0.press(key, modifiers);
        Ok(())
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        Ok(self.0.realized().focused().and_then(NodeId::local_key))
    }

    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        self.0.resize(size);
        Ok(())
    }

    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        let result = self.0.lifecycle(lifecycle);
        assert!(result.is_ok(), "the {lifecycle:?} transition failed: {result:?}");
        Ok(())
    }

    fn request_close(&mut self) -> Result<bool, Unsupported> {
        Ok(self.0.request_close())
    }

    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let (target, _) = self.pointer(key);
        self.0.dispatch(Event::PointerEnter { target });
        Ok(())
    }

    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let (target, start) = self.pointer(key);
        let at = |point: Point, millis: u64| {
            PointerEvent::new(1, PointerKind::Mouse, point, Duration::from_millis(millis))
                .with_button(rustnative_core::PointerButton::Primary)
        };
        let end = Point::new(start.x + dx, start.y + dy);
        let middle = Point::new(start.x + dx / 2, start.y + dy / 2);
        self.0.dispatch(Event::PointerDown { target, pointer: at(start, 0) });
        self.0.dispatch(Event::PointerMove { target, pointer: at(middle, 8) });
        self.0.dispatch(Event::PointerMove { target, pointer: at(end, 16) });
        self.0.dispatch(Event::PointerUp { target, pointer: at(end, 24) });
        Ok(())
    }

    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        // A native field takes focus, shows the composition in place, and
        // inserts the committed text, raising one change.
        let before = self.field_value(key);
        or_panic(&format!("focus `{key}`"), self.0.type_text(&Query::key(key), ""));
        let target = Some(self.id(key));
        self.0.dispatch(Event::Composition { target, composition: Composition::Started });
        self.0.dispatch(Event::Composition {
            target,
            composition: Composition::Updated {
                text: preedit.to_owned(),
                cursor: preedit.chars().count(),
            },
        });
        self.0.dispatch(Event::Composition {
            target,
            composition: Composition::Committed { text: commit.to_owned() },
        });
        self.set_field(key, &format!("{before}{commit}"));
        Ok(())
    }

    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        let target = Some(self.id(key));
        self.0.dispatch(Event::Composition { target, composition: step });
        Ok(())
    }

    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        // A native field inserts what the clipboard holds and raises one
        // change for the whole insertion.
        let before = self.field_value(key);
        self.set_field(key, &format!("{before}{text}"));
        Ok(())
    }

    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        self.0.application_mut().set_motion_preference(motion);
        self.0.settle();
        Ok(())
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        Ok(or_panic(&format!("find `{key}`"), self.0.drawn_rect(&Query::key(key))).y)
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        Ok(self.realized(key).window_rect)
    }

    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        let target = self.id(key);
        self.0.dispatch(Event::AccessibilityAction { target, element: None, action });
        Ok(())
    }

    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let target = self.realized(key).id;
        let modifiers = KeyModifiers::default();
        match input {
            Offer::Click => self.0.dispatch(Event::Click { target }),
            Offer::Key(character) => {
                let (target, key) = (Some(target), KeyCode::Character(character));
                self.0.dispatch(Event::KeyDown { target, key, modifiers });
                self.0.dispatch(Event::KeyUp { target, key, modifiers });
            }
            Offer::Text(character) => {
                self.0.dispatch(Event::TextChanged { target, value: character.to_string() });
            }
            Offer::Invoke => self.0.dispatch(Event::AccessibilityAction {
                target,
                element: None,
                action: AccessibleAction::Invoke,
            }),
        }
        Ok(())
    }
}

impl ConformanceHost for HeadlessHost {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let mut driver = HeadlessDriver(HeadlessApp::launch(window, root));
        script(&mut driver);
    }
}
