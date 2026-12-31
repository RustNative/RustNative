//! What the binding tests share: a description's snapshots, and the strict
//! compiles of its generated C header and C# bindings. (The generated Rust
//! is compiled by including its snapshot in the test itself.)

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Held while the snapshots are blessed or copied: tests in one binary run
/// at once, and Windows refuses to write a file another test has open.
static SNAPSHOT_FILES: Mutex<()> = Mutex::new(());

/// The committed snapshots.
pub fn snapshots() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("snapshots")
}

/// The description `tests/<stem>.ril`.
pub fn description(stem: &str) -> rustnative_interop::Idl {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(format!("{stem}.ril"));
    rustnative_interop::parse_idl(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// L5d.6: the ABI is snapshotted, so a change to it is a reviewed diff.
/// `RUSTNATIVE_BLESS=1` rewrites the snapshots.
pub fn check_snapshots(stem: &str) {
    let idl = description(stem);
    let bless = std::env::var("RUSTNATIVE_BLESS").is_ok_and(|value| value == "1");
    let _files = SNAPSHOT_FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (extension, text) in [
        ("h", rustnative_interop::generate::c(&idl)),
        ("cs", rustnative_interop::generate::csharp(&idl)),
        ("rs", rustnative_interop::generate::rust(&idl)),
    ] {
        let path = snapshots().join(format!("{stem}.{extension}"));
        if bless {
            std::fs::write(&path, &text).unwrap();
        }
        let committed = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert!(
            committed == text,
            "{stem}.{extension} changed: rerun with RUSTNATIVE_BLESS=1 and review"
        );
    }
}

/// A fresh folder holding `<stem>`'s snapshotted header and C# bindings,
/// and `unit.c`: `prelude` (headers whose macros the generated names must
/// survive), then the generated header, then a `main` returning
/// `RN_<LIBRARY>_OK`.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn scratch(name: &str, stem: &str, prelude: &str) -> PathBuf {
    // Cargo's own scratch folder for integration tests (`target/tmp`).
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("interop-bindings").join(name);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let files = SNAPSHOT_FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for extension in ["h", "cs"] {
        let file = format!("{stem}.{extension}");
        std::fs::copy(snapshots().join(&file), directory.join(&file)).unwrap();
    }
    drop(files);
    let ok = format!("RN_{}_OK", description(stem).library.to_ascii_uppercase());
    std::fs::write(
        directory.join("unit.c"),
        format!("{prelude}#include \"{stem}.h\"\nint main(void) {{ return {ok}; }}\n"),
    )
    .unwrap();
    directory
}

/// Says that a compiler is missing, so what it would check is skipped.
///
/// # Panics
///
/// `RUSTNATIVE_COMPILERS_REQUIRED` is set, as CI sets it where they are
/// installed: a runner image that lost one fails instead (L5-F19).
#[cfg(windows)]
fn skip(compiler: &str) {
    assert!(
        std::env::var_os("RUSTNATIVE_COMPILERS_REQUIRED").is_none(),
        "{compiler} is required (RUSTNATIVE_COMPILERS_REQUIRED) but is not installed"
    );
    eprintln!("skipped: {compiler} is not installed");
}

/// L5d.2: the header compiles warning-free as C11 and as C++ with MSVC.
#[cfg(windows)]
pub fn compile_header_with_msvc(directory: &Path) {
    let Some(compiler) = cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "cl.exe") else {
        return skip("MSVC (cl.exe)");
    };
    for language in [["/std:c11", "/TC"], ["/std:c++17", "/TP"]] {
        let output = compiler
            .to_command()
            .current_dir(directory)
            .args(["/nologo", "/W4", "/WX", "/c", "/I."])
            .args(language)
            .arg("unit.c")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{language:?}:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

/// L5d.2: the header compiles warning-free with the system C compiler, as
/// C11 and C++, pedantic. That is `cc` and `c++` whatever `CC` says, so another
/// compiler is tried only where it is the system's.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn compile_header_with_cc(directory: &Path) {
    for (compiler, language) in [("cc", "-std=c11"), ("c++", "-std=c++17")] {
        let output = std::process::Command::new(compiler)
            .current_dir(directory)
            .args(["-Wall", "-Wextra", "-Werror", "-pedantic", "-fsyntax-only", "-I."])
            .arg(language)
            .args(if compiler == "c++" { &["-x", "c++"][..] } else { &[][..] })
            .arg("unit.c")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{compiler}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// L5d.2: the C# binding compiles with warnings as errors, with the .NET
/// Framework compiler every Windows machine has.
#[cfg(windows)]
pub fn compile_csharp(directory: &Path, stem: &str) {
    let csc = Path::new(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe");
    if !csc.is_file() {
        return skip("the .NET Framework compiler (csc.exe)");
    }
    let output = std::process::Command::new(csc)
        .current_dir(directory)
        .args(["/nologo", "/target:library", "/warnaserror", "/nowarn:1591"])
        .arg(format!("/doc:{stem}.xml"))
        .arg(format!("{stem}.cs"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}
