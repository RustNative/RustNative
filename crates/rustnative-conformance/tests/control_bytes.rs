//! No control characters in the repository's text: a broken escape
//! sequence (`\0`, `\b`, `\a` written where a backtick or letter was meant)
//! leaves a raw byte in the file that renders as nothing, or as garbage, in
//! the documentation built from it.
//!
//! Every file git tracks is read; one that is not UTF-8 is binary (the
//! golden bitmaps) and is not text to hold to this, and neither is one that
//! `.gitattributes` declares `binary` (byte-exact fixtures, such as the
//! persisted-state formats whose separators are NUL). Tab and newline are the
//! only control characters text has; a carriage return before a newline is
//! allowed too, for a checkout that converts line endings.
//!
//! The same walk refuses text that was read as Windows-1252 and saved as
//! UTF-8 again (an em dash written as three characters, `L7-F18`).

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// The 1-based line and column of each stray control character in `text`.
fn control_characters(text: &str) -> Vec<(usize, usize, char)> {
    let mut found = Vec::new();
    for (line_index, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        for (column, character) in line.chars().enumerate() {
            if character.is_control() && character != '\t' {
                found.push((line_index + 1, column + 1, character));
            }
        }
    }
    found
}

/// Whether Windows-1252 has `character` at a byte that continues a UTF-8
/// sequence (0x80 to 0xBF).
fn continues(character: char) -> bool {
    matches!(character, '\u{80}'..='\u{BF}')
        || "\u{20AC}\u{201A}\u{192}\u{201E}\u{2026}\u{2020}\u{2021}\u{2C6}\u{2030}\u{160}\u{2039}\u{152}\u{17D}\
            \u{2018}\u{2019}\u{201C}\u{201D}\u{2022}\u{2013}\u{2014}\u{2DC}\u{2122}\u{161}\u{203A}\u{153}\u{17E}\u{178}"
            .contains(character)
}

/// The 1-based line and column of each UTF-8 sequence in `text` that was
/// read as Windows-1252: a lead byte's character followed by as many
/// continuation bytes' characters as it announces. Only the leads of the
/// punctuation, accented Latin and emoji such text has are looked for, so
/// a capital before a closing quotation mark is not taken for one.
fn double_encoded(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (line_index, line) in text.split('\n').enumerate() {
        let characters: Vec<char> = line.chars().collect();
        for (column, character) in characters.iter().enumerate() {
            let following = match character {
                '\u{C2}' | '\u{C3}' => 1,
                '\u{E2}' => 2,
                '\u{F0}' => 3,
                _ => continue,
            };
            let rest = characters.get(column + 1..=column + following);
            if rest.is_some_and(|rest| rest.iter().copied().all(continues)) {
                found.push((line_index + 1, column + 1));
            }
        }
    }
    found
}

#[test]
fn tracked_text_has_no_control_characters() {
    let root = workspace();
    if !root.join(".git").exists() {
        // A published copy of this crate has no repository to read.
        return;
    }
    // `--eol` gives each file's attributes before a tab, then its name.
    let output = Command::new("git")
        .args(["ls-files", "-z", "--eol"])
        .current_dir(&root)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git ls-files failed");
    let mut offenders = Vec::new();
    for entry in output.stdout.split(|&byte| byte == 0).filter(|entry| !entry.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        let Some((info, name)) = entry.split_once('\t') else { continue };
        let declared_binary = info.split_whitespace().any(|field| {
            field.strip_prefix("attr/").is_some_and(|attributes| attributes.contains("-text"))
        });
        if declared_binary {
            continue;
        }
        let Ok(bytes) = std::fs::read(root.join(name)) else { continue };
        let Ok(text) = String::from_utf8(bytes) else { continue };
        // The review's own record quotes what it found.
        if name != "docs/superpowers/plans/layer-solidity/L7-web.md" {
            for (line, column) in double_encoded(&text) {
                offenders.push(format!("{name}:{line}:{column}: UTF-8 read as Windows-1252"));
            }
        }
        for (line, column, character) in control_characters(&text) {
            offenders.push(format!("{name}:{line}:{column}: U+{:04X}", u32::from(character)));
        }
    }
    assert!(offenders.is_empty(), "broken characters in tracked text:\n{}", offenders.join("\n"));
}

// L7-F18, L7.11
#[test]
fn text_read_as_windows_1252_is_found_and_accented_text_is_not() {
    assert_eq!(double_encoded("shell \u{E2}\u{20AC}\u{201D} once"), vec![(1, 7)], "an em dash");
    assert_eq!(double_encoded("x\ncaf\u{C3}\u{A9}"), vec![(2, 4)], "an e with an acute accent");
    assert_eq!(double_encoded("\u{F0}\u{178}\u{161}\u{20AC}"), vec![(1, 1)], "a rocket");
    assert_eq!(double_encoded("caf\u{E9} \u{2014} \u{C3}O P\u{C2}TE \u{AB}\u{C9}\u{BB}"), vec![]);
}

#[test]
fn control_characters_are_found_and_line_endings_are_not() {
    assert_eq!(control_characters("a\tb\r\nc\n"), Vec::new());
    assert_eq!(control_characters("ok\n/// its \u{8}reak"), vec![(2, 9, '\u{8}')]);
    assert_eq!(control_characters("lone\rreturn"), vec![(1, 5, '\r')]);
}
