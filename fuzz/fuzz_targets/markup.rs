//! The markup parser over whatever Rust tokens the text makes
//! (`rustnative_markup::parse_markup`), its lowering, and the `.rsx` file
//! compiler on the text itself.
#![no_main]
use std::path::PathBuf;

use libfuzzer_sys::fuzz_target;
use rustnative_markup::{CompileOptions, compile, lower, parse_markup};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(tokens) = syn::parse_str::<proc_macro2::TokenStream>(text) {
        if let Ok(markup) = parse_markup(tokens) {
            let _ = lower(&markup);
        }
    }
    let options = CompileOptions {
        source_path: PathBuf::from("src/view.rsx"),
        src_root: PathBuf::from("src"),
        wrapper: None,
    };
    let _ = compile(text, &options);
});
