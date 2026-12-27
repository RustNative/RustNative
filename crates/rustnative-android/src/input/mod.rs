//! Input: hardware keys and command shortcuts (`keys`), `MotionEvent`s in
//! the portable pointer model (`pointer`), system back and predictive back
//! on the navigation model (`back`), and the soft keyboard.
//!
//! A focused container or canvas whose accessibility role is `TextInput` is
//! a custom text target: the keyboard types into it through `RnInput`. Its
//! component hears what a browser's does (`docs/web/capabilities.md`):
//!
//! - `Composition` and `TextInput` for text, and for a deletion one
//!   `Backspace` (`KeyDown` and `KeyUp`) for each character as a person
//!   counts them, an extended grapheme cluster. Of a character that goes in
//!   part, the rest is typed again.
//! - The keyboard may ask for the text typed since the caret may last have
//!   moved (`RnTyped`): since any key but a modifier, one that sets the
//!   keyboard (Caps Lock, the language key) or one of the system's, a press
//!   of the pointer, a new connection, or a change of the target's text or
//!   value that no typing made. Past 99 UTF-16 units only the word being
//!   typed is kept. A deletion past that text is a `Backspace` for
//!   every two units the keyboard asked for, or for each code point if it
//!   counts those, and one after the caret, of which nothing is known, a
//!   `Delete`: at most 1,000. A letter too few goes rather than one too many.
//! - The keyboard may compose a word again up to the caret. One further back
//!   it may not: the component is told of no caret in the middle. It gets a
//!   new connection then, once until the text or the caret changes.
//! - A secret belongs in a masked `TextInput`, which is Android's own
//!   password field and does not pass through here. A canvas that draws dots
//!   itself tells the keyboard what is typed, as any other target.

pub(crate) mod gamepad;

/// The `PointerIcon` type for a cursor (a mouse or stylus hovering).
pub(crate) const fn pointer_icon(cursor: rustnative_core::Cursor) -> i32 {
    use rustnative_core::Cursor;
    match cursor {
        Cursor::Pointer => 1002,                 // TYPE_HAND
        Cursor::Text => 1008,                    // TYPE_TEXT
        Cursor::Crosshair => 1007,               // TYPE_CROSSHAIR
        Cursor::Move => 1013,                    // TYPE_ALL_SCROLL
        Cursor::NotAllowed => 1012,              // TYPE_NO_DROP
        Cursor::ResizeVertical => 1015,          // TYPE_VERTICAL_DOUBLE_ARROW
        Cursor::ResizeHorizontal => 1014,        // TYPE_HORIZONTAL_DOUBLE_ARROW
        Cursor::Wait | Cursor::Progress => 1004, // TYPE_WAIT
        Cursor::Help => 1003,                    // TYPE_HELP
        Cursor::Default => 1000,                 // TYPE_ARROW
    }
}
pub(crate) mod keys;
pub(crate) mod phases;
pub(crate) mod pointer;

#[cfg(target_os = "android")]
mod back;
#[cfg(target_os = "android")]
pub(crate) mod drag;
#[cfg(target_os = "android")]
pub(crate) use back::{back, sync_back};

use rustnative_core::{Composition, Event, KeyCode, KeyModifiers, NodeId, TreeSnapshot};

/// A key event as `RnBridge.nativeKey` hands it over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyFrame {
    /// `KeyEvent.ACTION_DOWN` (0) or `ACTION_UP` (1).
    pub(crate) action: i32,
    pub(crate) key_code: i32,
    pub(crate) meta: i32,
    /// The character the key produces with its modifiers, or 0.
    pub(crate) unicode: i32,
    pub(crate) repeat: i32,
    pub(crate) source: i32,
    /// A modifier by itself, or a key of the system's (volume, say): none
    /// that edits a text or moves its caret.
    pub(crate) aside: bool,
}

/// A pointer event as `RnBridge.nativePointer` hands it over.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PointerFrame {
    /// `MotionEvent.getActionMasked()`.
    pub(crate) action: i32,
    /// The pointer the action concerns (for pointer down/up).
    pub(crate) action_index: i32,
    pub(crate) ids: Vec<i32>,
    /// `MotionEvent.TOOL_TYPE_*` per pointer.
    pub(crate) tools: Vec<i32>,
    /// Per pointer, `pointer::VALUES` floats: x, y, pressure, tilt,
    /// orientation, horizontal and vertical scroll.
    pub(crate) values: Vec<f32>,
    pub(crate) buttons: i32,
    pub(crate) meta: i32,
    pub(crate) time: i64,
}

/// One window's input state.
#[derive(Debug, Default)]
pub(crate) struct InputState {
    /// The node with input focus.
    pub(crate) focused: Option<NodeId>,
    /// Whether a mouse, trackpad, or pen is the pointer (`keys::POINTER`).
    pub(crate) fine_pointer: bool,
    /// The pointer tracking state (`pointer`).
    pub(crate) pointer: pointer::PointerState,
    /// What the component under a drag answered it would do with a drop.
    pub(crate) drop_effect: Option<rustnative_core::DropEffect>,
    /// Connected game controllers (`gamepad`).
    pub(crate) gamepads: gamepad::Gamepads,
    /// Whether the soft keyboard is shown for a custom text target.
    pub(crate) keyboard_shown: bool,
    /// What that target shows, and whether it was typed.
    pub(crate) typing: Typing,
}

/// Tells a change of its text a custom text target makes by itself from one
/// that typing made. After the first, what the keyboard typed is no longer
/// what is before the caret.
#[derive(Debug, Default)]
pub(crate) struct Typing {
    node: Option<NodeId>,
    /// Of the text of the node and what is in it.
    shown: u64,
    /// Whether the keyboard said something since that last changed.
    heard: bool,
}

impl Typing {
    /// Notes what `node`, the target in focus, shows in `snapshot`; whether
    /// it changed that by itself.
    fn changed(&mut self, snapshot: &TreeSnapshot, node: Option<NodeId>) -> bool {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::hash::DefaultHasher::new();
        let mut inside: Vec<NodeId> = node.into_iter().collect();
        while let Some(node) = inside.pop().and_then(|id| snapshot.get(id)) {
            node.text.hash(&mut hasher);
            format!("{:?}", node.accessibility.value()).hash(&mut hasher);
            inside.extend(snapshot.child_ids(node.id));
        }
        let shown = hasher.finish();
        let same = self.node == node;
        if same && self.shown == shown {
            return false;
        }
        (self.node, self.shown) = (node, shown);
        !std::mem::take(&mut self.heard) && same
    }
}

/// The most keys one deletion of an input method is: it may ask for any
/// number, to empty a text it does not know.
const MOST_KEYS: i32 = 1_000;

/// What a step of an input method (`RnTyped`) is to `target`. A deletion is
/// one press of the key for each character: a component has no other word
/// for it.
fn text_events(target: Option<NodeId>, step: i32, text: String, count: i32) -> Vec<Event> {
    let modifiers = KeyModifiers::default();
    let composition = match step {
        1 => Composition::Updated { text, cursor: usize::try_from(count).unwrap_or(0) },
        2 => Composition::Committed { text },
        4 | 5 => {
            let key = if step == 4 { KeyCode::Backspace } else { KeyCode::Delete };
            let press = [
                Event::KeyDown { target, key, modifiers },
                Event::KeyUp { target, key, modifiers },
            ];
            return (0..count.min(MOST_KEYS)).flat_map(|_| press.clone()).collect();
        }
        _ => Composition::Cancelled,
    };
    vec![Event::Composition { target, composition }]
}

/// Whether `node`, realized as `java_kind`, is a custom text target: a
/// framework view (not a native field) whose role is a text input, and
/// whose text can be changed.
#[cfg(target_os = "android")]
pub(crate) fn takes_text(node: &rustnative_core::TreeNode, java_kind: i32) -> bool {
    matches!(java_kind, crate::protocol::CONTAINER | crate::protocol::CANVAS)
        && node.accessibility.role() == rustnative_core::AccessibilityRole::TextInput
        && !node.accessibility.is_read_only()
}

impl InputState {
    /// Releases what input holds outside the views (pointer capture).
    pub(crate) fn release(&mut self) {
        self.pointer = pointer::PointerState::default();
    }
}

#[cfg(target_os = "android")]
pub(crate) use platform::{
    after_render, apply_requests, device_removed, focus_moved, gamepad_input, key, keyboard_asked,
    pointer, text_input,
};

#[cfg(target_os = "android")]
mod platform {
    use rustnative_core::{Event, WindowId};

    use super::keys::KeyStep;
    use super::{KeyFrame, PointerFrame};
    use crate::Error;
    use crate::backend::{Work, post};
    use crate::registry::WindowRegistry;

    /// A key: a command shortcut takes it before anything else (`true`: the
    /// focused view must not see it); otherwise the focused node hears it
    /// (after this returns) and the focused view handles it as it would.
    pub(crate) fn key(
        registry: &mut WindowRegistry,
        window: WindowId,
        frame: &KeyFrame,
    ) -> Result<bool, Error> {
        let (key, modifiers) = (
            super::keys::key_code(frame.key_code, frame.unicode),
            super::keys::modifiers(frame.meta),
        );
        let target = registry.windows.get(&window).and_then(|runtime| runtime.input.focused);
        for step in super::keys::steps(frame) {
            match step {
                KeyStep::CaretMoves => caret_moves(registry, window)?,
                KeyStep::Shortcut => {
                    let taken = registry.with_application(|application| {
                        application.handle_shortcut(window, key, modifiers, target)
                    });
                    if taken {
                        registry.render(window)?;
                        registry.after_change(window)?;
                        return Ok(true);
                    }
                }
                KeyStep::Heard => {
                    let event = if frame.action == 0 {
                        Event::KeyDown { target, key, modifiers }
                    } else {
                        Event::KeyUp { target, key, modifiers }
                    };
                    post(Work::Event(window, event));
                }
            }
        }
        Ok(false)
    }

    /// A pointer event, before any view sees it: translated and delivered
    /// to the nodes that declared interest; `true` when the framework
    /// claims the sequence.
    pub(crate) fn pointer(
        registry: &mut WindowRegistry,
        window: WindowId,
        frame: &PointerFrame,
    ) -> Result<bool, Error> {
        super::pointer::offer(registry, window, frame)
    }

    /// The caret of the custom text target in focus, if one is, may be about
    /// to move, by a press or a key. What is composed there is committed
    /// first, where the caret still is; what its input method says of that
    /// afterwards is of nothing. Before the component hears what moves it.
    pub(super) fn caret_moves(
        registry: &mut WindowRegistry,
        window: WindowId,
    ) -> Result<(), Error> {
        if focused_target(registry, window).is_none() {
            return Ok(());
        }
        // Core has the text, and asks for `end_composition` below.
        if registry.with_application(|application| application.end_composition(window)) {
            registry.render(window)?;
        }
        registry.after_change(window)?;
        start_again(registry, window)
    }

    /// What was typed is no longer what is before the caret of the custom
    /// text target in focus, if one is: its input method is told so.
    fn start_again(registry: &WindowRegistry, window: WindowId) -> Result<(), Error> {
        use crate::jni_host::{Arg, Class, call_static};
        if let Some(view) = focused_target(registry, window) {
            call_static(Class::Input, "startAgain", "(Landroid/view/View;)V", &[Arg::Obj(&view)])?;
        }
        Ok(())
    }

    /// A render may have changed the text of the target in focus.
    pub(crate) fn after_render(
        registry: &mut WindowRegistry,
        window: WindowId,
    ) -> Result<(), Error> {
        let typed_in = focused_target(registry, window).is_some();
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(()) };
        let Some(renderer) = runtime.renderer.as_ref() else { return Ok(()) };
        let node = runtime.input.focused.filter(|_| typed_in);
        if runtime.input.typing.changed(&renderer.snapshot, node) {
            start_again(registry, window)?;
        }
        Ok(())
    }

    /// A game controller's input; whether a node took it.
    pub(crate) fn gamepad_input(
        registry: &mut WindowRegistry,
        window: WindowId,
        device: i32,
        key_code: i32,
        action: i32,
        axes: Option<&[f32]>,
    ) -> Result<bool, Error> {
        let targets = gamepad_targets(registry, window);
        if targets.is_empty() {
            return Ok(false);
        }
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(false) };
        let inputs = match axes {
            Some(axes) => runtime.input.gamepads.axes(device, axes),
            None => runtime.input.gamepads.key(device, key_code, action == 0),
        };
        for (gamepad, input) in inputs {
            for target in &targets {
                registry.dispatch(window, Event::Gamepad { target: *target, gamepad, input })?;
            }
        }
        Ok(true)
    }

    /// The nodes of `window` that want a game controller's input.
    fn gamepad_targets(
        registry: &WindowRegistry,
        window: WindowId,
    ) -> Vec<rustnative_core::NodeId> {
        registry
            .windows
            .get(&window)
            .and_then(|runtime| runtime.renderer.as_ref())
            .map(|renderer| {
                renderer
                    .snapshot
                    .nodes()
                    .filter(|node| node.input.wants_gamepad())
                    .map(|node| node.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An input device went away: a controller's slot is free again, in
    /// every window that heard it.
    pub(crate) fn device_removed(registry: &mut WindowRegistry, device: i32) -> Result<(), Error> {
        let windows: Vec<WindowId> = registry.windows.keys().copied().collect();
        for window in windows {
            let Some(runtime) = registry.windows.get_mut(&window) else { continue };
            for (gamepad, input) in runtime.input.gamepads.removed(device) {
                for target in gamepad_targets(registry, window) {
                    registry.dispatch(window, Event::Gamepad { target, gamepad, input })?;
                }
            }
        }
        Ok(())
    }

    /// An input-method step for a custom text target (`RnInput`).
    pub(crate) fn text_input(
        registry: &mut WindowRegistry,
        window: WindowId,
        tag: i32,
        step: i32,
        text: String,
        count: i32,
    ) -> Result<(), Error> {
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(()) };
        // The view the connection was made for. One that is gone has nobody
        // to hear what its input method still says.
        let target =
            runtime.renderer.as_ref().and_then(|renderer| renderer.registry.node_for_tag(tag));
        // Core drops a step of composing where the focus is not; a key is ours
        // to drop.
        if target.is_none() || (matches!(step, 4 | 5) && runtime.input.focused != target) {
            return Ok(());
        }
        // Core makes the sessions of it (`Composition`'s contract).
        for event in super::text_events(target, step, text, count) {
            if let Some(runtime) = registry.windows.get_mut(&window) {
                runtime.input.typing.heard |= step != 3;
            }
            registry.dispatch(window, event)?;
        }
        Ok(())
    }

    /// Has the input method let go of what it is composing in `node`
    /// ([`rustnative_core::InputRequest::EndComposition`]): the view gets a
    /// new connection. What the old one says as it closes is late, and core
    /// drops it.
    pub(super) fn end_composition(
        registry: &mut WindowRegistry,
        window: WindowId,
        node: Option<rustnative_core::NodeId>,
    ) -> Result<(), Error> {
        use crate::jni_host::{Arg, Class, call_static};
        let view = node.and_then(|node| {
            let renderer = registry.windows.get(&window)?.renderer.as_ref()?;
            Some(renderer.registry.get(node)?.view.clone())
        });
        if let Some(view) = view {
            call_static(Class::Input, "restart", "(Landroid/view/View;)V", &[Arg::Obj(&view)])?;
        }
        Ok(())
    }

    /// `node`'s view, when that is a custom text target.
    fn text_target(
        registry: &WindowRegistry,
        window: WindowId,
        node: Option<rustnative_core::NodeId>,
    ) -> Option<crate::jni_host::JavaRef> {
        let renderer = registry.windows.get(&window)?.renderer.as_ref()?;
        let tree_node = renderer.snapshot.get(node?)?;
        let object = renderer.registry.get(node?)?;
        super::takes_text(tree_node, object.java_kind).then(|| object.view.clone())
    }

    /// The view of the custom text target in focus, if one is: also when no
    /// tap showed the soft keyboard, for a connection types without one.
    fn focused_target(
        registry: &WindowRegistry,
        window: WindowId,
    ) -> Option<crate::jni_host::JavaRef> {
        text_target(registry, window, registry.windows.get(&window)?.input.focused)
    }

    /// Hides the soft keyboard if it was shown for a custom text target.
    fn hide_keyboard(registry: &mut WindowRegistry, window: WindowId) -> Result<(), Error> {
        use crate::jni_host::{Arg, Class, call_static};
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(()) };
        if std::mem::take(&mut runtime.input.keyboard_shown) {
            if let Some(root) = &runtime.root {
                call_static(Class::Input, "hide", "(Landroid/view/View;)V", &[Arg::Obj(root)])?;
            }
        }
        Ok(())
    }

    /// A tap, or the centre key of a remote, showed the soft keyboard for a
    /// custom text target (`RnInput.show`). It goes when the focus goes elsewhere, which may
    /// have happened already.
    pub(crate) fn keyboard_asked(
        registry: &mut WindowRegistry,
        window: WindowId,
    ) -> Result<(), Error> {
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(()) };
        runtime.input.keyboard_shown = true;
        let focused = runtime.input.focused;
        if text_target(registry, window, focused).is_none() {
            hide_keyboard(registry, window)?;
        }
        Ok(())
    }

    /// Focus moved to `node`: a custom text target gets a connection of its
    /// own, and with anything else the soft keyboard goes if it was shown
    /// for one. It is not shown here: Android moves the focus itself when
    /// what had it goes, and nobody tapped then.
    pub(crate) fn focus_moved(
        registry: &mut WindowRegistry,
        window: WindowId,
        node: Option<rustnative_core::NodeId>,
    ) -> Result<(), Error> {
        use crate::jni_host::{Arg, Class, call_static};
        if let Some(view) = text_target(registry, window, node) {
            call_static(Class::Input, "focused", "(Landroid/view/View;)V", &[Arg::Obj(&view)])?;
        } else {
            hide_keyboard(registry, window)?;
        }
        // What it shows now is what it is compared with.
        after_render(registry, window)
    }

    /// What components asked of input after a change (focus, the soft
    /// keyboard, text input for a custom target).
    pub(crate) fn apply_requests(
        registry: &mut WindowRegistry,
        window: WindowId,
    ) -> Result<(), Error> {
        let requests =
            registry.with_application(|application| application.take_input_requests(window));
        super::pointer::apply_requests(registry, window, requests)
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, Node};

    use super::*;

    // U41b, I2 on Android: a deletion went to the view alone, and the
    // application never heard of it.
    #[test]
    fn a_deletion_is_a_press_of_the_key_for_each_character() {
        let target = Some(NodeId::from_key("editor"));
        let java = include_str!("../../java/dev/rustnative/android/RnTyped.java");
        for (name, step, expected) in
            [("BACKSPACE", 4, KeyCode::Backspace), ("DELETE", 5, KeyCode::Delete)]
        {
            assert!(java.contains(&format!("static final int {name} = {step};")));
            let events = text_events(target, step, String::new(), 2);
            let modifiers = KeyModifiers::default();
            let down = Event::KeyDown { target, key: expected, modifiers };
            let up = Event::KeyUp { target, key: expected, modifiers };
            assert_eq!(events, [down.clone(), up.clone(), down, up]);
            let most = text_events(target, step, String::new(), i32::MAX).len();
            assert_eq!(most, 2_000, "a keyboard that empties a text it does not know");
            assert_eq!(text_events(target, step, String::new(), -1), [] as [Event; 0]);
        }
        let text = "한".to_owned();
        let composition = Composition::Updated { text: text.clone(), cursor: 1 };
        assert_eq!(text_events(target, 1, text, 1), [Event::Composition { target, composition }]);
    }

    // U41b, I2 on Android.
    #[test]
    fn a_target_that_changes_its_text_by_itself_starts_the_keyboard_again() {
        let editor = Some(NodeId::from_key("editor"));
        let shown = |text: &str, value: &str, beside: &str| {
            let info = AccessibilityInfo::new(AccessibilityRole::TextInput).text_value(value);
            let line = Node::row("line", [Node::label("text", text)]);
            let editor = Node::column("editor", [line]).with_accessibility(info);
            let root = Node::column("root", [editor, Node::label("beside", beside)]);
            TreeSnapshot::from_node(&root).unwrap()
        };
        let mut typing = Typing::default();
        assert!(!typing.changed(&shown("a", "", ""), editor), "the focus comes to it");
        typing.heard = true;
        assert!(!typing.changed(&shown("ab", "", ""), editor), "typed");
        assert!(!typing.changed(&shown("ab", "", "saved"), editor), "not of the target");
        assert!(typing.changed(&shown("", "", ""), editor), "sent, and emptied");
        assert!(typing.changed(&shown("", "line 2", ""), editor), "its value counts as text");
        assert!(!typing.changed(&shown("", "line 2", ""), None), "the focus leaves");
        assert!(!typing.changed(&shown("b", "", ""), editor), "and is back");
    }
}
