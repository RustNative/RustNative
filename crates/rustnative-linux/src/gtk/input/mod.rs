//! Native input: GDK's keyboard, pointer, touch, pen, scroll, input-method,
//! clipboard, and drag-and-drop events translated into the portable model.
//!
//! Each window gets its controllers once, on the window itself:
//!
//! | Controller | Phase | Does |
//! |---|---|---|
//! | `GtkEventControllerKey` | capture | command shortcuts first (they win over the focused widget, as an accelerator does, but not over an input method that is composing in it), then `KeyDown`/`KeyUp` to the focused node, and what the key types; a node that draws its own text has an input method take the keys first |
//! | `GtkEventControllerLegacy` | capture | pointer, touch, and pen samples, hover, and wheel for nodes that declared interest; never consumes what a native widget needs |
//! | `notify::focus-widget` | — | `FocusGained`/`FocusLost` |
//! | the display's `GdkClipboard` | — | `ClipboardChanged` |
//!
//! Tab traversal is GTK's own, except that a container visits its children
//! in declarative order, as on the other backends, where GTK would sort them
//! by position (`RnLayout`'s `focus`), and that the tabs of a tab list and the
//! buttons of a toolbar are one stop together. The arrow keys go among those,
//! and among the radio buttons of a container, by the portable rule
//! (`rustnative_core::TreeSnapshot::next_in_group`): GTK's own stops at the
//! ends.

mod drop;
pub(crate) mod keys;
pub(crate) mod pointer;
mod typed;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use gtk::glib;
use gtk::prelude::*;
use rustnative_core::{
    ClipboardAction, Composition, Event, GestureRecognizer, InputRequest, KeyCode, KeyModifiers,
    NodeId, NodeKind, PointerButtons, Rect, TreeSnapshot, WheelRemainder, WindowId,
};

pub(crate) use drop::sync_drop_target;

use super::backend::{Work, answer, post};
use super::registry::{WindowRegistry, WindowRuntime};
use super::rendering::realization::Focus;

/// One window's input bookkeeping.
pub(crate) struct InputState {
    pub(crate) epoch: Instant,
    pub(crate) hover: Option<NodeId>,
    pub(crate) captures: HashMap<u32, pointer::Capture>,
    pub(crate) recognizers: HashMap<NodeId, GestureRecognizer>,
    /// Touch sequences' pointer ids, by sequence.
    pub(crate) sequences: HashMap<usize, u32>,
    pub(crate) next_sequence_id: u32,
    pub(crate) focused: Option<NodeId>,
    /// What in the focused node has the keyboard: a text inside its field.
    focused_widget: glib::WeakRef<gtk::Widget>,
    /// Where the next Tab goes on from when the focused node is gone.
    pub(crate) focus_place: rustnative_core::FocusPlace,
    /// What had the keyboard before a dialog opened over the window.
    kept: Option<Focus>,
    /// Back and Forward, while held.
    pub(crate) side_buttons: PointerButtons,
    /// What no component was told of a scroll yet.
    pub(crate) wheel: WheelRemainder,
    /// Where each node said its caret is, in its own coordinates.
    pub(crate) carets: HashMap<NodeId, Rect>,
    /// What the input method was last told of it, in its client's.
    pub(crate) caret_told: Option<(gtk::IMContext, gtk::gdk::Rectangle)>,
    /// The answer to the drag in progress.
    pub(crate) drop_effect: rustnative_core::DropEffect,
    /// The key controller. Its input method, if it has one, is given every
    /// key before the focused widget, and keeps what types: the space bar.
    pub(crate) key_controller: Option<gtk::EventControllerKey>,
    /// The focused node's own ([`InputState::change_input_method`]).
    pub(crate) im: Option<gtk::IMContext>,
    /// Whether one of GTK's text widgets has the keyboard, and with it an
    /// input method of its own.
    native_text: bool,
    /// What that one typed since the caret last moved.
    typed: Rc<RefCell<typed::Typed>>,
    /// What the node shows, and whether it was typed.
    pub(crate) typing: rustnative_core::reconcile::Typing,
    /// Whether GTK's own text widget that has the focus is composing.
    pub(crate) composes: Rc<Cell<bool>>,
    /// That widget, and what hears it of it ([`InputState::watch_composing`]).
    composed_in: Option<(gtk::Widget, glib::SignalHandlerId)>,
    clipboard: Option<(gtk::gdk::Clipboard, glib::SignalHandlerId)>,
    pub(crate) long_press: crate::gtk::timer::Timer,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            hover: None,
            captures: HashMap::new(),
            recognizers: HashMap::new(),
            sequences: HashMap::new(),
            next_sequence_id: 1,
            focused: None,
            focused_widget: glib::WeakRef::new(),
            focus_place: rustnative_core::FocusPlace::default(),
            kept: None,
            side_buttons: PointerButtons::none(),
            wheel: WheelRemainder::default(),
            carets: HashMap::new(),
            caret_told: None,
            drop_effect: rustnative_core::DropEffect::None,
            key_controller: None,
            im: None,
            native_text: false,
            typed: Rc::default(),
            typing: rustnative_core::reconcile::Typing::default(),
            composes: Rc::default(),
            composed_in: None,
            clipboard: None,
            long_press: crate::gtk::timer::Timer::default(),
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

impl InputState {
    /// Releases what outlives the window: the clipboard handler and the
    /// long-press timer.
    pub(crate) fn release(&mut self) {
        if let Some((clipboard, handler)) = self.clipboard.take() {
            clipboard.disconnect(handler);
        }
        self.long_press.stop();
        self.watch_composing(None);
        if let Some(im) = &self.im {
            im.set_client_widget(None::<&gtk::Widget>);
        }
    }

    /// Follows whether `focused` composes, if it is a text widget of GTK's:
    /// its input method sees a key only after the window's controllers.
    fn watch_composing(&mut self, focused: Option<&gtk::Widget>) {
        if self.composed_in.as_ref().map(|(widget, _)| widget) == focused {
            return;
        }
        if let Some((widget, handler)) = self.composed_in.take() {
            widget.disconnect(handler);
        }
        self.composes.set(false);
        let Some(focused) = focused else { return };
        let composes = Rc::clone(&self.composes);
        let handler = if let Some(text) = focused.downcast_ref::<gtk::Text>() {
            text.connect_preedit_changed(crate::gtk::callbacks::callback!(
                "text preedit",
                None,
                || (),
                move |_, preedit| composes.set(!preedit.is_empty())
            ))
        } else if let Some(view) = focused.downcast_ref::<gtk::TextView>() {
            view.connect_preedit_changed(crate::gtk::callbacks::callback!(
                "text view preedit",
                None,
                || (),
                move |_, preedit| composes.set(!preedit.is_empty())
            ))
        } else {
            return;
        };
        self.composed_in = Some((focused.clone(), handler));
    }
}

/// Installs a window's controllers on `host`: its `GtkWindow`, or — for a
/// root embedded in a host application's widget tree — the root itself,
/// which then hears the input that reaches it there.
pub(crate) fn attach(
    host: &gtk::Widget,
    root: &super::layout_widget::RnLayout,
    id: WindowId,
) -> InputState {
    let window = host;
    let mut state = InputState::default();

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let display = WidgetExt::display(window);
    keys.connect_key_pressed(crate::gtk::callbacks::callback!(
        "key pressed",
        Some(id),
        || glib::Propagation::Proceed,
        move |controller, keyval, keycode, modifier| {
            let time = controller.current_event_time();
            let repeated = DOWN.with(|down| down.borrow_mut().pressed(keycode, time));
            if hears(keycode, Some(id), repeated) {
                return glib::Propagation::Stop;
            }
            // The input method's own, as on Windows and in a browser: Escape
            // ends what is being composed, not the dialog it is composed in.
            if answer(id, |registry| Ok(registry.composes(id))) == Some(true) {
                return glib::Propagation::Proceed;
            }
            let group = controller
                .current_event()
                .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
                .map_or(0, |event| event.layout());
            let key = keys::key_code(keyval, keys::unshifted(&display, keycode, group));
            let held = keys::modifiers(modifier);
            if key == KeyCode::Tab {
                // GTK's own focus traversal, unless the focus is nowhere.
                let plain = !(held.ctrl || held.alt || held.meta);
                let moved =
                    plain && answer(id, |registry| Ok(registry.tab(id, held.shift))) == Some(true);
                return if moved { glib::Propagation::Stop } else { glib::Propagation::Proceed };
            }
            let modifier = controller
                .current_event()
                .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
                .is_some_and(|event| event.is_modifier());
            if !modifier {
                // It reached no input method: it edits the text, or moves
                // the caret.
                answer(id, |registry| {
                    registry.caret_moves(id);
                    Ok(())
                });
            }
            if key == KeyCode::Enter {
                // What it submits holds the number that was typed.
                let root = controller.widget().and_then(|widget| widget.root());
                super::rendering::number::done(root.and_then(|root| root.focus()));
            }
            let shortcut = answer(id, |registry| registry.shortcut(id, key, held, repeated));
            if shortcut.unwrap_or(false) {
                return glib::Propagation::Stop;
            }
            if answer(id, |registry| registry.group_key(id, key, held, repeated)).unwrap_or(false) {
                return glib::Propagation::Stop;
            }
            let stroke = Stroke::press(repeated);
            post(Work::Key { window: id, key, modifiers: held, stroke });
            // As on Windows: what the key types is told as well, whatever the
            // focused control does with it.
            let types = keyval.to_unicode().filter(|typed| !typed.is_control());
            if let Some(typed) = types.filter(|_| !(held.ctrl || held.alt || held.meta))
                && let Some(Some(target)) =
                    answer(id, |registry| Ok(registry.types(id).then(|| registry.focused_node(id))))
            {
                let composition = Composition::Committed { text: typed.to_string() };
                post(Work::Composition { window: id, target, composition });
            }
            // Once for each press, as on every host: a button of GTK's would
            // click again every 250 ms.
            if repeated
                && acts(key)
                && answer(id, |registry| Ok(registry.key_acts(id))) == Some(true)
            {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    ));
    keys.connect_key_released(crate::gtk::callbacks::callback!(
        "key released",
        Some(id),
        || (),
        move |controller, keyval, keycode, modifier| {
            DOWN.with(|down| down.borrow_mut().released(keycode));
            // Pressed in what was open over the window until then.
            if HEARD.with_borrow_mut(|heard| heard.remove(&keycode)) != Some(Some(id)) {
                return;
            }
            released(controller, id, (keyval, keycode, modifier));
        }
    ));
    window.add_controller(keys.clone());
    state.key_controller = Some(keys);

    let pointer = gtk::EventControllerLegacy::new();
    pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
    let origin = root.clone();
    pointer.connect_event(crate::gtk::callbacks::callback!(
        "pointer event",
        Some(id),
        || glib::Propagation::Proceed,
        move |controller, event| {
            // The surface the event's coordinates are in: the window's, wherever
            // the host put the root.
            let Some(native) = controller.widget().and_then(|widget| widget.native()) else {
                return glib::Propagation::Proceed;
            };
            pointer::legacy_event(id, &native, &origin, event)
        }
    ));
    window.add_controller(pointer);

    // Focus moves within the toplevel the root is in (the host's, when
    // embedded), known once the root is realized.
    if let Some(toplevel) = window.downcast_ref::<gtk::Window>() {
        toplevel.connect_focus_widget_notify(crate::gtk::callbacks::callback!(
            "connect_focus_widget_notify",
            None,
            || (),
            move |window| {
                hear_opened(window);
                post(Work::FocusChanged(id));
            }
        ));
    } else {
        // One toplevel is listened to at a time: a host may move the
        // root to another window, and realizes it again when it does.
        let heard = RefCell::new(None::<(gtk::Window, glib::SignalHandlerId)>);
        window.connect_realize(crate::gtk::callbacks::callback!(
            "root realize",
            Some(id),
            || (),
            move |widget| {
                if let Some((last, handler)) = heard.take() {
                    last.disconnect(handler);
                }
                if let Some(toplevel) = widget.root().and_downcast::<gtk::Window>() {
                    let handler =
                        toplevel.connect_focus_widget_notify(crate::gtk::callbacks::callback!(
                            "connect_focus_widget_notify",
                            None,
                            || (),
                            move |window| {
                                hear_opened(window);
                                post(Work::FocusChanged(id));
                            }
                        ));
                    heard.replace(Some((toplevel, handler)));
                }
            }
        ));
    }

    let clipboard = window.clipboard();
    let handler = clipboard.connect_changed(crate::gtk::callbacks::callback!(
        "connect_changed",
        None,
        || (),
        move |_| post(Work::Event(id, Event::ClipboardChanged { window: id }))
    ));
    state.clipboard = Some((clipboard, handler));
    state
}

/// An input method for `node` in window `id`, reporting what it says of it as
/// it says it: core makes the sessions of it (`Composition`'s contract).
/// Committed text is a step like any other; with no session it is typing.
fn input_method(
    id: WindowId,
    client: Option<&gtk::Widget>,
    node: Option<NodeId>,
    typed: &Rc<RefCell<typed::Typed>>,
) -> gtk::IMContext {
    let im = gtk::IMMulticontext::new();
    im.set_client_widget(client);
    hear(im.upcast_ref(), id, node, typed);
    im.upcast()
}

/// Reports what `im` says of `node`, and tells it what it typed there.
fn hear(
    im: &gtk::IMContext,
    id: WindowId,
    node: Option<NodeId>,
    typed: &Rc<RefCell<typed::Typed>>,
) {
    let step = move |composition| {
        post(Work::Composition { window: id, target: node, composition });
    };
    let committed = Rc::clone(typed);
    im.connect_commit(crate::gtk::callbacks::callback!(
        "connect_commit",
        None,
        || (),
        move |_, text| {
            committed.borrow_mut().keep(text);
            step(Composition::Committed { text: text.to_owned() });
        }
    ));
    let asked = Rc::clone(typed);
    im.connect_retrieve_surrounding(crate::gtk::callbacks::callback!(
        "retrieve surrounding",
        Some(id),
        || false,
        move |im| {
            let Some(text) = asked.borrow().text().map(str::to_owned) else { return false };
            let caret = i32::try_from(text.len()).unwrap_or(0);
            im.set_surrounding_with_selection(&text, caret, caret);
            true
        }
    ));
    let typed = Rc::clone(typed);
    im.connect_delete_surrounding(crate::gtk::callbacks::callback!(
        "delete surrounding",
        Some(id),
        || false,
        move |im, offset, chars| delete(im, id, node, &typed, (offset, chars))
    ));
    im.connect_preedit_start(crate::gtk::callbacks::callback!(
        "connect_preedit_start",
        None,
        || (),
        move |_| step(Composition::Started)
    ));
    im.connect_preedit_changed(crate::gtk::callbacks::callback!(
        "preedit changed",
        Some(id),
        || (),
        move |im| {
            let (text, _, cursor) = im.preedit_string();
            let cursor = usize::try_from(cursor.max(0)).unwrap_or(0);
            step(Composition::Updated { text: text.to_string(), cursor });
        }
    ));
    im.connect_preedit_end(crate::gtk::callbacks::callback!(
        "connect_preedit_end",
        None,
        || (),
        move |_| step(Composition::Cancelled)
    ));
}

/// `im` deletes the `chars` characters from `offset` on, counted from the
/// caret in `node`; whether it may ([`typed::Typed::delete`]).
fn delete(
    im: &gtk::IMContext,
    window: WindowId,
    node: Option<NodeId>,
    typed: &RefCell<typed::Typed>,
    (offset, chars): (i32, i32),
) -> bool {
    let step = |composition| post(Work::Composition { window, target: node, composition });
    let Some(typed::Deletion { characters, left }) = typed.borrow_mut().delete(offset, chars)
    else {
        return false;
    };
    // What is being composed stands between that and the caret.
    let (composed, _, cursor) = im.preedit_string();
    if !composed.is_empty() {
        step(Composition::Cancelled);
    }
    post(Work::Deletion { window, target: node, characters });
    if !left.is_empty() {
        step(Composition::Committed { text: left });
    }
    if !composed.is_empty() {
        let cursor = usize::try_from(cursor.max(0)).unwrap_or(0);
        step(Composition::Updated { text: composed.to_string(), cursor });
    }
    true
}

/// Whether `node` is a text input the application draws: no control of GTK's,
/// which has an input method of its own or no use for one.
fn draws_text(snapshot: &TreeSnapshot, node: Option<NodeId>) -> bool {
    node.and_then(|node| snapshot.get(node)).is_some_and(|node| {
        !matches!(node.kind, NodeKind::TextInput | NodeKind::Control)
            && node.accessibility.role() == rustnative_core::AccessibilityRole::TextInput
    })
}

/// Whether `node` is one whose text can be changed.
fn takes_text(snapshot: &TreeSnapshot, node: Option<NodeId>) -> bool {
    draws_text(snapshot, node)
        && node
            .and_then(|node| snapshot.get(node))
            .is_some_and(|node| !node.accessibility.is_read_only())
}

thread_local! {
    /// Of every window: the Enter that opens a dialog's window is held on there.
    static DOWN: RefCell<KeyDown> = const { RefCell::new(KeyDown(None)) };
}

thread_local! {
    /// Who heard each key that is down pressed last: a window, or something
    /// open over one ([`hear_opened`]).
    static HEARD: RefCell<HashMap<u32, Option<WindowId>>> = RefCell::default();
}

/// Notes that `by` hears a press of `key`. Returns whether it is to leave it
/// alone: the key closed a list, a calendar or a menu, and is held on.
fn hears(key: u32, by: Option<WindowId>, repeated: bool) -> bool {
    HEARD.with_borrow_mut(|heard| match heard.get(&key) {
        Some(None) if repeated => by.is_some(),
        // It opened the list, and is the window's until it is let go.
        Some(Some(_)) if repeated && by.is_none() => false,
        _ => {
            heard.insert(key, by);
            false
        }
    })
}

/// Tells `window` that the key it heard pressed, a `keyval` of the key
/// `keycode`, was let go, as `controller` hears.
fn released(
    controller: &gtk::EventControllerKey,
    window: WindowId,
    (keyval, keycode, modifier): (gtk::gdk::Key, u32, gtk::gdk::ModifierType),
) {
    let Some(widget) = controller.widget() else { return };
    let group = controller
        .current_event()
        .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
        .map_or(0, |event| event.layout());
    let unshifted = keys::unshifted(&WidgetExt::display(&widget), keycode, group);
    let key = keys::key_code(keyval, unshifted);
    if key != KeyCode::Tab {
        let modifiers = keys::modifiers(modifier);
        post(Work::Key { window, key, modifiers, stroke: Stroke::Released });
    }
}

/// Whether `key` presses a button, checks a box, opens a list.
const fn acts(key: KeyCode) -> bool {
    matches!(key, KeyCode::Enter | KeyCode::Space)
}

/// The name of the controller of [`hear_opened`].
const OPENED: &str = "rustnative-opened";

/// Listens to the keys of what is open over `window` and has its keyboard: a
/// drop-down's list, a calendar, a menu. GTK gives them to that alone, so the
/// window would take a key that closed it and is held on for a new press, and
/// would hear the release of one it never heard pressed.
fn hear_opened(window: &gtk::Window) {
    let focus = gtk::prelude::GtkWindowExt::focus(window);
    let popover = focus.and_then(|focus| focus.ancestor(gtk::Popover::static_type()));
    // One that does not take the keyboard for itself leaves it to the window.
    let Some(popover) = popover.and_downcast::<gtk::Popover>().filter(gtk::Popover::is_autohide)
    else {
        return;
    };
    let controllers = popover.observe_controllers();
    let listened = controllers.into_iter().flatten().any(|controller| {
        controller
            .downcast::<gtk::EventController>()
            .is_ok_and(|controller| controller.name().as_deref() == Some(OPENED))
    });
    if listened {
        return;
    }
    let keys = gtk::EventControllerKey::new();
    keys.set_name(Some(OPENED));
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(crate::gtk::callbacks::callback!(
        "key pressed in what is open",
        None,
        || glib::Propagation::Proceed,
        move |controller, keyval, keycode, _| {
            let time = controller.current_event_time();
            let repeated = DOWN.with(|down| down.borrow_mut().pressed(keycode, time));
            hears(keycode, None, repeated);
            // Held on, the one that opened a list would choose from it.
            let opened =
                HEARD.with_borrow(|heard| heard.get(&keycode).is_some_and(Option::is_some));
            if repeated && opened && acts(keys::key_code(keyval, None)) {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    ));
    keys.connect_key_released(crate::gtk::callbacks::callback!(
        "key released in what is open",
        None,
        || (),
        |controller, keyval, keycode, modifier| {
            DOWN.with(|down| down.borrow_mut().released(keycode));
            // Pressed in the window, it opened this.
            if let Some(Some(window)) = HEARD.with_borrow_mut(|heard| heard.remove(&keycode)) {
                released(controller, window, (keyval, keycode, modifier));
            }
        }
    ));
    popover.add_controller(keys);
}

/// The key pressed last, and when, in milliseconds, until it is released. GTK
/// does not say that a press is a repeat of one that is held down.
#[derive(Debug, Default)]
struct KeyDown(Option<(u32, u32)>);

/// What was done with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stroke {
    Pressed,
    /// Pressed again by the system, as it is held down.
    Repeated,
    Released,
}

impl Stroke {
    const fn press(repeated: bool) -> Self {
        if repeated { Self::Repeated } else { Self::Pressed }
    }
}

impl KeyDown {
    /// Longer than any wait before a key begins to repeat. A press after it is
    /// a new one: the release went to another application's window.
    const FORGOTTEN: u32 = 2_500;

    /// Notes a press of `key` at `time`, 0 if that is not known; whether it
    /// repeats one.
    fn pressed(&mut self, key: u32, time: u32) -> bool {
        let last = self.0.replace((key, time));
        time != 0
            && last.is_some_and(|(down, at)| down == key && time.wrapping_sub(at) < Self::FORGOTTEN)
    }

    fn released(&mut self, key: u32) {
        self.0 = self.0.filter(|(down, _)| *down != key);
    }
}

impl InputState {
    /// Gives what is now focused, `node`, an input method of its own if it
    /// draws its text itself. Nothing else gets one: GTK's text widgets have
    /// theirs, and from a button, a tick box or a drawn control it would take
    /// the space bar. The last one goes with what it was composing; what it
    /// may still say names the node it was for, never the one focus moved to.
    fn change_input_method(&mut self, id: WindowId, node: Option<NodeId>, snapshot: &TreeSnapshot) {
        let Some(controller) = &self.key_controller else { return };
        // What the last one still says is kept for nobody. Whether text is
        // taken is known before the new one first asks.
        let takes_text = takes_text(snapshot, node);
        self.typed = Rc::new(RefCell::new(typed::Typed::new(takes_text)));
        let next = draws_text(snapshot, node)
            .then(|| input_method(id, controller.widget().as_ref(), node, &self.typed));
        controller.set_im_context(next.as_ref().filter(|_| takes_text));
        if let Some(im) = &next {
            im.focus_in();
        }
        if let Some(last) = std::mem::replace(&mut self.im, next) {
            last.focus_out();
            last.set_client_widget(None::<&gtk::Widget>);
        }
    }

    /// Takes `im` for the focused node's, in place of the desktop's.
    #[cfg(test)]
    pub(crate) fn take_input_method(
        &mut self,
        id: WindowId,
        im: gtk::IMContext,
        snapshot: &TreeSnapshot,
    ) {
        let takes_text = takes_text(snapshot, self.focused);
        self.typed = Rc::new(RefCell::new(typed::Typed::new(takes_text)));
        hear(&im, id, self.focused, &self.typed);
        self.im = Some(im);
    }

    /// The caret may be about to move, by a key or a press: what was typed is
    /// no longer what is before it.
    pub(super) fn caret_moves(&mut self) {
        self.typing.caret_moves();
        self.typed.borrow_mut().start_again();
    }

    /// A render has changed `snapshot`: a target that changed its text by
    /// itself has another before its caret than what was typed. A node that
    /// takes no text is asked for none, which may be long; and while it is
    /// read-only, its input method is given no keys.
    pub(crate) fn rendered(&mut self, id: WindowId, snapshot: &TreeSnapshot) {
        if self.im.is_some() != draws_text(snapshot, self.focused) {
            self.change_input_method(id, self.focused, snapshot);
        }
        let takes_text = takes_text(snapshot, self.focused);
        if let Some(controller) = &self.key_controller
            && controller.im_context().is_some() != takes_text
        {
            controller.set_im_context(self.im.as_ref().filter(|_| takes_text));
        }
        let changed = self.typing.changed(snapshot, self.focused.filter(|_| takes_text));
        let mut typed = self.typed.borrow_mut();
        typed.takes_text(takes_text);
        if changed {
            typed.start_again();
        }
    }
}

/// What has the keyboard in the toplevel `root` is in. GTK may name a widget
/// that has left the window until it handles the next event; that is none.
fn focus_widget(root: &impl IsA<gtk::Widget>) -> Option<gtk::Widget> {
    let toplevel = root.root()?;
    RootExt::focus(&toplevel).filter(|focus| focus.root().as_ref() == Some(&toplevel))
}

impl WindowRuntime {
    /// Has the window answer, or not while a dialog is open over it.
    ///
    /// GTK takes the keyboard from a widget that stops answering and does not
    /// give it back, so what had it is remembered here. What is gone, disabled
    /// or hidden by then is not given it, and Tab goes on as after any focused
    /// widget that is. (Nothing takes the keyboard in between: GTK gives none
    /// to a widget that does not answer.)
    pub(crate) fn set_answering(&mut self, answering: bool) {
        let Some(window) = self.window.clone() else { return };
        // A second dialog finds the window without the keyboard already.
        if !answering && window.is_sensitive() {
            self.input.kept = self.keyboard();
        }
        window.set_sensitive(answering);
        if !answering {
            return;
        }
        let Some(kept) = self.input.kept.take() else { return };
        let registry = &self.renderer.registry;
        let usable = registry
            .get(kept.node)
            .is_some_and(|object| object.widget.is_sensitive() && object.widget.is_mapped());
        if usable {
            kept.restore_behind(registry, &self.root);
        } else {
            self.input.focus_place.follow(&self.renderer.snapshot, None);
        }
    }

    /// Where the keyboard is. While a menu has it, that is where it was when
    /// the menu was opened.
    fn keyboard(&self) -> Option<Focus> {
        let registry = &self.renderer.registry;
        Focus::at(registry, focus_widget(&self.root)?)
            .or_else(|| Focus::at(registry, self.input.focused_widget.upgrade()?))
    }

    /// Notes where the keyboard is after a render, which also follows every
    /// change of the focus that a node hears of.
    pub(crate) fn follow_focus(&mut self) {
        let focused = focus_widget(&self.root)
            .and_then(|widget| self.renderer.registry.node_for_widget(&widget))
            .or(self.input.focused);
        let kept = self.input.kept.as_ref().map(|kept| kept.node);
        self.input.focus_place.follow(&self.renderer.snapshot, focused.or(kept));
        let removed = focused.is_some_and(|node| !self.renderer.snapshot.contains(node));
        if let Some(window) = self.window.as_ref().filter(|_| removed) {
            // GTK plans to give the keyboard to another widget once the window
            // is drawn, the first it finds. Asked for one that is there, it
            // forgets that; then the focus is nowhere, as on every backend,
            // and Tab goes on from here ([`WindowRegistry::tab`]).
            RootExt::set_focus(window, Some(&self.root));
            RootExt::set_focus(window, None::<&gtk::Widget>);
        }
    }
}

impl WindowRegistry {
    /// Tab where GTK's own way is not the portable rule's
    /// ([`rustnative_core::TreeSnapshot::next_focus`]). With the focus
    /// nowhere, as after the focused node was removed, GTK would start over at
    /// the window's first widget. And the tabs of a tab list or the buttons of
    /// a toolbar are a stop each to it, where they are one together. Whether it
    /// moved the focus; if not, GTK's own traversal does.
    pub(crate) fn tab(&mut self, window: WindowId, backwards: bool) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let renderer = &runtime.renderer;
        let grouped = |id: NodeId| {
            let node = renderer.snapshot.get(id);
            // GTK knows a radio button's group.
            node.is_some_and(|node| node.kind == NodeKind::Button)
                && renderer.snapshot.is_in_group(id)
        };
        let focus = focus_widget(&runtime.root);
        let from = focus.as_ref().and_then(|focus| renderer.registry.node_for_widget(focus));
        // Between the parts of one control, as a date picker's, GTK goes.
        let whole = focus.as_ref().is_none_or(|focus| {
            let own = from.and_then(|from| renderer.registry.get(from));
            own.is_some_and(|own| own.widget == *focus) || focus.is::<gtk::Text>()
        });
        if !whole {
            return false;
        }
        let next = renderer.snapshot.next_focus(
            &runtime.input.focus_place,
            backwards,
            |node| renderer.registry.get(node.id).is_some(),
            |node| renderer.in_view(node.id),
        );
        if focus.is_some() && ![from, next].into_iter().flatten().any(grouped) {
            return false;
        }
        let Some(object) = next.and_then(|next| renderer.registry.get(next)) else { return false };
        let direction = if backwards {
            gtk::DirectionType::TabBackward
        } else {
            gtk::DirectionType::TabForward
        };
        let moved = object.widget.grab_focus() || object.widget.child_focus(direction);
        // As GTK does when Tab moves it.
        if let Some(toplevel) = runtime.root.root().and_downcast::<gtk::Window>() {
            GtkWindowExt::set_focus_visible(&toplevel, moved);
        }
        moved
    }

    /// The node with the keyboard.
    fn focused_node(&self, window: WindowId) -> Option<NodeId> {
        let runtime = self.windows.get(&window)?;
        runtime.renderer.registry.node_for_widget(&focus_widget(&runtime.root)?)
    }

    /// Where `key`, pressed on `focused`, goes among the radio buttons, tabs
    /// or tools beside it, and what chooses it.
    fn next_in_group(
        &self,
        window: WindowId,
        focused: NodeId,
        key: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<(NodeId, gtk::Widget, Option<Event>)> {
        let direction = self.with_application(|application| application.layout_direction(window));
        let renderer = &self.windows.get(&window)?.renderer;
        let (next, chosen) = renderer.snapshot.next_in_group(
            focused,
            key,
            modifiers,
            direction,
            |node| renderer.registry.get(node.id).is_some(),
            |node| renderer.in_view(node.id),
        )?;
        Some((next, renderer.registry.get(next)?.widget.clone(), chosen))
    }

    /// Whether `key`, pressed on `focused`, is an arrow key that goes among
    /// radio buttons, tabs or tools, or that finds no other radio button where
    /// a virtual list has them: GTK would go on to one that nobody sees, and
    /// choose it.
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
            matches!(node.control, Some(rustnative_core::Control::Radio { .. }))
                && arrows.contains(&key)
                && modifiers == KeyModifiers::default()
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
    /// what the focus does there
    /// ([`rustnative_core::TreeSnapshot::next_in_group`]). On a row that its
    /// component goes on from
    /// ([`rustnative_core::TreeSnapshot::goes_along_rows`]) it tells the
    /// component alone. Whether the key was
    /// one.
    pub(crate) fn group_key(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        repeated: bool,
    ) -> Result<bool, crate::Error> {
        let stroke = Stroke::press(repeated);
        let Some(pressed_on) = self.focused_node(window) else { return Ok(false) };
        // The component goes along its rows itself. GTK would move the focus,
        // or scroll, before it heard of the key.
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
        // Asked now: what the component did may have changed it, or taken
        // the keyboard elsewhere, as to a dialog. (GTK leaves it on a button
        // that was hidden until later.)
        if self.focused_node(window) != Some(pressed_on)
            || self.with_application(|application| application.has_dialog(window))
        {
            return Ok(true);
        }
        let next = self.next_in_group(window, pressed_on, key, modifiers);
        if let Some((node, next, chosen)) = next.filter(|(_, next, _)| next.grab_focus()) {
            // As GTK does when a key moves it.
            if let Some(toplevel) = next.root().and_downcast::<gtk::Window>() {
                GtkWindowExt::set_focus_visible(&toplevel, true);
            }
            // Told now, and not after this key as other moves of the focus
            // are: nothing is chosen behind a dialog that is opened on it.
            // (GTK takes a radio button there out of use itself. A tab's click
            // would reach the component.)
            self.focus_changed(window)?;
            if self.with_application(|application| application.has_dialog(window)) {
                return Ok(true);
            }
            // GTK reports a radio button's choice as any. It would show one
            // that the core refuses; and one that is gone, or is another
            // node's by now, turns off the chosen one, whose group it is in.
            if let Some(radio) = next.downcast_ref::<gtk::CheckButton>() {
                let read_only = radio.has_css_class(super::rendering::controls::READ_ONLY);
                let runtime = self.windows.get(&window);
                let now = runtime.and_then(|runtime| runtime.renderer.widget(node));
                let there = now == Some(&next) && radio.is_sensitive() && radio.is_visible();
                if there && !read_only {
                    radio.set_active(true);
                }
            } else if let Some(chosen) = chosen {
                self.dispatch(window, chosen)?;
            }
        }
        Ok(true)
    }

    /// [`InputState::caret_moves`], in `window`.
    pub(crate) fn caret_moves(&mut self, window: WindowId) {
        if let Some(runtime) = self.windows.get_mut(&window) {
            runtime.input.caret_moves();
        }
    }

    /// Whether the component is told what a key pressed now types: not where
    /// one of GTK's own texts has it. For a text control core would drop it,
    /// after a dispatch for each letter; for a text in a foreign widget it
    /// would not, as it knows of none there. (A key that an input method took
    /// is none here.)
    fn types(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|runtime| !runtime.input.native_text)
    }

    /// An input method said `event` of its text: what it changes, all of it
    /// rendered here, is typed ([`rustnative_core::reconcile::Typing`]).
    fn typed(&mut self, window: WindowId, event: Event) -> Result<(), crate::Error> {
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
    pub(crate) fn composition(
        &mut self,
        window: WindowId,
        target: Option<NodeId>,
        composition: Composition,
    ) -> Result<(), crate::Error> {
        self.typed(window, Event::Composition { target, composition })
    }

    /// An input method deleted `characters` before the caret of `target`: one
    /// press of the key each, as a component has no other word for it. Core
    /// drops a step of composing where the focus is not; a key is ours to
    /// drop.
    pub(crate) fn deletion(
        &mut self,
        window: WindowId,
        target: Option<NodeId>,
        characters: usize,
    ) -> Result<(), crate::Error> {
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

    /// Whether what has the keyboard in `window` is a control that a key acts
    /// on, not a text that it writes in, nor a foreign object, whose keys are
    /// its own.
    fn key_acts(&self, window: WindowId) -> bool {
        let Some(runtime) = self.windows.get(&window) else { return false };
        let Some(focus) = focus_widget(&runtime.root) else { return false };
        let node = runtime.renderer.registry.node_for_widget(&focus);
        let ours = node
            .and_then(|node| runtime.renderer.snapshot.get(node))
            .is_some_and(|node| node.foreign.is_none());
        ours && !focus.is::<gtk::Text>() && !focus.is::<gtk::TextView>()
    }

    /// Whether a text widget of GTK's is composing in `window`.
    pub(crate) fn composes(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|runtime| runtime.input.composes.get())
    }

    /// Offers a key press, or one that is `repeated` as the key is held down,
    /// to the window's command shortcuts; whether one took it.
    pub(crate) fn shortcut(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        repeated: bool,
    ) -> Result<bool, crate::Error> {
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

    /// A key reached the window (and was not a shortcut).
    pub(crate) fn key(
        &mut self,
        window: WindowId,
        key: KeyCode,
        modifiers: KeyModifiers,
        stroke: Stroke,
    ) -> Result<(), crate::Error> {
        let target = self.windows.get(&window).and_then(|runtime| runtime.input.focused);
        if stroke == Stroke::Released {
            return self.dispatch(window, Event::KeyUp { target, key, modifiers });
        }
        let repeated = stroke == Stroke::Repeated;
        self.dispatch(window, Event::KeyDown { target, key, modifiers, repeated })?;
        if let Some(shortcut) = clipboard_shortcut(key, modifiers) {
            self.clipboard_shortcut(window, target, shortcut)?;
        }
        Ok(())
    }

    /// Reports a focus change as the portable events, and switches the
    /// input method to match what now has focus.
    pub(crate) fn focus_changed(&mut self, window: WindowId) -> Result<(), crate::Error> {
        let Some(runtime) = self.windows.get_mut(&window) else { return Ok(()) };
        // The toplevel the root is in: this window's, or an embedding host's.
        let focus_widget = runtime.root.root().and_then(|toplevel| RootExt::focus(&toplevel));
        // A menu takes the window's focus while it is open and gives it
        // back. The person is still working in the node they opened it
        // from, and that is where the chosen command goes (L3 RP8).
        let in_menu = focus_widget.as_ref().is_some_and(|widget| {
            [gtk::PopoverMenuBar::static_type(), gtk::PopoverMenu::static_type()]
                .into_iter()
                .any(|menu| widget.type_().is_a(menu) || widget.ancestor(menu).is_some())
        });
        if in_menu {
            return Ok(());
        }
        let next = focus_widget
            .as_ref()
            .and_then(|widget| runtime.renderer.registry.node_for_widget(widget));
        runtime.input.focused_widget.set(focus_widget.as_ref().filter(|_| next.is_some()));
        let native_text = focus_widget.as_ref().is_some_and(|widget| {
            widget.is::<gtk::Text>()
                || widget.is::<gtk::TextView>()
                || widget.is::<gtk::Entry>()
                || widget.is::<gtk::PasswordEntry>()
                || widget.is::<gtk::SpinButton>()
        });
        // A date picker owns its input too (`Composition`), though what has
        // the focus is a button.
        let native_text = native_text
            || next.and_then(|node| runtime.renderer.snapshot.get(node)).is_some_and(|node| {
                matches!(node.control, Some(rustnative_core::Control::DatePicker { .. }))
            });
        runtime.input.watch_composing(focus_widget.as_ref());
        let previous = std::mem::replace(&mut runtime.input.focused, next);
        runtime.input.native_text = native_text;
        if previous != next {
            runtime.input.change_input_method(window, next, &runtime.renderer.snapshot);
        }
        place_caret(runtime);
        if previous == next {
            return Ok(());
        }
        if let Some(previous) = previous {
            self.dispatch(window, Event::FocusLost { target: previous })?;
        }
        if let Some(next) = next {
            self.dispatch(window, Event::FocusGained { target: next })?;
        }
        Ok(())
    }

    /// Applies the pointer-capture, drag-feedback and caret requests
    /// components made during the dispatch that just finished.
    pub(crate) fn apply_input_requests(&mut self, window: WindowId) {
        let requests = self.with_application(|application| application.take_input_requests(window));
        let Some(runtime) = self.windows.get_mut(&window) else { return };
        let mut focus = None;
        for request in requests {
            match request {
                InputRequest::SetDropEffect(effect) => runtime.input.drop_effect = effect,
                // A node focus has left has no input method any more.
                InputRequest::EndComposition { node }
                    if node == runtime.input.focused && runtime.input.im.is_some() =>
                {
                    runtime.input.change_input_method(window, node, &runtime.renderer.snapshot);
                }
                InputRequest::SetCaretArea { node, area } => {
                    if runtime.renderer.snapshot.contains(node) {
                        runtime.input.carets.insert(node, area);
                    }
                }
                InputRequest::Focus { node, from } => focus = Some((node, from)),
                other => pointer::apply_request(runtime, other),
            }
        }
        place_caret(runtime);
        if let Some((node, from)) = focus {
            self.give_focus(window, node, from);
        }
    }

    /// Gives `node` the keyboard, as a component asked when it was at `from`
    /// ([`InputRequest::Focus`]), unless the person has gone elsewhere since.
    /// The component is told as of any move of the focus. A window that is
    /// not active stays where it is: GTK keeps the focus for when it is.
    fn give_focus(&self, window: WindowId, node: NodeId, from: Option<NodeId>) {
        if self.focused_node(window) != from {
            return;
        }
        let runtime = self.windows.get(&window);
        let widget = runtime.and_then(|runtime| runtime.renderer.widget(node));
        if let Some(widget) = widget.filter(|widget| widget.grab_focus())
            && let Some(toplevel) = widget.root().and_downcast::<gtk::Window>()
        {
            // As GTK does when a key moves it.
            GtkWindowExt::set_focus_visible(&toplevel, true);
        }
    }

    fn clipboard_shortcut(
        &mut self,
        window: WindowId,
        target: Option<NodeId>,
        shortcut: ClipboardShortcut,
    ) -> Result<(), crate::Error> {
        let action = match shortcut {
            ClipboardShortcut::Copy => ClipboardAction::Copy,
            ClipboardShortcut::Cut => ClipboardAction::Cut,
            ClipboardShortcut::Paste => {
                // GDK reads the clipboard asynchronously; the paste is
                // reported with its text once it has arrived.
                let Some(clipboard) =
                    self.windows.get(&window).map(|runtime| runtime.root.clipboard())
                else {
                    return Ok(());
                };
                // Reported once: by the read, or by its time limit when the
                // clipboard's owner never answers (review A15).
                let unread = std::rc::Rc::new(std::cell::Cell::new(Some(target)));
                let waited = std::rc::Rc::clone(&unread);
                clipboard.read_text_async(
                    gtk::gio::Cancellable::NONE,
                    crate::gtk::callbacks::callback!(
                        "clipboard read",
                        Some(window),
                        || (),
                        move |text| {
                            if let Some(target) = unread.take() {
                                let action = pasted(text);
                                post(Work::Event(window, Event::Clipboard { target, action }));
                            }
                        }
                    ),
                );
                glib::timeout_add_local_once(
                    crate::services::clipboard::READ_LIMIT,
                    crate::gtk::callbacks::callback!(
                        "clipboard read limit",
                        Some(window),
                        || (),
                        move || {
                            if let Some(target) = waited.take() {
                                let action = ClipboardAction::PasteFailed;
                                post(Work::Event(window, Event::Clipboard { target, action }));
                            }
                        }
                    ),
                );
                return Ok(());
            }
        };
        self.dispatch(window, Event::Clipboard { target, action })
    }
}

/// What a read of the clipboard's text means: GDK answers a clipboard that
/// holds no text with `NotSupported`; any other error is a failed read.
fn pasted(read: Result<Option<glib::GString>, glib::Error>) -> ClipboardAction {
    match read {
        Ok(text) => ClipboardAction::Paste { text: text.map(|text| text.to_string()) },
        Err(error) if error.matches(gtk::gio::IOErrorEnum::NotSupported) => {
            ClipboardAction::Paste { text: None }
        }
        Err(_) => ClipboardAction::PasteFailed,
    }
}

/// Tells the input method where the focused node's caret is, so its
/// candidates open beside it: where the node said
/// ([`InputRequest::SetCaretArea`]), or its corner. Runs after every change,
/// as a render or a scroll moves the node, and says only what is new.
fn place_caret(runtime: &mut WindowRuntime) {
    let Some(im) = &runtime.input.im else { return };
    let Some(node) = runtime.input.focused else { return };
    let client = runtime.input.key_controller.as_ref().and_then(EventControllerExt::widget);
    let (Some(client), Some(widget)) = (client, runtime.renderer.widget(node)) else { return };
    let area = runtime.input.carets.get(&node).copied().unwrap_or(Rect::new(0, 0, 0, 0));
    let corner = crate::gtk::point(f64::from(area.x), f64::from(area.y));
    let Some(corner) = widget.compute_point(&client, &corner) else { return };
    let (x, y) = crate::gtk::pixel(corner);
    let place = gtk::gdk::Rectangle::new(x, y, area.width, area.height);
    // Another context has been told nothing yet.
    let told = Some((im.clone(), place));
    if runtime.input.caret_told != told {
        im.set_cursor_location(&place);
        runtime.input.caret_told = told;
    }
}

/// The clipboard operation a key press performs: Ctrl+C/X/V, and the CUA
/// equivalents (Ctrl+Insert, Shift+Delete, Shift+Insert) GTK's own text
/// widgets also honour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardShortcut {
    Copy,
    Cut,
    Paste,
}

pub(crate) fn clipboard_shortcut(
    key: KeyCode,
    modifiers: KeyModifiers,
) -> Option<ClipboardShortcut> {
    let only_ctrl = modifiers.ctrl && !modifiers.shift && !modifiers.alt && !modifiers.meta;
    let only_shift = modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.meta;
    match key {
        KeyCode::Character('C') | KeyCode::Insert if only_ctrl => Some(ClipboardShortcut::Copy),
        KeyCode::Character('X') if only_ctrl => Some(ClipboardShortcut::Cut),
        KeyCode::Delete if only_shift => Some(ClipboardShortcut::Cut),
        KeyCode::Character('V') if only_ctrl => Some(ClipboardShortcut::Paste),
        KeyCode::Insert if only_shift => Some(ClipboardShortcut::Paste),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_is_held_down_repeats_until_it_is_released() {
        let (enter, other) = (36, 54);
        let mut down = KeyDown::default();
        assert!(!down.pressed(enter, 1_000));
        assert!(down.pressed(enter, 1_500) && down.pressed(enter, 1_530));
        down.released(other);
        assert!(down.pressed(enter, 1_560));
        down.released(enter);
        assert!(!down.pressed(enter, 1_600), "pressed again");
        assert!(!down.pressed(other, 1_610) && !down.pressed(enter, 1_620));
        assert!(!down.pressed(enter, 9_000), "its release went to another application");
        assert!(!down.pressed(enter, 0), "a press with no time");
    }

    #[test]
    fn clipboard_shortcuts_include_the_cua_keys() {
        let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
        let shift = KeyModifiers { shift: true, ..KeyModifiers::default() };
        assert_eq!(
            clipboard_shortcut(KeyCode::Character('C'), ctrl),
            Some(ClipboardShortcut::Copy)
        );
        assert_eq!(clipboard_shortcut(KeyCode::Insert, ctrl), Some(ClipboardShortcut::Copy));
        assert_eq!(clipboard_shortcut(KeyCode::Delete, shift), Some(ClipboardShortcut::Cut));
        assert_eq!(clipboard_shortcut(KeyCode::Insert, shift), Some(ClipboardShortcut::Paste));
        assert_eq!(clipboard_shortcut(KeyCode::Character('V'), shift), None);
    }

    // L6-F75
    #[test]
    fn a_clipboard_that_could_not_be_read_is_not_an_empty_one() {
        let failed = |kind| Err(glib::Error::new(kind, "no"));
        assert_eq!(pasted(failed(gtk::gio::IOErrorEnum::Closed)), ClipboardAction::PasteFailed);
        assert_eq!(
            pasted(failed(gtk::gio::IOErrorEnum::NotSupported)),
            ClipboardAction::Paste { text: None }
        );
        assert_eq!(pasted(Ok(Some("a".into()))), ClipboardAction::Paste { text: Some("a".into()) });
    }
}
