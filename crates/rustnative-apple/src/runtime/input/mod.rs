//! Keyboard, focus, and input methods: what a toolkit's callbacks say,
//! translated into the portable model.
//!
//! The toolkit offers a key to [`press`] before the view with the keyboard
//! sees it, unless that view is composing text. Shortcuts come first, then
//! the arrow keys among radio buttons, tabs, and tools, then `KeyDown`, and
//! last what the key types. Tab follows the portable order
//! (`TreeSnapshot::next_focus`) everywhere.

mod drop;
mod pointer;

use std::collections::HashMap;
use std::time::Instant;

use rustnative_core::reconcile::Typing;
use rustnative_core::{
    AccessibilityRole, ClipboardAction, Composition, Control, DropEffect, Event, FocusPlace,
    GestureRecognizer, InputRequest, KeyCode, KeyModifiers, NodeId, NodeKind, PointerButtons, Rect,
    TreeNode, WheelRemainder, WindowId,
};

pub use pointer::{Pointer, Sample, Scrolled, held_after};

use super::{Registry, Toolkit, WindowRuntime, Work, answer, post};
use crate::Error;
use crate::run_loop::Timer;

/// What was done with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    /// It was pressed.
    Pressed,
    /// The system pressed it again, as it is held down.
    Repeated,
    /// It was let go.
    Released,
}

impl Stroke {
    const fn press(repeated: bool) -> Self {
        if repeated { Self::Repeated } else { Self::Pressed }
    }
}

/// A key that the system says is pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    /// The key on the keyboard, whatever the layout makes of it.
    pub code: u32,
    /// What it is in the portable model.
    pub key: KeyCode,
    /// What is held with it.
    pub modifiers: KeyModifiers,
    /// Whether the system repeats it, as it is held down.
    pub repeated: bool,
    /// What it types.
    pub types: Option<String>,
}

/// A key that is held down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Down {
    /// The window it was pressed in.
    pub(super) window: WindowId,
    /// Whether the application heard of it.
    pub(super) told: bool,
}

/// One window's input.
pub struct InputState {
    pub(super) epoch: Instant,
    pub(super) hover: Option<NodeId>,
    pub(super) captures: HashMap<u32, pointer::Capture>,
    pub(super) recognizers: HashMap<NodeId, GestureRecognizer>,
    /// The pointer ids of the fingers that touch, by what the toolkit calls
    /// them.
    pub(super) contacts: HashMap<usize, u32>,
    pub(super) next_contact: u32,
    /// The mouse's or pen's buttons, while held.
    pub(super) held: PointerButtons,
    /// What no component was told of a scroll yet.
    pub(super) wheel: WheelRemainder,
    pub(super) long_press: Timer,
    /// The node with the keyboard, as components were told.
    pub focused: Option<NodeId>,
    /// Where the next Tab goes on from when that node is gone.
    focus_place: FocusPlace,
    /// Whether what has the keyboard edits its own text.
    native_text: bool,
    /// What the focused node shows, and whether it was typed.
    typing: Typing,
    /// Where each node said its caret is, in its own coordinates.
    pub(super) carets: HashMap<NodeId, Rect>,
    /// The answer to the drag in progress.
    pub drop_effect: DropEffect,
    /// The node that something is dragged over.
    pub(super) dragged_over: Option<NodeId>,
    /// The node that is pinched, and the scale reached.
    pub(super) pinched: Option<(NodeId, f64)>,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            hover: None,
            captures: HashMap::new(),
            recognizers: HashMap::new(),
            contacts: HashMap::new(),
            next_contact: 0,
            held: PointerButtons::none(),
            wheel: WheelRemainder::default(),
            long_press: Timer::default(),
            focused: None,
            focus_place: FocusPlace::default(),
            native_text: false,
            typing: Typing::default(),
            carets: HashMap::new(),
            drop_effect: DropEffect::None,
            dragged_over: None,
            pinched: None,
        }
    }
}

impl std::fmt::Debug for InputState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputState")
            .field("focused", &self.focused)
            .field("hover", &self.hover)
            .finish_non_exhaustive()
    }
}

/// Whether `node` is a text input the application draws: no control of the
/// toolkit's, which has an input method of its own or no use for one.
#[must_use]
pub fn draws_text(node: &TreeNode) -> bool {
    !matches!(node.kind, NodeKind::TextInput | NodeKind::Control)
        && node.accessibility.role() == AccessibilityRole::TextInput
}

/// Whether `node` is one whose text a person can change.
#[must_use]
pub fn takes_text(node: &TreeNode) -> bool {
    draws_text(node) && !node.accessibility.is_read_only()
}

/// Whether `key` presses a button, checks a box, opens a list.
const fn acts(key: KeyCode) -> bool {
    matches!(key, KeyCode::Enter | KeyCode::Space)
}

const fn commands(held: KeyModifiers) -> bool {
    held.ctrl || held.alt || held.meta
}

/// A key is pressed in `window`, and no input method took it for itself.
/// Returns whether it is used up: the toolkit leaves it alone then.
#[must_use]
pub fn press<T: Toolkit>(window: WindowId, press: Press) -> bool {
    let Press { code, key, modifiers, repeated, types } = press;
    // It closed a list or a menu, which heard it pressed, and is held on.
    if answer::<T, _>(window, |registry| Ok(registry.hears(code, window, repeated))) != Some(true) {
        return true;
    }
    if key == KeyCode::Tab {
        let moved = !commands(modifiers)
            && answer::<T, _>(window, |registry| {
                Ok(!registry.leaves_tab(window) && registry.tab(window, modifiers.shift))
            }) == Some(true);
        return moved;
    }
    let types = types.filter(|_| !commands(modifiers));
    if key == KeyCode::Enter {
        // What it submits holds what was typed.
        let settled = answer::<T, _>(window, |registry| {
            registry.settle(window);
            Ok(())
        });
        if settled.is_none() {
            return true;
        }
    }
    let used = answer::<T, _>(window, |registry| {
        if types.is_none() {
            // It may edit the text, or move the caret.
            registry.caret_moves(window);
        }
        Ok(registry.shortcut(window, key, modifiers, repeated)?
            || registry.group_key(window, key, modifiers, repeated)?)
    });
    if used != Some(false) {
        return true;
    }
    let stroke = Stroke::press(repeated);
    post::<T>(Work::Key { window, key, modifiers, stroke });
    if let Some(text) = types
        && let Some(Some(target)) = answer::<T, _>(window, |registry| {
            Ok(registry.types(window).then(|| registry.focused_node(window)))
        })
    {
        let composition = Composition::Committed { text };
        post::<T>(Work::Composition { window, target, composition });
    }
    // Once for each press, as on every host.
    repeated
        && acts(key)
        && answer::<T, _>(window, |registry| Ok(registry.key_acts(window))) == Some(true)
}

/// The key `code` is pressed in `window`, whoever is to hear it: an input
/// method may keep it, and the application hears it once it is held on.
pub fn down<T: Toolkit>(window: WindowId, code: u32) {
    answer::<T, _>(window, |registry| {
        registry.keys_down.insert(code, Down { window, told: false });
        Ok(())
    });
}

/// The key `code` is let go in `window`.
pub fn release<T: Toolkit>(window: WindowId, code: u32, key: KeyCode, modifiers: KeyModifiers) {
    let heard = answer::<T, _>(window, |registry| Ok(registry.keys_down.remove(&code)));
    // One pressed in what was open over the window until then is not its own.
    if heard == Some(Some(Down { window, told: true })) && key != KeyCode::Tab {
        post::<T>(Work::Key { window, key, modifiers, stroke: Stroke::Released });
    }
}

impl<T: Toolkit> WindowRuntime<T> {
    /// The node with the keyboard.
    fn focused_node(&self) -> Option<NodeId> {
        let toolkit = &self.renderer.toolkit;
        toolkit.focus_node(&toolkit.focus(&self.root)?, &self.renderer.objects)
    }

    /// Whether Tab begins anew as it goes on to `next` from where the
    /// keyboard is, or has nowhere to go.
    fn is_last_stop(&self, next: Option<NodeId>, backwards: bool) -> bool {
        let Some(next) = next else { return true };
        let nodes = self.renderer.snapshot.ordered_nodes();
        let at = |id| nodes.iter().position(|node| node.id == id);
        let now = self.focused_node().and_then(at);
        now.zip(at(next))
            .is_some_and(|(now, next)| if backwards { next >= now } else { next <= now })
    }

    /// Notes where the keyboard is after a render.
    pub(super) fn follow_focus(&mut self) {
        let focused = self.focused_node().or(self.input.focused);
        let snapshot = &self.renderer.snapshot;
        self.input.focus_place.follow(snapshot, focused);
        if focused.is_some_and(|node| !snapshot.contains(node)) {
            // Nowhere, as on every backend: Tab goes on from here.
            self.renderer.toolkit.clear_focus(&self.root);
        }
    }

    /// A render has changed the tree: a node that changed its text by itself
    /// has another before its caret than what was typed.
    pub(super) fn follow_typing(&mut self) {
        let snapshot = &self.renderer.snapshot;
        let focused = self.input.focused.filter(|node| snapshot.get(*node).is_some_and(takes_text));
        if self.input.typing.changed(snapshot, focused) {
            self.forget_typed();
        }
    }

    /// What was typed is no longer what is before the caret.
    pub(super) fn caret_moves(&mut self) {
        self.input.typing.caret_moves();
        self.forget_typed();
    }

    fn forget_typed(&self) {
        let object = self.input.focused.and_then(|node| self.renderer.objects.get(node));
        if let Some(object) = object {
            self.renderer.toolkit.forget_typed(object);
        }
    }

    /// Tells the toolkit where the focused node's caret is: where the node
    /// said, or its corner.
    fn place_caret(&self) {
        let Some(node) = self.input.focused else { return };
        let Some(object) = self.renderer.objects.get(node) else { return };
        if self.renderer.snapshot.get(node).is_some_and(draws_text) {
            let area = self.input.carets.get(&node).copied().unwrap_or(Rect::new(0, 0, 0, 0));
            self.renderer.toolkit.set_caret(object, area);
        }
    }
}

impl<T: Toolkit> Registry<T> {
    /// Notes that `window` hears a press of the key `code`, and returns
    /// whether it is its to hear.
    fn hears(&mut self, code: u32, window: WindowId, repeated: bool) -> bool {
        if repeated && !self.keys_down.contains_key(&code) {
            return false;
        }
        self.keys_down.insert(code, Down { window, told: true });
        true
    }

    /// Has what has the keyboard in `window` tell what was typed in it and
    /// waits for the person to be done.
    fn settle(&self, window: WindowId) {
        let Some(runtime) = self.windows.get(&window) else { return };
        if let Some(focus) = self.toolkit.focus(&runtime.root) {
            self.toolkit.settle(&focus);
        }
    }

    /// Whether what has the keyboard in `window` hears Tab itself.
    fn leaves_tab(&self, window: WindowId) -> bool {
        let focus = self.windows.get(&window).and_then(|it| self.toolkit.focus(&it.root));
        focus.is_some_and(|focus| self.toolkit.hears_tab(&focus))
    }

    /// Moves the keyboard as Tab does. Whether it moved.
    pub fn tab(&mut self, window: WindowId, backwards: bool) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let (renderer, toolkit) = (&runtime.renderer, &self.toolkit);
        if let Some(focus) = toolkit.focus(&runtime.root)
            && let Some(node) = toolkit.focus_node(&focus, &renderer.objects)
            && let Some(object) = renderer.objects.get(node)
            && toolkit.tab_inside(&focus, object, backwards)
        {
            return true;
        }
        let next = renderer.snapshot.next_focus(
            &runtime.input.focus_place,
            backwards,
            |node| renderer.objects.get(node.id).is_some_and(|it| toolkit.is_tab_stop(it, node)),
            |node| renderer.in_view(node.id),
        );
        // A host that the tree is embedded in has more to go to.
        if runtime.window.is_none()
            && runtime.is_last_stop(next, backwards)
            && toolkit.leave(&runtime.root, backwards)
        {
            return true;
        }
        next.and_then(|next| renderer.objects.get(next))
            .is_some_and(|object| toolkit.take_focus(object))
    }

    /// Gives the keyboard to the first node of `window` that Tab stops at, or
    /// to the last one. Whether there is one.
    pub fn tab_into(&self, window: WindowId, backwards: bool) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let (renderer, toolkit) = (&runtime.renderer, &self.toolkit);
        let stops = renderer.snapshot.tab_order(
            |node| renderer.objects.get(node.id).is_some_and(|it| toolkit.is_tab_stop(it, node)),
            |node| renderer.in_view(node.id),
        );
        let stop = if backwards { stops.last() } else { stops.first() };
        stop.and_then(|stop| renderer.objects.get(*stop))
            .is_some_and(|object| toolkit.take_focus(object))
    }

    /// The node with the keyboard in `window`.
    #[must_use]
    pub fn focused_node(&self, window: WindowId) -> Option<NodeId> {
        self.windows.get(&window)?.focused_node()
    }

    /// Whether `key`, pressed on `focused`, goes among radio buttons, tabs or
    /// tools, or finds no other radio button where a virtual list has them.
    fn goes_in_group(
        &self,
        window: WindowId,
        focused: NodeId,
        key: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let snapshot = &runtime.renderer.snapshot;
        let arrows =
            [KeyCode::ArrowDown, KeyCode::ArrowUp, KeyCode::ArrowLeft, KeyCode::ArrowRight];
        let radio = snapshot.get(focused).filter(|node| {
            super::is_radio(node) && arrows.contains(&key) && modifiers == KeyModifiers::default()
        });
        let list = radio.and_then(|radio| snapshot.get(radio.parent?));
        let direction = self.with_application(|application| application.layout_direction(window));
        list.is_some_and(|list| list.virtualization.is_some())
            || snapshot
                .next_in_group(focused, key, modifiers, direction, |_| true, |_| true)
                .is_some()
    }

    /// An arrow key on a radio button, a tab or a tool: tells the component of
    /// the key, then focuses the next one beside it, and chooses it if that is
    /// what the focus does there (`TreeSnapshot::next_in_group`). On a row
    /// that its component goes on from it tells the component alone. Whether
    /// the key was one.
    fn group_key(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        repeated: bool,
    ) -> Result<bool, Error> {
        let stroke = Stroke::press(repeated);
        let Some(pressed_on) = self.focused_node(window) else { return Ok(false) };
        let rows = self.windows.get(&window).is_some_and(|runtime| {
            runtime.renderer.snapshot.goes_along_rows(pressed_on, key, modifiers)
        });
        if rows {
            self.key(window, key, modifiers, stroke)?;
            return Ok(true);
        }
        if !self.goes_in_group(window, pressed_on, key, modifiers) {
            return Ok(false);
        }
        self.key(window, key, modifiers, stroke)?;
        // Asked now: what the component did may have changed it, or taken the
        // keyboard elsewhere, as to a dialog.
        let now = self.focused_node(window);
        // The system itself takes the keyboard from what is hidden, and the
        // arrow goes on from there.
        let hidden = now.is_none()
            && self.windows.get(&window).is_some_and(|runtime| {
                runtime.renderer.snapshot.get(pressed_on).is_some_and(|node| node.hidden)
            });
        if (now != Some(pressed_on) && !hidden) || self.is_covered(window) {
            return Ok(true);
        }
        let direction = self.with_application(|application| application.layout_direction(window));
        let Some(runtime) = self.windows.get(&window) else { return Ok(true) };
        let renderer = &runtime.renderer;
        let next = renderer.snapshot.next_in_group(
            pressed_on,
            key,
            modifiers,
            direction,
            |node| renderer.objects.get(node.id).is_some(),
            |node| renderer.in_view(node.id),
        );
        let Some((next, chosen)) = next else { return Ok(true) };
        let moved =
            renderer.objects.get(next).is_some_and(|object| self.toolkit.take_focus(object));
        if moved {
            // Told now, and not after this key as other moves of the focus
            // are: nothing is chosen behind a dialog that is opened on it.
            self.focus_changed(window)?;
            if let Some(chosen) = chosen.filter(|_| !self.is_covered(window)) {
                self.reported(window, chosen)?;
            }
        }
        Ok(true)
    }

    fn caret_moves(&mut self, window: WindowId) {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.caret_moves();
        }
    }

    /// Whether the component is told here what a key types: not where the
    /// toolkit's own text has the keyboard, nor a text the application draws,
    /// whose input method tells it.
    fn types(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|runtime| {
            let node = runtime.input.focused.and_then(|id| runtime.renderer.snapshot.get(id));
            !runtime.input.native_text && !node.is_some_and(takes_text)
        })
    }

    /// An input method said `event` of its text: what it changes is typed.
    fn typed(&mut self, window: WindowId, event: Event) -> Result<(), Error> {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.input.typing.dispatching(&event);
        }
        let done = self.dispatch(window, event);
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.input.typing.dispatched();
        }
        done
    }

    /// What an input method said, committed text included.
    pub(super) fn composition(
        &mut self,
        window: WindowId,
        target: Option<NodeId>,
        composition: Composition,
    ) -> Result<(), Error> {
        self.typed(window, Event::Composition { target, composition })
    }

    /// An input method deleted `characters` before the caret of `target`: one
    /// press of the key each, as a component has no other word for it.
    pub(super) fn deletion(
        &mut self,
        window: WindowId,
        target: Option<NodeId>,
        characters: usize,
    ) -> Result<(), Error> {
        let (key, modifiers) = (KeyCode::Backspace, KeyModifiers::default());
        for _ in 0..characters {
            if self.windows.get(&window).is_none_or(|runtime| runtime.input.focused != target) {
                break;
            }
            self.typed(window, Event::key_down(target, key, modifiers))?;
            self.typed(window, Event::KeyUp { target, key, modifiers })?;
        }
        Ok(())
    }

    /// Whether what has the keyboard is a control that a key acts on, not a
    /// text that it writes in, nor a foreign view, whose keys are its own.
    fn key_acts(&self, window: WindowId) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let node = runtime.focused_node().and_then(|id| runtime.renderer.snapshot.get(id));
        node.is_some_and(|node| node.foreign.is_none()) && !runtime.input.native_text
    }

    /// Offers a key press to the window's command shortcuts; whether one took
    /// it.
    ///
    /// # Errors
    ///
    /// What the command did could not be realized.
    pub fn shortcut(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        repeated: bool,
    ) -> Result<bool, Error> {
        let focused = self.windows.get(&window).and_then(|runtime| runtime.input.focused);
        let handled = self.with_application(|application| {
            if repeated {
                application.repeat_shortcut(window, key, modifiers, focused)
            } else {
                application.handle_shortcut(window, key, modifiers, focused)
            }
        });
        if handled {
            self.render(window)?;
            self.after_change(window)?;
        }
        Ok(handled)
    }

    /// A key reached the window, and was not a shortcut.
    pub(super) fn key(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        stroke: Stroke,
    ) -> Result<(), Error> {
        let target = self.windows.get(&window).and_then(|runtime| runtime.input.focused);
        if stroke == Stroke::Released {
            return self.dispatch(window, Event::KeyUp { target, key, modifiers });
        }
        let repeated = stroke == Stroke::Repeated;
        self.dispatch(window, Event::KeyDown { target, key, modifiers, repeated })?;
        if let Some(action) = clipboard_shortcut(key, modifiers) {
            let action = match action {
                ClipboardShortcut::Copy => ClipboardAction::Copy,
                ClipboardShortcut::Cut => ClipboardAction::Cut,
                ClipboardShortcut::Paste => self.toolkit.pasted(),
            };
            self.dispatch(window, Event::Clipboard { target, action })?;
        }
        Ok(())
    }

    /// Reports where the keyboard went as the portable events.
    pub(super) fn focus_changed(&mut self, window: WindowId) -> Result<(), Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        let focus = self.toolkit.focus(&runtime.root);
        let next = focus
            .as_ref()
            .and_then(|focus| self.toolkit.focus_node(focus, &runtime.renderer.objects));
        // A date picker owns its input too, though it is no text.
        let date = next
            .and_then(|node| runtime.renderer.snapshot.get(node))
            .is_some_and(|node| matches!(node.control, Some(Control::DatePicker { .. })));
        runtime.input.native_text =
            date || focus.is_some_and(|focus| self.toolkit.is_native_text(&focus));
        let previous = std::mem::replace(&mut runtime.input.focused, next);
        runtime.place_caret();
        if previous == next {
            return Ok(());
        }
        if next.is_some() {
            let snapshot = &runtime.renderer.snapshot;
            runtime.input.focus_place.follow(snapshot, next);
        }
        if let Some(previous) = previous {
            self.dispatch(window, Event::FocusLost { target: previous })?;
        }
        if let Some(next) = next {
            self.dispatch(window, Event::FocusGained { target: next })?;
        }
        Ok(())
    }

    /// Applies what components asked of the input during the dispatch that
    /// just finished.
    pub(super) fn apply_input_requests(&mut self, window: WindowId) {
        let requests = self.with_application(|application| application.take_input_requests(window));
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        let mut focus = None;
        for request in requests {
            match request {
                InputRequest::SetDropEffect(effect) => runtime.input.drop_effect = effect,
                InputRequest::EndComposition { node } if node == runtime.input.focused => {
                    self.toolkit.end_composition(&runtime.root);
                }
                InputRequest::SetCaretArea { node, area }
                    if runtime.renderer.snapshot.contains(node) =>
                {
                    runtime.input.carets.insert(node, area);
                }
                InputRequest::Focus { node, from } => focus = Some((node, from)),
                other => pointer::apply_request(runtime, &other),
            }
        }
        runtime.place_caret();
        // Unless the person has gone elsewhere since.
        if let Some((node, from)) = focus
            && runtime.focused_node() == from
            && let Some(object) = runtime.renderer.objects.get(node)
        {
            self.toolkit.take_focus(object);
        }
    }
}

/// What a key press does with the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardShortcut {
    Copy,
    Cut,
    Paste,
}

/// Command+C, +X and +V.
fn clipboard_shortcut(key: KeyCode, held: KeyModifiers) -> Option<ClipboardShortcut> {
    if held != (KeyModifiers { meta: true, ..KeyModifiers::default() }) {
        return None;
    }
    let KeyCode::Character(letter) = key else { return None };
    match letter.to_ascii_lowercase() {
        'c' => Some(ClipboardShortcut::Copy),
        'x' => Some(ClipboardShortcut::Cut),
        'v' => Some(ClipboardShortcut::Paste),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clipboard_answers_to_command_alone() {
        let command = KeyModifiers { meta: true, ..KeyModifiers::default() };
        let control = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        // The system names a key by what it types without Shift.
        let c = KeyCode::Character('c');
        assert_eq!(clipboard_shortcut(c, command), Some(ClipboardShortcut::Copy));
        let capital = KeyCode::Character('C');
        assert_eq!(clipboard_shortcut(capital, command), Some(ClipboardShortcut::Copy));
        assert_eq!(clipboard_shortcut(c, control), None);
        assert_eq!(clipboard_shortcut(c, KeyModifiers { shift: true, ..command }), None);
    }
}
