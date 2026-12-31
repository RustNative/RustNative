//! `src/formats.txt` and what `Formats` writes from it (L2-F15, the web's
//! half), against Node's `Intl`, from which the table is made.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in a test is the test failing"
)]

use std::path::Path;
use std::process::Command;

use rustnative_i18n::{Formats, minor_digits};

fn node() -> Command {
    Command::new(std::env::var_os("RUSTNATIVE_NODE").unwrap_or_else(|| "node".into()))
}

/// Which Node was asked, for a text that differs: two with the same CLDR need
/// not write the same.
fn versions() -> String {
    let says =
        "const v = process.versions; `Node ${v.node}, V8 ${v.v8}, ICU ${v.icu}, CLDR ${v.cldr}`";
    let run = node().args(["-p", says]).output().unwrap();
    String::from_utf8_lossy(&run.stdout).trim().to_owned()
}

/// What the table's generator writes with `args`; `None` where there is no
/// Node with the table's version of CLDR to ask. Which version that is stands
/// in the generator, and nowhere here.
fn generator(args: &[&str]) -> Option<String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/cldr/formats.mjs");
    let run = match node().arg(script).args(args).output() {
        Ok(run) => run,
        Err(error) => {
            not_asked(&format!("no Node.js (set RUSTNATIVE_NODE): {error}"), required());
            return None;
        }
    };
    let error = String::from_utf8_lossy(&run.stderr);
    if run.status.code() == Some(3) {
        let why = format!(
            "another Node.js is needed, or a table of another CLDR (docs/vendored-data.md): {}",
            error.trim()
        );
        not_asked(&why, required());
        return None;
    }
    assert!(run.status.success(), "{error}");
    Some(String::from_utf8(run.stdout).unwrap())
}

/// Whether Node.js has to be here: CI sets this, and so does
/// `tools/gate/gate.sh`, unless it is told to do without.
fn required() -> bool {
    std::env::var_os("RUSTNATIVE_NODE_REQUIRED").is_some()
}

/// Says that this test asked nothing, and why: in words that the gate counts
/// (`not_proved` in `tools/gate/instruments.sh`), to the process's own error
/// stream, since the harness keeps what a passing test prints to itself.
///
/// # Panics
///
/// Node.js is `required`.
fn not_asked(why: &str, required: bool) {
    assert!(
        !required,
        "this test must ask Node.js here (RUSTNATIVE_NODE_REQUIRED), and could not: {why}"
    );
    let thread = std::thread::current();
    let said = format!("\nskipped {}: {why}\n", thread.name().unwrap_or("a test of formats.rs"));
    std::io::Write::write_all(&mut std::io::stderr(), said.as_bytes()).unwrap();
}

// Both tests below were green in CI without a Node of the table's version.
#[test]
#[should_panic(expected = "could not: another Node.js is needed")]
fn a_node_that_is_required_and_cannot_answer_fails_the_test() {
    not_asked("another Node.js is needed: it has CLDR 1.0", true);
}

#[test]
fn the_table_is_what_its_generator_writes() {
    let Some(written) = generator(&[]) else { return };
    let table = include_str!("../src/formats.txt").replace("\r\n", "\n");
    let other = written.lines().zip(table.lines()).find(|(new, old)| new != old);
    assert!(
        written == table,
        "{} writes another table than src/formats.txt; the first other line: {other:?}\n\
         the table is written anew with: node tools/cldr/formats.mjs",
        versions()
    );
}

#[test]
fn every_locale_writes_what_cldr_says() {
    let Some(samples) = generator(&["--samples"]) else { return };
    let mut wrong = Vec::new();
    let mut locales = 0;
    let mut monies = 0;
    for line in samples.lines() {
        let (tag, texts) = line.split_once('\t').unwrap();
        let formats = Formats::of(tag).expect(tag);
        // What a page brings to a browser writes the same.
        assert_eq!(Formats::from_row(&formats.row()).as_ref(), Some(&formats), "{tag}");
        let mut written = vec![
            formats.number(7.0, 0),
            formats.number(1234.5, 1),
            formats.number(-12_345_678.25, 2),
        ];
        written.extend([5.0, -1234.0].map(|value| formats.percent(value)));
        for code in ["USD", "EUR", "JPY", "CHF", "KWD", "XOF"] {
            written.extend([1234.56, -1_234_567.0].map(|sum| formats.currency(sum, code)));
        }
        written.extend([0, 5, 12, 19].map(|hour| formats.time(hour, 5, 9).unwrap()));
        written.extend(
            [(2026, 9, 4), (1999, 12, 31)]
                .map(|(y, m, d)| formats.date(y, m, d).unwrap_or_default()),
        );
        written.extend((0..12).map(|month: u8| {
            formats.long_date(2020 + i32::from(month), month + 1, 1 + 2 * month).unwrap()
        }));
        let mut texts = texts.split('\t');
        for (written, said) in written.iter().zip(texts.by_ref().take(written.len())) {
            if written != said {
                wrong.push(format!("{tag}: {written:?}, CLDR {said:?}"));
            }
        }
        // Then every currency there is, an amount and a negative one.
        let mut amount = 1_234_567.25;
        for (code, said) in texts.filter_map(|text| text.split_at_checked(3)) {
            let written = formats.currency(amount, code);
            if written != said {
                wrong.push(format!("{tag}: {written:?}, CLDR {said:?} for {code}"));
            }
            amount = -amount;
            monies += 1;
        }
        locales += 1;
    }
    assert!(locales > 900, "{locales} locales");
    assert!(monies > locales * 2 * 150, "{monies} amounts of money");
    assert!(wrong.is_empty(), "{} wrong, by {}:\n{}", wrong.len(), versions(), wrong.join("\n"));
}

/// CLDR's aliases are not among the files in `data/`; Node has them.
#[test]
fn an_old_language_code_is_what_cldr_says_it_is() {
    if generator(&["--samples"]).is_none() {
        return;
    }
    for old in ["iw", "in", "ji", "iw-IL"] {
        let ask = format!("Intl.getCanonicalLocales('{old}')[0]");
        let run = node().args(["-p", &ask]).output().unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        assert_eq!(rustnative_i18n::normalize_locale(old), said.trim(), "{old}, by {}", versions());
    }
}

#[test]
fn a_locale_writes_by_its_own_customs() {
    let of = |tag: &str| Formats::of(tag).expect(tag);
    for (tag, number) in [
        ("en", "-1,234,567.5"),
        ("de_de", "-1.234.567,5"),
        ("de-CH", "-1'234'567.5"),
        ("hi", "-12,34,567.5"),
        ("ar-EG", "\u{61c}-١٬٢٣٤٬٥٦٧٫٥"),
        ("sr-Latn-RS", "-1.234.567,5"),
    ] {
        assert_eq!(of(tag).number(-1_234_567.5, 1), number, "{tag}");
    }
    // Hong Kong's are its own, by both its names.
    for tag in ["zh-HK", "zh-Hant-HK"] {
        assert_eq!(of(tag).date(2026, 9, 4).unwrap(), "4/9/2026", "{tag}");
    }
    // The euro stands elsewhere than all else, with other signs, and some symbols have a mark.
    assert_eq!(of("en-SE").currency(5.0, "EUR"), "€5.00");
    assert_eq!(of("en-SE").currency(5.0, "GBP"), "5,00\u{a0}£");
    assert_eq!(of("es-CL").currency(5.0, "USD"), "US$5,00");
    assert_eq!(of("ja").currency(1235.0, "JPY"), "￥1,235");
    assert_eq!(of("ar-EG").currency(5.0, "KWD"), "\u{200f}٥٫٠٠٠\u{a0}د.ك.\u{200f}");
    // Marathi groups its money otherwise than its numbers.
    assert_eq!(of("mr").currency(1_234_567.0, "INR"), "₹१,२३४,५६७.००");
    assert_eq!(of("mr").number(1_234_567.0, 0), "१२,३४,५६७");
    // Spanish groups from five digits on.
    assert_eq!(of("es").number(1234.0, 0), "1234");
    assert_eq!(of("es").number(12_345.0, 0), "12.345");
    assert_eq!(of("es-MX").number(1234.0, 0), "1,234");
    // The dollar of the country is `$`, another's says whose it is.
    assert_eq!(of("en-CA").currency(5.0, "cad"), "$5.00");
    assert_eq!(of("en-CA").currency(5.0, "USD"), "US$5.00");
    assert_eq!(of("en").currency(5.0, "XYZ"), "XYZ\u{a0}5.00", "no currency anybody knows");
    // Units of account, which Node does not list among its currencies.
    assert_eq!(["CLF", "UYW", "UYI"].map(minor_digits), [4, 4, 0]);
    assert_eq!(of("ko").time(19, 5, 9).unwrap(), "오후 7:05:09");
    assert_eq!(of("tr").percent(5.0), "%5");
    // Nothing is no negative number, and 11 at night is an hour.
    assert_eq!(of("en").number(0.0, 1), "0.0");
    assert_eq!(of("en").percent(0.0), "0%");
    assert_eq!(of("en").currency(0.0, "USD"), "$0.00");
    assert_eq!(of("de").time(23, 5, 9).unwrap(), "23:05:09");
    assert_eq!(of("de").number(f64::NEG_INFINITY, 0), "-∞");
    assert_eq!(of("pl").long_date(2026, 9, 4).unwrap(), "piątek, 4 września 2026");
    assert_eq!(of("ja").long_date(2026, 9, 4).unwrap(), "2026年9月4日金曜日");
    assert_eq!(of("en").long_date(2000, 2, 29).unwrap(), "Tuesday, February 29, 2000");
    assert_eq!(of("en").long_date(i32::MIN, 1, 1).unwrap(), "Tuesday, January 1, -2147483648");
    // No clock and no calendar has these.
    assert_eq!(of("de").time(24, 0, 0), None);
    assert_eq!(of("de").date(2026, 13, 1), None);
    assert_eq!(of("de").long_date(2026, 1, 0), None);
    assert_eq!(Formats::of("xx"), None);
    assert_eq!(Formats::of(""), None);
}

#[test]
fn rows_answer_for_a_locale_as_the_table_does() {
    let rows = ["de", "zh-Hant"].map(|tag| (tag.to_owned(), Formats::of(tag).unwrap())).into();
    for (locale, tag) in [("de-AT", Some("de")), ("zh-TW", Some("zh-Hant")), ("fr", None)] {
        assert_eq!(Formats::among(locale, &rows), tag.map(|tag| &rows[tag]), "{locale}");
    }
}

// No locale of CLDR 48 has money whose last group differs from its numbers',
// nor money or percentages that ask for another count of digits ahead of it.
#[test]
fn money_and_percentages_are_grouped_by_counts_of_their_own() {
    let mut parts: Vec<String> =
        Formats::of("en").unwrap().row().split('\n').map(str::to_owned).collect();
    // Four digits in each group, and two at least before the last.
    parts[1].push_str("|4|4|2");
    parts[2] = parts[2].replacen("|3|3|1", "|4|4|2", 1);
    let formats = Formats::from_row(&parts.join("\n")).unwrap();
    for (value, number, percent, money) in [
        (12_345.0, "12,345", "12345%", "$12345.00"),
        (123_456_789.0, "123,456,789", "1,2345,6789%", "$1,2345,6789.00"),
    ] {
        assert_eq!(formats.number(value, 0), number);
        assert_eq!(formats.percent(value), percent);
        assert_eq!(formats.currency(value, "USD"), money);
    }
    // Two whose percentages differ in it.
    for (tag, number, percent) in [
        ("blo", "12\u{a0}345", "%\u{a0}1\u{a0}23\u{a0}45"),
        ("tok", "1\u{a0}23\u{a0}45", "12\u{a0}345%"),
    ] {
        let formats = Formats::of(tag).unwrap();
        assert_eq!(formats.number(12_345.0, 0), number, "{tag}");
        assert_eq!(formats.percent(12_345.0), percent, "{tag}");
    }
}

#[test]
fn a_row_that_is_none_is_refused() {
    let row = Formats::of("de").unwrap().row();
    assert!(row.len() < 1024, "{} bytes", row.len());
    for broken in [
        "",
        "\n\n\n\n\n\n\n",
        row.get(1..).unwrap(),
        &row.replace("|3|3|", "|0|0|"),
        &format!("{row}\n"),
    ] {
        assert_eq!(Formats::from_row(broken), None, "{broken:?}");
    }
}
