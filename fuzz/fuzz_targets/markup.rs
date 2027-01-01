//! The markup parser over whatever Rust tokens the text makes
//! (`rustnative_markup::parse_markup`), its lowering, and the `.rsx` file
//! compiler on the text itself.
#![no_main]
use std::path::PathBuf;

use libfuzzer_sys::fuzz_target;
use rustnative_markup::{CompileOptions, compile, lower, parse_markup};

/// Under `--cfg fuzzing`, which `cargo fuzz` sets unless told not to, every
/// position is 0, and nothing here would cut a text at a place in it.
fn has_positions() {
    let mut tokens = "a b".parse::<proc_macro2::TokenStream>().expect("lexes").into_iter();
    let second = tokens.nth(1).expect("two tokens").span().byte_range();
    assert_eq!(second, 2..3, "no positions: `cargo fuzz run --no-cfg-fuzzing`");
}

fuzz_target!(init: has_positions(), |data: &[u8]| {
    // `proc_macro2` keeps each text a thread has read, for its positions.
    proc_macro2::extra::invalidate_current_thread_spans();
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
