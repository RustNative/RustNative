//! The rule for input-method composition, in the one place every event
//! passes: [`ComponentTree::dispatch`], whatever the host (a native backend
//! through [`crate::Application`], a Live session, a WebAssembly island).
//!
//! A host reports what its input method says, late and out of order as it
//! may be, and keeps no state of its own about it. What components hear is
//! made whole here:
//!
//! - A native text control owns its input, composed or typed: what became
//!   of it is [`Event::TextChanged`], and neither a composition step nor an
//!   [`Event::TextInput`] aimed at one goes any further. All the rest is for
//!   nodes that take raw text themselves.
//! - A session is one `Started`, any number of `Updated`, and one
//!   `Committed` or `Cancelled`, all in the focused node, one session a
//!   window. A step for any other node is a late one: it is refused, and
//!   the host is asked to reset the input method there, so what follows it
//!   cannot open a session that nothing would end.
//! - An `Updated` with text and no session open opens one: an input method
//!   that commits a syllable goes on composing the next (Hangul) without
//!   saying it started, and one that was composing before the tree took over
//!   ([`ComponentTree::adopt_focus`]) goes on in it.
//! - Committed text is one [`Event::TextInput`], after the `Committed` that
//!   ended a session, or alone when there was none.
//! - A session the input method did not end itself commits the text it was
//!   composing to its own node, before that node hears it lost focus. A
//!   node that no longer takes text (gone, disabled, hidden, read-only)
//!   hears `Cancelled` instead.
//! - Of a node that a render removed, the component that had it hears that,
//!   and that it lost the focus, if the component is still there: once,
//!   whatever the host says of it later. If the node is shown again before
//!   the host took the focus from it, the next key, text or composition step
//!   in it says that it has it still: the component hears first that it
//!   gained the focus, and before that a word open at the window's root ends.
//!   A menu goes to it before that too.
//! - Whenever the tree ends a session on its own, the host is asked
//!   to reset its input method ([`InputRequest::EndComposition`]).

use super::ComponentTree;
use crate::component::context::InputRequest;
use crate::event::Event;
use crate::identity::{ComponentId, NodeId};
use crate::input::Composition;
use crate::node::Node;

/// The component a node is of, and the node's id in it.
pub(super) type Owner = (ComponentId, NodeId);

/// A composition in progress: the node it is in (`None`: the window's root),
/// by its global id, and the text composed so far.
pub(super) struct Composing {
    at: Option<NodeId>,
    /// Whose node that is.
    owner: Option<Owner>,
    text: String,
    /// Whether the node has been told that it started: not until what was
    /// open before it has ended, which may leave this node refusing text.
    told: bool,
}

impl ComponentTree {
    /// The node a person is working in, by its global id: the one the last
    /// focus events left focused, or one shown again that the host never took
    /// the focus from.
    pub(crate) fn focused(&self) -> Option<NodeId> {
        self.focused.or_else(|| self.shown_again())
    }

    /// Tells the tree which of its nodes has the focus (`None`: none of
    /// them) as a host puts it behind UI that is there already: a page's
    /// markup, or views another tree or activity was shown in. Later moves
    /// are [`Event::FocusLost`] and [`Event::FocusGained`], as ever, and
    /// this is the same two, for what changed.
    ///
    /// A node that is not in the tree, or is disabled or hidden, does not
    /// get it: then no node has it, as if `None` was said. One that had the
    /// focus before it was disabled keeps it, until the host says otherwise.
    ///
    /// A composition open in the node goes on in it: in this tree nothing
    /// changes, and one that knew nothing of it opens a session with the
    /// input method's next [`Composition::Updated`].
    pub fn adopt_focus(&mut self, node: Option<NodeId>) {
        for event in self.focus_changes(node) {
            self.dispatch(event);
        }
    }

    /// The events that take the focus to `node`: none if it is there.
    pub(crate) fn focus_changes(
        &mut self,
        node: Option<NodeId>,
    ) -> impl Iterator<Item = Event> + use<> {
        self.lost = None;
        let before = self.focused;
        let next = node.and_then(|node| self.route(node)).map(|(_, global, _)| global);
        let next = next.filter(|&target| {
            before == Some(target) || self.could_send(&Event::FocusGained { target })
        });
        let lost = before.filter(|_| before != next).map(|target| Event::FocusLost { target });
        let gained = next.filter(|_| before != next).map(|target| Event::FocusGained { target });
        lost.into_iter().chain(gained)
    }

    /// The request that gives `node` the keyboard ([`InputRequest::Focus`]),
    /// if it may have it now and has it not. What is under a dialog may not.
    pub(super) fn focus_request(&self, node: NodeId) -> Option<InputRequest> {
        let elsewhere = self.composing.as_ref().is_some_and(|word| word.at != Some(node));
        let from = self.focused();
        let takes = self.node(node).is_some_and(|node| node.accessibility().is_focusable())
            && !self.is_inert(node)
            && self.dialog_on_top().is_none_or(|dialog| self.is_within(node, dialog));
        (takes && !elsewhere && from != Some(node)).then_some(InputRequest::Focus { node, from })
    }

    /// The person went elsewhere before the host took what a component asked
    /// for the focus: that is over.
    fn forget_focus_request(&self) {
        let mut requests = self.input_requests.borrow_mut();
        requests.retain(|request| !matches!(request, InputRequest::Focus { .. }));
    }

    /// The events `event` stands for, in order: what
    /// [`Self::deliver_event`] is then given. Every event goes through
    /// here, once.
    pub(crate) fn follow_composition(
        &mut self,
        event: Event,
    ) -> impl Iterator<Item = Event> + use<> {
        let mut first = Vec::new();
        let last = self.follow(event, &mut first);
        first.into_iter().chain(last)
    }

    fn follow(&mut self, event: Event, first: &mut Vec<Event>) -> Option<Event> {
        if let Some(target) = self.kept_focus(&event) {
            // A word opened at the window's root while no node had the focus
            // ends first. An input method that is in the node by now has gone
            // on by itself, and a reset could take what it began there.
            if matches!(event, Event::Composition { .. }) {
                self.end_composition(first);
            } else {
                self.leave_composition(|composing| composing != Some(target), first);
            }
            first.push(Event::FocusGained { target });
        }
        match event {
            Event::Composition { target, composition } => {
                let at = target.map(|target| self.global(target));
                if self.is_text_control(at) {
                    return None;
                }
                if at != self.focused {
                    if composition != Composition::Cancelled {
                        self.reset_input_method(at);
                    }
                    return None;
                }
                let open = self
                    .composing
                    .as_ref()
                    .is_some_and(|composing| composing.at == at && composing.told);
                match composition {
                    Composition::Started => {
                        self.start_composition(at, first).then_some(Event::Composition {
                            target,
                            composition: Composition::Started,
                        })
                    }
                    Composition::Updated { text, cursor } => {
                        if !open {
                            if text.is_empty() || !self.start_composition(at, first) {
                                return None;
                            }
                            first.push(Event::Composition {
                                target,
                                composition: Composition::Started,
                            });
                        }
                        if let Some(composing) = &mut self.composing {
                            composing.text.clone_from(&text);
                        }
                        Some(Event::Composition {
                            target,
                            composition: Composition::Updated { text, cursor },
                        })
                    }
                    Composition::Committed { text } => {
                        if open {
                            self.composing = None;
                            first.push(Event::Composition {
                                target,
                                composition: Composition::Committed { text: text.clone() },
                            });
                        }
                        // A lone one is typing, where text can be typed: what
                        // an input method says as it is reset is not.
                        let typed = open || self.takes_text(at);
                        (typed && !text.is_empty()).then_some(Event::TextInput { target, text })
                    }
                    Composition::Cancelled => {
                        if open {
                            self.composing = None;
                        }
                        open.then_some(Event::Composition {
                            target,
                            composition: Composition::Cancelled,
                        })
                    }
                }
            }
            Event::TextInput { target, .. } => {
                let at = target.map(|target| self.global(target));
                (!self.is_text_control(at)).then_some(event)
            }
            Event::FocusLost { target } => {
                let at = Some(self.global(target));
                if self.lost.is_some_and(|(global, local)| at == Some(global) || at == Some(local))
                {
                    // The render took it away: the person went nowhere, and
                    // what was asked for as it did still counts.
                    self.lost = None;
                    return None;
                }
                self.forget_focus_request();
                self.leave_composition(|composing| composing == at, first);
                self.left = None;
                if self.focused == at {
                    self.left = self.focus_owner.map(|owner| (target, owner));
                    self.set_focused(None);
                }
                Some(event)
            }
            Event::FocusGained { target } => {
                self.forget_focus_request();
                let at = self.global(target);
                self.leave_composition(|composing| composing != Some(at), first);
                // One that a render took away before the host's word came has
                // the focus once it is shown again, as one that had it before.
                let shown = self.owner(at).is_some();
                self.set_focused(shown.then_some(at));
                self.lost = (!shown).then_some((at, target));
                Some(event)
            }
            _ => Some(event),
        }
    }

    /// Opens a session at `at`; whether that node takes text.
    fn start_composition(&mut self, at: Option<NodeId>, first: &mut Vec<Event>) -> bool {
        // The input method has gone on to this one by itself, so it is not
        // asked to reset.
        self.end_composition(first);
        let takes = self.takes_text(at);
        if takes {
            let owner = at.and_then(|node| self.owner(node));
            self.composing = Some(Composing { at, owner, text: String::new(), told: false });
        } else {
            self.reset_input_method(at);
        }
        takes
    }

    /// Ends the session in progress if it is in a node `leaves` says, and
    /// has the host reset its input method.
    fn leave_composition(
        &mut self,
        leaves: impl FnOnce(Option<NodeId>) -> bool,
        first: &mut Vec<Event>,
    ) {
        let Some(at) = self.composing.as_ref().map(|composing| composing.at) else { return };
        if leaves(at) {
            self.end_composition(first);
            self.reset_input_method(at);
        }
    }

    /// The events that end the session in progress, whichever node it is in:
    /// none without one ([`crate::Application::end_composition`]).
    pub(crate) fn finish_composition(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        self.leave_composition(|_| true, &mut events);
        events
    }

    /// Ends the session in progress, committing what it was composing. No
    /// one hears of the end of one whose start was not heard: a panic ended
    /// the events it was one of.
    fn end_composition(&mut self, first: &mut Vec<Event>) {
        let Some(Composing { at: target, text, told, .. }) = self.composing.take() else { return };
        if !told {
            return;
        }
        if text.is_empty() || !self.takes_text(target) {
            first.push(Event::Composition { target, composition: Composition::Cancelled });
        } else {
            first.push(Event::Composition {
                target,
                composition: Composition::Committed { text: text.clone() },
            });
            first.push(Event::TextInput { target, text });
        }
    }

    /// Whether `event`, about to be delivered, still holds: a component that
    /// heard one before it may have ended the session it is a step of.
    pub(super) fn composition_holds(&mut self, event: &Event) -> bool {
        let Event::Composition { target, composition } = event else { return true };
        let starts = matches!(composition, Composition::Started);
        if !starts && !matches!(composition, Composition::Updated { .. }) {
            return true;
        }
        let at = target.map(|target| self.global(target));
        let open = self.composing.as_mut().filter(|composing| composing.at == at);
        open.is_some_and(|composing| {
            composing.told |= starts;
            composing.told
        })
    }

    /// Ends what a render left without its node, or in one that takes no more
    /// text: at the end of it, so the node is as it is shown.
    pub(super) fn end_what_a_render_left(&mut self) {
        self.end_refused_composition();
        self.end_removed_focus();
    }

    /// Tells the component whose focused node a render removed.
    fn end_removed_focus(&mut self) {
        let (Some(at), Some((owner, local))) = (self.focused, self.focus_owner) else { return };
        if self.owner(at).is_some() {
            return;
        }
        self.set_focused(None);
        self.lost = Some((at, local));
        self.update_component(owner, &Event::FocusLost { target: local });
        self.drain_messages();
    }

    /// Whose node lost the focus, if `event` says that and the node is gone:
    /// the end of its word came first, and its component removed it at that.
    pub(super) fn left_as_it_went(&mut self, event: &Event) -> Option<Owner> {
        let Event::FocusLost { target } = event else { return None };
        self.left.take().filter(|(left, _)| left == target).map(|(_, owner)| owner)
    }

    /// The node a render removed and another showed again, if the host has
    /// not taken the focus from it.
    fn shown_again(&self) -> Option<NodeId> {
        self.lost.map(|(global, _)| global).filter(|&global| self.owner(global).is_some())
    }

    /// That node, if `event` says that the person is still in it: it has the
    /// focus from now on. The end of a word may be that of the one it had.
    fn kept_focus(&mut self, event: &Event) -> Option<NodeId> {
        let (Event::KeyDown { target, .. }
        | Event::TextInput { target, .. }
        | Event::Composition { target, .. }) = event
        else {
            return None;
        };
        if matches!(event, Event::Composition { composition: Composition::Cancelled, .. }) {
            return None;
        }
        let node = self.shown_again()?;
        if target.map(|target| self.global(target)) != Some(node) {
            return None;
        }
        self.lost = None;
        self.set_focused(Some(node));
        Some(node)
    }

    fn set_focused(&mut self, at: Option<NodeId>) {
        self.focused = at;
        self.focus_owner = at.and_then(|node| self.owner(node));
    }

    /// Whose node `global` is, if it is rendered.
    fn owner(&self, global: NodeId) -> Option<Owner> {
        self.node_owners.get(&global).copied()
    }

    /// Ends a session whose node a render removed, or left disabled, hidden
    /// or read-only.
    fn end_refused_composition(&mut self) {
        let Some(&Composing { at, owner, told, .. }) = self.composing.as_ref() else { return };
        if self.takes_text(at) {
            return;
        }
        self.composing = None;
        self.reset_input_method(at);
        if let Some((owner, local)) = owner.filter(|_| told) {
            self.update_component(
                owner,
                &Event::Composition { target: Some(local), composition: Composition::Cancelled },
            );
            self.drain_messages();
        }
    }

    fn reset_input_method(&self, node: Option<NodeId>) {
        self.input_requests.borrow_mut().push_back(InputRequest::EndComposition { node });
    }

    /// `target` by its global id; as it is when no node has it.
    fn global(&self, target: NodeId) -> NodeId {
        self.route(target).map_or(target, |(_, global, _)| global)
    }

    /// Whether `at` is a native control that takes a person's text itself.
    fn is_text_control(&self, at: Option<NodeId>) -> bool {
        at.and_then(|node| self.node(node)).is_some_and(Node::is_text_control)
    }

    /// Whether a person's text can go to `at` now.
    fn takes_text(&self, at: Option<NodeId>) -> bool {
        at.is_none_or(|node| {
            !self.is_inert(node)
                && self.node(node).is_some_and(|node| !node.accessibility().is_read_only())
        })
    }
}
