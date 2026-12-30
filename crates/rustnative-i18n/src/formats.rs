//! How a locale writes numbers, money, percentages, times and dates, by
//! CLDR's data: for a host whose system has nothing to ask, a server and
//! the browser it sends its pages to among them.
//!
//! The data is `formats.txt`, which `tools/cldr/formats.mjs` writes: in each
//! section, what is written and the locales that write it so. A [`Formats`]
//! is one locale's part of it, some hundred bytes as a text
//! ([`Formats::row`]), so that who has no table can be given the rows it
//! needs.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::candidates;

/// The sections of `formats.txt`, in the order a row has them.
const SECTIONS: [&str; 8] =
    ["number", "percent", "currency", "time", "short", "long", "names", "symbols"];
const NUMBER: usize = 0;
const PERCENT: usize = 1;
const CURRENCY: usize = 2;
const TIME: usize = 3;
const SHORT: usize = 4;
const LONG: usize = 5;
const NAMES: usize = 6;
const SYMBOLS: usize = 7;

type Table = [BTreeMap<&'static str, &'static str>; SECTIONS.len()];

/// `formats.txt`, by section and locale.
fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Table::default();
        let mut section = 0;
        // What it says of itself stands before the first section; `#` is the
        // number in a pattern after it.
        for line in include_str!("formats.txt").lines().skip_while(|line| !line.starts_with('[')) {
            if let Some(name) = line.strip_prefix('[').and_then(|name| name.strip_suffix(']')) {
                section = SECTIONS.iter().position(|known| *known == name).unwrap_or(section);
            } else if let Some((written, tags)) = line.rsplit_once('\t') {
                table[section].extend(tags.split(' ').map(|tag| (tag, written)));
            }
        }
        table
    })
}

/// The symbols in `text` (`USD$,EUR€`), by currency.
fn symbols(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split(',').filter_map(|entry| entry.split_at_checked(3))
}

/// The three counts of digits `parts` goes on with, as [`Number`] has them.
fn grouping<'a>(parts: &mut impl Iterator<Item = &'a str>) -> Option<[usize; 3]> {
    let mut count = || parts.next()?.parse().ok().filter(|count| (1..=9).contains(count));
    Some([count()?, count()?, count()?])
}

/// How one locale writes numbers, money, times and dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Formats([Cow<'static, str>; SECTIONS.len()]);

/// How a locale writes a number.
struct Number<'a> {
    /// Its digit 0; the others follow it in Unicode.
    zero: char,
    decimal: &'a str,
    group: &'a str,
    /// How many digits the last group has, and each before it.
    last: usize,
    before: usize,
    /// How many digits have to stand before the last group.
    ahead: usize,
    /// What stands before a negative number.
    minus: &'a str,
}

impl Number<'_> {
    /// `text`'s ASCII digits as the locale's.
    fn digits(&self, text: &str) -> String {
        let zero = u32::from(self.zero);
        text.chars()
            .map(|c| c.to_digit(10).and_then(|d| char::from_u32(zero + d)).unwrap_or(c))
            .collect()
    }

    /// `value` without its sign.
    fn absolute(&self, value: f64, decimals: u8) -> String {
        if value.is_infinite() {
            return "∞".to_owned();
        }
        if value.is_nan() {
            return "NaN".to_owned();
        }
        let text = format!("{:.*}", usize::from(decimals), value.abs());
        let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
        let grouped = whole.len() >= self.last + self.ahead;
        let mut out = String::new();
        for (at, digit) in whole.chars().enumerate() {
            let ends = (whole.len() - at).checked_sub(self.last);
            if grouped && at > 0 && ends.is_some_and(|left| left % self.before == 0) {
                out.push_str(self.group);
            }
            out.push(digit);
        }
        if !fraction.is_empty() {
            out.push_str(self.decimal);
            out.push_str(fraction);
        }
        self.digits(&out)
    }
}

/// `pattern` with each `{…}` as `field` says.
fn fill(pattern: &str, field: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some((text, (name, after))) =
        rest.split_once('{').and_then(|(text, rest)| Some((text, rest.split_once('}')?)))
    {
        out.push_str(text);
        out.push_str(&field(name));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The day of the week, 0 for Sunday, of a date of the Gregorian calendar
/// (Sakamoto's method).
fn weekday(year: i32, month: u8, day: u8) -> usize {
    const OFFSETS: [i64; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let year = i64::from(year) - i64::from(month < 3);
    let leaps = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    let offset = OFFSETS.get(usize::from(month).wrapping_sub(1)).copied().unwrap_or(0);
    usize::try_from((year + leaps + offset + i64::from(day)).rem_euclid(7)).unwrap_or(0)
}

/// `value` with at least as many digits as its field has letters.
fn padded(value: u8, name: &str) -> String {
    format!("{value:0width$}", width = name.len())
}

/// How many digits `currency` (an ISO 4217 code) has after the point.
#[must_use]
pub fn minor_digits(currency: &str) -> u8 {
    match currency.to_ascii_uppercase().as_str() {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        _ => 2,
    }
}

/// Whether `c` is a currency's sign (Unicode's `Sc`), which stands at the
/// number where letters stand off from it.
const fn is_sign(c: char) -> bool {
    matches!(c, '$' | '¢'..='¥' | '֏' | '؋' | '߾' | '߿' | '৲' | '৳' | '৻' | '૱' | '௹' | '฿' | '៛')
        || matches!(
            c,
            '\u{20a0}'..='\u{20c1}' | '\u{a838}' | '﷼' | '﹩' | '＄' | '￠' | '￡' | '￥' | '￦'
        )
        || matches!(c, '\u{11fdd}'..='\u{11fe0}' | '\u{1e2ff}' | '\u{1ecb0}')
}

impl Formats {
    /// How `locale` (a BCP 47 tag) writes them: by its own entry, or by
    /// that of a locale it falls back to, as a catalogue is chosen (the
    /// crate's "Resolution"). `None` for a language CLDR has no formats of.
    #[must_use]
    pub fn of(locale: &str) -> Option<Self> {
        let table = table();
        let chain = candidates(locale);
        let find =
            |section: usize| chain.iter().find_map(|tag| table[section].get(tag.as_str()).copied());
        let mut out = [const { Cow::Borrowed("") }; SECTIONS.len()];
        for (section, part) in out.iter_mut().enumerate().take(SYMBOLS) {
            *part = find(section)?.into();
        }
        // The least specific first: each says only where it differs.
        let own = std::iter::once("root").chain(chain.iter().rev().map(String::as_str));
        let mut all = BTreeMap::new();
        for text in own.filter_map(|tag| table[SYMBOLS].get(tag)) {
            all.extend(symbols(text));
        }
        let said = all.iter().filter(|(code, symbol)| code != symbol);
        let said: Vec<String> = said.map(|(code, symbol)| format!("{code}{symbol}")).collect();
        out[SYMBOLS] = said.join(",").into();
        Some(Self(out))
    }

    /// The formats in `rows`, by tag, that answer for `locale`, chosen as
    /// [`Self::of`] chooses.
    #[must_use]
    pub fn among<'a>(locale: &str, rows: &'a BTreeMap<String, Self>) -> Option<&'a Self> {
        candidates(locale).iter().find_map(|tag| rows.get(tag))
    }

    /// These formats as one text, which [`Self::from_row`] reads back.
    #[must_use]
    pub fn row(&self) -> String {
        self.0.join("\n")
    }

    /// The formats [`Self::row`] wrote; `None` for any other text.
    #[must_use]
    pub fn from_row(row: &str) -> Option<Self> {
        let parts: Vec<Cow<'static, str>> =
            row.split('\n').map(|part| part.to_owned().into()).collect();
        let formats = Self(parts.try_into().ok()?);
        formats.numbers()?;
        formats.money("")?;
        Some(formats)
    }

    fn numbers(&self) -> Option<Number<'_>> {
        let mut parts = self.0[NUMBER].split('|');
        let zero = parts.next()?.chars().next()?;
        let (decimal, group) = (parts.next()?, parts.next()?);
        let [last, before, ahead] = grouping(&mut parts)?;
        Some(Number { zero, decimal, group, last, before, ahead, minus: parts.next()? })
    }

    /// The patterns of an amount in `currency` and of a negative one, and
    /// how its number is written.
    fn money(&self, currency: &str) -> Option<(&str, &str, Number<'_>)> {
        let mut parts = self.0[CURRENCY].split('|');
        let mut written = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
        let [last, before, ahead] = grouping(&mut parts)?;
        // The currencies with patterns and signs of their own come after.
        while let Some(code) = parts.next() {
            let own = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
            if code == currency {
                written = own;
            }
        }
        let [positive, negative, decimal, group] = written;
        let number = Number { decimal, group, last, before, ahead, ..self.numbers()? };
        Some((positive, negative, number))
    }

    /// `value` with `decimals` fraction digits.
    #[must_use]
    pub fn number(&self, value: f64, decimals: u8) -> String {
        let Some(number) = self.numbers() else { return String::new() };
        let sign = if value < 0.0 { number.minus } else { "" };
        format!("{sign}{}", number.absolute(value, decimals))
    }

    /// `value` percent (`5.0` is 5 %).
    #[must_use]
    pub fn percent(&self, value: f64) -> String {
        let Some(mut number) = self.numbers() else { return String::new() };
        let mut parts = self.0[PERCENT].split('|');
        let (positive, negative) =
            (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        // Where it groups digits as no other number.
        if let Some([last, before, ahead]) = grouping(&mut parts) {
            number = Number { last, before, ahead, ..number };
        }
        let pattern = if value < 0.0 { negative } else { positive };
        pattern.replace('#', &number.absolute(value, 0))
    }

    /// `value` in `currency` (an ISO 4217 code), by the locale's symbol for
    /// it, or by the code where it has none.
    #[must_use]
    pub fn currency(&self, value: f64, currency: &str) -> String {
        let code = currency.to_ascii_uppercase();
        let symbol = symbols(&self.0[SYMBOLS]).find(|(known, _)| *known == code);
        let symbol = symbol.map_or(code.as_str(), |(_, symbol)| symbol);
        let Some((positive, negative, number)) = self.money(&code) else { return String::new() };
        let amount = number.absolute(value, minor_digits(&code));
        // Letters stand off from the number, where a sign does not.
        let mut pattern = if value < 0.0 { negative } else { positive }.to_owned();
        if !symbol.ends_with(is_sign) {
            pattern = pattern.replace("¤#", "¤\u{a0}#");
        }
        if !symbol.starts_with(is_sign) {
            pattern = pattern.replace("#¤", "#\u{a0}¤");
        }
        pattern.replace('#', &amount).replace('¤', symbol)
    }

    /// A time of day; `None` for one no clock shows.
    #[must_use]
    pub fn time(&self, hour: u8, minute: u8, second: u8) -> Option<String> {
        if hour > 23 {
            return None;
        }
        let number = self.numbers()?;
        let (pattern, names) = self.0[TIME].split_once('|')?;
        // Each name after the hour it begins at.
        let mut name = names.split(',').filter_map(|name| {
            let at = name.find(|c: char| !c.is_ascii_digit())?;
            let (from, name) = name.split_at_checked(at)?;
            (from.parse::<u8>().ok()? <= hour).then_some(name)
        });
        let name = name.next_back().unwrap_or_default();
        Some(fill(pattern, |field| match field.chars().next() {
            Some('H') => number.digits(&padded(hour, field)),
            Some('h') => number.digits(&padded((hour + 11) % 12 + 1, field)),
            Some('m') => number.digits(&padded(minute, field)),
            Some('s') => number.digits(&padded(second, field)),
            _ => name.to_owned(),
        }))
    }

    /// A date of the Gregorian calendar, in numbers; `None` where the
    /// locale has no such form, or for one no calendar has.
    #[must_use]
    pub fn date(&self, year: i32, month: u8, day: u8) -> Option<String> {
        self.written(&self.0[SHORT], year, month, day)
    }

    /// A date of the Gregorian calendar with the names of the month and of
    /// the day of the week; `None` for one no calendar has.
    #[must_use]
    pub fn long_date(&self, year: i32, month: u8, day: u8) -> Option<String> {
        self.written(&self.0[LONG], year, month, day)
    }

    fn written(&self, pattern: &str, year: i32, month: u8, day: u8) -> Option<String> {
        if pattern.is_empty() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let number = self.numbers()?;
        let (months, days) = self.0[NAMES].split_once('|')?;
        let name = |names: &str, at: usize| names.split(';').nth(at).unwrap_or_default().to_owned();
        Some(fill(pattern, |field| match field {
            "MMMM" => name(months, usize::from(month) - 1),
            "EEEE" => name(days, weekday(year, month, day)),
            "yy" => number.digits(&format!("{:02}", year.rem_euclid(100))),
            "M" | "MM" => number.digits(&padded(month, field)),
            "d" | "dd" => number.digits(&padded(day, field)),
            _ => number.digits(&year.to_string()),
        }))
    }
}
