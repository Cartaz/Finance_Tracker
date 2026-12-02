//! Monthly category budgets with non-overlapping hierarchy scopes and fail-closed FX (`core/budget_service.py`).

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::NaiveDate;
use ft_domain::{AccountType, FinanceError, Result, calendar::days_in_month};
use rusqlite::{OptionalExtension, params};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::account::AccountService;
use crate::category::CategoryService;
use crate::database::Database;
use crate::fx::FxService;
use crate::reporting::{MissingFx, ReportingService};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub id: i64,
    pub book_id: i64,
    pub category_account_id: i64,
    pub period: String,
    pub amount_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetTarget {
    pub category_account_id: i64,
    pub category_name: String,
    pub category_path: String,
    pub placeholder: bool,
    pub has_budget: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetStatusItem {
    pub id: i64,
    pub category_account_id: i64,
    pub category_name: String,
    pub category_path: String,
    pub amount_minor: i64,
    pub spent_minor: Option<i64>,
    pub remaining_minor: Option<i64>,
    pub usage_bps: Option<i64>,
    pub over_budget: Option<bool>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetPeriodStatus {
    pub period: String,
    pub start_date: String,
    pub end_date: String,
    pub base_currency: String,
    pub targets: Vec<BudgetTarget>,
    pub budgets: Vec<BudgetStatusItem>,
    pub total_budget_minor: i64,
    pub total_spent_minor: Option<i64>,
    pub total_remaining_minor: Option<i64>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

pub struct BudgetService;

impl BudgetService {
    pub fn set_budget(
        db: &Database,
        book_id: i64,
        category_account_id: i64,
        period: &str,
        amount_minor: i64,
    ) -> Result<Budget> {
        let normalized_period = Self::normalize_period(period)?;
        if amount_minor <= 0 {
            return Err(FinanceError::Budget(
                "budget amount_minor must be a positive integer".to_string(),
            ));
        }
        let category = AccountService::get_account(db, book_id, category_account_id)?;
        if category.account_type != AccountType::Expense {
            return Err(FinanceError::Budget(
                "budgets require an EXPENSE category".to_string(),
            ));
        }
        if category.archived {
            return Err(FinanceError::Budget(
                "budgets require a non-archived category".to_string(),
            ));
        }
        let children = Self::expense_children(db, book_id)?;
        db.with_tx(|conn| {
            let mut stmt = conn
                .prepare("SELECT category_account_id FROM budgets WHERE book_id=?1 AND period=?2")
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let existing: HashSet<i64> = stmt
                .query_map(params![book_id, normalized_period], |r| r.get(0))
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
                .collect::<std::result::Result<HashSet<_>, _>>()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
                .into_iter()
                .filter(|&id| id != category_account_id)
                .collect();
            drop(stmt);

            if !existing.is_empty() {
                let new_subtree = Self::subtree_ids(category_account_id, &children)?;
                for ex_id in existing {
                    let ex_subtree = Self::subtree_ids(ex_id, &children)?;
                    if new_subtree.contains(&ex_id) || ex_subtree.contains(&category_account_id) {
                        return Err(FinanceError::Budget(
                            "budgets in the same period cannot overlap ancestor and descendant categories"
                                .to_string(),
                        ));
                    }
                }
            }

            conn.execute(
                "INSERT INTO budgets(
                    book_id, category_account_id, period, amount_minor, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, datetime('now'), datetime('now'))
                 ON CONFLICT(book_id, category_account_id, period) DO UPDATE SET
                    amount_minor=excluded.amount_minor,
                    updated_at=datetime('now')",
                params![book_id, category_account_id, normalized_period, amount_minor],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_budget(db, book_id, category_account_id, &normalized_period)
    }

    pub fn get_budget(
        db: &Database,
        book_id: i64,
        category_account_id: i64,
        period: &str,
    ) -> Result<Budget> {
        let normalized_period = Self::normalize_period(period)?;
        db.connection()?
            .query_row(
                "SELECT id, book_id, category_account_id, period, amount_minor
                 FROM budgets
                 WHERE book_id=?1 AND category_account_id=?2 AND period=?3",
                params![book_id, category_account_id, normalized_period],
                |r| {
                    Ok(Budget {
                        id: r.get(0)?,
                        book_id: r.get(1)?,
                        category_account_id: r.get(2)?,
                        period: r.get(3)?,
                        amount_minor: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .ok_or_else(|| FinanceError::Budget("budget not found".to_string()))
    }

    pub fn delete_budget(db: &Database, book_id: i64, budget_id: i64) -> Result<()> {
        if budget_id < 1 {
            return Err(FinanceError::Budget(
                "invalid budget identifier".to_string(),
            ));
        }
        let deleted = db.with_tx(|conn| {
            conn.execute(
                "DELETE FROM budgets WHERE id=?1 AND book_id=?2",
                params![budget_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))
        })?;
        if deleted != 1 {
            return Err(FinanceError::Budget("budget not found".to_string()));
        }
        Ok(())
    }

    pub fn period_status(db: &Database, book_id: i64, period: &str) -> Result<BudgetPeriodStatus> {
        let normalized_period = Self::normalize_period(period)?;
        let (start, end) = Self::period_bounds(&normalized_period)?;
        let conn = db.connection()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, book_id, category_account_id, period, amount_minor
                 FROM budgets
                 WHERE book_id=?1 AND period=?2
                 ORDER BY category_account_id, id",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let budgets: Vec<Budget> = stmt
            .query_map(params![book_id, normalized_period], |r| {
                Ok(Budget {
                    id: r.get(0)?,
                    book_id: r.get(1)?,
                    category_account_id: r.get(2)?,
                    period: r.get(3)?,
                    amount_minor: r.get(4)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        drop(stmt);

        let base_currency = FxService::base_currency(db, book_id)?;
        let children = Self::expense_children(db, book_id)?;
        Self::assert_scopes_non_overlapping(&budgets, &children)?;
        let cat_paths = CategoryService::build_category_paths(db, book_id)?;
        let targets = Self::budget_targets(db, book_id, &budgets, &children, &cat_paths)?;

        if budgets.is_empty() {
            return Ok(BudgetPeriodStatus {
                period: normalized_period,
                start_date: start,
                end_date: end,
                base_currency,
                targets,
                budgets: Vec::new(),
                total_budget_minor: 0,
                total_spent_minor: Some(0),
                total_remaining_minor: Some(0),
                complete: true,
                missing_fx: Vec::new(),
            });
        }

        let report = ReportingService::category_report(db, book_id, &start, &end, "EXPENSE", None)?;
        let direct: HashMap<i64, _> = report
            .into_iter()
            .map(|item| (item.account_id, item))
            .collect();
        let all_accounts: HashMap<i64, _> = AccountService::list_accounts(db, book_id, true)?
            .into_iter()
            .map(|a| (a.id, a))
            .collect();

        let mut items = Vec::with_capacity(budgets.len());
        let mut overall_missing: BTreeSet<(String, String)> = BTreeSet::new();
        let mut total_budget = 0i64;
        let mut total_spent = 0i64;
        let mut total_complete = true;

        for b in &budgets {
            let subtree = Self::subtree_ids(b.category_account_id, &children)?;
            let mut spent = 0i64;
            let mut complete = true;
            let mut missing: BTreeSet<(String, String)> = BTreeSet::new();
            for acc_id in subtree {
                if let Some(item) = direct.get(&acc_id) {
                    for m in &item.missing_fx {
                        missing.insert((m.currency.clone(), m.date.clone()));
                    }
                    match item.amount_minor {
                        Some(amt) if item.complete => spent += amt,
                        _ => complete = false,
                    }
                }
            }
            let cat_name = all_accounts
                .get(&b.category_account_id)
                .map(|a| a.name.clone())
                .unwrap_or_default();
            let cat_path = cat_paths
                .get(&b.category_account_id)
                .cloned()
                .unwrap_or_else(|| cat_name.clone());
            let remaining = if complete {
                Some(b.amount_minor - spent)
            } else {
                None
            };
            let usage_bps = if complete {
                let ratio =
                    Decimal::from(spent) * Decimal::from(10_000) / Decimal::from(b.amount_minor);
                let rounded =
                    ratio.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
                let val = rounded.trunc().mantissa() / 10i128.pow(rounded.trunc().scale());
                Some(val as i64)
            } else {
                None
            };
            overall_missing.extend(missing.iter().cloned());
            total_budget += b.amount_minor;
            if complete {
                total_spent += spent;
            } else {
                total_complete = false;
            }
            items.push(BudgetStatusItem {
                id: b.id,
                category_account_id: b.category_account_id,
                category_name: cat_name,
                category_path: cat_path,
                amount_minor: b.amount_minor,
                spent_minor: if complete { Some(spent) } else { None },
                remaining_minor: remaining,
                usage_bps,
                over_budget: remaining.map(|r| r < 0),
                complete,
                missing_fx: missing
                    .into_iter()
                    .map(|(currency, date)| MissingFx { currency, date })
                    .collect(),
            });
        }

        items.sort_by(|a, b| {
            a.category_path
                .to_lowercase()
                .cmp(&b.category_path.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(BudgetPeriodStatus {
            period: normalized_period,
            start_date: start,
            end_date: end,
            base_currency,
            targets,
            budgets: items,
            total_budget_minor: total_budget,
            total_spent_minor: if total_complete {
                Some(total_spent)
            } else {
                None
            },
            total_remaining_minor: if total_complete {
                Some(total_budget - total_spent)
            } else {
                None
            },
            complete: total_complete,
            missing_fx: overall_missing
                .into_iter()
                .map(|(currency, date)| MissingFx { currency, date })
                .collect(),
        })
    }

    fn budget_targets(
        db: &Database,
        book_id: i64,
        budgets: &[Budget],
        children: &HashMap<i64, Vec<i64>>,
        cat_paths: &HashMap<i64, String>,
    ) -> Result<Vec<BudgetTarget>> {
        let existing: HashSet<i64> = budgets.iter().map(|b| b.category_account_id).collect();
        let mut existing_subtrees: HashMap<i64, HashSet<i64>> = HashMap::new();
        for &root_id in &existing {
            existing_subtrees.insert(root_id, Self::subtree_ids(root_id, children)?);
        }
        let mut targets = Vec::new();
        for acc in AccountService::list_accounts(db, book_id, false)? {
            if acc.account_type != AccountType::Expense {
                continue;
            }
            let cand_sub = Self::subtree_ids(acc.id, children)?;
            let eligible = existing.contains(&acc.id)
                || existing_subtrees
                    .iter()
                    .all(|(rid, rsub)| !cand_sub.contains(rid) && !rsub.contains(&acc.id));
            if !eligible {
                continue;
            }
            targets.push(BudgetTarget {
                category_account_id: acc.id,
                category_name: acc.name.clone(),
                category_path: cat_paths.get(&acc.id).cloned().unwrap_or(acc.name),
                placeholder: acc.placeholder,
                has_budget: existing.contains(&acc.id),
            });
        }
        targets.sort_by(|a, b| {
            a.category_path
                .to_lowercase()
                .cmp(&b.category_path.to_lowercase())
                .then_with(|| a.category_account_id.cmp(&b.category_account_id))
        });
        Ok(targets)
    }

    fn expense_children(db: &Database, book_id: i64) -> Result<HashMap<i64, Vec<i64>>> {
        let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
        for acc in AccountService::list_accounts(db, book_id, true)? {
            if acc.account_type != AccountType::Expense {
                continue;
            }
            if let Some(pid) = acc.parent_id {
                children.entry(pid).or_default().push(acc.id);
            }
        }
        Ok(children)
    }

    fn assert_scopes_non_overlapping(
        budgets: &[Budget],
        children: &HashMap<i64, Vec<i64>>,
    ) -> Result<()> {
        let mut subtrees: Vec<(i64, HashSet<i64>)> = Vec::with_capacity(budgets.len());
        for b in budgets {
            subtrees.push((
                b.category_account_id,
                Self::subtree_ids(b.category_account_id, children)?,
            ));
        }
        for i in 0..subtrees.len() {
            for j in (i + 1)..subtrees.len() {
                if subtrees[j].1.contains(&subtrees[i].0) || subtrees[i].1.contains(&subtrees[j].0)
                {
                    return Err(FinanceError::Budget(
                        "existing budgets overlap under the current category hierarchy".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn subtree_ids(root_id: i64, children: &HashMap<i64, Vec<i64>>) -> Result<HashSet<i64>> {
        let mut result = HashSet::new();
        let mut stack = vec![root_id];
        while let Some(cur) = stack.pop() {
            if !result.insert(cur) {
                return Err(FinanceError::Budget(
                    "category hierarchy contains a cycle".to_string(),
                ));
            }
            if let Some(kids) = children.get(&cur) {
                stack.extend(kids.iter().copied());
            }
        }
        Ok(result)
    }

    fn normalize_period(value: &str) -> Result<String> {
        let raw = value.trim();
        if raw.len() != 7 || raw.as_bytes()[4] != b'-' {
            return Err(FinanceError::Budget("period must use YYYY-MM".to_string()));
        }
        let year: i32 = raw[..4]
            .parse()
            .map_err(|_| FinanceError::Budget("period must use YYYY-MM".to_string()))?;
        let month: u32 = raw[5..7]
            .parse()
            .map_err(|_| FinanceError::Budget("period must use YYYY-MM".to_string()))?;
        if year < 1
            || !(1..=12).contains(&month)
            || NaiveDate::from_ymd_opt(year, month, 1).is_none()
        {
            return Err(FinanceError::Budget("period must use YYYY-MM".to_string()));
        }
        Ok(format!("{year:04}-{month:02}"))
    }

    fn period_bounds(period: &str) -> Result<(String, String)> {
        let year: i32 = period[..4]
            .parse()
            .map_err(|_| FinanceError::Budget("period must use YYYY-MM".to_string()))?;
        let month: u32 = period[5..7]
            .parse()
            .map_err(|_| FinanceError::Budget("period must use YYYY-MM".to_string()))?;
        let last = days_in_month(year, month);
        Ok((
            format!("{year:04}-{month:02}-01"),
            format!("{year:04}-{month:02}-{last:02}"),
        ))
    }
}
