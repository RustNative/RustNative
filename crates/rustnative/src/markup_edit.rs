//! Where markup is in a file, element by element, and edits to it that
//! touch nothing else (`PLAN.md` Milestone 43, `C56`): the structural
//! editing API a visual designer can drive through `rustnative lsp`, and
//! what the language server uses to find the element, attribute, or class
//! string under the cursor.
//!
//! The scanner works on text, not tokens, so the edits are text edits of
//! exactly the element or attribute they change. Formatting and comments
//! outside the edited span are untouched. It finds markup where the
//! compiler does: in a `.rsx` file, an element begins with `<` and a
//! capitalized name after an opening delimiter, a comma, `=`, `>`, a
//! closure's `|`, or the file's start; in a `.rs` file, only inside an
//! `rsx!` invocation.

use rustnative_markup::MAX_DEPTH;

/// One attribute, by byte offsets into the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrRange {
    /// Its name.
    pub name: String,
    /// Where its name starts.
    pub name_start: usize,
    /// Where its value starts and ends (the quotes or braces included),
    /// or its name's end for a flag written without one.
    pub value: (usize, usize),
}

/// One element, by byte offsets into the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementRange {
    /// Its name as written.
    pub name: String,
    /// Where its `<` is.
    pub start: usize,
    /// Just past its opening tag's `>`.
    pub open_end: usize,
    /// Just past its last `>` (the closing tag's, or the self-closing one).
    pub end: usize,
    /// Whether it closes itself.
    pub self_closing: bool,
    /// Its attributes.
    pub attrs: Vec<AttrRange>,
    /// Its child elements (including ones inside braced expressions).
    pub children: Vec<ElementRange>,
}

impl ElementRange {
    /// The innermost element whose extent contains `offset`, starting here.
    #[must_use]
    pub fn at(&self, offset: usize) -> Option<&Self> {
        if offset < self.start || offset >= self.end {
            return None;
        }
        self.children.iter().find_map(|child| child.at(offset)).or(Some(self))
    }
}

/// The regions of `text` that hold markup: all of it for a `.rsx` file,
/// the bodies of `rsx!` invocations for a `.rs` file.
#[must_use]
#[allow(
    clippy::string_slice,
    reason = "a byte scanner: every offset is at or just past an ASCII byte, or the end of the text (`content_end`)"
)]
pub fn regions(text: &str, rsx_file: bool) -> Vec<(usize, usize)> {
    if rsx_file {
        return vec![(0, text.len())];
    }
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find("rsx!") {
        let at = from + found + 4;
        from = at;
        let Some(open) = text[at..].find(|c: char| !c.is_whitespace()).map(|skip| at + skip) else {
            break;
        };
        let (opening, closing) = match bytes[open] {
            b'{' => (b'{', b'}'),
            b'(' => (b'(', b')'),
            b'[' => (b'[', b']'),
            _ => continue,
        };
        let mut depth = 0_i32;
        let mut index = open;
        while index < bytes.len() {
            if let Some(after) = skip_opaque(bytes, index) {
                index = after;
                continue;
            }
            if bytes[index] == opening {
                depth += 1;
            } else if bytes[index] == closing {
                depth -= 1;
                if depth == 0 {
                    out.push((open + 1, index));
                    from = index;
                    break;
                }
            }
            index += 1;
        }
    }
    out
}

/// The index just past the string literal starting at `start` (a `"`).
fn skip_string(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// The index just past the text starting at `index` that markup is never in:
/// a string (raw ones included), a character, or a comment. `None` when none
/// starts there. The one place the scanner decides this, by Rust's own
/// rules, so it and `rustnative-markup` see the same elements (L10-F18).
fn skip_opaque(bytes: &[u8], index: usize) -> Option<usize> {
    let at = |ahead: usize| bytes.get(index + ahead).copied();
    let end_at = |from: usize, end: &[u8]| {
        bytes
            .get(from..)
            .and_then(|rest| rest.windows(end.len()).position(|window| window == end))
            .map_or(bytes.len(), |found| from + found + end.len())
    };
    match at(0)? {
        b'"' => Some(skip_string(bytes, index)),
        // `r"…"`, `r#"…"#`, `br"…"`; not the `r` that ends a name.
        b'r' => {
            let before = bytes.get(..index).unwrap_or_default();
            let before = before.strip_suffix(b"b").unwrap_or(before);
            if before.last().is_some_and(|&byte| is_name_byte(byte)) {
                return None;
            }
            let hashes = bytes.iter().skip(index + 1).take_while(|&&byte| byte == b'#').count();
            (at(1 + hashes) == Some(b'"')).then(|| {
                let mut end = vec![b'"'];
                end.resize(1 + hashes, b'#');
                end_at(index + 2 + hashes, &end)
            })
        }
        // A character, and not a lifetime (`'a`).
        b'\'' if at(1) == Some(b'\\') => Some(end_at(index + 3, b"'")),
        b'\'' => {
            let width = match at(1)? {
                0..=0x7f => 1,
                0x80..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0.. => 4,
            };
            (at(1 + width) == Some(b'\'')).then_some(index + width + 2)
        }
        b'/' if at(1) == Some(b'/') => Some(end_at(index, b"\n")),
        b'/' if at(1) == Some(b'*') => {
            // They nest.
            let mut depth = 0_usize;
            let mut next = index;
            while next < bytes.len() {
                match bytes.get(next..next + 2) {
                    Some(b"/*") => depth += 1,
                    Some(b"*/") => depth -= 1,
                    _ => {
                        next += 1;
                        continue;
                    }
                }
                next += 2;
                if depth == 0 {
                    return Some(next);
                }
            }
            Some(bytes.len())
        }
        _ => None,
    }
}

/// Where the content of a delimited run (a string or a braced block) that
/// [`skip_string`] or [`skip_braces`] ended at `end` stops: just before its
/// closing `close`, or at `end` itself when the run was left open to the end
/// of the text. Never `end - 1` blindly: an open run's last byte may be the
/// end of a multibyte character, and one byte back is inside it.
pub(crate) fn content_end(bytes: &[u8], end: usize, close: u8) -> usize {
    if end > 0 && bytes.get(end - 1) == Some(&close) { end - 1 } else { end }
}

/// The last character before `at` in `text` that `pattern` matches, as
/// (its first byte, just past it): both char boundaries whatever its width
/// (U32 re-review 2, R2: `rfind(char::is_whitespace) + 1` landed inside a
/// U+3000 or U+00A0). `None` when there is none, or `at` is not a char
/// boundary.
pub(crate) fn last_char_before(
    text: &str,
    at: usize,
    pattern: impl Fn(char) -> bool,
) -> Option<(usize, usize)> {
    let (index, found) = text.get(..at)?.char_indices().rev().find(|&(_, c)| pattern(c))?;
    Some((index, index + found.len_utf8()))
}

/// Where the line holding byte `at` starts.
fn line_start(text: &str, at: usize) -> usize {
    last_char_before(text, at, |c| c == '\n').map_or(0, |(_, after)| after)
}

/// The index just past the braced block starting at `start` (a `{`).
fn skip_braces(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0_i32;
    let mut index = start;
    while index < bytes.len() {
        if let Some(after) = skip_opaque(bytes, index) {
            index = after;
            continue;
        }
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
        index += 1;
    }
    bytes.len()
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b':'
}

/// Whether an element can begin at `index` (a `<`): a capitalized name
/// follows, and what precedes it is not an identifier (so `Vec<String>` is
/// not an element).
fn element_starts(bytes: &[u8], index: usize, region_start: usize) -> bool {
    if bytes.get(index) != Some(&b'<') {
        return false;
    }
    let next = bytes.get(index + 1).copied().unwrap_or(b' ');
    if !next.is_ascii_uppercase() && !next.is_ascii_lowercase() {
        return false;
    }
    let previous = bytes[region_start..index].iter().rev().find(|byte| !byte.is_ascii_whitespace());
    let name_end =
        (index + 1..bytes.len()).find(|&at| !is_name_byte(bytes[at])).unwrap_or(bytes.len());
    let capitalized = bytes[index + 1..name_end]
        .rsplit(|byte| *byte == b':')
        .next()
        .and_then(|last| last.first())
        .is_some_and(u8::is_ascii_uppercase);
    capitalized
        && previous.is_none_or(|byte| {
            matches!(byte, b'(' | b'[' | b'{' | b'}' | b',' | b'=' | b'>' | b';' | b'|')
        })
}

/// Every top-level element in `text[start..end]`.
#[must_use]
pub fn elements(text: &str, start: usize, end: usize) -> Vec<ElementRange> {
    elements_within(text, start, end, 0, &mut Failed::new())
}

/// Where no element was found: where it would start, and the end of what was
/// searched. Markup that is still being typed closes nothing, and each tag
/// left open would otherwise search what follows it again for every tag
/// around it: twice as long for each one.
type Failed = std::collections::HashSet<(usize, usize)>;

/// [`elements`], inside `depth` others.
fn elements_within(
    text: &str,
    start: usize,
    end: usize,
    depth: usize,
    failed: &mut Failed,
) -> Vec<ElementRange> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = start;
    while index < end {
        if let Some(after) = skip_opaque(bytes, index) {
            index = after;
            continue;
        }
        match bytes[index] {
            b'<' if element_starts(bytes, index, start) => {
                match element(text, index, end, depth, failed) {
                    Some(element) => {
                        index = element.end;
                        out.push(element);
                    }
                    None => index += 1,
                }
            }
            _ => index += 1,
        }
    }
    out
}

/// The element whose `<` is at `start`, inside `depth` others. One deeper
/// than the parser accepts is not an element: text being typed, or pasted,
/// can nest further than the stack goes.
fn element(
    text: &str,
    start: usize,
    limit: usize,
    depth: usize,
    failed: &mut Failed,
) -> Option<ElementRange> {
    if depth >= MAX_DEPTH || failed.contains(&(start, limit)) {
        return None;
    }
    let found = read_element(text, start, limit, depth, failed);
    if found.is_none() {
        failed.insert((start, limit));
    }
    found
}

#[allow(
    clippy::string_slice,
    reason = "a byte scanner: every offset is at or just past an ASCII byte, or the end of the text (`content_end`)"
)]
fn read_element(
    text: &str,
    start: usize,
    limit: usize,
    depth: usize,
    failed: &mut Failed,
) -> Option<ElementRange> {
    let bytes = text.as_bytes();
    let name_end = (start + 1..limit).find(|&at| !is_name_byte(bytes[at]))?;
    let name = text[start + 1..name_end].to_owned();
    let mut attrs = Vec::new();
    let mut index = name_end;
    let (open_end, self_closing) = loop {
        let byte = *bytes.get(index)?;
        if index >= limit {
            return None;
        }
        if let Some(after) = skip_opaque(bytes, index) {
            index = after;
            continue;
        }
        match byte {
            b'/' if bytes.get(index + 1) == Some(&b'>') => break (index + 2, true),
            b'>' => break (index + 1, false),
            b'{' => index = skip_braces(bytes, index),
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let name_start = index;
                while index < limit
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let attr_name = text[name_start..index].to_owned();
                let mut after = index;
                while after < limit && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                if bytes.get(after) == Some(&b'=') {
                    let mut value_start = after + 1;
                    while value_start < limit && bytes[value_start].is_ascii_whitespace() {
                        value_start += 1;
                    }
                    let opaque = skip_opaque(bytes, value_start);
                    let value_end = match bytes.get(value_start) {
                        _ if opaque.is_some() => opaque.unwrap_or(limit),
                        Some(b'{') => skip_braces(bytes, value_start),
                        _ => (value_start..limit)
                            .find(|&at| {
                                bytes[at].is_ascii_whitespace()
                                    || bytes[at] == b'>'
                                    || bytes[at] == b'/'
                            })
                            .unwrap_or(limit),
                    };
                    attrs.push(AttrRange {
                        name: attr_name,
                        name_start,
                        value: (value_start, value_end),
                    });
                    index = value_end;
                } else {
                    attrs.push(AttrRange { name: attr_name, name_start, value: (index, index) });
                }
            }
            _ => index += 1,
        }
    };
    if self_closing {
        return Some(ElementRange {
            name,
            start,
            open_end,
            end: open_end,
            self_closing,
            attrs,
            children: Vec::new(),
        });
    }
    // The children, up to this element's own closing tag.
    let closing = format!("</{name}>");
    let mut children = Vec::new();
    let mut index = open_end;
    while index < limit {
        if let Some(after) = skip_opaque(bytes, index) {
            index = after;
            continue;
        }
        match bytes[index] {
            b'{' => {
                let block_end = skip_braces(bytes, index);
                let content = content_end(bytes, block_end, b'}');
                children.extend(elements_within(text, index + 1, content, depth + 1, failed));
                index = block_end;
            }
            b'<' if text[index..].starts_with(&closing) => {
                let end = index + closing.len();
                return Some(ElementRange {
                    name,
                    start,
                    open_end,
                    end,
                    self_closing,
                    attrs,
                    children,
                });
            }
            b'<' if element_starts(bytes, index, open_end)
                || bytes.get(index + 1).is_some_and(u8::is_ascii_uppercase) =>
            {
                let child = element(text, index, limit, depth + 1, failed)?;
                index = child.end;
                children.push(child);
            }
            _ => index += 1,
        }
    }
    None
}

/// Every element in the file, top level first.
#[must_use]
pub fn scan(text: &str, rsx_file: bool) -> Vec<ElementRange> {
    regions(text, rsx_file)
        .into_iter()
        .flat_map(|(start, end)| elements(text, start, end))
        .collect()
}

/// The innermost element containing `offset`.
#[must_use]
pub fn element_at(elements: &[ElementRange], offset: usize) -> Option<&ElementRange> {
    elements.iter().find_map(|element| element.at(offset))
}

/// One replacement: `text[start..end]` becomes `new_text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Where it starts.
    pub start: usize,
    /// Where it ends.
    pub end: usize,
    /// What replaces it.
    pub new_text: String,
}

/// Applies `edits` (in any order, not overlapping) to `text`.
#[cfg(test)]
#[must_use]
pub fn apply(text: &str, edits: &[Edit]) -> String {
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    let mut out = text.to_owned();
    for edit in sorted {
        out.replace_range(edit.start..edit.end, &edit.new_text);
    }
    out
}

/// The whitespace at the start of the line `offset` is on.
#[allow(
    clippy::string_slice,
    reason = "element offsets come from `scan`, so they are char boundaries"
)]
fn indentation(text: &str, offset: usize) -> &str {
    let line = &text[line_start(text, offset)..];
    &line[..line.len() - line.trim_start().len()]
}

/// Sets attribute `name` of `element` to `value` (as written:
/// `"Save"`, `{count}`), replacing its value or adding it after the last
/// attribute.
#[must_use]
#[allow(
    clippy::string_slice,
    reason = "element offsets come from `scan`, so they are char boundaries"
)]
pub fn set_attribute(text: &str, element: &ElementRange, name: &str, value: &str) -> Edit {
    if let Some(attr) = element.attrs.iter().find(|attr| attr.name == name) {
        if attr.value.0 == attr.value.1 {
            // A flag written without a value: give it one.
            return Edit { start: attr.value.0, end: attr.value.1, new_text: format!("={value}") };
        }
        return Edit { start: attr.value.0, end: attr.value.1, new_text: value.to_owned() };
    }
    let at =
        element.attrs.last().map_or(element.start + 1 + element.name.len(), |attr| attr.value.1);
    // Written on its own line when the element's attributes are.
    let multiline = element
        .attrs
        .last()
        .is_some_and(|attr| text[element.start..attr.name_start].contains('\n'));
    let separator = if multiline {
        let last = element.attrs.last().map_or(element.start, |attr| attr.name_start);
        format!("\n{}", indentation(text, last))
    } else {
        " ".to_owned()
    };
    Edit { start: at, end: at, new_text: format!("{separator}{name}={value}") }
}

/// Removes `element`, and the line it stood on when it stood alone.
#[must_use]
#[allow(
    clippy::string_slice,
    reason = "element offsets come from `scan`, so they are char boundaries"
)]
pub fn remove_element(text: &str, element: &ElementRange) -> Edit {
    let newline = last_char_before(text, element.start, |c| c == '\n');
    let line_start = newline.map_or(0, |(_, after)| after);
    let alone_before = text[line_start..element.start].trim().is_empty();
    let line_end = text[element.end..].find('\n').map_or(text.len(), |at| element.end + at);
    let alone_after = text[element.end..line_end].trim().is_empty();
    if let (true, true, Some((line_break, _))) = (alone_before, alone_after, newline) {
        // The whole line, and the line break that ended the previous one.
        return Edit { start: line_break, end: line_end, new_text: String::new() };
    }
    Edit { start: element.start, end: element.end, new_text: String::new() }
}

/// Inserts `markup` as child `index` of `parent` (appending past the end),
/// on its own line, indented like its siblings.
///
/// # Errors
///
/// `parent` closes itself, so it has no children to insert among.
#[allow(
    clippy::string_slice,
    reason = "element offsets come from `scan`, so they are char boundaries"
)]
pub(crate) fn insert_element(
    text: &str,
    parent: &ElementRange,
    index: usize,
    markup: &str,
) -> Result<Edit, String> {
    if parent.self_closing {
        return Err(format!("`<{} />` closes itself: it has no children", parent.name));
    }
    let child_indent = parent.children.first().map_or_else(
        || format!("{}    ", indentation(text, parent.start)),
        |child| indentation(text, child.start).to_owned(),
    );
    let indented = markup.lines().collect::<Vec<_>>().join(&format!("\n{child_indent}"));
    // Before the child it goes before, or before the closing tag.
    let at = parent
        .children
        .get(index)
        .map_or(parent.end - parent.name.len() - 3, |before| before.start);
    let line_start = line_start(text, at);
    Ok(if text[line_start..at].trim().is_empty() {
        Edit { start: line_start, end: line_start, new_text: format!("{child_indent}{indented}\n") }
    } else {
        Edit { start: at, end: at, new_text: indented }
    })
}

/// Moves `element` to be child `index` of `parent`, as two edits.
///
/// # Errors
///
/// As [`insert_element`], or `parent` is inside `element`.
#[allow(
    clippy::string_slice,
    reason = "element offsets come from `scan`, so they are char boundaries"
)]
pub(crate) fn move_element(
    text: &str,
    element: &ElementRange,
    parent: &ElementRange,
    index: usize,
) -> Result<Vec<Edit>, String> {
    if parent.start >= element.start && parent.end <= element.end {
        return Err("an element cannot move into itself".into());
    }
    let markup = text[element.start..element.end].to_owned();
    // Its own lines lose their old indentation and take the new one.
    let old_indent = indentation(text, element.start);
    let markup: Vec<&str> = markup.lines().collect();
    let markup = markup
        .iter()
        .enumerate()
        .map(
            |(line, text)| {
                if line == 0 { *text } else { text.strip_prefix(old_indent).unwrap_or(text) }
            },
        )
        .collect::<Vec<_>>()
        .join("\n");
    Ok(vec![remove_element(text, element), insert_element(text, parent, index, &markup)?])
}

#[cfg(test)]
#[allow(clippy::string_slice, reason = "tests slice at ranges the scanner reported")]
mod tests {
    use super::*;

    const FILE: &str = r#"use rustnative_core::{Node, rsx};

// A comment the edits must keep.
fn view(items: Vec<String>) -> Node {
    rsx! {
        <Column key="root" gap=4>
            <Label key="title" text="Hello" />
            // A comment between children.
            {items.iter().map(|item| <Label key={item.clone()} text={item.clone()} />)}
            <Button
                key="save"
                text="Save"
            />
        </Column>
    }
}
"#;

    fn root() -> ElementRange {
        let elements = scan(FILE, false);
        assert_eq!(elements.len(), 1, "{elements:?}");
        elements[0].clone()
    }

    #[test]
    fn the_scanner_finds_elements_attributes_and_nested_markup_but_not_generics() {
        let root = root();
        assert_eq!(root.name, "Column");
        assert_eq!(
            root.attrs.iter().map(|attr| attr.name.as_str()).collect::<Vec<_>>(),
            ["key", "gap"]
        );
        let names: Vec<&str> = root.children.iter().map(|child| child.name.as_str()).collect();
        assert_eq!(names, ["Label", "Label", "Button"], "the braced map's element is a child too");
        let save = &root.children[2];
        assert_eq!(&FILE[save.attrs[1].value.0..save.attrs[1].value.1], "\"Save\"");
        let offset = FILE.find("Save").unwrap();
        assert_eq!(
            element_at(std::slice::from_ref(&root), offset).map(|element| element.name.as_str()),
            Some("Button")
        );
        // A `.rsx` file is markup throughout, with Rust around it.
        let rsx = "fn f() -> Vec<Node> {\n    vec![<Label key=\"a\" text=\"A\" />]\n}\n";
        let found = scan(rsx, true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Label");
    }

    #[test]
    fn setting_an_attribute_touches_only_its_value_or_adds_it_in_the_element_s_style() {
        let root = root();
        let title = &root.children[0];
        let edited = apply(FILE, &[set_attribute(FILE, title, "text", "\"Hi\"")]);
        assert!(edited.contains(r#"<Label key="title" text="Hi" />"#));
        assert!(edited.contains("// A comment the edits must keep."));
        let added = apply(FILE, &[set_attribute(FILE, title, "opacity", "{0.5}")]);
        assert!(added.contains(r#"<Label key="title" text="Hello" opacity={0.5} />"#), "{added}");
        // Attributes one per line get the new one on its own line.
        let save = &root.children[2];
        let added = apply(FILE, &[set_attribute(FILE, save, "disabled", "{true}")]);
        assert!(
            added.contains(
                "                text=\"Save\"\n                disabled={true}\n            />"
            ),
            "{added}"
        );
    }

    #[test]
    fn removing_inserting_and_moving_keep_everything_else() {
        let root = root();
        let removed = apply(FILE, &[remove_element(FILE, &root.children[0])]);
        assert!(!removed.contains("key=\"title\""));
        assert!(
            removed.contains(
                "        <Column key=\"root\" gap=4>\n            // A comment between children."
            ),
            "{removed}"
        );

        let inserted = apply(
            FILE,
            &[insert_element(FILE, &root, 0, "<Label key=\"new\" text=\"New\" />").unwrap()],
        );
        assert!(inserted.contains("gap=4>\n            <Label key=\"new\" text=\"New\" />\n            <Label key=\"title\""), "{inserted}");
        let appended = apply(
            FILE,
            &[insert_element(FILE, &root, 9, "<Label key=\"end\" text=\"End\" />").unwrap()],
        );
        assert!(
            appended.contains(
                "            />\n            <Label key=\"end\" text=\"End\" />\n        </Column>"
            ),
            "{appended}"
        );
        assert!(insert_element(FILE, &root.children[0], 0, "<Label />").is_err());

        let moved = apply(FILE, &move_element(FILE, &root.children[0], &root, 9).unwrap());
        let title = moved.find("key=\"title\"").unwrap();
        assert!(title > moved.find("key=\"save\"").unwrap(), "moved to the end: {moved}");
        assert_eq!(moved.matches("key=\"title\"").count(), 1);
        assert!(move_element(FILE, &root, &root.children[0], 0).is_err());
    }

    /// Every offset `scan` reports is a char boundary, so the edits and the
    /// LSP can slice at it. A block or string left open runs to the end of
    /// the text; its content must not end one byte before that, inside a
    /// character.
    fn assert_boundaries(text: &str, elements: &[ElementRange]) {
        for element in elements {
            let mut offsets = vec![element.start, element.open_end, element.end];
            for attr in &element.attrs {
                offsets.extend([attr.name_start, attr.value.0, attr.value.1]);
            }
            for offset in offsets {
                assert!(text.is_char_boundary(offset), "{offset} in {text:?}");
            }
            assert_boundaries(text, &element.children);
        }
    }

    // L10-F18 (4): the scanner and the parser read the same elements.
    #[test]
    fn the_scanner_finds_what_the_parser_does() {
        use rustnative_markup::ast::{Child, Element};
        fn names(element: &Element, into: &mut Vec<String>) {
            into.push(element.name_string());
            for child in &element.children {
                if let Child::Element(child) = child {
                    names(child, into);
                }
            }
        }
        fn scanned(element: &ElementRange, into: &mut Vec<String>) {
            into.push(element.name.clone());
            element.children.iter().for_each(|child| scanned(child, into));
        }
        for markup in [
            r##"<Column key="a"><Label key="b" text=r#"a "quoted" </Column> <A />"# /><Label key="c" text="x" /></Column>"##,
            r#"<Column key="a"><Label key="b" text={sep('"')} /><Label key="c" text="x" /></Column>"#,
            r"<Column key={'}'}><Label key={'\''} text={f::<'a>()} /></Column>",
            "<Column key=\"a\">/* <Label /> \" /* { */ */<Label key=\"b\" text=\"x\" /></Column>",
            "<Column key=\"a\" // it's \"one\n>// }\n<Label key=\"b\" text=\"x\" /></Column>",
            r#"<Column key="é"><Label key={'é'} text={br"\"} /></Column>"#,
        ] {
            let tokens = markup.parse().unwrap();
            let parsed = rustnative_markup::parse_markup(tokens).unwrap();
            let mut expected = Vec::new();
            names(&parsed.root, &mut expected);
            for (text, rsx) in [(markup.to_owned(), true), (format!("rsx! {{ {markup} }}"), false)]
            {
                let found = scan(&text, rsx);
                assert_eq!(found.len(), 1, "{text}: {found:?}");
                let mut seen = Vec::new();
                scanned(&found[0], &mut seen);
                assert_eq!(seen, expected, "{text}");
            }
        }
    }

    #[test]
    fn text_nested_past_any_stack_is_scanned() {
        for open in ["<Column>", "<Column>{", "{", "(("] {
            let text = open.repeat(2_000);
            assert!(scan(&text, true).is_empty(), "never closed");
        }
    }

    #[test]
    fn markup_left_open_before_a_multibyte_character_scans_at_char_boundaries() {
        for text in [
            "<Column key=\"a\">{<Label />//é",
            "<Column>{<Label text=\"é",
            "<Column>{é",
            "<Label text=\"\\é",
            "<Label text={é",
            "<Label text=é",
        ] {
            assert_boundaries(text, &scan(text, true));
        }
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        const PIECES: &[&str] = &[
            "<Column key=\"a\">",
            "</Column>",
            "<Label text=\"x\" />",
            "<Button",
            "\"",
            "{",
            "}",
            "\\",
            "//",
            "/*",
            "r#\"",
            "'",
            "\n",
            " ",
            "<",
            "/>",
            ">",
            "=",
            "é",
            "\u{1F600}",
            // Multibyte whitespace and a combining mark (U32 re-review 2,
            // R2), and a class string they separate.
            "\u{3000}",
            "\u{a0}",
            "e\u{301}",
            "<Label class=\"p-2\u{3000}bg\" />",
            "class=\"",
            "</",
            "rsx! {",
            "a",
        ];

        fn document() -> impl Strategy<Value = String> {
            prop::collection::vec(prop::sample::select(PIECES), 0..40)
                .prop_map(|pieces| pieces.concat())
        }

        proptest! {
            #[test]
            fn every_scanned_offset_and_edit_is_at_a_char_boundary(
                text in document(),
                rsx in any::<bool>(),
                index in 0usize..4,
            ) {
                let elements = scan(&text, rsx);
                assert_boundaries(&text, &elements);
                // Hover and completion read the class under the cursor, at
                // every place a cursor can be.
                for at in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                    if let Some(string) = crate::lsp_assist::class_string_at(&text, at, rsx) {
                        let (class, typed) = crate::lsp_assist::class_at(&text, string, at);
                        prop_assert!(class.len() <= text.len() && typed.len() <= text.len());
                    }
                }
                let mut all = Vec::new();
                let mut pending: Vec<&ElementRange> = elements.iter().collect();
                while let Some(element) = pending.pop() {
                    all.push(element);
                    pending.extend(&element.children);
                }
                for element in &all {
                    let mut edits = vec![
                        set_attribute(&text, element, "text", "\"B\""),
                        set_attribute(&text, element, "new", "{x}"),
                        remove_element(&text, element),
                    ];
                    edits.extend(insert_element(&text, element, index, "<A />"));
                    for parent in &all {
                        edits.extend(move_element(&text, element, parent, index).into_iter().flatten());
                    }
                    for edit in edits {
                        prop_assert!(text.is_char_boundary(edit.start) && text.is_char_boundary(edit.end));
                    }
                }
            }
        }
    }
}
