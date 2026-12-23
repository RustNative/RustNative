use rustnative_core::styles;

// Anything left unbalanced is an error, not the rest of the block (`L1-F5`),
// and a family name's escape is refused rather than kept with its backslash.
fn main() {
    let _ = styles!("font-family: Foo's; color: red");
    let _ = styles!("font-family: \"unterminated; color: red");
    let _ = styles!("font-family: Foo(; color: #f00");
    let _ = styles!(r"font-family: Foo\'s; color: #f00");
    let _ = styles!(r"font-family: A\; color: #f00");
    // Two problems in one block are both reported, and nothing else.
    let _ = styles!("colr: red; padding-top: x");
}
