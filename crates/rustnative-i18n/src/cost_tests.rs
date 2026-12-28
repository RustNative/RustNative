//! The parser and the checks take steps in proportion to the file
//! (L2-F30; U33 re-review 1, N1–N3): counted, not timed, so the bound
//! holds on any machine and under load.

use std::fmt::Write as _;

use super::*;

/// The steps `run` takes.
fn steps(run: impl FnOnce()) -> usize {
    STEPS.with(|steps| steps.set(0));
    run();
    STEPS.with(std::cell::Cell::get)
}

/// Four times the input costs at most five times the steps.
fn assert_linear(small: usize, large: usize) {
    assert!(small > 0, "nothing was counted");
    assert!(large <= small * 5, "{small} steps, then {large} for four times the input");
}

/// The errors `file` has as the source locale's catalogue, and the steps
/// finding them took.
fn errors(file: &str) -> (Vec<crate::CatalogueError>, usize) {
    let mut errors = Vec::new();
    let steps =
        steps(|| errors = Catalogues::parse("en", &[("en", file)]).unwrap_err().errors().to_vec());
    (errors, steps)
}

// N1: each undefined term is reported once, without rescanning the
// errors already found.
#[test]
fn undefined_terms_are_reported_in_linear_steps() {
    let check = |n: usize| {
        let mut file = String::new();
        for k in 0..n {
            writeln!(file, "m{k} = {{-u{k}}}").unwrap();
        }
        let (errors, steps) = errors(&file);
        assert_eq!(errors.len(), n, "one error per undefined term");
        steps
    };
    assert_linear(check(2_000), check(8_000));
}

// N2: a term that fails is evaluated once, not once per reference.
#[test]
fn a_failing_term_is_evaluated_once() {
    let check = |n: usize| {
        let mut file = String::from("-ok = o\n-w =");
        file.push_str(&" {-ok}".repeat(n));
        file.push_str(" {-missing}\n");
        for k in 0..n {
            writeln!(file, "m{k} = {{-w}}").unwrap();
        }
        let (errors, steps) = errors(&file);
        assert_eq!(errors.len(), 1, "{errors:?}");
        steps
    };
    assert_linear(check(500), check(2_000));
}

// N3: continuation lines lose their common indentation in one pass.
#[test]
fn dedenting_takes_linear_steps() {
    let check = |n: usize| {
        let file = format!("a = start\n{}", "        line\n".repeat(n));
        steps(|| {
            parse(&file).unwrap();
        })
    };
    assert_linear(check(5_000), check(20_000));
}

// A selector's keys are checked for duplicates without rescanning them.
#[test]
fn many_variants_take_linear_steps() {
    let check = |n: usize| {
        let mut file = String::from("a = { $v ->\n");
        for k in 0..n {
            writeln!(file, "    [k{k}] {k}").unwrap();
        }
        file.push_str("   *[other] x\n}\n");
        steps(|| {
            parse(&file).unwrap();
        })
    };
    assert_linear(check(1_000), check(4_000));
}
