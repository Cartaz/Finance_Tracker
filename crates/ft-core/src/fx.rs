//! Book-scoped historical FX rates and fast in-memory FX lookup cache (`core/fx_service.py`).

use std::collections::HashMap;
use std::str::FromStr;

use ft_domain::{
    CurrencySpec, FinanceError, Result, decimal_to_minor, minor_to_decimal, normalize_decimal_text,
    parse_iso_date,
};
use rusqlite::{OptionalExtension, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::currency::CurrencyRegistry;
use crate::database::Database;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxRate {
    pub book_id: i64,
    pub currency_code: String,
    pub rate_date: String,
    pub rate: Decimal,
}

/// Read-only in-memory snapshot of all FX rates & currency specs for one book.
/// Eliminates all N+1 SQLite queries in `ReportingService` & `ForecastService`
/// while preserving 100% identical fail-closed lookup semantics.
pub struct FxRateCache {
    pub base_currency: CurrencySpec,
    currencies: HashMap<String, CurrencySpec>,
    /// Sorted ascending by `rate_date` per currency code for O(log M) lookup.
    rates_by_currency: HashMap<String, Vec<(String, Decimal)>>,
}

impl FxRateCache {
    pub fn load(db: &Database, book_id: i64) -> Result<Self> {
        let base_code = FxService::base_currency(db, book_id)?;
        let conn = db.connection()?;
        let active = CurrencyRegistry::list_active(conn)?;
        let mut currencies = HashMap::with_capacity(active.len());
        for rec in active {
            currencies.insert(
                rec.code.clone(),
                CurrencySpec::new(rec.code, rec.minor_unit_digits)?,
            );
        }
        let base_currency = currencies
            .get(&base_code)
            .cloned()
            .ok_or_else(|| FinanceError::UnsupportedCurrency(base_code.clone()))?;

        let mut stmt = conn
            .prepare(
                "SELECT currency_code, rate_date, rate_text
                 FROM fx_rates
                 WHERE book_id = ?1
                 ORDER BY currency_code, rate_date ASC",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut rates_by_currency: HashMap<String, Vec<(String, Decimal)>> = HashMap::new();
        let rows = stmt
            .query_map([book_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for row in rows {
            let (ccy, date_str, rate_text) =
                row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let rate = Decimal::from_str(&rate_text)
                .map_err(|_| FinanceError::FxRate("stored FX rate is invalid".to_string()))?;
            if rate <= Decimal::ZERO {
                return Err(FinanceError::FxRate(
                    "stored FX rate is invalid".to_string(),
                ));
            }
            rates_by_currency
                .entry(ccy)
                .or_default()
                .push((date_str, rate));
        }

        Ok(Self {
            base_currency,
            currencies,
            rates_by_currency,
        })
    }

    pub fn rate_for(&self, currency_code: &str, rate_date: &str) -> Result<Decimal> {
        let code = currency_code.trim().to_ascii_uppercase();
        if !self.currencies.contains_key(&code) {
            return Err(FinanceError::UnsupportedCurrency(format!(
                "unsupported currency: {currency_code}"
            )));
        }
        if code == self.base_currency.code {
            return Ok(Decimal::ONE);
        }
        let Some(entries) = self.rates_by_currency.get(&code) else {
            return Err(FinanceError::FxRateMissing {
                currency_code: code,
                rate_date: rate_date.to_string(),
            });
        };
        // Find the last entry with entry.date <= rate_date via binary search.
        let pos = entries.partition_point(|(d, _)| d.as_str() <= rate_date);
        if pos == 0 {
            return Err(FinanceError::FxRateMissing {
                currency_code: code,
                rate_date: rate_date.to_string(),
            });
        }
        Ok(entries[pos - 1].1)
    }

    pub fn convert_minor(
        &self,
        amount_minor: i64,
        currency_code: &str,
        rate_date: &str,
    ) -> Result<i64> {
        if amount_minor == 0 {
            return Ok(0);
        }
        let code = currency_code.trim().to_ascii_uppercase();
        let source = self.currencies.get(&code).ok_or_else(|| {
            FinanceError::UnsupportedCurrency(format!("unsupported currency: {currency_code}"))
        })?;
        if code == self.base_currency.code {
            return Ok(amount_minor);
        }
        let rate = self.rate_for(&code, rate_date)?;
        let source_major = minor_to_decimal(amount_minor, source);
        let converted_major = source_major
            .checked_mul(rate)
            .ok_or_else(|| FinanceError::MoneyRange("FX conversion overflow".to_string()))?;
        decimal_to_minor(converted_major, &self.base_currency)
    }
}

pub struct FxService;

impl FxService {
    pub fn base_currency(db: &Database, book_id: i64) -> Result<String> {
        if book_id <= 0 {
            return Err(FinanceError::FxRate(
                "book_id must be a positive integer".to_string(),
            ));
        }
        db.connection()?
            .query_row(
                "SELECT base_currency_code FROM books WHERE id = ?1 AND archived = 0",
                [book_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .ok_or_else(|| FinanceError::FxRate(format!("active book {book_id} does not exist")))
    }

    pub fn set_rate(
        db: &Database,
        book_id: i64,
        currency_code: &str,
        rate_date: &str,
        rate_raw: &str,
    ) -> Result<FxRate> {
        let base_ccy = Self::base_currency(db, book_id)?;
        let code = Self::normalize_currency(db, currency_code)?;
        if code == base_ccy {
            return Err(FinanceError::FxRate(
                "the book base currency has an implicit FX rate of 1".to_string(),
            ));
        }
        let norm_date = parse_iso_date(rate_date)
            .map_err(|_| FinanceError::FxRate("rate_date must be YYYY-MM-DD".to_string()))?
            .format("%Y-%m-%d")
            .to_string();
        let parsed = Self::parse_rate(rate_raw)?;
        let rate_text = parsed.normalize().to_string();
        db.with_tx(|conn| {
            conn.execute(
                "INSERT INTO fx_rates(
                    book_id, currency_code, rate_date, rate_text, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, datetime('now'), datetime('now'))
                 ON CONFLICT(book_id, currency_code, rate_date) DO UPDATE SET
                    rate_text = excluded.rate_text,
                    updated_at = datetime('now')",
                params![book_id, code, norm_date, rate_text],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Ok(FxRate {
            book_id,
            currency_code: code,
            rate_date: norm_date,
            rate: parsed.normalize(),
        })
    }

    pub fn list_rates(db: &Database, book_id: i64, limit: i64) -> Result<Vec<FxRate>> {
        Self::base_currency(db, book_id)?;
        if !(1..=500).contains(&limit) {
            return Err(FinanceError::FxRate(
                "FX rate limit must be between 1 and 500".to_string(),
            ));
        }
        let conn = db.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT book_id, currency_code, rate_date, rate_text
                 FROM fx_rates
                 WHERE book_id = ?1
                 ORDER BY rate_date DESC, currency_code
                 LIMIT ?2",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, limit], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let (bid, ccy, dt, rt) =
                row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let rate = Decimal::from_str(&rt)
                .map_err(|_| FinanceError::FxRate("stored FX rate is invalid".to_string()))?;
            if rate <= Decimal::ZERO {
                return Err(FinanceError::FxRate(
                    "stored FX rate is invalid".to_string(),
                ));
            }
            out.push(FxRate {
                book_id: bid,
                currency_code: ccy,
                rate_date: dt,
                rate,
            });
        }
        Ok(out)
    }

    pub fn rate_for(
        db: &Database,
        book_id: i64,
        currency_code: &str,
        rate_date: &str,
    ) -> Result<Decimal> {
        let base_ccy = Self::base_currency(db, book_id)?;
        let code = Self::normalize_currency(db, currency_code)?;
        let norm_date = parse_iso_date(rate_date)
            .map_err(|_| FinanceError::FxRate("rate_date must be YYYY-MM-DD".to_string()))?
            .format("%Y-%m-%d")
            .to_string();
        if code == base_ccy {
            return Ok(Decimal::ONE);
        }
        let row: Option<String> = db
            .connection()?
            .query_row(
                "SELECT rate_text
                 FROM fx_rates
                 WHERE book_id = ?1 AND currency_code = ?2 AND rate_date <= ?3
                 ORDER BY rate_date DESC
                 LIMIT 1",
                params![book_id, code, norm_date],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let Some(rate_text) = row else {
            return Err(FinanceError::FxRateMissing {
                currency_code: code,
                rate_date: norm_date,
            });
        };
        let value = Decimal::from_str(&rate_text)
            .map_err(|_| FinanceError::FxRate("stored FX rate is invalid".to_string()))?;
        if value <= Decimal::ZERO {
            return Err(FinanceError::FxRate(
                "stored FX rate is invalid".to_string(),
            ));
        }
        Ok(value)
    }

    pub fn convert_minor(
        db: &Database,
        book_id: i64,
        amount_minor: i64,
        currency_code: &str,
        rate_date: &str,
    ) -> Result<i64> {
        let code = Self::normalize_currency(db, currency_code)?;
        let source = db.currency(&code)?;
        let base_code = Self::base_currency(db, book_id)?;
        let base = db.currency(&base_code)?;
        let rate = Self::rate_for(db, book_id, &code, rate_date)?;
        let source_major = minor_to_decimal(amount_minor, &source);
        let converted = source_major
            .checked_mul(rate)
            .ok_or_else(|| FinanceError::MoneyRange("FX conversion overflow".to_string()))?;
        decimal_to_minor(converted, &base)
    }

    fn normalize_currency(db: &Database, currency_code: &str) -> Result<String> {
        let trimmed = currency_code.trim();
        if trimmed.is_empty() {
            return Err(FinanceError::FxRate(
                "currency_code is required".to_string(),
            ));
        }
        Ok(db.currency(trimmed)?.code)
    }

    fn parse_rate(raw: &str) -> Result<Decimal> {
        let canonical = normalize_decimal_text(raw, false)
            .map_err(|_| FinanceError::FxRate("invalid FX rate".to_string()))?;
        let value = Decimal::from_str(&canonical)
            .map_err(|_| FinanceError::FxRate("invalid FX rate".to_string()))?;
        if value <= Decimal::ZERO {
            return Err(FinanceError::FxRate(
                "FX rate must be finite and greater than zero".to_string(),
            ));
        }
        Ok(value.normalize())
    }
}
