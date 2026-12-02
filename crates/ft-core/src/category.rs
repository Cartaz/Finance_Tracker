//! Category hierarchy, sibling uniqueness, path formatting and suggestions (`core/category_service.py`).

use std::collections::{HashMap, HashSet};

use ft_domain::{AccountType, FinanceError, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::account::{Account, AccountService, CreateAccountInput};
use crate::database::Database;
use crate::payee::normalize_payee_text;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategorySuggestion {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub account_type: AccountType,
    pub payee_usage_count: i64,
    pub usage_count: i64,
    pub last_used: Option<String>,
}

pub struct CategoryService;

impl CategoryService {
    pub fn create_category(
        db: &Database,
        book_id: i64,
        category_type: &str,
        name: &str,
        parent_id: Option<i64>,
        placeholder: bool,
    ) -> Result<Account> {
        let parsed = AccountType::parse(category_type).map_err(|_| {
            FinanceError::Category("categories must be EXPENSE or INCOME accounts".to_string())
        })?;
        if !parsed.is_category() {
            return Err(FinanceError::Category(
                "categories must be EXPENSE or INCOME accounts".to_string(),
            ));
        }
        Self::ensure_sibling_name_available(db, book_id, parsed, parent_id, name, None)?;
        AccountService::create_account(
            db,
            CreateAccountInput {
                book_id,
                account_type: parsed.as_str(),
                name,
                parent_id,
                currency_code: None,
                tracking_start_date: None,
                tracking_start_time: None,
                placeholder,
            },
        )
    }

    pub fn rename_category(
        db: &Database,
        book_id: i64,
        category_id: i64,
        name: &str,
    ) -> Result<Account> {
        let cat = Self::require_category(db, book_id, category_id)?;
        Self::ensure_sibling_name_available(
            db,
            book_id,
            cat.account_type,
            cat.parent_id,
            name,
            Some(category_id),
        )?;
        AccountService::rename_account(db, book_id, category_id, name)
    }

    pub fn move_category(
        db: &Database,
        book_id: i64,
        category_id: i64,
        new_parent_id: Option<i64>,
    ) -> Result<Account> {
        let cat = Self::require_category(db, book_id, category_id)?;
        if let Some(pid) = new_parent_id {
            let parent = Self::require_category(db, book_id, pid)?;
            if parent.account_type != cat.account_type {
                return Err(FinanceError::Category(
                    "parent and child category types must match".to_string(),
                ));
            }
        }
        Self::ensure_sibling_name_available(
            db,
            book_id,
            cat.account_type,
            new_parent_id,
            &cat.name,
            Some(category_id),
        )?;
        AccountService::move_account(db, book_id, category_id, new_parent_id)
    }

    pub fn set_archived(
        db: &Database,
        book_id: i64,
        category_id: i64,
        archived: bool,
    ) -> Result<Account> {
        Self::require_category(db, book_id, category_id)?;
        AccountService::set_archived(db, book_id, category_id, archived)
    }

    /// Build a fast in-memory map of `category_id -> "Parent › Child"` for the whole book
    /// so reporting & budgeting never perform N+1 account lookups.
    pub fn build_category_paths(db: &Database, book_id: i64) -> Result<HashMap<i64, String>> {
        let accounts = AccountService::list_accounts(db, book_id, true)?;
        let by_id: HashMap<i64, &Account> = accounts.iter().map(|a| (a.id, a)).collect();
        let mut paths = HashMap::new();
        for acc in &accounts {
            if !acc.account_type.is_category() {
                continue;
            }
            let path = Self::resolve_path_from_map(acc, &by_id)?;
            paths.insert(acc.id, path);
        }
        Ok(paths)
    }

    pub fn resolve_path_from_map(
        category: &Account,
        by_id: &HashMap<i64, &Account>,
    ) -> Result<String> {
        let mut names = vec![category.name.as_str()];
        let mut current = category;
        let mut seen = HashSet::new();
        seen.insert(category.id);
        while let Some(pid) = current.parent_id {
            if !seen.insert(pid) {
                return Err(FinanceError::Category(
                    "category hierarchy contains a cycle".to_string(),
                ));
            }
            let parent = by_id.get(&pid).ok_or_else(|| {
                FinanceError::AccountNotFound(format!("account {pid} does not exist"))
            })?;
            names.push(parent.name.as_str());
            current = parent;
        }
        names.reverse();
        Ok(names.join(" › "))
    }

    pub fn category_path(db: &Database, book_id: i64, category_id: i64) -> Result<String> {
        let category = Self::require_category(db, book_id, category_id)?;
        let mut names = vec![category.name.clone()];
        let mut current = category;
        let mut seen = HashSet::new();
        seen.insert(current.id);
        while let Some(pid) = current.parent_id {
            if !seen.insert(pid) {
                return Err(FinanceError::Category(
                    "category hierarchy contains a cycle".to_string(),
                ));
            }
            current = AccountService::get_account(db, book_id, pid)?;
            names.push(current.name.clone());
        }
        names.reverse();
        Ok(names.join(" › "))
    }

    pub fn suggest_categories(
        db: &Database,
        book_id: i64,
        query: &str,
        category_type: &str,
        payee_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<CategorySuggestion>> {
        let parsed = AccountType::parse(category_type).map_err(|_| {
            FinanceError::Category("category_type must be EXPENSE or INCOME".to_string())
        })?;
        if !parsed.is_category() {
            return Err(FinanceError::Category(
                "category_type must be EXPENSE or INCOME".to_string(),
            ));
        }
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
        if let Some(pid) = payee_id {
            let row: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT book_id, archived FROM payees WHERE id = ?1",
                    [pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if row.is_none_or(|(pb, arch)| pb != book_id || arch != 0) {
                return Err(FinanceError::Category(
                    "payee is unavailable in this book".to_string(),
                ));
            }
        }

        let paths = Self::build_category_paths(db, book_id)?;
        let mut stmt = conn
            .prepare(
                "SELECT a.id, a.name,
                        COUNT(t.id) AS usage_count,
                        MAX(t.transaction_date || COALESCE('T' || t.transaction_time, '')) AS last_used,
                        SUM(CASE WHEN ?1 IS NOT NULL AND t.payee_id = ?2 THEN 1 ELSE 0 END)
                            AS payee_usage_count
                 FROM accounts a
                 LEFT JOIN entries e
                     ON e.book_id = a.book_id AND e.account_id = a.id
                 LEFT JOIN transactions t
                     ON t.book_id = e.book_id AND t.id = e.transaction_id
                    AND t.kind <> 'REVERSAL'
                    AND NOT EXISTS (
                        SELECT 1 FROM transactions r
                        WHERE r.book_id = t.book_id AND r.reverses_transaction_id = t.id
                    )
                 WHERE a.book_id = ?3 AND a.type = ?4
                   AND a.archived = 0 AND a.placeholder = 0
                 GROUP BY a.id",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        let rows = stmt
            .query_map(params![payee_id, payee_id, book_id, parsed.as_str()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        let mut suggestions = Vec::new();
        for r in rows {
            let (id, name, usage_count, last_used, payee_usage_count) =
                r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let path = paths.get(&id).cloned().unwrap_or_else(|| name.clone());
            if !normalized_query.is_empty() {
                let name_norm = normalize_payee_text(&name)?;
                let path_norm = normalize_payee_text(&path.replace('›', " "))?;
                let needle = format!(" {normalized_query}");
                if !(name_norm.starts_with(&normalized_query)
                    || path_norm.starts_with(&normalized_query)
                    || path_norm.contains(&needle))
                {
                    continue;
                }
            }
            suggestions.push(CategorySuggestion {
                id,
                name,
                path,
                account_type: parsed,
                payee_usage_count,
                usage_count,
                last_used,
            });
        }

        suggestions.sort_by(|a, b| {
            let ord = if payee_id.is_some() {
                b.payee_usage_count.cmp(&a.payee_usage_count)
            } else {
                std::cmp::Ordering::Equal
            };
            ord.then_with(|| b.usage_count.cmp(&a.usage_count))
                .then_with(|| {
                    b.last_used
                        .as_deref()
                        .unwrap_or("")
                        .cmp(a.last_used.as_deref().unwrap_or(""))
                })
                .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        suggestions.truncate(limit);
        Ok(suggestions)
    }

    fn require_category(db: &Database, book_id: i64, category_id: i64) -> Result<Account> {
        let acc = AccountService::get_account(db, book_id, category_id)?;
        if !acc.account_type.is_category() {
            return Err(FinanceError::Category(format!(
                "account {category_id} is not a category"
            )));
        }
        Ok(acc)
    }

    fn ensure_sibling_name_available(
        db: &Database,
        book_id: i64,
        category_type: AccountType,
        parent_id: Option<i64>,
        name: &str,
        ignore_id: Option<i64>,
    ) -> Result<()> {
        let normalized = normalize_payee_text(name)?;
        for acc in AccountService::list_accounts(db, book_id, true)? {
            if Some(acc.id) == ignore_id {
                continue;
            }
            if acc.account_type != category_type || acc.parent_id != parent_id {
                continue;
            }
            if normalize_payee_text(&acc.name)? == normalized {
                return Err(FinanceError::Category(
                    "a sibling category with this name already exists".to_string(),
                ));
            }
        }
        Ok(())
    }
}
