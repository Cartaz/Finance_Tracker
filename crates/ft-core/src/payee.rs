//! Payees, aliases, merge workflow and relevance-ranked suggestions (`core/payee_service.py`).

use std::collections::HashMap;

use ft_domain::{FinanceError, Result, normalize_text_nfkc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::database::{Database, with_conn_tx};

pub fn normalize_payee_text(value: &str) -> Result<String> {
    let normalized = normalize_text_nfkc(value);
    if normalized.is_empty() {
        return Err(FinanceError::Validation(
            "payee text cannot be empty".to_string(),
        ));
    }
    Ok(normalized)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payee {
    pub id: i64,
    pub book_id: i64,
    pub name: String,
    pub normalized_name: String,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayeeSuggestion {
    pub id: i64,
    pub name: String,
    pub usage_count: i64,
    pub last_used: Option<String>,
    pub matched_by: String,
}

pub struct PayeeService;

impl PayeeService {
    pub fn create_payee(db: &Database, book_id: i64, name: &str) -> Result<Payee> {
        let clean_name = name.trim();
        let normalized = normalize_payee_text(clean_name)?;
        Self::ensure_book_exists(db.connection()?, book_id)?;
        let payee_id = db.with_tx(|conn| {
            Self::ensure_namespace_available(conn, book_id, &normalized, None, None)?;
            conn.execute(
                "INSERT INTO payees(book_id, name, normalized_name, created_at, updated_at)
                 VALUES (?1, ?2, ?3, datetime('now'), datetime('now'))",
                params![book_id, clean_name, normalized],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(conn.last_insert_rowid())
        })?;
        Self::get_payee(db, book_id, payee_id)
    }

    pub fn resolve_or_create_on(conn: &Connection, book_id: i64, name: &str) -> Result<i64> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(FinanceError::Validation(
                "payee name cannot be empty".to_string(),
            ));
        }
        let normalized = normalize_payee_text(clean_name)?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT p.id FROM payees p
                 WHERE p.book_id = ?1 AND p.archived = 0 AND (
                     p.normalized_name = ?2
                     OR EXISTS (
                         SELECT 1 FROM payee_aliases a
                         WHERE a.book_id = p.book_id AND a.payee_id = p.id
                           AND a.normalized_alias = ?3 AND a.match_type = 'EXACT'
                     )
                 )
                 ORDER BY p.id LIMIT 1",
                params![book_id, normalized, normalized],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(id) = existing {
            return Ok(id);
        }
        Self::ensure_namespace_available(conn, book_id, &normalized, None, None)?;
        conn.execute(
            "INSERT INTO payees(book_id, name, normalized_name, created_at, updated_at)
             VALUES (?1, ?2, ?3, datetime('now'), datetime('now'))",
            params![book_id, clean_name, normalized],
        )
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_payee(db: &Database, book_id: i64, payee_id: i64) -> Result<Payee> {
        Self::get_payee_on(db.connection()?, book_id, payee_id)
    }

    pub fn get_payee_on(conn: &Connection, book_id: i64, payee_id: i64) -> Result<Payee> {
        let found = conn
            .query_row(
                "SELECT id, book_id, name, normalized_name, archived
                 FROM payees WHERE id = ?1 AND book_id = ?2",
                params![payee_id, book_id],
                |r| {
                    Ok(Payee {
                        id: r.get(0)?,
                        book_id: r.get(1)?,
                        name: r.get(2)?,
                        normalized_name: r.get(3)?,
                        archived: r.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(p) = found {
            return Ok(p);
        }
        let other: Option<i64> = conn
            .query_row(
                "SELECT book_id FROM payees WHERE id = ?1",
                [payee_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if other.is_some() {
            return Err(FinanceError::CrossBookReference(format!(
                "payee {payee_id} belongs to another book"
            )));
        }
        Err(FinanceError::PayeeNotFound(format!(
            "unknown payee id: {payee_id}"
        )))
    }

    pub fn rename_payee(db: &Database, book_id: i64, payee_id: i64, name: &str) -> Result<Payee> {
        let payee = Self::get_payee(db, book_id, payee_id)?;
        if payee.archived {
            return Err(FinanceError::PayeeArchived(
                "archived payees cannot be renamed".to_string(),
            ));
        }
        let clean_name = name.trim();
        let normalized = normalize_payee_text(clean_name)?;
        db.with_tx(|conn| {
            if normalized != payee.normalized_name {
                Self::ensure_namespace_available(conn, book_id, &normalized, Some(payee_id), None)?;
            }
            conn.execute(
                "UPDATE payees SET name = ?1, normalized_name = ?2, updated_at = datetime('now')
                 WHERE id = ?3 AND book_id = ?4",
                params![clean_name, normalized, payee_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_payee(db, book_id, payee_id)
    }

    pub fn set_archived(
        db: &Database,
        book_id: i64,
        payee_id: i64,
        archived: bool,
    ) -> Result<Payee> {
        Self::get_payee(db, book_id, payee_id)?;
        db.with_tx(|conn| {
            conn.execute(
                "UPDATE payees SET archived = ?1, updated_at = datetime('now') WHERE id = ?2 AND book_id = ?3",
                params![i64::from(archived), payee_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_payee(db, book_id, payee_id)
    }

    pub fn add_alias(
        db: &Database,
        book_id: i64,
        payee_id: i64,
        alias: &str,
        match_type: &str,
    ) -> Result<i64> {
        let payee = Self::get_payee(db, book_id, payee_id)?;
        if payee.archived {
            return Err(FinanceError::PayeeArchived(
                "cannot add aliases to an archived payee".to_string(),
            ));
        }
        let mt = match_type.trim().to_ascii_uppercase();
        if mt != "EXACT" && mt != "PREFIX" {
            return Err(FinanceError::Validation(format!(
                "unsupported alias match type: {mt}"
            )));
        }
        let clean_alias = alias.trim();
        let normalized = normalize_payee_text(clean_alias)?;
        if normalized == payee.normalized_name {
            return Err(FinanceError::PayeeCollision(
                "alias duplicates the canonical payee name".to_string(),
            ));
        }
        db.with_tx(|conn| {
            Self::ensure_namespace_available(conn, book_id, &normalized, Some(payee_id), None)?;
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT id FROM payee_aliases WHERE book_id = ?1 AND payee_id = ?2 AND normalized_alias = ?3",
                    params![book_id, payee_id, normalized],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if exists.is_some() {
                return Err(FinanceError::PayeeCollision(
                    "alias already exists for this payee".to_string(),
                ));
            }
            conn.execute(
                "INSERT INTO payee_aliases(payee_id, book_id, alias, normalized_alias, match_type, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))",
                params![payee_id, book_id, clean_alias, normalized, mt],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(conn.last_insert_rowid())
        })
    }

    pub fn remove_alias(db: &Database, book_id: i64, payee_id: i64, alias_id: i64) -> Result<()> {
        Self::get_payee(db, book_id, payee_id)?;
        db.with_tx(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM payee_aliases WHERE id = ?1 AND payee_id = ?2 AND book_id = ?3",
                    params![alias_id, payee_id, book_id],
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if deleted != 1 {
                return Err(FinanceError::PayeeNotFound(format!(
                    "unknown alias id: {alias_id}"
                )));
            }
            Ok(())
        })
    }

    pub fn assign_transaction_on(
        conn: &Connection,
        book_id: i64,
        transaction_id: i64,
        payee_id: Option<i64>,
    ) -> Result<()> {
        with_conn_tx(conn, |tx| {
            let tx_book: Option<i64> = tx
                .query_row(
                    "SELECT book_id FROM transactions WHERE id = ?1",
                    [transaction_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let Some(tb) = tx_book else {
                return Err(FinanceError::Validation(format!(
                    "unknown transaction id: {transaction_id}"
                )));
            };
            if tb != book_id {
                return Err(FinanceError::CrossBookReference(
                    "transaction belongs to another book".to_string(),
                ));
            }
            if let Some(pid) = payee_id {
                let row: Option<(i64, i64)> = tx
                    .query_row(
                        "SELECT book_id, archived FROM payees WHERE id = ?1",
                        [pid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                let Some((pb, arch)) = row else {
                    return Err(FinanceError::PayeeNotFound(format!(
                        "unknown payee id: {pid}"
                    )));
                };
                if pb != book_id {
                    return Err(FinanceError::CrossBookReference(
                        "payee belongs to another book".to_string(),
                    ));
                }
                if arch != 0 {
                    return Err(FinanceError::PayeeArchived(
                        "archived payee cannot be assigned".to_string(),
                    ));
                }
            }
            tx.execute(
                "UPDATE transactions SET payee_id = ?1, updated_at = datetime('now') WHERE id = ?2 AND book_id = ?3",
                params![payee_id, transaction_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })
    }

    pub fn merge_payees(
        db: &Database,
        book_id: i64,
        source_id: i64,
        target_id: i64,
    ) -> Result<Payee> {
        if source_id == target_id {
            return Err(FinanceError::Validation(
                "source and target payees must differ".to_string(),
            ));
        }
        let source = Self::get_payee(db, book_id, source_id)?;
        let target = Self::get_payee(db, book_id, target_id)?;
        if source.archived || target.archived {
            return Err(FinanceError::PayeeArchived(
                "only active payees can be merged".to_string(),
            ));
        }
        db.with_tx(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT alias, normalized_alias, match_type FROM payee_aliases
                     WHERE payee_id = ?1 AND book_id = ?2",
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let mut candidates: Vec<(String, String, String)> =
                vec![(source.name.clone(), source.normalized_name.clone(), "EXACT".to_string())];
            let rows = stmt
                .query_map(params![source_id, book_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for r in rows {
                candidates.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
            }
            drop(stmt);

            for (_, normalized, _) in &candidates {
                if normalized == &target.normalized_name {
                    continue;
                }
                Self::ensure_namespace_available(
                    conn,
                    book_id,
                    normalized,
                    Some(source_id),
                    Some(target_id),
                )?;
            }

            conn.execute(
                "UPDATE transactions SET payee_id = ?1 WHERE book_id = ?2 AND payee_id = ?3",
                params![target_id, book_id, source_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            conn.execute(
                "UPDATE scheduled_transactions SET payee_id = ?1, updated_at = datetime('now')
                 WHERE book_id = ?2 AND payee_id = ?3",
                params![target_id, book_id, source_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            conn.execute(
                "DELETE FROM payee_aliases WHERE book_id = ?1 AND payee_id = ?2",
                params![book_id, source_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

            for (alias, normalized, match_type) in &candidates {
                if normalized == &target.normalized_name {
                    continue;
                }
                let exists: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM payee_aliases WHERE book_id = ?1 AND payee_id = ?2 AND normalized_alias = ?3",
                        params![book_id, target_id, normalized],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                if exists.is_none() {
                    conn.execute(
                        "INSERT INTO payee_aliases(payee_id, book_id, alias, normalized_alias, match_type, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))",
                        params![target_id, book_id, alias, normalized, match_type],
                    )
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                }
            }

            conn.execute(
                "UPDATE payees SET archived = 1, updated_at = datetime('now') WHERE id = ?1 AND book_id = ?2",
                params![source_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_payee(db, book_id, target_id)
    }

    pub fn suggest_payees(
        db: &Database,
        book_id: i64,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PayeeSuggestion>> {
        if !(1..=50).contains(&limit) {
            return Err(FinanceError::Validation(
                "suggestion limit must be between 1 and 50".to_string(),
            ));
        }
        let normalized_query = if query.trim().is_empty() {
            String::new()
        } else {
            normalize_payee_text(query)?
        };
        let conn = db.connection()?;
        let mut alias_stmt = conn
            .prepare("SELECT payee_id, normalized_alias FROM payee_aliases WHERE book_id = ?1")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut alias_map: HashMap<i64, Vec<String>> = HashMap::new();
        let arows = alias_stmt
            .query_map([book_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for r in arows {
            let (pid, na) = r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            alias_map.entry(pid).or_default().push(na);
        }
        drop(alias_stmt);

        // Filter matching payees BEFORE scanning transactions so non-matching payees
        // never touch the transactions table.
        let mut payee_stmt = conn
            .prepare(
                "SELECT id, name, normalized_name
                 FROM payees
                 WHERE book_id = ?1 AND archived = 0",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut matched: Vec<(u8, i64, String, &'static str)> = Vec::new();
        let prows = payee_stmt
            .query_map([book_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for row in prows {
            let (id, name, name_norm) =
                row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let aliases = alias_map.get(&id);
            let (relevance, matched_by) = if normalized_query.is_empty() {
                (4u8, "usage")
            } else if name_norm == normalized_query {
                (0, "name_exact")
            } else if name_norm.starts_with(&normalized_query) {
                (1, "name_prefix")
            } else if aliases
                .map(|v| v.iter().any(|a| a == &normalized_query))
                .unwrap_or(false)
            {
                (2, "alias_exact")
            } else if aliases
                .map(|v| v.iter().any(|a| a.starts_with(&normalized_query)))
                .unwrap_or(false)
            {
                (3, "alias_prefix")
            } else {
                continue;
            };
            matched.push((relevance, id, name, matched_by));
        }
        drop(payee_stmt);

        if matched.is_empty() {
            return Ok(Vec::new());
        }

        // Usage stats only for matched payees, in bounded chunks so huge books never exceed
        // SQLite's bound-parameter limit (`SQLITE_MAX_VARIABLE_NUMBER`).
        const STATS_CHUNK: usize = 500;
        let mut usage_map: HashMap<i64, (i64, Option<String>)> =
            HashMap::with_capacity(matched.len());
        for chunk in matched.chunks(STATS_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let stats_sql = format!(
                "SELECT t.payee_id,
                        COUNT(t.id) AS usage_count,
                        MAX(t.transaction_date || COALESCE('T' || t.transaction_time, '')) AS last_used
                 FROM transactions t
                 WHERE t.book_id = ?1
                   AND t.payee_id IN ({placeholders})
                   AND t.kind <> 'REVERSAL'
                   AND NOT EXISTS (
                       SELECT 1 FROM transactions r
                       WHERE r.book_id = t.book_id AND r.reverses_transaction_id = t.id
                   )
                 GROUP BY t.payee_id"
            );
            let bind_vals = std::iter::once(book_id).chain(chunk.iter().map(|(_, id, _, _)| *id));
            let mut stats_stmt = conn
                .prepare(&stats_sql)
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let srows = stats_stmt
                .query_map(rusqlite::params_from_iter(bind_vals), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for r in srows {
                let (pid, cnt, last_used) =
                    r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                usage_map.insert(pid, (cnt, last_used));
            }
        }

        let mut ranked: Vec<(u8, PayeeSuggestion)> = matched
            .into_iter()
            .map(|(relevance, id, name, matched_by)| {
                let (usage_count, last_used) = usage_map.remove(&id).unwrap_or((0, None));
                (
                    relevance,
                    PayeeSuggestion {
                        id,
                        name,
                        usage_count,
                        last_used,
                        matched_by: matched_by.to_string(),
                    },
                )
            })
            .collect();

        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.usage_count.cmp(&a.1.usage_count))
                .then_with(|| {
                    b.1.last_used
                        .as_deref()
                        .unwrap_or("")
                        .cmp(a.1.last_used.as_deref().unwrap_or(""))
                })
                .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
                .then_with(|| a.1.id.cmp(&b.1.id))
        });

        Ok(ranked.into_iter().take(limit).map(|(_, s)| s).collect())
    }

    pub fn aliases_for(
        db: &Database,
        book_id: i64,
        payee_id: i64,
    ) -> Result<Vec<(i64, String, String)>> {
        Self::get_payee(db, book_id, payee_id)?;
        let conn = db.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, alias, match_type FROM payee_aliases
                 WHERE book_id = ?1 AND payee_id = ?2 ORDER BY normalized_alias",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, payee_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    fn ensure_namespace_available(
        conn: &Connection,
        book_id: i64,
        normalized: &str,
        ignore_payee_id: Option<i64>,
        allow_payee_id: Option<i64>,
    ) -> Result<()> {
        let canonical: Option<i64> = conn
            .query_row(
                "SELECT id FROM payees WHERE book_id = ?1 AND normalized_name = ?2",
                params![book_id, normalized],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(owner) = canonical
            && Some(owner) != ignore_payee_id
            && Some(owner) != allow_payee_id
        {
            return Err(FinanceError::PayeeCollision(
                "payee name collides with an existing canonical name".to_string(),
            ));
        }
        let alias: Option<i64> = conn
            .query_row(
                "SELECT payee_id FROM payee_aliases WHERE book_id = ?1 AND normalized_alias = ?2",
                params![book_id, normalized],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(owner) = alias
            && Some(owner) != ignore_payee_id
            && Some(owner) != allow_payee_id
        {
            return Err(FinanceError::PayeeCollision(
                "payee text collides with an existing alias".to_string(),
            ));
        }
        Ok(())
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
}
