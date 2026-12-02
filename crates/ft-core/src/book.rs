//! Personal book bootstrap and lookup (`core/book_service.py`).

use ft_domain::{FinanceError, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::database::Database;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    pub id: i64,
    pub name: String,
    pub base_currency_code: String,
}

pub struct BookService;

impl BookService {
    pub fn current_book(db: &Database) -> Result<Option<Book>> {
        let conn = db.connection()?;
        conn.query_row(
            "SELECT b.id, b.name, b.base_currency_code
             FROM books b
             JOIN book_members bm ON bm.book_id = b.id
             JOIN users u ON u.id = bm.user_id
             WHERE b.archived = 0 AND u.archived = 0
             ORDER BY b.id LIMIT 1",
            [],
            |r| {
                Ok(Book {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    base_currency_code: r.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))
    }

    pub fn create_personal_book(
        db: &Database,
        user_name: &str,
        book_name: &str,
        currency_code: &str,
    ) -> Result<Book> {
        if Self::current_book(db)?.is_some() {
            return Err(FinanceError::Validation(
                "a personal book already exists".to_string(),
            ));
        }
        let clean_user = user_name.trim();
        let clean_book = book_name.trim();
        if clean_user.is_empty() || clean_book.is_empty() {
            return Err(FinanceError::Validation(
                "user and book names cannot be empty".to_string(),
            ));
        }
        let currency = db.currency(currency_code)?;
        let book_id = db.with_tx(|conn| {
            conn.execute(
                "INSERT INTO users(name, created_at, updated_at) VALUES (?1, datetime('now'), datetime('now'))",
                [clean_user],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let user_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO books(name, base_currency_code, created_at, updated_at)
                 VALUES (?1, ?2, datetime('now'), datetime('now'))",
                params![clean_book, currency.code],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let book_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO book_members(book_id, user_id, role) VALUES (?1, ?2, 'OWNER')",
                params![book_id, user_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(book_id)
        })?;
        Ok(Book {
            id: book_id,
            name: clean_book.to_string(),
            base_currency_code: currency.code,
        })
    }
}
