//! L5-F19 (R2): a sampled corpus of names that mean something else in a
//! language a binding is generated in — `hostile_names.ril` — compiled in
//! every binding: the Rust by including its snapshot here (so this file
//! compiling under the workspace's `-D warnings` is that check), the C
//! header after the C library headers whose macros would otherwise capture
//! a parameter, and the C# with warnings as errors. The parser accepts
//! these names because the generated spelling keeps them plain names, not
//! because a list of dangerous ones missed them.

#![allow(
    clippy::unwrap_used,
    unsafe_code,
    reason = "a test of an FFI surface: it calls the exported functions as a C host does"
)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use rustnative_interop::runtime::status;

mod support;

/// Implements every service of the corpus; written outside `lib`, where
/// `u8`, `str`, and `Send` are the language's own.
pub struct Unit;

mod lib {
    include!("snapshots/hostile_names.rs");

    export_lib!(
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
        super::Unit,
    );
}

impl lib::Send for Unit {
    fn new(_: u32, _: i32, _: u64, _: bool, _: &str, _: i64, _: f64) -> Self {
        Self
    }
    fn ok(&self, ok: u32, _: i32, _: u64, _: bool) -> u32 {
        ok
    }
    fn check(&mut self, native: &str, _: bool, _: f64, _: i64, events: &lib::SendEvents) -> String {
        events.value(1, native, true, -2, 3.5, 4);
        events.raised();
        native.to_owned()
    }
    fn native(&self, _: u32, _: u32, _: u32, _: u32, _: u32, _: u32) -> bool {
        true
    }
    fn keep_alive(
        &mut self,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: &lib::SendEvents,
    ) {
    }
    fn drop(&self) -> f64 {
        0.5
    }
}

impl lib::Sized for Unit {
    fn new(_: u32) -> Self {
        Self
    }
    fn clone(&mut self, events: &lib::SizedEvents) -> String {
        events.take_raised(true);
        "sized".to_owned()
    }
}

impl lib::u8 for Unit {
    fn new(_: u32) -> Self {
        Self
    }
    fn into(&self, value: bool) -> bool {
        value
    }
}

impl lib::str for Unit {
    fn new(_: &str) -> Self {
        Self
    }
}

impl lib::Ok for Unit {
    fn new(_: u32) -> Self {
        Self
    }
}

impl lib::From for Unit {
    fn new() -> Self {
        Self
    }
    fn to(&self, flag: bool) -> bool {
        flag
    }
}

impl lib::Action for Unit {
    fn new(_: u32) -> Self {
        Self
    }
    fn fire(&mut self, events: &lib::ActionEvents) {
        events.act(true);
    }
}

impl lib::Clone for Unit {
    fn new() -> Self {
        Self
    }
    fn fire(&mut self, events: &lib::CloneEvents) {
        events.changed("changed");
    }
}

impl lib::IntPtr for Unit {
    fn new(_: u32) -> Self {
        Self
    }
}

/// The services with nothing but a constructor.
macro_rules! constructed {
    ($($service:ident),*) => {
        $(impl lib::$service for Unit {
            fn new() -> Self {
                Self
            }
        })*
    };
}

constructed!(i32, usize, None, Some, Err, Option, GC, Encoding, System, Interop, Lib);

static VALUES: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn on_value(
    _context: *mut c_void,
    ok: u32,
    none: *const c_char,
    events: u8,
    context: i64,
    callback: f64,
    lib_ok: u64,
) {
    // SAFETY: the library passes a live NUL-terminated string.
    let none = unsafe { CStr::from_ptr(none) }.to_str().unwrap();
    assert_eq!((ok, none, events, context, lib_ok), (1, "native", 1, -2, 4));
    assert!((callback - 3.5).abs() < f64::EPSILON);
    VALUES.fetch_add(1, Ordering::SeqCst);
}

/// The corpus is not only compiled: its entry points run.
#[test]
fn the_hostile_names_are_plain_names_at_run_time_too() {
    let null = CString::new("null").unwrap();
    let mut handle = 0;
    // SAFETY: a valid string and out-pointer.
    let code = unsafe { lib::rn_lib_Send_new(1, 2, 3, 1, null.as_ptr(), 5, 6.0, &raw mut handle) };
    assert_eq!(code, status::OK);
    let mut ok = 0;
    // SAFETY: a valid out-pointer.
    assert_eq!(unsafe { lib::rn_lib_Send_ok(handle, 7, 0, 0, 0, &raw mut ok) }, status::OK);
    assert_eq!(ok, 7);
    assert_eq!(lib::rn_lib_Send_on_value(handle, Some(on_value), std::ptr::null_mut()), status::OK);
    let native = CString::new("native").unwrap();
    let mut echoed: *mut c_char = std::ptr::null_mut();
    // SAFETY: a valid string and out-pointer; the result is freed once.
    unsafe {
        assert_eq!(
            lib::rn_lib_Send_check(handle, native.as_ptr(), 0, 0.0, 0, &raw mut echoed),
            status::OK
        );
        lib::rn_lib_string_free(echoed);
    }
    assert_eq!(VALUES.load(Ordering::SeqCst), 1);
    assert_eq!(lib::rn_lib_Send_free(handle), status::OK);

    let mut handle = 0;
    let mut flag = 0;
    // SAFETY: valid out-pointers.
    unsafe {
        assert_eq!(lib::rn_lib_u8_new(1, &raw mut handle), status::OK);
        assert_eq!(lib::rn_lib_u8_into(handle, 1, &raw mut flag), status::OK);
    }
    assert_eq!(flag, 1);
    assert_eq!(lib::rn_lib_u8_free(handle), status::OK);
}

#[test]
fn the_generated_bindings_match_their_snapshots() {
    support::check_snapshots("hostile_names");
}

/// Headers whose macros a parameter named after one would expand into.
const PRELUDE: &str = "#include <assert.h>\n#include <errno.h>\n#include <limits.h>\n#include <stddef.h>\n#include <stdio.h>\n#ifdef _WIN32\n#define WIN32_LEAN_AND_MEAN\n#include <windows.h>\n#endif\n";

#[cfg(windows)]
#[test]
fn the_header_compiles_after_the_c_library_headers_with_msvc() {
    support::compile_header_with_msvc(&support::scratch("hostile-msvc", "hostile_names", PRELUDE));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[cfg_attr(miri, ignore = "it starts the C and Rust compilers")]
fn the_header_compiles_after_the_c_library_headers_with_cc() {
    support::compile_header_with_cc(&support::scratch("hostile-cc", "hostile_names", PRELUDE));
}

#[cfg(windows)]
#[test]
fn the_csharp_compiles_with_warnings_as_errors() {
    support::compile_csharp(
        &support::scratch("hostile-csharp", "hostile_names", PRELUDE),
        "hostile_names",
    );
}

/// Names a random description draws from: the corpus's kinds of trouble,
/// and plain ones.
const NAMES: &[&str] = &[
    "LIB_OK",
    "LIB_H",
    "LIB_BUSY",
    "INT32_MAX",
    "UINT64_C",
    "SIZE_MAX",
    "NULL",
    "EOF",
    "errno",
    "stdin",
    "assert",
    "min",
    "max",
    "near",
    "far",
    "IN",
    "OUT",
    "Ok",
    "Err",
    "Some",
    "None",
    "Option",
    "Result",
    "Vec",
    "String",
    "Send",
    "Sized",
    "Copy",
    "Clone",
    "Drop",
    "From",
    "Into",
    "Default",
    "u8",
    "i32",
    "u32",
    "u64",
    "i64",
    "f64",
    "str",
    "usize",
    "Native",
    "IntPtr",
    "GC",
    "Action",
    "Encoding",
    "Array",
    "Marshal",
    "System",
    "Exception",
    "Delegate",
    "List",
    "Subscription",
    "InteropException",
    "value",
    "events",
    "handle",
    "result",
    "callback",
    "context",
    "Interop",
    "Lib",
    "x",
    "y_z",
    "a1",
];

/// Method and event names a random description draws from.
const MEMBERS: &[&str] = &[
    "ok",
    "check",
    "native",
    "utf8",
    "into",
    "clone",
    "drop",
    "to",
    "get",
    "keep_alive",
    "with",
    "contains",
    "insert",
    "remove",
    "deliver",
    "take_raised",
    "value",
    "events",
    "free_all",
    "on",
    "x",
    "MAX",
    "MIN",
    "t",
];

const TYPES: &[&str] = &["bool", "i32", "u32", "i64", "u64", "f64", "string"];

/// Libraries a random description draws from (RR1-1): upper-cased in a
/// macro or joined with a service name, each could spell a platform name
/// (`SIZE_MAX`, `STATUS_INVALID_HANDLE`, `ERROR_BUSY`, `int8_t`) were the C
/// names not the generated code's own.
const LIBRARIES: &[&str] =
    &["lib", "int32", "size", "uint8", "ptrdiff", "wchar", "intptr", "status", "error", "int8"];

/// A xorshift generator: the sample is the same on every run.
struct Seed(u32);

impl Seed {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % below
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.next(from.len())]
    }

    fn params(&mut self) -> String {
        let mut names: Vec<&str> = Vec::new();
        for _ in 0..self.next(4) {
            let name = self.pick(NAMES);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
            .iter()
            .map(|name| format!("{name}: {}", self.pick(TYPES)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A random description, which may or may not parse.
    fn description(&mut self) -> String {
        let mut source = format!(
            "/// A random description: caf\u{e9} & <T> */ \\\nlibrary {};\n",
            self.pick(LIBRARIES)
        );
        for _ in 0..=self.next(3) {
            let any = if self.next(2) == 0 { " [thread = any]" } else { "" };
            writeln!(
                source,
                "/// A service.\nservice {}{any} {{\n    new({});",
                self.pick(NAMES),
                self.params()
            )
            .unwrap();
            for _ in 0..self.next(4) {
                let receiver = if self.next(2) == 0 { "&self" } else { "&mut self" };
                let params = self.params();
                let comma = if params.is_empty() { "" } else { ", " };
                let returns = if self.next(2) == 0 {
                    format!(" -> {}", self.pick(TYPES))
                } else {
                    String::new()
                };
                let threading = ["", " [thread = any]", " [thread = owner]"][self.next(3)];
                writeln!(
                    source,
                    "    fn {}({receiver}{comma}{params}){returns}{threading};",
                    self.pick(MEMBERS)
                )
                .unwrap();
            }
            for _ in 0..self.next(3) {
                writeln!(source, "    event {}({});", self.pick(MEMBERS), self.params()).unwrap();
            }
            source += "}\n";
        }
        source
    }
}

/// An implementation of every service of `idl` by `RnUnit`, for rustc.
fn implementation(idl: &rustnative_interop::Idl) -> String {
    use rustnative_interop::idl::{Receiver, Type};
    let ty = |ty: Type| match ty {
        Type::String => "&str",
        other => other.name(),
    };
    let params = |params: &[rustnative_interop::idl::Param]| {
        params.iter().map(|param| format!("_: {}", ty(param.ty))).collect::<Vec<_>>()
    };
    let mut out = "pub struct RnUnit;\n".to_owned();
    for service in &idl.services {
        let name = &service.name;
        writeln!(
            out,
            "impl lib::{name} for RnUnit {{\n    fn new({}) -> Self {{\n        Self\n    }}",
            params(&service.constructor).join(", ")
        )
        .unwrap();
        for method in &service.methods {
            let mut list = vec![
                if method.receiver == Receiver::Shared { "&self" } else { "&mut self" }.to_owned(),
            ];
            list.extend(params(&method.params));
            if method.receiver == Receiver::Exclusive {
                list.push(format!("_: &lib::{name}Events"));
            }
            let returns = method.returns.map_or(String::new(), |returns| {
                format!(" -> {}", if returns == Type::String { "String" } else { returns.name() })
            });
            writeln!(
                out,
                "    fn {}({}){returns} {{\n        ::core::default::Default::default()\n    }}",
                method.name,
                list.join(", ")
            )
            .unwrap();
        }
        out += "}\n";
    }
    let types = vec!["super::RnUnit"; idl.services.len()].join(", ");
    out + &format!(
        "pub mod lib {{\n    include!(\"bindings.rs\");\n    export_{}!({types});\n}}\n",
        idl.library
    )
}

/// Type-checks `<directory>/check.rs` — the generated Rust, implemented —
/// against the interop runtime's own source and that of the one crate it
/// uses, with every warning an error.
fn check_rust(directory: &std::path::Path) {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let runtime = manifest.join("src").join("runtime.rs");
    let i18n = manifest.with_file_name("rustnative-i18n").join("src").join("lib.rs");
    std::fs::write(
        directory.join("interop.rs"),
        format!("#[path = {:?}]\npub mod runtime;\n", runtime.display().to_string()),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let output = std::process::Command::new(&rustc)
            .current_dir(directory)
            .args(["--edition", "2024", "--emit=metadata", "--crate-type", "lib"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    run(&[
        "--crate-name",
        "rustnative_i18n",
        "--cap-lints",
        "allow",
        i18n.to_str().unwrap(),
        "-o",
        "librustnative_i18n.rmeta",
    ]);
    run(&[
        "--crate-name",
        "rustnative_interop",
        "--cap-lints",
        "allow",
        "--extern",
        "rustnative_i18n=librustnative_i18n.rmeta",
        "interop.rs",
        "-o",
        "librustnative_interop.rmeta",
    ]);
    run(&[
        "--crate-name",
        "check",
        "-D",
        "warnings",
        "--extern",
        "rustnative_interop=librustnative_interop.rmeta",
        "-L",
        "dependency=.",
        "check.rs",
    ]);
}

/// Generates `idl` (from `source`) in all three languages, in a fresh
/// folder `name`, and compiles every binding: C after the C library
/// headers, C#, and Rust with every warning an error.
fn compile_every_binding(name: &str, source: &str, idl: &rustnative_interop::Idl) {
    let directory =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("interop-bindings").join(name);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("lib.ril"), source).unwrap();
    std::fs::write(directory.join("lib.h"), rustnative_interop::generate::c(idl)).unwrap();
    std::fs::write(directory.join("lib.cs"), rustnative_interop::generate::csharp(idl)).unwrap();
    std::fs::write(directory.join("bindings.rs"), rustnative_interop::generate::rust(idl)).unwrap();
    std::fs::write(directory.join("check.rs"), implementation(idl)).unwrap();
    let ok = format!("RN_{}_OK", idl.library.to_ascii_uppercase());
    std::fs::write(
        directory.join("unit.c"),
        format!("{PRELUDE}#include \"lib.h\"\nint main(void) {{ return {ok}; }}\n"),
    )
    .unwrap();
    check_rust(&directory);
    #[cfg(windows)]
    {
        support::compile_header_with_msvc(&directory);
        support::compile_csharp(&directory, "lib");
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    support::compile_header_with_cc(&directory);
}

/// RR1-1: a library and a service whose names, joined or upper-cased, are
/// a platform macro or typedef — the header used to declare `#define
/// STATUS_INVALID_HANDLE`, `#define ERROR_BUSY` and `typedef uint64_t
/// int8_t;` (and, for `library INT32`, now refused, `typedef uint64_t
/// INT32_MAX;`) — compile in every binding.
#[test]
#[cfg_attr(miri, ignore = "it starts the C and Rust compilers")]
fn a_library_and_service_that_spell_a_platform_name_compile_in_every_binding() {
    for (library, service) in
        [("int32", "MAX"), ("size", "MAX"), ("status", "Gate"), ("error", "Gate"), ("int8", "t")]
    {
        let source = format!(
            "library {library};\nservice {service} [thread = any] {{\n    new();\n    fn f(&self);\n    event e(x: u32);\n}}\n"
        );
        let idl = rustnative_interop::parse_idl(&source).unwrap();
        compile_every_binding(&format!("platform-{library}-{service}"), &source, &idl);
    }
}

/// L5.7 (R2): a random sample of descriptions drawn from the same kinds of
/// names — each that parses is generated in all three languages and every
/// binding compiled: C (after the C library headers), C#, and Rust.
#[test]
#[cfg_attr(miri, ignore = "it starts the C and Rust compilers")]
fn a_random_sample_of_descriptions_compiles_in_every_binding() {
    let mut seed = Seed(0x5eed_1239);
    let mut accepted = 0;
    for attempt in 0..400 {
        if accepted == 6 {
            break;
        }
        let source = seed.description();
        let Ok(idl) = rustnative_interop::parse_idl(&source) else { continue };
        accepted += 1;
        eprintln!("sample {attempt}:\n{source}");
        compile_every_binding(&format!("sample-{attempt}"), &source, &idl);
    }
    assert_eq!(accepted, 6, "the sample has six descriptions that parse");
}
