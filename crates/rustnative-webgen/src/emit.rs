//! Writing JavaScript: lines, indentation, and for each line the Rust span it
//! came from (the source map's input).

use proc_macro2::Span;

#[derive(Debug, Default)]
pub struct Writer {
    lines: Vec<(String, Option<Span>)>,
    indent: usize,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes `text` (which may hold several lines) at the current
    /// indentation, attributed to `span`.
    pub fn line(&mut self, text: &str, span: Option<Span>) {
        for part in text.split('\n') {
            let trimmed = part.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            self.lines.push((format!("{}{trimmed}", "  ".repeat(self.indent)), span));
        }
    }

    /// Where the next line will be written.
    pub fn mark(&self) -> usize {
        self.lines.len()
    }

    /// Whether `is` holds for a line.
    pub fn any(&self, is: impl Fn(&str) -> bool) -> bool {
        self.lines.iter().any(|(line, _)| is(line))
    }

    /// Attributes the lines written since `mark` that have no span of their
    /// own to `span` (the statement they were written for).
    pub fn attribute(&mut self, mark: usize, span: Span) {
        for (_, line_span) in self.lines.iter_mut().skip(mark) {
            line_span.get_or_insert(span);
        }
    }

    pub fn open(&mut self, text: &str, span: Option<Span>) {
        self.line(text, span);
        self.indent += 1;
    }

    pub fn close(&mut self, text: &str) {
        self.indent = self.indent.saturating_sub(1);
        self.line(text, None);
    }

    pub fn finish(self) -> (String, Vec<Option<Span>>) {
        let mut text = String::new();
        let mut spans = Vec::with_capacity(self.lines.len());
        for (line, span) in self.lines {
            text.push_str(&line);
            text.push('\n');
            spans.push(span);
        }
        (text, spans)
    }
}

/// A JavaScript string literal for `text`.
pub fn string(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

const RESERVED: &[&str] = &[
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "rn",
    "fns",
    "NaN",
    "Infinity",
    "Object",
    "Math",
    "Number",
    "String",
    "Array",
    "JSON",
    "console",
];

/// The name `ident` is, without the `r#` that lets Rust read it as one:
/// `r#type` is `type` for serde, for `Debug` and in the browser (web review
/// 17).
pub fn unraw(ident: &syn::Ident) -> String {
    syn::ext::IdentExt::unraw(ident).to_string()
}

/// A Rust name as a JavaScript one.
pub fn ident(name: &str) -> String {
    // `$` is never in a Rust identifier, so the renamed one cannot be
    // another binding's name (L7-F10: `rn_` could be).
    if RESERVED.contains(&name) { format!("{name}$") } else { name.to_owned() }
}
