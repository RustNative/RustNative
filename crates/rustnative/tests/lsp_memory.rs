//! What the language server's proxy holds after thousands of edits: an
//! editor keeps it for days (L10-F2, L2-F26).

#![allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use rustnative_cli::lsp::{Routed, State};
use serde_json::{Value, json};

/// The bytes live allocations hold, over every thread.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

#[expect(
    clippy::cast_possible_wrap,
    reason = "no allocation exceeds isize::MAX bytes (Layout guarantees it)"
)]
// SAFETY: every method forwards to `System` with the arguments it was
// given and returns what `System` returned; the counting touches only an
// atomic, never the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract, which is `System`'s.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` came from this allocator, so from `System`.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const FUNCTION: &str = "fn view() -> Node {\n    <Column key=\"a\" gap=4>\n        <Label key=\"b\" text=\"x\" class=\"p-2\" />\n    </Column>\n}\n";

/// The place after `p-2` in the first function, in the line of the label.
fn caret(past: usize) -> Value {
    let line = FUNCTION.lines().nth(2).expect("the label's line");
    json!({ "line": 2, "character": line.find("p-2").expect("its class") + 3 + past })
}

fn tell(state: &mut State, method: &str, params: Value) -> Routed {
    let mut message = json!({ "jsonrpc": "2.0", "method": method });
    message["params"] = params;
    state.route_client(message)
}

fn open(state: &mut State, uri: &str) {
    let document =
        json!({ "uri": uri, "languageId": "rsx", "version": 1, "text": FUNCTION.repeat(8) });
    tell(state, "textDocument/didOpen", json!({ "textDocument": document }));
}

/// Puts `text` in the place of the `over` characters after the class.
fn edit(state: &mut State, uri: &str, over: usize, text: &str) -> Routed {
    let range = json!({ "start": caret(0), "end": caret(over) });
    let change = json!({ "range": range, "text": text });
    let document = json!({ "uri": uri, "version": 2 });
    tell(
        state,
        "textDocument/didChange",
        json!({ "textDocument": document, "contentChanges": [change] }),
    )
}

/// A letter typed and taken back, one that ends the class too early (the text
/// does not lower then) and is taken back, and what an editor asks meanwhile.
fn round(state: &mut State, uri: &str, number: usize) {
    edit(state, uri, 0, "x");
    for (id, method) in ["completion", "hover", "references"].into_iter().enumerate() {
        let id = number * 4 + id;
        let method = format!("textDocument/{method}");
        let params = json!({ "textDocument": { "uri": uri }, "position": caret(0) });
        let asked = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Routed::Server(asked) = state.route_client(asked) {
            let uri = &asked["params"]["textDocument"]["uri"];
            let range = json!({ "start": caret(0), "end": caret(1) });
            let found = json!([{ "uri": uri, "range": range }]);
            state.route_server(json!({ "jsonrpc": "2.0", "id": id, "result": found }));
            state.route_server(json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": { "uri": uri, "diagnostics": [{ "range": range, "message": "x" }] },
            }));
        }
    }
    edit(state, uri, 1, "\" <");
    edit(state, uri, 3, "");
    if number.is_multiple_of(50) {
        tell(state, "textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
        open(state, uri);
    }
}

#[test]
fn a_session_of_thousands_of_edits_keeps_no_memory() {
    let mut state = State::default();
    let files = ["file:///rn-lsp-memory/src/app.rsx", "file:///rn-lsp-memory/src/app.rs"];
    for uri in files {
        open(&mut state, uri);
        let edited = edit(&mut state, uri, 0, "x");
        assert!(matches!(edited, Routed::Server(_)), "the edit reaches the server");
        edit(&mut state, uri, 1, "");
    }
    // The document does not lower in the middle of a round.
    assert!(matches!(edit(&mut state, files[0], 0, "\" <"), Routed::Drop));
    edit(&mut state, files[0], 3, "");
    let mut rounds = |numbers: std::ops::Range<usize>| {
        for number in numbers {
            for (at, uri) in files.into_iter().enumerate() {
                round(&mut state, uri, number * 2 + at * 1_000_000);
            }
        }
        LIVE.load(Ordering::Relaxed)
    };
    let before = rounds(0..100);
    let kept = rounds(100..1_100) - before;
    // A hundred bytes kept of each round would be 200 KB.
    assert!(kept < 32 * 1024, "{kept} bytes kept after 6 000 edits");
}
