//! Every host callback runs its body through the guarded entry (L6-F12,
//! L6-F13, L6-F24; `docs/superpowers/plans/2026-10-15-layer-solidity.md`
//! Task 6.1).
//!
//! A panic that unwinds out of an `extern "C"` or `extern "system"`
//! function aborts the process, whatever the application's panic policy
//! says. So the whole body of every such function in a backend's sources,
//! of every COM method a `#[implement]` object answers, and of every
//! virtual function a GLib subclass overrides is one call to the backend's
//! guarded entry: `guarded` (or `guarded_com`, `guarded_proc`) on Windows and GTK, which
//! route into `rustnative_core::panic::guarded`; `guard` for JNI natives
//! and the interop runtime. Nothing that calls anything may follow it.
//!
//! A closure handed to the toolkit (GLib, GIO, GTK, GDK, libsoup) is made
//! only by `gtk::callbacks` (`callback!`, `dbus_method!`), which guards it
//! itself: outside that module, every registration's callback argument is
//! one of those macros, and a registration with any other argument — a
//! literal closure, a closure in a variable, a function item, another
//! macro, a forwarded parameter — fails, so the rule fails closed.
//!
//! A function that must not be wrapped is on [`ALLOWED`] with the reason;
//! a signal handler there must also contain no call that can panic, since
//! it cannot allocate to catch one. That check reads the handler's own
//! text, not the functions it calls.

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
const ENTRIES: [&str; 4] = ["guarded", "guarded_com", "guarded_proc", "guard"];

/// Host callbacks that are not wrapped: file (relative to `crates/`),
/// function, whether it is a signal handler (and so must contain no
/// panicking call), and why.
const ALLOWED: [(&str, &str, bool, &str); 33] = [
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
        "rustnative-windows/src/crash.rs",
        "is_a_snapshot",
        true,
        "Windows asks it while it writes a crash's dump, where the heap may be broken and the stack \
         nearly used up: catching a panic allocates; it only reads one number and writes another",
    ),
    (
        "rustnative-windows/src/crash.rs",
        "uses_its_stack_up",
        false,
        "a test-only thread, which crashes on purpose (cfg(test))",
    ),
    (
        "rustnative-linux/src/gtk/accessibility.rs",
        "free_c_string",
        true,
        "a GDestroyNotify that only drops the CString GLib hands back",
    ),
    (
        "rustnative-windows/src/native/guarantees_integration.rs",
        "tick",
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
        "rustnative-linux/src/gtk/services_integration.rs",
        "formats",
        false,
        "a test-only content provider (cfg(test))",
    ),
    (
        "rustnative-linux/src/gtk/services_integration.rs",
        "write_mime_type_future",
        false,
        "a test-only content provider (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/embed.rs",
        "hears",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/embed.rs",
        "collect",
        false,
        "a test-only enumeration procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/embed.rs",
        "told",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/focus_back_integration.rs",
        "ends_a_message_first",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/focus_back_integration.rs",
        "counts_activations",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/test_support.rs",
        "tell_fault",
        true,
        "a test-only exception handler (cfg(test)): it may run in the middle of the allocator, and \
         only writes what it finds",
    ),
    (
        "rustnative-windows/src/native/modal_integration.rs",
        "opens_and_closes",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/modal_integration.rs",
        "passes_it_on",
        false,
        "a test-only window procedure (cfg(test))",
    ),
    (
        "rustnative-windows/src/native/test_sight.rs",
        "first",
        false,
        "a test-only enumeration procedure (cfg(test))",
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
    (
        "rustnative-linux/src/services/http.rs",
        "connect_timeout",
        false,
        "the standard library's socket in a test, which takes no callback (cfg(test))",
    ),
    (
        "rustnative-windows/src/ffi.rs",
        "PreInitialize",
        false,
        "a test-only listener for COM's entries and exits (cfg(test))",
    ),
    (
        "rustnative-windows/src/ffi.rs",
        "PostInitialize",
        false,
        "a test-only listener for COM's entries and exits (cfg(test))",
    ),
    (
        "rustnative-windows/src/ffi.rs",
        "PreUninitialize",
        false,
        "a test-only listener for COM's entries and exits (cfg(test))",
    ),
    (
        "rustnative-windows/src/ffi.rs",
        "PostUninitialize",
        false,
        "a test-only listener for COM's entries and exits (cfg(test))",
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
            && let Some(open) = code[start..].find('{').map(|n| start + n)
        {
            impl_end = matching(code.as_bytes(), open).unwrap_or(open);
        }
        offset += line.len();
    }
    found.extend(registrations(file, &code));
    found
}

/// The module that alone hands the toolkit closures.
const REGISTRATION_MODULE: &str = "rustnative-linux/src/gtk/callbacks.rs";

/// How a call hands GLib a closure it calls back later, through a
/// trampoline that does not catch:
/// - any call through a toolkit path (`glib::…`, `gio::…`, `gtk::…`,
///   `gdk::…`, `soup::…`, not `crate::…`), or through a type the file
///   imports from a toolkit crate (`use gtk::CustomFilter;` then
///   `CustomFilter::new(..)`);
/// - any call, method or not, whose name says it takes one: a signal's
///   `connect_…`, the main loop's `idle_add…`, `timeout_add…`, `invoke…`,
///   `…_source_new` (`unix_signal_source_new`, `timeout_source_new`)
///   and `add_tick_callback`, a bus name's `bus_own_name`/`bus_watch_name`,
///   a D-Bus object's `method_call`, a class's `install_action`, a
///   binding's `transform_to`/`transform_from`, a `…_func` setter
///   (`set_draw_func`, `set_sort_func`, `set_filter_func`), a `…_notify`
///   registration (`add_…_notify`, as `add_weak_ref_notify`), an `…_async` call's ready
///   callback, and the one-argument getter and setter of a D-Bus object
///   (`property(f)`, `set_property(f)`; a builder's `property(name,
///   value)` takes two).
const TOOLKIT_CRATES: [&str; 6] = ["glib", "gio", "gtk", "gdk", "gdk_pixbuf", "soup"];
const REGISTRATION_PREFIXES: [&str; 3] = ["connect_", "idle_add", "timeout_add"];
const REGISTRATION_SUFFIXES: [&str; 3] = ["_async", "_func", "_source_new"];
const REGISTRATION_NAMES: [&str; 14] = [
    "add_filter",
    "invoke",
    "invoke_local",
    "invoke_with_priority",
    "invoke_local_with_priority",
    "add_tick_callback",
    "method_call",
    "install_action",
    "transform_to",
    "transform_from",
    "bus_own_name",
    "bus_watch_name",
    "subscribe_to_signal",
    "call_with_unix_fd_list",
];
///
/// Known residual: the name list is open-world. A callback-taking builder
/// method it does not list (`gio::ActionEntry::builder(..).activate(|..|
/// ..)`) is not seen unless it is reached through a toolkit path or an
/// imported toolkit type with a closure; a new kind of registration needs
/// its name added here.
const _RESIDUAL: () = ();

/// GLib's timeouts and Unix signals, called through a toolkit path: the
/// binding's signature makes their first argument a `Duration`, a number of
/// seconds or a signal's number, so a variable there holds no callable.
fn takes_a_number_first(path: &str, name: &str) -> bool {
    path.starts_with("glib::")
        && (name.starts_with("timeout_add")
            || matches!(name, "timeout_source_new" | "unix_signal_source_new"))
}

/// One-argument D-Bus object handlers (two arguments: a builder's).
const ONE_ARGUMENT_NAMES: [&str; 2] = ["property", "set_property"];
/// The only callees a registration's callable arguments may be, exactly.
const CALLBACK_MACROS: [&str; 8] = [
    "callback!",
    "callbacks::callback!",
    "super::callbacks::callback!",
    "crate::gtk::callbacks::callback!",
    "dbus_method!",
    "callbacks::dbus_method!",
    "super::callbacks::dbus_method!",
    "crate::gtk::callbacks::dbus_method!",
];

/// The names `code` (blanked) imports from a toolkit crate: `use
/// gtk::CustomFilter;`, `use glib::{clone, Variant as V};`.
fn toolkit_imports(code: &str) -> Vec<String> {
    let mut names = Vec::new();
    for statement in code.split(';') {
        let statement = statement.trim();
        let Some(path) = statement.strip_prefix("use ").or_else(|| {
            statement.strip_prefix("pub(crate) use ").or_else(|| statement.strip_prefix("pub use "))
        }) else {
            continue;
        };
        let path = path.trim();
        if !TOOLKIT_CRATES.iter().any(|toolkit| path.starts_with(&format!("{toolkit}::"))) {
            continue;
        }
        for item in path.split(['{', '}', ',']) {
            let item = item.trim();
            let name = item.rsplit_once(" as ").map_or(item, |(_, alias)| alias.trim());
            let name = name.rsplit("::").next().unwrap_or(name).trim();
            if !name.is_empty() && name != "*" && name != "self" {
                names.push(name.to_owned());
            }
        }
    }
    names
}

/// Whether a call to `name` through `path` registers a callback: by name
/// always (so `use glib::idle_add_local_once` cannot hide one), through a
/// toolkit path when it is handed a closure.
fn registers(path: &str, name: &str, imports: &[String]) -> (bool, bool) {
    let toolkit = TOOLKIT_CRATES.iter().any(|toolkit| path.starts_with(&format!("{toolkit}::")))
        || path.split_once("::").is_some_and(|(first, _)| imports.iter().any(|name| name == first));
    let named = REGISTRATION_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || REGISTRATION_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || (name.starts_with("add_") && name.ends_with("_notify"))
        || REGISTRATION_NAMES.contains(&name);
    (named, toolkit)
}

/// The top-level arguments of a call (blanked), trimmed. A closure with
/// several parameters is split at their commas: its first piece still
/// starts with `|`, which is all [`registrations`] reads.
fn arguments_of(arguments: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, byte) in arguments.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                found.push(arguments[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    found.push(arguments[start..].trim());
    found
}

/// Whether `argument` is a call to one of [`CALLBACK_MACROS`], by its
/// exact name.
fn is_made_here(argument: &str) -> bool {
    argument.split_once('(').is_some_and(|(callee, _)| CALLBACK_MACROS.contains(&callee.trim_end()))
}

/// Whether `argument` is a closure literal.
fn is_closure(argument: &str) -> bool {
    argument.starts_with('|') || argument.starts_with("move |") || argument.starts_with("move||")
}

/// Whether `argument` (blanked) is plain data a registration may take
/// beside its callback: a literal, a borrow, a call, or a constant or enum
/// variant (a path whose last segment is capitalised). A bare variable or a
/// function item is not: it may hold or be a callable the scan cannot see.
fn is_data(argument: &str) -> bool {
    let first = argument.chars().next().unwrap_or(' ');
    let path_like = argument.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':'));
    let last = argument.rsplit("::").next().unwrap_or(argument);
    let is_macro =
        argument.split_once('(').is_some_and(|(callee, _)| callee.trim_end().ends_with('!'));
    argument.is_empty()
        || matches!(first, '"' | '\'' | '&' | '-' | '0'..='9')
        || matches!(argument, "true" | "false")
        || (argument.contains('(') && !is_closure(argument) && !is_macro)
        || (path_like && last.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// Whether a callback-module macro call honours its contract: its window is
/// `None`, `Some(ident)` or a `window_of` lookup, and its fallback is a
/// trivial closure (one expression, no block) or a function path, since
/// both run outside the guard.
fn honours_contract(argument: &str) -> bool {
    let Some((callee, rest)) = argument.split_once('(') else { return false };
    if callee.trim_end().ends_with("dbus_method!") {
        return true;
    }
    let inner = rest.strip_suffix(')').unwrap_or(rest);
    let inner = inner.trim_start().strip_prefix("@unbound").unwrap_or(inner);
    let parts = arguments_of(inner);
    let (Some(window), Some(fallback)) = (parts.get(1), parts.get(2)) else { return false };
    let ident = |text: &str| {
        !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let window_ok = *window == "None"
        || window.strip_prefix("Some(").and_then(|rest| rest.strip_suffix(')')).is_some_and(ident)
        || window.contains("window_of(");
    let fallback_ok = fallback.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':'))
        || (fallback.starts_with("||") && !fallback.contains('{') && !fallback.contains(';'));
    window_ok && fallback_ok
}

/// Every toolkit registration in `code` (blanked), as a callback that is
/// guarded when its callable arguments are all [`CALLBACK_MACROS`] calls
/// and there is at least one.
fn registrations(file: &str, code: &str) -> Vec<Callback> {
    if file == REGISTRATION_MODULE {
        return Vec::new();
    }
    let imports = toolkit_imports(code);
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
        let (named, toolkit) = registers(&before[path_start..open], name, &imports);
        let one_argument =
            ONE_ARGUMENT_NAMES.contains(&name) && before[..name_start].ends_with('.');
        if !named && !toolkit && !one_argument {
            continue;
        }
        let Some(close) = matching(code.as_bytes(), open) else { continue };
        let arguments = arguments_of(&code[open + 1..close]);
        // The handler form: its one argument is a closure (whose own commas
        // split it here) or a macro call; a builder's first is a name.
        let first = arguments.first().copied().unwrap_or_default();
        let handler = is_closure(first)
            || is_made_here(first)
            || (arguments.len() == 1 && !first.is_empty() && !first.starts_with(' '));
        if one_argument && !named && !handler {
            continue;
        }
        let named = named || one_argument;
        let made_here = arguments.iter().any(|argument| is_made_here(argument));
        // On a registration by name, anything that is not plain data may be
        // a callable; on a toolkit path, a closure or a foreign macro (a
        // `glib::clone!`, a `closure_local!`) is one.
        let number_first = takes_a_number_first(&before[path_start..open], name);
        let callable = arguments.iter().enumerate().any(|(index, argument)| {
            !(is_made_here(argument) || (index == 0 && number_first))
                && if named {
                    !is_data(argument)
                } else {
                    is_closure(argument)
                        || argument
                            .split_once('(')
                            .is_some_and(|(callee, _)| callee.trim_end().ends_with('!'))
                }
        });
        // A toolkit call with nothing callable hands nothing back; a
        // registration by name always hands something.
        if !made_here && !callable && !named {
            continue;
        }
        found.push(Callback {
            file: file.to_owned(),
            name: name.to_owned(),
            line: line_of(code, open),
            body: code[open + 1..close].to_owned(),
            // Every argument that is not plain data made here, at least
            // one, and each keeping the macro's contract.
            guarded: made_here
                && !callable
                && arguments
                    .iter()
                    .filter(|argument| is_made_here(argument))
                    .all(|argument| honours_contract(argument)),
        });
    }
    found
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

/// Every C entry point the interop generator writes is one `runtime::guard`
/// call. Checked on the generated code for the kitchen-sink description
/// (every type, both thread affinities, events), not on the generator's
/// template text, which a placeholder can hide from a text match.
#[test]
fn every_generated_interop_shim_enters_through_the_guard() {
    let path = workspace().join("crates/rustnative-interop/tests/kitchen_sink.ril");
    let source = std::fs::read_to_string(path).expect("the kitchen-sink description");
    let idl = rustnative_interop::parse_idl(&source).expect("it parses");
    let shims = rustnative_interop::generate::rust(&idl);
    let prefix = format!("rn_{}_", idl.library);
    let mut entries = 0;
    let mut offenders = Vec::new();
    for export in shims.split("extern \"C\" fn ").skip(1) {
        let name: String =
            export.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if !name.starts_with(&prefix) {
            continue; // a callback type, not an entry point
        }
        entries += 1;
        let body = export.split_once("{\n").map_or("", |(_, body)| body).trim_start();
        // `last_error` only reads a thread-local (`try_with`) and
        // `string_free` only drops a `CString`: neither can panic.
        let infallible =
            name == format!("{prefix}last_error") || name == format!("{prefix}string_free");
        if !infallible && !body.starts_with("::rustnative_interop::runtime::guard(") {
            offenders.push(name);
        }
    }
    assert!(entries > 20, "the kitchen sink's entry points were found: {entries}");
    assert!(offenders.is_empty(), "generated entry points not under the guard: {offenders:?}");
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
        "widget.connect_clicked(callbacks::callback!(\"c\", None, || (), move |_| post(Work::Click)));\n",
        "widget.connect_changed(move |entry| post(entry.text()));\n",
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
    // Every way to hand the toolkit a callback other than the module's
    // macros fails (U07 re-review 3, finding 4).
    let unguarded = concat!(
        "let on_done = move |r| done(r);\nstream.read_bytes_async(n, prio, None, on_done);\n",
        "widget.connect_clicked(Self::clicked);\n",
        "widget.connect_clicked(glib::clone!(#[weak] w, move |_| w.hide()));\n",
        "widget.connect_closure(\"x\", false, glib::closure_local!(move |_: W| ()));\n",
        "fn later(f: impl FnOnce() + 'static) { glib::idle_add_local_once(f); }\n",
        "use glib::idle_add_local_once;\nidle_add_local_once(|| run());\n",
        "gtk::enumerate_printers(|printer| found(printer), true);\n",
        "context.invoke(move || post(Work::Pump(id)));\n",
    );
    let found = callbacks("x.rs", unguarded);
    let names: Vec<(&str, bool)> =
        found.iter().map(|callback| (callback.name.as_str(), callback.guarded)).collect();
    assert_eq!(
        names,
        [
            ("read_bytes_async", false),
            ("connect_clicked", false),
            ("connect_clicked", false),
            ("connect_closure", false),
            ("idle_add_local_once", false),
            ("idle_add_local_once", false),
            ("enumerate_printers", false),
            ("invoke", false),
        ]
    );
    // Re-review 4, finding 2: one guarded argument does not excuse an
    // unguarded one, a macro is matched by its exact name, the names it
    // must know, and a type imported from a toolkit crate.
    let more = concat!(
        "gio::bus_own_name(t, n, f, callback!(\"a\", None, || (), move |_, _| ()), |_, _| raw(), |_, _| raw());\n",
        "widget.connect_clicked(raw_callback!(\"a\", None, || (), move |_| ()));\n",
        "area.set_draw_func(|_, _, _, _| draw());\n",
        "list.set_sort_func(|a, b| order(a, b));\n",
        "list.set_filter_func(|row| keep(row));\n",
        "binding.transform_to(|_, value| Some(value));\n",
        "binding.transform_from(|_, value| Some(value));\n",
        "object.add_weak_ref_notify(move || gone());\n",
        "klass.install_action(\"a\", None, |_, _, _| act());\n",
        "connection.add_filter(|_, message, _| Some(message.clone()));\n",
        "unix_signal_source_new(15, None, PRIORITY, move || heard());\n",
        "builder.set_property(move |_, _, _, _, _, _| true);\n",
        "use gtk::CustomFilter;\nlet filter = CustomFilter::new(|object| keep(object));\n",
        "object.set_property(\"name\", value);\nbuilder.property(\"name\", value);\n",
    );
    let found = callbacks("x.rs", more);
    let names: Vec<(&str, bool)> =
        found.iter().map(|callback| (callback.name.as_str(), callback.guarded)).collect();
    assert_eq!(
        names,
        [
            ("bus_own_name", false),
            ("connect_clicked", false),
            ("set_draw_func", false),
            ("set_sort_func", false),
            ("set_filter_func", false),
            ("transform_to", false),
            ("transform_from", false),
            ("add_weak_ref_notify", false),
            ("install_action", false),
            ("add_filter", false),
            ("unix_signal_source_new", false),
            ("set_property", false),
            ("new", false),
        ]
    );
    // Re-review 5: a variable or a function item beside the callback, a
    // foreign macro on a toolkit path, and the macro's window and fallback
    // contract.
    let contract = concat!(
        "context.invoke_with_priority(priority, on_ready);\n",
        "widget.connect_clicked(Self::clicked);\n",
        "gtk::CustomFilter::new(glib::clone!(#[weak] w, move |o| w.keep(o)));\n",
        "widget.connect_clicked(callback!(\"a\", Some(lookup()), || (), move |_| ()));\n",
        "widget.connect_clicked(callback!(\"a\", None, || { risky(); () }, move |_| ()));\n",
        "widget.connect_clicked(callback!(\"a\", Some(window), || (), move |_| ()));\n",
        "stream.read_bytes_async(64, glib::Priority::DEFAULT, None, callback!(\"r\", None, || (), move |r| done(r)));\n",
        "klass.install_action(\"a\", None, callback!(@unbound \"a\", crate::gtk::registry::window_of(c), || (), move |c, _, _| act(c)));\n",
        "glib::timeout_add_local_once(delay, callback!(\"t\", None, || (), move || rang()));\n",
        "glib::timeout_add_local_once(delay, rang);\n",
        "glib::unix_signal_source_new(signal, name, callback!(\"s\", None, || (), move || heard()));\n",
        "elsewhere::timeout_add_local_once(delay, callback!(\"t\", None, || (), move || rang()));\n",
    );
    let found = callbacks("x.rs", contract);
    let names: Vec<(&str, bool)> =
        found.iter().map(|callback| (callback.name.as_str(), callback.guarded)).collect();
    assert_eq!(
        names,
        [
            ("invoke_with_priority", false),
            ("connect_clicked", false),
            ("new", false),
            ("connect_clicked", false),
            ("connect_clicked", false),
            ("connect_clicked", true),
            ("read_bytes_async", true),
            ("install_action", true),
            ("timeout_add_local_once", true),
            ("timeout_add_local_once", false),
            ("unix_signal_source_new", false),
            ("timeout_add_local_once", false),
        ]
    );
    // The module itself may hand them anything.
    assert!(callbacks(REGISTRATION_MODULE, "glib::idle_add_local_once(f);\n").is_empty());
    let bound = "let taken = super::guard(\"k\", || { x() });\n if taken { 1 } else { 0 }";
    assert!(is_one_call(bound, &ENTRIES));
    assert!(is_one_call("$crate::__private::guard(\"JNI_OnLoad\", || 0)", &ENTRIES));
    assert!(!is_one_call("let guard = lock();", &ENTRIES));
    assert!(!is_one_call("guard(\"a\", || ()); risky()", &ENTRIES));
}

/// Every `rn_` function the framework's own sources (`crates/*/src`)
/// export or import under that name: an `extern` function or one marked
/// `no_mangle` (the wasm exports `rn_alloc`, `rn_dispatch`), and every
/// function of an `extern` block (the wasm imports `rn_now`, `rn_kv_get`).
/// Each is `(file:line, name)`.
fn framework_rn_symbols() -> Vec<(String, String)> {
    let root = workspace();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).into_iter().flatten().filter_map(Result::ok)
    {
        rust_files(&entry.path().join("src"), &mut files);
    }
    let mut found = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let code = blank(&text);
        let file = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
        // The bodies of `extern` blocks (`unsafe extern "C" { … }`).
        let mut blocks = Vec::new();
        let mut from = 0;
        while let Some(at) = code[from..].find("extern").map(|n| from + n) {
            from = at + "extern".len();
            let bounded = (at == 0 || !ident(code.as_bytes()[at - 1]))
                && !code.as_bytes().get(from).copied().is_some_and(ident);
            let mut rest = code[from..].trim_start();
            if let Some((_, after)) = rest.strip_prefix('"').and_then(|abi| abi.split_once('"')) {
                rest = after.trim_start();
            }
            if bounded && rest.starts_with('{') {
                let open = code.len() - rest.len();
                blocks.extend(matching(code.as_bytes(), open).map(|close| (open, close)));
            }
        }
        let mut offset = 0;
        let mut no_mangle = false;
        for (index, line) in code.split_inclusive('\n').enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("#[") {
                no_mangle |= trimmed.contains("no_mangle");
            } else if !trimmed.is_empty() {
                let words: Vec<&str> = trimmed.split_whitespace().collect();
                let external = words
                    .iter()
                    .position(|word| *word == "fn")
                    .is_some_and(|at| words[..at].contains(&"extern"));
                let imported = blocks.iter().any(|&(open, close)| open < offset && offset < close);
                if let Some(name) = declared(trimmed).filter(|name| name.starts_with("rn_"))
                    && (external || imported || no_mangle)
                {
                    found.push((format!("{file}:{}", index + 1), name));
                }
                no_mangle = false;
            }
            offset += line.len();
        }
    }
    found
}

/// The framework's own `rn_` symbols stay apart from every interop
/// library's (U39): an interop export is `rn_<library>_last_error` or
/// `rn_<library>_<Service>_<method>`, four or more `_`-separated parts, so
/// a framework export or import of that shape (`rn_kv_get_all` is library
/// `kv`, service `get`, method `all`) could equal one. Read from the
/// sources, so a new export is checked without being listed here.
#[test]
fn framework_rn_symbols_never_take_the_interop_shape() {
    let symbols = framework_rn_symbols();
    for known in ["rn_alloc", "rn_dispatch", "rn_complete", "rn_now", "rn_kv_get", "rn_http_send"] {
        assert!(
            symbols.iter().any(|(_, name)| name == known),
            "the scan no longer finds `{known}`: {symbols:?}"
        );
    }
    let offenders: Vec<_> =
        symbols.iter().filter(|(_, name)| name.split('_').count() >= 4).collect();
    assert_eq!(
        offenders,
        Vec::<&(String, String)>::new(),
        "a framework symbol of the shape rn_<library>_<service>_<rest> can equal a generated \
         interop export; give it at most three `_`-separated parts"
    );
}
