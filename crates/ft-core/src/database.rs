//! SQLite connection lifecycle, WAL/FK enforcement, migrations, integrity checks and transactions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use ft_domain::{CurrencySpec, FinanceError, Result};
use rusqlite::{Connection, OptionalExtension};

use crate::SCHEMA_VERSION;
use crate::currency::CurrencyRegistry;
use crate::migrations::apply_migrations;

pub struct Database {
    path: PathBuf,
    conn: Option<Connection>,
    currency_cache: RefCell<HashMap<String, CurrencySpec>>,
}

impl Database {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            conn: None,
            currency_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn open(&mut self) -> Result<&Connection> {
        if self.conn.is_none() {
            if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            }
            let conn = Connection::open(&self.path)
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            conn.execute_batch("PRAGMA foreign_keys = ON;")
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let fk: i64 = conn
                .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if fk != 1 {
                return Err(FinanceError::DatabaseIntegrity(
                    "SQLite foreign key enforcement could not be enabled".to_string(),
                ));
            }
            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if !journal_mode.eq_ignore_ascii_case("wal") {
                return Err(FinanceError::DatabaseIntegrity(format!(
                    "SQLite WAL mode unavailable: {journal_mode}"
                )));
            }
            self.conn = Some(conn);
        }
        self.connection()
    }

    pub fn connection(&self) -> Result<&Connection> {
        self.conn.as_ref().ok_or_else(|| {
            FinanceError::DatabaseIntegrity("database connection is not open".to_string())
        })
    }

    /// Run `f` inside an explicit atomic SQLite transaction (or nested SAVEPOINT if already in a tx).
    pub fn with_tx<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let conn = self.connection()?;
        with_conn_tx(conn, f)
    }

    pub fn migrate(&mut self) -> Result<()> {
        let current = self.current_schema_version()?;
        if current > SCHEMA_VERSION {
            return Err(FinanceError::DatabaseIntegrity(format!(
                "database schema {current} is newer than supported schema {SCHEMA_VERSION}"
            )));
        }
        if current == SCHEMA_VERSION {
            return Ok(());
        }
        let conn = self.connection()?;
        with_conn_tx(conn, |tx| apply_migrations(tx, current, SCHEMA_VERSION))
    }

    pub fn current_schema_version(&self) -> Result<i64> {
        let conn = self.connection()?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if exists.is_none() {
            return Ok(0);
        }
        let version: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(version)
    }

    pub fn currency(&self, code: &str) -> Result<CurrencySpec> {
        let key = code.trim().to_ascii_uppercase();
        if let Some(cached) = self.currency_cache.borrow().get(&key) {
            return Ok(cached.clone());
        }
        let spec = CurrencyRegistry::get(self.connection()?, code)?;
        self.currency_cache
            .borrow_mut()
            .insert(spec.code.clone(), spec.clone());
        Ok(spec)
    }

    /// Monotonic revision token `(local_total_changes, external_data_version)` that advances
    /// whenever any write commits on this connection OR on another/worker connection.
    pub fn freshness_token(&self) -> Result<(u64, i64)> {
        let conn = self.connection()?;
        let ext_ver: i64 = conn
            .pragma_query_value(None, "data_version", |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok((conn.total_changes(), ext_ver))
    }

    pub fn integrity_check(&self) -> Result<()> {
        let conn = self.connection()?;
        let res: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if res != "ok" {
            return Err(FinanceError::DatabaseIntegrity(format!(
                "SQLite integrity_check failed: {res}"
            )));
        }
        let mut stmt = conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if rows
            .next()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .is_some()
        {
            return Err(FinanceError::DatabaseIntegrity(
                "SQLite foreign_key_check reported violations".to_string(),
            ));
        }
        Ok(())
    }

    pub fn checkpoint(&self) -> Result<()> {
        let Some(conn) = self.conn.as_ref() else {
            return Ok(());
        };
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if busy != 0 {
            return Err(FinanceError::DatabaseIntegrity(
                "SQLite WAL checkpoint could not complete".to_string(),
            ));
        }
        Ok(())
    }

    pub fn close(&mut self) {
        self.currency_cache.borrow_mut().clear();
        self.conn = None;
    }
}

/// Execute `f` atomically on `conn`. Uses `BEGIN IMMEDIATE` when autocommit is on,
/// or a `SAVEPOINT` when already inside an outer transaction.
pub fn with_conn_tx<T, F>(conn: &Connection, f: F) -> Result<T>
where
    F: FnOnce(&Connection) -> Result<T>,
{
    if conn.is_autocommit() {
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        match f(conn) {
            Ok(val) => {
                conn.execute_batch("COMMIT")
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                Ok(val)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    } else {
        let sp = format!("sp_{}", uuid::Uuid::new_v4().simple());
        conn.execute_batch(&format!("SAVEPOINT {sp}"))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        match f(conn) {
            Ok(val) => {
                conn.execute_batch(&format!("RELEASE SAVEPOINT {sp}"))
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                Ok(val)
            }
            Err(err) => {
                let _ = conn.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp}"
                ));
                Err(err)
            }
        }
    }
}
