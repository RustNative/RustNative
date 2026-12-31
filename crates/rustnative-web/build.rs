//! Ships the browser runtime without what only its readers need: lines that
//! are wholly a comment, blank lines, leading indentation, and the types
//! `src/runtime/jsconfig.json`'s check reads (`/** @type {..} */ ` before a
//! parameter or a parenthesis). The route's script budget
//! (`budgets/web.toml`) counts these bytes.
//!
//! No line break of the code goes, so no two lines join and
//! automatic semicolon insertion sees the same line breaks. A comment after
//! code stays. A template literal that spans lines is kept as written: a
//! line with an odd number of backticks opens one and the next such line
//! closes it (the runtime writes no backtick inside a string or a regular
//! expression). A `//@`, `//#`, `@license` or `@preserve` line stays.
//! `tests/runtime_text.rs` checks the result.
//!
//! It also works out the hash that names the files (`runtime::hash`). Every
//! page carries it, and on the edge each request is a process of its own: there
//! it would be worked out for each page.

use std::io::{Error, Result};
use std::path::Path;

/// The parts of the runtime, whose names carry one hash of them all.
const NAMED_TOGETHER: [&str; 4] = ["rn.js", "rn-live.js", "rn-wasm.js", "rn-inspect.js"];

fn main() -> Result<()> {
    let out = std::env::var_os("OUT_DIR").ok_or_else(|| Error::other("no OUT_DIR"))?;
    let mut named = String::new();
    for name in NAMED_TOGETHER.into_iter().chain(["rebuild.js", "sw.js"]) {
        let source = format!("src/runtime/{name}");
        println!("cargo:rerun-if-changed={source}");
        let text = strip(&std::fs::read_to_string(&source)?)?;
        if NAMED_TOGETHER.contains(&name) {
            named.push_str(&text);
        }
        std::fs::write(Path::new(&out).join(name), text)?;
    }
    println!("cargo:rustc-env=RN_RUNTIME_HASH={}", rustnative_style::web::class_name("", &named));
    Ok(())
}

fn strip(text: &str) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut template = false;
    let mut comment = false;
    for line in text.lines() {
        let odd = line.matches('`').count() % 2 == 1;
        if template {
            out.push_str(line);
            out.push('\n');
            template = !odd;
            continue;
        }
        let mut code = line.trim_start().to_owned();
        if comment {
            if let Some((_, after)) = code.split_once("*/") {
                if !after.trim().is_empty() {
                    return Err(Error::other(format!("code after a block comment: {line}")));
                }
                comment = false;
            }
            continue;
        }
        if code.is_empty() {
            continue;
        }
        if let Some(rest) = code.strip_prefix("//") {
            let kept = rest.starts_with(['#', '@'])
                || rest.contains("@license")
                || rest.contains("@preserve");
            if !kept {
                continue;
            }
        } else if code.starts_with("/*") && !code.contains("*/") {
            comment = true;
            continue;
        } else if code.starts_with("/** @") && code.find("*/") == Some(code.trim_end().len() - 2) {
            continue;
        }
        while let Some(start) = code.find("/** @type {") {
            let Some(length) = code.get(start..).and_then(|rest| rest.find("*/ ")) else {
                return Err(Error::other(format!("a type with no code after it: {line}")));
            };
            code.replace_range(start..start + length + 3, "");
        }
        out.push_str(&code);
        out.push('\n');
        template = odd && !code.starts_with("//");
    }
    if template || comment {
        return Err(Error::other("a template literal or block comment never closes"));
    }
    Ok(out)
}
