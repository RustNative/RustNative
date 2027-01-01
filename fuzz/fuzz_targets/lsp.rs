//! The language server's proxy (`State`): a document, then whatever an editor
//! and the server may say of it; and the framing of one message
//! (`read_message`).
//!
//! The input is split at each 0xFF, which no UTF-8 text has. The first part is
//! the document's text, after a byte that says whether it is a `.rsx` file. Of
//! each other part, five bytes are what is said and the two places it is said
//! of; the rest is text.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_cli::lsp::{State, read_message};
use serde_json::json;

const METHODS: [&str; 11] = [
    "textDocument/didChange",
    "textDocument/completion",
    "textDocument/hover",
    "textDocument/definition",
    "textDocument/references",
    "textDocument/didClose",
    "textDocument/didOpen",
    "rustnative/setAttribute",
    "rustnative/removeElement",
    "rustnative/insertElement",
    "rustnative/moveElement",
];

/// Under `--cfg fuzzing`, which `cargo fuzz` sets unless told not to, every
/// position is 0, and nothing here would cut a text at a place in it.
fn has_positions() {
    let mut tokens = "a b".parse::<proc_macro2::TokenStream>().expect("lexes").into_iter();
    let second = tokens.nth(1).expect("two tokens").span().byte_range();
    assert_eq!(second, 2..3, "no positions: `cargo fuzz run --no-cfg-fuzzing`");
}

fuzz_target!(init: has_positions(), |data: &[u8]| {
    let _ = read_message(&mut &*data);
    let mut parts = data.split(|byte| *byte == 0xFF);
    let Some((kind, text)) = parts.next().and_then(<[u8]>::split_first) else { return };
    let uri = if kind % 2 == 0 {
        "file:///rn-lsp-fuzz/src/app.rsx"
    } else {
        "file:///rn-lsp-fuzz/src/app.rs"
    };
    let mut state = State::default();
    let _ = state.route_client(json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
        "textDocument": { "uri": uri, "languageId": "rsx", "version": 1, "text": String::from_utf8_lossy(text) },
    } }));
    for (id, part) in parts.enumerate() {
        let Some((&[method, line, character, end_line, end_character], text)) =
            part.split_first_chunk()
        else {
            continue;
        };
        let text = String::from_utf8_lossy(text);
        let start = json!({ "line": line, "character": character });
        let end = json!({ "line": end_line, "character": end_character });
        let range = json!({ "start": start, "end": end });
        let _ = state.route_client(json!({
            "jsonrpc": "2.0", "id": id, "method": METHODS[usize::from(method) % METHODS.len()], "params": {
                "textDocument": { "uri": uri, "version": id + 2, "text": text },
                "position": start, "parent": end, "index": end_character, "name": "text",
                "contentChanges": [{ "range": range, "text": text }],
                "value": text, "markup": text,
            },
        }));
        // An answer to it, and a report on the file as the editor names it.
        let _ = state.route_server(
            json!({ "jsonrpc": "2.0", "id": id, "result": [{ "uri": uri, "range": range }] }),
        );
        let _ = state.route_server(json!({
            "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
            "params": { "uri": uri, "diagnostics": [{ "range": range, "message": text }] },
        }));
    }
});
