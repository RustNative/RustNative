//! Android key codes and meta state in the portable key model.
//!
//! | Portable | Android |
//! |---|---|
//! | `Enter` | `KEYCODE_ENTER`, `KEYCODE_NUMPAD_ENTER` |
//! | `Space`, `Tab`, `Escape` | `KEYCODE_SPACE`, `KEYCODE_TAB`, `KEYCODE_ESCAPE` |
//! | `Backspace` | `KEYCODE_DEL` (Android's "delete" deletes backwards) |
//! | `Delete` | `KEYCODE_FORWARD_DEL` |
//! | arrows | `KEYCODE_DPAD_LEFT/RIGHT/UP/DOWN` |
//! | `Insert`, `Home`, `End`, `PageUp`, `PageDown` | `KEYCODE_INSERT`, `MOVE_HOME`, `MOVE_END`, `PAGE_UP`, `PAGE_DOWN` |
//! | `Function(n)` | `KEYCODE_F1`…`KEYCODE_F12` |
//! | `Character(c)` | letters and digits by key (lower-case, unshifted, so shortcuts match whatever the layout's shift does), else the character the key produces |
//! | `Unknown(code)` | everything else, with Android's key code |

use rustnative_core::{KeyCode, KeyModifiers};

// `android.view.KeyEvent` key codes.
const KEYCODE_0: i32 = 7;
const KEYCODE_9: i32 = 16;
const KEYCODE_DPAD_UP: i32 = 19;
const KEYCODE_DPAD_DOWN: i32 = 20;
const KEYCODE_DPAD_LEFT: i32 = 21;
const KEYCODE_DPAD_RIGHT: i32 = 22;
const KEYCODE_A: i32 = 29;
const KEYCODE_Z: i32 = 54;
const KEYCODE_TAB: i32 = 61;
const KEYCODE_SPACE: i32 = 62;
const KEYCODE_ENTER: i32 = 66;
const KEYCODE_DEL: i32 = 67;
const KEYCODE_PAGE_UP: i32 = 92;
const KEYCODE_PAGE_DOWN: i32 = 93;
const KEYCODE_ESCAPE: i32 = 111;
const KEYCODE_FORWARD_DEL: i32 = 112;
const KEYCODE_MOVE_HOME: i32 = 122;
const KEYCODE_MOVE_END: i32 = 123;
const KEYCODE_INSERT: i32 = 124;
const KEYCODE_F1: i32 = 131;
const KEYCODE_F12: i32 = 142;
const KEYCODE_NUMPAD_ENTER: i32 = 160;

// `android.view.KeyEvent` meta state.
const META_SHIFT_ON: i32 = 0x1;
const META_ALT_ON: i32 = 0x2;
const META_CTRL_ON: i32 = 0x1000;
const META_META_ON: i32 = 0x10000;

/// The portable key for Android's `key_code`, given the character it
/// produces (`KeyEvent.getUnicodeChar`, 0 when none).
pub(crate) fn key_code(key_code: i32, unicode: i32) -> KeyCode {
    match key_code {
        KEYCODE_ENTER | KEYCODE_NUMPAD_ENTER => KeyCode::Enter,
        KEYCODE_SPACE => KeyCode::Space,
        KEYCODE_TAB => KeyCode::Tab,
        KEYCODE_ESCAPE => KeyCode::Escape,
        KEYCODE_DEL => KeyCode::Backspace,
        KEYCODE_FORWARD_DEL => KeyCode::Delete,
        KEYCODE_DPAD_LEFT => KeyCode::ArrowLeft,
        KEYCODE_DPAD_RIGHT => KeyCode::ArrowRight,
        KEYCODE_DPAD_UP => KeyCode::ArrowUp,
        KEYCODE_DPAD_DOWN => KeyCode::ArrowDown,
        KEYCODE_INSERT => KeyCode::Insert,
        KEYCODE_MOVE_HOME => KeyCode::Home,
        KEYCODE_MOVE_END => KeyCode::End,
        KEYCODE_PAGE_UP => KeyCode::PageUp,
        KEYCODE_PAGE_DOWN => KeyCode::PageDown,
        KEYCODE_F1..=KEYCODE_F12 => {
            KeyCode::Function(u8::try_from(key_code - KEYCODE_F1 + 1).unwrap_or(0))
        }
        KEYCODE_A..=KEYCODE_Z => {
            KeyCode::Character(char::from(b'a' + u8::try_from(key_code - KEYCODE_A).unwrap_or(0)))
        }
        KEYCODE_0..=KEYCODE_9 => {
            KeyCode::Character(char::from(b'0' + u8::try_from(key_code - KEYCODE_0).unwrap_or(0)))
        }
        _ => u32::try_from(unicode)
            .ok()
            .filter(|unicode| *unicode != 0)
            .and_then(char::from_u32)
            .filter(|character| !character.is_control())
            .map_or_else(
                || KeyCode::Unknown(u32::try_from(key_code).unwrap_or(0)),
                KeyCode::Character,
            ),
    }
}

/// The portable modifiers in Android's meta state.
pub(crate) const fn modifiers(meta: i32) -> KeyModifiers {
    KeyModifiers {
        shift: meta & META_SHIFT_ON != 0,
        ctrl: meta & META_CTRL_ON != 0,
        alt: meta & META_ALT_ON != 0,
        meta: meta & META_META_ON != 0,
    }
}

/// Whether a key only sets what the keys after it type: a lock, or a key that
/// changes the language, the script or the symbols. Android calls neither a
/// modifier nor its own. The Yen and Ro keys of a Japanese keyboard type, and
/// are none of these.
const fn sets_the_keyboard(key_code: i32) -> bool {
    matches!(
        key_code,
        94 | 95 // PICTSYMBOLS, SWITCH_CHARSET
        | 115 | 116 | 143 // CAPS_LOCK, SCROLL_LOCK, NUM_LOCK
        | 204 // LANGUAGE_SWITCH, a Korean keyboard's too
        | 211
            ..=215 // ZENKAKU_HANKAKU, EISU, MUHENKAN, HENKAN, KATAKANA_HIRAGANA
        | 218 // KANA
    )
}

/// What a key does before and besides reaching its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyStep {
    /// The caret of the custom text target in focus may be about to move.
    CaretMoves,
    /// A command's shortcut may take the key: nothing after this then.
    Shortcut,
    /// The node in focus hears it.
    Heard,
}

/// What `frame` does, in its order.
///
/// Any press may edit or move the caret of what takes the text: what a key
/// does there the component decides (Ctrl+V, a letter the keyboard left to the
/// activity). So after each one, what the keyboard typed is no longer
/// known to be before the caret (`RnTyped`), but for those `aside` and those
/// that only set the keyboard.
///
/// `tab_told`: whether this window heard the press of Tab that is down, for a
/// release is told where its press was, whatever else is held by then.
pub(crate) fn steps(frame: &super::KeyFrame, tab_told: bool) -> Vec<KeyStep> {
    let pressed = frame.action == 0;
    let mut steps = Vec::with_capacity(3);
    if pressed && !frame.aside && !sets_the_keyboard(frame.key_code) {
        steps.push(KeyStep::CaretMoves);
    }
    if pressed && frame.repeat == 0 {
        steps.push(KeyStep::Shortcut);
    }
    // Tab moves the focus, which the components are told of. Told as a key, its
    // press would go to the node it leaves and its release to the next.
    let held = modifiers(frame.meta);
    let told = if pressed { held.ctrl || held.alt } else { tab_told };
    if frame.key_code != KEYCODE_TAB || told {
        steps.push(KeyStep::Heard);
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    // U41b, I2 on Android: only the keys of a list counted, and not Ctrl+V.
    #[test]
    fn any_key_may_move_the_caret_before_it_is_heard_but_a_modifier() {
        use KeyStep::{CaretMoves, Heard, Shortcut};
        let key = |key_code: i32, meta: i32| crate::input::KeyFrame {
            action: 0,
            key_code,
            meta,
            unicode: 0,
            repeat: 0,
            source: 0,
            aside: false,
        };
        let ctrl_v = key(50, META_CTRL_ON);
        for pressed in [ctrl_v, key(21, 0), key(KEYCODE_A, 0), key(67, 0)] {
            assert_eq!(steps(&pressed, false), [CaretMoves, Shortcut, Heard], "{pressed:?}");
        }
        let held = crate::input::KeyFrame { repeat: 1, ..ctrl_v };
        assert_eq!(steps(&held, false), [CaretMoves, Heard], "held down");
        let shift = crate::input::KeyFrame { aside: true, ..key(59, 0) };
        assert_eq!(steps(&shift, false), [Shortcut, Heard]);
        for code in [94, 95, 115, 116, 143, 204, 211, 212, 213, 214, 215, 218] {
            assert_eq!(steps(&key(code, 0), false), [Shortcut, Heard], "{code}");
        }
        // The Yen and Ro keys, and `KEYCODE_ASSIST` after `KEYCODE_KANA`.
        for code in [216, 217, 219] {
            assert_eq!(steps(&key(code, 0), false), [CaretMoves, Shortcut, Heard], "{code}");
        }
        let released = crate::input::KeyFrame { action: 1, ..ctrl_v };
        assert_eq!(steps(&released, false), [Heard]);
        // Tab moves the focus and is told to nobody, its release neither.
        for meta in [0, META_SHIFT_ON] {
            let tab = key(KEYCODE_TAB, meta);
            assert_eq!(steps(&tab, false), [CaretMoves, Shortcut], "{meta}");
            assert_eq!(steps(&crate::input::KeyFrame { action: 1, ..tab }, false), [], "{meta}");
        }
        for meta in [META_CTRL_ON, META_ALT_ON] {
            let tab = key(KEYCODE_TAB, meta);
            assert_eq!(steps(&tab, false), [CaretMoves, Shortcut, Heard], "moves nothing: {meta}");
        }
        // Its release is told where its press was, and by that alone.
        for meta in [0, META_CTRL_ON] {
            let up = crate::input::KeyFrame { action: 1, ..key(KEYCODE_TAB, meta) };
            assert_eq!(steps(&up, true), [Heard], "{meta}");
            assert_eq!(steps(&up, false), [], "{meta}");
        }
    }

    #[test]
    fn the_key_table_is_what_the_documentation_says() {
        assert_eq!(key_code(66, 10), KeyCode::Enter);
        assert_eq!(key_code(160, 0), KeyCode::Enter);
        assert_eq!(key_code(67, 0), KeyCode::Backspace);
        assert_eq!(key_code(112, 0), KeyCode::Delete);
        assert_eq!(key_code(21, 0), KeyCode::ArrowLeft);
        assert_eq!(key_code(131, 0), KeyCode::Function(1));
        assert_eq!(key_code(142, 0), KeyCode::Function(12));
        // Shift+S produces 'S', but the key is 's' (shortcuts match keys).
        assert_eq!(key_code(47, i32::from(b'S')), KeyCode::Character('s'));
        assert_eq!(key_code(10, i32::from(b'!')), KeyCode::Character('3'));
        // A key with no letter: its character.
        assert_eq!(key_code(55, i32::from(b',')), KeyCode::Character(','));
        assert_eq!(key_code(3, 0), KeyCode::Unknown(3)); // KEYCODE_HOME
    }

    #[test]
    fn meta_state_maps_to_modifiers() {
        let all = modifiers(0x1 | 0x2 | 0x1000 | 0x10000);
        assert!(all.shift && all.alt && all.ctrl && all.meta);
        assert_eq!(modifiers(0), KeyModifiers::default());
        // The left/right bits come with the general bit; only it is read.
        assert!(modifiers(0x2000 | 0x1000).ctrl);
    }
}
