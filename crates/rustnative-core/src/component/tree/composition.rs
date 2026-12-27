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
//!   hears `Cancelled` instead, if it is still there.
//! - Whenever the tree ends a session on its own, the host is asked
//!   to reset its input method ([`InputRequest::EndComposition`]).

use super::ComponentTree;
use crate::component::context::InputRequest;
use crate::event::Event;
use crate::identity::NodeId;
use crate::input::Composition;
use crate::node::Node;

/// A composition in progress: the node it is in (`None`: the window's root),
/// by its global id, and the text composed so far.
pub(super) struct Composing {
    at: Option<NodeId>,
    text: String,
    /// Whether the node has been told that it started: not until what was
    /// open before it has ended, which may leave this node refusing text.
    told: bool,
}

impl ComponentTree {
    /// The node the last focus events left focused, by its global id.
    pub(crate) const fn focused(&self) -> Option<NodeId> {
        self.focused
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
        &self,
        node: Option<NodeId>,
    ) -> impl Iterator<Item = Event> + use<> {
        let before = self.focused;
        let next = node.and_then(|node| self.route(node)).map(|(_, global, _)| global);
        let next = next.filter(|&target| {
            before == Some(target) || self.could_send(&Event::FocusGained { target })
        });
        let lost = before.filter(|_| before != next).map(|target| Event::FocusLost { target });
        let gained = next.filter(|_| before != next).map(|target| Event::FocusGained { target });
        lost.into_iter().chain(gained)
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
                self.leave_composition(|composing| composing == at, first);
                if self.focused == at {
                    self.focused = None;
                }
                Some(event)
            }
            Event::FocusGained { target } => {
                let at = Some(self.global(target));
                self.leave_composition(|composing| composing != at, first);
                self.focused = at;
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
            self.composing = Some(Composing { at, text: String::new(), told: false });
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
        let Some(Composing { at: target, text, told }) = self.composing.take() else { return };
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

    /// Ends a session whose node a render removed, or left disabled, hidden
    /// or read-only: at the end of a render, so the node is as it is shown.
    pub(super) fn end_refused_composition(&mut self) {
        let Some(&Composing { at, told, .. }) = self.composing.as_ref() else { return };
        if self.takes_text(at) {
            return;
        }
        self.composing = None;
        self.reset_input_method(at);
        let owner = at.filter(|_| told).and_then(|node| self.node_owners.get(&node).copied());
        if let Some((owner, local)) = owner {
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
