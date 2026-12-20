//! Number arguments: decimals select plural categories by CLDR's rules
//! for them (L2-F16), and the host writes the digits (L2-F15).

#![allow(clippy::unwrap_used, reason = "a failed expectation is the test failing")]

use rustnative_i18n::{Arg, Catalogues};

#[test]
fn a_decimal_selects_its_own_category() {
    let en = "km = { $d ->\n    [one] { $d } kilometre\n   *[other] { $d } kilometres\n}\n";
    let catalogues = Catalogues::parse("en", &[("en", en)]).unwrap();
    let format = |value: f64, digits: u8| {
        catalogues.format("en", "km", &[("d", Arg::Decimal(value, digits))])
    };
    // English: `1` is one, `1.0` and `1.5` are other.
    assert_eq!(format(1.0, 0), "\u{2068}1\u{2069} kilometre");
    assert_eq!(format(1.0, 1), "\u{2068}1.0\u{2069} kilometres");
    assert_eq!(format(1.5, 1), "\u{2068}1.5\u{2069} kilometres");
}

fn isolated(text: &str) -> String {
    format!("\u{2068}{text}\u{2069}")
}

#[test]
fn numbers_are_written_by_the_formatter_given() {
    // L2-F15: the host writes the digits of a number placeable.
    let catalogues = Catalogues::parse(
        "en",
        &[("en", "total = { $n ->\n    [one] One item\n   *[other] { $n } items\n}\n")],
    )
    .unwrap();
    let grouped = |value: f64, _decimals: u8| format!("<{value}>");
    assert_eq!(
        catalogues.format_with("en", "total", &[("n", Arg::Number(1234))], &grouped),
        format!("{} items", isolated("<1234>"))
    );
}
