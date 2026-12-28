//! Whose doing a change of a text was: the input method's, or the
//! component's own.

use crate::event::Event;
use crate::identity::NodeId;
use crate::input::{Composition, KeyCode};
use crate::reconcile::TreeSnapshot;
use crate::semantics::AccessibleValue;

/// Tells a change of its text a custom text target makes by itself from one
/// that typing made. After the first, what the keyboard typed is no longer
/// what is before the caret, and what a host tells its input method of it
/// starts again.
#[derive(Debug, Default)]
pub struct Typing {
    node: Option<NodeId>,
    /// Of the text of the node and what is in it.
    shown: u64,
    /// Whether something the input method said is being dispatched.
    hearing: bool,
    /// How many letters and deletions nothing has changed for yet: a
    /// component may apply them later, from a task.
    unanswered: u32,
    /// How many the composition has added to that.
    composing: u32,
}

impl Typing {
    /// Notes that `event`, a step of the input method's or a key it stands
    /// for, is about to be dispatched: all that it changes is typed. The end
    /// of a composition is such a step also when nothing is committed, as a
    /// target that shows what is composed changes with it.
    ///
    /// A letter or a deletion that changes nothing by the time it is
    /// [`dispatched`](Self::dispatched) may still be applied, and one later
    /// change is taken for that. A target that refused it looks the same
    /// until it takes the next one or the [caret moves](Self::caret_moves).
    /// What was composed is not waited for once the composition has ended: a
    /// target need not show it.
    pub const fn dispatching(&mut self, event: &Event) {
        self.hearing = true;
        let text = match event {
            Event::Composition { composition: Composition::Updated { .. }, .. } => {
                self.composing = self.composing.saturating_add(1);
                true
            }
            Event::Composition { composition, .. } => {
                self.unanswered = self.unanswered.saturating_sub(self.composing);
                self.composing = 0;
                matches!(composition, Composition::Committed { .. })
            }
            Event::KeyDown { key: KeyCode::Backspace | KeyCode::Delete, .. } => true,
            _ => false,
        };
        if text {
            self.unanswered = self.unanswered.saturating_add(1);
        }
    }

    /// Notes that the step was dispatched, and what came of it rendered.
    pub const fn dispatched(&mut self) {
        self.hearing = false;
    }

    /// Notes that the caret may be about to move, by a key or a press that is
    /// none of the input method's: what changes from now on was not typed.
    pub const fn caret_moves(&mut self) {
        self.unanswered = 0;
    }

    /// Notes what `node`, the target in focus, shows in `snapshot`; whether
    /// it changed that by itself.
    pub fn changed(&mut self, snapshot: &TreeSnapshot, node: Option<NodeId>) -> bool {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::hash::DefaultHasher::new();
        let mut inside: Vec<NodeId> = node.into_iter().collect();
        while let Some(node) = inside.pop().and_then(|id| snapshot.get(id)) {
            node.text.hash(&mut hasher);
            match node.accessibility.value() {
                // As it is: it may be a whole document.
                Some(AccessibleValue::Text(text)) => (true, text).hash(&mut hasher),
                value => (false, format!("{value:?}")).hash(&mut hasher),
            }
            inside.extend(snapshot.child_ids(node.id));
        }
        let shown = hasher.finish();
        let same = self.node == node;
        if same && self.shown == shown {
            return false;
        }
        (self.node, self.shown) = (node, shown);
        let typed = self.hearing || self.unanswered > 0;
        // One that applies this step at once has no other to come.
        self.unanswered = if self.hearing || !same { 0 } else { self.unanswered.saturating_sub(1) };
        same && !typed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessibilityInfo, AccessibilityRole, Node};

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
        let commit = |text: &str| {
            let composition = Composition::Committed { text: text.to_owned() };
            Event::Composition { target: editor, composition }
        };
        let mut typing = Typing::default();
        assert!(!typing.changed(&shown("a", "", ""), editor), "the focus comes to it");
        typing.dispatching(&commit("b"));
        assert!(!typing.changed(&shown("ab", "", ""), editor), "typed");
        typing.dispatched();
        assert!(!typing.changed(&shown("ab", "", "saved"), editor), "not of the target");
        typing.dispatching(&commit("7"));
        assert!(!typing.changed(&shown("ab", "", "saved"), editor), "a letter it refuses");
        typing.dispatched();
        typing.caret_moves();
        assert!(typing.changed(&shown("", "", ""), editor), "sent, and emptied");
        assert!(typing.changed(&shown("", "line 2", ""), editor), "its value counts as text");
        assert!(!typing.changed(&shown("", "line 2", ""), None), "the focus leaves");
        assert!(!typing.changed(&shown("b", "", ""), editor), "and is back");
    }

    #[test]
    fn what_is_applied_after_it_was_typed_is_typed() {
        let editor = Some(NodeId::from_key("editor"));
        let shown = |text: &str| {
            let root = Node::column("root", [Node::label("editor", text)]);
            TreeSnapshot::from_node(&root).unwrap()
        };
        let step = |typing: &mut Typing, event, text: &str| {
            typing.dispatching(&event);
            let own = typing.changed(&shown(text), editor);
            typing.dispatched();
            assert!(!own, "{text}: typed");
        };
        let composition = |composition| Event::Composition { target: editor, composition };
        let commit = |text: &str| composition(Composition::Committed { text: text.to_owned() });
        let (key, modifiers) = (KeyCode::Backspace, crate::KeyModifiers::default());
        let mut typing = Typing::default();
        typing.changed(&shown(""), editor);
        // Two letters before the first is shown, by a task.
        step(&mut typing, commit("a"), "");
        step(&mut typing, commit("b"), "");
        assert!(!typing.changed(&shown("a"), editor), "the first, late");
        assert!(!typing.changed(&shown("ab"), editor), "and the second");
        assert!(typing.changed(&shown("draft"), editor), "nothing else was typed");
        // One that applies at once leaves nothing open, nor do a release and
        // the end of a composition.
        step(&mut typing, commit("7"), "draft");
        step(&mut typing, Event::KeyDown { target: editor, key, modifiers }, "draf");
        step(&mut typing, Event::KeyUp { target: editor, key, modifiers }, "draf");
        step(&mut typing, composition(Composition::Cancelled), "draf");
        assert!(typing.changed(&shown(""), editor), "emptied by itself");
        // What is composed counts until that ends: a target need not show it.
        let composed = |text: &str| {
            composition(Composition::Updated { text: text.to_owned(), cursor: text.len() })
        };
        for end in [Composition::Cancelled, Composition::Committed { text: "n".to_owned() }] {
            let committed = end != Composition::Cancelled;
            step(&mut typing, commit("a"), "");
            step(&mut typing, composed("n"), "");
            step(&mut typing, composed("ng"), "");
            step(&mut typing, composition(end), "");
            assert!(!typing.changed(&shown("a"), editor), "the letter before it, late");
            if committed {
                assert!(!typing.changed(&shown("an"), editor), "and what was committed");
            }
            assert!(typing.changed(&shown(""), editor), "emptied by itself: {committed}");
        }
    }
}
