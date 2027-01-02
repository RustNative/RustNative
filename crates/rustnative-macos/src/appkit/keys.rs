//! Which portable key a key event is.

use objc2_app_kit::{NSEvent, NSEventModifierFlags};
use rustnative_core::KeyCode;

/// Whether the key `code` scrolls what the keyboard is in, by itself.
pub(crate) const fn scrolls(code: u16) -> bool {
    // Home, Page Up, End, Page Down, and the arrows.
    matches!(code, 115 | 116 | 119 | 121 | 123..=126)
}

/// What `event` types, if it is a character.
pub(crate) fn typed_by(event: &NSEvent) -> Option<String> {
    let typed = event.characters()?.to_string();
    // `AppKit` has characters of its own for the arrows and their like.
    let named =
        |character: char| character.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&character);
    (!typed.is_empty() && !typed.contains(named)).then_some(typed)
}

/// The function keys, `F1` first, by the number the keyboard gives them.
const FUNCTIONS: [u16; 20] =
    [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90];

/// The keys that have a name rather than a character.
fn named(code: u16) -> Option<KeyCode> {
    Some(match code {
        36 | 76 => KeyCode::Enter,
        48 => KeyCode::Tab,
        49 => KeyCode::Space,
        51 => KeyCode::Backspace,
        53 => KeyCode::Escape,
        114 => KeyCode::Insert,
        115 => KeyCode::Home,
        116 => KeyCode::PageUp,
        117 => KeyCode::Delete,
        119 => KeyCode::End,
        121 => KeyCode::PageDown,
        123 => KeyCode::ArrowLeft,
        124 => KeyCode::ArrowRight,
        125 => KeyCode::ArrowDown,
        126 => KeyCode::ArrowUp,
        other => {
            let index = FUNCTIONS.iter().position(|function| *function == other)?;
            KeyCode::Function(u8::try_from(index).ok()? + 1)
        }
    })
}

/// The character at a key's place on a keyboard with the Latin letters.
const fn latin(code: u16) -> Option<char> {
    const ROWS: [(u16, char); 47] = [
        (0, 'a'),
        (1, 's'),
        (2, 'd'),
        (3, 'f'),
        (4, 'h'),
        (5, 'g'),
        (6, 'z'),
        (7, 'x'),
        (8, 'c'),
        (9, 'v'),
        (11, 'b'),
        (12, 'q'),
        (13, 'w'),
        (14, 'e'),
        (15, 'r'),
        (16, 'y'),
        (17, 't'),
        (18, '1'),
        (19, '2'),
        (20, '3'),
        (21, '4'),
        (22, '6'),
        (23, '5'),
        (24, '='),
        (25, '9'),
        (26, '7'),
        (27, '-'),
        (28, '8'),
        (29, '0'),
        (30, ']'),
        (31, 'o'),
        (32, 'u'),
        (33, '['),
        (34, 'i'),
        (35, 'p'),
        (37, 'l'),
        (38, 'j'),
        (39, '\''),
        (40, 'k'),
        (41, ';'),
        (42, '\\'),
        (43, ','),
        (44, '/'),
        (45, 'n'),
        (46, 'm'),
        (47, '.'),
        (50, '`'),
    ];
    let mut index = 0;
    while index < ROWS.len() {
        if ROWS[index].0 == code {
            return Some(ROWS[index].1);
        }
        index += 1;
    }
    None
}

/// The number of `key` on a keyboard with the Latin letters.
#[cfg(test)]
pub(crate) fn code_of(key: KeyCode) -> Option<u16> {
    match key {
        KeyCode::Character(character) => {
            let character = character.to_ascii_lowercase();
            (0..128).find(|code| latin(*code) == Some(character))
        }
        key => (0..128).find(|code| named(*code) == Some(key)),
    }
}

/// The portable key of `event`, a key pressed or let go.
pub(crate) fn key_of(event: &NSEvent) -> KeyCode {
    let code = event.keyCode();
    if let Some(key) = named(code) {
        return key;
    }
    let plain = event.charactersByApplyingModifiers(NSEventModifierFlags::empty());
    let plain = plain.and_then(|text| text.to_string().chars().next());
    let commands = NSEventModifierFlags::Command
        | NSEventModifierFlags::Control
        | NSEventModifierFlags::Option;
    let character = match plain {
        // A shortcut is by the Latin letter of its key on every layout.
        Some(character) if !character.is_ascii() && event.modifierFlags().intersects(commands) => {
            latin(code).or(Some(character))
        }
        plain => plain,
    };
    character
        .filter(|character| !character.is_control())
        .map_or(KeyCode::Unknown(u32::from(code)), KeyCode::Character)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_named_key_has_one_code() {
        let mut seen = Vec::new();
        for code in 0..128 {
            if let Some(key) = named(code) {
                assert!(latin(code).is_none(), "{code} is {key:?} and a character");
                seen.push(key);
            }
        }
        // Return and the keypad's Enter are one.
        assert_eq!(seen.iter().filter(|key| **key == KeyCode::Enter).count(), 2);
        assert!(seen.contains(&KeyCode::Function(20)));
    }
}
