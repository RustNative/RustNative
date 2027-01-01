//! A [`LocaleService`] from CLDR's data, for a host whose system has none.

use std::collections::BTreeMap;

use rustnative_i18n::{Formats, lowercase, uppercase};

use super::{Date, DateStyle, InvariantLocale, LocaleService, Time, Unit};
use crate::environment::Locale;
use crate::lock::Lock;

/// Finds the formats of a locale by its tag.
type Find = Box<dyn Fn(&str) -> Option<Formats> + Send + Sync>;

/// Locale-aware formatting from CLDR's data, the same on every machine:
/// what a server's pages, a live session and a terminal application use, whose
/// system either cannot be asked or would answer otherwise than the next one.
///
/// Numbers, percentages, money, times and dates are the locale's (a currency
/// by the locale's symbol for it), and so are upper and lower case. What it
/// leaves to [`InvariantLocale`]: how text sorts, and everything for a
/// language CLDR has no formats of. Dates are of the Gregorian calendar in every locale.
pub struct CldrLocale {
    find: Find,
    /// The locale asked for last, with its formats: a page or a window
    /// writes in one, and to find them takes ten times what a number does.
    last: Lock<Option<(String, Option<Formats>)>>,
}

impl std::fmt::Debug for CldrLocale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CldrLocale").finish_non_exhaustive()
    }
}

impl Default for CldrLocale {
    fn default() -> Self {
        Self::new()
    }
}

impl CldrLocale {
    /// Every locale CLDR has.
    #[must_use]
    pub fn new() -> Self {
        Self { find: Box::new(Formats::of), last: Lock::default() }
    }

    /// The locales in `rows` only ([`Self::rows`]), so that a program can be
    /// without the table: it is some 100 KB. A row that is none is left out.
    #[must_use]
    pub fn from_rows(rows: &BTreeMap<String, String>) -> Self {
        let rows: BTreeMap<String, Formats> = rows
            .iter()
            .filter_map(|(tag, row)| Some((tag.clone(), Formats::from_row(row)?)))
            .collect();
        let find = Box::new(move |locale: &str| Formats::among(locale, &rows).cloned());
        Self { find, last: Lock::default() }
    }

    /// What [`Self::from_rows`] needs to write as [`Self::new`] does in
    /// `locales`: half a kilobyte or so for each.
    #[must_use]
    pub fn rows<'a>(locales: impl IntoIterator<Item = &'a str>) -> BTreeMap<String, String> {
        locales
            .into_iter()
            .filter_map(|tag| {
                Some((rustnative_i18n::normalize_locale(tag), Formats::of(tag)?.row()))
            })
            .collect()
    }

    /// `written` by the locale's formats, or `otherwise` without any.
    fn write(
        &self,
        locale: &Locale,
        written: impl FnOnce(&Formats) -> Option<String>,
        otherwise: impl FnOnce() -> String,
    ) -> String {
        let written = {
            let mut last = self.last.lock();
            let tag = locale.tag();
            let (_, formats) = match last.take() {
                Some(known) if known.0 == tag => last.insert(known),
                _ => last.insert((tag.to_owned(), (self.find)(tag))),
            };
            formats.as_ref().and_then(written)
        };
        written.unwrap_or_else(otherwise)
    }
}

impl LocaleService for CldrLocale {
    fn format_number(&self, locale: &Locale, value: f64, decimals: u8) -> String {
        self.write(
            locale,
            |formats| Some(formats.number(value, decimals)),
            || InvariantLocale.format_number(locale, value, decimals),
        )
    }

    fn format_currency(&self, locale: &Locale, value: f64, currency: &str) -> String {
        self.write(
            locale,
            |formats| Some(formats.currency(value, currency)),
            || InvariantLocale.format_currency(locale, value, currency),
        )
    }

    fn format_date(&self, locale: &Locale, date: Date, style: DateStyle) -> String {
        self.write(
            locale,
            |formats| match style {
                DateStyle::Short => formats.date(date.year, date.month, date.day),
                DateStyle::Long => formats.long_date(date.year, date.month, date.day),
            },
            || InvariantLocale.format_date(locale, date, style),
        )
    }

    fn format_time(&self, locale: &Locale, time: Time) -> String {
        self.write(
            locale,
            |formats| formats.time(time.hour, time.minute, time.second),
            || InvariantLocale.format_time(locale, time),
        )
    }

    fn format_unit(&self, locale: &Locale, value: f64, unit: Unit) -> String {
        self.write(
            locale,
            |formats| (unit == Unit::Percent).then(|| formats.percent(value)),
            || format!("{} {}", self.format_number(locale, value, 0), unit.symbol()),
        )
    }

    fn compare(&self, locale: &Locale, a: &str, b: &str) -> std::cmp::Ordering {
        InvariantLocale.compare(locale, a, b)
    }

    fn to_upper(&self, locale: &Locale, text: &str) -> String {
        uppercase(locale.tag(), text)
    }

    fn to_lower(&self, locale: &Locale, text: &str) -> String {
        lowercase(locale.tag(), text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L2-F15, the web's half.
    #[test]
    #[cfg_attr(miri, ignore = "it reads the tables of every language, for minutes there")]
    fn a_host_without_a_system_to_ask_writes_as_the_locale_does() {
        let date = Date { year: 2026, month: 9, day: 4 };
        let time = Time { hour: 19, minute: 5, second: 9 };
        let given = CldrLocale::from_rows(&CldrLocale::rows(["de-DE", "tr", "hi", "xx"]));
        // The table, and a program that was given three rows of it.
        for service in [&CldrLocale::new(), &given] {
            let german = Locale::new("de-DE");
            assert_eq!(service.format_number(&german, 1_234_567.891, 2), "1.234.567,89");
            assert_eq!(service.format_currency(&german, 9.5, "EUR"), "9,50\u{a0}€");
            assert_eq!(service.format_date(&german, date, DateStyle::Short), "04.09.26");
            assert_eq!(
                service.format_date(&german, date, DateStyle::Long),
                "Freitag, 4. September 2026"
            );
            assert_eq!(service.format_time(&german, time), "19:05:09");
            assert_eq!(service.format_unit(&german, 1500.0, Unit::Meter), "1.500 m");
            assert_eq!(service.format_unit(&german, 5.0, Unit::Percent), "5\u{a0}%");
            assert_eq!(service.format_number(&Locale::new("hi-IN"), 1_234_567.0, 0), "12,34,567");
            assert_eq!(service.to_upper(&Locale::new("tr-TR"), "izmir"), "İZMİR");
            assert_eq!(service.to_lower(&Locale::new("tr-TR"), "IĞDIR"), "ığdır");
            // No formats: as the invariant service.
            let unknown = Locale::new("xx");
            assert_eq!(service.format_number(&unknown, 1234.5, 1), "1,234.5");
            assert_eq!(service.format_currency(&unknown, 9.5, "EUR"), "EUR 9.50");
            assert_eq!(service.format_date(&unknown, date, DateStyle::Short), "2026-09-04");
            assert_eq!(service.format_date(&unknown, date, DateStyle::Long), "4 September 2026");
            assert_eq!(service.format_time(&unknown, time), "19:05:09");
        }
        // A locale nobody gave it a row for.
        assert_eq!(given.format_number(&Locale::new("fr"), 1234.5, 1), "1,234.5");
    }
}
