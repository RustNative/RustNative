//! `rustnative lsp`: editor support for `.rsx` files that is a proxy, not a
//! fork (`PLAN.md` Milestone 53).
//!
//! The editor talks to `rustnative lsp`; `rustnative lsp` talks to
//! `rust-analyzer`. A `.rsx` document the editor opens is compiled in
//! memory and presented to the Rust language server as its lowered file —
//! the same file the build script writes into `OUT_DIR` — and every
//! position crossing the proxy is mapped through the source map, in both
//! directions: requests (completion, hover, go-to-definition, rename) move
//! from `.rsx` positions to lowered ones, and results and diagnostics move
//! back. The proxy answers only what is markup: element and attribute
//! completion inside a tag, and hover that names the builder method an
//! attribute calls.
//!
//! Three rules keep the proxy, the editor, and the server from drifting
//! apart:
//!
//! - **One text.** What the editor has is kept as the editor sends it,
//!   whatever the lowering makes of it. The server has the lowering of the
//!   newest text that lowers, and nothing else is asked of it meanwhile: a
//!   request about a document that does not lower at the moment is answered
//!   `ContentModified`, which editors drop.
//! - **One unit.** Positions are in UTF-16 code units, LSP's default. An
//!   editor that offers the server another encoding is not heard, so both
//!   sides use the one this file converts.
//! - **One map.** Every message crosses through [`State::cross`], either
//!   way. A URI of an open `.rsx` document becomes its lowered file's, and
//!   back, wherever it is a whole string. A position moves with the document
//!   that the nearest thing around it names; where nothing does, with the
//!   one the request was about. An item the editor sends back to be
//!   resolved names no document, so it carries it ([`mark`]).
//!
//! What does not go through the map:
//!
//! - An item's `data` is the server's own: it is returned as it came.
//! - Semantic tokens are numbers without a position: they are moved one by
//!   one ([`tokens_to_source`]). A request for what changed in them counts
//!   the numbers the server sent, so for a `.rsx` document it is asked as
//!   one for all of them, which is an answer the protocol allows.
//! - A command whose arguments hold a position and no document cannot be
//!   mapped: with a `.rsx` document open it is refused.
//! - The editor's answers to the server's requests hold no positions.
//! - Text meant for people is not searched for paths or line numbers.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_markup::{
    CompileOptions, Lowering, RsxOutput, SourceMap, element_spec, element_table,
};
use serde_json::{Value, json};

use crate::error::{Error, Result};

/// LSP's `ContentModified`: the document changed under the request.
const CONTENT_MODIFIED: i64 = -32801;
/// LSP's `RequestFailed`.
const REQUEST_FAILED: i64 = -32803;

/// In an item's `data`: the `.rsx` document the item's positions are in.
/// The server's own `data` is beside it, under `data`.
const DOCUMENT: &str = "rustnative/document";

/// The requests whose answer's items the editor sends back to be resolved,
/// and which do not name their document.
const RESOLVED: [&str; 5] = [
    "textDocument/completion",
    "textDocument/codeAction",
    "textDocument/codeLens",
    "textDocument/inlayHint",
    "textDocument/documentLink",
];

/// What the server has of one open `.rsx` document: its newest text that
/// lowered.
#[derive(Debug, Clone)]
struct Document {
    /// Chosen when the document first lowers, and kept: a build that makes a
    /// newer lowered file must not rename what the server has open.
    lowered_uri: String,
    /// The editor's version of that text.
    version: Value,
    /// What an edit of that text is lowered from.
    lowering: Lowering,
    map: SourceMap,
    /// The lines that differ between the two texts, `.rsx` and lowered, by
    /// number: the only ones where a position moves.
    lines: BTreeMap<usize, (String, String)>,
    /// Whether that is the text the editor has now.
    current: bool,
}

impl Document {
    /// The document `source`, of which `lowering` is the lowering, and what
    /// it lowers to.
    fn new(
        lowered_uri: String,
        version: Value,
        lowering: Lowering,
        source: &str,
    ) -> (Self, String) {
        let RsxOutput { code, map } = lowering.output();
        let pairs = source.split('\n').zip(code.split('\n')).enumerate();
        let lines = pairs
            .filter(|(line, _)| map.lines.contains_key(&(line + 1)))
            .map(|(line, (source, lowered))| (line, (source.to_owned(), lowered.to_owned())))
            .collect();
        (Self { lowered_uri, version, lowering, map, lines, current: true }, code)
    }

    /// The other side's character for `(line, character)`. The map counts
    /// characters from 1, and LSP UTF-16 code units from 0.
    fn character(&self, line: usize, character: usize, towards_source: bool) -> usize {
        let Some((source, lowered)) = self.lines.get(&line) else { return character };
        let (from, to) = if towards_source { (lowered, source) } else { (source, lowered) };
        let within = from.get(..crate::lsp_assist::bytes_of_units(from, character));
        let column = within.unwrap_or_default().chars().count() + 1;
        let (_, column) = if towards_source {
            self.map.to_source(line + 1, column)
        } else {
            self.map.to_lowered(line + 1, column)
        };
        to.chars().take(column.saturating_sub(1)).map(char::len_utf16).sum()
    }
}

/// Whom a message is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Server,
    Editor,
}

/// What a position is in.
#[derive(Debug, Clone, Copy)]
enum Within<'a> {
    /// No `.rsx` document: it is the same on both sides.
    Elsewhere,
    Document(&'a Document),
    /// A `.rsx` document the server does not have the text of, so there is
    /// no telling where it is there.
    Unknown,
}

impl Within<'_> {
    /// The character of `(line, character)` on `side`, if there is one.
    fn character(self, side: Side, line: usize, character: usize) -> Option<usize> {
        match self {
            Self::Elsewhere => Some(character),
            Self::Document(document) => {
                Some(document.character(line, character, side == Side::Editor))
            }
            Self::Unknown => None,
        }
    }
}

/// A request about a `.rsx` document that the server has not answered.
#[derive(Debug)]
struct Asked {
    uri: String,
    method: String,
    /// Whether the server has the document under another name since.
    moved: bool,
}

/// Where Cargo puts what it builds of a crate, as it said; until it has, the
/// nearest `target` there is.
#[derive(Debug)]
struct Target {
    folder: PathBuf,
}

/// What the proxy knows about open documents.
#[derive(Debug, Default)]
pub struct State {
    /// The text of every open `.rs` and `.rsx` document, as the editor has
    /// it — the only copy, which completion, hover, definition, structural
    /// edits, diagnostic narrowing, and lowering all read (Milestone 43).
    texts: HashMap<String, String>,
    /// The `.rsx` documents the server has open, by their URI.
    documents: HashMap<String, Document>,
    /// Their URIs, by [`same_file`] of the lowered one: of each the server
    /// has had for the document, where Cargo's answer changed it.
    lowered_to_source: HashMap<String, String>,
    /// The requests about `.rsx` documents the server has not answered, by
    /// id: an answer's positions need not name their document.
    asked: HashMap<String, Asked>,
    /// Where Cargo puts what it builds of each crate, by the crate's folder.
    targets: HashMap<PathBuf, Target>,
    /// The crates to ask Cargo about: [`serve`] does, on a thread of its own,
    /// so that nothing the editor waits for waits for Cargo.
    to_ask: Vec<PathBuf>,
}

/// Reads one LSP message (`Content-Length` framing).
///
/// # Errors
///
/// The stream ended or the framing is malformed.
pub fn read_message(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("Content-Length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let Some(length) = length else {
        return Err(std::io::Error::other("an LSP message without Content-Length"));
    };
    // Read as it comes: the length is the other side's word.
    let mut body = Vec::new();
    let wanted = u64::try_from(length).unwrap_or(u64::MAX);
    if reader.take(wanted).read_to_end(&mut body)? != length {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    serde_json::from_slice(&body).map(Some).map_err(std::io::Error::other)
}

/// Writes one LSP message.
///
/// # Errors
///
/// The stream could not be written.
pub fn write_message(writer: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let body = message.to_string();
    write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    writer.flush()
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file:///").or_else(|| uri.strip_prefix("file://"))?;
    let decoded = percent_decode(path);
    // `file:///C:/x` on Windows; `file:///home/x` elsewhere.
    if decoded.len() > 1 && decoded.as_bytes().get(1) == Some(&b':') {
        Some(PathBuf::from(decoded))
    } else {
        Some(PathBuf::from(format!("/{decoded}")))
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if let Some(byte) =
                text.get(index + 1..index + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `file:` URI of `path`, with what a URI cannot hold escaped.
#[must_use]
pub fn path_to_uri(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    let mut uri = String::from(if text.starts_with('/') { "file://" } else { "file:///" });
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            #[expect(clippy::let_underscore_must_use, reason = "writing to a String cannot fail")]
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// `uri` as every way of writing it: servers escape differently, and some
/// lower a drive letter's case.
fn same_file(uri: &str) -> String {
    let decoded = percent_decode(uri);
    let Some(path) = decoded.strip_prefix("file:///") else { return decoded };
    match path.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("file:///{}:{rest}", drive.to_ascii_lowercase())
        }
        _ => decoded,
    }
}

fn is_rsx(uri: &str) -> bool {
    Path::new(uri).extension().is_some_and(|extension| extension.eq_ignore_ascii_case("rsx"))
}

/// The nearest `target` to the crate at `root`, or its own.
fn nearest_target(root: &Path) -> PathBuf {
    root.ancestors()
        .map(|ancestor| ancestor.join("target"))
        .find(|target| target.is_dir())
        .unwrap_or_else(|| root.join("target"))
}

/// The folder of the crate that `source` is in.
fn crate_of(source: &Path) -> PathBuf {
    crate::markup::crate_folder(source)
        .or_else(|| source.parent())
        .map_or_else(PathBuf::new, Path::to_path_buf)
}

/// Where the build script writes `source`'s lowered file: the newest
/// `<target>/*/build/*/out/rsx/<relative>.rs` for its crate, `crate_root`.
fn lowered_path(target: &Path, crate_root: &Path, source: &Path) -> PathBuf {
    let relative =
        source.strip_prefix(crate_root.join("src")).unwrap_or(source).with_extension("rs");
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for profile in std::fs::read_dir(target).into_iter().flatten().flatten() {
        let build = profile.path().join("build");
        for package in std::fs::read_dir(&build).into_iter().flatten().flatten() {
            let candidate = package.path().join("out").join("rsx").join(&relative);
            if let Ok(modified) = candidate.metadata().and_then(|meta| meta.modified()) {
                if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                    newest = Some((modified, candidate));
                }
            }
        }
    }
    // Before the first build, a stable place in the target directory.
    newest.map_or_else(|| target.join("rsx-lsp").join(&relative), |(_, path)| path)
}

/// How the `.rsx` document at `path` is lowered.
fn options(path: PathBuf) -> CompileOptions {
    let src_root = path
        .ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "src"))
        .or_else(|| path.parent())
        .map_or_else(PathBuf::new, Path::to_path_buf);
    CompileOptions { source_path: path, src_root, wrapper: None }
}

/// A notification to the server about one document.
fn notification(method: &str, params: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// The proxy's own answer to the request `message`.
fn answer(message: &Value, result: std::result::Result<Value, (i64, String)>) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
        Err((code, text)) => json!({
            "jsonrpc": "2.0",
            "id": message["id"],
            "error": { "code": code, "message": text },
        }),
    }
}

/// The document the request `params` are about, if they say: the open one,
/// the item whose calls or types are asked for, or the one an item to
/// resolve was marked with, whose own `data` is then put back.
fn subject(params: &mut Value) -> Option<String> {
    let named = ["/textDocument/uri", "/item/uri"]
        .iter()
        .find_map(|at| params.pointer(at)?.as_str())
        .map(str::to_owned);
    if named.is_some() {
        return named;
    }
    let item = params.as_object_mut()?;
    let marked = item.get("data")?.get(DOCUMENT)?.as_str()?.to_owned();
    let own = item.remove("data").and_then(|mut mark| mark.get_mut("data").map(Value::take));
    if let Some(own) = own {
        item.insert("data".to_owned(), own);
    }
    Some(marked)
}

/// Names the document that was asked about in each item of its answer that
/// the editor may send back to be resolved: the item's positions are in it.
fn mark(asked: &Asked, result: &mut Value) {
    let mark_item = |item: &mut Value, shared: Option<&Value>| {
        let Some(item) = item.as_object_mut() else { return };
        // A bare command is run, not resolved.
        if item.get("command").is_some_and(Value::is_string) {
            return;
        }
        let mut mark = json!({ DOCUMENT: asked.uri });
        if let Some(own) = item.remove("data").or_else(|| shared.cloned()) {
            mark["data"] = own;
        }
        item.insert("data".to_owned(), mark);
    };
    if asked.method.ends_with("/resolve") {
        mark_item(result, None);
    } else if RESOLVED.contains(&asked.method.as_str()) {
        // A completion list can say once what its items have in common.
        let shared = result.pointer("/itemDefaults/data").cloned();
        let items = match result {
            Value::Object(list) => list.get_mut("items").and_then(Value::as_array_mut),
            Value::Array(items) => Some(items),
            _ => None,
        };
        for item in items.into_iter().flatten() {
            mark_item(item, shared.as_ref());
        }
    }
}

/// The semantic tokens `data` of `document`'s lowered text, in its `.rsx`
/// text: five numbers each, the first two the lines and characters since the
/// token before. What the lowering inserted has no tokens.
fn tokens_to_source(document: &Document, data: &[Value]) -> Vec<Value> {
    let number = |value: &Value| {
        value.as_u64().and_then(|number| usize::try_from(number).ok()).unwrap_or_default()
    };
    let (mut line, mut start) = (0_usize, 0_usize);
    let (mut last_line, mut last_start) = (0, 0);
    let mut moved = Vec::with_capacity(data.len());
    for token in data.chunks_exact(5) {
        let lines = number(&token[0]);
        if lines > 0 {
            start = 0;
        }
        line = line.saturating_add(lines);
        start = start.saturating_add(number(&token[1]));
        let from = document.character(line, start, true);
        let to = document.character(line, start.saturating_add(number(&token[2])), true);
        let same_line = line == last_line;
        if to <= from || (same_line && from < last_start) {
            continue;
        }
        moved.extend([
            json!(line - last_line),
            json!(if same_line { from - last_start } else { from }),
            json!(to - from),
            token[3].clone(),
            token[4].clone(),
        ]);
        (last_line, last_start) = (line, from);
    }
    moved
}

impl State {
    /// Rewrites a client message for the server. Returns the message to
    /// forward, or — for what the proxy answers itself — a response for the
    /// client instead.
    pub fn route_client(&mut self, mut message: Value) -> Routed {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("").to_owned();
        if method == "initialize" {
            if let Some(encodings) =
                message.pointer_mut("/params/capabilities/general/positionEncodings")
            {
                *encodings = json!(["utf-16"]);
            }
            return Routed::Server(message);
        }
        let Some(uri) =
            message.pointer("/params/textDocument/uri").and_then(Value::as_str).map(str::to_owned)
        else {
            return if method.starts_with("rustnative/") {
                Routed::Client(answer(&message, Err((-32602, "no document".to_owned()))))
            } else {
                self.forward(message)
            };
        };
        if method.starts_with("rustnative/") {
            return self.structural(&method, &message, &uri);
        }
        self.track(&method, &uri, &message);
        if let Some(result) = self.assist(&uri, &method, &message) {
            let result = result.map_err(|error| (REQUEST_FAILED, error));
            return Routed::Client(answer(&message, result));
        }
        match method.as_str() {
            _ if !is_rsx(&uri) => self.forward(message),
            "textDocument/didOpen" | "textDocument/didChange" => {
                let version = message.pointer("/params/textDocument/version").cloned();
                self.relower(&uri, version.unwrap_or_else(|| json!(0)))
            }
            "textDocument/didClose" => {
                let Some(document) = self.documents.remove(&uri) else { return Routed::Drop };
                self.lowered_to_source.retain(|_, source| *source != uri);
                message["params"]["textDocument"]["uri"] = json!(document.lowered_uri);
                Routed::Server(message)
            }
            _ => self.forward(message),
        }
    }

    /// Tells the server what the editor's text of `uri` lowers to now, if it
    /// lowers: opening the document there the first time it does.
    fn relower(&mut self, uri: &str, version: Value) -> Routed {
        let Some(text) = self.texts.get(uri) else { return Routed::Drop };
        if let Some(mut known) = self.documents.remove(uri) {
            if known.lowering.update(text).is_err() {
                known.current = false;
                self.documents.insert(uri.to_owned(), known);
                return Routed::Drop;
            }
            let (document, code) = Document::new(known.lowered_uri, version, known.lowering, text);
            let message = notification(
                "textDocument/didChange",
                &json!({
                    "textDocument": { "uri": document.lowered_uri, "version": document.version },
                    "contentChanges": [{ "text": code }],
                }),
            );
            self.documents.insert(uri.to_owned(), document);
            return Routed::Server(message);
        }
        let Some(path) = uri_to_path(uri) else { return Routed::Drop };
        let Ok(lowering) = Lowering::new(text, options(path.clone())) else { return Routed::Drop };
        let crate_root = crate_of(&path);
        let lowered = lowered_path(&self.target_of(&crate_root), &crate_root, &path);
        let Some(text) = self.texts.get(uri) else { return Routed::Drop };
        let (document, code) = Document::new(path_to_uri(&lowered), version, lowering, text);
        let message = notification(
            "textDocument/didOpen",
            &json!({ "textDocument": {
                "uri": document.lowered_uri,
                "languageId": "rust",
                "version": document.version,
                "text": code,
            } }),
        );
        self.lowered_to_source.insert(same_file(&document.lowered_uri), uri.to_owned());
        self.documents.insert(uri.to_owned(), document);
        Routed::Server(message)
    }

    /// Where Cargo puts what it builds of the crate at `root`: what it has
    /// said (`CARGO_TARGET_DIR` and `build.target-dir` included), and until
    /// then the nearest `target`, with a note to ask it.
    fn target_of(&mut self, root: &Path) -> PathBuf {
        if let Some(target) = self.targets.get(root) {
            return target.folder.clone();
        }
        let folder = nearest_target(root);
        if root.join("Cargo.toml").is_file() {
            let target = Target { folder: folder.clone() };
            self.targets.insert(root.to_path_buf(), target);
            self.to_ask.push(root.to_path_buf());
        }
        folder
    }

    /// Takes what Cargo said of the crate at `root`, `None` if it could not
    /// answer, and returns what to tell the server and the editor. A document
    /// the server has open elsewhere than where Cargo builds is closed there
    /// and opened here, with the text it had.
    ///
    /// The editor sees nothing of the old name. What was reported under it is
    /// taken back, and [`Self::is_late`] and [`Self::route_server`] see to
    /// what the server still says of it.
    fn located(&mut self, root: &Path, folder: Option<PathBuf>) -> (Vec<Value>, Vec<Value>) {
        let (mut to_server, mut to_editor) = (Vec::new(), Vec::new());
        // It is asked again for the next document.
        let guess = self.targets.remove(root);
        let Some(folder) = folder else { return (to_server, to_editor) };
        let right = guess.is_some_and(|guess| guess.folder == folder);
        self.targets.insert(root.to_path_buf(), Target { folder: folder.clone() });
        if right {
            return (to_server, to_editor);
        }
        for (uri, document) in &mut self.documents {
            let Some(path) = uri_to_path(uri).filter(|path| crate_of(path) == root) else {
                continue;
            };
            let lowered_uri = path_to_uri(&lowered_path(&folder, root, &path));
            if lowered_uri == document.lowered_uri {
                continue;
            }
            to_server.push(notification(
                "textDocument/didClose",
                &json!({ "textDocument": { "uri": document.lowered_uri } }),
            ));
            to_server.push(notification(
                "textDocument/didOpen",
                &json!({ "textDocument": {
                    "uri": lowered_uri,
                    "languageId": "rust",
                    "version": document.version,
                    "text": document.lowering.output().code,
                } }),
            ));
            to_editor.push(notification(
                "textDocument/publishDiagnostics",
                &json!({ "uri": uri, "diagnostics": [] }),
            ));
            // The old name stays known until the editor closes the document.
            self.lowered_to_source.insert(same_file(&lowered_uri), uri.clone());
            document.lowered_uri = lowered_uri;
            for asked in self.asked.values_mut().filter(|asked| asked.uri == *uri) {
                asked.moved = true;
            }
        }
        (to_server, to_editor)
    }

    /// Whether `message` is the server's report on a document under a name
    /// it no longer has there: the one under its new name counts.
    fn is_late(&self, message: &Value) -> bool {
        let method = message.get("method").and_then(Value::as_str);
        let uri = message.pointer("/params/uri").and_then(Value::as_str);
        method == Some("textDocument/publishDiagnostics")
            && uri.is_some_and(|uri| {
                self.source_of(uri)
                    .is_some_and(|(_, document)| same_file(&document.lowered_uri) != same_file(uri))
            })
    }

    /// Forwards the editor's message in the server's terms. A request about
    /// a text the server does not have is refused, and a notification
    /// about one is not sent.
    fn forward(&mut self, mut message: Value) -> Routed {
        let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_owned) else {
            // The editor's answer to a request of the server's.
            return Routed::Server(message);
        };
        let id = message.get("id").map(Value::to_string);
        let mut about = None;
        let mut known = true;
        let delta = method == "textDocument/semanticTokens/full/delta";
        if let Some(params) = message.get_mut("params") {
            about = subject(params).filter(|uri| is_rsx(uri));
            if let (Some(_), Some(params)) = (&about, params.as_object_mut()) {
                // `didSave` may carry the text, which is the `.rsx` file's.
                params.remove("text");
                // Parts of an answer sent ahead of it do not say what they
                // are about, so none are asked for.
                params.remove("partialResultToken");
                if delta {
                    params.remove("previousResultId");
                }
            }
            let within = match &about {
                Some(uri) => self.within(Side::Server, uri),
                // Its arguments came from an answer about some document.
                None if method == "workspace/executeCommand" && !self.documents.is_empty() => {
                    Within::Unknown
                }
                None => Within::Elsewhere,
            };
            let has_text = about.is_none() || !matches!(within, Within::Unknown);
            known = has_text && self.cross(Side::Server, within, params);
        }
        if !known {
            return if id.is_some() {
                let text = "the language server does not have the text this is about at the moment";
                Routed::Client(answer(&message, Err((CONTENT_MODIFIED, text.to_owned()))))
            } else {
                Routed::Drop
            };
        }
        if delta && about.is_some() {
            message["method"] = json!("textDocument/semanticTokens/full");
        }
        if let (Some(id), Some(uri)) = (id, about) {
            self.asked.insert(id, Asked { uri, method, moved: false });
        }
        Routed::Server(message)
    }

    /// What a position beside `uri`, in a message for `side`, is in.
    fn within(&self, side: Side, uri: &str) -> Within<'_> {
        match side {
            Side::Editor => self
                .source_of(uri)
                .map_or(Within::Elsewhere, |(_, document)| Within::Document(document)),
            Side::Server if !is_rsx(uri) => Within::Elsewhere,
            Side::Server => self
                .documents
                .get(uri)
                .filter(|document| document.current)
                .map_or(Within::Unknown, Within::Document),
        }
    }

    /// What `side` calls the document the other side calls `uri`, if that
    /// is another name.
    fn name(&self, side: Side, uri: &str) -> Option<String> {
        if !uri.starts_with("file:") {
            return None;
        }
        match side {
            Side::Editor => self.source_of(uri).map(|(source, _)| source.clone()),
            Side::Server => self.documents.get(uri).map(|document| document.lowered_uri.clone()),
        }
    }

    /// Puts `value` in `side`'s terms: every URI of an open `.rsx` document,
    /// and every position in one. `about` is what the positions are in where
    /// nothing nearer names a document. False when one is in a text the
    /// server does not have.
    fn cross(&self, side: Side, about: Within<'_>, value: &mut Value) -> bool {
        if let Some((line, character)) = crate::lsp_assist::line_and_character(value) {
            let moved = about.character(side, line, character);
            if let Some(character) = moved {
                value["character"] = json!(character);
            }
            return moved.is_some();
        }
        match value {
            Value::String(text) => {
                if let Some(name) = self.name(side, text) {
                    *text = name;
                }
                true
            }
            Value::Array(items) => {
                // A command's arguments: a document, and places in it.
                let here = items
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|text| text.starts_with("file:"))
                    .map_or(about, |uri| self.within(side, uri));
                // Every one is crossed, also after one whose place is unknown.
                let mut known = true;
                for item in items {
                    known &= self.cross(side, here, item);
                }
                known
            }
            Value::Object(object) => self.cross_object(side, about, object),
            _ => true,
        }
    }

    /// [`Self::cross`] for an object.
    fn cross_object(
        &self,
        side: Side,
        about: Within<'_>,
        object: &mut serde_json::Map<String, Value>,
    ) -> bool {
        // A location, a link, an edit of a document, and a caller name
        // theirs.
        let named = ["uri", "targetUri", "textDocument/uri", "from/uri"].iter().find_map(|path| {
            let mut keys = path.split('/');
            let first = object.get(keys.next()?)?;
            keys.try_fold(first, |value, key| value.get(key))?.as_str()
        });
        let here = named.map_or(about, |uri| self.within(side, uri));
        let mut known = true;
        // A folding range writes its positions its own way.
        for (line, character) in [("startLine", "startCharacter"), ("endLine", "endCharacter")] {
            let number = |key: &str| usize::try_from(object.get(key)?.as_u64()?).ok();
            if let (Some(line), Some(at)) = (number(line), number(character)) {
                match here.character(side, line, at) {
                    Some(at) => {
                        object.insert(character.to_owned(), json!(at));
                    }
                    None => known = false,
                }
            }
        }
        for (key, mut child) in std::mem::take(object) {
            let within = match key.as_str() {
                // The server's own, returned as it came.
                "data" => {
                    object.insert(key, child);
                    continue;
                }
                // The link's own end is in the document asked about.
                "originSelectionRange" => about,
                // Edits, or a report, by document.
                key if key.starts_with("file:") => self.within(side, key),
                _ => here,
            };
            known &= self.cross(side, within, &mut child);
            object.insert(self.name(side, &key).unwrap_or(key), child);
        }
        known
    }

    /// Rewrites a server message for the client, in its terms.
    pub fn route_server(&mut self, mut message: Value) -> Value {
        let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
        // An answer has no method, and is about the document it was asked of
        // wherever it names no other.
        let asked = match (&method, message.get("id")) {
            (None, Some(id)) => self.asked.remove(&id.to_string()),
            _ => None,
        };
        if asked.as_ref().is_some_and(|asked| asked.moved) {
            // Its answer, or its refusal, is about a file that was closed.
            let text = "the document moved to where Cargo builds; ask again";
            return answer(&message, Err((CONTENT_MODIFIED, text.to_owned())));
        }
        let document = asked.as_ref().and_then(|asked| self.documents.get(&asked.uri));
        let about = document.map_or(Within::Elsewhere, Within::Document);
        for part in ["params", "result"] {
            if let Some(part) = message.get_mut(part) {
                self.cross(Side::Editor, about, part);
            }
        }
        if let (Some(asked), Some(document), Some(result)) =
            (&asked, document, message.get_mut("result"))
        {
            if !asked.method.starts_with("textDocument/semanticTokens/") {
                mark(asked, result);
            } else if let Some(tokens) = result.get_mut("data").and_then(Value::as_array_mut) {
                *tokens = tokens_to_source(document, tokens);
            }
        }
        if method.as_deref() == Some("textDocument/publishDiagnostics") {
            // Narrowed to the class or attribute each one names.
            let uri =
                message.pointer("/params/uri").and_then(Value::as_str).unwrap_or("").to_owned();
            if let (Some(text), Some(diagnostics)) = (
                self.texts.get(&uri),
                message.pointer_mut("/params/diagnostics").and_then(Value::as_array_mut),
            ) {
                for diagnostic in diagnostics {
                    if let Some(range) = crate::lsp_assist::narrow(text, diagnostic) {
                        diagnostic["range"] = range;
                    }
                }
            }
        }
        message
    }

    /// The `.rsx` document whose lowered file `uri` names.
    fn source_of(&self, uri: &str) -> Option<(&String, &Document)> {
        let source = self.lowered_to_source.get(&same_file(uri))?;
        Some((source, self.documents.get(source)?))
    }

    /// Keeps the editor's text of `uri` as it opens and changes.
    fn track(&mut self, method: &str, uri: &str, message: &Value) {
        match method {
            "textDocument/didOpen" => {
                let text = message.pointer("/params/textDocument/text").and_then(Value::as_str);
                self.texts.insert(uri.to_owned(), text.unwrap_or_default().to_owned());
            }
            "textDocument/didChange" => {
                let text = self.texts.entry(uri.to_owned()).or_default();
                for change in message
                    .pointer("/params/contentChanges")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let new_text = change.get("text").and_then(Value::as_str).unwrap_or("");
                    match change.get("range") {
                        None => new_text.clone_into(text),
                        Some(range) => apply_change(text, range, new_text),
                    }
                }
            }
            "textDocument/didClose" => {
                self.texts.remove(uri);
            }
            _ => {}
        }
    }

    /// What the proxy answers itself for `method` at the request's
    /// position: markup completion, hover, and definition, and class-string
    /// completion and hover — in a `.rsx` file, or inside `rsx!` and the
    /// class macros in a `.rs` file.
    fn assist(
        &self,
        uri: &str,
        method: &str,
        message: &Value,
    ) -> Option<std::result::Result<Value, String>> {
        if !matches!(
            method,
            "textDocument/completion" | "textDocument/hover" | "textDocument/definition"
        ) {
            return None;
        }
        let rsx_file = is_rsx(uri);
        let text = self.texts.get(uri)?;
        let (line, character) =
            crate::lsp_assist::line_and_character(message.pointer("/params/position")?)?;
        let at = crate::lsp_assist::offset(text, line, character);
        let path = uri_to_path(uri)?;
        if let Some(string) = crate::lsp_assist::class_string_at(text, at, rsx_file) {
            if method == "textDocument/definition"
                || (method == "textDocument/completion" && string.declarations)
            {
                return None;
            }
            let (class, typed) = crate::lsp_assist::class_at(text, string, at);
            let vocabulary = match crate::lsp_assist::vocabulary_for(&path) {
                Ok(vocabulary) => vocabulary,
                Err(error) => return Some(Err(error)),
            };
            return if method == "textDocument/completion" {
                Some(Ok(crate::lsp_assist::class_completion(&vocabulary, &typed)))
            } else {
                crate::lsp_assist::class_hover(&vocabulary, &class, string.declarations).map(Ok)
            };
        }
        let in_markup = crate::markup_edit::regions(text, rsx_file)
            .iter()
            .any(|(start, end)| (*start..=*end).contains(&at));
        if !in_markup {
            return None;
        }
        // The cursor's line, up to it and after it.
        let before = text.get(..at)?.rsplit('\n').next()?;
        let after = text.get(at..)?.lines().next().unwrap_or_default();
        match method {
            "textDocument/completion" => markup_completion(before),
            "textDocument/hover" => {
                let line: Vec<char> = before.chars().chain(after.chars()).collect();
                markup_hover(&line, before.chars().count())
            }
            _ => {
                let elements = crate::markup_edit::scan(text, rsx_file);
                let element = crate::markup_edit::element_at(&elements, at)?;
                let attr = crate::lsp_assist::attribute_at(element, at)?;
                let spec = element_spec(&element.name)?;
                let method = spec.attrs.into_iter().find(|spec| spec.name == attr.name)?.method;
                crate::lsp_assist::builder_method_location(method, &path)
            }
        }
        .map(Ok)
    }

    /// Answers a structural edit with a workspace edit, never forwarded.
    fn structural(&self, method: &str, message: &Value, uri: &str) -> Routed {
        let result =
            self.texts.get(uri).ok_or_else(|| "the document is not open".to_owned()).and_then(
                |text| crate::lsp_assist::structural(method, &message["params"], text, is_rsx(uri)),
            );
        Routed::Client(answer(message, result.map_err(|error| (-32602, error))))
    }
}

/// Element and attribute completion, from the text before the cursor.
fn markup_completion(prefix: &str) -> Option<Value> {
    match tag_context(prefix)? {
        TagContext::ElementName => Some(json!(element_table()
            .iter()
            .map(|spec| json!({ "label": spec.name, "kind": 7, "detail": format!("Node::{:?}", spec.constructor) }))
            .collect::<Vec<_>>())),
        TagContext::Attribute(element) => {
            let spec = element_spec(&element)?;
            Some(json!(spec
                .attrs
                .iter()
                .map(|attr| json!({ "label": attr.name, "kind": 10, "detail": attr.method }))
                .collect::<Vec<_>>()))
        }
    }
}

/// Hover naming the builder method an attribute calls.
fn markup_hover(text: &[char], character: usize) -> Option<Value> {
    // A client may put the cursor past the line's end.
    let character = character.min(text.len());
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let start = (0..character).rev().take_while(|&i| is_word(text[i])).last()?;
    let end = (character..text.len())
        .take_while(|&i| is_word(text[i]))
        .last()
        .map_or(character, |i| i + 1);
    let word: String = text[start..end].iter().collect();
    let before: String = text[..start].iter().collect();
    let TagContext::Attribute(element) = tag_context(&before)? else { return None };
    let attr = element_spec(&element)?.attrs.into_iter().find(|attr| attr.name == word)?;
    Some(
        json!({ "contents": { "kind": "markdown", "value": format!("`{word}` → `{}`", attr.method) } }),
    )
}

/// Where the cursor is inside markup.
#[derive(Debug, PartialEq, Eq)]
enum TagContext {
    /// Just after `<`: an element name.
    ElementName,
    /// Inside `<Element …`: an attribute of that element.
    Attribute(String),
}

fn tag_context(prefix: &str) -> Option<TagContext> {
    let (_, after) = prefix.rsplit_once('<')?;
    if after.contains('>') || after.starts_with('/') {
        return None;
    }
    let name: String =
        after.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':').collect();
    if name.len() == after.len() {
        return Some(TagContext::ElementName);
    }
    // Inside a braced value the cursor is in Rust, not markup.
    if after.matches('{').count() > after.matches('}').count() {
        return None;
    }
    Some(TagContext::Attribute(name))
}

/// Applies one incremental change. A range that is no range leaves nothing
/// to apply; one that ends before it starts is the same range.
fn apply_change(text: &mut String, range: &Value, new_text: &str) {
    let at = |end: &str| {
        let (line, character) = crate::lsp_assist::line_and_character(range.get(end)?)?;
        Some(crate::lsp_assist::offset(text, line, character))
    };
    if let (Some(start), Some(end)) = (at("start"), at("end")) {
        text.replace_range(start.min(end)..start.max(end), new_text);
    }
}

/// Where a client message goes.
#[derive(Debug)]
pub enum Routed {
    /// Forward to the server.
    Server(Value),
    /// Answer the client directly.
    Client(Value),
    /// Nothing to send (a document that does not compile yet).
    Drop,
}

/// Runs the proxy on stdin/stdout, forwarding to `server`.
///
/// # Errors
///
/// The server could not be started, or either side stopped speaking LSP.
pub fn serve(server: &str) -> Result<()> {
    let mut parts = server.split_whitespace();
    let mut command = Command::new(parts.next().unwrap_or("rust-analyzer"));
    command.args(parts).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn().map_err(|cause| {
        crate::toolchain::start_error(
            "rust-analyzer",
            "rustup component add rust-analyzer",
            &command,
            cause,
        )
    })?;
    let state = Arc::new(Mutex::new(State::default()));
    let server_in = child.stdin.take().ok_or_else(|| Error::Usage("no server stdin".into()))?;
    // Held from before a message is made until it is written, so that the
    // server gets them in the order they were made; `None` at the end.
    let server_in = Arc::new(Mutex::new(Some(server_in)));
    let server_out = child.stdout.take().ok_or_else(|| Error::Usage("no server stdout".into()))?;
    let client_out = Arc::new(Mutex::new(std::io::stdout()));

    let to_client = {
        let state = Arc::clone(&state);
        let client_out = Arc::clone(&client_out);
        std::thread::spawn(move || -> std::io::Result<()> {
            let mut reader = BufReader::new(server_out);
            while let Some(message) = read_message(&mut reader)? {
                // Held from before a message is made, as the server's input is.
                let mut out = client_out.lock().unwrap_or_else(PoisonError::into_inner);
                let message = {
                    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                    if state.is_late(&message) {
                        continue;
                    }
                    state.route_server(message)
                };
                write_message(&mut *out, &message)?;
            }
            Ok(())
        })
    };

    // Cargo may take long, or never answer: no one waits for this thread.
    let ask = |root: PathBuf| {
        let (state, server_in) = (Arc::clone(&state), Arc::clone(&server_in));
        let client_out = Arc::clone(&client_out);
        std::thread::spawn(move || {
            let folder = crate::toolchain::cargo::target_dir(&root).ok();
            let mut server_in = server_in.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = client_out.lock().unwrap_or_else(PoisonError::into_inner);
            let (to_server, to_editor) =
                state.lock().unwrap_or_else(PoisonError::into_inner).located(&root, folder);
            let Some(server_in) = server_in.as_mut() else { return };
            // One that has ended is reported by the thread that serves it.
            let told = to_editor.iter().try_for_each(|message| write_message(&mut *out, message));
            drop(out);
            if told.is_ok() {
                for message in to_server {
                    if write_message(server_in, &message).is_err() {
                        return;
                    }
                }
            }
        });
    };

    let mut reader = BufReader::new(std::io::stdin());
    let mut talk = || -> std::io::Result<()> {
        while let Some(message) = read_message(&mut reader)? {
            let exiting = message.get("method").and_then(Value::as_str) == Some("exit");
            let mut server = server_in.lock().unwrap_or_else(PoisonError::into_inner);
            // This lock ends with the block, so an answer is not written
            // while the other direction waits for it.
            let (routed, to_ask) = {
                let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                (state.route_client(message), std::mem::take(&mut state.to_ask))
            };
            match routed {
                Routed::Server(message) => {
                    if let Some(server) = server.as_mut() {
                        write_message(server, &message)?;
                    }
                }
                Routed::Client(message) => {
                    drop(server);
                    let mut out = client_out.lock().unwrap_or_else(PoisonError::into_inner);
                    write_message(&mut *out, &message)?;
                }
                Routed::Drop => {}
            }
            to_ask.into_iter().for_each(&ask);
            if exiting {
                break;
            }
        }
        Ok(())
    };
    let from_editor = talk();
    // The server ends when its input does.
    drop(server_in.lock().unwrap_or_else(PoisonError::into_inner).take());
    let waited = child.wait().map(|_| ());
    let from_server = to_client.join().unwrap_or_else(|_| Err(std::io::Error::other("a panic")));
    let failed = |what: &str| {
        let what = what.to_owned();
        move |cause| Error::Io { what, cause }
    };
    from_editor.map_err(failed("relay the editor's messages"))?;
    // An editor that has left reads no more; that is not a failure.
    if let Err(cause) = from_server {
        if cause.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(failed("relay the language server's messages")(cause));
        }
    }
    waited.map_err(failed("wait for the language server"))
}

/// A stand-in language server for tests: answers every request with its
/// own params, and publishes one diagnostic at the position of the first
/// `gap` in every document it is given.
///
/// # Errors
///
/// Never in practice; stdin/stdout failures end it.
#[allow(clippy::unnecessary_wraps, reason = "the same shape as every other command handler")]
pub fn echo_server() -> Result<()> {
    let mut reader = BufReader::new(std::io::stdin());
    let mut out = std::io::stdout();
    while let Ok(Some(message)) = read_message(&mut reader) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "exit" {
            break;
        }
        if method == "textDocument/didOpen" {
            let uri = message.pointer("/params/textDocument/uri").cloned().unwrap_or(Value::Null);
            let text =
                message.pointer("/params/textDocument/text").and_then(Value::as_str).unwrap_or("");
            let (line, character) = text
                .lines()
                .enumerate()
                .find_map(|(line, content)| {
                    content
                        .split_once("gap")
                        .map(|(before, _)| (line, crate::lsp_assist::units(before)))
                })
                .unwrap_or((0, 0));
            let notification = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": { "uri": uri, "diagnostics": [{
                    "range": { "start": { "line": line, "character": character }, "end": { "line": line, "character": character + 3 } },
                    "message": "echo diagnostic"
                }]}
            });
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the editor may already have closed the stream, and then no one reads the message"
            )]
            let _ = write_message(&mut out, &notification);
        } else if let Some(id) = message.get("id") {
            let response =
                json!({ "jsonrpc": "2.0", "id": id, "result": { "echo": message["params"] } });
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the editor may already have closed the stream, and then no one reads the message"
            )]
            let _ = write_message(&mut out, &response);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_context_distinguishes_names_attributes_and_rust() {
        assert_eq!(tag_context("    <Col"), Some(TagContext::ElementName));
        assert_eq!(
            tag_context("    <Column key=\"a\" pad"),
            Some(TagContext::Attribute("Column".into()))
        );
        assert_eq!(tag_context("    <Column key={value."), None, "inside braces is Rust");
        assert_eq!(tag_context("    let x = a"), None);
        assert_eq!(tag_context("    </Col"), None);
    }

    #[test]
    fn messages_round_trip_through_framing() {
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
        let mut buffer = Vec::new();
        write_message(&mut buffer, &message).expect("write");
        let read =
            read_message(&mut BufReader::new(buffer.as_slice())).expect("read").expect("a message");
        assert_eq!(read, message);
    }

    #[test]
    fn open_documents_are_lowered_and_positions_map_both_ways() {
        let root = std::env::temp_dir().join(format!("rustnative-lsp-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(&src).expect("dirs");
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").expect("write");
        let path = src.join("app.rsx");
        let uri = path_to_uri(&path);
        let text = "fn f() -> Node {\n    <Column key=\"a\" gap=4></Column>\n}\n";
        let mut state = State::default();
        let open = json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "languageId": "rsx", "version": 1, "text": text } } });
        let Routed::Server(forwarded) = state.route_client(open) else { panic!("forwarded") };
        let lowered_uri = forwarded
            .pointer("/params/textDocument/uri")
            .and_then(Value::as_str)
            .expect("uri")
            .to_owned();
        assert!(
            lowered_uri.ends_with("/rsx/app.rs") || lowered_uri.ends_with("/rsx-lsp/app.rs"),
            "{lowered_uri}"
        );
        let lowered_text =
            forwarded.pointer("/params/textDocument/text").and_then(Value::as_str).expect("text");
        assert!(lowered_text.contains("::rustnative_core::rsx!(<Column"));

        // A hover on `gap` moves right by the inserted prefix...
        let gap = text.lines().nth(1).expect("line").find("gap").expect("gap");
        let hover = json!({ "jsonrpc": "2.0", "id": 2, "method": "textDocument/definition", "params": { "textDocument": { "uri": uri }, "position": { "line": 1, "character": gap } } });
        let Routed::Server(forwarded) = state.route_client(hover) else { panic!("forwarded") };
        let lowered_gap = lowered_text.lines().nth(1).expect("line").find("gap").expect("gap");
        assert_eq!(forwarded.pointer("/params/position/character"), Some(&json!(lowered_gap)));

        // ...and a diagnostic on the lowered `gap` comes back to the `.rsx` one.
        let published = json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": { "uri": lowered_uri, "diagnostics": [{ "range": { "start": { "line": 1, "character": lowered_gap }, "end": { "line": 1, "character": lowered_gap + 3 } }, "message": "x" }] } });
        let back = state.route_server(published);
        assert_eq!(back.pointer("/params/uri"), Some(&json!(uri)));
        assert_eq!(back.pointer("/params/diagnostics/0/range/start/character"), Some(&json!(gap)));

        // Completion inside a tag is answered by the proxy itself.
        let complete = json!({ "jsonrpc": "2.0", "id": 3, "method": "textDocument/completion", "params": { "textDocument": { "uri": uri }, "position": { "line": 1, "character": gap } } });
        let Routed::Client(answer) = state.route_client(complete) else { panic!("answered") };
        let labels: Vec<&str> = answer["result"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|item| item["label"].as_str())
            .collect();
        assert!(labels.contains(&"padding") && labels.contains(&"gap"), "{labels:?}");

        // Hover on an attribute names its builder method.
        let hover = json!({ "jsonrpc": "2.0", "id": 4, "method": "textDocument/hover", "params": { "textDocument": { "uri": uri }, "position": { "line": 1, "character": gap + 1 } } });
        let Routed::Client(answer) = state.route_client(hover) else { panic!("answered") };
        assert!(
            answer
                .pointer("/result/contents/value")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("ColumnStyle::gap"))
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rsx_in_a_rust_file_gets_the_same_assistance_as_a_rsx_file() {
        let mut state = State::default();
        let uri = "file:///C:/app/src/view.rs";
        let text = "fn view() -> Node {
    rsx! {
        <Label key=\"a\" text=\"A\" class=\"font-bo\" />
    }
}
";
        let open = json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "languageId": "rust", "version": 1, "text": text } } });
        assert!(
            matches!(state.route_client(open), Routed::Server(_)),
            "a .rs document is forwarded unchanged"
        );
        let line = text.lines().nth(2).unwrap();
        let class = line.find("font-bo").unwrap() + "font-bo".len();
        let complete = json!({ "jsonrpc": "2.0", "id": 1, "method": "textDocument/completion", "params": { "textDocument": { "uri": uri }, "position": { "line": 2, "character": class } } });
        let Routed::Client(answer) = state.route_client(complete) else {
            panic!("answered by the proxy")
        };
        let labels: Vec<&str> = answer["result"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["label"].as_str())
            .collect();
        assert!(labels.contains(&"font-bold"), "{labels:?}");

        let attribute = line.find("text=").unwrap() + 1;
        let hover = json!({ "jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": { "textDocument": { "uri": uri }, "position": { "line": 2, "character": attribute } } });
        let Routed::Client(answer) = state.route_client(hover) else {
            panic!("answered by the proxy")
        };
        assert!(answer["result"]["contents"]["value"].as_str().unwrap().contains("text"));

        // Outside the macro, Rust is the Rust server's.
        let rust = json!({ "jsonrpc": "2.0", "id": 3, "method": "textDocument/hover", "params": { "textDocument": { "uri": uri }, "position": { "line": 0, "character": 4 } } });
        assert!(matches!(state.route_client(rust), Routed::Server(_)));

        let edit = json!({ "jsonrpc": "2.0", "id": 4, "method": "rustnative/setAttribute", "params": { "textDocument": { "uri": uri }, "position": { "line": 2, "character": 9 }, "name": "text", "value": "\"B\"" } });
        let Routed::Client(answer) = state.route_client(edit) else {
            panic!("answered by the proxy")
        };
        assert_eq!(answer["result"]["changes"][uri][0]["newText"], json!("\"B\""));

        // A diagnostic about the class is narrowed to it.
        let start = line.find("\"font-bo").unwrap();
        let published = json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": { "uri": uri, "diagnostics": [{ "range": { "start": { "line": 2, "character": start }, "end": { "line": 2, "character": start + 9 } }, "message": "`font-bo` is not a class in the vocabulary" }] } });
        let routed = state.route_server(published);
        let range = &routed["params"]["diagnostics"][0]["range"];
        assert_eq!(range["start"]["character"], json!(start + 1));
        assert_eq!(range["end"]["character"], json!(start + 8));
    }

    const URI: &str = "file:///C:/rn-lsp-test/src/app.rsx";

    fn open(state: &mut State, text: &str) -> Routed {
        state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": URI, "languageId": "rsx", "version": 1, "text": text } } }))
    }

    /// Types `new` over `range`, as an editor with incremental changes.
    #[expect(clippy::needless_pass_by_value, reason = "callers build the value in the call")]
    fn type_over(state: &mut State, range: Value, new: &str) -> Routed {
        state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": URI, "version": 2 }, "contentChanges": [{ "range": range, "text": new }] } }))
    }

    fn at(line: usize, character: usize) -> Value {
        json!({ "line": line, "character": character })
    }

    // L10-F10: typing a tag, which does not lower half-typed, lost it for
    // good, and every later edit landed in the text without it.
    #[test]
    fn edits_made_while_a_document_does_not_lower_are_kept() {
        let mut state = State::default();
        let text = "fn f() -> Node {\n    <Column key=\"a\"></Column>\n}";
        assert!(matches!(open(&mut state, text), Routed::Server(_)));
        let inside = text.lines().nth(1).unwrap().find("</Column>").unwrap();
        let caret = |character| json!({ "start": at(1, character), "end": at(1, character) });
        assert!(matches!(type_over(&mut state, caret(inside), "<Label"), Routed::Drop));

        // Nothing is asked about a text the server does not have.
        let request = json!({ "jsonrpc": "2.0", "id": 7, "method": "textDocument/references", "params": { "textDocument": { "uri": URI }, "position": at(0, 4) } });
        let Routed::Client(refused) = state.route_client(request.clone()) else {
            panic!("answered by the proxy")
        };
        assert_eq!(refused["error"]["code"], json!(CONTENT_MODIFIED));
        assert_eq!(refused["id"], json!(7));

        let Routed::Server(change) = type_over(&mut state, caret(inside + 6), " key=\"b\" />")
        else {
            panic!("the document lowers again")
        };
        assert_eq!(change["method"], json!("textDocument/didChange"));
        let lowered = change["params"]["contentChanges"][0]["text"].as_str().unwrap();
        assert!(lowered.contains("<Column key=\"a\"><Label key=\"b\" /></Column>"), "{lowered}");
        assert!(matches!(state.route_client(request), Routed::Server(_)));
    }

    #[test]
    fn a_document_that_opens_broken_reaches_the_server_once_it_lowers() {
        let mut state = State::default();
        assert!(matches!(open(&mut state, "fn f() {"), Routed::Drop));
        let caret = json!({ "start": at(0, 8), "end": at(0, 8) });
        let Routed::Server(opened) = type_over(&mut state, caret, "}") else {
            panic!("it lowers now")
        };
        assert_eq!(opened["method"], json!("textDocument/didOpen"));
        assert_eq!(opened["params"]["textDocument"]["text"], json!("fn f() {}"));
        let close = json!({ "jsonrpc": "2.0", "method": "textDocument/didClose", "params": { "textDocument": { "uri": URI } } });
        let Routed::Server(closed) = state.route_client(close.clone()) else { panic!("closed") };
        assert_eq!(
            closed["params"]["textDocument"]["uri"],
            opened["params"]["textDocument"]["uri"]
        );
        assert!(matches!(state.route_client(close), Routed::Drop), "it is closed there");
        assert!(state.documents.is_empty() && state.lowered_to_source.is_empty());
    }

    // L10-F2: LSP counts UTF-16 code units, the source map characters.
    #[test]
    fn positions_after_an_astral_character_map_both_ways() {
        let mut state = State::default();
        let line = "    let _ = (\"\u{1F600}\", <Label key=\"a\" text={name} />);";
        let text = format!("fn f(name: &str) {{\n{line}\n}}\n");
        let Routed::Server(opened) = open(&mut state, &text) else { panic!("it lowers") };
        let document = &opened["params"]["textDocument"];
        let lowered_line = document["text"].as_str().unwrap().lines().nth(1).unwrap();
        let units = |line: &str| {
            let before = line.split("name}").next().unwrap();
            before.encode_utf16().count()
        };
        let (here, there) = (units(line), units(lowered_line));
        assert!(there > here, "the lowering inserts before it: {lowered_line}");
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "textDocument/references", "params": { "textDocument": { "uri": URI }, "position": at(1, here) } });
        let Routed::Server(forwarded) = state.route_client(request) else { panic!("forwarded") };
        assert_eq!(forwarded["params"]["position"], at(1, there));

        // The answer's positions come back, whichever way they are written.
        let range = json!({ "start": at(1, there), "end": at(1, there + 4) });
        let back = json!({ "start": at(1, here), "end": at(1, here + 4) });
        let lowered = document["uri"].clone();
        let elsewhere = json!({ "uri": "file:///C:/other.rs", "range": range });
        let mut changes = serde_json::Map::new();
        changes.insert(lowered.as_str().unwrap().to_owned(), json!([{ "range": range }]));
        let answer = state.route_server(json!({ "jsonrpc": "2.0", "id": 1, "result": [
            { "uri": lowered, "range": range },
            elsewhere,
            { "range": range },
            { "documentChanges": [{ "textDocument": { "uri": lowered, "version": 1 }, "edits": [{ "range": range }] }] },
            { "changes": changes },
        ] }));
        let result = &answer["result"];
        assert_eq!(result[0], json!({ "uri": URI, "range": back }));
        assert_eq!(result[1], elsewhere, "another file's positions are its own");
        assert_eq!(result[2]["range"], back, "the document asked about");
        assert_eq!(result[3]["documentChanges"][0]["textDocument"]["uri"], json!(URI));
        assert_eq!(result[3]["documentChanges"][0]["edits"][0]["range"], back);
        assert_eq!(result[4]["changes"][URI][0]["range"], back);
        assert!(state.asked.is_empty());
    }

    /// A `.rsx` document whose second line the lowering makes longer: its
    /// lowered URI, and the character `name}` is at on that line in the
    /// `.rsx` text and in the lowered one.
    fn open_shifted(state: &mut State) -> (String, usize, usize) {
        let line = "    let _ = (1, <Label key=\"a\" text={name} />);";
        let Routed::Server(opened) = open(state, &format!("fn f(name: &str) {{\n{line}\n}}\n"))
        else {
            panic!("it lowers")
        };
        let document = &opened["params"]["textDocument"];
        let lowered = document["text"].as_str().unwrap().lines().nth(1).unwrap();
        let (here, there) = (line.find("name}").unwrap(), lowered.find("name}").unwrap());
        assert!(there > here, "the lowering inserts before it: {lowered}");
        (document["uri"].as_str().unwrap().to_owned(), here, there)
    }

    fn span(character: usize) -> Value {
        json!({ "start": at(1, character), "end": at(1, character + 4) })
    }

    #[expect(clippy::needless_pass_by_value, reason = "callers build the value in the call")]
    fn ask(state: &mut State, method: &str, params: Value) -> Routed {
        state.route_client(json!({ "jsonrpc": "2.0", "id": 9, "method": method, "params": params }))
    }

    /// The parameters the server gets.
    fn sent(state: &mut State, method: &str, params: Value) -> Value {
        match ask(state, method, params) {
            Routed::Server(message) => message["params"].clone(),
            other => panic!("not forwarded: {other:?}"),
        }
    }

    /// The result the editor gets.
    #[expect(clippy::needless_pass_by_value, reason = "callers build the value in the call")]
    fn answered(state: &mut State, result: Value) -> Value {
        let answer = json!({ "jsonrpc": "2.0", "id": 9, "result": result });
        state.route_server(answer)["result"].clone()
    }

    fn about(uri: &str) -> Value {
        json!({ "textDocument": { "uri": uri }, "position": at(1, 0) })
    }

    // L10-F2, L10-F10: an item the editor sends back names a file the
    // server was given, at the place the server said.
    #[test]
    fn a_caller_is_sent_back_as_the_server_named_it() {
        let mut state = State::default();
        let (lowered, here, there) = open_shifted(&mut state);
        let item = |uri: &str, character: usize| {
            json!({
                "name": "f", "kind": 12, "uri": uri,
                "range": span(character), "selectionRange": span(character),
                // The server's own, whatever it looks like.
                "data": { "uri": lowered, "position": at(1, there) },
            })
        };
        sent(&mut state, "textDocument/prepareCallHierarchy", about(URI));
        let shown = answered(&mut state, json!([item(&lowered, there)]));
        assert_eq!(shown, json!([item(URI, here)]));

        for method in ["callHierarchy/incomingCalls", "typeHierarchy/supertypes"] {
            let asked = sent(&mut state, method, json!({ "item": shown[0] }));
            assert_eq!(asked["item"], item(&lowered, there), "{method}");
        }
        // The calls are in the caller: it, for one, and the item, for the
        // other.
        let calls = answered(
            &mut state,
            json!([{ "from": item(&lowered, there), "fromRanges": [span(there)] }]),
        );
        assert_eq!(calls, json!([{ "from": item(URI, here), "fromRanges": [span(here)] }]));
        sent(&mut state, "callHierarchy/outgoingCalls", json!({ "item": shown[0] }));
        let other = item("file:///C:/other.rs", there);
        let calls = answered(&mut state, json!([{ "to": other, "fromRanges": [span(there)] }]));
        assert_eq!(calls, json!([{ "to": other, "fromRanges": [span(here)] }]));
    }

    // L10-F2, L10-F10: these items name no document at all.
    #[test]
    fn an_item_to_resolve_is_sent_back_as_the_server_wrote_it() {
        let mut state = State::default();
        let (_, here, there) = open_shifted(&mut state);
        let own = json!({ "position": at(1, there) });
        for (list, resolve) in [
            ("textDocument/completion", "completionItem/resolve"),
            ("textDocument/inlayHint", "inlayHint/resolve"),
            ("textDocument/codeAction", "codeAction/resolve"),
            ("textDocument/codeLens", "codeLens/resolve"),
            ("textDocument/documentLink", "documentLink/resolve"),
        ] {
            let items =
                [json!({ "range": span(there), "data": own }), json!({ "range": span(there) })];
            // Not at a place where the proxy completes markup itself.
            sent(&mut state, list, about(URI));
            let shown = answered(&mut state, json!(items));
            for (shown, item) in shown.as_array().unwrap().iter().zip(&items) {
                assert_eq!(shown["range"], span(here), "{list}");
                assert_eq!(&sent(&mut state, resolve, shown.clone()), item, "{resolve}");
                // Resolved, it can be sent back again.
                let resolved = answered(&mut state, item.clone());
                assert_eq!(&resolved, shown, "{resolve}");
            }
        }
        // What a completion list says once of all its items.
        sent(&mut state, "textDocument/completion", about(URI));
        let list = answered(
            &mut state,
            json!({ "itemDefaults": { "data": own, "editRange": span(there) }, "items": [{ "label": "x" }] }),
        );
        assert_eq!(list["itemDefaults"]["editRange"], span(here));
        let back = sent(&mut state, "completionItem/resolve", list["items"][0].clone());
        assert_eq!(back, json!({ "label": "x", "data": own }));

        // An item of a text the server no longer has is refused.
        let caret = json!({ "start": at(1, 4), "end": at(1, 4) });
        assert!(matches!(type_over(&mut state, caret, "{"), Routed::Drop));
        let Routed::Client(refused) =
            ask(&mut state, "completionItem/resolve", list["items"][0].clone())
        else {
            panic!("answered by the proxy")
        };
        assert_eq!(refused["error"]["code"], json!(CONTENT_MODIFIED));
        // So is a place in it that a request about nothing else names, and
        // a list of files with no place in it is not.
        let place = json!({ "arguments": [URI, at(1, here)] });
        assert!(matches!(ask(&mut state, "workspace/executeCommand", place), Routed::Client(_)));
        let files = json!({ "changes": [{ "uri": URI, "type": 2 }, { "uri": "file:///C:/other.rs", "type": 2 }] });
        assert!(matches!(
            ask(&mut state, "workspace/didChangeWatchedFiles", files),
            Routed::Server(_)
        ));
    }

    // L10-F2: positions that are not written as `{ line, character }`, or
    // not beside the document they are in.
    #[test]
    fn folds_commands_and_reports_by_document_map_too() {
        let mut state = State::default();
        let (lowered, here, there) = open_shifted(&mut state);
        let fold = |character: usize| json!([{ "startLine": 1, "startCharacter": character, "endLine": 2, "endCharacter": 1 }]);
        sent(&mut state, "textDocument/foldingRange", about(URI));
        assert_eq!(answered(&mut state, fold(there)), fold(here));

        let arguments = |uri: &str, character: usize| json!([uri, at(1, character), [{ "uri": uri, "range": span(character) }]]);
        let lens = |arguments: Value| json!([{ "range": span(there), "command": { "command": "show", "title": "1 use", "arguments": arguments } }]);
        sent(&mut state, "textDocument/codeLens", about(URI));
        let shown = answered(&mut state, lens(arguments(&lowered, there)));
        assert_eq!(shown[0]["command"]["arguments"], arguments(URI, here));
        let run = sent(
            &mut state,
            "workspace/executeCommand",
            json!({ "command": "show", "arguments": arguments(URI, here) }),
        );
        assert_eq!(run["arguments"], arguments(&lowered, there));
        // One that does not say where it is cannot be put anywhere.
        let nowhere = json!({ "command": "show", "arguments": [at(1, here)] });
        assert!(matches!(ask(&mut state, "workspace/executeCommand", nowhere), Routed::Client(_)));

        sent(&mut state, "textDocument/diagnostic", about(URI));
        let mut related = serde_json::Map::new();
        related.insert(lowered, json!({ "items": [{ "range": span(there) }] }));
        let report = answered(&mut state, json!({ "items": [], "relatedDocuments": related }));
        assert_eq!(report["relatedDocuments"][URI]["items"][0]["range"], span(here));
    }

    // L10-F2: semantic tokens are numbers relative to each other.
    #[test]
    fn semantic_tokens_are_moved_and_a_change_of_them_is_asked_whole() {
        let mut state = State::default();
        let (_, here, there) = open_shifted(&mut state);
        let Routed::Server(asked) = ask(
            &mut state,
            "textDocument/semanticTokens/full/delta",
            json!({ "textDocument": { "uri": URI }, "previousResultId": "1" }),
        ) else {
            panic!("forwarded")
        };
        assert_eq!(asked["method"], json!("textDocument/semanticTokens/full"));
        assert!(asked["params"].get("previousResultId").is_none(), "{asked}");
        // `fn`; `let`; one in what the lowering inserted, just before the
        // tag; `name`; and the brace of the last line.
        let inserted = "    let _ = (1, ".len();
        let result = answered(
            &mut state,
            json!({ "resultId": "2", "data": [
                0, 0, 2, 1, 0,
                1, 4, 3, 1, 0,
                0, inserted - 4, 3, 2, 0,
                0, there - inserted, 4, 3, 1,
                1, 0, 1, 4, 0,
            ] }),
        );
        assert_eq!(
            result,
            json!({ "resultId": "2", "data": [
                0, 0, 2, 1, 0,
                1, 4, 3, 1, 0,
                0, here - 4, 4, 3, 1,
                1, 0, 1, 4, 0,
            ] })
        );
        // A `.rs` document's tokens are its own.
        let other =
            json!({ "textDocument": { "uri": "file:///C:/other.rs" }, "previousResultId": "1" });
        let kept = sent(&mut state, "textDocument/semanticTokens/full/delta", other.clone());
        assert_eq!(kept, other);
    }

    // L10-F19 (4): the target folder is the one Cargo names.
    #[test]
    fn the_lowered_file_is_looked_for_where_cargo_builds() {
        let root = std::env::temp_dir().join(format!("rn-lsp-target-{}", std::process::id()));
        let lowered = root.join("built/debug/build/x-1/out/rsx/app.rs");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(lowered.parent().unwrap()).unwrap();
        std::fs::write(&lowered, "").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        let manifest =
            "[package]\nname = \"x\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";
        std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
        let built = root.join("built");
        assert_eq!(lowered_path(&built, &root, &root.join("src/app.rsx")), lowered);
        // Before a build, a place in that folder and no other.
        let before = lowered_path(&built, &root, &root.join("src/new.rsx"));
        assert_eq!(before, root.join("built/rsx-lsp/new.rs"));

        // Open before Cargo has said where: at the nearest `target`.
        let mut state = State::default();
        let uri = path_to_uri(&root.join("src/app.rsx"));
        let open = json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "version": 7, "text": "fn f() {}\n" } } });
        let Routed::Server(opened) = state.route_client(open) else { panic!("it lowers") };
        let guessed = path_to_uri(&nearest_target(&root).join("rsx-lsp/app.rs"));
        assert_eq!(opened["params"]["textDocument"]["uri"], json!(guessed));
        assert_eq!(std::mem::take(&mut state.to_ask), std::slice::from_ref(&root), "asked once");
        // Then it moves to where the build script wrote it, as it is now.
        let ask = json!({ "jsonrpc": "2.0", "id": 5, "method": "textDocument/references", "params": { "textDocument": { "uri": uri }, "position": { "line": 0, "character": 3 } } });
        assert!(matches!(state.route_client(ask), Routed::Server(_)));
        let (moved, told) = state.located(&root, Some(built.clone()));
        let methods: Vec<_> =
            moved.iter().filter_map(|message| message["method"].as_str()).collect();
        assert_eq!(methods, ["textDocument/didClose", "textDocument/didOpen"]);
        assert_eq!(moved[0]["params"]["textDocument"]["uri"], json!(guessed));
        let document = json!({ "uri": path_to_uri(&lowered), "languageId": "rust", "version": 7, "text": "fn f() {}\n" });
        assert_eq!(moved[1]["params"]["textDocument"], document);
        // The editor hears nothing of the first place: what was reported
        // there is taken back, and what comes from there later is not passed.
        assert_eq!(told.len(), 1);
        assert_eq!(told[0]["params"], json!({ "uri": uri, "diagnostics": [] }));
        let report = |uri: &str| json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": { "uri": uri, "diagnostics": [] } });
        assert!(state.is_late(&report(&guessed)));
        assert!(!state.is_late(&report(&path_to_uri(&lowered))));
        let place = json!([{ "uri": guessed, "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 4 } } }]);
        let late =
            state.route_server(json!({ "jsonrpc": "2.0", "id": 5, "result": place.clone() }));
        assert_eq!(late["error"]["code"], json!(CONTENT_MODIFIED), "{late}");
        assert!(late.get("result").is_none(), "{late}");
        let elsewhere = state.route_server(json!({ "jsonrpc": "2.0", "id": 6, "result": place }));
        assert_eq!(elsewhere["result"][0]["uri"], json!(uri), "{elsewhere}");
        assert_eq!(state.target_of(&root), built);
        assert!(state.to_ask.is_empty(), "not asked again");
        let (again, told) = state.located(&root, Some(built));
        assert!(again.is_empty() && told.is_empty(), "it is there already");
        let close = json!({ "jsonrpc": "2.0", "method": "textDocument/didClose", "params": { "textDocument": { "uri": uri } } });
        assert!(matches!(state.route_client(close), Routed::Server(_)));
        assert!(state.lowered_to_source.is_empty(), "neither name is kept");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn both_sides_are_kept_to_utf_16() {
        let hello = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "capabilities": { "general": { "positionEncodings": ["utf-8", "utf-16"] } } } });
        let Routed::Server(hello) = State::default().route_client(hello) else {
            panic!("forwarded")
        };
        assert_eq!(
            hello.pointer("/params/capabilities/general/positionEncodings"),
            Some(&json!(["utf-16"]))
        );
    }

    #[test]
    fn a_server_s_way_of_writing_a_uri_is_the_same_file() {
        let uri = path_to_uri(Path::new("/home/a b/é.rs"));
        assert_eq!(uri, "file:///home/a%20b/%C3%A9.rs");
        assert_eq!(uri_to_path(&uri), Some(PathBuf::from("/home/a b/é.rs")));
        assert_eq!(same_file("file:///c%3A/a%20b.rs"), same_file("file:///C:/a b.rs"));
        assert_ne!(same_file("file:///c:/A.rs"), same_file("file:///c:/a.rs"));
    }

    // Selected by `-- property` (the nightly 100 000-case run).
    mod property {
        use super::*;
        use proptest::prelude::*;

        /// Markup and Rust fragments, so generated documents reach the
        /// markup, class-string, and structural-edit paths, not only
        /// documents that fail to tokenize.
        const PIECES: &[&str] = &[
            "fn view() -> Node {\n",
            "rsx! {",
            "<Column key=\"a\" gap=4>",
            "</Column>",
            "<Label text=\"x\" />",
            "<Button text={label} class=\"p-2 hover:bg-",
            "\"",
            "{",
            "}",
            "\n",
            "\r\n",
            " ",
            "<",
            "/>",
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
        ];

        const METHODS: &[&str] = &[
            "textDocument/completion",
            "textDocument/hover",
            "textDocument/definition",
            "textDocument/didChange",
            "textDocument/references",
            "rustnative/setAttribute",
            "rustnative/removeElement",
            "rustnative/insertElement",
            "rustnative/moveElement",
        ];

        fn document() -> impl Strategy<Value = String> {
            prop::collection::vec(
                prop_oneof![prop::sample::select(PIECES).prop_map(str::to_owned), ".{0,3}"],
                0..40,
            )
            .prop_map(|pieces| pieces.concat())
        }

        fn position() -> impl Strategy<Value = Value> {
            (0u64..12, 0u64..120)
                .prop_map(|(line, character)| json!({ "line": line, "character": character }))
        }

        fn request() -> impl Strategy<Value = (&'static str, Value, Value, Value, u64, String)> {
            (prop::sample::select(METHODS), position(), position(), position(), 0u64..6, document())
        }

        /// What an editor does with a change: its text as UTF-16, the ends
        /// as code units from the start.
        fn edited(text: &[u16], start: usize, end: usize, new: &str) -> Vec<u16> {
            let new: Vec<u16> = new.encode_utf16().collect();
            [&text[..start], &new[..], &text[end..]].concat()
        }

        /// The position `index` code units into `text`.
        fn position_of(text: &[u16], index: usize) -> Value {
            let before = &text[..index];
            let newline = u16::from(b'\n');
            let line = before.iter().filter(|&&unit| unit == newline).count();
            let character = before.iter().rev().take_while(|&&unit| unit != newline).count();
            json!({ "line": line, "character": character })
        }

        /// The nearest place at or before `index` a caret can be: not inside
        /// a surrogate pair or a `\r\n`.
        fn caret(text: &[u16], index: usize) -> usize {
            let mut at = index.min(text.len());
            while at > 0
                && text.get(at).is_some_and(|&unit| {
                    (0xDC00..0xE000).contains(&unit)
                        || (unit == u16::from(b'\n') && text[at - 1] == u16::from(b'\r'))
                })
            {
                at -= 1;
            }
            at
        }

        // Task 9.3: p95 of a keystroke and the completion after it, on a
        // document of 5 000 lines.
        #[test]
        #[cfg_attr(debug_assertions, ignore = "a time means something in a release build")]
        fn a_keystroke_in_a_5_000_line_document_is_answered_within_100_ms() {
            let root = std::env::temp_dir().join(format!("rn-lsp-p95-{}", std::process::id()));
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
            let uri = path_to_uri(&root.join("src/app.rsx"));
            let view = "fn view() -> Node {\n    <Column key=\"a\" gap=4>\n        <Label key=\"b\" text=\"é\" class=\"p-2\" />\n    </Column>\n}\n";
            let text = view.repeat(1_000);
            assert_eq!(text.lines().count(), 5_000);
            let mut state = State::default();
            state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "version": 1, "text": text } } }));
            let end = view.lines().nth(2).unwrap().find("p-2").unwrap() + 3 - "é".len() + 1;
            // Inside a function, and above one: an item has no end while it
            // is typed, nor its brackets.
            let signature = "fn new_view(cx: &mut ComponentContext<'_, Model>, names: &[&str], count: usize) -> Node { todo!() }";
            for (what, line, end, typed) in [
                ("a class", 2_502, end, "0".repeat(100)),
                ("an item", 2_500, 0, signature.to_owned()),
            ] {
                if what == "an item" {
                    // A line of its own.
                    let start = json!({ "line": line, "character": 0 });
                    state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": uri, "version": 500 }, "contentChanges": [{ "range": { "start": start, "end": start }, "text": "\n" }] } }));
                }
                let mut times: Vec<std::time::Duration> = typed
                    .chars()
                    .enumerate()
                    .map(|(step, key)| {
                        let caret = json!({ "line": line, "character": end + step });
                        let started = std::time::Instant::now();
                        let typed = state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": uri, "version": step + 501 }, "contentChanges": [{ "range": { "start": caret, "end": caret }, "text": key.to_string() }] } }));
                        let answered = state.route_client(json!({ "jsonrpc": "2.0", "id": step, "method": "textDocument/completion", "params": { "textDocument": { "uri": uri }, "position": { "line": line, "character": end + step + 1 } } }));
                        let time = started.elapsed();
                        if what == "a class" {
                            assert!(matches!(typed, Routed::Server(_)));
                            assert!(matches!(answered, Routed::Client(_)), "in the class string");
                        }
                        time
                    })
                    .collect();
                times.sort();
                let (p50, p95) = (times[times.len() / 2 - 1], times[times.len() * 95 / 100 - 1]);
                eprintln!("{what}: p50 {p50:?}, p95 {p95:?}");
                assert!(p95 <= std::time::Duration::from_millis(100), "{what}: p95 {p95:?}");
            }
            assert!(state.documents[&uri].current, "the item is whole now");
            std::fs::remove_dir_all(&root).unwrap();
        }

        proptest! {
            // L10.11: whatever is typed, and whether or not it lowers, the
            // proxy has the editor's text, and the server the lowering of
            // the newest one that lowers.
            #[test]
            fn the_proxy_s_text_is_the_editor_s_after_every_edit(
                text in document(),
                edits in prop::collection::vec((0usize..400, 0usize..12, document()), 1..8),
            ) {
                let mut editor: Vec<u16> = text.encode_utf16().collect();
                let mut state = State::default();
                let mut server = None;
                let heard = |routed: Routed, server: &mut Option<String>| {
                    if let Routed::Server(message) = routed {
                        let text = message
                            .pointer("/params/textDocument/text")
                            .or_else(|| message.pointer("/params/contentChanges/0/text"));
                        *server = text.and_then(Value::as_str).map(str::to_owned);
                    }
                };
                heard(super::open(&mut state, &text), &mut server);
                for (start, length, new) in edits {
                    let start = caret(&editor, start);
                    let end = caret(&editor, start + length).max(start);
                    let range = json!({ "start": position_of(&editor, start), "end": position_of(&editor, end) });
                    heard(type_over(&mut state, range, &new), &mut server);
                    editor = edited(&editor, start, end, &new);
                    let editor = String::from_utf16(&editor).unwrap();
                    prop_assert_eq!(&state.texts[URI], &editor);
                    let options = options(uri_to_path(URI).unwrap());
                    let lowered = rustnative_markup::compile(&editor, &options).ok();
                    let lowered = lowered.map(|output| output.code);
                    let current = state.documents.get(URI).is_some_and(|document| document.current);
                    prop_assert_eq!(current, lowered.is_some());
                    if lowered.is_some() {
                        prop_assert_eq!(&server, &lowered);
                    }
                }
            }

            #[test]
            fn any_document_and_request_is_answered_without_a_panic(
                rsx in any::<bool>(),
                text in document(),
                requests in prop::collection::vec(request(), 0..6),
                frame in prop::collection::vec(any::<u8>(), 0..64),
            ) {
                // The LSP proxy's handlers on generated documents (plan task
                // 1.4's `lsp` target, as a property test: the CLI is a binary
                // crate the fuzz workspace cannot link).
                let uri = if rsx { "file:///rn-lsp-property/src/app.rsx" } else { "file:///rn-lsp-property/src/app.rs" };
                let mut state = State::default();
                let open = json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "languageId": "rsx", "version": 1, "text": text } } });
                let _ = state.route_client(open);
                for (id, (method, at, start, end, index, new_text)) in requests.into_iter().enumerate() {
                    let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {
                        "textDocument": { "uri": uri, "version": id + 2 },
                        "position": at, "parent": start,
                        "contentChanges": [{ "range": { "start": start, "end": end }, "text": new_text }],
                        "index": index, "name": "text", "value": "\"B\"", "markup": new_text,
                    } });
                    let _ = state.route_client(message);
                    let lowered = state.documents.get(uri).map(|document| document.lowered_uri.clone());
                    let published = json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
                        "uri": lowered.unwrap_or_else(|| uri.to_owned()),
                        "diagnostics": [{ "range": { "start": start, "end": end }, "message": "x" }],
                    } });
                    let _ = state.route_server(published);
                }
                #[expect(clippy::let_underscore_must_use, reason = "the property is that any input is read or refused without a panic")]
                let _ = read_message(&mut BufReader::new(frame.as_slice()));
            }
        }
    }
}
