//! Gives this crate's own tests the process's main thread.
//!
//! `AppKit` works on that thread alone, and Rust's test harness runs each test
//! on a thread of its own. So the test binary starts at a function of the
//! tests (`appkit::testing::rustnative_macos_test_entry`), which runs the
//! harness beside it and then does on the main thread what the tests send
//! there. Nothing but this crate's unit tests is linked this way: a crate that
//! depends on it is not told, and it has no documentation tests, which would
//! be (`Cargo.toml`, `doctest`).

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo::rustc-link-arg=-Wl,-e,_rustnative_macos_test_entry");
    }
}
