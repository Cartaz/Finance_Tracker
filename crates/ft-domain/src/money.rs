//! Exact monetary parsing, range enforcement, decimal conversion and Italian formatting.
//!
//! Direct port of `core/money.py` and `ui/formatting.py` with zero float usage.

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::error::{FinanceError, Result};

/// Symmetric SQLite-safe storage limit (`2^63 - 1`), matching `core/money.py`.
pub const MAX_PERSISTED_MINOR: i64 = i64::MAX;

const MISSING_FX: &str = "FX mancante";
const UNICODE_MINUS: char = '\u{2212}';

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CurrencySpec {
    pub code: String,
    pub minor_unit_digits: u32,
}

impl CurrencySpec {
    pub fn new(code: impl AsRef<str>, minor_unit_digits: u32) -> Result<Self> {
        let raw = code.as_ref();
        if raw.len() != 3 || !raw.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(FinanceError::Validation(
                "currency code must contain exactly three letters".to_string(),
            ));
        }
        Ok(Self {
            code: raw.to_ascii_uppercase(),
            minor_unit_digits,
        })
    }
}

/// NFKC-normalize, trim, lowercase (casefold approximation), and collapse internal whitespace.
pub fn normalize_text_nfkc(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    let lowered = nfkc.trim().to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut in_space = false;
    for ch in lowered.chars() {
        if ch.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    out
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn has_bad_space_group(stripped: &str) -> bool {
    let chars: Vec<char> = stripped.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ' ' || chars[i] == '\u{00a0}' {
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\u{00a0}') {
                i += 1;
            }
            // Must be followed by exactly 3 ASCII digits followed by non-digit or end.
            if i + 3 > chars.len() {
                return true;
            }
            if !chars[i].is_ascii_digit()
                || !chars[i + 1].is_ascii_digit()
                || !chars[i + 2].is_ascii_digit()
            {
                return true;
            }
            if i + 3 < chars.len() && chars[i + 3].is_ascii_digit() {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn split_sign(text: &str) -> (&str, &str) {
    if let Some(rest) = text.strip_prefix('+') {
        ("+", rest)
    } else if let Some(rest) = text.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", text)
    }
}

fn validate_grouped_integer(text: &str, separator: char) -> Result<String> {
    let groups: Vec<&str> = text.split(separator).collect();
    if groups.is_empty()
        || !(1..=3).contains(&groups[0].len())
        || !groups.iter().all(|g| is_ascii_digits(g))
    {
        return Err(FinanceError::MoneyParse(
            "invalid thousands grouping".to_string(),
        ));
    }
    if groups[1..].iter().any(|g| g.len() != 3) {
        return Err(FinanceError::MoneyParse(
            "invalid thousands grouping".to_string(),
        ));
    }
    if groups.len() > 1 && groups[0].starts_with('0') {
        return Err(FinanceError::MoneyParse(
            "invalid thousands grouping".to_string(),
        ));
    }
    Ok(groups.concat())
}

/// Canonical `[sign]digits[.digits]` text.
///
/// `allow_grouping` accepts one separator kind repeated as thousands grouping (`1.500.000`);
/// it is meant for money, not for FX rates.
pub fn normalize_decimal_text(raw: &str, allow_grouping: bool) -> Result<String> {
    let stripped = raw.trim();
    if has_bad_space_group(stripped) {
        return Err(FinanceError::MoneyParse(
            "spaces are only allowed between groups of three digits".to_string(),
        ));
    }
    let text: String = stripped
        .chars()
        .filter(|&c| c != ' ' && c != '\u{00a0}')
        .collect();
    if text.is_empty() {
        return Err(FinanceError::MoneyParse(
            "empty monetary amount".to_string(),
        ));
    }

    let (sign, body) = split_sign(&text);
    if body.is_empty()
        || !body
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b',' || b == b'.')
    {
        return Err(FinanceError::MoneyParse(
            "monetary amount contains unsupported characters".to_string(),
        ));
    }

    if body.contains(",,") || body.contains("..") || body.contains(",.") || body.contains(".,") {
        return Err(FinanceError::MoneyParse(
            "monetary amount contains repeated separators".to_string(),
        ));
    }

    let comma_count = body.bytes().filter(|&b| b == b',').count();
    let dot_count = body.bytes().filter(|&b| b == b'.').count();

    let canonical = if comma_count > 0 && dot_count > 0 {
        let last_comma = body.rfind(',').unwrap_or(0);
        let last_dot = body.rfind('.').unwrap_or(0);
        let (decimal_sep, thousands_sep) = if last_comma > last_dot {
            (',', '.')
        } else {
            ('.', ',')
        };
        let (integer_part, fractional_part) = body
            .rsplit_once(decimal_sep)
            .ok_or_else(|| FinanceError::MoneyParse("invalid decimal fraction".to_string()))?;
        if !is_ascii_digits(fractional_part) {
            return Err(FinanceError::MoneyParse(
                "invalid decimal fraction".to_string(),
            ));
        }
        if integer_part.contains(decimal_sep) {
            return Err(FinanceError::MoneyParse(
                "ambiguous monetary separators".to_string(),
            ));
        }
        let integer_digits = validate_grouped_integer(integer_part, thousands_sep)?;
        format!("{integer_digits}.{fractional_part}")
    } else if allow_grouping && (comma_count > 1 || dot_count > 1) {
        let sep = if comma_count > 0 { ',' } else { '.' };
        validate_grouped_integer(body, sep)?
    } else if comma_count > 0 || dot_count > 0 {
        let sep = if comma_count > 0 { ',' } else { '.' };
        if body.chars().filter(|&c| c == sep).count() != 1 {
            return Err(FinanceError::MoneyParse(
                "ambiguous monetary separators".to_string(),
            ));
        }
        let (integer_part, fractional_part) = body
            .split_once(sep)
            .ok_or_else(|| FinanceError::MoneyParse("invalid decimal amount".to_string()))?;
        if !is_ascii_digits(integer_part) || !is_ascii_digits(fractional_part) {
            return Err(FinanceError::MoneyParse(
                "invalid decimal amount".to_string(),
            ));
        }
        format!("{integer_part}.{fractional_part}")
    } else {
        if !is_ascii_digits(body) {
            return Err(FinanceError::MoneyParse(
                "invalid monetary amount".to_string(),
            ));
        }
        body.to_string()
    };

    Ok(format!("{sign}{canonical}"))
}

fn pow10_u128(digits: u32) -> Result<u128> {
    10u128
        .checked_pow(digits)
        .ok_or_else(|| FinanceError::MoneyRange("currency precision overflow".to_string()))
}

fn maximum_amount_text(currency: &CurrencySpec) -> String {
    let scale = 10u128.saturating_pow(currency.minor_unit_digits);
    let max_u = MAX_PERSISTED_MINOR as u128;
    let whole = max_u / scale;
    let fraction = max_u % scale;
    if currency.minor_unit_digits == 0 {
        whole.to_string()
    } else {
        format!(
            "{whole},{fraction:0width$}",
            width = currency.minor_unit_digits as usize
        )
    }
}

/// Require a symmetric SQLite-safe range (`|value| <= i64::MAX`) for persisted monetary integers.
pub fn require_persistable_minor(value: i128, currency: Option<&CurrencySpec>) -> Result<i64> {
    if value.abs() <= MAX_PERSISTED_MINOR as i128 {
        return Ok(value as i64);
    }
    match currency {
        None => Err(FinanceError::MoneyRange(
            "monetary amount exceeds the supported storage range".to_string(),
        )),
        Some(spec) => Err(FinanceError::MoneyRange(format!(
            "Importo troppo grande per {}: massimo supportato {} {}",
            spec.code,
            maximum_amount_text(spec),
            spec.code
        ))),
    }
}

fn ambiguity_message(
    raw: &str,
    canonical: &str,
    integer: &str,
    fractional: &str,
    currency: &CurrencySpec,
) -> String {
    let sign = if canonical.starts_with('+') {
        "+"
    } else if canonical.starts_with('-') {
        "-"
    } else {
        ""
    };
    let digits = currency.minor_unit_digits as usize;
    let zeros = if digits > 0 {
        format!(",{}", "0".repeat(digits))
    } else {
        String::new()
    };
    let grouped = if digits > 0 {
        format!(" (o {sign}{integer}.{fractional}{zeros})")
    } else {
        String::new()
    };
    let thousands = format!("{sign}{integer}{fractional}{grouped}");
    let mut message = format!(
        "importo ambiguo '{}': per le migliaia scrivi {thousands}",
        raw.trim()
    );
    let tail = &fractional[digits.min(fractional.len())..];
    if tail.bytes().all(|b| b == b'0') {
        let decimal = if digits > 0 {
            format!("{sign}{integer},{}", &fractional[..digits])
        } else {
            format!("{sign}{integer}")
        };
        message.push_str(&format!(", per i decimali scrivi {decimal}"));
    }
    message
}

/// Parse signed monetary text for external sources (e.g. bank CSVs) where the sign
/// is part of the source evidence.
pub fn parse_money(raw: &str, currency: &CurrencySpec) -> Result<i64> {
    let canonical = normalize_decimal_text(raw, true)?;
    let (sign_str, unsigned) = split_sign(&canonical);
    let (integer, fractional_orig) = match unsigned.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (unsigned, ""),
    };
    let separators = raw.bytes().filter(|&b| b == b',' || b == b'.').count();
    let could_be_thousands = (1..=3).contains(&integer.len()) && !integer.starts_with('0');
    let digits = currency.minor_unit_digits as usize;

    if separators == 1
        && fractional_orig.len() == 3
        && could_be_thousands
        && currency.minor_unit_digits < 3
    {
        return Err(FinanceError::MoneyParse(ambiguity_message(
            raw,
            &canonical,
            integer,
            fractional_orig,
            currency,
        )));
    }

    let fractional = if fractional_orig.len() > digits {
        let excess = &fractional_orig[digits..];
        if excess.bytes().any(|b| b != b'0') || (separators == 1 && could_be_thousands) {
            return Err(FinanceError::CurrencyPrecision(format!(
                "{} supports at most {} decimal places",
                currency.code, currency.minor_unit_digits
            )));
        }
        &fractional_orig[..digits]
    } else {
        fractional_orig
    };

    // Exact integer minor computation in u128/i128 (supports full i64::MAX without Decimal limits).
    let scale = pow10_u128(currency.minor_unit_digits)?;
    let int_val: u128 = integer.parse().map_err(|_| {
        FinanceError::MoneyRange(format!(
            "Importo troppo grande per {}: massimo supportato {} {}",
            currency.code,
            maximum_amount_text(currency),
            currency.code
        ))
    })?;
    let frac_val: u128 = if fractional.is_empty() {
        0
    } else {
        let raw_frac: u128 = fractional
            .parse()
            .map_err(|_| FinanceError::MoneyParse("invalid monetary amount".to_string()))?;
        let pad = pow10_u128((digits - fractional.len()) as u32)?;
        raw_frac
            .checked_mul(pad)
            .ok_or_else(|| FinanceError::MoneyRange("monetary amount overflow".to_string()))?
    };

    let total_u128 = int_val
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac_val))
        .ok_or_else(|| {
            FinanceError::MoneyRange(format!(
                "Importo troppo grande per {}: massimo supportato {} {}",
                currency.code,
                maximum_amount_text(currency),
                currency.code
            ))
        })?;

    if total_u128 > MAX_PERSISTED_MINOR as u128 {
        return Err(FinanceError::MoneyRange(format!(
            "Importo troppo grande per {}: massimo supportato {} {}",
            currency.code,
            maximum_amount_text(currency),
            currency.code
        )));
    }

    let signed: i128 = if sign_str == "-" {
        -(total_u128 as i128)
    } else {
        total_u128 as i128
    };
    require_persistable_minor(signed, Some(currency))
}

/// Parse a user-entered monetary magnitude: strictly positive, unsigned.
pub fn parse_money_magnitude(raw: &str, currency: &CurrencySpec) -> Result<i64> {
    let stripped = raw.trim();
    if stripped.starts_with('+') || stripped.starts_with('-') {
        return Err(FinanceError::MoneyParse(
            "monetary magnitude must not include a sign; transaction type determines direction"
                .to_string(),
        ));
    }
    let minor = parse_money(raw, currency)?;
    if minor <= 0 {
        return Err(FinanceError::MoneyParse(
            "monetary magnitude must be greater than zero".to_string(),
        ));
    }
    Ok(minor)
}

/// Convert a `Decimal` major-unit amount to exact minor units using `MidpointAwayFromZero`
/// (`ROUND_HALF_UP`).
pub fn decimal_to_minor(value: Decimal, currency: &CurrencySpec) -> Result<i64> {
    let quantized = value.round_dp_with_strategy(
        currency.minor_unit_digits,
        RoundingStrategy::MidpointAwayFromZero,
    );
    let scale = Decimal::from(pow10_u128(currency.minor_unit_digits)?);
    let scaled = quantized
        .checked_mul(scale)
        .ok_or_else(|| FinanceError::MoneyRange("monetary conversion overflow".to_string()))?;
    let trunc = scaled.trunc();
    let minor_i128 = trunc.mantissa() / 10i128.pow(trunc.scale());
    require_persistable_minor(minor_i128, Some(currency))
}

/// Convert minor units to an exact `Decimal` major-unit value.
pub fn minor_to_decimal(amount_minor: i64, currency: &CurrencySpec) -> Decimal {
    Decimal::from_i128_with_scale(i128::from(amount_minor), currency.minor_unit_digits)
}

fn group_thousands_u128(value: u128) -> String {
    let s = value.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(b as char);
    }
    out
}

/// Format minor units as Italian-grouped text, e.g. `−1.234,56 EUR`.
pub fn format_money(minor: Option<i64>, currency_code: &str, minor_unit_digits: u32) -> String {
    let Some(amount) = minor else {
        return MISSING_FX.to_string();
    };
    let scale = 10u128.saturating_pow(minor_unit_digits);
    let abs_u = amount.unsigned_abs() as u128;
    let whole = abs_u / scale;
    let fraction = abs_u % scale;
    let mut out = String::new();
    if amount < 0 {
        out.push(UNICODE_MINUS);
    }
    out.push_str(&group_thousands_u128(whole));
    if minor_unit_digits > 0 {
        out.push(',');
        out.push_str(&format!(
            "{fraction:0width$}",
            width = minor_unit_digits as usize
        ));
    }
    if !currency_code.is_empty() {
        out.push(' ');
        out.push_str(currency_code);
    }
    out
}

/// Format basis points as a two-decimal Italian percentage, e.g. `5,25%`.
pub fn format_percent_bps(bps: Option<i64>) -> String {
    let Some(value) = bps else {
        return "—".to_string();
    };
    let abs_u = value.unsigned_abs() as u128;
    let whole = abs_u / 100;
    let fraction = abs_u % 100;
    let mut out = String::new();
    if value < 0 {
        out.push(UNICODE_MINUS);
    }
    out.push_str(&group_thousands_u128(whole));
    out.push(',');
    out.push_str(&format!("{fraction:02}%"));
    out
}
