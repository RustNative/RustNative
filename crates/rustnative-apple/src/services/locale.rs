//! Locale-aware formatting through Foundation (`PLAN.md` Milestone 46):
//! numbers, money, dates, times, collation, and casing are the system's, not
//! reimplemented here.
//!
//! Each call names the locale by its BCP 47 tag. For the person's own, what
//! they changed in the system's settings (the 24-hour clock, a separator) is
//! kept to, as every application of Apple's does. A tag that the system does
//! not know is written as its language is, or as the system's root locale.
//!
//! A date is given in the Gregorian calendar and written in the locale's own:
//! `2026` is `2569` for `th-TH`. Its short form has the whole year, which the
//! system cuts to two digits in many countries. Units have no locale of their
//! own here: they are the locale's number followed by the unit's
//! international symbol.

use std::cmp::Ordering;

use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSCalendar, NSCalendarIdentifierGregorian, NSComparisonResult, NSDate, NSDateComponents,
    NSDateFormatter, NSDateFormatterStyle, NSLocale, NSNumber, NSNumberFormatter,
    NSNumberFormatterStyle, NSRange, NSString, NSStringCompareOptions, NSTimeZone,
};
use rustnative_core::Locale;
use rustnative_core::i18n::{Date, DateStyle, LocaleService, Time, minor_digits};

/// Foundation's locale services.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppleLocale;

/// The system's locale for `locale`: the person's own, with their settings,
/// where it is that one.
fn native(locale: &Locale) -> Retained<NSLocale> {
    let own = NSLocale::currentLocale();
    // (`en_NZ@rg=auzzzz` has settings after the name.)
    let identifier = own.localeIdentifier().to_string();
    let name = identifier.split('@').next().unwrap_or_default().replace('_', "-");
    if name.eq_ignore_ascii_case(&locale.tag().replace('_', "-")) {
        return own;
    }
    NSLocale::localeWithLocaleIdentifier(&NSString::from_str(locale.tag()))
}

fn number(
    locale: &Locale,
    style: NSNumberFormatterStyle,
    value: f64,
    set: impl FnOnce(&NSNumberFormatter),
) -> Option<String> {
    let formatter = NSNumberFormatter::new();
    formatter.setLocale(Some(&native(locale)));
    formatter.setNumberStyle(style);
    set(&formatter);
    formatter.stringFromNumber(&NSNumber::new_f64(value)).map(|text| text.to_string())
}

/// `moment`, which is in Greenwich's time, as `formatter` writes it once it is
/// `set`.
fn moment(
    locale: &Locale,
    (date, time): (Date, Time),
    set: impl FnOnce(&NSDateFormatter),
) -> Option<String> {
    let zone = NSTimeZone::timeZoneForSecondsFromGMT(0);
    let parts = NSDateComponents::new();
    parts.setYear(isize::try_from(date.year).ok()?);
    parts.setMonth(date.month.into());
    parts.setDay(date.day.into());
    parts.setHour(time.hour.into());
    parts.setMinute(time.minute.into());
    parts.setSecond(time.second.into());
    // SAFETY: the framework's constant.
    let calendar = unsafe { NSCalendarIdentifierGregorian };
    let calendar = NSCalendar::calendarWithIdentifier(calendar)?;
    calendar.setTimeZone(&zone);
    let when: Retained<NSDate> = calendar.dateFromComponents(&parts)?;
    let formatter = NSDateFormatter::new();
    formatter.setLocale(Some(&native(locale)));
    formatter.setTimeZone(Some(&zone));
    set(&formatter);
    Some(formatter.stringFromDate(&when).to_string())
}

/// A pattern that has the whole year where `pattern` has two digits of it.
fn whole_year(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 2);
    let (mut quoted, mut rest) = (false, pattern);
    while let Some(first) = rest.chars().next() {
        let run = if first == 'y' && !quoted {
            rest.len() - rest.trim_start_matches('y').len()
        } else {
            first.len_utf8()
        };
        quoted ^= first == '\'';
        let (these, after) = rest.split_at(run);
        out.push_str(if run == 2 && first == 'y' { "y" } else { these });
        rest = after;
    }
    out
}

impl LocaleService for AppleLocale {
    fn format_number(&self, locale: &Locale, value: f64, decimals: u8) -> String {
        autoreleasepool(|_| {
            number(locale, NSNumberFormatterStyle::DecimalStyle, value, |formatter| {
                formatter.setMinimumFractionDigits(decimals.into());
                formatter.setMaximumFractionDigits(decimals.into());
            })
        })
        .unwrap_or_else(|| format!("{:.*}", usize::from(decimals), value))
    }

    fn format_currency(&self, locale: &Locale, value: f64, currency: &str) -> String {
        let digits = minor_digits(currency);
        autoreleasepool(|_| {
            number(locale, NSNumberFormatterStyle::CurrencyStyle, value, |formatter| {
                let code = NSString::from_str(&currency.to_ascii_uppercase());
                formatter.setCurrencyCode(Some(&code));
                formatter.setMinimumFractionDigits(digits.into());
                formatter.setMaximumFractionDigits(digits.into());
            })
        })
        .unwrap_or_else(|| format!("{currency} {value:.*}", usize::from(digits)))
    }

    fn format_date(&self, locale: &Locale, date: Date, style: DateStyle) -> String {
        let midday = Time { hour: 12, minute: 0, second: 0 };
        autoreleasepool(|_| {
            moment(locale, (date, midday), |formatter| match style {
                DateStyle::Long => formatter.setDateStyle(NSDateFormatterStyle::LongStyle),
                DateStyle::Short => {
                    formatter.setDateStyle(NSDateFormatterStyle::ShortStyle);
                    let pattern = formatter.dateFormat().to_string();
                    let whole = whole_year(&pattern);
                    if whole != pattern {
                        formatter.setDateFormat(Some(&NSString::from_str(&whole)));
                    }
                }
            })
        })
        .unwrap_or_else(|| format!("{:04}-{:02}-{:02}", date.year, date.month, date.day))
    }

    fn format_time(&self, locale: &Locale, time: Time) -> String {
        let day = Date { year: 2000, month: 1, day: 1 };
        autoreleasepool(|_| {
            moment(locale, (day, time), |formatter| {
                formatter.setDateStyle(NSDateFormatterStyle::NoStyle);
                formatter.setTimeStyle(NSDateFormatterStyle::MediumStyle);
            })
        })
        .unwrap_or_else(|| format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second))
    }

    fn compare(&self, locale: &Locale, a: &str, b: &str) -> Ordering {
        let order = autoreleasepool(|_| {
            let (first, second) = (NSString::from_str(a), NSString::from_str(b));
            let all = NSRange::new(0, first.length());
            let any_case = NSStringCompareOptions::CaseInsensitiveSearch;
            // SAFETY: the range is the text's own, and the locale a locale.
            unsafe {
                first.compare_options_range_locale(&second, any_case, all, Some(&native(locale)))
            }
        });
        match order {
            NSComparisonResult::Ascending => Ordering::Less,
            NSComparisonResult::Descending => Ordering::Greater,
            // Equal but for case: the case decides, so that the order is one
            // of all texts.
            NSComparisonResult::Same => a.cmp(b),
        }
    }

    fn to_upper(&self, locale: &Locale, text: &str) -> String {
        autoreleasepool(|_| {
            NSString::from_str(text).uppercaseStringWithLocale(Some(&native(locale))).to_string()
        })
    }

    fn to_lower(&self, locale: &Locale, text: &str) -> String {
        autoreleasepool(|_| {
            NSString::from_str(text).lowercaseStringWithLocale(Some(&native(locale))).to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::i18n::Unit;

    use super::*;

    const DAY: Date = Date { year: 2026, month: 9, day: 24 };

    #[test]
    fn numbers_and_money_are_written_as_each_locale_writes_them() {
        let it = AppleLocale;
        let (nz, de, fr) = (Locale::new("en-NZ"), Locale::new("de-DE"), Locale::new("fr-FR"));
        assert_eq!(it.format_number(&nz, 1_234_567.891, 2), "1,234,567.89");
        assert_eq!(it.format_number(&de, 1_234_567.891, 2), "1.234.567,89");
        let french = it.format_number(&fr, 1_234.5, 1);
        assert!(french.ends_with(",5") && french.starts_with('1'), "{french}");
        // L6-F20: every locale was grouped by threes.
        assert_eq!(it.format_number(&Locale::new("en-IN"), 12_345_678.0, 0), "1,23,45,678");
        assert_eq!(it.format_currency(&de, 9.5, "EUR"), "9,50 €".replace(' ', "\u{a0}"));
        assert_eq!(it.format_currency(&nz, 9.5, "NZD"), "$9.50");
        // Another country's money has a sign that tells whose it is.
        assert_eq!(it.format_currency(&nz, 9.5, "usd"), "US$9.50");
        assert!(it.format_currency(&de, -9.5, "USD").contains('-'));
        assert_eq!(it.format_unit(&nz, 1_500.0, Unit::Meter), "1,500 m");
    }

    // L6-F20, review A12: rounded once, and to the currency's own digits.
    #[test]
    fn an_amount_has_the_digits_its_currency_has() {
        let (nz, ja) = (Locale::new("en-NZ"), Locale::new("ja-JP"));
        assert!(AppleLocale.format_currency(&nz, 1_234.4, "JPY").ends_with("1,234"));
        assert!(AppleLocale.format_currency(&nz, 9.5, "KWD").ends_with("9.500"));
        let yen = AppleLocale.format_currency(&ja, 1_234.496, "JPY");
        assert!(yen.ends_with("1,234"), "{yen}");
    }

    #[test]
    fn dates_and_times_are_written_as_each_locale_writes_them() {
        let it = AppleLocale;
        let of = |tag, style| it.format_date(&Locale::new(tag), DAY, style);
        assert_eq!(of("de-DE", DateStyle::Short), "24.09.2026", "the whole year");
        assert_eq!(of("en-US", DateStyle::Short), "9/24/2026");
        assert_eq!(of("en-NZ", DateStyle::Long), "24 September 2026");
        assert_eq!(of("fr-FR", DateStyle::Long), "24 septembre 2026");
        assert!(of("th-TH", DateStyle::Short).ends_with("2569"), "the locale's own calendar");
        let time = Time { hour: 17, minute: 5, second: 9 };
        assert_eq!(it.format_time(&Locale::new("de-DE"), time), "17:05:09");
        // Whatever the day is where the person is.
        for (month, day) in [(1, 1), (12, 31), (3, 29)] {
            let date = Date { year: 2026, month, day };
            let written = it.format_date(&Locale::new("en-US"), date, DateStyle::Short);
            assert_eq!(written, format!("{month}/{day}/2026"));
        }
    }

    #[test]
    fn a_pattern_gets_the_whole_year_and_keeps_the_rest() {
        assert_eq!(whole_year("dd.MM.yy"), "dd.MM.y");
        assert_eq!(whole_year("d/M/yyyy"), "d/M/yyyy");
        assert_eq!(whole_year("y/MM/dd"), "y/MM/dd");
        assert_eq!(whole_year("d 'yy' MMM، yy"), "d 'yy' MMM، y");
    }

    #[test]
    fn casing_follows_the_language() {
        let (nz, tr) = (Locale::new("en-NZ"), Locale::new("tr-TR"));
        assert_eq!(AppleLocale.to_upper(&tr, "i"), "İ");
        assert_eq!(AppleLocale.to_upper(&nz, "straße"), "STRASSE");
        assert_eq!(AppleLocale.to_lower(&nz, "ÀB"), "àb");
        assert_eq!(AppleLocale.to_lower(&tr, "I"), "ı");
    }

    #[test]
    fn a_tag_the_system_does_not_know_is_still_written() {
        for tag in ["", "xx-XX", "not a tag", "zz\0"] {
            let locale = Locale::new(tag);
            assert!(AppleLocale.format_number(&locale, 1.5, 1).ends_with('5'), "{tag:?}");
            assert_ne!(AppleLocale.format_date(&locale, DAY, DateStyle::Short), "");
            assert_eq!(AppleLocale.compare(&locale, "a", "b"), Ordering::Less);
        }
    }

    // A sort may panic over a comparison that contradicts itself.
    #[test]
    fn the_order_is_one_of_all_texts_and_the_languages_own() {
        let nz = Locale::new("en-NZ");
        assert_eq!(AppleLocale.compare(&nz, "apple", "Banana"), Ordering::Less);
        assert_eq!(AppleLocale.compare(&nz, "zebra", "Äpfel"), Ordering::Greater);
        let swedish = Locale::new("sv-SE");
        assert_eq!(AppleLocale.compare(&swedish, "zebra", "ärta"), Ordering::Less);
        let texts = [
            "",
            "\0",
            "a",
            "A",
            "a\0b",
            "ab",
            "AB",
            "aB",
            "a b",
            "a-b",
            "a\u{301}",
            "\u{e1}",
            "ä",
            "ae",
            "\u{e6}",
            "ss",
            "ß",
            "\u{200d}",
            "a\u{200d}b",
            "\u{feff}",
            "1",
            "10",
            "2",
            "٢",
            "２",
            "ｂ",
            "b",
            "B",
            "\u{1f600}",
            "\u{1f468}\u{200d}\u{1f469}",
            "한",
            "\u{1112}\u{1161}\u{11ab}",
            "い",
            "イ",
            "ｲ",
            "\u{fffd}",
            "\u{e000}",
            "\u{10ffff}",
            "-",
            "_",
            "'",
            "\u{2019}",
        ];
        for locale in [&nz, &swedish, &Locale::new("ja-JP"), &Locale::new("ar-EG")] {
            let row = |a| texts.map(|b| AppleLocale.compare(locale, a, b));
            let order = texts.map(row);
            for (i, a) in texts.iter().enumerate() {
                for (j, b) in texts.iter().enumerate() {
                    assert_eq!(order[i][j], order[j][i].reverse(), "{a:?} {b:?}");
                    assert_eq!(order[i][j].is_eq(), i == j, "{a:?} {b:?}");
                    for (k, c) in texts.iter().enumerate() {
                        let chain = order[i][j].is_lt() && order[j][k].is_lt();
                        assert!(!chain || order[i][k].is_lt(), "{a:?} < {b:?} < {c:?}: {locale:?}");
                    }
                }
            }
        }
    }
}
