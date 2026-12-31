//! What a recording ([`crate::inspect::Recording`]) needs of a running
//! application: naming the node an event is for, and replaying what was
//! recorded into a window's tree.

use std::time::Duration;

use super::Application;
use crate::component::ComponentTree;
use crate::event::{Event, KeyCode};
use crate::identity::{NodeId, WindowId};
use crate::inspect::{
    NodeRef, REDACTED, RecordedEvent, RecordedInput, Recorder, Recording, ReplayError, event_name,
    types,
};
use crate::layout::Size;

impl NodeRef {
    fn of(tree: &ComponentTree, id: NodeId) -> Option<Self> {
        let path = tree.node_component_path(id)?;
        let component = path.strip_prefix(tree.root_path()).unwrap_or(&path).to_owned();
        Some(Self { component, key: id.local_key()? })
    }

    fn resolve(&self, tree: &ComponentTree) -> Result<NodeId, ReplayError> {
        tree.find_node(Some(&format!("{}{}", tree.root_path(), self.component)), &self.key)
            .ok_or_else(|| ReplayError::MissingNode(self.clone()))
    }
}

impl Recording {
    /// Replays the input into `window` of `app`, calling `between` with the
    /// time that passed before each input (a headless host advances its
    /// executor; a native one pumps). Unreplayable inputs are skipped.
    /// Returns how many inputs were replayed.
    ///
    /// # Errors
    ///
    /// The first input whose target is missing, or whose text was
    /// redacted.
    pub fn replay(
        &self,
        app: &mut Application,
        window: WindowId,
        mut between: impl FnMut(&mut Application, Duration),
    ) -> Result<usize, ReplayError> {
        let mut replayed = 0;
        let mut previous = 0;
        for input in &self.inputs {
            between(app, Duration::from_millis(input.at_ms.saturating_sub(previous)));
            previous = input.at_ms;
            let tree = app.components_for(window).ok_or(ReplayError::MissingWindow(window))?;
            let Some(event) = self.event(tree, window, &input.event)? else { continue };
            app.dispatch_to_window(window, event);
            replayed += 1;
        }
        between(app, Duration::ZERO);
        Ok(replayed)
    }

    /// The event `event` stands for in `window`, whose tree is `tree`, or
    /// `None` for an input this format does not replay — for a host that
    /// drives replay itself.
    ///
    /// # Errors
    ///
    /// The target is missing, or its text was redacted.
    pub fn event(
        &self,
        tree: &ComponentTree,
        window: WindowId,
        event: &RecordedEvent,
    ) -> Result<Option<Event>, ReplayError> {
        let optional =
            |node: &Option<NodeRef>| node.as_ref().map(|node| node.resolve(tree)).transpose();
        let text = |node: Option<&NodeRef>, text: &str| {
            if text == REDACTED && node.is_some_and(|node| self.is_redacted(&node.key)) {
                Err(ReplayError::Redacted(
                    node.cloned()
                        .unwrap_or(NodeRef { component: String::new(), key: String::new() }),
                ))
            } else {
                Ok(text.to_owned())
            }
        };
        Ok(Some(match event {
            RecordedEvent::Click { node } => Event::Click { target: node.resolve(tree)? },
            RecordedEvent::FocusGained { node } => {
                Event::FocusGained { target: node.resolve(tree)? }
            }
            RecordedEvent::FocusLost { node } => Event::FocusLost { target: node.resolve(tree)? },
            RecordedEvent::TextChanged { node, value } => {
                Event::TextChanged { target: node.resolve(tree)?, value: text(Some(node), value)? }
            }
            RecordedEvent::TextInput { node, text: typed } => {
                Event::TextInput { target: optional(node)?, text: text(node.as_ref(), typed)? }
            }
            RecordedEvent::KeyDown { node, key, modifiers, repeated } => Event::KeyDown {
                target: optional(node)?,
                key: *key,
                modifiers: *modifiers,
                repeated: *repeated,
            },
            RecordedEvent::KeyUp { node, key, modifiers } => {
                Event::KeyUp { target: optional(node)?, key: *key, modifiers: *modifiers }
            }
            RecordedEvent::Resized { width, height } => {
                Event::WindowResized { window, size: Size::new(*width, *height) }
            }
            RecordedEvent::Unreplayable { .. } => return Ok(None),
            RecordedEvent::Withheld { node, .. } => {
                return Err(ReplayError::Redacted(
                    node.clone()
                        .unwrap_or(NodeRef { component: String::new(), key: String::new() }),
                ));
            }
        }))
    }
}

impl Recorder {
    /// Records `event`, dispatched to a window whose tree is `tree`.
    pub(crate) fn record(&mut self, now: Duration, tree: &ComponentTree, event: &Event) {
        if self.inputs.len() >= self.limit {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let node = |id: &NodeId| NodeRef::of(tree, *id);
        let optional = |id: &Option<NodeId>| id.as_ref().and_then(node);
        let unreplayable = || RecordedEvent::Unreplayable { description: event_name(event) };
        // Asked only of what can carry text: it looks through the tree.
        let masked = match event {
            Event::TextChanged { target, .. } => tree.is_masked(*target),
            Event::TextInput { target, .. }
            | Event::Composition { target, .. }
            | Event::KeyDown { target, .. }
            | Event::KeyUp { target, .. } => target.is_some_and(|target| tree.is_masked(target)),
            _ => false,
        };
        let pressed = matches!(
            event,
            Event::KeyDown { target: Some(target), key: KeyCode::Space, .. }
            | Event::KeyUp { target: Some(target), key: KeyCode::Space, .. }
                if tree.is_pressed(*target)
        );
        let withheld = |node| RecordedEvent::Withheld { node, kind: event_name(event) };
        let recorded = match event {
            Event::TextChanged { target, .. } if masked => Some(withheld(node(target))),
            Event::TextInput { target, .. } if masked => Some(withheld(optional(target))),
            Event::Click { target } => node(target).map(|node| RecordedEvent::Click { node }),
            Event::FocusGained { target } => {
                node(target).map(|node| RecordedEvent::FocusGained { node })
            }
            Event::FocusLost { target } => {
                node(target).map(|node| RecordedEvent::FocusLost { node })
            }
            Event::TextChanged { target, value } => node(target).map(|node| {
                let value = self.redacted(Some(&node), value);
                RecordedEvent::TextChanged { node, value }
            }),
            Event::TextInput { target, text } => {
                let node = optional(target);
                let text = self.redacted(node.as_ref(), text);
                Some(RecordedEvent::TextInput { node, text })
            }
            // The change of text beside it says that something was typed, and
            // stops a replay. An accent takes a key more than a letter does,
            // and that key has a name on some hosts (Windows).
            Event::KeyDown { target: Some(target), key, modifiers, .. }
            | Event::KeyUp { target: Some(target), key, modifiers }
                if types(*key, *modifiers)
                    && tree.is_text_field(*target)
                    && (masked || !self.reveals(node(target).as_ref())) =>
            {
                return;
            }
            Event::KeyDown { target, key, modifiers, repeated } => {
                let press = Some(*repeated);
                match self.key(optional(target), *key, *modifiers, press, masked, pressed) {
                    None => return,
                    kept => kept,
                }
            }
            Event::KeyUp { target, key, modifiers } => {
                match self.key(optional(target), *key, *modifiers, None, masked, pressed) {
                    None => return,
                    kept => kept,
                }
            }
            // As a key without a name: how an accent is typed on some hosts. It
            // is heard by what takes raw text itself, and the text follows it.
            Event::Composition { target, .. }
                if masked || !self.reveals(optional(target).as_ref()) =>
            {
                return;
            }
            Event::WindowResized { size, .. } => {
                Some(RecordedEvent::Resized { width: size.width, height: size.height })
            }
            // A text field's native value is text: a password field's
            // pointer and gesture events carry none.
            _ => None,
        }
        .unwrap_or_else(unreplayable);
        let at_ms = u64::try_from(now.saturating_sub(self.started).as_millis()).unwrap_or(u64::MAX);
        self.inputs.push(RecordedInput { at_ms, event: recorded });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::{MAX_RECORDED_INPUTS, RecordingPolicy};
    use crate::{Component, Node, Window};

    struct Buttons;

    impl Component for Buttons {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("root", ["a", "b", "c", "d", "e"].map(|key| Node::button(key, key)))
        }
        fn update(&mut self, _: Event) {}
    }

    // L3-F41: a recording that is never stopped does not grow without end.
    #[test]
    fn a_recording_keeps_the_first_inputs_and_counts_the_rest() {
        let mut app = Application::new(Buttons, Window::new("Form", Size::new(320, 200)));
        app.start_recording(RecordingPolicy::default());
        let recorder = app.inspection.recorder.as_mut().unwrap();
        assert_eq!(recorder.limit, MAX_RECORDED_INPUTS);
        recorder.limit = 3;
        for key in ["a", "b", "c", "d", "e"] {
            app.dispatch(Event::Click { target: NodeId::from_key(key) });
        }
        let recording = app.stop_recording().unwrap();
        let clicked = recording.inputs.iter().map(|input| match &input.event {
            RecordedEvent::Click { node } => node.key.as_str(),
            other => panic!("{other:?}"),
        });
        assert_eq!(clicked.collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(recording.dropped_inputs, 2);
    }
}
