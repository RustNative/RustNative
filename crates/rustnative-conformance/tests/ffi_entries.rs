//! Every host callback runs its body through the guarded entry (L6-F12,
//! L6-F13, L6-F24; `docs/superpowers/plans/2026-10-15-layer-solidity.md`
//! Task 6.1).
//!
//! A panic that unwinds out of an `extern "C"` or `extern "system"`
//! function aborts the process, whatever the application's panic policy
//! says, so the first statement of every such function in a backend's
//! sources — and of every COM method a `#[implement]` object answers —
//! is a call to the backend's guarded entry: `guarded` (or `guarded_com`)
//! on Windows, which routes into `rustnative_core::panic::guarded`; `guard`
//! for JNI natives
//! and the interop runtime. A function that must not be wrapped is on
//! [`ALLOWED`] with the reason; a signal handler there must also contain no
//! call that can panic, since it cannot allocate to catch one.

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
        "rustnative-tui/src/term/windows.rs",
        "on_control",
        true,
        "the console control handler, run on a thread Windows starts while the process may be \
         ending: it only sets atomics, signals an event and restores the console",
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

/// A host callback found in a source file.
struct Callback {
    file: String,
    name: String,
    line: usize,
    first_statement: String,
    body: String,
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

/// The name of the function `line` declares, if it does.
fn declared(line: &str) -> Option<String> {
    let after = line.split_once("fn ")?.1;
    let name: String =
        after.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    (!name.is_empty()).then_some(name)
}

/// Whether `line` declares a host callback: an `extern "C"` or
/// `extern "system"` function with a body (not a function-pointer type).
fn is_extern_callback(line: &str) -> bool {
    let code = line.trim_start();
    !code.starts_with("//")
        && (code.contains("extern \"C\" fn ") || code.contains("extern \"system\" fn "))
}

/// How many more `open` than `close` characters `line` has.
fn balance(line: &str, open: char, close: char) -> isize {
    let count = |c: char| isize::try_from(line.matches(c).count()).unwrap_or(isize::MAX);
    count(open) - count(close)
}

/// The callback declared at `lines[start]`: its first statement and body.
fn callback(file: &str, lines: &[&str], start: usize) -> Option<Callback> {
    let name = declared(lines[start])?;
    // The body opens at the first line ending in `{` once the signature's
    // parentheses are closed.
    let mut depth = 0_isize;
    let mut open = None;
    for (index, line) in lines.iter().enumerate().skip(start) {
        depth += balance(line, '(', ')');
        if depth <= 0 && line.trim_end().ends_with('{') {
            open = Some(index);
            break;
        }
        if line.trim_end().ends_with(';') && depth <= 0 {
            return None;
        }
    }
    let open = open?;
    let mut braces = 0_isize;
    let mut body = String::new();
    for line in &lines[open..] {
        braces += balance(line, '{', '}');
        body.push_str(line);
        body.push('\n');
        if braces <= 0 {
            break;
        }
    }
    let first_statement = lines[open + 1..]
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with("#["))
        .unwrap_or_default()
        .to_owned();
    Some(Callback { file: file.to_owned(), name, line: start + 1, first_statement, body })
}

/// Every host callback in `text`: the extern functions, and the methods of
/// every `impl …_Impl for …` block (the COM vtable methods `#[implement]`
/// generates extern shims for).
fn callbacks(file: &str, text: &str) -> Vec<Callback> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let code = line.trim_start();
        if is_extern_callback(line) {
            found.extend(callback(file, &lines, index));
        } else if code.starts_with("impl ") && code.contains("_Impl for ") {
            // Each method of the block.
            let mut braces = 0_isize;
            let mut cursor = index;
            loop {
                let inner = lines[cursor];
                if cursor > index && inner.trim_start().starts_with("fn ") && braces == 1 {
                    found.extend(callback(file, &lines, cursor));
                }
                braces += balance(inner, '{', '}');
                cursor += 1;
                if (braces <= 0 && cursor > index + 1) || cursor >= lines.len() {
                    break;
                }
            }
        }
        index += 1;
    }
    found
}

/// Whether `statement` calls one of [`ENTRIES`] (possibly through a path,
/// possibly binding its result).
fn calls_an_entry(statement: &str) -> bool {
    let statement = statement
        .strip_prefix("let ")
        .map_or(statement, |rest| rest.split_once(" = ").map_or(rest, |(_, value)| value));
    let Some((callee, _)) = statement.split_once('(') else { return false };
    let path_like =
        callee.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '$'));
    path_like
        && ENTRIES.iter().any(|entry| callee == *entry || callee.ends_with(&format!("::{entry}")))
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
            None if !calls_an_entry(&callback.first_statement) => offenders.push(format!(
                "{}:{} `{}` starts with `{}`",
                callback.file, callback.line, callback.name, callback.first_statement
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
    let source = "unsafe extern \"system\" fn proc(\n    hwnd: HWND,\n) -> LRESULT {\n    // why\n    guarded(\"proc\", hwnd, || 0, || 1)\n}\n\nimpl IFoo_Impl for Foo_Impl {\n    fn Bar(&self) -> Result<()> {\n        perform()\n    }\n}\nlet pointer: unsafe extern \"system\" fn(u32);\n";
    let found = callbacks("x.rs", source);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].name, "proc");
    assert!(calls_an_entry(&found[0].first_statement));
    assert_eq!(found[1].name, "Bar");
    assert!(!calls_an_entry(&found[1].first_statement));
    assert!(calls_an_entry("let taken = super::guard(\"nativeKey\", || {"));
    assert!(calls_an_entry("$crate::__private::guard(\"JNI_OnLoad\", || {"));
    assert!(!calls_an_entry("let guard = lock();"));
}
