//! Every host callback runs its body through the guarded entry (L6-F12,
//! L6-F13, L6-F24; `docs/superpowers/plans/2026-10-15-layer-solidity.md`
//! Task 6.1).
//!
//! A panic that unwinds out of an `extern "C"` or `extern "system"`
//! function aborts the process, whatever the application's panic policy
//! says. So the whole body of every such function in a backend's sources,
//! of every COM method a `#[implement]` object answers, of every virtual
//! function a GLib subclass overrides, and of every GLib signal closure
//! (`.connect_…`) is one call to the backend's guarded entry: `guarded` (or
//! `guarded_com`) on Windows and GTK, which route into
//! `rustnative_core::panic::guarded`; `guard` for JNI natives and the
//! interop runtime. A signal closure may instead be one call that only
//! queues work ([`QUEUEING`]). Nothing that calls anything may follow the
//! guard call. A function that must not be wrapped is on [`ALLOWED`] with
//! the reason; a signal handler there must also contain no call that can
//! panic, since it cannot allocate to catch one. That check reads the
//! handler's own text, not the functions it calls.

#![allow(
    clippy::string_slice,
    reason = "every index is the position of an ASCII byte found in text whose literals and               comments are blanked to spaces, so it is always a character boundary"
)]

use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// The crates whose sources the host calls into.
const CRATES: [&str; 6] = [
    "rustnative-windows",
    "rustnative-linux",
    "rustnative-android",
    "rustnative-tui",
    "rustnative-web",
    "rustnative-interop",
];

/// The entries a first statement may call.
const ENTRIES: [&str; 3] = ["guarded", "guarded_com", "guard"];

/// Host callbacks that are not wrapped: file (relative to `crates/`),
/// function, whether it is a signal handler (and so must contain no
/// panicking call), and why.
const ALLOWED: [(&str, &str, bool, &str); 16] = [
    (
        "rustnative-tui/src/term/unix.rs",
        "on_signal",
        true,
        "a signal handler: catching a panic allocates, which is not async-signal-safe; it only \
         stores atomics and writes a byte",
    ),
    (
        "rustnative-windows/src/crash.rs",
        "on_exception",
        false,
        "the unhandled-exception filter: the process is already ending in a fault, and the \
         filter only writes the crash report",
    ),
    (
        "rustnative-linux/src/gtk/accessibility.rs",
        "free_c_string",
        true,
        "a GDestroyNotify that only drops the CString GLib hands back",
    ),
    (
        "rustnative-windows/src/native/guarantees_integration.rs",
        "end_menu",
        false,
        "a test-only timer procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/guarantees_integration.rs",
        "end_sizing",
        false,
        "a test-only timer procedure (cfg(test))",
    ),
    (
        "rustnative-linux/src/desktop/fake_bus.rs",
        "method_call",
        false,
        "a test-only fake D-Bus service (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/test_support.rs",
        "minimal_wndproc",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/uia_integration.rs",
        "HandleAutomationEvent",
        false,
        "a test-only UI Automation client handler (cfg(test))",
    ),
    WASM[0],
    WASM[1],
    WASM[2],
    WASM[3],
    WASM[4],
    WASM[5],
    WASM[6],
    WASM[7],
];

const WASM_REASON: &str = "a wasm32-unknown-unknown export: that target always aborts on a panic \
                           (the browser sees a trap), so there is no unwind to catch";

const WASM: [(&str, &str, bool, &str); 8] = [
    ("rustnative-web/src/wasm.rs", "rn_alloc", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_init", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_dispatch", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_pump", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_view", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_out", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_deadline", false, WASM_REASON),
    ("rustnative-web/src/wasm.rs", "rn_complete", false, WASM_REASON),
];

/// Calls a signal handler may not make: each can panic.
const PANICKING: [&str; 9] = [
    ".unwrap(",
    ".expect(",
    "panic!",
    "assert",
    "unreachable!",
    "todo!",
    "format!",
    "vec!",
    "to_string(",
];

/// What a host callback's body may consist of besides one of
/// [`ENTRIES`]: a GLib signal closure may also be a single call that only
/// queues work (`post`, `post_later`, `report`) or answers through the
/// guarded work loop (`answer`). Their arguments are evaluated outside the
/// guard, so they must stay plain values.
const QUEUEING: [&str; 4] = ["post", "post_later", "report", "answer"];

/// A host callback found in a source file.
struct Callback {
    file: String,
    name: String,
    line: usize,
    /// The body's text, comments and literals blanked.
    body: String,
    /// Whether the body is one call to an entry (or, for a signal closure,
    /// to a queueing function) with nothing after it that can call
    /// anything.
    guarded: bool,
}

fn rust_files(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

fn blank_range(out: &mut [u8], from: usize, to: usize) {
    let to = to.min(out.len());
    for byte in out.iter_mut().take(to).skip(from) {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

const fn ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `text` with comments and the insides of string and character literals
/// replaced by spaces (newlines kept), so brackets and keywords in them
/// are not read as code. Byte offsets and lines are unchanged.
fn blank(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let find = |from: usize, what: &str| text.get(from..).and_then(|rest| rest.find(what));
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        if rest.starts_with(b"//") {
            let end = rest.iter().position(|&b| b == b'\n').map_or(bytes.len(), |n| index + n);
            blank_range(&mut out, index, end);
            index = end;
        } else if rest.starts_with(b"/*") {
            let end = find(index + 2, "*/").map_or(bytes.len(), |n| index + 4 + n);
            blank_range(&mut out, index, end);
            index = end;
        } else if bytes[index] == b'r'
            && (index == 0 || !ident(bytes[index - 1]))
            && matches!(rest.get(1), Some(b'"' | b'#'))
        {
            let hashes = rest.iter().skip(1).take_while(|&&b| b == b'#').count();
            if rest.get(1 + hashes) == Some(&b'"') {
                let close = format!("\"{}", "#".repeat(hashes));
                let from = index + 2 + hashes;
                let end = find(from, &close).map_or(bytes.len(), |n| from + n);
                blank_range(&mut out, from, end);
                index = end + close.len();
            } else {
                index += 1;
            }
        } else if bytes[index] == b'"' {
            let mut end = index + 1;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            blank_range(&mut out, index + 1, end);
            index = end + 1;
        } else if bytes[index] == b'\'' {
            // A character literal (`'x'`, `'\n'`, `'{'`), or a lifetime.
            let width = text
                .get(index + 1..)
                .and_then(|rest| rest.chars().next())
                .map_or(1, char::len_utf8);
            if rest.get(1) == Some(&b'\\') {
                let end = find(index + 2, "'").map_or(bytes.len(), |n| index + 2 + n);
                blank_range(&mut out, index + 1, end);
                index = end + 1;
            } else if bytes.get(index + 1 + width) == Some(&b'\'') {
                blank_range(&mut out, index + 1, index + 1 + width);
                index += 2 + width;
            } else {
                index += 1;
            }
        } else {
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The index of the bracket that closes the one at `open`.
fn matching(code: &[u8], open: usize) -> Option<usize> {
    let (opening, closing) = match code.get(open)? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        _ => (b'{', b'}'),
    };
    let mut depth = 0_usize;
    for (index, &byte) in code.iter().enumerate().skip(open) {
        if byte == opening {
            depth += 1;
        } else if byte == closing {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// Whether `code` (blanked) is one call to a function named in `names`
/// (through any path, its result possibly bound with `let`), followed by
/// nothing that can call anything: a literal, a binding's name, an `if`
/// over it.
fn is_one_call(code: &str, names: &[&str]) -> bool {
    let code = code.trim();
    let code = code.strip_prefix("let ").map_or(code, |rest| {
        rest.split_once(" = ").map_or(rest, |(binding, value)| {
            if binding.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                value
            } else {
                rest
            }
        })
    });
    let Some(open) = code.find('(') else { return false };
    let callee = code[..open].trim_end();
    let path_like =
        callee.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '$'));
    let is_entry =
        names.iter().any(|name| callee == *name || callee.ends_with(&format!("::{name}")));
    let Some(end) = matching(code.as_bytes(), open) else { return false };
    let rest = &code[end + 1..];
    path_like && is_entry && !rest.contains(['(', '[', '!', '.', '?'])
}

fn line_of(code: &str, offset: usize) -> usize {
    code[..offset].matches('\n').count() + 1
}

/// The function declared at `offset` in `code` (blanked): its body's
/// braces, or `None` for a declaration without a body.
fn body_of(code: &str, offset: usize) -> Option<(usize, usize)> {
    let bytes = code.as_bytes();
    let mut depth = 0_isize;
    for (index, &byte) in bytes.iter().enumerate().skip(offset) {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b';' if depth == 0 => return None,
            b'{' if depth == 0 => return matching(bytes, index).map(|close| (index, close)),
            _ => {}
        }
    }
    None
}

/// The name of the function `line` declares, if it does.
fn declared(line: &str) -> Option<String> {
    let after = line.split_once("fn ")?.1;
    let name: String =
        after.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    (!name.is_empty()).then_some(name)
}

fn function(file: &str, code: &str, offset: usize) -> Option<Callback> {
    let line_end = code[offset..].find('\n').map_or(code.len(), |n| offset + n);
    let name = declared(&code[offset..line_end])?;
    let (open, close) = body_of(code, offset)?;
    let body = &code[open + 1..close];
    Some(Callback {
        file: file.to_owned(),
        name,
        line: line_of(code, offset),
        body: body.to_owned(),
        guarded: is_one_call(body, &ENTRIES),
    })
}

/// Every host callback in `text`:
/// - every `extern "C"`, `extern "system"` or plain `extern` function;
/// - every method taking `self` of an `impl …Impl for …` block: the COM
///   vtable methods `#[implement]` generates extern shims for
///   (`IFoo_Impl`), and the virtual functions of a GLib subclass
///   (`WidgetImpl`, `AccessibleImpl`), which GLib calls through extern
///   trampolines that do not catch;
/// - the closure handed to every `.connect_…(` call: a GLib signal
///   handler, called the same way.
fn callbacks(file: &str, text: &str) -> Vec<Callback> {
    let code = blank(text);
    let mut found = Vec::new();
    let mut offset = 0;
    let mut impl_end = 0;
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let start = offset + (line.len() - trimmed.len());
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        if let Some(at) = words.iter().position(|word| *word == "fn") {
            let before = &words[..at];
            let qualifiers = before.iter().all(|word| {
                matches!(*word, "pub" | "pub(crate)" | "unsafe" | "extern") || word.starts_with('"')
            });
            let external = before.contains(&"extern");
            let method = start < impl_end
                && body_of(&code, start)
                    .is_some_and(|(open, _)| code[start..open].contains("self"));
            if qualifiers && (external || method) {
                found.extend(function(file, &code, start));
            }
        }
        if words.first() == Some(&"impl")
            && words.windows(2).any(|pair| pair[0].ends_with("Impl") && pair[1] == "for")
        {
            if let Some(open) = code[start..].find('{').map(|n| start + n) {
                impl_end = matching(code.as_bytes(), open).unwrap_or(open);
            }
        }
        offset += line.len();
    }
    found.extend(signal_closures(file, &code));
    found
}

/// How a call hands GLib a closure it calls back later, through a
/// trampoline that does not catch:
/// - a call through a toolkit path (`glib::…`, `gio::…`, `gtk::…`,
///   `gdk::…`, `soup::…`) with a closure argument;
/// - a method whose name says it registers one: a signal's `connect_…`, the
///   main loop's `idle_add…`, `timeout_add…`, `invoke…` and
///   `add_tick_callback`, a D-Bus object's `method_call` and `property`,
///   and any `…_async` call's ready callback.
const TOOLKIT_PATHS: [&str; 6] = ["glib::", "gio::", "gtk::", "gdk::", "gdk_pixbuf::", "soup::"];
const REGISTRATION_PREFIXES: [&str; 4] = ["connect_", "idle_add", "timeout_add", "invoke"];
const REGISTRATION_NAMES: [&str; 3] = ["add_tick_callback", "method_call", "property"];

fn is_registration(path: &str, name: &str, method: bool) -> bool {
    // The toolkit's own paths (`gtk::glib::…` included), not this crate's
    // (`crate::gtk::backend::guarded` is the guard itself).
    let toolkit = TOOLKIT_PATHS.iter().any(|toolkit| path.starts_with(toolkit));
    let named = REGISTRATION_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || REGISTRATION_NAMES.contains(&name)
        || name.ends_with("_async");
    toolkit || (named && (method || path.contains("::")))
}

/// The closure argument of every call in `code` (blanked) that hands GLib
/// a callback ([`is_registration`]).
fn signal_closures(file: &str, code: &str) -> Vec<Callback> {
    let entries: Vec<&str> = ENTRIES.iter().chain(QUEUEING.iter()).copied().collect();
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut found = Vec::new();
    for (open, _) in code.match_indices('(') {
        let before = &code[..open];
        let name_start = before.rfind(|c: char| !ident(c)).map_or(0, |at| at + 1);
        let name = &before[name_start..];
        if name.is_empty() || before[..name_start].trim_end().ends_with("fn") {
            continue;
        }
        let path_start =
            before[..name_start].rfind(|c: char| !(ident(c) || c == ':')).map_or(0, |at| at + 1);
        let path = &before[path_start..open];
        let method = before[..name_start].ends_with('.');
        if is_registration(path, name, method) {
            found.extend(closure_at(file, code, &entries, name_start));
        }
    }
    found
}

/// The registration call whose name starts at `at`, as a callback.
fn closure_at(file: &str, code: &str, entries: &[&str], at: usize) -> Option<Callback> {
    let bytes = code.as_bytes();
    let name: String =
        code[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    let open = at + name.len();
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let close = matching(bytes, open)?;
    let arguments = &code[open + 1..close];
    // The closure argument: an argument that starts with `|` (or `move
    // |`), not a `|` inside one (a bitwise or of flags).
    let body = closure_body(arguments)?;
    let guarded = if body.starts_with('{') {
        let end = matching(body.as_bytes(), 0).unwrap_or(body.len());
        let inner = body.get(1..end).unwrap_or_default();
        inner.trim().is_empty() || is_one_call(inner, entries)
    } else {
        is_one_call(body, entries)
    };
    Some(Callback {
        file: file.to_owned(),
        name,
        line: line_of(code, at),
        body: arguments.to_owned(),
        guarded,
    })
}

/// The body of the first closure among `arguments` (blanked), each
/// argument split at its top-level commas.
fn closure_body(arguments: &str) -> Option<&str> {
    let bytes = arguments.as_bytes();
    let mut depth = 0_usize;
    let mut start = Some(0);
    for (index, &byte) in bytes.iter().enumerate() {
        // At the start of an argument: is it a closure? Its parameters
        // may hold commas of their own, so it is read from here.
        if let Some(from) = start.take() {
            let argument = arguments[from..].trim_start();
            let argument = argument.strip_prefix("move").map_or(argument, str::trim_start);
            if let Some(parameters) = argument.strip_prefix('|') {
                let end = parameters.find('|')?;
                return Some(parameters[end + 1..].trim_start());
            }
        }
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => start = Some(index + 1),
            _ => {}
        }
    }
    None
}

/// The first words of `body`, for a message.
fn summary(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect()
}

fn all_callbacks() -> Vec<Callback> {
    let crates = workspace().join("crates");
    let mut found = Vec::new();
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&crates.join(name).join("src"), &mut files);
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let relative =
                path.strip_prefix(&crates).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            found.extend(callbacks(&relative, &text));
        }
    }
    found
}

// L6-F12, L6-F13, L6-F24
#[test]
fn every_host_callback_enters_through_the_guard() {
    let found = all_callbacks();
    assert!(found.len() > 40, "the scan found the backends' callbacks: {}", found.len());
    let mut offenders = Vec::new();
    for callback in &found {
        let allowed = ALLOWED
            .iter()
            .find(|(file, name, ..)| *file == callback.file && *name == callback.name);
        match allowed {
            Some((_, _, signal_handler, _)) => {
                if *signal_handler {
                    for call in PANICKING {
                        if callback.body.contains(call) {
                            offenders.push(format!(
                                "{}:{} `{}` is allowed unguarded but calls `{call}`",
                                callback.file, callback.line, callback.name
                            ));
                        }
                    }
                }
            }
            None if !callback.guarded => offenders.push(format!(
                "{}:{} `{}` is not one guarded call: `{}`",
                callback.file,
                callback.line,
                callback.name,
                summary(&callback.body)
            )),
            None => {}
        }
    }
    assert!(
        offenders.is_empty(),
        "host callbacks that do not enter through the guard:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn every_allowed_callback_still_exists() {
    let found = all_callbacks();
    for (file, name, _, reason) in ALLOWED {
        assert!(reason.len() > 10, "{file} `{name}` says why it is allowed");
        assert!(
            found.iter().any(|callback| callback.file == file && callback.name == name),
            "{file} `{name}` is on the allow-list but no longer exists"
        );
    }
}

/// The interop generator writes its shims as text: each one's body is a
/// `runtime::guard` call.
#[test]
fn every_generated_interop_shim_enters_through_the_guard() {
    let path = workspace().join("crates/rustnative-interop/src/generate.rs");
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let shims: Vec<&str> = text.split("extern \\\"C\\\" fn ").skip(1).collect();
    assert!(shims.len() > 1, "the generator's shims were found");
    for shim in shims {
        let head = shim.split("extern \\\"C\\\"").next().unwrap_or(shim);
        let body = head.split_once("{{").map_or("", |(_, body)| body).trim_start();
        let body = body.strip_prefix("\\n").unwrap_or(body).trim_start();
        // `last_error` only reads a thread-local and `string_free` only
        // drops a `CString`: neither can panic.
        let infallible = head.contains("_last_error() ->")
            || head.contains("_string_free(value: *mut ::core::ffi::c_char)");
        assert!(
            body.starts_with("::rustnative_interop::runtime::guard(") || infallible,
            "a generated shim does not start with the guard: {}",
            shim.chars().take(120).collect::<String>()
        );
    }
}

#[test]
fn the_scan_reads_signatures_bodies_and_entries() {
    let source = concat!(
        "unsafe extern \"system\" fn proc(\n    hwnd: HWND,\n) -> LRESULT {\n",
        "    // why {\n    guarded(\"proc\", hwnd, || 0, || { let c = '{'; 1 })\n}\n\n",
        "impl IFoo_Impl for Foo_Impl {\n    unsafe fn Bar(&self) -> Result<()> {\n",
        "        perform()\n    }\n}\n",
        "impl WidgetImpl for RnCanvas {\n    fn snapshot(&self, s: &Snapshot) {\n",
        "        guarded(\"snapshot\", || (), || paint(s));\n        risky();\n    }\n}\n",
        "let pointer: unsafe extern \"system\" fn(u32);\n",
        "extern fn bare() { guard(\"bare\", || ()) }\n",
        "fn helper(&self) { other() }\n",
        "widget.connect_clicked(move |_| post(Work::Click));\n",
        "widget.connect_changed(move |entry| { let text = entry.text(); post(text) });\n",
    );
    let found = callbacks("x.rs", source);
    let names: Vec<(&str, bool)> =
        found.iter().map(|callback| (callback.name.as_str(), callback.guarded)).collect();
    assert_eq!(
        names,
        [
            ("proc", true),
            ("Bar", false),
            ("snapshot", false),
            ("bare", true),
            ("connect_clicked", true),
            ("connect_changed", false),
        ]
    );
    let bound = "let taken = super::guard(\"k\", || { x() });\n if taken { 1 } else { 0 }";
    assert!(is_one_call(bound, &ENTRIES));
    assert!(is_one_call("$crate::__private::guard(\"JNI_OnLoad\", || 0)", &ENTRIES));
    assert!(!is_one_call("let guard = lock();", &ENTRIES));
    assert!(!is_one_call("guard(\"a\", || ()); risky()", &ENTRIES));
}
