//! The client subset, generated (plan task 5.2, indicators L7.4, L7.9 and
//! L7.13; L7-F4): a proptest strategy writes programs in the subset —
//! integer arithmetic at every width's boundaries (64-bit ones past 2⁵³),
//! division and remainder by zero and of negatives, float-to-integer casts,
//! strings with non-ASCII, combining and astral characters, nested control
//! flow, operands with side effects next to reads of the same place, `move`
//! closures over mutated locals, struct update, and format flags. Each
//! program is translated by `rustnative_webgen`; the Rust it rewrites is
//! compiled with `rustc` (with `rustnative_web::client::rt`, the checked
//! arithmetic it calls), with overflow checks and without them, and run
//! natively, and the JavaScript it generates runs in Node with the browser
//! runtime. The three results — the value, or the panic's message — must be
//! equal, and a program the subset refuses is
//! a failure too (the generator writes only what the subset documents).
//!
//! What the generated programs hold the translator to: evaluation order of
//! operands with side effects (L7-F20), `move` closures copying what they
//! capture (L7-F21), saturating float casts, integer `clamp` and an empty
//! float sum (L7-F22, L7-F28), fields before `..base` (L7-F29), and the
//! string, format, and overflow details of L7-F12 (`replace("")`, `lines`,
//! `{:#010x}`, `{:+}` of NaN, `pow`, `step_by`, `Debug` of combining
//! characters). Against b6d779b, 55 of the first 256 programs disagreed.
//!
//! `RUSTNATIVE_SUBSET_CASES` sets the number of programs (256 by default;
//! `nightly.yml` runs 10 000) and `RUSTNATIVE_SUBSET_SEED` the seed, which a
//! failure prints. Node is found as `tests/client_subset.rs` finds it
//! (`RUSTNATIVE_NODE`, then `PATH`); CI sets `RUSTNATIVE_NODE_REQUIRED`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    reason = "a generator and harness: a failed expectation is the test failing"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use quote::ToTokens;
use serde_json::{Value, json};

#[path = "client_subset/rows.rs"]
mod rows;

// ------------------------------------------------------------ programs ----

/// The integer types the programs compute with, and the variable of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum K {
    I32,
    I64,
    U8,
    Usize,
}

impl K {
    const fn name(self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::U8 => "u8",
            Self::Usize => "usize",
        }
    }
    const fn var(self) -> &'static str {
        match self {
            Self::I32 => "a",
            Self::I64 => "b",
            Self::U8 => "c",
            Self::Usize => "n",
        }
    }
    const fn signed(self) -> bool {
        matches!(self, Self::I32 | Self::I64)
    }
    #[rustfmt::skip]
    fn literals(self) -> &'static [&'static str] {
        match self {
            Self::I32 => &[
                "0", "1", "-1", "7", "-7", "2", "3", "-3", "10", "100", "46341", "65536",
                "2147483647", "-2147483648", "2147483646", "-2147483647",
            ],
            Self::I64 => &[
                "0", "1", "-1", "7", "-7", "3", "4294967296", "2147483648", "3037000499",
                "9007199254740991", "-9007199254740991", "9007199254740990", "94906265",
            ],
            Self::U8 => &["0", "1", "2", "7", "16", "128", "254", "255"],
            Self::Usize => &["0", "1", "2", "3", "5", "4294967295", "9007199254740991"],
        }
    }
}

const INTS: [K; 4] = [K::I32, K::I64, K::U8, K::Usize];

const STRINGS: &[&str] = &[
    "",
    "abc",
    "a",
    "héllo wörld",
    "e\u{301}",
    "😀x",
    "日本語",
    " a b ",
    "a\r\nb\n",
    "ß",
    "İ",
    "Ab😀ß",
    "ffi",
    "aaa",
];

const FLOATS: &[&str] = &[
    "0.0",
    "-0.0",
    "1.5",
    "-1.5",
    "2.0",
    "0.5",
    "2.5",
    "-2.5",
    "300.0",
    "-1.0",
    "3e9",
    "1e20",
    "255.5",
    "0.1",
    "1e300",
    "-3e9",
    "9007199254740993.0",
    "1.0e-7",
];

fn pick(items: &'static [&'static str]) -> BoxedStrategy<String> {
    proptest::sample::select(items).prop_map(str::to_owned).boxed()
}

fn int_literal(kind: K) -> BoxedStrategy<String> {
    let name = kind.name();
    prop_oneof![
        // `-7i32.abs()` is `-(7i32.abs())`, which the translator must keep;
        // but `-2147483648i32.abs()` negates an out-of-range literal, a
        // compile error in Rust (`overflowing_literals`), so it is wrapped.
        4 => pick(kind.literals()).prop_map(move |digits| {
            if digits == "-2147483648" { format!("({digits}{name})") } else { format!("{digits}{name}") }
        }),
        1 => (0_u8..=50).prop_map(move |value| format!("{value}{name}")),
    ]
    .boxed()
}

fn string_literal() -> BoxedStrategy<String> {
    pick(STRINGS).prop_map(|text| format!("{text:?}")).boxed()
}

/// An expression of integer type `kind`.
fn int(kind: K, depth: u32) -> BoxedStrategy<String> {
    let name = kind.name();
    let leaf = prop_oneof![int_literal(kind), Just(kind.var().to_owned())].boxed();
    if depth == 0 {
        return leaf;
    }
    let sub = move || int(kind, depth - 1);
    let mut options: Vec<(u32, BoxedStrategy<String>)> = vec![
        (3, leaf),
        (
            6,
            (sub(), proptest::sample::select(&["+", "-", "*", "/", "%"][..]), sub())
                .prop_map(|(left, op, right)| format!("({left} {op} {right})"))
                .boxed(),
        ),
        (
            2,
            (proptest::sample::select(&INTS[..]), any::<u32>())
                .prop_flat_map(move |(from, _)| int(from, depth - 1))
                .prop_map(move |from| format!("({from} as {name})"))
                .boxed(),
        ),
        (2, float(depth - 1).prop_map(move |value| format!("({value} as {name})")).boxed()),
        (1, (sub(), sub()).prop_map(|(a, b)| format!("{a}.min({b})")).boxed()),
        (1, (sub(), sub()).prop_map(|(a, b)| format!("{a}.max({b})")).boxed()),
        (1, (sub(), sub(), sub()).prop_map(|(a, lo, hi)| format!("{a}.clamp({lo}, {hi})")).boxed()),
        (1, (sub(), 0_u32..40).prop_map(|(a, e)| format!("{a}.pow({e})")).boxed()),
        (1, (sub(), sub()).prop_map(|(a, b)| format!("{a}.saturating_sub({b})")).boxed()),
        (
            1,
            (sub(), sub(), sub())
                .prop_map(|(a, b, c)| format!("{a}.checked_div({b}).unwrap_or({c})"))
                .boxed(),
        ),
        (
            2,
            (bool_(depth - 1), sub(), sub())
                .prop_map(|(c, t, e)| format!("(if {c} {{ {t} }} else {{ {e} }})"))
                .boxed(),
        ),
        (
            1,
            (sub(), sub())
                .prop_map(|(value, then)| format!("{{ let t = {value}; t + {then} }}"))
                .boxed(),
        ),
    ];
    // Operands and arguments whose integer type Rust infers from the
    // other operand, the receiver or the result: an unsuffixed literal, an
    // untyped `let`, a block, an `if` (U40 re-review 2, N2).
    let op = || proptest::sample::select(&["+", "-", "*", "/", "%"][..]);
    options.extend([
        (1, (sub(), op(), 0_u8..=50).prop_map(|(a, op, d)| format!("({a} {op} {d})")).boxed()),
        (
            1,
            (sub(), op(), 0_u8..=50)
                .prop_map(|(a, op, d)| format!("{{ let d = {d}; ({a} {op} d) }}"))
                .boxed(),
        ),
        (
            1,
            (sub(), 0_u8..=50, 1_u8..=9)
                .prop_map(|(a, d, e)| format!("{{ let d = {d}; let e = d % {e}; ({a} + e / 1) }}"))
                .boxed(),
        ),
        (
            1,
            (0_u8..=50, 1_u8..=9, 0_u8..=50)
                .prop_map(move |(a, b, c)| format!("{{ let y: {name} = {a} % {b} / 1 + {c}; y }}"))
                .boxed(),
        ),
        (
            1,
            (sub(), 0_u8..=50)
                .prop_map(|(a, d)| format!("{{ let d = {d}; ({a}).saturating_sub(d) }}"))
                .boxed(),
        ),
        (
            1,
            (sub(), bool_(depth - 1), 0_u8..=50, 0_u8..=50)
                .prop_map(|(a, c, t, e)| {
                    format!("{a}.saturating_add(if {c} {{ {t} }} else {{ {e} }})")
                })
                .boxed(),
        ),
        (
            1,
            (sub(), 0_u8..=50, sub())
                .prop_map(|(a, d, b)| format!("{a}.checked_sub({{ {d} }}).unwrap_or({b})"))
                .boxed(),
        ),
        (
            1,
            (sub(), 0_u8..=50, sub())
                .prop_map(|(a, d, b)| {
                    format!("{{ let t = (1, {d}); ({a}).checked_mul(t.1).unwrap_or({b}) }}")
                })
                .boxed(),
        ),
    ]);
    if !kind.signed() {
        options.push((
            1,
            (sub(), 0_u8..=50).prop_map(|(a, d)| format!("{a}.abs_diff({{ {d} }})")).boxed(),
        ));
    }
    if kind.signed() {
        options.push((
            1,
            (sub(), 1_u8..=50).prop_map(|(a, d)| format!("{{ let d = -{d}; ({a} * d) }}")).boxed(),
        ));
        options.push((1, sub().prop_map(|a| format!("(-{a})")).boxed()));
        options.push((1, sub().prop_map(|a| format!("{a}.abs()")).boxed()));
        options.push((1, (sub(), sub()).prop_map(|(a, b)| format!("{a}.rem_euclid({b})")).boxed()));
    }
    match kind {
        K::I32 => {
            // Side effects on `v`, `a` and `w`, next to reads of them.
            options.push((2, sub().prop_map(|e| format!("v.pop().unwrap_or({e})")).boxed()));
            options.push((
                2,
                sub()
                    .prop_map(|e| format!("(match v.pop() {{ Some(t) => t, None => {e} }})"))
                    .boxed(),
            ));
            options.push((
                1,
                sub()
                    .prop_map(|e| format!("(if let Some(t) = v.pop() {{ t }} else {{ {e} }})"))
                    .boxed(),
            ));
            options.push((2, sub().prop_map(|e| format!("{{ a = {e}; a }}")).boxed()));
            options.push((1, sub().prop_map(|e| format!("w.v.pop().unwrap_or({e})")).boxed()));
            options.push((1, Just("w.n".to_owned()).boxed()));
            options.push((1, Just("w.m".to_owned()).boxed()));
            options.push((
                2,
                (sub(), sub())
                    .prop_map(|(later, arg)| {
                        format!("{{ let f = move |y: i32| a + y; a = {later}; f({arg}) }}")
                    })
                    .boxed(),
            ));
            options.push((1, Just("v.iter().sum::<i32>()".to_owned()).boxed()));
            options.push((
                1,
                sub().prop_map(|e| format!("{{ let d = {e}; v.iter().take(1).map(|t| 100 / (t - d)).sum::<i32>() }}"))
                    .boxed(),
            ));
            options.push((
                1,
                Just("v.iter().copied().fold(0i32, |acc, t| acc + t)".to_owned()).boxed(),
            ));
            // Copy structs, arrays, enums and `&mut` (L7-F12).
            for leaf in ["p.x", "p.total()", "q.y", "arr[n % 3]", "l.code()"] {
                options.push((1, Just(leaf.to_owned()).boxed()));
            }
            options.push((
                1,
                sub().prop_map(|e| format!("{{ let mut k = {e}; inc(&mut k, 1); k }}")).boxed(),
            ));
            options.push((
                1,
                sub().prop_map(|e| format!("{{ let t = {e}; let r = &mut a; *r = t; a }}")).boxed(),
            ));
            options.push((
                1,
                sub()
                    .prop_map(|e| format!("{{ let t = {e}; let mut q2 = p; q2.x = t; p.x }}"))
                    .boxed(),
            ));
            options.push((
                1,
                sub()
                    .prop_map(|e| format!("{{ let t = {e}; let mut u = arr; u[0] = t; arr[0] }}"))
                    .boxed(),
            ));
            // Lazy iterator chains whose closures have side effects: what
            // runs, and in which order, is part of the result.
            for chain in [
                "{ let mut hits = 0i32; let t = v.iter().map(|e| { hits += 1; *e }).find(|e| *e > 1).unwrap_or(0); t % 1000 + hits }",
                "{ let mut log = 0i32; let k: i32 = v.iter().map(|e| { log = log * 3 + 1; e % 7 }).rev().take(2).sum(); k * 100 + log % 100 }",
                "v.iter().skip(1).step_by(2).rev().map(|e| e % 9).fold(0i32, |acc, e| acc * 10 + e)",
                "(v.iter().chain(w.v.iter()).rev().position(|e| *e > 2).unwrap_or(9) as i32)",
                "v.iter().zip(w.v.iter()).map(|(x2, y2)| x2 % 10 - y2 % 10).sum::<i32>()",
                "(v.iter().filter(|e| **e > 0).count() as i32)",
                "v.iter().flat_map(|e| vec![*e % 3, 1]).sum::<i32>()",
                "v.iter().filter_map(|e| if *e > 0 { Some(e % 4) } else { None }).sum::<i32>()",
                "{ let mut seen = 0i32; let any = v.iter().map(|e| { seen += 1; *e }).any(|e| e < 0); if any { seen } else { -seen } }",
                "v.iter().enumerate().rev().map(|(i, e)| (i as i32) * 10 + e % 10).fold(0i32, |acc, e| acc % 1000 * 7 + e)",
                // Iterators bound before `zip`, through a `let`, a block,
                // `enumerate` and a `for` loop; a `map` on the argument's
                // side (U40 re-review 2, N3).
                "{ let mut hits = 0i32; let m = v.iter().filter(|e| { hits += 1; **e > 0 }); let k = m.zip(w.v.iter()).count() as i32; k * 100 + hits }",
                "{ let mut hits = 0i32; let k = { v.iter().filter(|e| { hits += 1; **e != 0 }) }.zip(w.v.iter()).count() as i32; k * 100 + hits }",
                "{ let m = v.iter().enumerate(); m.zip(w.v.iter()).map(|((i, x2), y2)| i as i32 + x2 % 10 - y2 % 10).sum::<i32>() }",
                "{ let mut t = 0i32; let m = w.v.iter().rev(); for (x2, y2) in v.iter().zip(m) { t = (t + x2 % 10 - y2 % 10) % 1000; } t }",
                "{ let mut hits = 0i32; let m = w.v.iter().map(|e| { hits += 1; e % 10 }); let k: i32 = v.iter().zip(m).map(|(x2, y2)| x2 % 10 + y2).sum(); k * 100 + hits }",
            ] {
                options.push((1, Just(chain.to_owned()).boxed()));
            }
        }
        K::I64 => {
            options.push((1, Just("v.iter().map(|t| *t as i64).sum::<i64>()".to_owned()).boxed()));
        }
        K::Usize => {
            options.push((2, Just("s.len()".to_owned()).boxed()));
            options.push((2, Just("s.chars().count()".to_owned()).boxed()));
            options.push((1, Just("v.len()".to_owned()).boxed()));
            options.push((1, Just("{ s.pop(); s.len() }".to_owned()).boxed()));
            options.push((1, Just("v.iter().step_by(n % 3).count()".to_owned()).boxed()));
            options.push((
                1,
                Just("(match s.pop() { Some(ch) => ch.len_utf8(), None => 0usize })".to_owned())
                    .boxed(),
            ));
            options.push((
                1,
                string(depth - 1)
                    .prop_map(|text| format!("{{ let t: String = {text}; t.len() }}"))
                    .boxed(),
            ));
        }
        K::U8 => {}
    }
    proptest::strategy::Union::new_weighted(options).boxed()
}

/// An `f64` expression.
fn float(depth: u32) -> BoxedStrategy<String> {
    let leaf =
        prop_oneof![pick(FLOATS).prop_map(|value| format!("{value}f64")), Just("x".to_owned())]
            .boxed();
    if depth == 0 {
        return leaf;
    }
    let sub = move || float(depth - 1);
    prop_oneof![
        3 => leaf,
        4 => (sub(), proptest::sample::select(&["+", "-", "*", "/"][..]), sub())
            .prop_map(|(l, op, r)| format!("({l} {op} {r})")),
        2 => (proptest::sample::select(&INTS[..]), any::<u32>())
            .prop_flat_map(move |(kind, _)| int(kind, depth - 1))
            .prop_map(|value| format!("({value} as f64)")),
        1 => (sub(), proptest::sample::select(&["round", "floor", "ceil", "trunc", "abs", "sqrt"][..]))
            .prop_map(|(value, method)| format!("{value}.{method}()")),
        1 => (sub(), sub()).prop_map(|(a, b)| format!("{a}.min({b})")),
        1 => (sub(), sub()).prop_map(|(a, b)| format!("{a}.max({b})")),
        1 => Just("f.iter().sum::<f64>()".to_owned()),
        1 => Just("f.pop().unwrap_or(-0.0)".to_owned()),
    ]
    .boxed()
}

/// A `String` expression (an owned value).
fn string(depth: u32) -> BoxedStrategy<String> {
    let leaf = prop_oneof![
        string_literal().prop_map(|text| format!("String::from({text})")),
        Just("s.clone()".to_owned()),
    ]
    .boxed();
    if depth == 0 {
        return leaf;
    }
    let sub = move || string(depth - 1);
    let int_flags = &[
        "{}", "{:>6}", "{:<5}", "{:^7}", "{:+}", "{:05}", "{:x}", "{:#x}", "{:#010x}", "{:#b}",
        "{:?}",
    ][..];
    let float_flags = &["{}", "{:.2}", "{:+.1}", "{:8.3}", "{:+}", "{:.0}"][..];
    let str_flags = &["{}", "{:>6}", "{:^7}", "{:-<5}", "{:?}"][..];
    prop_oneof![
        2 => leaf,
        1 => Just("s.to_uppercase()".to_owned()),
        1 => Just("s.to_lowercase()".to_owned()),
        1 => Just("s.trim().to_string()".to_owned()),
        1 => Just("s.chars().rev().collect::<String>()".to_owned()),
        1 => (string_literal(), string_literal()).prop_map(|(from, to)| format!("s.replace({from}, {to})")),
        1 => Just("s.lines().collect::<Vec<_>>().join(\"|\")".to_owned()),
        1 => (proptest::sample::select(&INTS[..]), any::<u32>())
            .prop_flat_map(move |(kind, _)| int(kind, depth - 1))
            .prop_map(|value| format!("({value}).to_string()")),
        2 => (proptest::sample::select(&INTS[..]), proptest::sample::select(int_flags))
            .prop_flat_map(move |(kind, flag)| int(kind, depth - 1).prop_map(move |value| format!("format!(\"[{flag}]\", {value})"))),
        1 => (float(depth - 1), proptest::sample::select(float_flags))
            .prop_map(|(value, flag)| format!("format!(\"[{flag}]\", {value})")),
        1 => (sub(), proptest::sample::select(str_flags))
            .prop_map(|(value, flag)| format!("format!(\"[{flag}]\", {value})")),
        1 => (sub(), sub()).prop_map(|(a, b)| format!("format!(\"{{}}{{}}\", {a}, {b})")),
        1 => int(K::Usize, depth - 1)
            .prop_map(|index| format!("{{ let k = {index}; s.chars().nth(k).unwrap_or('?').to_string() }}")),
    ]
    .boxed()
}

/// A `bool` expression.
fn bool_(depth: u32) -> BoxedStrategy<String> {
    let leaf = prop_oneof![
        Just("true".to_owned()),
        Just("false".to_owned()),
        Just("s.is_empty()".to_owned()),
        Just("v.is_empty()".to_owned()),
        Just("n.is_power_of_two()".to_owned()),
        Just("(b as u64).is_power_of_two()".to_owned()),
        string_literal().prop_map(|text| format!("s.contains({text})")),
        string_literal().prop_map(|text| format!("s.starts_with({text})")),
    ]
    .boxed();
    if depth == 0 {
        return leaf;
    }
    let sub = move || bool_(depth - 1);
    let compare = &["==", "!=", "<", "<=", ">", ">="][..];
    prop_oneof![
        2 => leaf,
        3 => (proptest::sample::select(&INTS[..]), proptest::sample::select(compare))
            .prop_flat_map(move |(kind, op)| (int(kind, depth - 1), int(kind, depth - 1)).prop_map(move |(l, r)| format!("({l} {op} {r})"))),
        1 => (float(depth - 1), proptest::sample::select(compare), float(depth - 1)).prop_map(|(l, op, r)| format!("({l} {op} {r})")),
        1 => (string(depth - 1), proptest::sample::select(compare), string(depth - 1)).prop_map(|(l, op, r)| format!("({l} {op} {r})")),
        1 => sub().prop_map(|value| format!("(!{value})")),
        1 => (sub(), sub()).prop_map(|(l, r)| format!("({l} && {r})")),
        1 => (sub(), sub()).prop_map(|(l, r)| format!("({l} || {r})")),
        1 => int(K::I32, depth - 1).prop_map(|value| format!("{{ let t = {value}; v.contains(&t) }}")),
    ]
    .boxed()
}

/// A `Copy` value put in an enum's variant, a tuple or an `Option`, and the
/// place it came from changed: what was put there stays as it was (L7-F12).
const HOLDERS: &[&str] = &[
    "{ let h = Holder::One(p); p.x = p.x % 100 + 1; a = a % 100 + match h { Holder::One(k) => k.x % 100, _ => 0 }; }",
    "{ let h = Holder::Both { at: p, n: 1 }; p.y = p.y % 100 + 3; if let Holder::Both { at, n: m } = h { a = a % 100 + at.y % 100 + m; } }",
    "{ let h = Holder::Two(q, p); q.x = q.x % 100 + 9; p.x = p.x % 100 + 4; if let Holder::Two(j, k) = h { a = a % 100 + j.x % 100 * 100 + k.x % 100; } }",
    "{ let h = Holder::Row(arr); arr[0] = 66; if let Holder::Row(k) = h { a = a % 100 + k[0] % 100; } }",
    "{ let t = (q, 1); q.x = q.x % 100 + 5; a = a % 100 + t.0.x % 100 + t.1; }",
    "{ let t = (arr, 2); arr[0] = 77; a = a % 100 + t.0[0] % 100 + t.1; }",
    "{ let o = Some(p); p.x = p.x % 100 + 7; if let Some(k) = o { a = a % 100 + k.x % 100; } }",
];

/// Assertions that fail in many programs: their messages, with and without
/// one of the program's own (L7-F12).
const ASSERTIONS: &[&str] = &[
    "if c > 100 { assert!(a > 1000); }",
    "if c > 100 { assert!(a > 1000, \"a is {}\", a); }",
    "if c > 100 { assert_eq!(a, 7); }",
    "if c > 100 { assert_eq!(a, 7, \"a is {}\", a); }",
    "if c > 100 { assert_eq!(s.trim(), \"no\\\"ne\"); }",
    "if c > 100 { assert_ne!(n, n); }",
    "if c > 100 { assert_ne!(n, n, \"n is {}\", n); }",
];

/// A statement.
fn statement(depth: u32) -> BoxedStrategy<String> {
    let d = depth.saturating_sub(1);
    let simple = prop_oneof![
        3 => int(K::I32, 2).prop_map(|e| format!("a = {e};")),
        2 => int(K::I64, 2).prop_map(|e| format!("b = {e};")),
        1 => int(K::U8, 2).prop_map(|e| format!("c = {e};")),
        1 => int(K::Usize, 2).prop_map(|e| format!("n = {e};")),
        2 => float(2).prop_map(|e| format!("x = {e};")),
        1 => float(1).prop_map(|e| format!("{{ let t: f64 = {e}; f.push(t); }}")),
        2 => string(2).prop_map(|e| format!("{{ let t: String = {e}; s.push_str(&t); }}")),
        1 => string(1).prop_map(|e| format!("s = {e};")),
        2 => int(K::I32, 2).prop_map(|e| format!("{{ let t: i32 = {e}; v.push(t); }}")),
        1 => Just("v.sort();".to_owned()),
        1 => Just("v.reverse();".to_owned()),
        2 => int(K::I32, 2).prop_map(|e| format!("w = W {{ n: {e}, ..w }};")),
        1 => (int(K::I32, 1), int(K::I32, 1)).prop_map(|(m, n)| format!("w = W {{ m: {m}, n: {n}, ..w }};")),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; w.v.push(t); }}")),
        1 => int(K::I32, 2).prop_map(|e| format!("a += {e};")),
        1 => int(K::I64, 2).prop_map(|e| format!("b -= {e};")),
    ]
    .boxed();
    // `&mut`, `Copy` values, arrays, an enum state machine, `f32`, panics
    // and their messages, and lazy iterators with side effects (L7-F12).
    let more = prop_oneof![
        2 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; inc(&mut a, t); }}")),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; inc(&mut w.n, t % 1000); }}")),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; if let Some(r) = v.get_mut(0) {{ *r = t; }} }}")),
        1 => Just("for r in v.iter_mut() { *r = *r / 2 + 1; }".to_owned()),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; push_twice(&mut v, t); }}")),
        1 => string(1).prop_map(|e| format!("{{ let t: String = {e}; append(&mut s, &t); }}")),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; p.bump(t % 100); }}")),
        1 => Just("{ q = p; q.x += 1; }".to_owned()),
        1 => Just("p = p.moved(1);".to_owned()),
        1 => Just("swap_p(&mut q);".to_owned()),
        1 => Just("{ let r = &mut p; r.y = r.y % 50 + 2; }".to_owned()),
        1 => Just("{ let mut u = arr; u[0] = 9; arr[1] = u[0] + arr[2] % 7; }".to_owned()),
        1 => int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; arr[n % 3] = t % 1000; }}")),
        1 => Just("l.next();".to_owned()),
        1 => Just("{ let k = l; l.next(); if k == l { s.push('='); } else { s.push('~'); } }".to_owned()),
        1 => Just("if c > 250 { unreachable!(\"c {}\", c) }".to_owned()),
        1 => Just("if c == 255 { todo!() }".to_owned()),
        1 => Just("if c == 254 { unimplemented!(\"c {}\", c) }".to_owned()),
        1 => Just("{ let r: Result<i32, String> = if a > 0 { Ok(a) } else { Err(format!(\"neg {}\", a)) }; a = r.expect(\"ctx\"); }".to_owned()),
        1 => Just("{ let t = s.trim().parse::<i32>(); a = t.unwrap_or(7); }".to_owned()),
        1 => Just("{ let k: i64 = s.trim().parse::<i64>().unwrap(); b = k; }".to_owned()),
        1 => Just("y = y * 1.5f32 + 0.25f32;".to_owned()),
        1 => Just("{ let fs: Vec<f32> = vec![0.1f32, 0.2f32, y]; y = fs.iter().sum::<f32>(); }".to_owned()),
        1 => Just("y = y.max(f32::EPSILON) / 3.0f32;".to_owned()),
        1 => Just("{ inc(&mut a, 1); let inc = 2; a = a % 100 + inc; }".to_owned()),
        1 => Just("{ let mut log = String::new(); for e in v.iter().map(|e| { log.push('m'); e }) { if *e > 1 { break; } } s.push_str(&log); }".to_owned()),
        1 => Just("{ let mut log = String::new(); let first = v.iter().filter(|e| { log.push('f'); **e % 2 == 0 }).nth(1); s.push_str(&log); if let Some(k) = first { a = *k; } }".to_owned()),
    ]
    .boxed();
    // Closures and `fn` values with a `&mut` parameter, `Checked` methods
    // with an unsuffixed literal argument on every integer type, and
    // `iter_mut()` with `enumerate()` and `zip(..)` (U40 re-review N1, N2, N4).
    let indirect = prop_oneof![
        int(K::I32, 1).prop_map(|e| format!("{{ let t: i32 = {e}; let bump = |x: &mut i32, d: i32| *x = *x % 1000 + d % 1000; bump(&mut a, t); bump(&mut w.n, 1); }}")),
        Just("{ let add = |t: &mut String| t.push('x'); add(&mut s); add(&mut s); }".to_owned()),
        Just("{ let set = |x: &mut i32, d: i32| *x = d; set(&mut arr[n % 3], 4); }".to_owned()),
        Just("{ let pb = |r: &mut P| r.x = r.x % 100 + 1; pb(&mut p); pb(&mut q); }".to_owned()),
        Just("{ let flip = |k: &mut Light| k.next(); flip(&mut l); }".to_owned()),
        Just("{ let f: fn(&mut i32, i32) = inc; f(&mut a, 3); }".to_owned()),
        Just("twice(&mut a, |x| *x = *x % 1000 + 1);".to_owned()),
        Just("a = a.checked_add(1).unwrap_or(0);".to_owned()),
        Just("b = b.saturating_sub(1);".to_owned()),
        Just("b = b.checked_mul(2).unwrap_or(1);".to_owned()),
        Just("c = c.saturating_add(10);".to_owned()),
        Just("c = c.checked_sub(1).unwrap_or(c);".to_owned()),
        Just("c = c.abs_diff(250);".to_owned()),
        Just("n = n.saturating_sub(1);".to_owned()),
        Just("n = n.saturating_mul(2);".to_owned()),
        Just("{ let t: u32 = a.abs_diff(5); s.push_str(&t.to_string()); }".to_owned()),
        Just("{ let t: u64 = b.abs_diff(7); s.push_str(&t.to_string()); }".to_owned()),
        Just("for (i, r) in v.iter_mut().enumerate() { *r = *r % 1000 + i as i32; }".to_owned()),
        Just("for (r, e) in arr.iter_mut().zip(v.iter()) { *r = (*r + *e % 1000) % 1000; }".to_owned()),
    ]
    .boxed();
    // The framework's `Copy` structs, whose copies are their own, and `==`
    // and `<` of floats, tuples and vectors, with a NaN too (L7-F12).
    let values = prop_oneof![
        Just("{ g = e; g.top = g.top % 100 + 1; }".to_owned()),
        Just("{ let mut h = e; h.start = 9; g.end = h.start + e.start % 100; }".to_owned()),
        Just("{ let mut t = (e, o); let u = t; t.0.bottom = 8; t.1.x = 7; g = u.0; o.y = t.1.x + u.1.x % 100; }".to_owned()),
        Just("{ let mut es = vec![e, g]; es.push(e); es[0].top = 6; e.end = es[0].top + es[2].top % 100; }".to_owned()),
        Just("{ let mut es = [e; 2]; es[0].top = 5; g.top = es[1].top; }".to_owned()),
        Just("{ let k = Some(o); o.x = o.x % 100 + 3; if let Some(mut i) = k { i.y = 4; a = i.x + i.y + o.y % 100; } }".to_owned()),
        Just("{ let set = |mut i: Point| { i.x = 2; i }; let i = set(o); a = i.x + o.x % 100; }".to_owned()),
        Just("if e == g { s.push('e'); } else { s.push('g'); }".to_owned()),
        Just("if f == f { s.push('f'); }".to_owned()),
        Just("{ let t = (x, a); if t == t { s.push('t'); } }".to_owned()),
        Just("{ let t = Some(x); if t != t { s.push('n'); } }".to_owned()),
        Just("if (a, s.len()) < (c as i32, 3) { s.push('<'); }".to_owned()),
        Just("if v <= vec![1, 2] { s.push('v'); }".to_owned()),
        (float(1), float(1)).prop_map(|(l, r)| format!("if ({l}, 1) == ({r}, 1) {{ s.push('='); }}")),
    ]
    .boxed();
    let held = proptest::sample::select(HOLDERS).prop_map(str::to_owned);
    let assertion = proptest::sample::select(ASSERTIONS).prop_map(str::to_owned);
    let simple =
        prop_oneof![12 => simple, 2 => more, 2 => indirect, 1 => values, 2 => held, 1 => assertion]
            .boxed();
    if depth == 0 {
        return simple;
    }
    let sub = move || statement(d);
    prop_oneof![
        4 => simple,
        1 => (bool_(1), sub(), sub()).prop_map(|(c, t, e)| format!("if {c} {{ {t} }} else {{ {e} }}")),
        1 => (0_u8..3, sub()).prop_map(|(count, body)| format!("for _ in 0..{count} {{ {body} }}")),
        1 => sub().prop_map(|body| format!("{{ let mut k = 0; while v.len() > 4 && k < 8 {{ k += 1; v.pop(); {body} }} }}")),
        1 => (sub(), sub()).prop_map(|(t, e)| format!("match v.last() {{ Some(t) if *t > 0 => {{ {t} }} _ => {{ {e} }} }}")),
    ]
    .boxed()
}

/// A whole program: the body of `fn run() -> String`.
fn program() -> BoxedStrategy<String> {
    (
        proptest::sample::select(K::I32.literals()),
        proptest::sample::select(K::I64.literals()),
        proptest::sample::select(K::U8.literals()),
        proptest::sample::select(&["0", "1", "3", "9007199254740990"][..]),
        pick(FLOATS),
        string_literal(),
        proptest::collection::vec(proptest::sample::select(&["0", "1", "-1", "2", "5", "-7", "2147483647"][..]), 0..5),
        proptest::collection::vec(pick(FLOATS), 0..3),
        proptest::collection::vec(statement(2), 1..5),
    )
        .prop_map(|(a, b, c, n, x, s, v, f, statements)| {
            let v = v.iter().map(|value| format!("{value}i32")).collect::<Vec<_>>().join(", ");
            let f = f.join(", ");
            let lets = format!(
                "let mut a: i32 = {a};\nlet mut b: i64 = {b};\nlet mut c: u8 = {c};\nlet mut n: usize = {n};\n\
                 let mut x: f64 = {x};\nlet mut s: String = String::from({s});\nlet mut v: Vec<i32> = vec![{v}];\n\
                 let mut f: Vec<f64> = vec![{f}];\n"
            );
            body(&lets, &statements)
        })
        .boxed()
}

/// The body of `fn run() -> String`: `lets`, the variables every program
/// starts with alike, `statements`, and the text of what they left.
fn body(lets: &str, statements: &[String]) -> String {
    let mut body = format!(
        "{lets}let mut w = W {{ n: 1, m: 2, v: vec![3, 4] }};\n\
         let mut p = P {{ x: 1, y: 2 }};\nlet mut q = P::default();\nlet mut arr: [i32; 3] = [1, 2, 3];\n\
         let mut l = Light::Red;\nlet mut y: f32 = 1.5;\n\
         let mut e = EdgeInsets {{ top: 1, end: 2, bottom: 3, start: 4 }};\nlet mut g = EdgeInsets::all(2);\n\
         let mut o: Point = Point {{ x: 5, y: 6 }};\n"
    );
    for statement in statements {
        body.push_str(statement);
        body.push('\n');
    }
    // `{:?}` is for numbers, strings, characters and booleans in the
    // subset; collections are joined.
    let join = |name: &str| {
        format!("{name}.iter().map(|t| t.to_string()).collect::<Vec<String>>().join(\",\")")
    };
    #[expect(clippy::let_underscore_must_use, reason = "formatting into a `String` cannot fail")]
    let _ = write!(
        body,
        "format!(\"{{}} {{}} {{}} {{}} {{}} {{:?}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}}\", a, b, c, n, x, s, {}, w.n, w.m, {}, {}, p.x, p.y, q.x, q.y, {}, l.code(), y, e.top, e.end, e.bottom, e.start, g.top, g.end, g.bottom, g.start, o.x, o.y)",
        join("v"),
        join("w.v"),
        join("f"),
        join("arr")
    );
    body
}

/// What every program may use besides `W`: a `Copy` struct with `&mut
/// self`, by-value `self` and `&self` methods, an enum state machine that
/// replaces `*self`, an enum that holds `Copy` values, and functions taking
/// `&mut` (L7-F12).
const ITEMS: &str = "
    #[derive(Debug, Clone, Copy, Default, PartialEq)]
    pub struct P { pub x: i32, pub y: i32 }
    impl P {
        pub fn bump(&mut self, d: i32) { self.x += d; }
        pub fn moved(mut self, d: i32) -> P { self.y += d; self }
        pub fn total(&self) -> i32 { self.x + self.y }
    }
    #[derive(Debug, Clone, Copy, Default, PartialEq)]
    pub enum Light { #[default] Red, Green, Yellow }
    impl Light {
        pub fn next(&mut self) {
            *self = match self { Light::Red => Light::Green, Light::Green => Light::Yellow, Light::Yellow => Light::Red };
        }
        pub fn code(self) -> i32 { match self { Light::Red => 0, Light::Green => 1, Light::Yellow => 2 } }
    }
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Holder { One(P), Two(P, P), Row([i32; 3]), Both { at: P, n: i32 } }
    pub fn inc(r: &mut i32, d: i32) { *r += d; }
    pub fn append(t: &mut String, u: &str) { t.push_str(u); }
    pub fn push_twice(list: &mut Vec<i32>, e: i32) { list.push(e); list.push(e); }
    pub fn swap_p(p: &mut P) { let t = p.x; p.x = p.y; p.y = t; }
    pub fn twice(r: &mut i32, f: impl Fn(&mut i32)) { f(r); f(r); }
";

/// The client module a program is translated in.
fn module(body: &str) -> String {
    format!(
        "mod program {{
            use rustnative_core::{{EdgeInsets, Event, Node, Point}};
            use rustnative_web::Effects;
            #[derive(Debug, Clone, Default, PartialEq)]
            pub struct W {{ pub n: i32, pub m: i32, pub v: Vec<i32> }}
            {ITEMS}
            #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State {{ pub out: String }}
            #[allow(unused_mut, unused_variables, unused_assignments, unused_parens, unused_braces, clippy::all)]
            pub fn run() -> String {{
                {body}
            }}
            impl State {{
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {{ self.out = run(); }}
                pub fn view(&self) -> Node {{ Node::label(\"out\", self.out.clone()) }}
            }}
        }}",
    )
}

// -------------------------------------------------------------- running ----

/// One translated program: its JavaScript and its rewritten Rust (every
/// item but the state).
struct Translated {
    js: String,
    rust: String,
}

fn translate(body: &str) -> Result<Translated, String> {
    translate_module(&module(body))
}

fn translate_module(module: &str) -> Result<Translated, String> {
    let mut module: syn::ItemMod =
        syn::parse_str(module).map_err(|error| format!("parse: {error}"))?;
    let translation = rustnative_webgen::translate(&mut module)
        .map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    let mut rust = String::new();
    for item in &module.content.as_ref().unwrap().1 {
        match item {
            syn::Item::Use(_) => {}
            syn::Item::Struct(item) if item.ident == "State" => {}
            syn::Item::Impl(item) if item.self_ty.to_token_stream().to_string() == "State" => {}
            other => {
                rust.push('\n');
                rust.push_str(&other.to_token_stream().to_string());
            }
        }
    }
    Ok(Translated { js: translation.js, rust })
}

/// `rustnative_web::client::rt`, the checked arithmetic the rewritten Rust
/// calls, as a crate of its own (read from the source, so it is the same
/// code).
fn rt_crate() -> String {
    let file: syn::File = syn::parse_str(include_str!("../src/client.rs")).unwrap();
    let rt = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(module) if module.ident == "rt" => Some(module),
            _ => None,
        })
        .expect("client.rs has `pub mod rt`");
    format!(
        "pub mod client {{ pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991; {} }}",
        rt.to_token_stream()
    )
}

fn rustc() -> String {
    std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned())
}

fn run_rustc(args: &[&std::ffi::OsStr]) {
    let output = Command::new(rustc()).args(args).output().expect("rustc runs");
    assert!(output.status.success(), "rustc failed:\n{}", String::from_utf8_lossy(&output.stderr));
}

const NATIVE_MAIN: &str = r#"
fn escape(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
fn report(result: std::thread::Result<String>) {
    match result {
        Ok(text) => println!("{{\"ok\":{}}}", escape(&text)),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_default();
            println!("{{\"panic\":{}}}", escape(&message));
        }
    }
}
"#;

/// Runs `programs` natively, built with overflow checks as a debug build is
/// or without them as a release build is; one result per program.
fn native(directory: &Path, programs: &[&Translated], checks: bool) -> Vec<Value> {
    let directory = &directory.join(if checks { "debug" } else { "release" });
    std::fs::create_dir_all(directory).unwrap();
    let on = if checks { "on" } else { "off" };
    let (overflow, assertions) =
        (format!("-Coverflow-checks={on}"), format!("-Cdebug-assertions={on}"));
    let rt = directory.join("rt.rs");
    std::fs::write(&rt, rt_crate()).unwrap();
    let rlib = directory.join("librustnative_web.rlib");
    run_rustc(&[
        "--edition=2024".as_ref(),
        "--crate-type=rlib".as_ref(),
        "--crate-name=rustnative_web".as_ref(),
        "--cap-lints=allow".as_ref(),
        overflow.as_ref(),
        assertions.as_ref(),
        rt.as_os_str(),
        "-o".as_ref(),
        rlib.as_os_str(),
    ]);
    // The framework's plain values, which are a crate without dependencies.
    let core = directory.join("librustnative_core.rlib");
    let types = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rustnative-types/src/lib.rs");
    run_rustc(&[
        "--edition=2024".as_ref(),
        "--crate-type=rlib".as_ref(),
        "--crate-name=rustnative_core".as_ref(),
        "--cap-lints=allow".as_ref(),
        types.as_os_str(),
        "-o".as_ref(),
        core.as_os_str(),
    ]);
    let mut source = format!("{NATIVE_MAIN}{OUTSIDE}");
    for (index, program) in programs.iter().enumerate() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(
            source,
            "mod p{index} {{ use rustnative_core::{{EdgeInsets, Point}}; use super::outside::*; {} }}",
            program.rust
        );
    }
    source.push_str("fn main() {\n    std::panic::set_hook(Box::new(|_| {}));\n");
    for index in 0..programs.len() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "formatting into a `String` cannot fail"
        )]
        let _ = writeln!(source, "    report(std::panic::catch_unwind(p{index}::run));");
    }
    source.push_str("}\n");
    let main = directory.join("programs.rs");
    std::fs::write(&main, source).unwrap();
    let exe = directory.join(if cfg!(windows) { "programs.exe" } else { "programs" });
    let extern_arg = format!("rustnative_web={}", rlib.display());
    let core_arg = format!("rustnative_core={}", core.display());
    run_rustc(&[
        "--edition=2024".as_ref(),
        "--cap-lints=allow".as_ref(),
        overflow.as_ref(),
        assertions.as_ref(),
        "--extern".as_ref(),
        extern_arg.as_ref(),
        "--extern".as_ref(),
        core_arg.as_ref(),
        main.as_os_str(),
        "-o".as_ref(),
        exe.as_os_str(),
    ]);
    let output = run_with_deadline(Command::new(&exe));
    String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

const HARNESS: &str = r#"
import * as rn from "./rn.mjs";
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
const input = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = [];
const sorted = (_, value) => value === null || typeof value !== "object" || Array.isArray(value) ? value
  : Object.fromEntries(Object.entries(value).sort(([a], [b]) => (a < b ? -1 : 1)));
for (const path of input.modules) {
  let record;
  try {
    const module = (await import(pathToFileURL(path).href)).default(rn, {});
    const state = module.update({ out: null, held: structuredClone(input.held) }, input.event, new Proxy({}, { get: () => () => {} }));
    record = { ok: state.out ?? JSON.stringify(state.held, sorted) };
  } catch (error) {
    record = error instanceof rn.Panic ? { panic: error.message } : { error: String((error && error.stack) || error) };
  }
  out.push(record);
}
process.stdout.write(JSON.stringify(out));
"#;

/// Runs `programs`' JavaScript in Node; one result per program.
fn javascript(node: &Path, directory: &Path, programs: &[&Translated]) -> Vec<Value> {
    std::fs::write(directory.join("rn.mjs"), rustnative_web::runtime::RUNTIME_JS).unwrap();
    std::fs::write(directory.join("harness.mjs"), HARNESS).unwrap();
    let mut modules = Vec::new();
    for (index, program) in programs.iter().enumerate() {
        let path = directory.join(format!("p{index}.mjs"));
        std::fs::write(&path, &program.js).unwrap();
        modules.push(path);
    }
    let event = rustnative_web::client::event_json(&rustnative_core::Event::Click {
        target: rustnative_core::NodeId::from_key("go"),
    })
    .unwrap();
    let input = directory.join("input.json");
    std::fs::write(
        &input,
        json!({ "modules": modules, "event": event, "held": held() }).to_string(),
    )
    .unwrap();
    let mut command = Command::new(node);
    command.arg(directory.join("harness.mjs")).arg(&input);
    let output = run_with_deadline(command);
    serde_json::from_slice::<Value>(&output).unwrap().as_array().unwrap().clone()
}

/// What a checked build, a release build and the browser say, side by side.
fn everywhere(node: &Path, directory: &Path, programs: &[&Translated]) -> [Vec<Value>; 3] {
    let results = std::thread::scope(|scope| {
        let debug = scope.spawn(|| native(directory, programs, true));
        let release = scope.spawn(|| native(directory, programs, false));
        let js = javascript(node, directory, programs);
        [debug.join().unwrap(), release.join().unwrap(), js]
    });
    for result in &results {
        assert_eq!(result.len(), programs.len());
    }
    results
}

/// Runs `command`, killing it after two minutes (a program that does not
/// end is a failure, not a hung test).
fn run_with_deadline(mut command: Command) -> Vec<u8> {
    use std::io::Read as _;
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
            assert!(status.success(), "{command:?} failed:\n{stderr}");
            return reader.join().unwrap();
        }
        if Instant::now() > deadline {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the child may have exited already, and the panic below reports the timeout"
            )]
            let _ = child.kill();
            panic!("{command:?} did not finish in two minutes");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn scratch(test: &str) -> PathBuf {
    // Cargo's scratch directory beside the build, not the system's: the
    // programs and their binaries are large next to a small system drive.
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("rn-subset-{test}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn seed() -> u64 {
    std::env::var("RUSTNATIVE_SUBSET_SEED")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0x5eed_0007)
}

fn cases() -> usize {
    std::env::var("RUSTNATIVE_SUBSET_CASES").ok().and_then(|text| text.parse().ok()).unwrap_or(256)
}

/// A NaN in a value compared with itself, which few seeds make.
const NOT_ITSELF: &str = r#"let x: f64 = 0.0; let x = x / x; let t = (x, 1); let v = vec![x]; let o = Some(x);
format!("{} {} {} {}", x == x, t == t, v == v, o == o)"#;

/// How many programs one `rustc` and one Node run take.
const BATCH: usize = 256;

/// The integer methods the translator knows, read from its source, so that
/// one added there is asked here too.
fn integer_methods() -> Vec<&'static str> {
    let source = include_str!("../../rustnative-webgen/src/methods.rs");
    let arm =
        source.split("Ty::Int(kind) => {").find(|arm| arm.contains("\"abs_diff\" =>")).unwrap();
    let arm = arm.split("_ => unknown").next().unwrap();
    let arms = arm.lines().map(str::trim).filter(|line| line.starts_with('"'));
    arms.filter_map(|line| line.split_once("=>"))
        .flat_map(|(names, _)| names.split('|'))
        .map(|name| name.trim().trim_matches('"'))
        .collect()
}

// L7-F12: `i32::MIN.abs()` was a failure in the browser and wrapped in a
// release build of the server.
#[test]
fn every_integer_method_answers_alike_in_every_build() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    let methods = integer_methods();
    assert!(methods.len() >= 19 && methods.contains(&"abs"), "{methods:?}");
    let operands: [(K, &[(&str, &str)]); 3] = [
        (
            K::I32,
            &[
                ("-2147483648", "-1"),
                ("-2147483648", "-2147483648"),
                ("2147483647", "2147483647"),
                ("-7", "0"),
                ("-7", "3"),
            ],
        ),
        (K::I64, &[("-9007199254740991", "-1"), ("9007199254740991", "9007199254740991")]),
        (K::U8, &[("255", "255"), ("0", "1"), ("7", "0")]),
    ];
    let mut bodies = Vec::new();
    for (kind, pairs) in operands {
        let mut results: Vec<String> =
            ["+", "-", "*", "/", "%"].iter().map(|op| format!("(a {op} d).to_string()")).collect();
        if kind.signed() {
            results.push("(-a).to_string()".to_owned());
        }
        for method in &methods {
            let arguments = match *method {
                "abs" | "signum" | "is_positive" | "is_negative" if !kind.signed() => continue,
                "is_power_of_two" if kind.signed() => continue,
                "abs" | "signum" | "is_positive" | "is_negative" | "is_power_of_two" => "",
                "pow" => "d as u32",
                "clamp" => "d, a",
                _ => "d",
            };
            let shown = if method.starts_with("checked_") {
                "map(|t| t.to_string()).unwrap_or(String::from(\"none\"))"
            } else {
                "to_string()"
            };
            results.push(format!("a.{method}({arguments}).{shown}"));
        }
        for (a, d) in pairs {
            let name = kind.name();
            let operands = format!("let a: {name} = {a}; let d: {name} = {d};");
            bodies.extend(results.iter().map(|result| format!("{operands} {result}")));
        }
    }
    let translated: Vec<Translated> = bodies
        .iter()
        .map(|body| translate(body).unwrap_or_else(|refusal| panic!("{body}: {refusal}")))
        .collect();
    let directory = scratch("methods");
    let [debug, release, js] =
        everywhere(&node, &directory, &translated.iter().collect::<Vec<_>>());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let mut differ = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        let (debug, release, js) = (&debug[index], &release[index], &js[index]);
        if debug != js || release != js {
            differ.push(format!("{body}\n  debug {debug}, release {release}, browser {js}"));
        }
    }
    assert!(differ.is_empty(), "{} of {}:\n{}", differ.len(), bodies.len(), differ.join("\n"));
}

/// Types from outside a client module, which the translator knows by name,
/// and how a value is written: as the browser's JSON, its fields in order.
const OUTSIDE: &str = r#"
pub mod outside {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct Spot { pub x: i32, pub y: i32 }
    #[derive(Debug, Clone, PartialEq)]
    pub struct Item { pub name: String, pub n: i32 }

    pub trait Json { fn json(&self) -> String; }
    impl Json for i32 { fn json(&self) -> String { self.to_string() } }
    impl Json for String { fn json(&self) -> String { format!("{self:?}") } }
    impl<T: Json> Json for Box<T> { fn json(&self) -> String { (**self).json() } }
    impl<T: Json> Json for Option<T> {
        fn json(&self) -> String { self.as_ref().map_or("null".to_owned(), T::json) }
    }
    impl<T: Json> Json for Vec<T> {
        fn json(&self) -> String { format!("[{}]", self.iter().map(T::json).collect::<Vec<_>>().join(",")) }
    }
    impl Json for (i32, i32) { fn json(&self) -> String { format!("[{},{}]", self.0, self.1) } }
    impl Json for Item { fn json(&self) -> String { format!("{{\"n\":{},\"name\":{:?}}}", self.n, self.name) } }
    impl Json for Spot { fn json(&self) -> String { format!("{{\"x\":{},\"y\":{}}}", self.x, self.y) } }
    impl Json for rustnative_core::Point {
        fn json(&self) -> String { format!("{{\"x\":{},\"y\":{}}}", self.x, self.y) }
    }
}
"#;

/// What a program that writes through a `&mut` changes, all of it ones.
fn held() -> Value {
    let item = json!({ "name": "a", "n": 1 });
    let two = json!({ "x": 1, "y": 1 });
    json!({
        "item": item, "items": [item, item], "one": item, "boxed": item, "inner": item, "maybe": [item, null],
        "at": two, "point": two, "own": two, "none": null, "owns": [two, two],
        "number": 1, "numbers": [1, null], "list": [1], "words": ["ab"], "pairs": [[1, 1]], "light": "Red", "lights": ["Red"],
        "shape": { "Line": 1 },
    })
}

/// [`held`], in Rust.
const HELD: &str = r#"
    fn held() -> Held {
        let item = || Item { name: "a".to_owned(), n: 1 };
        let (spot, p) = (Spot { x: 1, y: 1 }, P { x: 1, y: 1 });
        Held {
            item: Some(item()), items: vec![item(), item()], one: item(), boxed: Box::new(item()), inner: Some(Box::new(item())),
            maybe: vec![Some(item()), None], at: Some(spot), point: Some(Point { x: 1, y: 1 }),
            own: Some(p), none: None, owns: vec![p, p], number: Some(1), numbers: vec![Some(1), None],
            list: vec![1], words: vec!["ab".to_owned()], pairs: vec![(1, 1)], light: Some(Light::Red), lights: vec![Light::Red], shape: Some(Shape::Line(1)),
        }
    }
    impl Json for P { fn json(&self) -> String { format!("{{\"x\":{},\"y\":{}}}", self.x, self.y) } }
    impl Json for Light { fn json(&self) -> String { format!("\"{self:?}\"") } }
    impl Json for Shape {
        fn json(&self) -> String {
            match self {
                Self::Line(w) => format!("{{\"Line\":{w}}}"),
                Self::Box { w, h } => format!("{{\"Box\":{{\"h\":{h},\"w\":{w}}}}}"),
            }
        }
    }
    pub fn run() -> String {
        let mut s = held();
        change(&mut s);
        let fields = [
            ("at", s.at.json()), ("boxed", s.boxed.json()), ("inner", s.inner.json()), ("item", s.item.json()),
            ("items", s.items.json()), ("light", s.light.json()), ("lights", s.lights.json()), ("list", s.list.json()), ("maybe", s.maybe.json()),
            ("none", s.none.json()), ("number", s.number.json()), ("numbers", s.numbers.json()), ("one", s.one.json()),
            ("own", s.own.json()), ("owns", s.owns.json()), ("pairs", s.pairs.json()), ("point", s.point.json()),
            ("shape", s.shape.json()), ("words", s.words.json()),
        ];
        format!("{{{}}}", fields.map(|(name, value)| format!("\"{name}\":{value}")).join(","))
    }
"#;

/// A client module whose `change` is `body`.
fn holding(body: &str) -> String {
    format!(
        "mod program {{
            use rustnative_core::{{Event, Node, Point}};
            use rustnative_web::Effects;
            use crate::outside::{{Item, Spot}};
            {ITEMS}
            #[derive(Debug, Clone, Copy, PartialEq)]
            pub enum Shape {{ Line(i32), Box {{ w: i32, h: i32 }} }}
            #[derive(Debug, Clone, PartialEq)]
            pub struct Held {{
                pub item: Option<Item>, pub items: Vec<Item>, pub one: Item, pub boxed: Box<Item>, pub inner: Option<Box<Item>>,
                pub maybe: Vec<Option<Item>>, pub at: Option<Spot>, pub point: Option<Point>,
                pub own: Option<P>, pub none: Option<P>, pub owns: Vec<P>, pub number: Option<i32>,
                pub numbers: Vec<Option<i32>>, pub list: Vec<i32>, pub words: Vec<String>, pub pairs: Vec<(i32, i32)>, pub light: Option<Light>,
                pub lights: Vec<Light>, pub shape: Option<Shape>,
            }}
            pub fn n(item: &Item) -> i32 {{ let n: i32 = item.n; n }}
            pub fn x(at: &Spot) -> i32 {{ let x: i32 = at.x; x }}
            pub fn five(mut at: Spot) -> i32 {{ at.x = 5; x(&at) }}
            pub fn some_five(mut at: Spot) -> Option<i32> {{ at.x = 5; Some(x(&at)) }}
            pub fn is_five(mut at: Spot) -> bool {{ at.x = 5; x(&at) == 5 }}
            impl P {{ pub fn five(mut self) -> i32 {{ self.x = 5; self.x }} }}
            pub fn change(s: &mut Held) {{ {body} }}
            #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State {{ pub out: String, pub held: Held }}
            impl State {{
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {{
                    change(&mut self.held);
                }}
                pub fn view(&self) -> Node {{ Node::label(\"out\", self.out.clone()) }}
            }}
        }}",
    )
}

/// Every way to a `&mut` into what a value holds, each writing through it.
const WRITES: &[&str] = &[
    // `as_mut`, of a type from outside the module.
    "if let Some(item) = s.item.as_mut() { item.n = 5; }",
    "let item = s.item.as_mut().unwrap(); item.n = 5;",
    "s.item.as_mut().unwrap().n = 5;",
    "s.item.as_mut().expect(\"one\").n = 5;",
    "let Some(item) = s.item.as_mut() else { return; }; item.n = 5;",
    "match s.item.as_mut() { Some(item) => item.n = 5, None => {} }",
    "let mut turns = 0; while let Some(item) = s.item.as_mut() { item.n = 5; turns += 1; if turns > 2 { break; } }",
    "let n = s.item.as_mut().map(|item| { item.n = 5; 7 }); s.number = n;",
    "if let Some(item) = s.item.as_mut().filter(|item| n(item) == 1) { item.n = 5; }",
    "let held = s.item.as_mut(); if let Some(item) = held { item.n = 5; }",
    "if let Some(item) = s.item.as_mut() { *item = s.one.clone(); item.n = 5; }",
    "if let Some(item) = s.item.as_mut() { let again = item; again.n = 5; }",
    "if let Some(item) = s.inner.as_deref_mut() { item.n = 5; }",
    "if let Some(item) = s.maybe[0].as_mut() { item.n = 5; }",
    "let mut i = 0; let item = s.maybe[i].as_mut(); i = 1; if let Some(item) = item { item.n = 5; } if i == 1 { s.number = None; }",
    "if let Some(item) = s.maybe.get_mut(0).unwrap().as_mut() { *item = s.one.clone(); item.n = 5; }",
    "let item = s.boxed.as_mut(); item.n = 5;",
    // Of a type of the framework, of the module, and of a number.
    "if let Some(at) = s.at.as_mut() { at.x = 5; }",
    "if let Some(point) = s.point.as_mut() { point.x = 5; }",
    "if let Some(Point { x, .. }) = s.point.as_mut() { *x = 5; }",
    "if let Some(p) = s.own.as_mut() { p.x = 5; }",
    "if let Some(p) = s.own.as_mut() { p.bump(4); }",
    "if let Some(p) = s.own.as_mut() { swap_p(p); p.x = 5; }",
    "if let Some(P { x, .. }) = s.own.as_mut() { *x = 5; }",
    "if let Some(number) = s.number.as_mut() { *number = 5; }",
    "*s.number.as_mut().unwrap() += 4;",
    "if let Some(light) = s.light.as_mut() { light.next(); }",
    "if let Some(Light::Red) = s.light.as_mut() { s.number = Some(5); }",
    "if let Some(Shape::Line(w)) = s.shape.as_mut() { *w = 5; }",
    "match s.shape.as_mut() { Some(shape) => *shape = Shape::Box { w: 2, h: 3 }, None => {} } if let Some(Shape::Box { h, .. }) = s.shape.as_mut() { *h = 9; }",
    // `get_or_insert_with`, of what is there and what is not.
    "let p = s.own.get_or_insert_with(|| P { x: 3, y: 3 }); p.x = 5;",
    "let p = s.none.get_or_insert_with(|| P { x: 3, y: 3 }); p.x = 5;",
    "s.none.get_or_insert_with(|| P { x: 3, y: 3 }).x = 5;",
    "s.none.get_or_insert_with(|| P { x: 3, y: 3 }).bump(2);",
    "let number = s.numbers[1].get_or_insert_with(|| 3); *number += 2;",
    "*s.numbers.get_mut(1).unwrap().get_or_insert_with(|| 3) += 2;",
    "let one = s.one.clone(); let item = s.item.get_or_insert_with(|| one.clone()); item.n = 5;",
    // `&mut` and `ref mut` in a pattern's value.
    "if let Some(item) = &mut s.item { item.n = 5; }",
    "if let Some(ref mut item) = s.item { item.n = 5; }",
    "match s.item { Some(ref mut item) => item.n = 5, None => {} }",
    "match &mut s.item { Some(item) => item.n = 5, None => {} }",
    "match &mut s.at { Some(at) => at.x = 5, None => {} }",
    "let mut turns = 0; while let Some(item) = &mut s.item { item.n = 5; turns += 1; if turns > 2 { break; } }",
    "let Some(ref mut item) = s.item else { return; }; item.n = 5;",
    "if let Some(P { x, .. }) = &mut s.own { *x = 5; }",
    // What a `Vec` lends.
    "if let Some(item) = s.items.get_mut(0) { item.n = 5; }",
    "let item = s.items.get_mut(0).unwrap(); item.n = 5;",
    "match s.items.get_mut(0) { Some(item) => item.n = 5, None => {} }",
    "if let Some(item) = s.items.first_mut() { item.n = 5; }",
    "if let Some(item) = s.items.last_mut() { item.n = 5; }",
    "let item = &mut s.items[0]; item.n = 5;",
    "s.items[0].n = 5;",
    "if let Some(P { x, .. }) = s.owns.get_mut(0) { *x = 5; }",
    "if let Some((a, _)) = s.pairs.get_mut(0) { *a = 5; }",
    "if let Some(&mut P { x, .. }) = s.owns.get_mut(0) { s.number = Some(x + 4); }",
    "for item in s.items.iter_mut() { item.n = 5; }",
    "for item in &mut s.items { item.n = 5; }",
    "for (a, b) in s.pairs.iter_mut() { *a = 5; *b += *a; }",
    "for (a, b) in &mut s.pairs { *a = 5; *b += *a; }",
    "for P { x, .. } in s.owns.iter_mut() { *x = 5; }",
    "s.items.iter_mut().for_each(|item| item.n = 5);",
    "s.owns.iter_mut().for_each(|P { x, .. }| *x = 5);",
    "for (i, item) in s.items.iter_mut().enumerate() { item.n = 5 + i as i32; }",
    "for item in s.items.iter_mut().filter(|item| n(item) == 1) { item.n = 5; }",
    "if let Some(item) = s.items.iter_mut().find(|item| n(item) == 1) { item.n = 5; }",
    "for item in s.items.iter_mut().rev() { item.n = 5; }",
    "for item in s.items.iter_mut().skip(1) { item.n = 5; }",
    "for item in s.items.iter_mut().take(1) { item.n = 5; }",
    "for (item, p) in s.items.iter_mut().zip(s.owns.iter()) { item.n = p.x + 4; }",
    "if let Some(item) = s.items.iter_mut().nth(1) { item.n = 5; }",
    "if let Some(item) = s.items.iter_mut().last() { item.n = 5; }",
    "if let Some(item) = s.items.iter_mut().max_by_key(|item| n(item)) { item.n = 5; }",
    "if s.items.iter_mut().any(|item| { item.n = 5; false }) { s.number = None; }",
    "let total: i32 = s.owns.iter_mut().map(|p| { p.x = 5; p.y }).sum(); s.number = Some(total);",
    // What an `Option` lends to a loop.
    "for item in s.item.as_mut() { item.n = 5; }",
    "for item in &mut s.item { item.n = 5; }",
    "for p in &mut s.own { p.x = 5; }",
    "for p in &mut s.none { p.x = 5; } s.number = None;",
    // One of two, and what the standard library changes through one.
    "if let Some(p) = s.none.as_mut().or(s.own.as_mut()) { p.x = 5; }",
    "s.none.as_mut().unwrap_or(&mut s.owns[1]).x = 5;",
    "let p = s.none.as_mut().unwrap_or(&mut s.owns[1]); p.x = 5;",
    "std::mem::swap(s.own.as_mut().unwrap(), &mut s.owns[0]); s.owns[0].x = 5;",
    "if let Some(item) = s.item.as_mut() { let was = std::mem::replace(item, s.one.clone()); s.items.push(was); }",
    "if let Some(item) = s.item.as_mut() { std::mem::swap(item, &mut s.one); item.n = 5; }",
    "let was = std::mem::take(s.number.as_mut().unwrap()); s.numbers[1] = Some(was);",
    // The state itself, taken apart.
    "let Held { one, own, .. } = s; one.n = 5; if let Some(p) = own { p.x = 6; }",
    "let Held { ref mut one, .. } = *s; one.n = 5;",
    // A place, and one lent again.
    "let item = &mut s.one; let again = item; again.n = 5;",
    "let set = |item: &mut Item| item.n = 5; set(&mut s.one);",
];

/// Every way to a copy of what is lent: a write to it stays in it.
const COPIES: &[&str] = &[
    "s.item = s.items.get_mut(0).cloned(); s.items[0].n = 5;",
    "s.item = s.items.get_mut(0).as_deref().cloned(); s.items[0].n = 5;",
    "s.at = s.at.as_mut().copied(); s.number = None;",
    "s.none = s.own.as_mut().copied(); s.none.as_mut().unwrap().x = 5;",
    "if let Some(mut at) = s.at.as_mut().copied() { at.x = 5; s.number = Some(x(&at)); }",
    "match s.at.as_mut().copied() { Some(mut at) => { at.x = 5; s.number = Some(x(&at)); } None => {} }",
    "let mut at = s.at.as_mut().copied().unwrap(); at.x = 5; s.number = Some(x(&at));",
    "let mut p = s.owns.get_mut(0).copied().unwrap(); p.x = 5; s.number = Some(p.x);",
    "let kept = s.at.as_mut().copied(); s.at.as_mut().unwrap().x = 5; s.number = Some(x(&kept.unwrap()) + 1);",
    "let kept = s.at.as_ref().copied(); s.at.as_mut().unwrap().x = 5; s.number = Some(x(&kept.unwrap()) + 1);",
    "s.numbers[1] = s.number.as_mut().copied(); s.number = None;",
    "let mut list = vec![7]; if let Some(mut n) = list.get_mut(0).copied() { n += 1; s.pairs.push((list[0], n)); }",
    // Taken by value by a closure.
    "s.number = s.at.map(|mut at| { at.x = 5; x(&at) });",
    "s.number = s.at.as_ref().copied().map(|mut at| { at.x = 5; x(&at) });",
    "s.number = s.at.as_mut().copied().map(|mut at| { at.x = 5; x(&at) });",
    "s.none = s.own.map(|mut p| { p.x = 5; p });",
    "s.number = Some(s.own.map_or(0, |mut p| { p.x = 5; p.x }));",
    "s.number = s.own.and_then(|mut p| { p.x = 5; Some(p.x) });",
    "if s.own.is_some_and(|mut p| { p.x = 5; p.x == 5 }) { s.number = None; }",
    "s.number = Some(s.own.ok_or(1).map(|mut p| { p.x = 5; p.x }).unwrap());",
    "s.number = s.own.as_mut().map(|&mut p| p.x + 4);",
    "s.number = s.own.as_mut().map(|&mut mut p| { p.x = 5; p.x });",
    "s.none = s.own.as_mut().map(|&mut p| p); s.own.as_mut().unwrap().x = 5;",
    // By a function, called by its name.
    "s.number = s.at.map(five);",
    "s.number = s.at.as_mut().copied().map(five);",
    "s.number = Some(s.at.map_or(0, five));",
    "s.number = s.at.and_then(some_five);",
    "if s.at.is_some_and(is_five) { s.number = None; }",
    "s.number = Some(s.at.ok_or(1).map(five).unwrap());",
    "s.number = s.own.map(P::five);",
    "s.number = Some(s.own.unwrap().five());",
    "let call = five; s.number = Some(call(s.at.unwrap()));",
    "s.number = Some(five(s.at.unwrap()));",
    // Given to a loop.
    "for mut p in s.own { p.x = 5; s.number = Some(p.x); }",
    "for p in s.none { s.number = Some(p.x); } for p in &s.own { s.number = Some(p.x + 4); }",
];

/// A `&mut` that would be kept, and so be only the value it borrows, or that
/// the subset does not lend.
const KEPT: &[&str] = &[
    "if let (Some(item), true) = (s.item.as_mut(), true) { item.n = 5; }",
    "let pair = (&mut s.one, 1); pair.0.n = 5;",
    "let _ = { let pair = (&mut s.one, 1); pair.0.n = 5; 1 };",
    "let all = [&mut s.one]; all[0].n = 5;",
    "let all = vec![&mut s.one]; all[0].n = 5;",
    "let mut all = Vec::new(); all.push(&mut s.one); all[0].n = 5;",
    "if let Some(item) = Some(&mut s.one) { item.n = 5; }",
    "let item = if s.number.is_some() { &mut s.one } else { &mut s.items[0] }; item.n = 5;",
    "let item = match s.number { Some(_) => &mut s.one, None => &mut s.items[0] }; item.n = 5;",
    "let item = { let item = &mut s.one; item }; item.n = 5;",
    "let item = loop { break &mut s.one; }; item.n = 5;",
    "if let Some(x) = s.own.as_mut().map(|p| &mut p.x) { *x = 5; }",
    "let pick = |held: &mut Held| &mut held.one; pick(s).n = 5;",
    "if let Some(item) = s.items.iter_mut().next() { item.n = 5; }",
    "let mut all = s.items.iter_mut(); while let Some(item) = all.next() { item.n = 5; }",
];

/// Runs `change` as each of `bodies` in both languages, and notes in `wrong`
/// those that are refused, that leave another state, or that change nothing.
fn compare(node: &Path, name: &str, bodies: &[&'static str], wrong: &mut Vec<String>) {
    // The first changes nothing: each of the others differs from it.
    let (mut taken, mut programs) = (Vec::new(), Vec::new());
    for body in std::iter::once(&"").chain(bodies) {
        match translate_module(&holding(body)) {
            Ok(mut program) => {
                program.rust.push_str(HELD);
                taken.push(*body);
                programs.push(program);
            }
            Err(refusal) => wrong.push(format!("{body}\n  refused: {refusal}")),
        }
    }
    let directory = scratch(name);
    let [debug, release, js] = everywhere(node, &directory, &programs.iter().collect::<Vec<_>>());
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let untouched = &debug[0];
    for (index, body) in taken.iter().enumerate() {
        let (debug, release, js) = (&debug[index], &release[index], &js[index]);
        if debug != js || release != js {
            wrong.push(format!("{body}\n  debug {debug}, release {release}\n  browser      {js}"));
        } else if index > 0 && debug == untouched {
            wrong.push(format!("{body}\n  changes nothing"));
        }
    }
}

// L7-F12: in the browser `if let Some(item) = self.item.as_mut()` gave a copy
// of a value whose type is from outside the module, and the write was lost;
// and `.copied()` of it gave the borrow, so a write to the copy arrived.
#[test]
fn a_write_through_a_mut_reference_arrives_or_is_refused() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    let mut wrong = Vec::new();
    for body in KEPT {
        match translate_module(&holding(body)) {
            Ok(_) => wrong.push(format!("accepted: {body}")),
            Err(refusal) if !refusal.contains("&mut") => {
                wrong.push(format!("{body}\n  refused for another reason: {refusal}"));
            }
            Err(_) => {}
        }
    }
    compare(&node, "borrowed", &[WRITES, COPIES].concat(), &mut wrong);
    let all = KEPT.len() + WRITES.len() + COPIES.len();
    assert!(wrong.is_empty(), "{} of {all}:\n{}", wrong.len(), wrong.join("\n"));
}

/// Every method that takes an `impl IntoIterator`, given an `Option`, and
/// those that lend its elements, given a `&mut`.
const LISTS: &[&str] = &[
    "s.list.extend(Some(4));",
    "s.list.extend(None::<i32>); s.number = None;",
    "s.list.extend(s.number);",
    "s.list.extend(&s.number);",
    "s.list.extend(s.number.as_mut().copied());",
    "s.list.extend(s.number.take());",
    "s.words.extend(Some(\"cd\".to_owned()));",
    "s.items.extend(s.item.take());",
    "s.owns.extend(s.own); s.own.as_mut().unwrap().x = 5;",
    "s.list = vec![7].into_iter().chain(Some(4)).collect();",
    "s.list = vec![7].into_iter().chain(None).collect();",
    "s.list = s.list.iter().chain(s.number.as_ref()).copied().collect();",
    "s.list = s.list.iter().chain(s.list.first()).copied().collect();",
    "s.list = vec![3].into_iter().zip(s.number).map(|(a, b)| a + b).collect();",
    "s.list = vec![3].into_iter().zip(None::<i32>).map(|(a, b)| a + b).collect();",
    "s.list = IntoIterator::into_iter(s.number).chain(Some(2)).collect();",
    "s.list = vec![1, 2].into_iter().flat_map(|n| if n == 1 { Some(n + 6) } else { None }).collect();",
    "for (a, b) in s.list.iter_mut().zip(Some(4)) { *a += b; }",
    "for (a, b) in s.list.iter_mut().zip(&mut s.number) { *a += *b; *b = 9; }",
    "for (a, b) in s.list.iter_mut().zip(&mut s.owns) { *a += b.x; b.x = 9; }",
    "for n in s.list.iter_mut().chain(&mut s.number) { *n = 9; }",
    "for n in s.list.iter_mut().chain(s.number.as_mut()) { *n = 9; }",
    "let mut more = vec![4]; for n in s.list.iter_mut().chain(&mut more) { *n = 9; } s.list.append(&mut more);",
];

// L7-F12: `Some(x)` is `x` in JavaScript, so what took a list threw, or took
// the letters of a text for its items.
#[test]
fn an_option_is_a_list_of_none_or_one_wherever_rust_takes_it_for_one() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    let mut wrong = Vec::new();
    compare(&node, "lists", LISTS, &mut wrong);
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), LISTS.len(), wrong.join("\n"));
}

/// Runs `bodies`, each in the client module `module` writes for it, in both
/// languages; what was refused, and what they disagree on.
fn disagreements(
    node: &Path,
    directory: &Path,
    bodies: &[String],
    module: impl Fn(&str) -> String,
) -> Vec<String> {
    let mut failures = Vec::new();
    for (batch_index, batch) in bodies.chunks(BATCH).enumerate() {
        let mut translated = Vec::new();
        let mut sources = Vec::new();
        for body in batch {
            match translate_module(&module(body)) {
                Ok(program) => {
                    translated.push(program);
                    sources.push(body);
                }
                Err(refusal) => {
                    failures.push(format!("refused:\n{body}\n--- refusal ---\n{refusal}"));
                }
            }
        }
        let batch_directory = directory.join(format!("b{batch_index}"));
        std::fs::create_dir_all(&batch_directory).unwrap();
        let programs: Vec<&Translated> = translated.iter().collect();
        let [debug, release, js] = everywhere(node, &batch_directory, &programs);
        for (index, body) in sources.iter().enumerate() {
            let (debug, release, js) = (&debug[index], &release[index], &js[index]);
            if debug != js || release != js {
                failures.push(format!(
                    "disagree:\n{body}\n--- rust ---\n{debug}\n--- rust, release ---\n{release}\n--- javascript ---\n{js}\n--- module ---\n{}",
                    translated[index].js
                ));
            }
        }
    }
    failures
}

// L7-F12
#[test]
fn a_held_copy_and_a_failed_assertion_are_the_same_in_rust_and_in_javascript() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    // Each statement in a program of its own: the generated ones may end
    // before they come to it.
    let lets = "let mut a: i32 = 1;\nlet mut b: i64 = 2;\nlet mut c: u8 = 255;\nlet mut n: usize = 3;\n\
                let mut x: f64 = 0.5;\nlet mut s: String = String::from(\"e\");\n\
                let mut v: Vec<i32> = vec![];\nlet mut f: Vec<f64> = vec![];\n";
    let bodies: Vec<String> = HOLDERS
        .iter()
        .chain(ASSERTIONS)
        .map(|statement| body(lets, &[(*statement).to_owned()]))
        .collect();
    let directory = scratch("each");
    let failures = disagreements(&node, &directory, &bodies, module);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    assert!(failures.is_empty(), "{}", failures.join("\n\n=====\n\n"));
}

/// The client module of a row: `T`, whose method runs it, with the row's own
/// items and methods. `say!(` adds a value to what is compared.
fn rows_module([items, methods, body]: &[&str; 3]) -> String {
    let [methods, body] =
        [methods, body].map(|text| text.replace("say!(", "said += &format!(\"{};\", "));
    format!(
        "mod program {{
            use rustnative_core::{{EdgeInsets, Event, Node}};
            use rustnative_web::Effects;
            {items}
            #[derive(Debug, Clone, Default, PartialEq)]
            pub struct P {{ pub b: i32, pub c: i32 }}
            #[derive(Debug, Clone, Default, PartialEq)]
            pub struct T {{ pub n: i32, pub v: Vec<i32>, pub p: P }}
            impl T {{
                {methods}
                pub fn row(&mut self) -> String {{ let mut said = String::new(); {body} said }}
            }}
            #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State {{ pub out: String }}
            pub fn run() -> String {{ let mut t = T::default(); t.row() }}
            impl State {{
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {{ self.out = run(); }}
                pub fn view(&self) -> Node {{ Node::label(\"out\", self.out.clone()) }}
            }}
        }}",
    )
}

// L7-F12: `list.contains(&x)` was always true in the browser when the
// variable was called `x`, and fifty other rows meant something else there
// than in Rust, each in silence.
#[test]
fn each_row_means_the_same_in_rust_and_in_javascript() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    let plain = rows::ROWS.iter().map(|body| ["", "", *body]);
    let modules: Vec<String> =
        plain.chain(rows::ROWS_WITH.iter().copied()).map(|row| rows_module(&row)).collect();
    let directory = scratch("rows");
    let failures = disagreements(&node, &directory, &modules, str::to_owned);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    assert!(failures.is_empty(), "{} rows:\n{}", failures.len(), failures.join("\n\n=====\n\n"));
}

#[test]
fn each_row_the_browser_would_run_otherwise_is_refused_with_a_way_on() {
    let wrong: Vec<String> = rows::REFUSED
        .iter()
        .filter_map(|(said, row)| match translate_module(&rows_module(row)) {
            Ok(_) => Some(format!("not refused: {}", row.join(" "))),
            Err(refusal) if refusal.contains(said) => None,
            Err(refusal) => Some(format!("does not say {said:?}: {}\n{refusal}", row.join(" "))),
        })
        .collect();
    assert!(wrong.is_empty(), "{} rows:\n{}", wrong.len(), wrong.join("\n\n=====\n\n"));
}

#[test]
fn generated_programs_mean_the_same_in_rust_and_in_javascript() {
    let Some(node) = rustnative_web_testing::find_node() else {
        eprintln!("skipped: no node (set RUSTNATIVE_NODE; CI sets RUSTNATIVE_NODE_REQUIRED)");
        return;
    };
    let seed = seed();
    // Printed on every run, so a nightly run's rotated seed reproduces.
    eprintln!("RUSTNATIVE_SUBSET_SEED={seed} RUSTNATIVE_SUBSET_CASES={}", cases());
    let mut bytes = [0_u8; 32];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    let mut runner = TestRunner::new_with_rng(
        Config::default(),
        TestRng::from_seed(RngAlgorithm::ChaCha, &bytes),
    );
    let strategy = program();
    let bodies: Vec<String> = std::iter::once(NOT_ITSELF.to_owned())
        .chain((0..cases()).map(|_| strategy.new_tree(&mut runner).unwrap().current()))
        .collect();
    let directory = scratch("generated");
    let failures = disagreements(&node, &directory, &bodies, module);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup of a scratch directory"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    if !failures.is_empty() {
        // The first failure of each kind, so one common kind does not hide
        // the others.
        let kind_of = |failure: &str| -> String {
            if failure.starts_with("refused") {
                failure.split("--- refusal ---\n").nth(1).unwrap_or("").chars().take(90).collect()
            } else {
                "disagree".to_owned()
            }
        };
        let mut kinds: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        let mut shown: Vec<&String> = Vec::new();
        for failure in &failures {
            let count = kinds.entry(kind_of(failure)).or_default();
            if *count == 0 || (shown.len() < 12 && kind_of(failure) == "disagree") {
                shown.push(failure);
            }
            *count += 1;
        }
        eprintln!("failure kinds: {kinds:#?}");
        panic!(
            "{} of {} generated programs failed (seed {seed}; RUSTNATIVE_SUBSET_SEED reproduces):\n\n{}",
            failures.len(),
            bodies.len(),
            shown.iter().map(|failure| failure.as_str()).collect::<Vec<_>>().join("\n\n=====\n\n")
        );
    }
}
