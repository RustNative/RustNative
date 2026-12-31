//! The documentation obligation (`PLAN.md` 2.9 and 2.14): wherever the
//! project's prose shows a tree in one syntax, the same section shows it in
//! the other. Checked per section (a run of text under one heading) of
//! `README.md`, `PLAN.md`, and every guide under `docs/guides/`.
//!
//! A builder example is a `rust` block that constructs nodes (`Node::…`);
//! a markup example is one that writes an element (`rsx!`, or a line that
//! starts with `<Name`). A section may show a tree in only one syntax when
//! it says why, with `<!-- single-syntax: reason -->`. Likewise a section
//! styling a node shows the typed spelling (`VisualStyle`) and the class or
//! declaration spelling (`classes!`, `class="…"`), or says
//! `<!-- single-spelling: reason -->` (Milestone 58).

use std::path::{Path, PathBuf};

/// The workspace; `None` in a published copy of this crate, which has none to
/// read.
fn workspace() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("STANDARDS.md").is_file().then_some(root)
}

#[derive(Default)]
struct Section {
    heading: String,
    builder: usize,
    markup: usize,
    exempt: bool,
    typed_style: usize,
    utility_style: usize,
    style_exempt: bool,
}

fn sections(text: &str) -> Vec<Section> {
    let mut sections = vec![Section::default()];
    let mut in_block: Option<String> = None;
    let mut block = String::new();
    for line in text.lines() {
        if let Some(language) = &in_block {
            if line.trim_start().starts_with("```") {
                if let (true, Some(current)) = (language == "rust", sections.last_mut()) {
                    if block.contains("Node::") {
                        current.builder += 1;
                    }
                    let markup = block.contains("rsx!")
                        || block.lines().any(|code| {
                            let code = code.trim_start();
                            code.starts_with('<')
                                && code.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase())
                        });
                    if markup {
                        current.markup += 1;
                    }
                    current.typed_style += usize::from(typed_style(&block));
                    current.utility_style += usize::from(utility_style(&block));
                }
                in_block = None;
                block.clear();
            } else {
                block.push_str(line);
                block.push('\n');
            }
            continue;
        }
        if let Some(language) = line.trim_start().strip_prefix("```") {
            in_block = Some(language.trim().to_owned());
            continue;
        }
        if line.starts_with('#') {
            sections.push(Section { heading: line.to_owned(), ..Section::default() });
        }
        if line.contains("<!-- single-syntax:")
            && let Some(current) = sections.last_mut()
        {
            current.exempt = true;
        }
        if line.contains("<!-- single-spelling:")
            && let Some(current) = sections.last_mut()
        {
            current.style_exempt = true;
        }
    }
    sections
}

fn documents(root: &Path) -> Vec<PathBuf> {
    let mut guides = entries(&root.join("docs/guides"));
    guides.retain(|path| path.extension().is_some_and(|extension| extension == "md"));
    assert!(guides.len() > 1, "docs/guides holds more than its index: {guides:?}");
    let mut documents = vec![root.join("README.md"), root.join("PLAN.md")];
    documents.append(&mut guides);
    documents
}

/// How many sections of `text` show a tree, and what is wrong with each that
/// shows it, or a style, in one spelling only.
fn single_syntax_sections(text: &str) -> (usize, Vec<String>) {
    let (mut found, mut problems) = (0, Vec::new());
    for section in sections(text) {
        found += usize::from(section.builder > 0 || section.markup > 0);
        if !section.style_exempt && (section.typed_style > 0) != (section.utility_style > 0) {
            problems.push(format!(
                "{}: {} typed-style, {} class/declaration-style (style spellings)",
                section.heading, section.typed_style, section.utility_style
            ));
        }
        if !section.exempt && (section.builder > 0) != (section.markup > 0) {
            problems.push(format!(
                "{}: {} builder, {} markup",
                section.heading, section.builder, section.markup
            ));
        }
    }
    (found, problems)
}

/// Whether runnable code styles a node in the typed spelling.
fn typed_style(code: &str) -> bool {
    code.lines().any(|line| {
        !line.starts_with('#')
            && (line.contains("VisualStyle::new()") || line.contains(".with_state_style("))
    })
}

/// Whether runnable code styles a node in the utility or declaration
/// spelling.
fn utility_style(code: &str) -> bool {
    code.contains("classes!")
        || code.contains("styles!")
        || code.contains(" class=\"")
        || code.contains(" style=\"")
}

/// The Rust files under `directory`; fails when it cannot be read.
fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let (folders, files): (Vec<_>, Vec<_>) =
        entries(directory).into_iter().partition(|path| path.is_dir());
    let mut files: Vec<_> = files
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .collect();
    files.extend(folders.iter().flat_map(|folder| rust_files(folder)));
    files
}

/// What is in `directory`, in order; fails when it cannot be read.
fn entries(directory: &Path) -> Vec<PathBuf> {
    let read = || std::fs::read_dir(directory)?.map(|entry| Ok(entry?.path())).collect();
    let read: std::io::Result<Vec<_>> = read();
    let mut paths = read.unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
    paths.sort();
    paths
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// How many doc comment blocks (a run of `///` or `//!` lines) in `text` have
/// a runnable example that builds nodes, and the first line of each that has
/// no `rsx!` spelling beside it, or styles in one spelling only.
fn doc_examples(text: &str) -> (usize, Vec<String>) {
    let (mut found, mut problems) = (0, Vec::new());
    let mut block = String::new();
    let mut start = 0;
    for (number, line) in text.lines().enumerate().chain(std::iter::once((usize::MAX, ""))) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("///") || trimmed.starts_with("//!") {
            if block.is_empty() {
                start = number + 1;
            }
            block.push_str(trimmed);
            block.push('\n');
            continue;
        }
        // Only what is inside runnable code fences counts.
        let mut code = String::new();
        let mut open = false;
        let mut runnable = false;
        for doc_line in block.lines() {
            let content = doc_line.trim_start_matches("///").trim_start_matches("//!").trim_start();
            if let Some(language) = content.strip_prefix("```") {
                if open {
                    open = false;
                    runnable = false;
                } else {
                    open = true;
                    runnable = !matches!(
                        language.trim(),
                        "text" | "ignore" | "sh" | "toml" | "json" | "css"
                    );
                }
                continue;
            }
            if open && runnable {
                code.push_str(content);
                code.push('\n');
            }
        }
        let builds = code.lines().any(|line| !line.starts_with('#') && line.contains("Node::"));
        found += usize::from(builds);
        if builds && !code.contains("rsx!") && !block.contains("single-syntax:") {
            problems.push(start.to_string());
        }
        // Milestone 58: a style example shows both spellings.
        if typed_style(&code) != utility_style(&code) && !block.contains("single-spelling:") {
            problems.push(format!("{start} (style spellings)"));
        }
        block.clear();
    }
    (found, problems)
}

#[test]
fn every_runnable_doc_example_that_builds_a_tree_has_both_syntaxes() {
    let Some(root) = workspace() else { return };
    let (mut examples, mut problems) = (0, Vec::new());
    for krate in ["rustnative-core", "rustnative-headless", "rustnative-components"] {
        let files = rust_files(&root.join("crates").join(krate).join("src"));
        assert!(!files.is_empty(), "{krate} has files to read");
        for path in files {
            let (found, wrong) = doc_examples(&read(&path));
            examples += found;
            problems.extend(wrong.iter().map(|wrong| format!("{}:{wrong}", path.display())));
        }
    }
    assert!(examples > 0, "no example builds a tree: the check reads nothing");
    assert!(
        problems.is_empty(),
        "doc examples that build a tree in the builder syntax only (add an `rsx!` twin, or say \
         `single-syntax: reason` when the example is about the builder API itself; a style example shows \
         the typed spelling and the class/declaration spelling, or says `single-spelling: reason`):\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn every_documented_tree_is_shown_in_both_syntaxes() {
    let Some(root) = workspace() else { return };
    let (mut trees, mut problems) = (0, Vec::new());
    for document in documents(&root) {
        let (found, wrong) = single_syntax_sections(&read(&document));
        trees += found;
        problems.extend(wrong.iter().map(|wrong| format!("{} — {wrong}", document.display())));
    }
    assert!(trees > 0, "no document shows a tree: the check reads nothing");
    assert!(
        problems.is_empty(),
        "sections showing a tree in one syntax only:\n  {}",
        problems.join("\n  ")
    );
}

// Finding 14 of the hosts' second pass (its P4): what could not be read was
// passed over, and nothing showed that these find anything.
#[test]
fn a_section_or_an_example_in_one_syntax_is_found() {
    let block = |code: &str| format!("```rust\n{code}\n```\n");
    let builder = block("Node::label(\"a\", \"A\")");
    let markup = block("rsx! { <Label key=\"a\">\"A\"</Label> }");
    let typed = block("VisualStyle::new()");
    let classes = block("classes!(\"p-2\")");
    // How many trees it shows and how many faults it has as a section, and as
    // a doc comment, where a markup example alone is fine.
    for (text, section, comment) in [
        (format!("{builder}{markup}"), (1, 0), (1, 0)),
        (builder.clone(), (1, 1), (1, 1)),
        (markup.clone(), (1, 1), (0, 0)),
        (format!("{builder}\n# Two\n{markup}"), (2, 2), (1, 0)),
        (format!("<!-- single-syntax: why -->\n{builder}"), (1, 0), (1, 0)),
        (format!("{typed}{classes}"), (0, 0), (0, 0)),
        (typed.clone(), (0, 1), (0, 1)),
        (classes.clone(), (0, 1), (0, 1)),
        (format!("<!-- single-spelling: why -->\n{typed}"), (0, 0), (0, 0)),
    ] {
        let (trees, problems) = single_syntax_sections(&text);
        assert_eq!((trees, problems.len()), section, "{text}\n{problems:?}");
        let commented = format!("/// {}\n", text.replace('\n', "\n/// "));
        let (examples, problems) = doc_examples(&format!("{commented}struct A;\n"));
        assert_eq!((examples, problems.len()), comment, "{commented}\n{problems:?}");
    }
}

#[test]
#[should_panic(expected = "docs/guides")]
fn a_folder_of_guides_that_is_not_there_is_no_folder_without_a_fault() {
    documents(Path::new("nowhere"));
}
