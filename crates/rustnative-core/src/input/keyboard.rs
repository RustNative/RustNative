//! Keyboard keys and the modifiers held with them.

/// A platform-independent keyboard key. Backends translate their native
/// virtual-key constants into this set rather than exposing them directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum KeyCode {
    /// The Enter/Return key.
    Enter,
    /// The Space bar.
    Space,
    /// The Tab key.
    Tab,
    /// The Escape key.
    Escape,
    /// The Backspace key: what is before the caret goes, one character as a
    /// person counts them (an extended grapheme cluster: an accented letter,
    /// a syllable, a whole emoji), or the selection. A node that takes raw
    /// text hears one for each character that a keyboard replaces.
    Backspace,
    /// The left arrow key.
    ArrowLeft,
    /// The right arrow key.
    ArrowRight,
    /// The up arrow key.
    ArrowUp,
    /// The down arrow key.
    ArrowDown,
    /// The Delete (forward delete) key.
    Delete,
    /// The Insert key.
    Insert,
    /// The Home key.
    Home,
    /// The End key.
    End,
    /// The Page Up key.
    PageUp,
    /// The Page Down key.
    PageDown,
    /// A function key, `F1` through `F24`, carrying its number.
    Function(u8),
    /// A printable character key, carrying the character it produces
    /// without modifiers. While Ctrl, Alt, or the system key is held on a
    /// layout that writes another script (Cyrillic, Arabic), it is the
    /// Latin letter of that key instead, so shortcuts work on every layout
    /// ([`crate::Shortcut::matches`]). Not on GTK, nor in a terminal that
    /// does not speak the kitty keyboard protocol: those report the
    /// layout's own letter.
    Character(char),
    /// A key this crate does not yet name explicitly, carrying the
    /// backend's native virtual-key code for diagnostics/escape-hatch use.
    Unknown(u32),
}

/// Which modifier keys were held down when a [`KeyCode`] was produced.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "four independent physical keys, each held or not; not a state machine in disguise"
)]
pub struct KeyModifiers {
    /// Whether either Shift key was held down.
    pub shift: bool,
    /// Whether either Ctrl key was held down.
    pub ctrl: bool,
    /// Whether either Alt key was held down.
    pub alt: bool,
    /// Whether the platform's "meta" key (Windows key, Command, Super) was
    /// held down.
    pub meta: bool,
}
