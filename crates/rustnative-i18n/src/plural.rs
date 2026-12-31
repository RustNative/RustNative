//! CLDR cardinal plural rules for every language CLDR has them for, read
//! from the vendored `data/plurals.xml` (Unicode CLDR 49; see
//! `VENDORED.md`).
//!
//! The file is the rules' only copy: it is embedded, and its rules are
//! parsed the first time a category is asked for. Nothing is transcribed,
//! so nothing can drift from the data; the tests check every `@integer`
//! and `@decimal` sample the file gives against the category it names.
//!
//! A language CLDR has no rules for has only `other`, as CLDR's `root`
//! does; [`plural_categories`] says which languages those are, so a
//! catalogue that selects plurals in one can be refused.

use std::collections::BTreeMap;
use std::sync::OnceLock;

/// CLDR's `plurals.xml` (cardinal rules), as published.
const PLURALS_XML: &str = include_str!("../data/plurals.xml");

/// A plural category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluralCategory {
    /// `zero`.
    Zero,
    /// `one`.
    One,
    /// `two`.
    Two,
    /// `few`.
    Few,
    /// `many`.
    Many,
    /// `other`.
    Other,
}

impl PluralCategory {
    /// Its name in a catalogue (`one`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }

    /// The category named `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "zero" => Self::Zero,
            "one" => Self::One,
            "two" => Self::Two,
            "few" => Self::Few,
            "many" => Self::Many,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

/// 10^18: `i` is kept modulo this, which every modulus CLDR uses divides.
const SPAN: u64 = 1_000_000_000_000_000_000;

/// A number as CLDR's rules see it (TR35, "Plural Operand Meanings"): `i`
/// the integer digits, `v`/`f` the visible fraction digits with trailing
/// zeros, `w`/`t` without them, `e` the compact exponent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Operands {
    /// `i` modulo 10^18.
    i: u64,
    /// The integer part is 10^18 or more: it equals no value a rule names.
    big: bool,
    v: u64,
    /// `f` and `t` modulo 10^18, and whether either has a significant
    /// digit before its last 18: then it equals no value a rule names, and
    /// `n` is not whole.
    f: u64,
    f_big: bool,
    w: u64,
    t: u64,
    t_big: bool,
    e: u64,
}

/// The value of the last 18 of `digits` (ASCII), and whether a significant
/// digit came before them.
fn digits_value(digits: &str) -> (u64, bool) {
    let digits = digits.trim_start_matches('0');
    let skip = digits.len().saturating_sub(18);
    let value =
        digits.bytes().skip(skip).fold(0_u64, |value, digit| value * 10 + u64::from(digit - b'0'));
    (value, skip > 0)
}

impl Operands {
    /// A whole number.
    pub(crate) const fn integer(n: i64) -> Self {
        let magnitude = n.unsigned_abs();
        Self {
            i: magnitude % SPAN,
            big: magnitude >= SPAN,
            v: 0,
            f: 0,
            f_big: false,
            w: 0,
            t: 0,
            t_big: false,
            e: 0,
        }
    }

    /// The number written `text`: `-12`, `1.50`, or CLDR's compact
    /// notation (`1.1c6`). `None` for anything else (`NaN`, `inf`).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('-').unwrap_or(text);
        let (mantissa, exponent) = match text.split_once(['c', 'e']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<u64>().ok()?),
            None => (text, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if whole.is_empty() || !all_digits(whole) || !all_digits(fraction) {
            return None;
        }
        // The compact exponent moves the decimal point right.
        let shift = usize::try_from(exponent).ok()?;
        let (moved, fraction) = fraction.split_at(shift.min(fraction.len()));
        let zeros = "0".repeat(shift.saturating_sub(moved.len()).min(64));
        let (i, big) = digits_value(&format!("{whole}{moved}{zeros}"));
        let trimmed = fraction.trim_end_matches('0');
        let (f, f_big) = digits_value(fraction);
        let (t, t_big) = digits_value(trimmed);
        Some(Self {
            i,
            big,
            v: u64::try_from(fraction.len()).unwrap_or(u64::MAX),
            f,
            f_big,
            w: u64::try_from(trimmed.len()).unwrap_or(u64::MAX),
            t,
            t_big,
            e: exponent,
        })
    }
}

/// An operand a rule reads.
#[derive(Debug, Clone, Copy)]
enum Operand {
    N,
    I,
    V,
    W,
    F,
    T,
    E,
}

/// `operand [% modulus] (= | !=) ranges`.
#[derive(Debug, Clone)]
struct Relation {
    operand: Operand,
    modulus: Option<u64>,
    negated: bool,
    ranges: Vec<(u64, u64)>,
}

impl Relation {
    fn holds(&self, number: &Operands) -> bool {
        // `n` equals a listed (whole) value only when its fraction is zero;
        // `n` and `i` equal none when they are too big, unless taken modulo.
        let (value, whole, sized) = match self.operand {
            Operand::N => (number.i, number.f == 0 && !number.f_big, !number.big),
            Operand::I => (number.i, true, !number.big),
            Operand::V => (number.v, true, true),
            Operand::W => (number.w, true, true),
            Operand::F => (number.f, true, !number.f_big),
            Operand::T => (number.t, true, !number.t_big),
            Operand::E => (number.e, true, true),
        };
        let (value, comparable) = match self.modulus {
            Some(modulus) if modulus != 0 => (value % modulus, whole),
            _ => (value, whole && sized),
        };
        let found =
            comparable && self.ranges.iter().any(|(low, high)| (*low..=*high).contains(&value));
        found != self.negated
    }
}

/// `and`-groups joined by `or`; empty is always true (`other`).
type Condition = Vec<Vec<Relation>>;

fn parse_relation(relation: &str) -> Option<Relation> {
    let (left, negated, right) = if let Some((left, right)) = relation.split_once("!=") {
        (left, true, right)
    } else {
        let (left, right) = relation.split_once('=')?;
        (left, false, right)
    };
    let (operand, modulus) = match left.split_once('%') {
        Some((operand, modulus)) => (operand, Some(modulus.trim().parse().ok()?)),
        None => (left, None),
    };
    let operand = match operand.trim() {
        "n" => Operand::N,
        "i" => Operand::I,
        "v" => Operand::V,
        "w" => Operand::W,
        "f" => Operand::F,
        "t" => Operand::T,
        "e" | "c" => Operand::E,
        _ => return None,
    };
    let ranges = right
        .split(',')
        .map(|range| {
            let range = range.trim();
            let (low, high) = range.split_once("..").unwrap_or((range, range));
            Some((low.trim().parse().ok()?, high.trim().parse().ok()?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Relation { operand, modulus, negated, ranges })
}

fn parse_condition(text: &str) -> Option<Condition> {
    if text.trim().is_empty() {
        return Some(Vec::new());
    }
    text.split(" or ")
        .map(|all| all.split(" and ").map(|relation| parse_relation(relation.trim())).collect())
        .collect()
}

/// One `<pluralRules>` block: its rules in order, and each rule's samples.
#[derive(Debug)]
struct RuleSet {
    rules: Vec<(PluralCategory, Condition)>,
    /// The tests' data.
    #[cfg(test)]
    samples: Vec<(PluralCategory, String)>,
}

/// The rule sets, and each locale's (`pt_pt`, lower case) index into them.
struct Rules {
    sets: Vec<RuleSet>,
    locales: BTreeMap<String, usize>,
}

/// The text between the next `start` after `from` and the `end` after it,
/// and where that `end` ends.
fn between<'a>(text: &'a str, from: usize, start: &str, end: &str) -> Option<(&'a str, usize)> {
    let open = from + text.get(from..)?.find(start)? + start.len();
    let close = open + text.get(open..)?.find(end)?;
    Some((text.get(open..close)?, close + end.len()))
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let mut rules = Rules { sets: Vec::new(), locales: BTreeMap::new() };
        let cardinal = between(PLURALS_XML, 0, "<plurals type=\"cardinal\">", "</plurals>")
            .map_or("", |(cardinal, _)| cardinal);
        let mut at = 0;
        while let Some((block, after)) = between(cardinal, at, "<pluralRules ", "</pluralRules>") {
            at = after;
            let Some((locales, _)) = between(block, 0, "locales=\"", "\"") else { continue };
            let mut set = RuleSet {
                rules: Vec::new(),
                #[cfg(test)]
                samples: Vec::new(),
            };
            let mut from = 0;
            while let Some((rule, after)) = between(block, from, "<pluralRule ", "</pluralRule>") {
                from = after;
                let Some((count, _)) = between(rule, 0, "count=\"", "\"") else { continue };
                let Some(category) = PluralCategory::parse(count) else { continue };
                let body = rule.split_once('>').map_or("", |(_, body)| body);
                let condition = body.split('@').next().unwrap_or(body);
                // A rule that does not parse is left out; the tests count
                // the rules read against the file's, so none is.
                let Some(condition) = parse_condition(condition) else { continue };
                set.rules.push((category, condition));
                #[cfg(test)]
                set.samples.push((
                    category,
                    body.split_once('@').map_or("", |(_, samples)| samples).to_owned(),
                ));
            }
            let index = rules.sets.len();
            rules.sets.push(set);
            for locale in locales.split_whitespace() {
                rules.locales.insert(locale.to_ascii_lowercase(), index);
            }
        }
        rules
    })
}

/// The rule set for `locale`: its own (`pt_PT`), else its language's.
fn rule_set(locale: &str) -> Option<&'static RuleSet> {
    let rules = rules();
    let mut key = locale.replace('-', "_").to_ascii_lowercase();
    loop {
        if let Some(index) = rules.locales.get(&key) {
            return rules.sets.get(*index);
        }
        key.truncate(key.rfind('_')?);
    }
}

/// The category of `number` in `locale`.
pub(crate) fn category_of(locale: &str, number: &Operands) -> PluralCategory {
    rule_set(locale)
        .and_then(|set| {
            set.rules.iter().find_map(|(category, condition)| {
                let holds = condition.is_empty()
                    || condition
                        .iter()
                        .any(|all| all.iter().all(|relation| relation.holds(number)));
                holds.then_some(*category)
            })
        })
        .unwrap_or(PluralCategory::Other)
}

/// The category of whole number `n` in `locale`, by CLDR's cardinal rules:
/// a region's own where CLDR has them (`pt-PT`), else the language's
/// (`pl` for `pl-PL`). A language CLDR has no rules for answers `other`.
#[must_use]
pub fn plural_category(locale: &str, n: i64) -> PluralCategory {
    category_of(locale, &Operands::integer(n))
}

/// The categories `locale` uses, in CLDR's order, or `None` when CLDR has
/// no plural rules for its language.
#[must_use]
pub fn plural_categories(locale: &str) -> Option<Vec<PluralCategory>> {
    rule_set(locale).map(|set| set.rules.iter().map(|(category, _)| *category).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use PluralCategory::{Few, Many, One, Other, Two, Zero};

    /// Every number a sample list names: `0~15, 100, …`; a range steps
    /// through its last digit (`0.0~1.5` by tenths).
    fn expand(list: &str) -> Vec<String> {
        let mut numbers = Vec::new();
        for item in list.split(',').map(str::trim) {
            if item.is_empty() || item == "…" {
                continue;
            }
            let Some((low, high)) = item.split_once('~') else {
                numbers.push(item.to_owned());
                continue;
            };
            assert!(!item.contains('c'), "a compact range: {item}");
            let digits = low.split_once('.').map_or(0, |(_, fraction)| fraction.len());
            let scaled = |text: &str| text.replace('.', "").parse::<u64>().unwrap();
            for value in scaled(low)..=scaled(high) {
                numbers.push(if digits == 0 {
                    value.to_string()
                } else {
                    let text = format!("{value:0width$}", width = digits + 1);
                    let (whole, fraction) = text.split_at(text.len() - digits);
                    format!("{whole}.{fraction}")
                });
            }
        }
        numbers
    }

    #[test]
    fn every_cldr_sample_takes_the_category_cldr_names() {
        let rules = rules();
        assert_eq!(
            PLURALS_XML.matches("<pluralRule ").count(),
            rules.sets.iter().map(|set| set.rules.len()).sum::<usize>(),
            "every rule in the file parses"
        );
        assert!(rules.locales.len() > 200, "{} locales", rules.locales.len());
        let mut checked = 0;
        for (locale, index) in &rules.locales {
            for (category, samples) in &rules.sets[*index].samples {
                for list in samples.split('@').filter(|list| !list.trim().is_empty()) {
                    let (kind, list) = list.split_once(' ').unwrap_or((list, ""));
                    assert!(kind == "integer" || kind == "decimal", "{locale}: @{kind}");
                    for number in expand(list) {
                        let operands = Operands::parse(&number).unwrap();
                        assert_eq!(
                            category_of(locale, &operands),
                            *category,
                            "{locale} {number} (@{kind})"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 10_000, "{checked} samples");
    }

    #[test]
    fn the_shipped_languages_keep_their_categories() {
        let cases: &[(&str, &[(i64, PluralCategory)])] = &[
            ("en", &[(0, Other), (1, One), (2, Other), (11, Other)]),
            ("de", &[(1, One), (5, Other)]),
            ("fr", &[(0, One), (1, One), (2, Other), (1_000_000, Many)]),
            (
                "ar",
                &[(0, Zero), (1, One), (2, Two), (3, Few), (103, Few), (11, Many), (100, Other)],
            ),
            ("he", &[(1, One), (2, Two), (3, Other), (20, Other)]),
            ("pl", &[(1, One), (2, Few), (22, Few), (5, Many), (12, Many), (0, Many)]),
            ("ru", &[(1, One), (21, One), (11, Many), (2, Few), (24, Few), (0, Many)]),
            ("ja", &[(1, Other), (2, Other)]),
        ];
        for (locale, samples) in cases {
            for (n, expected) in *samples {
                assert_eq!(plural_category(locale, *n), *expected, "{locale} {n}");
            }
        }
        assert_eq!(plural_category("pl-PL", 3), Few, "by language");
        assert_eq!(plural_category("ru", i64::MIN), Many, "the extremes do not overflow");
        assert_eq!(plural_category("ru", 1_000_000_000_000_000_001), One, "taken modulo");
        assert_eq!(plural_categories("pl"), Some(vec![One, Few, Many, Other]));
        assert_eq!(plural_categories("ja"), Some(vec![Other]));
        assert_eq!(plural_categories("tlh"), None);
        for category in [Zero, One, Two, Few, Many, Other] {
            assert_eq!(PluralCategory::parse(category.name()), Some(category));
        }
    }

    #[test]
    fn operands_follow_tr35() {
        let parsed = Operands::parse("1.1c6").unwrap();
        assert_eq!((parsed.i, parsed.v, parsed.f, parsed.e), (1_100_000, 0, 0, 6));
        let parsed = Operands::parse("-1.50").unwrap();
        assert_eq!((parsed.i, parsed.v, parsed.f, parsed.w, parsed.t), (1, 2, 50, 1, 5));
        assert!(Operands::parse("1.").is_some() && Operands::parse(".5").is_none());
        assert!(Operands::parse("NaN").is_none() && Operands::parse("inf").is_none());
        let parsed = Operands::parse("0.5000000000000000000").unwrap();
        assert!(parsed.f_big && !parsed.t_big && parsed.t == 5, "{parsed:?}");
    }

    #[test]
    fn a_relation_reads_each_operand() {
        let holds = |relation: &str, number: &str| {
            let relation = parse_relation(relation).expect(relation);
            relation.holds(&Operands::parse(number).expect(number))
        };
        for relation in ["i = 1", "v = 2", "w = 1", "f = 50", "t = 5", "e = 0", "i % 10 != 2..9"] {
            assert!(holds(relation, "1.50"), "{relation}");
            assert!(!holds(relation, "2.1255c1") || relation.starts_with('i'), "{relation}");
        }
        assert!(holds("n = 3", "3.0") && !holds("n = 3", "3.5"));
        // No number has a rest by 0: as if it did not ask for one.
        assert!(holds("n % 0 = 3", "3") && !holds("n % 0 = 3", "4"));
        assert!(parse_relation("x = 1").is_none());
    }

    #[test]
    fn what_stands_between_ends_after_its_end() {
        assert_eq!(between("-<a>x</a>y", 1, "<a>", "</a>"), Some(("x", 9)));
        assert_eq!(between("-<a>x</a>y", 2, "<a>", "</a>"), None);
    }
}
