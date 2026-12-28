//! Library-only mode (`PLAN.md` Milestone 40): a Rust Native library —
//! its model, state, and services, with no UI — compiled into an existing
//! application in another language, through one interface description.
//!
//! - [`idl`]: the `.ril` description, with ownership and threading
//!   annotated;
//! - [`generate`]: the C header, the C# bindings, and the Rust
//!   implementation shims generated from it (`rustnative bindgen`, or a
//!   build script calling [`generate_rust`]);
//! - [`runtime`]: what the generated shims call — the handle table, panic
//!   containment, the thread check, and string ownership.
//!
//! The implementing crate is a `cdylib`:
//!
//! ```text
//! // build.rs
//! fn main() { rustnative_interop::generate_rust("counter.ril"); }
//!
//! // src/lib.rs
//! include!(concat!(env!("OUT_DIR"), "/counter.rs"));
//! struct MyCounter { count: u32 }
//! impl Counter for MyCounter { /* … */ }
//! export_counter!(MyCounter);
//! ```
//!
//! # Migration (layer solidity, U39)
//!
//! - The ABI gains `rn_<library>_<Service>_off_<event>` (spelled without
//!   `rn_` until fix round 2) and the status `RN_<LIBRARY>_POISONED` (6);
//!   the C header's own parameter names start with `rn_`.
//! - Events run after the call that raised them returns (a handler may
//!   call back into the instance), and `free` may be called from any
//!   thread; `[thread = any]` calls wait rather than return `BUSY`.
//! - C#'s `On<Event>` returns an `IDisposable` that removes the handler,
//!   and each class has a finalizer.
//! - The parser refuses names a target language cannot compile, and the
//!   `rn_` prefix: rename such a name in the `.ril` file.
//!
//! # Migration (U39 fix round 1)
//!
//! - Parameters are spelled `rn_arg_<name>` in the C header and the Rust
//!   trait (implementations may name theirs as they like), `@<name>` in C#;
//!   an `&mut self` method's events parameter is `rn_events`; the
//!   instances static is `RN_<LIBRARY>_<SERVICE>_INSTANCES`; the C#
//!   binding names every type by its `global::` path and has no `using`.
//!   Names a binding used to break on (`Ok`, `None`, `LIB_OK`,
//!   `INT32_MAX`, a service `u8` or `Send`, a parameter `IntPtr`) now
//!   compile; only C#'s own `Native`, `Subscription`, and
//!   `InteropException` stay refused as service names.
//! - Documentation holding a control character, U+2028, U+2029, or a
//!   bidi control is refused: remove the character from the `.ril` file.
//! - The status `TIMED_OUT` (7): a `[thread = any]` call or a `free` that
//!   waited longer than [`runtime::WAIT_LIMIT`] for other threads' calls.
//!   Waiting calls take the instance in the order they arrived.
//! - An event removed, or whose instance is freed, by an earlier handler of
//!   the same call is not delivered.
//! - `runtime::OwnerTable` moves between threads only when its values may
//!   (it stays `Sync`, for its `static`); `free` from another thread during
//!   a call on the owner thread releases the instance instead of `BUSY`.
//!
//! # Migration (U39 fix round 2)
//!
//! Breaking: every exported symbol and header name changes.
//!
//! - Every C name starts with the generated code's own prefix: functions,
//!   handle types and callback types `rn_<library>_…`
//!   (`rn_counter_Counter_new`, `rn_counter_Counter`,
//!   `rn_counter_Counter_changed_fn`, `rn_counter_last_error`,
//!   `rn_counter_string_free`); macros `RN_<LIBRARY>_…` (`RN_COUNTER_OK` …
//!   `RN_COUNTER_TIMED_OUT`, the include guard `RN_COUNTER_H`). A library
//!   and service name can no longer spell a platform name (`INT32_MAX`,
//!   `STATUS_INVALID_HANDLE`, `ERROR_BUSY`, `int8_t`).
//! - A library name is lower-case ASCII letters and digits, starting with a
//!   letter (`counter`, `int32`): it ends at the first `_` of every symbol,
//!   so two libraries in one process never export the same name, and no
//!   two share macros, a C# namespace, or a file name. Rename a library
//!   such as `My_Lib` to `mylib` in its `.ril` file. A Windows device name
//!   (`con`, `prn`, `aux`, `nul`, `com1`…`com9`, `lpt1`…`lpt9`) is refused
//!   too: Windows cannot create or load a DLL of that name.
//! - Regenerate the header and C# bindings. The generated C# calls the new
//!   names itself; a host that declares the C functions by hand (a C
//!   program, a C# `DllImport`, a `dlsym`/`GetProcAddress` lookup) renames
//!   each `<library>_…` to `rn_<library>_…` and each `<LIBRARY>_…` macro to
//!   `RN_<LIBRARY>_…`.
//!
//! # Migration (layer solidity, U51)
//!
//! - In a library that also turns on `rustnative_core`'s crash capture, a
//!   panic answered as `PANICKED` is reported as contained, without a dump and
//!   at most once per interval, where it was reported as a crash.
//! - `off_<event>` and `free` return only when the callback runs on no other
//!   thread any more, without a limit: what it uses may be freed then, which
//!   was not so. A host that holds a lock the callback takes, or whose
//!   callback waits for the thread that removes it, now waits for ever; a
//!   development build names the event after 5 seconds. From inside the
//!   callback itself both return at once, as before. Generate the bindings
//!   again: [`runtime`]'s part of them changed.
//!
//! # Migration (2026-12, typed errors)
//!
//! - What [`runtime`] answers for a call that failed is a
//!   [`runtime::CallError`] with a `code` and a `message`, no longer a pair.
//!   [`runtime::fail`] makes one, as before, and generated code is the same.
#![deny(missing_docs)]

pub mod generate;
pub mod idl;
pub mod runtime;

pub use idl::{Idl, IdlError, parse_idl};

/// Build-script support: reads the `.ril` file at `path` (relative to the
/// crate), and writes `OUT_DIR/<library>.rs` for `include!`.
///
/// # Panics
///
/// When the description does not parse — a mistake in the project, which
/// must stop the build — with its file, line, and column.
pub fn generate_rust(path: &str) {
    if let Err(error) = try_generate_rust(path) {
        panic!("{error}");
    }
}

fn try_generate_rust(path: &str) -> Result<(), String> {
    let root = build_directory("CARGO_MANIFEST_DIR")?;
    let out = build_directory("OUT_DIR")?;
    let file = root.join(path);
    println!("cargo:rerun-if-changed={}", file.display());
    let source = std::fs::read_to_string(&file)
        .map_err(|cause| format!("reading {}: {cause}", file.display()))?;
    let idl = parse_idl(&source).map_err(|error| format!("{}:{error}", file.display()))?;
    let target = out.join(format!("{}.rs", idl.library));
    std::fs::write(&target, generate::rust(&idl))
        .map_err(|cause| format!("writing {}: {cause}", target.display()))
}

/// A directory Cargo gives a build script. Unset is a mistake, never the
/// current directory, which would read and write the wrong files (L2-RP2).
fn build_directory(name: &str) -> Result<std::path::PathBuf, String> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .ok_or_else(|| format!("{name} is not set: generate_rust runs from a build script"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_missing_build_directory_stops_the_build() {
        // L2-RP2: this was the empty path, so the `.ril` file was read from,
        // and the output written to, the current directory.
        let error = super::build_directory("RUSTNATIVE_INTEROP_TEST_NEVER_SET").unwrap_err();
        assert!(error.contains("RUSTNATIVE_INTEROP_TEST_NEVER_SET is not set"), "{error}");
    }
}
