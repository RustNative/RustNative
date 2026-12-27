//! `#[kani::proof]` for the stand-in beside this file: the function as it is.
extern crate proc_macro;

#[proc_macro_attribute]
pub fn proof(_: proc_macro::TokenStream, item: proc_macro::TokenStream) -> proc_macro::TokenStream {
    item
}
