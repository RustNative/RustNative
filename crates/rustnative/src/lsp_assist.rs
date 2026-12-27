//! What `rustnative lsp` answers itself, in `.rsx` files and inside `rsx!`
//! in `.rs` files alike (`PLAN.md` Milestone 43): neither syntax gets
//! tooling the other lacks.
//!
//! - **Markup**: attribute completion, hover that names the builder method
//!   an attribute calls, and go-to-definition to that method.
//! - **Class strings** (`class="…"`, `style="…"`, `classes!("…")`,
//!   `styles!("…")`): completion of the vocabulary's classes, and hover that
//!   lists the properties a class sets and the token each value references
//!   (and what that token is in this project's `app.css`).
//! - **Diagnostics**: one that names a class or an attribute is narrowed to
//!   the word it names, not the whole string or macro call around it.
//! - **Structural editing** (`C56`): `rustnative/setAttribute`,
//!   `rustnative/insertElement`, `rustnative/removeElement`, and
//!   `rustnative/moveElement` answer with a workspace edit that changes
//!   only the element they are about (`crate::markup_edit`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use rustnative_style::Vocabulary;
use serde_json::{Value, json};

use crate::markup_edit::{self, ElementRange};

/// The byte offset of LSP position `(line, character)`. LSP counts a
/// position in UTF-16 code units, which `rustnative lsp` keeps both sides to
/// (`crate::lsp`). A position past the end of its line is the line's end,
/// and one past the last line is the text's, as the protocol has it.
#[must_use]
pub fn offset(text: &str, line: usize, character: usize) -> usize {
    let mut lines = text.split_inclusive('\n');
    let start: usize = lines.by_ref().take(line).map(str::len).sum();
    let line = lines.next().unwrap_or_default();
    let line = line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')).unwrap_or(line);
    start + bytes_of_units(line, character)
}

/// How many bytes the first `units` UTF-16 code units of `line` take. A
/// position inside a surrogate pair counts from where its character starts.
#[must_use]
pub fn bytes_of_units(line: &str, units: usize) -> usize {
    let mut passed = 0;
    line.char_indices()
        .find(|(_, character)| {
            passed += character.len_utf16();
            passed > units
        })
        .map_or(line.len(), |(at, _)| at)
}

/// How many UTF-16 code units `text` takes.
#[must_use]
pub fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The LSP position of byte `offset`.
#[must_use]
pub fn position(text: &str, offset: usize) -> Value {
    // An offset inside a character counts from where that character starts.
    let end = (0..=offset.min(text.len()))
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or_default();
    let before = text.get(..end).unwrap_or_default();
    let line = before.matches('\n').count();
    let character = before.rsplit('\n').next().map_or(0, units);
    json!({ "line": line, "character": character })
}

/// A position as the protocol writes it.
#[must_use]
pub fn line_and_character(position: &Value) -> Option<(usize, usize)> {
    let number = |key: &str| usize::try_from(position.get(key)?.as_u64()?).ok();
    Some((number("line")?, number("character")?))
}

fn range(text: &str, start: usize, end: usize) -> Value {
    json!({ "start": position(text, start), "end": position(text, end) })
}

/// A class or declaration string: where its content is, and which it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassString {
    /// The content's first byte (just inside the quote).
    pub start: usize,
    /// Just past its content (the closing quote).
    pub end: usize,
    /// A declaration block (`style=`, `styles!`) rather than classes.
    pub declarations: bool,
}

/// The class or declaration string `offset` is inside, if any.
#[must_use]
#[allow(
    clippy::string_slice,
    reason = "every index is a `find` position, or a marker's length past one"
)]
pub fn class_string_at(text: &str, offset: usize, rsx_file: bool) -> Option<ClassString> {
    // A string left open runs to the end of the text (`content_end`).
    let literal = |value: (usize, usize)| {
        (text.as_bytes().get(value.0) == Some(&b'"') && value.1 > value.0 + 1)
            .then(|| (value.0 + 1, markup_edit::content_end(text.as_bytes(), value.1, b'"')))
    };
    // An attribute of an element.
    let elements = markup_edit::scan(text, rsx_file);
    if let Some(element) = markup_edit::element_at(&elements, offset) {
        for attr in &element.attrs {
            if let Some((start, end)) = literal(attr.value) {
                if (start..=end).contains(&offset) && (attr.name == "class" || attr.name == "style")
                {
                    return Some(ClassString { start, end, declarations: attr.name == "style" });
                }
            }
        }
    }
    // A macro call.
    for (name, declarations) in [("classes!(\"", false), ("styles!(\"", true)] {
        let mut from = 0;
        while let Some(found) = text[from..].find(name) {
            let start = from + found + name.len();
            let end = start + text[start..].find('"').unwrap_or(text.len() - start);
            if (start..=end).contains(&offset) {
                return Some(ClassString { start, end, declarations });
            }
            from = end;
        }
    }
    None
}

/// The class under `offset` in `string` (whitespace-separated), and the part
/// before the cursor.
#[must_use]
#[allow(
    clippy::string_slice,
    reason = "`at` is moved back to a char boundary; `start` is one (`last_char_before`), and `end` \
              a `find` position"
)]
pub fn class_at(text: &str, string: ClassString, offset: usize) -> (String, String) {
    let content = text.get(string.start..string.end).unwrap_or_default();
    let mut at = offset.saturating_sub(string.start).min(content.len());
    while !content.is_char_boundary(at) {
        at -= 1;
    }
    let separator = |c: char| c.is_whitespace() || (string.declarations && c == ';');
    let start = markup_edit::last_char_before(content, at, separator).map_or(0, |(_, after)| after);
    let end = content[at..].find(separator).map_or(content.len(), |found| at + found);
    (content[start..end].to_owned(), content[start..at].to_owned())
}

/// The vocabulary for a file, as the build of its crate compiles it.
///
/// # Errors
///
/// The style file's mistake, at its position: the default theme in its
/// place would call the project's own classes unknown (L10-F29).
pub(crate) fn vocabulary_for(path: &Path) -> Result<Vocabulary, String> {
    crate::markup::crate_folder(path).map_or_else(
        || Ok(Vocabulary::defaults()),
        |project| crate::markup::vocabulary(project).map_err(|error| error.to_string()),
    )
}

/// Completion items for a class being typed: `prefix` is what is typed of
/// it so far, variants (`hover:`) kept.
#[must_use]
pub fn class_completion(vocabulary: &Vocabulary, prefix: &str) -> Value {
    let (variants, typed) =
        prefix.rsplit_once(':').map_or(("", prefix), |(before, after)| (before, after));
    let items: Vec<Value> = vocabulary
        .class_names()
        .into_iter()
        .filter(|name| name.starts_with(typed))
        .map(|name| {
            let label = if variants.is_empty() { name } else { format!("{variants}:{name}") };
            json!({ "label": label, "kind": 12, "detail": "class" })
        })
        .collect();
    json!(items)
}

/// Hover for a class: every property it sets and each token value
/// resolved.
#[must_use]
pub fn class_hover(vocabulary: &Vocabulary, class: &str, declarations: bool) -> Option<Value> {
    let resolved = if declarations {
        vocabulary.resolve_declarations(class)
    } else {
        vocabulary.resolve_classes(class)
    };
    let declarations = match resolved {
        Ok(declarations) if !declarations.is_empty() => declarations,
        Ok(_) => return None,
        Err(errors) => {
            let message =
                errors.iter().map(|error| error.message.clone()).collect::<Vec<_>>().join("\n");
            return Some(json!({ "contents": { "kind": "markdown", "value": message } }));
        }
    };
    let tokens = vocabulary.token_table();
    let lines: Vec<String> = declarations
        .iter()
        .map(|declaration| {
            let value = &declaration.declaration.value;
            let resolved = tokens
                .resolve(value)
                .map(|resolved| resolved.to_string())
                .filter(|resolved| *resolved != value.to_string())
                .map(|resolved| format!(" = `{resolved}`"))
                .unwrap_or_default();
            format!(
                "- `{}{}: {value}`{resolved}",
                declaration.condition, declaration.declaration.property
            )
        })
        .collect();
    Some(
        json!({ "contents": { "kind": "markdown", "value": format!("`{class}` sets:\n{}", lines.join("\n")) } }),
    )
}

/// The attribute of `element` whose name `offset` is on.
#[must_use]
pub fn attribute_at(element: &ElementRange, offset: usize) -> Option<&markup_edit::AttrRange> {
    element
        .attrs
        .iter()
        .find(|attr| (attr.name_start..=attr.name_start + attr.name.len()).contains(&offset))
}

/// Where `rustnative-core`'s source is, for a project around `path`.
///
/// Cargo is asked once for each state of the crate's `Cargo.toml`: its
/// answer takes a second or more in a large workspace (L10-F18).
fn framework_source(path: &Path) -> Option<PathBuf> {
    type Known = HashMap<PathBuf, (SystemTime, PathBuf)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

    let folder = crate::markup::crate_folder(path)?;
    // ponytail: a version changed in the workspace's `Cargo.toml` alone is
    // seen when the editor restarts; key by the lock file too if that bites.
    let written = folder.join("Cargo.toml").metadata().and_then(|file| file.modified()).ok()?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if let Some((asked, source)) = known.get(folder) {
        if *asked == written && source.is_dir() {
            return Some(source.clone());
        }
    }
    let metadata = crate::toolchain::cargo::metadata(folder, &[]).ok()?;
    let manifest = metadata["packages"]
        .as_array()?
        .iter()
        .find(|package| package["name"] == "rustnative-core")?["manifest_path"]
        .as_str()?;
    let source = Path::new(manifest).parent()?.join("src");
    known.insert(folder.to_path_buf(), (written, source.clone()));
    Some(source)
}

/// The definition of a builder method named as the element table names it
/// (`LayoutStyle::width`, `Node::with_class(…)`): the `fn` in the framework's
/// source, in the file that has an `impl` of its type.
#[must_use]
pub fn builder_method_location(method: &str, path: &Path) -> Option<Value> {
    let path_part = method.split('(').next()?;
    let (type_name, name) = path_part.rsplit_once("::")?;
    let source = framework_source(path)?;
    let files = crate::files::with_extension(&source, "rs").ok()?;
    let pattern = [format!("pub fn {name}("), format!("pub const fn {name}(")];
    let mut best: Option<(bool, PathBuf, usize)> = None;
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let has_impl = text.contains(&format!("impl {type_name} {{"));
        if let Some(at) = pattern.iter().filter_map(|pattern| text.find(pattern)).min() {
            if best.as_ref().is_none_or(|(impl_found, _, _)| has_impl && !impl_found) {
                best = Some((has_impl, file, at));
            }
        }
    }
    let (_, file, at) = best?;
    let text = std::fs::read_to_string(&file).ok()?;
    Some(json!({ "uri": crate::lsp::path_to_uri(&file), "range": range(&text, at, at) }))
}

/// A diagnostic's range narrowed to the first backticked word of its
/// message that occurs inside the range — the class or attribute it is
/// about, rather than the whole string or call.
#[must_use]
pub fn narrow(text: &str, diagnostic: &Value) -> Option<Value> {
    let message = diagnostic.get("message")?.as_str()?;
    let spanned_range = diagnostic.get("range")?;
    let at = |end: &str| {
        let (line, character) = line_and_character(&spanned_range[end])?;
        Some(offset(text, line, character))
    };
    let (start, end) = (at("start")?, at("end")?);
    let spanned = text.get(start..end)?;
    let named = message
        .split('`')
        .skip(1)
        .step_by(2)
        .find(|word| !word.is_empty() && spanned.contains(*word))?;
    if named.len() == spanned.len() {
        return None;
    }
    let at = start + spanned.find(named)?;
    Some(range(text, at, at + named.len()))
}

/// Answers a structural editing request with a workspace edit.
///
/// # Errors
///
/// The request names no element, or the edit cannot be made.
pub(crate) fn structural(
    method: &str,
    params: &Value,
    text: &str,
    rsx_file: bool,
) -> Result<Value, String> {
    let uri = params.pointer("/textDocument/uri").and_then(Value::as_str).ok_or("no document")?;
    let elements = markup_edit::scan(text, rsx_file);
    let element_at = |key: &str| -> Result<&ElementRange, String> {
        let position = params.get(key).ok_or_else(|| format!("no `{key}`"))?;
        let (line, character) =
            line_and_character(position).ok_or_else(|| format!("`{key}` is not a position"))?;
        markup_edit::element_at(&elements, offset(text, line, character))
            .ok_or_else(|| "no element there".to_owned())
    };
    let string =
        |key: &str| params.get(key).and_then(Value::as_str).ok_or_else(|| format!("no `{key}`"));
    let index = || {
        usize::try_from(params.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX))
            .unwrap_or(usize::MAX)
    };
    let edits = match method {
        "rustnative/setAttribute" => {
            vec![markup_edit::set_attribute(
                text,
                element_at("position")?,
                string("name")?,
                string("value")?,
            )]
        }
        "rustnative/removeElement" => {
            vec![markup_edit::remove_element(text, element_at("position")?)]
        }
        "rustnative/insertElement" => {
            vec![markup_edit::insert_element(
                text,
                element_at("parent")?,
                index(),
                string("markup")?,
            )?]
        }
        "rustnative/moveElement" => markup_edit::move_element(
            text,
            element_at("position")?,
            element_at("parent")?,
            index(),
        )?,
        other => return Err(format!("`{other}` is not a structural edit")),
    };
    let text_edits: Vec<Value> = edits
        .iter()
        .map(|edit| json!({ "range": range(text, edit.start, edit.end), "newText": edit.new_text }))
        .collect();
    Ok(json!({ "changes": { uri: text_edits } }))
}

#[cfg(test)]
#[allow(clippy::string_slice, reason = "tests slice at offsets they found")]
mod tests {
    use super::*;

    const FILE: &str = "fn view() -> Node {\n    rsx! {\n        <Column key=\"root\" class=\"p-4 bg-blue-500\">\n            <Label key=\"a\" text=\"A\" />\n        </Column>\n    }\n}\nconst X: DeclarationSet = classes!(\"text-lg font-bold\");\n";

    // L10-F2
    #[test]
    fn a_position_is_counted_in_utf_16_code_units() {
        let text = "a\u{1F600}b\r\né\u{20000}c\n";
        for (at, line, character) in [(0, 0, 0), (1, 0, 1), (5, 0, 3), (6, 0, 4)] {
            assert_eq!(offset(text, line, character), at);
            assert_eq!(position(text, at), json!({ "line": line, "character": character }));
        }
        let second = text.find('é').unwrap();
        assert_eq!(offset(text, 1, 3), text.find('c').unwrap());
        assert_eq!(position(text, text.find('c').unwrap()), json!({ "line": 1, "character": 3 }));
        assert_eq!(offset(text, 0, 2), 1, "inside a surrogate pair: its character's start");
        assert_eq!(offset(text, 0, 99), 6, "past the end of a line is its end, before the break");
        assert_eq!(offset(text, 1, 0), second);
        assert_eq!(offset(text, 9, 0), text.len(), "past the last line is the end");
    }

    // L10-F29, L10.14
    #[test]
    fn classes_complete_against_the_style_file_the_project_names() {
        let root = std::env::temp_dir().join(format!("rn-lsp-style-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        write("Cargo.toml", "[package]\nname = \"x\"\n");
        write("rustnative.toml", "[style]\nfile = \"theme.css\"\n");
        write("theme.css", "@theme {\n  --color-brand: #336699;\n}\n");
        write("app.css", "not the style file {");
        let file = root.join("src/app.rsx");
        let names = vocabulary_for(&file).unwrap().class_names();
        assert!(names.iter().any(|name| name == "bg-brand"), "the named file's token");
        write("theme.css", "@theme { --color-brand }");
        let error = vocabulary_for(&file).unwrap_err();
        assert!(error.contains("theme.css:"), "the mistake is named, not replaced: {error}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_class_string_left_open_before_a_multibyte_character_is_read_to_the_end() {
        for text in ["<Label class=\"p-2 é", "<Label class=\"é", "rsx! { <Label class=\"\u{1F600}"]
        {
            let rsx_file = !text.starts_with("rsx!");
            for at in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                if let Some(string) = class_string_at(text, at, rsx_file) {
                    assert!(
                        text.is_char_boundary(string.start) && text.is_char_boundary(string.end)
                    );
                    let (class, typed) = class_at(text, string, at);
                    assert!(class.len() <= text.len() && typed.len() <= text.len());
                }
            }
        }
    }

    // U32 re-review 2, R2: a class string whose separator is a multibyte
    // whitespace character (the ideographic space a CJK IME types, a
    // no-break space) was sliced one byte past the separator's start.
    #[test]
    fn classes_separated_by_multibyte_whitespace_are_read_at_char_boundaries() {
        for separator in ["\u{3000}", "\u{a0}", "e\u{301} ", "\u{1F600} "] {
            let text = format!("<Label class=\"p-2{separator}bg\" />");
            let end = text.rfind('"').unwrap();
            for at in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                if let Some(string) = class_string_at(&text, at, true) {
                    let (class, typed) = class_at(&text, string, at);
                    assert!(class.len() <= text.len() && typed.len() <= text.len());
                }
            }
            let string = class_string_at(&text, end, true).unwrap();
            assert_eq!(class_at(&text, string, end), ("bg".to_owned(), "bg".to_owned()), "{text}");
        }
    }

    #[test]
    fn class_strings_are_found_in_attributes_and_macro_calls() {
        let in_attr = FILE.find("bg-blue").unwrap() + 3;
        let string = class_string_at(FILE, in_attr, false).unwrap();
        assert!(!string.declarations);
        assert_eq!(class_at(FILE, string, in_attr), ("bg-blue-500".to_owned(), "bg-".to_owned()));
        let in_macro = FILE.find("font-bold").unwrap() + 4;
        let string = class_string_at(FILE, in_macro, false).unwrap();
        assert_eq!(class_at(FILE, string, in_macro).0, "font-bold");
        assert!(class_string_at(FILE, FILE.find("key=\"a\"").unwrap() + 5, false).is_none());
    }

    #[test]
    fn classes_complete_with_variants_and_hover_names_properties_and_tokens() {
        let vocabulary = Vocabulary::defaults();
        let items = class_completion(&vocabulary, "hover:bg-bl");
        let labels: Vec<&str> =
            items.as_array().unwrap().iter().filter_map(|item| item["label"].as_str()).collect();
        assert!(labels.contains(&"hover:bg-blue-500"), "{labels:?}");
        let hover = class_hover(&vocabulary, "bg-blue-500", false).unwrap();
        let text = hover["contents"]["value"].as_str().unwrap();
        assert!(text.contains("background-color: var(--color-blue-500)"), "{text}");
        assert!(text.contains(" = `"), "the token's value: {text}");
        let unknown = class_hover(&vocabulary, "bg-blu-500", false).unwrap();
        assert!(unknown["contents"]["value"].as_str().unwrap().contains("did you mean"));
    }

    #[test]
    fn a_diagnostic_is_narrowed_to_the_class_it_names() {
        let start = FILE.find("\"p-4").unwrap();
        let end = FILE[start + 1..].find('"').unwrap() + start + 2;
        let diagnostic = json!({
            "range": range(FILE, start, end),
            "message": "`bg-blue-500` is not a class in the vocabulary — did you mean `bg-blue-400`?",
        });
        let narrowed = narrow(FILE, &diagnostic).unwrap();
        let at = FILE.find("bg-blue-500").unwrap();
        assert_eq!(narrowed, range(FILE, at, at + "bg-blue-500".len()));
        assert!(
            narrow(FILE, &json!({ "range": range(FILE, at, at + 11), "message": "`bg-blue-500`" }))
                .is_none(),
            "already narrow"
        );
    }

    #[test]
    fn structural_requests_answer_with_edits_to_one_element() {
        let label = position(FILE, FILE.find("<Label").unwrap() + 1);
        let params = json!({ "textDocument": { "uri": "file:///a.rs" }, "position": label, "name": "text", "value": "\"B\"" });
        let edit = structural("rustnative/setAttribute", &params, FILE, false).unwrap();
        let edits = &edit["changes"]["file:///a.rs"];
        assert_eq!(edits.as_array().unwrap().len(), 1);
        assert_eq!(edits[0]["newText"], json!("\"B\""));
        let column = position(FILE, FILE.find("<Column").unwrap() + 1);
        let insert = json!({ "textDocument": { "uri": "file:///a.rs" }, "parent": column, "index": 0, "markup": "<Button key=\"b\" text=\"B\" />" });
        assert!(structural("rustnative/insertElement", &insert, FILE, false).is_ok());
        assert!(structural("rustnative/renameElement", &insert, FILE, false).is_err());
    }

    #[test]
    fn an_attribute_s_definition_is_the_builder_method_it_calls() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lsp_assist.rs");
        let location = builder_method_location("LayoutStyle::width", &here).unwrap();
        let uri = location["uri"].as_str().unwrap();
        assert!(uri.ends_with("rustnative-core/src/geometry/constraints.rs"), "{uri}");
        let line = usize::try_from(location["range"]["start"]["line"].as_u64().unwrap()).unwrap();
        // `file:///C:/…` on Windows, `file:///home/…` elsewhere.
        let path = uri.trim_start_matches("file://");
        let path = if cfg!(windows) { path.trim_start_matches('/') } else { path };
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.lines().nth(line).unwrap().contains("fn width("));
    }
}
