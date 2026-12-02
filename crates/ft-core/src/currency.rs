//! Canonical currency registry backed by the `currencies` table.

use ft_domain::{CurrencySpec, FinanceError, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CURRENCIES: &[(&str, &str, &str, u32)] = &[
    ("EUR", "Euro", "€", 2),
    ("USD", "US Dollar", "$", 2),
    ("GBP", "Pound Sterling", "£", 2),
    ("CHF", "Swiss Franc", "CHF", 2),
    ("JPY", "Japanese Yen", "¥", 0),
    ("KWD", "Kuwaiti Dinar", "KWD", 3),
    ("BHD", "Bahraini Dinar", "BHD", 3),
    ("OMR", "Omani Rial", "OMR", 3),
    ("KRW", "South Korean Won", "₩", 0),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyRecord {
    pub code: String,
    pub minor_unit_digits: u32,
}

pub struct CurrencyRegistry;

impl CurrencyRegistry {
    pub fn get(conn: &Connection, code: &str) -> Result<CurrencySpec> {
        let normalized = code.trim().to_ascii_uppercase();
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT code, minor_unit_digits FROM currencies WHERE code=?1 AND active=1",
                [&normalized],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let Some((c, digits)) = row else {
            return Err(FinanceError::UnsupportedCurrency(format!(
                "unsupported currency: {code}"
            )));
        };
        let digits_u32 = u32::try_from(digits).map_err(|_| {
            FinanceError::DatabaseIntegrity("negative minor_unit_digits in currencies".to_string())
        })?;
        CurrencySpec::new(c, digits_u32)
    }

    pub fn list_active(conn: &Connection) -> Result<Vec<CurrencyRecord>> {
        let mut stmt = conn
            .prepare("SELECT code, minor_unit_digits FROM currencies WHERE active=1 ORDER BY code")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                let code: String = r.get(0)?;
                let digits: i64 = r.get(1)?;
                Ok(CurrencyRecord {
                    code,
                    minor_unit_digits: digits.max(0) as u32,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }
}
