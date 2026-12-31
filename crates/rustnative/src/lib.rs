//! `rustnative`, the Rust Native command.
//!
//! ```text
//! rustnative new <name> --syntax builder|markup [--path DIR] [--framework-path DIR]
//! rustnative build <platform> [--release]
//! rustnative run   <platform> [--release]
//! rustnative check [platform]
//! rustnative test  [-- cargo test arguments]
//! rustnative package <platform> [--format zip|msix|all]
//!     [--sign CERT [--password-env VAR] [--timestamp URL]]
//! rustnative doctor [--json]
//! rustnative expand <file>
//! rustnative fmt [files...] [--check]
//! rustnative lsp [--server rust-analyzer]
//! ```
//!
//! `rustnative` **orchestrates** the toolchains rather than replacing them: a build
//! is Cargo's build, with Cargo's own output, and the Windows SDK tools are
//! found where they are installed rather than bundled. Platforms whose
//! backend the roadmap has not reached are recognized and refused by name,
//! with the milestone that will bring them — never quietly built for
//! Windows instead.
//!
//! A project is a folder with a `rustnative.toml` (see [`config`]), which holds
//! the identity the application's saved state, single-instance mutex, and
//! package are keyed by.
//!
//! This is a library so that `fuzz/` can link the readers it feeds. It is no
//! interface to build on: what is public here is public for them.

#![deny(missing_docs)]

mod bench;
mod cli;
mod compliance;
#[doc(hidden)]
pub mod config;
mod crash;
mod db;
mod deploy;
mod describe;
mod dev;
mod diagnostics;
mod doctor;
mod emulate;
mod error;
mod files;
mod generate;
mod i18n;
mod inspect;
mod kits;
mod literals;
#[doc(hidden)]
pub mod lsp;
mod lsp_assist;
mod markup;
mod markup_edit;
mod net;
mod options;
mod output;
mod package;
mod packages;
mod pgo;
mod platform;
mod project;
mod rust_source;
mod soak;
mod tokens;
mod toolchain;
mod upgrade;
mod watch;
mod web;

use std::process::ExitCode;

/// Runs the command that the process was started as.
#[doc(hidden)]
#[must_use = "the process ends with this code"]
pub fn main() -> ExitCode {
    let run = || match cli::Cli::read().and_then(cli::Cli::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(error.exit_code())
        }
    };
    // Markup's nesting bound (`rustnative_markup::MAX_DEPTH`) is measured
    // to fit a 2 MiB stack in a debug build, and `fmt`, `expand` and the
    // language server parse markup and pretty-print its expansion; a
    // Windows main thread has 1 MiB. So the command runs on a thread with
    // room to spare (U32 fix round 1, M3), or here if none can be started.
    let spawned = std::thread::Builder::new()
        .name("rustnative".to_owned())
        .stack_size(COMMAND_STACK)
        .spawn(run);
    match spawned {
        Ok(command) => command.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(_) => run(),
    }
}

/// The stack the command runs on (see `main`).
const COMMAND_STACK: usize = 16 << 20;
