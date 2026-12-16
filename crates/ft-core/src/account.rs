//! Account management, hierarchy checks, balances and archive guards (`core/account_service.py`).

use std::collections::HashMap;

use chrono::Local;
use ft_domain::{AccountType, FinanceError, Result, parse_iso_date, parse_iso_time};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::currency::CurrencyRegistry;
use crate::database::{Database, with_conn_tx};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    pub book_id: i64,
    pub parent_id: Option<i64>,
    pub account_type: AccountType,
    pub name: String,
    pub currency_code: Option<String>,
    pub tracking_start_date: Option<String>,
    pub tracking_start_time: Option<String>,
    pub placeholder: bool,
    pub archived: bool,
}

#[derive(Debug, Clone)]
pub struct CreateAccountInput<'a> {
    pub book_id: i64,
    pub account_type: &'a str,
    pub name: &'a str,
    pub parent_id: Option<i64>,
    pub currency_code: Option<&'a str>,
    pub tracking_start_date: Option<&'a str>,
    pub tracking_start_time: Option<&'a str>,
    pub placeholder: bool,
}

pub struct AccountService;

impl AccountService {
    pub fn create_account(db: &Database, input: CreateAccountInput<'_>) -> Result<Account> {
        let conn = db.connection()?;
        Self::create_account_on(conn, input)
    }

    pub fn create_account_on(conn: &Connection, input: CreateAccountInput<'_>) -> Result<Account> {
        let account_type = AccountType::parse(input.account_type)?;
        let clean_name = input.name.trim();
        if clean_name.is_empty() {
            return Err(FinanceError::Validation(
                "account name cannot be empty".to_string(),
            ));
        }
        Self::ensure_book_exists(conn, input.book_id)?;

        let (currency_code, tracking_start_date, tracking_start_time) = if account_type.is_balance()
        {
            let Some(ccy) = input.currency_code else {
                return Err(FinanceError::Validation(
                    "asset and liability accounts require currency and tracking start date"
                        .to_string(),
                ));
            };
            let Some(start_date) = input.tracking_start_date else {
                return Err(FinanceError::Validation(
                    "asset and liability accounts require currency and tracking start date"
                        .to_string(),
                ));
            };
            let spec = CurrencyRegistry::get(conn, ccy)?;
            let parsed_date = parse_iso_date(start_date)?.format("%Y-%m-%d").to_string();
            let parsed_time = match input.tracking_start_time {
                Some(t) => Some(parse_iso_time(t)?.1),
                None => None,
            };
            (Some(spec.code), Some(parsed_date), parsed_time)
        } else {
            if input.currency_code.is_some()
                || input.tracking_start_date.is_some()
                || input.tracking_start_time.is_some()
            {
                return Err(FinanceError::Validation(
                    "income, expense and equity accounts cannot have currency or tracking boundary"
                        .to_string(),
                ));
            }
            (None, None, None)
        };

        if let Some(pid) = input.parent_id {
            let parent = Self::get_account_on(conn, input.book_id, pid)?;
            if parent.account_type != account_type {
                return Err(FinanceError::AccountHierarchy(
                    "parent and child account types must match".to_string(),
                ));
            }
        }

        let account_id = with_conn_tx(conn, |tx| {
            tx.execute(
                "INSERT INTO accounts(
                    book_id, parent_id, type, name, currency_code,
                    tracking_start_date, tracking_start_time, placeholder,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, datetime('now'), datetime('now'))",
                params![
                    input.book_id,
                    input.parent_id,
                    account_type.as_str(),
                    clean_name,
                    currency_code,
                    tracking_start_date,
                    tracking_start_time,
                    i64::from(input.placeholder),
                ],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(tx.last_insert_rowid())
        })?;
        Self::get_account_on(conn, input.book_id, account_id)
    }

    pub fn get_account(db: &Database, book_id: i64, account_id: i64) -> Result<Account> {
        Self::get_account_on(db.connection()?, book_id, account_id)
    }

    pub fn get_account_on(conn: &Connection, book_id: i64, account_id: i64) -> Result<Account> {
        conn.query_row(
            "SELECT id, book_id, parent_id, type, name, currency_code,
                    tracking_start_date, tracking_start_time, placeholder, archived
             FROM accounts
             WHERE id = ?1 AND book_id = ?2",
            params![account_id, book_id],
            Self::row_to_account,
        )
        .optional()
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
        .ok_or_else(|| {
            FinanceError::AccountNotFound(format!(
                "account {account_id} does not exist in book {book_id}"
            ))
        })
    }

    pub fn list_accounts(
        db: &Database,
        book_id: i64,
        include_archived: bool,
    ) -> Result<Vec<Account>> {
        Self::list_accounts_on(db.connection()?, book_id, include_archived)
    }

    pub fn list_accounts_on(
        conn: &Connection,
        book_id: i64,
        include_archived: bool,
    ) -> Result<Vec<Account>> {
        let sql = if include_archived {
            "SELECT id, book_id, parent_id, type, name, currency_code,
                    tracking_start_date, tracking_start_time, placeholder, archived
             FROM accounts
             WHERE book_id = ?1
             ORDER BY type, name COLLATE NOCASE, id"
        } else {
            "SELECT id, book_id, parent_id, type, name, currency_code,
                    tracking_start_date, tracking_start_time, placeholder, archived
             FROM accounts
             WHERE book_id = ?1 AND archived = 0
             ORDER BY type, name COLLATE NOCASE, id"
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map([book_id], Self::row_to_account)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn rename_account(
        db: &Database,
        book_id: i64,
        account_id: i64,
        name: &str,
    ) -> Result<Account> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(FinanceError::Validation(
                "account name cannot be empty".to_string(),
            ));
        }
        if Self::get_account(db, book_id, account_id)?.account_type == AccountType::Equity {
            return Err(FinanceError::Validation(
                "system equity accounts cannot be renamed".to_string(),
            ));
        }
        db.with_tx(|conn| {
            conn.execute(
                "UPDATE accounts SET name = ?1, updated_at = datetime('now') WHERE id = ?2 AND book_id = ?3",
                params![clean_name, account_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_account(db, book_id, account_id)
    }

    pub fn move_account(
        db: &Database,
        book_id: i64,
        account_id: i64,
        new_parent_id: Option<i64>,
    ) -> Result<Account> {
        let account = Self::get_account(db, book_id, account_id)?;
        if new_parent_id == Some(account_id) {
            return Err(FinanceError::AccountHierarchy(
                "an account cannot be its own parent".to_string(),
            ));
        }
        if let Some(pid) = new_parent_id {
            let parent = Self::get_account(db, book_id, pid)?;
            if parent.account_type != account.account_type {
                return Err(FinanceError::AccountHierarchy(
                    "parent and child account types must match".to_string(),
                ));
            }
            let mut cursor = parent;
            while let Some(next_pid) = cursor.parent_id {
                if next_pid == account_id {
                    return Err(FinanceError::AccountHierarchy(
                        "account move would create a cycle".to_string(),
                    ));
                }
                cursor = Self::get_account(db, book_id, next_pid)?;
            }
        }
        db.with_tx(|conn| {
            conn.execute(
                "UPDATE accounts SET parent_id = ?1, updated_at = datetime('now') WHERE id = ?2 AND book_id = ?3",
                params![new_parent_id, account_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_account(db, book_id, account_id)
    }

    pub fn set_archived(
        db: &Database,
        book_id: i64,
        account_id: i64,
        archived: bool,
    ) -> Result<Account> {
        let account = Self::get_account(db, book_id, account_id)?;
        db.with_tx(|conn| {
            if archived
                && !account.archived
                && let Some(blocker) = Self::archive_blocker(conn, &account)?
            {
                return Err(FinanceError::Validation(format!(
                    "impossibile archiviare '{}': {blocker}",
                    account.name
                )));
            }
            if !archived
                && account.archived
                && let Some(pid) = account.parent_id
            {
                let parent = Self::get_account_on(conn, book_id, pid)?;
                if parent.archived {
                    return Err(FinanceError::Validation(format!(
                        "ripristina prima '{}': la voce padre è archiviata",
                        parent.name
                    )));
                }
            }
            conn.execute(
                "UPDATE accounts SET archived = ?1, updated_at = datetime('now') WHERE id = ?2 AND book_id = ?3",
                params![i64::from(archived), account_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_account(db, book_id, account_id)
    }

    fn archive_blocker(conn: &Connection, account: &Account) -> Result<Option<&'static str>> {
        if account.account_type == AccountType::Equity {
            return Ok(Some("è un conto di sistema"));
        }
        let pending: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM import_rows r
                 JOIN import_batches b ON b.id = r.batch_id AND b.book_id = r.book_id
                 WHERE b.book_id = ?1 AND b.account_id = ?2
                   AND r.review_state NOT IN ('MATCHED', 'POSTED', 'IGNORED')
                 LIMIT 1",
                params![account.book_id, account.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if pending.is_some() {
            return Ok(Some("ha righe importate ancora da riconciliare"));
        }
        let child: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM accounts WHERE book_id=?1 AND parent_id=?2 AND archived=0 LIMIT 1",
                params![account.book_id, account.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if child.is_some() {
            return Ok(Some("ha sottovoci non archiviate"));
        }
        if account.account_type.is_balance()
            && Self::native_balance_on(conn, account.book_id, account.id)? != 0
        {
            return Ok(Some("il saldo non è zero"));
        }
        let schedule: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM scheduled_transactions
                 WHERE book_id=?1 AND ?2 IN (source_account_id, counter_account_id)
                   AND (end_date IS NULL OR next_due_date <= end_date)
                 LIMIT 1",
                params![account.book_id, account.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if schedule.is_some() {
            return Ok(Some("è usato da una transazione programmata non conclusa"));
        }
        let current_period = Local::now().format("%Y-%m").to_string();
        let budget: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM budgets WHERE book_id=?1 AND category_account_id=?2 AND period >= ?3 LIMIT 1",
                params![account.book_id, account.id, current_period],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if budget.is_some() {
            return Ok(Some("ha un budget per il mese corrente o futuri"));
        }
        let mut loan_stmt = conn
            .prepare(
                "SELECT liability_account_id FROM loans
                 WHERE book_id=?1 AND ?2 IN (
                     liability_account_id, payment_account_id, interest_expense_account_id
                 )",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let loan_ids: Vec<i64> = loan_stmt
            .query_map(params![account.book_id, account.id], |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for liab_id in loan_ids {
            if Self::native_balance_on(conn, account.book_id, liab_id)? != 0 {
                return Ok(Some("è usato da un prestito non estinto"));
            }
        }
        Ok(None)
    }

    pub fn native_balance(db: &Database, book_id: i64, account_id: i64) -> Result<i64> {
        Self::native_balance_on(db.connection()?, book_id, account_id)
    }

    pub fn native_balance_on(conn: &Connection, book_id: i64, account_id: i64) -> Result<i64> {
        let account = Self::get_account_on(conn, book_id, account_id)?;
        if !account.account_type.is_balance() {
            return Err(FinanceError::Validation(
                "native balances exist only for asset and liability accounts".to_string(),
            ));
        }
        let value: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(quantity_minor), 0) FROM entries WHERE account_id = ?1 AND book_id = ?2",
                params![account_id, book_id],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(value)
    }

    /// Native balances of the balance accounts of `book_id` in a single query (same definition as
    /// [`Self::native_balance_on`]), restricted to `only` when given. Non-balance account types
    /// yield an empty map.
    pub fn native_balances(
        db: &Database,
        book_id: i64,
        only: Option<AccountType>,
    ) -> Result<HashMap<i64, i64>> {
        if only.is_some_and(|t| !t.is_balance()) {
            return Ok(HashMap::new());
        }
        let conn = db.connection()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT a.id, COALESCE((
                     SELECT SUM(e.quantity_minor)
                     FROM entries e
                     WHERE e.book_id = a.book_id AND e.account_id = a.id
                 ), 0)
                 FROM accounts a
                 WHERE a.book_id = ?1 AND a.type IN ('ASSET', 'LIABILITY')
                   AND (?2 IS NULL OR a.type = ?2)",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, only.map(AccountType::as_str)], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        rows.collect::<std::result::Result<HashMap<_, _>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))
    }

    fn ensure_book_exists(conn: &Connection, book_id: i64) -> Result<()> {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM books WHERE id = ?1 AND archived = 0",
                [book_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if exists.is_none() {
            return Err(FinanceError::Validation(format!(
                "book does not exist or is archived: {book_id}"
            )));
        }
        Ok(())
    }

    fn row_to_account(row: &Row<'_>) -> rusqlite::Result<Account> {
        let type_str: String = row.get(3)?;
        let account_type = AccountType::parse(&type_str).unwrap_or(AccountType::Asset);
        let placeholder_i: i64 = row.get(8)?;
        let archived_i: i64 = row.get(9)?;
        Ok(Account {
            id: row.get(0)?,
            book_id: row.get(1)?,
            parent_id: row.get(2)?,
            account_type,
            name: row.get(4)?,
            currency_code: row.get(5)?,
            tracking_start_date: row.get(6)?,
            tracking_start_time: row.get(7)?,
            placeholder: placeholder_i != 0,
            archived: archived_i != 0,
        })
    }
}
