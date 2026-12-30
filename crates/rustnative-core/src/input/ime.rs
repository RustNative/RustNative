//! IME composition and clipboard-action payloads.

/// A step in an input-method composition session — how CJK text, emoji
/// pickers, and dead-key sequences are entered before they become
/// committed text.
///
/// A native text control (a text input, several lines of text, a spinner, a
/// date picker) owns its input: composed or typed, it arrives as
/// [`Event::TextChanged`](crate::Event::TextChanged) (or the change the
/// control has), on every host, possibly more than once while composing (a
/// browser and Android report the text not yet committed too). These steps and
/// [`Event::TextInput`](crate::Event::TextInput) are for nodes that take raw
/// text themselves (a canvas editor), so that the component can draw the
/// in-progress text; the tree delivers them to no other. Android, GTK and a
/// browser open their input method for such a node if its accessibility role
/// is [`AccessibilityRole::TextInput`](crate::AccessibilityRole::TextInput).
///
/// The component tree makes sessions of what a host's input method says, so
/// a component hears the same ones whatever the host:
///
/// - A session is one `Started`, any number of `Updated`, and one
///   `Committed` or `Cancelled`, all in the node it started in, which has
///   the focus. A window has one session at a time. What an input method
///   says for any other node is late, and dropped; the host is asked to
///   reset it there
///   ([`InputRequest::EndComposition`](crate::InputRequest::EndComposition)).
/// - Focus leaving a node commits what was being composed there: the node
///   hears `Committed` and its text, then
///   [`Event::FocusLost`](crate::Event::FocusLost). (`Cancelled` when
///   nothing had been composed.) The input method is reset, and what it
///   still says about that session is dropped.
/// - A node that a render leaves disabled, hidden or read-only while it
///   composes hears `Cancelled`. Of one that a render removes, the component
///   that rendered it hears `Cancelled` and then
///   [`Event::FocusLost`](crate::Event::FocusLost), if it is still there.
/// - An input method that goes on composing after a commit (Hangul) opens
///   the next session with its next `Updated`.
/// - Text committed with no session is typing: a lone
///   [`Event::TextInput`](crate::Event::TextInput).
/// - A tree put behind UI that is there already is told which node has the
///   focus ([`ComponentTree::adopt_focus`](crate::ComponentTree::adopt_focus)).
///   A composition open there goes on in it: its next `Updated` opens the
///   session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Composition {
    /// A composition session began.
    Started,
    /// The in-progress (uncommitted) text changed.
    Updated {
        /// The whole current composition string.
        text: String,
        /// The caret position within `text`: how many `char`s are before
        /// it, whatever unit the host counts in.
        cursor: usize,
    },
    /// The session ended by committing `text`. The same text follows as
    /// one [`Event::TextInput`](crate::Event::TextInput), like any other
    /// typed text (none when `text` is empty): insert it from there, and
    /// take this as the end of the in-progress text.
    Committed {
        /// The committed text.
        text: String,
    },
    /// The session ended without committing anything.
    Cancelled,
}

/// A clipboard operation the person performed on the focused node.
///
/// This is a notification, not a request: for a native text control the
/// control performs the operation itself, and this event tells the
/// component it happened. For a node with no native clipboard behavior
/// (a canvas, a custom list), it is the component's cue to act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardAction {
    /// Copy (Ctrl+C / Ctrl+Insert).
    Copy,
    /// Cut (Ctrl+X / Shift+Delete).
    Cut,
    /// Paste (Ctrl+V / Shift+Insert), carrying the clipboard's plain text
    /// at the moment of pasting, or `None` if it held no text.
    Paste {
        /// The clipboard's text content.
        text: Option<String>,
    },
    /// Paste, but the clipboard could not be read: another process held it
    /// open. Not the same as an empty clipboard, which is
    /// [`Self::Paste`] with no text (L6-F75).
    PasteFailed,
}
