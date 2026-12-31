//! Bindings generated from an [`Idl`] — never written by hand per language
//! (`PLAN.md` Milestone 40, concept `C66`).
//!
//! - [`c`]: the C header a host includes;
//! - [`csharp`]: P/Invoke bindings (C# 5, so the .NET Framework compiler
//!   every Windows machine has can build them) with an `IDisposable`
//!   wrapper per service;
//! - [`rust`]: the implementation side — a trait per service, its events,
//!   and an `export_<library>!` macro that writes the `extern "C"` shims
//!   over [`crate::runtime`] (handle table, panic containment, thread
//!   check).
//!
//! The C ABI they share: every function returns an `int32_t` status (see
//! [`crate::runtime::status`]) and writes its result through a final
//! out-pointer; a service instance is a `uint64_t` handle the host frees
//! (from any thread); a `string` argument is borrowed for the call and a
//! returned one is the host's to free with `rn_<library>_string_free`; an
//! event callback is registered with `on_<event>` and removed with
//! `off_<event>`, and runs on the thread whose call raised the event once
//! that call has returned — unless it was removed, or the instance freed,
//! before its turn. Once either has returned the callback runs on no thread
//! any more, except where it was called from inside the callback itself.
//! `off_<event>` finds a callback by its address and context. A host written
//! in Rust keeps the pointer it registered with, in a `static` or beside the
//! handle: Rust promises no function one address, so one named a second time
//! need not be found (`INVALID_ARGUMENT`), and stays registered.
//!
//! No name in a description can change what the generated code means
//! (L5-F19): every name the generated code declares for itself starts with
//! `rn_`, a prefix the description may not use; a parameter is spelled
//! `rn_arg_<name>` in C and Rust (so no C macro — `LIB_OK`, `INT32_MAX` —
//! and no Rust item — `Ok`, `None`, a static — can capture it) and
//! `@<name>` in C#; every C function, type and macro starts `rn_<library>_`
//! or `RN_<LIBRARY>_` (a library name is lower-case letters and digits), so
//! no platform name a library and service could spell (`ERROR_BUSY`,
//! `SIZE_MAX`, `s_addr`, `int8_t`) can be one, and two libraries in one
//! process export no name in common (RR1-1); and
//! the generated code names every type it uses by its
//! full path (`::core::primitive::u8`, `::core::marker::Send`,
//! `global::System.IntPtr`), so a service called `u8`, `Send`, or `Action`
//! hides nothing. Documentation is escaped for each language's comments
//! (L5-F24), and the parser refuses the characters that would end one.

#![expect(
    clippy::let_underscore_must_use,
    reason = "every result this module discards is a `write!` into a `String`, which cannot fail"
)]

use std::fmt::Write as _;

use crate::idl::{Idl, Param, Receiver, Service, Threading, Type, c_macro, c_name, pascal};

/// The status codes, as the C header and C# name them.
const STATUSES: [(&str, i32); 8] = [
    ("OK", crate::runtime::status::OK),
    ("PANICKED", crate::runtime::status::PANICKED),
    ("WRONG_THREAD", crate::runtime::status::WRONG_THREAD),
    ("INVALID_HANDLE", crate::runtime::status::INVALID_HANDLE),
    ("INVALID_ARGUMENT", crate::runtime::status::INVALID_ARGUMENT),
    ("BUSY", crate::runtime::status::BUSY),
    ("POISONED", crate::runtime::status::POISONED),
    ("TIMED_OUT", crate::runtime::status::TIMED_OUT),
];

/// Whether every method of `service` is owner-affine.
fn owner_only(service: &Service) -> bool {
    service.methods.iter().all(|method| method.threading == Threading::Owner)
}

fn symbol(idl: &Idl, service: &Service, name: &str) -> String {
    format!("{}_{}_{name}", c_name(&idl.library), service.name)
}

/// A parameter as C and Rust spell it: in the generated code's own `rn_`
/// namespace, so nothing a host or crate defines can capture it.
fn arg(param: &Param) -> String {
    format!("rn_arg_{}", param.name)
}

// ---------------------------------------------------------------------------
// C
// ---------------------------------------------------------------------------

const fn c_type(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "uint8_t",
        Type::I32 => "int32_t",
        Type::U32 => "uint32_t",
        Type::I64 => "int64_t",
        Type::U64 => "uint64_t",
        Type::F64 => "double",
        Type::String => "const char*",
    }
}

const fn c_out(ty: Type) -> &'static str {
    match ty {
        Type::String => "char**",
        Type::Bool => "uint8_t*",
        Type::I32 => "int32_t*",
        Type::U32 => "uint32_t*",
        Type::I64 => "int64_t*",
        Type::U64 => "uint64_t*",
        Type::F64 => "double*",
    }
}

fn c_params(params: &[Param]) -> Vec<String> {
    params.iter().map(|param| format!("{} {}", c_type(param.ty), arg(param))).collect()
}

/// A doc line as C comment text: `*/` would end the comment, and `/*` or a
/// trailing `\` draw warnings (L5-F24).
fn c_comment(line: &str) -> String {
    line.replace("*/", "* /").replace("/*", "/ *").trim_end_matches('\\').to_owned()
}

fn c_doc(out: &mut String, doc: &[String], indent: &str) {
    for line in doc {
        let _ = writeln!(out, "{indent}/* {} */", c_comment(line));
    }
}

/// The C header.
#[must_use]
pub fn c(idl: &Idl) -> String {
    let library = &idl.library;
    let prefix = c_name(library);
    let upper = c_macro(library);
    let guard = format!("{upper}_H");
    let mut out = String::new();
    let _ =
        writeln!(out, "/* Generated by rustnative-interop from `{library}.ril`. Do not edit. */");
    let _ = writeln!(out, "#ifndef {guard}\n#define {guard}\n\n#include <stdint.h>\n");
    let _ = writeln!(out, "#ifdef __cplusplus\nextern \"C\" {{\n#endif\n");
    for (name, value) in STATUSES {
        let _ = writeln!(out, "#define {upper}_{name} {value}");
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/* This thread's last failure message; valid until its next failing call. */"
    );
    let _ = writeln!(out, "const char* {prefix}_last_error(void);");
    let _ = writeln!(out, "/* Frees a string the library returned. */");
    let _ = writeln!(out, "void {prefix}_string_free(char* rn_value);\n");
    for service in &idl.services {
        c_doc(&mut out, &service.doc, "");
        let handle = format!("{prefix}_{}", service.name);
        let _ = writeln!(out, "typedef uint64_t {handle};\n");
        let mut params = c_params(&service.constructor);
        params.push(format!("{handle}* rn_out"));
        let _ = writeln!(out, "int32_t {}({});", symbol(idl, service, "new"), params.join(", "));
        let free = if owner_only(service) {
            "From another thread it ends the handle at once, and the owner\n   thread drops the instance at its next call into this service.".to_owned()
        } else {
            format!(
                "Waits its turn behind other threads' calls into the instance;\n   after the wait limit it returns {upper}_TIMED_OUT and the instance\n   stays (a finalizer's free then leaks it)."
            )
        };
        let free = if service.events.is_empty() {
            free
        } else {
            format!(
                "{free} It\n   waits for the callbacks that run on other threads, as removing each\n   would (see there)."
            )
        };
        let _ = writeln!(
            out,
            "/* [any thread] {free} */\nint32_t {}({handle} rn_self);",
            symbol(idl, service, "free")
        );
        for method in &service.methods {
            c_doc(&mut out, &method.doc, "");
            let mut params = vec![format!("{handle} rn_self")];
            params.extend(c_params(&method.params));
            if let Some(ty) = method.returns {
                params.push(format!("{} rn_out", c_out(ty)));
            }
            let threading = match method.threading {
                Threading::Owner => "owner thread",
                Threading::Any => "any thread",
            };
            let _ = writeln!(out, "/* [{threading}] */");
            let _ = writeln!(
                out,
                "int32_t {}({});",
                symbol(idl, service, &method.name),
                params.join(", ")
            );
        }
        for event in &service.events {
            c_doc(&mut out, &event.doc, "");
            let mut params = vec!["void* rn_context".to_owned()];
            params.extend(c_params(&event.params));
            let callback = format!("{}_fn", symbol(idl, service, &event.name));
            let _ = writeln!(out, "typedef void (*{callback})({});", params.join(", "));
            let _ = writeln!(
                out,
                "/* [owner thread] Adds or removes a callback. It runs on the thread whose call\n   raised the event, once that call returns, unless it is removed or the\n   instance freed before its turn.\n   Removing it, or freeing the instance, waits until it runs on no other\n   thread any more, however long that takes; then what it uses may go. So\n   hold no lock that the callback takes, and do not call from a thread that\n   it waits for. From inside the callback itself either returns at once: it\n   does not start again, but what it uses must stay until it has returned,\n   on every thread it runs on. */"
            );
            for verb in ["on", "off"] {
                let _ = writeln!(
                    out,
                    "int32_t {}({handle} rn_self, {callback} rn_callback, void* rn_context);",
                    symbol(idl, service, &format!("{verb}_{}", event.name))
                );
            }
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "#ifdef __cplusplus\n}}\n#endif\n\n#endif");
    out
}

// ---------------------------------------------------------------------------
// C#
// ---------------------------------------------------------------------------

/// The interop-services namespace, by its full path.
const CS_INTEROP: &str = "global::System.Runtime.InteropServices";

const fn cs_type(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "bool",
        Type::I32 => "int",
        Type::U32 => "uint",
        Type::I64 => "long",
        Type::U64 => "ulong",
        Type::F64 => "double",
        Type::String => "string",
    }
}

/// The P/Invoke type of an argument.
const fn cs_native(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "byte",
        Type::String => "byte[]",
        other => cs_type(other),
    }
}

/// The P/Invoke type of a result or callback argument.
const fn cs_native_out(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "byte",
        Type::String => "global::System.IntPtr",
        other => cs_type(other),
    }
}

/// A parameter as C# spells it: `@` makes any identifier a name, never a
/// keyword.
fn cs_param(param: &Param) -> String {
    format!("@{}", param.name)
}

fn cs_argument(param: &Param, native: &str) -> String {
    let name = cs_param(param);
    match param.ty {
        Type::Bool => format!("(byte)({name} ? 1 : 0)"),
        Type::String => format!("{native}.Utf8Z({name})"),
        _ => name,
    }
}

/// Text as XML character data, for a C# documentation comment (L5-F24).
fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn cs_doc(out: &mut String, doc: &[String], indent: &str) {
    if doc.is_empty() {
        return;
    }
    let _ = writeln!(out, "{indent}/// <summary>{}</summary>", xml_text(&doc.join(" ")));
}

/// The C# bindings.
#[must_use]
pub fn csharp(idl: &Idl) -> String {
    let library = &idl.library;
    let prefix = c_name(library);
    let namespace = format!("{}.Interop", pascal(library));
    let native = format!("global::{namespace}.Native");
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Generated by rustnative-interop from `{library}.ril`. Do not edit.\n// Every type is named by its full path, so no service or parameter name can hide one.\n"
    );
    let _ = writeln!(out, "namespace {namespace}\n{{");
    let _ = writeln!(
        out,
        "    /// <summary>A failure the library reported, with its status code.</summary>\n    public sealed class InteropException : global::System.Exception\n    {{\n        private readonly int status;\n        public InteropException(int status, string message) : base(message) {{ this.status = status; }}\n        public int Status {{ get {{ return status; }} }}\n    }}\n"
    );
    // Native declarations.
    let _ = writeln!(
        out,
        "    internal static class Native\n    {{\n        private const string rn_library = \"{library}\";\n"
    );
    let import = format!(
        "        [{CS_INTEROP}.DllImport(rn_library, CallingConvention = {CS_INTEROP}.CallingConvention.Cdecl)]"
    );
    let _ = writeln!(
        out,
        "{import}\n        internal static extern global::System.IntPtr {prefix}_last_error();"
    );
    let _ = writeln!(
        out,
        "{import}\n        internal static extern void {prefix}_string_free(global::System.IntPtr rn_value);"
    );
    for service in &idl.services {
        let mut params: Vec<String> = service
            .constructor
            .iter()
            .map(|param| format!("{} {}", cs_native(param.ty), cs_param(param)))
            .collect();
        params.push("out ulong rn_handle".to_owned());
        let _ = writeln!(
            out,
            "{import}\n        internal static extern int {}({});",
            symbol(idl, service, "new"),
            params.join(", ")
        );
        let _ = writeln!(
            out,
            "{import}\n        internal static extern int {}(ulong rn_self);",
            symbol(idl, service, "free")
        );
        for method in &service.methods {
            let mut params = vec!["ulong rn_self".to_owned()];
            params.extend(
                method
                    .params
                    .iter()
                    .map(|param| format!("{} {}", cs_native(param.ty), cs_param(param))),
            );
            if let Some(ty) = method.returns {
                params.push(format!("out {} rn_result", cs_native_out(ty)));
            }
            let _ = writeln!(
                out,
                "{import}\n        internal static extern int {}({});",
                symbol(idl, service, &method.name),
                params.join(", ")
            );
        }
        for event in &service.events {
            for verb in ["on", "off"] {
                let _ = writeln!(
                    out,
                    "{import}\n        internal static extern int {}(ulong rn_self, global::{namespace}.{}{}Fn rn_callback, global::System.IntPtr rn_context);",
                    symbol(idl, service, &format!("{verb}_{}", event.name)),
                    service.name,
                    pascal(&event.name)
                );
            }
        }
    }
    let _ = writeln!(
        out,
        r#"
        internal static void Check(int status)
        {{
            if (status != 0) throw new InteropException(status, Utf8({prefix}_last_error()));
        }}

        internal static byte[] Utf8Z(string value)
        {{
            if (value == null) throw new global::System.ArgumentNullException("value");
            byte[] bytes = global::System.Text.Encoding.UTF8.GetBytes(value);
            byte[] terminated = new byte[bytes.Length + 1];
            global::System.Array.Copy(bytes, terminated, bytes.Length);
            return terminated;
        }}

        internal static string Utf8(global::System.IntPtr pointer)
        {{
            if (pointer == global::System.IntPtr.Zero) return "";
            int length = 0;
            while ({CS_INTEROP}.Marshal.ReadByte(pointer, length) != 0) length++;
            byte[] bytes = new byte[length];
            {CS_INTEROP}.Marshal.Copy(pointer, bytes, 0, length);
            return global::System.Text.Encoding.UTF8.GetString(bytes);
        }}

        internal static string TakeUtf8(global::System.IntPtr pointer)
        {{
            try {{ return Utf8(pointer); }} finally {{ {prefix}_string_free(pointer); }}
        }}
    }}

    /// <summary>A registered event handler: disposing it unregisters it.</summary>
    internal sealed class Subscription : global::System.IDisposable
    {{
        private global::System.Action rn_release;
        internal Subscription(global::System.Action release) {{ rn_release = release; }}
        public void Dispose()
        {{
            // Forgotten first: the handler, which this waits for, may dispose too.
            global::System.Action release = rn_release;
            rn_release = null;
            try {{ if (release != null) release(); }}
            catch {{ rn_release = release; throw; }}
        }}
    }}
"#
    );
    for service in &idl.services {
        csharp_class(&mut out, idl, service, &namespace, &native);
    }
    let _ = writeln!(out, "}}");
    out
}

/// A native call that passes the instance's handle, then keeps the wrapper
/// reachable until the call has returned — so its finalizer cannot free the
/// handle mid-call (R7) — and then checks the status.
fn cs_call(native: &str, call: &str, indent: &str, status: &str) -> String {
    format!(
        "{indent}int {status} = {call};\n{indent}global::System.GC.KeepAlive(this);\n{indent}{native}.Check({status});"
    )
}

fn csharp_class(out: &mut String, idl: &Idl, service: &Service, namespace: &str, native: &str) {
    for event in &service.events {
        let mut params = vec!["global::System.IntPtr rn_context".to_owned()];
        params.extend(
            event
                .params
                .iter()
                .map(|param| format!("{} {}", cs_native_out(param.ty), cs_param(param))),
        );
        let _ = writeln!(
            out,
            "    [{CS_INTEROP}.UnmanagedFunctionPointer({CS_INTEROP}.CallingConvention.Cdecl)]\n    internal delegate void {}{}Fn({});\n",
            service.name,
            pascal(&event.name),
            params.join(", ")
        );
    }
    cs_doc(out, &service.doc, "    ");
    let name = &service.name;
    let _ = writeln!(out, "    public sealed class {name} : global::System.IDisposable\n    {{");
    let _ = writeln!(out, "        private ulong rn_handle;");
    let _ =
        writeln!(out, "        // Delegates handed to native code, kept alive with the instance.");
    let _ = writeln!(
        out,
        "        private readonly global::System.Collections.Generic.List<global::System.Delegate> rn_callbacks = new global::System.Collections.Generic.List<global::System.Delegate>();\n"
    );
    let params: Vec<String> = service
        .constructor
        .iter()
        .map(|param| format!("{} {}", cs_type(param.ty), cs_param(param)))
        .collect();
    let mut arguments: Vec<String> =
        service.constructor.iter().map(|param| cs_argument(param, native)).collect();
    arguments.push("out rn_handle".to_owned());
    let _ = writeln!(
        out,
        "        public {name}({})\n        {{\n            {native}.Check({native}.{}({}));\n        }}\n",
        params.join(", "),
        symbol(idl, service, "new"),
        arguments.join(", ")
    );
    for method in &service.methods {
        cs_doc(out, &method.doc, "        ");
        let params: Vec<String> = method
            .params
            .iter()
            .map(|param| format!("{} {}", cs_type(param.ty), cs_param(param)))
            .collect();
        let mut arguments = vec!["rn_handle".to_owned()];
        arguments.extend(method.params.iter().map(|param| cs_argument(param, native)));
        let call = |arguments: &[String]| {
            format!("{native}.{}({})", symbol(idl, service, &method.name), arguments.join(", "))
        };
        let body = match method.returns {
            None => cs_call(native, &call(&arguments), "            ", "rn_status"),
            Some(ty) => {
                arguments.push("out rn_result".to_owned());
                let convert = match ty {
                    Type::Bool => "rn_result != 0".to_owned(),
                    Type::String => format!("{native}.TakeUtf8(rn_result)"),
                    _ => "rn_result".to_owned(),
                };
                format!(
                    "            {} rn_result;\n{}\n            return {convert};",
                    cs_native_out(ty),
                    cs_call(native, &call(&arguments), "            ", "rn_status")
                )
            }
        };
        let returns = method.returns.map_or("void", cs_type);
        let _ = writeln!(
            out,
            "        public {returns} {}({})\n        {{\n{body}\n        }}\n",
            pascal(&method.name),
            params.join(", ")
        );
    }
    for event in &service.events {
        let delegate = format!("global::{namespace}.{name}{}Fn", pascal(&event.name));
        let action = if event.params.is_empty() {
            "global::System.Action".to_owned()
        } else {
            format!(
                "global::System.Action<{}>",
                event.params.iter().map(|param| cs_type(param.ty)).collect::<Vec<_>>().join(", ")
            )
        };
        let lambda_params: Vec<String> = std::iter::once("rn_context".to_owned())
            .chain(event.params.iter().map(cs_param))
            .collect();
        let forwarded: Vec<String> = event
            .params
            .iter()
            .map(|param| match param.ty {
                Type::Bool => format!("{} != 0", cs_param(param)),
                Type::String => format!("{native}.Utf8({})", cs_param(param)),
                _ => cs_param(param),
            })
            .collect();
        cs_doc(out, &event.doc, "        ");
        let register = |verb: &str| {
            format!(
                "{native}.{}(rn_handle, rn_callback, global::System.IntPtr.Zero)",
                symbol(idl, service, &format!("{verb}_{}", event.name))
            )
        };
        let _ = writeln!(
            out,
            "        /// <returns>The registration: disposing it removes the handler, and waits until it runs on no other thread. Hold no lock then that the handler takes.</returns>\n        public global::System.IDisposable On{}({action} rn_handler)\n        {{\n            {delegate} rn_callback = ({}) => rn_handler({});\n{}\n            rn_callbacks.Add(rn_callback);\n            return new global::{namespace}.Subscription(() =>\n            {{\n                // Freed, or about to be: the delegate stays, for the library may\n                // still call it.\n                if (rn_handle == 0) return;\n{}\n                rn_callbacks.Remove(rn_callback);\n            }});\n        }}\n",
            pascal(&event.name),
            lambda_params.join(", "),
            forwarded.join(", "),
            cs_call(native, &register("on"), "            ", "rn_status"),
            cs_call(native, &register("off"), "                ", "rn_off_status")
        );
    }
    let free = symbol(idl, service, "free");
    let _ = writeln!(
        out,
        "        public void Dispose()\n        {{\n            if (rn_handle == 0) return;\n            // Forgotten first: a handler, which this waits for, may dispose too.\n            ulong rn_freed = rn_handle;\n            rn_handle = 0;\n            try {{ {native}.Check({native}.{free}(rn_freed)); }}\n            catch {{ rn_handle = rn_freed; throw; }}\n            global::System.GC.SuppressFinalize(this);\n        }}\n\n        // A forgotten Dispose: the library frees the instance from this\n        // thread, or, for an owner-thread service, on its owner thread at\n        // that thread's next call (L5-F20).\n        ~{name}()\n        {{\n            if (rn_handle != 0) {native}.{free}(rn_handle);\n        }}\n    }}\n"
    );
}

// ---------------------------------------------------------------------------
// Rust (the implementation side)
// ---------------------------------------------------------------------------

/// The runtime the shims call, by its full path.
const RUNTIME: &str = "::rustnative_interop::runtime";

/// The lints the generated items and entry points may trip in the crate
/// that includes them: their names and parameter lists are the
/// description's, not Rust's style, and an entry point's caller is C.
const NAMING: &str = "#[allow(non_camel_case_types, non_snake_case, dead_code, clippy::too_many_arguments, clippy::must_use_candidate, clippy::missing_safety_doc, reason = \"generated from the interface description: names and parameter lists are its own, a service with no methods never reads its instance or raises, and a C caller neither sees `#[must_use]` nor reads Rust safety docs (the header states the contract)\")]";

const fn rust_type(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "::core::primitive::bool",
        Type::I32 => "::core::primitive::i32",
        Type::U32 => "::core::primitive::u32",
        Type::I64 => "::core::primitive::i64",
        Type::U64 => "::core::primitive::u64",
        Type::F64 => "::core::primitive::f64",
        Type::String => "&::core::primitive::str",
    }
}

const fn rust_ffi(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "::core::primitive::u8",
        Type::String => "*const ::core::ffi::c_char",
        other => rust_type(other),
    }
}

const fn rust_ffi_out(ty: Type) -> &'static str {
    match ty {
        Type::Bool => "*mut ::core::primitive::u8",
        Type::I32 => "*mut ::core::primitive::i32",
        Type::U32 => "*mut ::core::primitive::u32",
        Type::I64 => "*mut ::core::primitive::i64",
        Type::U64 => "*mut ::core::primitive::u64",
        Type::F64 => "*mut ::core::primitive::f64",
        Type::String => "*mut *mut ::core::ffi::c_char",
    }
}

const fn rust_return(ty: Type) -> &'static str {
    match ty {
        Type::String => "::std::string::String",
        other => rust_type(other),
    }
}

/// Converts FFI arguments to Rust ones at the top of a shim.
fn rust_prologue(params: &[Param]) -> String {
    let mut out = String::new();
    for param in params {
        let name = arg(param);
        match param.ty {
            Type::String => {
                let _ = writeln!(
                    out,
                    "                // SAFETY: the header's contract: a `string` argument is a NUL-terminated\n                // UTF-8 string valid for the call.\n                let {name} = unsafe {{ {RUNTIME}::borrow_str({name}, \"{}\") }}?;",
                    param.name
                );
            }
            Type::Bool => {
                let _ = writeln!(out, "                let {name} = {name} != 0;");
            }
            _ => {}
        }
    }
    out
}

/// A doc line as Markdown text: `[`, `]`, `<`, `>`, and `\` escaped, so
/// rustdoc reads no link or HTML tag into it (L5-F24); code spans stay.
fn markdown_text(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    for c in line.chars() {
        if matches!(c, '[' | ']' | '<' | '>' | '\\') {
            text.push('\\');
        }
        text.push(c);
    }
    text
}

fn rust_doc(out: &mut String, doc: &[String], indent: &str) {
    for line in doc {
        let _ = writeln!(out, "{indent}/// {}", markdown_text(line));
    }
}

fn rust_params(params: &[Param]) -> Vec<String> {
    params.iter().map(|param| format!("{}: {}", arg(param), rust_type(param.ty))).collect()
}

/// The implementation side: include it in the crate that implements the
/// library (`include!(concat!(env!("OUT_DIR"), "/<library>.rs"))`),
/// implement each service's trait, and call `export_<library>!` with the
/// implementing types in declaration order, in the module that includes it.
#[must_use]
pub fn rust(idl: &Idl) -> String {
    let library = &idl.library;
    let prefix = c_name(library);
    let mut out = String::new();
    let _ =
        writeln!(out, "// Generated by rustnative-interop from `{library}.ril`. Do not edit.\n");
    for service in &idl.services {
        rust_service(&mut out, service);
    }
    // The export macro.
    let types: Vec<String> = idl
        .services
        .iter()
        .map(|service| format!("${}:ty", service.name.to_ascii_lowercase()))
        .collect();
    let _ = writeln!(
        out,
        "/// Exports the C interface of `{library}.ril`, implemented by the given\n/// types (one per service, in declaration order).\n#[allow(unused_macros, reason = \"a library may export its services without invoking this macro\")]\nmacro_rules! export_{library} {{\n    ({} $(,)?) => {{",
        types.join(", ")
    );
    let attributes = format!("        #[unsafe(no_mangle)]\n        {NAMING}");
    let _ = writeln!(
        out,
        "{attributes}\n        pub extern \"C\" fn {prefix}_last_error() -> *const ::core::ffi::c_char {{\n            {RUNTIME}::last_error()\n        }}\n\n{attributes}\n        pub unsafe extern \"C\" fn {prefix}_string_free(rn_value: *mut ::core::ffi::c_char) {{\n            // SAFETY: the header's contract: `rn_value` is null or a string this library returned.\n            unsafe {{ {RUNTIME}::free_string(rn_value) }}\n        }}\n"
    );
    for service in &idl.services {
        rust_service_shims(&mut out, idl, service, &attributes);
    }
    let _ = writeln!(out, "    }};\n}}");
    out
}

/// A service's callback types, events, trait, and instance.
fn rust_service(out: &mut String, service: &Service) {
    let name = &service.name;
    for event in &service.events {
        let mut params = vec!["*mut ::core::ffi::c_void".to_owned()];
        params.extend(event.params.iter().map(|param| rust_ffi(param.ty).to_owned()));
        let _ = writeln!(
            out,
            "/// The host's callback for `{name}`'s `{}` event.\n{NAMING}\npub type {name}{}Fn = unsafe extern \"C\" fn({});\n",
            event.name,
            pascal(&event.name),
            params.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "/// The events a `{name}` raises, with the callbacks the host registered.\n{NAMING}\n#[derive(Default)]\npub struct {name}Events {{"
    );
    for event in &service.events {
        let _ = writeln!(
            out,
            "    {}: ::std::vec::Vec<({name}{}Fn, ::core::primitive::usize, {RUNTIME}::Registration)>,",
            event.name,
            pascal(&event.name)
        );
    }
    let _ = writeln!(
        out,
        "    rn_raised: ::core::cell::RefCell<::std::vec::Vec<{RUNTIME}::Raised>>,\n    rn_deliveries: {RUNTIME}::Deliveries,\n}}\n\n{NAMING}\nimpl {name}Events {{"
    );
    for event in &service.events {
        rust_doc(out, &event.doc, "    ");
        let params = rust_params(&event.params);
        let mut conversions = String::new();
        let mut copies = String::new();
        let mut arguments = vec!["rn_context as *mut ::core::ffi::c_void".to_owned()];
        for param in &event.params {
            let name = arg(param);
            match param.ty {
                Type::String => {
                    let _ = writeln!(
                        conversions,
                        "        let {name} = ::std::ffi::CString::new({name}.replace('\\0', \" \")).unwrap_or_default();"
                    );
                    let _ = writeln!(
                        copies,
                        "            let {name} = ::core::clone::Clone::clone(&{name});"
                    );
                    arguments.push(format!("{name}.as_ptr()"));
                }
                Type::Bool => arguments.push(format!("::core::convert::From::from({name})")),
                _ => arguments.push(name),
            }
        }
        let _ = writeln!(
            out,
            "    /// Raises `{event}`: every registered callback runs on this thread once\n    /// the call raising it has returned, so it may call back into the instance.\n    pub fn {event}(&self{comma}{params}) {{\n{conversions}        for (rn_callback, rn_context, rn_registration) in &self.{event} {{\n            let (rn_callback, rn_context) = (*rn_callback, *rn_context);\n{copies}            self.rn_raised.borrow_mut().push({RUNTIME}::Raised::new(rn_registration, move || {{\n                // SAFETY: the host registered `rn_callback` with `rn_context` for\n                // this event, and its contract keeps both valid until it\n                // unregisters them or frees the instance, each of which\n                // waits for this run of it to end.\n                unsafe {{ rn_callback({arguments}) }};\n            }}));\n        }}\n    }}",
            event = event.name,
            comma = if params.is_empty() { "" } else { ", " },
            params = params.join(", "),
            arguments = arguments.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "    #[doc(hidden)]\n    pub fn rn_take_raised(&self) -> ::std::vec::Vec<{RUNTIME}::Raised> {{\n        self.rn_raised.take()\n    }}\n\n    #[doc(hidden)]\n    pub const fn rn_deliveries(&self) -> &{RUNTIME}::Deliveries {{\n        &self.rn_deliveries\n    }}\n}}\n"
    );
    // The trait.
    rust_doc(out, &service.doc, "");
    // A service reachable from any thread must be `Send`; one whose every
    // method is owner-affine need not be (it may hold a component tree).
    let bound = if owner_only(service) { "'static" } else { "::core::marker::Send + 'static" };
    let _ = writeln!(out, "{NAMING}\npub trait {name}: {bound} {{");
    let _ = writeln!(
        out,
        "    /// Creates an instance.\n    fn new({}) -> Self\n    where\n        Self: ::core::marker::Sized;",
        rust_params(&service.constructor).join(", ")
    );
    for method in &service.methods {
        rust_doc(out, &method.doc, "    ");
        let receiver = match method.receiver {
            Receiver::Shared => "&self",
            Receiver::Exclusive => "&mut self",
        };
        let mut params = rust_params(&method.params);
        if method.receiver == Receiver::Exclusive {
            params.push(format!("rn_events: &{name}Events"));
        }
        let returns =
            method.returns.map(|ty| format!(" -> {}", rust_return(ty))).unwrap_or_default();
        let comma = if params.is_empty() { "" } else { ", " };
        let _ = writeln!(
            out,
            "    fn {}({receiver}{comma}{}){returns};",
            method.name,
            params.join(", ")
        );
    }
    let _ = writeln!(out, "}}\n");
    let _ = writeln!(
        out,
        "#[doc(hidden)]\n{NAMING}\npub struct {name}Instance<T> {{\n    pub value: T,\n    pub events: {name}Events,\n}}\n"
    );
}

fn rust_service_shims(out: &mut String, idl: &Idl, service: &Service, attributes: &str) {
    let name = &service.name;
    let ty = format!("${}", name.to_ascii_lowercase());
    let table =
        format!("RN_{}_{}_INSTANCES", idl.library.to_ascii_uppercase(), name.to_ascii_uppercase());
    let kind = if owner_only(service) { "OwnerTable" } else { "HandleTable" };
    let status = "::core::primitive::i32";
    let _ = writeln!(
        out,
        "        static {table}: {RUNTIME}::{kind}<{name}Instance<{ty}>> =\n            {RUNTIME}::{kind}::new();\n"
    );
    // Constructor.
    let mut params: Vec<String> = service
        .constructor
        .iter()
        .map(|param| format!("{}: {}", arg(param), rust_ffi(param.ty)))
        .collect();
    params.push("rn_out: *mut ::core::primitive::u64".to_owned());
    let arguments: Vec<String> = service.constructor.iter().map(arg).collect();
    let _ = writeln!(
        out,
        "{attributes}\n        pub unsafe extern \"C\" fn {}({}) -> {status} {{\n            {RUNTIME}::guard(|| {{\n{}                let rn_value = <{ty} as {name}>::new({});\n                let rn_events = <{name}Events as ::core::default::Default>::default();\n                let rn_deliveries = ::core::clone::Clone::clone(rn_events.rn_deliveries());\n                let rn_handle = {table}.insert({name}Instance {{ value: rn_value, events: rn_events }}, &rn_deliveries);\n                // SAFETY: the header's contract: `rn_out` is valid for one handle.\n                unsafe {{ {RUNTIME}::write(rn_out, rn_handle) }}\n            }})\n        }}\n",
        symbol(idl, service, "new"),
        params.join(", "),
        rust_prologue(&service.constructor),
        arguments.join(", ")
    );
    // Free.
    let _ = writeln!(
        out,
        "{attributes}\n        pub extern \"C\" fn {}(rn_this: ::core::primitive::u64) -> {status} {{\n            {RUNTIME}::guard(|| {table}.remove(rn_this))\n        }}\n",
        symbol(idl, service, "free")
    );
    // Methods: the call, then the events it raised, with the instance back
    // in its slot — each delivered only if its callback is still registered
    // and the instance not freed by an earlier one (L5-F20).
    for method in &service.methods {
        let mut params = vec!["rn_this: ::core::primitive::u64".to_owned()];
        params.extend(
            method.params.iter().map(|param| format!("{}: {}", arg(param), rust_ffi(param.ty))),
        );
        if let Some(ty) = method.returns {
            params.push(format!("rn_out: {}", rust_ffi_out(ty)));
        }
        let affinity = match method.threading {
            Threading::Owner => "Owner",
            Threading::Any => "Any",
        };
        let mut arguments: Vec<String> = vec!["rn_value".to_owned()];
        arguments.extend(method.params.iter().map(arg));
        if method.receiver == Receiver::Exclusive {
            arguments.push("rn_events".to_owned());
        }
        let result = if method.returns.is_some() { "rn_result" } else { "()" };
        let call = format!(
            "                let ({result}, rn_raised) = {table}.with(rn_this, {RUNTIME}::Affinity::{affinity}, |rn_instance| {{\n                    let {name}Instance {{ value: rn_value, events: rn_events }} = rn_instance;\n                    let rn_result = <{ty} as {name}>::{}({});\n                    (rn_result, rn_events.rn_take_raised())\n                }})?;\n                for rn_raised in rn_raised {{\n                    rn_raised.deliver();\n                }}",
            method.name,
            arguments.join(", ")
        );
        let finish = match method.returns {
            None => format!("{call}\n                ::core::result::Result::Ok(())"),
            Some(ty) => {
                let convert = match ty {
                    Type::Bool => "::core::convert::From::from(rn_result)".to_owned(),
                    Type::String => format!("{RUNTIME}::owned_string(&rn_result)"),
                    _ => "rn_result".to_owned(),
                };
                format!(
                    "{call}\n                // SAFETY: the header's contract: `rn_out` is valid for one result.\n                unsafe {{ {RUNTIME}::write(rn_out, {convert}) }}"
                )
            }
        };
        let _ = writeln!(
            out,
            "{attributes}\n        pub unsafe extern \"C\" fn {}({}) -> {status} {{\n            {RUNTIME}::guard(|| {{\n{}{finish}\n            }})\n        }}\n",
            symbol(idl, service, &method.name),
            params.join(", "),
            rust_prologue(&method.params)
        );
    }
    // Event registration and removal.
    for event in &service.events {
        let callback = format!("{name}{}Fn", pascal(&event.name));
        let field = &event.name;
        let prologue = format!(
            "            {RUNTIME}::guard(|| {{\n                let rn_callback = rn_callback.ok_or_else(|| {{\n                    {RUNTIME}::fail({RUNTIME}::status::INVALID_ARGUMENT, \"the callback is null\")\n                }})?;\n                let rn_context = rn_context as ::core::primitive::usize;"
        );
        let _ = writeln!(
            out,
            "{attributes}\n        pub extern \"C\" fn {on}(rn_this: ::core::primitive::u64, rn_callback: ::core::option::Option<{callback}>, rn_context: *mut ::core::ffi::c_void) -> {status} {{\n{prologue}\n                {table}.with(rn_this, {RUNTIME}::Affinity::Owner, |rn_instance| {{\n                    let rn_registration = rn_instance.events.rn_deliveries().register(\"{field}\");\n                    rn_instance.events.{field}.push((rn_callback, rn_context, rn_registration));\n                }})\n            }})\n        }}\n\n{attributes}\n        pub extern \"C\" fn {off}(rn_this: ::core::primitive::u64, rn_callback: ::core::option::Option<{callback}>, rn_context: *mut ::core::ffi::c_void) -> {status} {{\n{prologue}\n                let rn_removed = {table}.with(rn_this, {RUNTIME}::Affinity::Owner, |rn_instance| {{\n                    let mut rn_removed = ::std::vec::Vec::new();\n                    // An event raised before this, not yet delivered, is not delivered.\n                    rn_instance.events.{field}.retain(|(rn_registered, rn_with, rn_registration)| {{\n                        let rn_keep = *rn_registered as ::core::primitive::usize != rn_callback as ::core::primitive::usize\n                            || *rn_with != rn_context;\n                        if !rn_keep {{\n                            rn_registration.end();\n                            rn_removed.push(::core::clone::Clone::clone(rn_registration));\n                        }}\n                        rn_keep\n                    }});\n                    rn_removed\n                }})?;\n                if rn_removed.is_empty() {{\n                    return ::core::result::Result::Err({RUNTIME}::fail({RUNTIME}::status::INVALID_ARGUMENT, \"that callback is not registered\"));\n                }}\n                // The instance is free again: the callback may be waiting for it.\n                for rn_registration in &rn_removed {{\n                    rn_registration.wait();\n                }}\n                ::core::result::Result::Ok(())\n            }})\n        }}\n",
            on = symbol(idl, service, &format!("on_{}", event.name)),
            off = symbol(idl, service, &format!("off_{}", event.name)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idl::parse_idl;

    const COUNTER: &str = "library counter;\nservice Counter {\n    new(start: u32);\n    fn increment(&mut self) -> u32;\n    fn name(&self) -> string;\n    fn rename(&mut self, name: string);\n    event changed(value: u32);\n}\n";

    #[test]
    fn the_c_header_declares_the_abi() {
        let header = c(&parse_idl(COUNTER).unwrap());
        for declaration in [
            "int32_t rn_counter_Counter_new(uint32_t rn_arg_start, rn_counter_Counter* rn_out);",
            "int32_t rn_counter_Counter_name(rn_counter_Counter rn_self, char** rn_out);",
            "typedef void (*rn_counter_Counter_changed_fn)(void* rn_context, uint32_t rn_arg_value);",
            "void rn_counter_string_free(char* rn_value);",
            "#define RN_COUNTER_TIMED_OUT 7",
            "#ifndef RN_COUNTER_H",
        ] {
            assert!(header.contains(declaration), "{declaration}\n{header}");
        }
        // R10: an event runs on the raising thread, not the owner's.
        assert!(header.contains("runs on the thread whose call\n   raised the event"), "{header}");
    }

    /// RR1-1: two libraries in one process declare no C name in common: a
    /// library name has no `_` and no upper case, so it is exactly the part
    /// after `rn_` and before the next `_`. (Before, `a_b` + `X` and `a` +
    /// `b_X` both declared `a_b_X_new`, and `a` and `A` both `A_OK`.)
    #[test]
    fn two_libraries_declare_no_name_in_common() {
        let names = |source: &str| -> std::collections::BTreeSet<String> {
            c(&parse_idl(source).unwrap())
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .filter(|word| word.starts_with("rn_") || word.starts_with("RN_"))
                .filter(|word| {
                    !word.starts_with("rn_arg_")
                        && !["rn_self", "rn_out", "rn_value", "rn_context", "rn_callback"]
                            .contains(word)
                })
                .map(str::to_owned)
                .collect()
        };
        for (one, other) in [
            (
                "library a;\nservice b_X {\n    new();\n}\n",
                "library ab;\nservice X {\n    new();\n}\n",
            ),
            (
                "library a;\nservice S {\n    new();\n}\n",
                "library ab;\nservice S {\n    new();\n}\n",
            ),
        ] {
            let (one, other) = (names(one), names(other));
            assert!(one.len() > 5, "{one:?}");
            let common: Vec<_> = one.intersection(&other).collect();
            assert!(common.is_empty(), "both declare {common:?}");
        }
    }

    /// RR1-1: every C name starts with the generated code's own prefix, so
    /// a library and a service cannot spell a platform macro or typedef.
    #[test]
    fn a_library_and_a_service_cannot_spell_a_platform_name() {
        let header = c(&parse_idl(
            "library int8;\nservice t [thread = any] {\n    new();\n    fn f(&self);\n}\n",
        )
        .unwrap());
        for declaration in [
            "typedef uint64_t rn_int8_t;",
            "int32_t rn_int8_t_f(rn_int8_t rn_self);",
            "#define RN_INT8_OK 0",
        ] {
            assert!(header.contains(declaration), "{declaration}\n{header}");
        }
        assert!(!header.contains(" int8_t"), "{header}");
        // An any-thread free can wait out the limit and leave the instance.
        assert!(
            header.contains("returns RN_INT8_TIMED_OUT and the instance\n   stays"),
            "{header}"
        );
    }

    #[test]
    fn csharp_wraps_each_service() {
        let bindings = csharp(&parse_idl(COUNTER).unwrap());
        for member in [
            "public sealed class Counter : global::System.IDisposable",
            "public uint Increment()",
            "public void Rename(string @name)",
            "public global::System.IDisposable OnChanged(global::System.Action<uint> rn_handler)",
        ] {
            assert!(bindings.contains(member), "{member}\n{bindings}");
        }
        assert!(!bindings.contains("using "), "every type is named by its full path");
        // A handler that disposes while `free` waits for it finds no handle.
        let (_, dispose) = bindings.split_once("ulong rn_freed = rn_handle;").unwrap();
        let at = |text: &str| dispose.find(text).unwrap_or_else(|| panic!("{text}\n{dispose}"));
        let (forgotten, freed) = (at("rn_handle = 0;"), at("Counter_free(rn_freed)"));
        assert!(forgotten < freed && freed < at("catch { rn_handle = rn_freed; throw; }"));
        // R7: every call through the handle keeps the wrapper alive until
        // it returns: three methods, and `on` and `off`.
        assert_eq!(bindings.matches("global::System.GC.KeepAlive(this);").count(), 5, "{bindings}");
    }

    #[test]
    fn rust_writes_a_trait_and_an_export_macro() {
        let shims = rust(&parse_idl(COUNTER).unwrap());
        for item in [
            "pub trait Counter: 'static {",
            "fn new(rn_arg_start: ::core::primitive::u32) -> Self",
            "runtime::OwnerTable<CounterInstance<$counter>>",
            "static RN_COUNTER_COUNTER_INSTANCES",
            "fn increment(&mut self, rn_events: &CounterEvents) -> ::core::primitive::u32;",
            "macro_rules! export_counter",
            "rn_raised.deliver();",
        ] {
            assert!(shims.contains(item), "{item}\n{shims}");
        }
    }

    // L5-F24: no documentation can end a comment or be read as markup, and
    // what would (a line or paragraph separator, a control character, a
    // bidi control) never reaches a generator.
    #[test]
    fn documentation_is_escaped_for_each_language() {
        let idl = parse_idl(
            "library docs;\n/// Reads src/**/*.rs & <T> [link] `code` /* \\\nservice Docs {\n    new();\n}\n",
        )
        .unwrap();
        let header = c(&idl);
        let comment = header.lines().find(|line| line.contains("src/")).unwrap();
        assert_eq!(comment.matches("*/").count(), 1, "{comment}");
        assert!(comment.ends_with(" */") && !comment.contains("/*  "), "{comment}");
        assert_eq!(comment.matches("/*").count(), 1, "{comment}");
        let bindings = csharp(&idl);
        assert!(
            bindings.contains("<summary>Reads src/**/*.rs &amp; &lt;T&gt; [link]"),
            "{bindings}"
        );
        let shims = rust(&idl);
        assert!(shims.contains(r"/// Reads src/**/*.rs & \<T\> \[link\] `code` /* \\"), "{shims}");
        for c in ['\r', '\u{85}', '\u{2028}', '\u{2029}', '\u{0}', '\u{1b}', '\u{202e}'] {
            let source = format!(
                "library docs;\nservice Docs {{\n    new();\n    /// x{c}public static int Injected = 1; //\n    fn m(&self);\n}}\n"
            );
            assert!(parse_idl(&source).is_err(), "{c:?} reached a generator");
        }
    }
}
