//! Calendar arithmetic and UTC time stamps without a date crate.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

/// Days in a 400-year Gregorian cycle.
const CYCLE_DAYS: i128 = 146_097;

/// Days from 1970-01-01 to `year`-`month`-`day`, proleptic Gregorian: the one
/// calendar formula, in i128 so no i64 year or day count can overflow it.
fn day_number(year: i64, month: u32, day: u32) -> i128 {
    let m = i128::from(month);
    let y = i128::from(year) - i128::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + i128::from(day) - 1;
    era * CYCLE_DAYS + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Days since 1970-01-01 → date (proleptic Gregorian).
pub fn date_from_days(days: i64) -> Date {
    let days = i128::from(days);
    // `days / 365.2425` lands within one year of the true year.
    let est = ((days * 400).div_euclid(CYCLE_DAYS) + 1970) as i64;
    let year = (est - 1..=est + 1).rev().find(|&y| day_number(y, 1, 1) <= days).unwrap_or(est - 1);
    let month = (1..=12).rev().find(|&m| day_number(year, m, 1) <= days).unwrap_or(1);
    Date { year, month, day: (days - day_number(year, month, 1) + 1) as u32 }
}

/// Date → days since 1970-01-01, saturating at the ends of i64.
pub fn days_from_date(d: Date) -> i64 {
    day_number(d.year, d.month, d.day).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Date {
    /// `YYYY-MM-DD`, checked.
    pub fn parse(s: &str) -> Option<Date> {
        let mut it = s.trim().split('-');
        let (y, m, d) = (it.next()?, it.next()?, it.next()?);
        if it.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
            return None;
        }
        let date = Date { year: y.parse().ok()?, month: m.parse().ok()?, day: d.parse().ok()? };
        (date_from_days(days_from_date(date)) == date).then_some(date)
    }

    pub fn minus_days(self, n: i64) -> Date {
        date_from_days(days_from_date(self).saturating_sub(n))
    }
}

pub fn unix_now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

pub fn unix_ms() -> u64 {
    unix_now().as_millis() as u64
}

fn parts(t: Duration) -> (Date, u64, u64, u64) {
    let secs = t.as_secs() as i64;
    let date = date_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400) as u64;
    (date, s / 3600, s / 60 % 60, s % 60)
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
pub fn iso_utc(t: Duration) -> String {
    let (d, h, m, s) = parts(t);
    format!("{:04}-{:02}-{:02}T{h:02}:{m:02}:{s:02}Z", d.year, d.month, d.day)
}

/// `YYYYMMDDTHHMMSSZ`.
pub fn stamp_utc(t: Duration) -> String {
    let (d, h, m, s) = parts(t);
    format!("{:04}{:02}{:02}T{h:02}{m:02}{s:02}Z", d.year, d.month, d.day)
}

/// `YYYYMMDDTHHMMSSmmmZ` (19 characters).
pub fn stamp_utc_ms(t: Duration) -> String {
    let (d, h, m, s) = parts(t);
    format!("{:04}{:02}{:02}T{h:02}{m:02}{s:02}{:03}Z", d.year, d.month, d.day, t.subsec_millis())
}

pub fn now_iso() -> String {
    iso_utc(unix_now())
}

/// The computer's local date (or `IFA_TODAY=YYYY-MM-DD` when well formed).
pub fn today() -> Date {
    today_from(crate::env::today().as_deref())
}

/// `today` for a given `IFA_TODAY` value: that date when well formed, else the local date.
pub fn today_from(ifa_today: Option<&str>) -> Date {
    ifa_today.and_then(Date::parse).unwrap_or_else(local_date)
}

fn local_date() -> Date {
    #[cfg(unix)]
    {
        let secs = unix_now().as_secs() as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: localtime_r writes into the tm we own.
        let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
        if ok {
            return Date { year: i64::from(tm.tm_year) + 1900, month: tm.tm_mon as u32 + 1, day: tm.tm_mday as u32 };
        }
    }
    date_from_days(unix_now().as_secs() as i64 / 86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar() {
        let d = Date::parse("2028-03-01").unwrap();
        assert_eq!(d.minus_days(1), Date { year: 2028, month: 2, day: 29 });
        assert_eq!(Date::parse("2027-01-02").unwrap().minus_days(6), Date { year: 2026, month: 12, day: 27 });
        assert!(Date::parse("2026-02-30").is_none());
        assert!(Date::parse("x").is_none());
        let t = Duration::from_millis(1_763_514_123_004);
        assert_eq!(stamp_utc_ms(t).len(), 19);
        assert_eq!(iso_utc(Duration::from_secs(0)), "1970-01-01T00:00:00Z");
        assert_eq!(stamp_utc(Duration::from_secs(86_400 + 61)), "19700102T000101Z");
    }
}

pub fn zz_unused_probe() {}
