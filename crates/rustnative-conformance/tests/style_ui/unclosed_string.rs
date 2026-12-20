use rustnative_core::styles;

// An open quote is an error, not the rest of the block (`L1-F5`).
fn main() {
    let _ = styles!("font-family: Foo's; color: red");
    let _ = styles!("font-family: \"unterminated; color: red");
}
