// Ratchet canary: library code around test-only items of every layout. Only
// the test-only items themselves may be skipped; each pattern marked
// "counted" below is library code and must be counted (see `EXPECTED` in
// count.py). Never compiled.

// A one-line test-only module, then library code. Its file
// (`layouts/declared.rs`) is test code too.
#[cfg(test)]
mod declared;

fn after_mod(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

// A test-only `use` with a brace group, then library code.
#[cfg(test)]
use std::{collections::HashMap, fmt::Write as _};

fn after_use(value: Result<u8, ()>) -> u8 {
    value.expect("counted: expect")
}

// A test-only function in the middle of the file, with braces and the
// patterns in strings, chars and comments inside it.
#[cfg(test)]
#[expect(dead_code, reason = "hidden with the function it belongs to")]
fn helper() -> u8 {
    let brace = "} unsafe {";
    let close = '}';
    /* } */
    // }
    let _ = brace;
    Some(1).unwrap()
}

fn after_fn() {
    let _ = std::fs::remove_file("y"); // counted: let_ignore
    drop(std::panic::catch_unwind(|| ())); // counted: raw_catch
}

// An indented module under a compound test cfg, inside library code.
mod outer {
    #[cfg(all(test, feature = "canary"))]
    mod inner {
        fn hidden() -> u8 {
            Some(1).unwrap()
        }
    }

    pub fn after_inner() {
        unreachable!() // counted: panic
    }
}

// `not(test)` is library code.
#[cfg(not(test))]
fn real(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

// A bare allow inside `cfg_attr`: counted as an allow and a bare one.
#[cfg_attr(not(unix), allow(dead_code))]
fn conditional() {}

#[expect(dead_code, reason = "counted: expect_attr")]
fn shown() {
    // SAFETY: canary.
    unsafe {} // counted
}

// Test-only elements that end at a `,` or at their enclosing brace: a
// field, a variant, a match arm and a tail expression. Only the element is
// cut; the library code after each is counted.
struct Fields {
    #[cfg(test)]
    probe: u8,
    real: u8,
}

fn after_field(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

enum Variants {
    #[cfg(test)]
    Probe,
    Real,
}

fn after_variant(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

fn arms(value: u8) -> u8 {
    match value {
        #[cfg(test)]
        0 => Some(1).unwrap(),
        _ => 2,
    }
}

fn after_arm(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

fn tail() {
    #[cfg(test)]
    record(Some(1).unwrap())
}

fn after_tail(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

// A feature whose name holds the word: library code, not `cfg(test)`.
#[cfg(all(feature = "test-utils", unix))]
fn utilities(value: Result<u8, ()>) -> u8 {
    value.expect("counted: expect")
}

// Generics whose closing `>` stands alone on its line, as rustfmt lays out a
// long one, and a `<` that is a comparison: only the test-only element is
// cut; the library code after each is counted.
#[cfg(test)]
type Table = std::collections::HashMap<
    u8,
    u8,
>;

fn after_alias(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}

fn after_turbofish_let(items: Vec<(u8, u8)>, value: Option<u8>) -> u8 {
    #[cfg(test)]
    let table = items.into_iter().collect::<
        std::collections::HashMap<u8, u8>,
    >();
    value.unwrap() // counted: unwrap
}

fn after_turbofish_arm(key: u8, value: Option<u8>) -> u8 {
    match key {
        #[cfg(test)]
        0 => [1u8].into_iter().sum::<
            u8,
        >(),
        _ => value.unwrap(), // counted: unwrap
    }
}

#[rustfmt::skip]
#[cfg(test)]
const LESS: bool = 1<2;

fn after_comparison(value: Option<u8>) -> u8 {
    value.unwrap() // counted: unwrap
}
