//! Calendar arithmetic and strict ISO date/time parsing shared across schedules and loans.
//! Direct port of `core/calendar_math.py`.

use chrono::{NaiveDate, NaiveTime};

use crate::error::{FinanceError, Result};

/// Days in a given (year, month) in the proleptic Gregorian calendar.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    let next_month_first = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let this_month_first = NaiveDate::from_ymd_opt(year, month, 1);
    match (this_month_first, next_month_first) {
        (Some(a), Some(b)) => (b - a).num_days() as u32,
        _ => 28,
    }
}

/// Move `months` calendar months, landing on `anchor_day` or month end.
///
/// Keeping `anchor_day` separate ensures a series anchored on the 31st returns
/// to the 31st after passing through shorter months.
pub fn shift_months(current: NaiveDate, months: i32, anchor_day: u32) -> NaiveDate {
    use chrono::Datelike;
    let month_index = current
        .year()
        .saturating_mul(12)
        .saturating_add(current.month() as i32 - 1)
        .saturating_add(months);
    let year = month_index.div_euclid(12);
    let zero_month = month_index.rem_euclid(12);
    let month = (zero_month + 1) as u32;
    let last_day = days_in_month(year, month);
    let day = anchor_day.clamp(1, last_day);
    NaiveDate::from_ymd_opt(year, month, day).unwrap_or(current)
}

/// Parse strict ISO `YYYY-MM-DD` date.
pub fn parse_iso_date(raw: &str) -> Result<NaiveDate> {
    if raw.len() != 10 {
        return Err(FinanceError::Validation(
            "date must use ISO YYYY-MM-DD format".to_string(),
        ));
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map_err(|_| FinanceError::Validation("date must use ISO YYYY-MM-DD format".to_string()))
}

/// Parse strict local ISO `HH:MM` or `HH:MM:SS` (no timezone offset allowed).
/// Returns normalized Python-compatible `HH:MM:SS` string.
pub fn parse_iso_time(raw: &str) -> Result<(NaiveTime, String)> {
    if raw.contains('Z') || raw.contains('z') || raw.contains('+') || raw.contains('-') {
        return Err(FinanceError::Validation(
            "time must use ISO HH:MM[:SS] format".to_string(),
        ));
    }
    let parsed = if raw.len() == 5 {
        NaiveTime::parse_from_str(raw, "%H:%M")
    } else if raw.len() == 8 {
        NaiveTime::parse_from_str(raw, "%H:%M:%S")
    } else {
        NaiveTime::parse_from_str(raw, "%H:%M:%S%.f")
    }
    .map_err(|_| FinanceError::Validation("time must use ISO HH:MM[:SS] format".to_string()))?;
    Ok((parsed, parsed.format("%H:%M:%S").to_string()))
}
