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
//! - The ABI gains `<library>_<Service>_off_<event>` and the status
//!   `POISONED` (6); the C header's own parameter names start with `rn_`.
//! - Events run after the call that raised them returns (a handler may
//!   call back into the instance), and `free` may be called from any
//!   thread; `[thread = any]` calls wait rather than return `BUSY`.
//! - C#'s `On<Event>` returns an `IDisposable` that removes the handler,
//!   and each class has a finalizer.
//! - The parser refuses names a target language cannot compile, and the
//!   `rn_` prefix: rename such a name in the `.ril` file.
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
