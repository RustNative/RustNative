//! Style text is split by one scan (`src/scan.rs`, `L1-F5`): a second
//! hand-rolled `;` splitter in this crate or in `rustnative-macros` is how
//! the open-quote shape came back in fix round 1. Every `;` literal outside
//! the scan must be one of the uses below, each of which consumes the
//! scan's output or does not split.

use std::fs;
use std::path::Path;

const ALLOWED: &[(&str, &str)] = &[
    // The style file's statements, on the scan's top-level bytes.
    ("sheet.rs", "b';' if depth == 0 && braces == 0 => return (index + 1, None, scan.error()),"),
    // A statement's terminator, trimmed off one statement the scan ended.
    ("sheet.rs", ".trim_end_matches(';')"),
    // A declaration block, split by the scan itself.
    ("vocabulary.rs", "let (parts, scan) = split_scanned(input, b';');"),
    // A refusal of a value that holds `;`, not a split.
    ("web.rs", "matches!(c, ';' | '{' | '}' | '<' | '>' | '\\\\')"),
];

#[test]
fn style_text_is_split_by_one_scan() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for crate_source in [root.join("src"), root.join("../rustnative-macros/src")] {
        visit(&crate_source, &mut found);
    }
    assert!(found.is_empty(), "a `;` outside the one scan (src/scan.rs): {found:#?}");
}

fn visit(directory: &Path, found: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
    entries.sort();
    for path in entries {
        if path.is_dir() {
            visit(&path, found);
            continue;
        }
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if path.extension().is_none_or(|extension| extension != "rs") || name == "scan.rs" {
            continue;
        }
        let text =
            fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        for (number, line) in text.lines().enumerate() {
            let semicolon =
                ["';'", "\";\"", "b';'", "\\x3b"].iter().any(|literal| line.contains(literal));
            let allowed =
                ALLOWED.iter().any(|(file, pattern)| name == *file && line.contains(pattern));
            if semicolon && !allowed {
                found.push(format!("{}:{}: {}", path.display(), number + 1, line.trim()));
            }
        }
    }
}
