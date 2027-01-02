//! A day, as `NSDate` has it and as the framework does.
//!
//! The pickers work in UTC and the Gregorian calendar, so a day is a number of
//! seconds and no time zone moves it.

use objc2::rc::Retained;
use objc2_foundation::NSDate;
use rustnative_core::CalendarDate;

const DAY: f64 = 86_400.0;

/// Days from 1970-01-01 to the first of March of `year`, which counts from
/// March.
const fn days_before(year: i64) -> i64 {
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 - 719_468
}

/// The moment `date` begins, in UTC.
pub(crate) fn begin(date: CalendarDate) -> Retained<NSDate> {
    let month = i64::from(date.month());
    let (year, from_march) = if month > 2 {
        (i64::from(date.year()), month - 3)
    } else {
        (i64::from(date.year()) - 1, month + 9)
    };
    let days = days_before(year) + (153 * from_march + 2) / 5 + i64::from(date.day()) - 1;
    #[allow(clippy::cast_precision_loss, reason = "a number of days, far inside f64's range")]
    NSDate::dateWithTimeIntervalSince1970(days as f64 * DAY)
}

/// The day `date` is in, in UTC.
pub(crate) fn of(date: &NSDate) -> Option<CalendarDate> {
    #[allow(clippy::cast_possible_truncation, reason = "a picker's date, in days")]
    let days = (date.timeIntervalSince1970() / DAY).floor() as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * of_year + 2) / 153;
    let day = of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 { from_march + 3 } else { from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    CalendarDate::new(i32::try_from(year).ok()?, u8::try_from(month).ok()?, u8::try_from(day).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_comes_back_as_it_went() {
        for (year, month, day, since) in [
            (1970, 1, 1, 0.0),
            (2000, 2, 29, 11_016.0),
            (2027, 1, 2, 20_820.0),
            (1969, 12, 31, -1.0),
            (1600, 2, 29, -135_081.0),
        ] {
            let date = CalendarDate::new(year, month, day).expect("a date");
            let begins = begin(date);
            assert!((begins.timeIntervalSince1970() - since * DAY).abs() < 1.0, "{date:?}");
            assert_eq!(of(&begins), Some(date));
        }
    }
}
