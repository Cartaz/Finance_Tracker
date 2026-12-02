//! Exact annual percentage rate parsing to integer basis points.
//! Direct port of `core/rates.py`.

use std::str::FromStr;

use rust_decimal::Decimal;

use crate::error::{FinanceError, Result};

pub const MAX_ANNUAL_RATE_BPS: i64 = 100_000;

/// Parse an unsigned annual percentage string (e.g. `"5,25"`, `"5.25"`) into exact integer bps.
pub fn parse_annual_rate_bps(value: &str) -> Result<i64> {
    let text: String = value.trim().chars().filter(|&c| c != ' ').collect();
    if text.is_empty() || text.starts_with('+') || text.starts_with('-') {
        return Err(FinanceError::Loan(
            "annual rate must be unsigned".to_string(),
        ));
    }
    if text.contains(',') && text.contains('.') {
        return Err(FinanceError::Loan(
            "annual rate contains ambiguous decimal separators".to_string(),
        ));
    }
    let normalized = text.replace(',', ".");
    let percent = Decimal::from_str(&normalized)
        .map_err(|_| FinanceError::Loan("invalid annual rate".to_string()))?;
    if percent.is_sign_negative() {
        return Err(FinanceError::Loan(
            "annual rate must be non-negative".to_string(),
        ));
    }
    let bps_dec = percent
        .checked_mul(Decimal::from(100))
        .ok_or_else(|| FinanceError::Loan("invalid annual rate".to_string()))?;
    if !bps_dec.fract().is_zero() {
        return Err(FinanceError::Loan(
            "annual rate supports at most two decimal places".to_string(),
        ));
    }
    let parsed_i128 = bps_dec.trunc().mantissa() / 10i128.pow(bps_dec.trunc().scale());
    if !(0..=i128::from(MAX_ANNUAL_RATE_BPS)).contains(&parsed_i128) {
        return Err(FinanceError::Loan(
            "annual rate cannot exceed 1000%".to_string(),
        ));
    }
    Ok(parsed_i128 as i64)
}
