//! The strict version parser against the `semver` crate (L5-F5): both
//! accept and refuse the same strings, and order what they accept alike.

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use proptest::prelude::*;
use rustnative_update::Version;

/// Pieces that make valid and invalid parts: leading zeros, a number one
/// past `u64::MAX`, empty parts, letters where numbers go, a `v` prefix.
fn piece() -> impl Strategy<Value = String> + Clone {
    prop::sample::select(vec![
        "0",
        "1",
        "2",
        "9",
        "10",
        "01",
        "00",
        "18446744073709551615",
        "18446744073709551616",
        "x",
        "alpha",
        "beta",
        "rc",
        "a-b",
        "-",
        "",
        "1a",
        "A",
        "v1",
        " 1",
        "é",
    ])
    .prop_map(str::to_owned)
}

fn text(
    core: impl Strategy<Value = String>,
    identifier: impl Strategy<Value = String> + Clone,
) -> impl Strategy<Value = String> {
    (
        prop::collection::vec(core, 1..5),
        prop::option::of(prop::collection::vec(identifier.clone(), 1..4)),
        prop::option::of(prop::collection::vec(identifier, 1..3)),
    )
        .prop_map(|(core, pre, build)| {
            let mut text = core.join(".");
            if let Some(pre) = pre {
                text = format!("{text}-{}", pre.join("."));
            }
            if let Some(build) = build {
                text = format!("{text}+{}", build.join("."));
            }
            text
        })
}

/// Mostly valid versions, to compare their order.
fn valid() -> impl Strategy<Value = String> {
    let number = prop::sample::select(vec!["0", "1", "2", "10"]).prop_map(str::to_owned);
    let identifier =
        prop::sample::select(vec!["0", "1", "2", "10", "alpha", "beta", "a-b", "-", "1a"])
            .prop_map(str::to_owned);
    (
        number.clone(),
        number.clone(),
        number,
        prop::collection::vec(identifier.clone(), 0..4),
        prop::collection::vec(identifier, 0..2),
    )
        .prop_map(|(major, minor, patch, pre, build)| {
            let mut text = format!("{major}.{minor}.{patch}");
            if !pre.is_empty() {
                text = format!("{text}-{}", pre.join("."));
            }
            if !build.is_empty() {
                text = format!("{text}+{}", build.join("."));
            }
            text
        })
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn the_parser_accepts_exactly_what_semver_accepts(text in text(piece(), piece())) {
            let ours = text.parse::<Version>();
            let oracle = semver::Version::parse(&text);
            prop_assert_eq!(ours.is_ok(), oracle.is_ok(), "{:?}: ours {:?}, semver {:?}", text, ours, oracle);
            if let Ok(ours) = ours {
                prop_assert_eq!(ours.as_str(), text.as_str());
            }
        }

        #[test]
        fn precedence_is_semvers(left in valid(), right in valid()) {
            let (ours_left, ours_right) = (left.parse::<Version>().unwrap(), right.parse::<Version>().unwrap());
            let (oracle_left, oracle_right) =
                (semver::Version::parse(&left).unwrap(), semver::Version::parse(&right).unwrap());
            prop_assert_eq!(ours_left.precedence(&ours_right), oracle_left.cmp_precedence(&oracle_right), "{} vs {}", left, right);
        }
    }
}

#[test]
fn the_specifications_examples_are_in_order() {
    // Semantic Versioning 2.0.0, item 11.
    let ordered = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "2.0.0",
        "2.1.0",
        "2.1.1",
    ];
    for pair in ordered.windows(2) {
        let (a, b) = (pair[0].parse::<Version>().unwrap(), pair[1].parse::<Version>().unwrap());
        assert_eq!(a.precedence(&b), std::cmp::Ordering::Less, "{} < {}", pair[0], pair[1]);
    }
    let (a, b) = ("1.0.0+a".parse::<Version>().unwrap(), "1.0.0+b".parse::<Version>().unwrap());
    assert_eq!(a.precedence(&b), std::cmp::Ordering::Equal, "build metadata is ignored");
}

#[test]
fn malformed_versions_are_refused() {
    // L5-F5: each of these used to be read as some other version.
    for text in [
        "v2.0.0",
        "1.2.x",
        "01.0.0",
        "1.0.123456789012345678901",
        "1.2",
        "1.2.0 ",
        "1.0.0-",
        "1.0.0-01",
        r"..\x",
    ] {
        assert!(text.parse::<Version>().is_err(), "{text:?}");
    }
}
