//! Read-only financial aggregation over the canonical ledger (`core/reporting_service.py`).
//!
//! Uses a single per-call `FxRateCache` and in-memory category path map (zero N+1 queries)
//! while preserving 100% of fail-closed FX, reversal original-date FX, reversal-pair
//! exclusion, split rounding residual allocation, and CROSS JOIN query plans.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ft_domain::{AccountType, FinanceError, Result, parse_iso_date};
use rusqlite::params;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::account::AccountService;
use crate::category::CategoryService;
use crate::database::Database;
use crate::fx::FxRateCache;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MissingFx {
    pub currency: String,
    pub date: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBalanceItem {
    pub account_id: i64,
    pub name: String,
    pub account_type: String,
    pub currency: String,
    pub balance_minor: i64,
    pub base_value_minor: Option<i64>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverviewReport {
    pub base_currency: String,
    pub start_date: String,
    pub end_date: String,
    pub as_of_date: String,
    pub net_worth_minor: Option<i64>,
    pub assets_minor: Option<i64>,
    pub liabilities_minor: Option<i64>,
    pub net_worth_complete: bool,
    pub accounts: Vec<AccountBalanceItem>,
    pub income_minor: Option<i64>,
    pub expense_minor: Option<i64>,
    pub saving_minor: Option<i64>,
    pub saving_rate_bps: Option<i64>,
    pub flow_complete: bool,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryReportItem {
    pub account_id: i64,
    pub name: String,
    pub path: String,
    pub amount_minor: Option<i64>,
    pub transaction_count: usize,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerchantReportItem {
    pub payee_id: Option<i64>,
    pub name: String,
    pub amount_minor: Option<i64>,
    pub transaction_count: usize,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashFlowBucket {
    pub period: String,
    pub income_minor: Option<i64>,
    pub expense_minor: Option<i64>,
    pub net_minor: Option<i64>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardReport {
    pub base_currency: String,
    pub start_date: String,
    pub end_date: String,
    pub as_of_date: String,
    pub overview: OverviewReport,
    pub categories: Vec<CategoryReportItem>,
    pub merchants: Vec<MerchantReportItem>,
    pub cash_flow: Vec<CashFlowBucket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHistoryPoint {
    pub date: String,
    pub balance_minor: i64,
    pub base_value_minor: Option<i64>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHistoryReport {
    pub account_id: i64,
    pub name: String,
    pub account_type: String,
    pub currency: String,
    pub base_currency: String,
    pub start_date: String,
    pub end_date: String,
    pub opening_balance_minor: i64,
    pub ending_balance_minor: i64,
    pub ending_base_value_minor: Option<i64>,
    pub points: Vec<AccountHistoryPoint>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

struct FlowRow {
    transaction_id: i64,
    account_id: i64,
    value_minor: i64,
    account_name: String,
    account_type: String,
    transaction_date: String,
    currency_code: String,
    payee_id: Option<i64>,
    payee_name: Option<String>,
    rate_date: String,
    counted: bool,
}

struct TxFlowTotal {
    transaction_id: i64,
    account_type: String,
    transaction_date: String,
    counted: bool,
    payee_id: Option<i64>,
    payee_name: Option<String>,
    converted: Option<i64>,
    missing: BTreeSet<(String, String)>,
}

struct BalanceOverview {
    assets_minor: Option<i64>,
    liabilities_minor: Option<i64>,
    net_worth_minor: Option<i64>,
    complete: bool,
    accounts: Vec<AccountBalanceItem>,
    missing: BTreeSet<(String, String)>,
}

pub struct ReportingService;

impl ReportingService {
    pub fn dashboard(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        as_of_date: &str,
    ) -> Result<DashboardReport> {
        let (start, end) = Self::period(start_date, end_date)?;
        let as_of = Self::validate_date(as_of_date, "as_of_date")?;
        let fx_cache = FxRateCache::load(db, book_id)?;
        let cat_paths = CategoryService::build_category_paths(db, book_id)?;

        // Single query for all INCOME+EXPENSE flow rows in the window — shared across
        // overview, categories, merchants, and cash_flow!
        let all_flows = Self::load_flow_rows(db, book_id, &start, &end, None)?;
        let tx_totals = Self::transaction_flow_totals(&fx_cache, &all_flows)?;

        let balances = Self::balance_overview(db, &fx_cache, book_id, &as_of)?;
        let overview = Self::build_overview(
            &fx_cache.base_currency.code,
            &start,
            &end,
            &as_of,
            balances,
            &tx_totals,
        );
        let expense_rows: Vec<&FlowRow> = all_flows
            .iter()
            .filter(|r| r.account_type == "EXPENSE")
            .collect();
        let categories =
            Self::build_category_report(&fx_cache, &cat_paths, &expense_rows, "EXPENSE", Some(8))?;
        let expense_tx_totals: Vec<&TxFlowTotal> = tx_totals
            .iter()
            .filter(|t| t.account_type == "EXPENSE")
            .collect();
        let merchants = Self::build_merchant_report(&expense_tx_totals, Some(8));
        let cash_flow = Self::build_cash_flow(&tx_totals, "MONTH");

        Ok(DashboardReport {
            base_currency: fx_cache.base_currency.code,
            start_date: start,
            end_date: end,
            as_of_date: as_of,
            overview,
            categories,
            merchants,
            cash_flow,
        })
    }

    pub fn overview(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        as_of_date: &str,
    ) -> Result<OverviewReport> {
        let (start, end) = Self::period(start_date, end_date)?;
        let as_of = Self::validate_date(as_of_date, "as_of_date")?;
        let fx_cache = FxRateCache::load(db, book_id)?;
        let balances = Self::balance_overview(db, &fx_cache, book_id, &as_of)?;
        let rows = Self::load_flow_rows(db, book_id, &start, &end, None)?;
        let tx_totals = Self::transaction_flow_totals(&fx_cache, &rows)?;
        Ok(Self::build_overview(
            &fx_cache.base_currency.code,
            &start,
            &end,
            &as_of,
            balances,
            &tx_totals,
        ))
    }

    pub fn category_report(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        category_type: &str,
        limit: Option<usize>,
    ) -> Result<Vec<CategoryReportItem>> {
        let (start, end) = Self::period(start_date, end_date)?;
        let ctype = category_type.trim().to_ascii_uppercase();
        if ctype != "EXPENSE" && ctype != "INCOME" {
            return Err(FinanceError::Reporting(
                "category_type must be EXPENSE or INCOME".to_string(),
            ));
        }
        Self::validate_limit(limit)?;
        let fx_cache = FxRateCache::load(db, book_id)?;
        let cat_paths = CategoryService::build_category_paths(db, book_id)?;
        let rows = Self::load_flow_rows(db, book_id, &start, &end, Some(&ctype))?;
        let row_refs: Vec<&FlowRow> = rows.iter().collect();
        Self::build_category_report(&fx_cache, &cat_paths, &row_refs, &ctype, limit)
    }

    pub fn merchant_report(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        limit: Option<usize>,
    ) -> Result<Vec<MerchantReportItem>> {
        let (start, end) = Self::period(start_date, end_date)?;
        Self::validate_limit(limit)?;
        let fx_cache = FxRateCache::load(db, book_id)?;
        let rows = Self::load_flow_rows(db, book_id, &start, &end, Some("EXPENSE"))?;
        let tx_totals = Self::transaction_flow_totals(&fx_cache, &rows)?;
        let refs: Vec<&TxFlowTotal> = tx_totals.iter().collect();
        Ok(Self::build_merchant_report(&refs, limit))
    }

    pub fn cash_flow(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        granularity: &str,
    ) -> Result<Vec<CashFlowBucket>> {
        let (start, end) = Self::period(start_date, end_date)?;
        let gran = granularity.trim().to_ascii_uppercase();
        if gran != "DAY" && gran != "MONTH" && gran != "YEAR" {
            return Err(FinanceError::Reporting(
                "granularity must be DAY, MONTH or YEAR".to_string(),
            ));
        }
        let fx_cache = FxRateCache::load(db, book_id)?;
        let rows = Self::load_flow_rows(db, book_id, &start, &end, None)?;
        let tx_totals = Self::transaction_flow_totals(&fx_cache, &rows)?;
        Ok(Self::build_cash_flow(&tx_totals, &gran))
    }

    pub fn account_history(
        db: &Database,
        book_id: i64,
        account_id: i64,
        start_date: &str,
        end_date: &str,
    ) -> Result<AccountHistoryReport> {
        let (start, end) = Self::period(start_date, end_date)?;
        let account = AccountService::get_account(db, book_id, account_id)?;
        let Some(ccy) = account.currency_code.as_deref() else {
            return Err(FinanceError::Reporting(
                "account history requires an ASSET or LIABILITY account".to_string(),
            ));
        };
        if !account.account_type.is_balance() {
            return Err(FinanceError::Reporting(
                "account history requires an ASSET or LIABILITY account".to_string(),
            ));
        }
        let fx_cache = FxRateCache::load(db, book_id)?;
        let conn = db.connection()?;
        let opening: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(e.quantity_minor), 0)
                 FROM entries e
                 CROSS JOIN transactions t
                     ON t.id = e.transaction_id AND t.book_id = e.book_id
                 WHERE e.book_id = ?1 AND e.account_id = ?2 AND t.transaction_date < ?3",
                params![book_id, account_id, start],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        let mut stmt = conn
            .prepare(
                "SELECT t.transaction_date, SUM(e.quantity_minor) AS quantity_delta
                 FROM entries e
                 CROSS JOIN transactions t
                     ON t.id = e.transaction_id AND t.book_id = e.book_id
                 WHERE e.book_id = ?1 AND e.account_id = ?2
                   AND t.transaction_date BETWEEN ?3 AND ?4
                 GROUP BY t.transaction_date
                 ORDER BY t.transaction_date",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let deltas: Vec<(String, i64)> = stmt
            .query_map(params![book_id, account_id, start, end], |r| {
                Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0)))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        let mut balance = opening;
        let mut points = Vec::new();
        let mut overall_missing: BTreeSet<(String, String)> = BTreeSet::new();

        for (point_date, delta) in deltas {
            balance += delta;
            let mut point_missing = BTreeSet::new();
            let base_val =
                Self::convert_cached(&fx_cache, balance, ccy, &point_date, &mut point_missing)?;
            overall_missing.extend(point_missing.iter().cloned());
            points.push(AccountHistoryPoint {
                date: point_date,
                balance_minor: balance,
                base_value_minor: base_val,
                complete: base_val.is_some(),
                missing_fx: Self::missing_payload(&point_missing),
            });
        }

        let mut ending_missing = BTreeSet::new();
        let ending_base = Self::convert_cached(&fx_cache, balance, ccy, &end, &mut ending_missing)?;
        overall_missing.extend(ending_missing.iter().cloned());
        if points.is_empty() {
            points.push(AccountHistoryPoint {
                date: end.clone(),
                balance_minor: balance,
                base_value_minor: ending_base,
                complete: ending_base.is_some(),
                missing_fx: Self::missing_payload(&ending_missing),
            });
        }

        Ok(AccountHistoryReport {
            account_id: account.id,
            name: account.name,
            account_type: account.account_type.as_str().to_string(),
            currency: ccy.to_string(),
            base_currency: fx_cache.base_currency.code,
            start_date: start,
            end_date: end,
            opening_balance_minor: opening,
            ending_balance_minor: balance,
            ending_base_value_minor: ending_base,
            points,
            complete: overall_missing.is_empty(),
            missing_fx: Self::missing_payload(&overall_missing),
        })
    }

    fn balance_overview(
        db: &Database,
        fx_cache: &FxRateCache,
        book_id: i64,
        as_of_date: &str,
    ) -> Result<BalanceOverview> {
        let conn = db.connection()?;
        // O(log N) covering-index check: when no transaction in the book is newer than
        // `as_of_date` (the common "as of today" dashboard view), we can sum `entries`
        // directly without joining every entry row against `transactions`.
        let max_tx_date: Option<String> = conn
            .query_row(
                "SELECT MAX(transaction_date) FROM transactions WHERE book_id = ?1",
                [book_id],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let all_up_to_date = max_tx_date
            .as_deref()
            .is_none_or(|max_d| max_d <= as_of_date);

        let raw_rows: Vec<(i64, String, String, String, i64)> = if all_up_to_date {
            let mut stmt = conn
                .prepare(
                    "SELECT a.id, a.name, a.type, a.currency_code,
                            COALESCE((
                                SELECT SUM(e.quantity_minor)
                                FROM entries e
                                WHERE e.book_id = a.book_id AND e.account_id = a.id
                            ), 0) AS quantity_balance
                     FROM accounts a
                     WHERE a.book_id = ?1 AND a.type IN ('ASSET', 'LIABILITY')
                     ORDER BY a.type, a.name COLLATE NOCASE, a.id",
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let mapped = stmt
                .query_map([book_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            mapped
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT a.id, a.name, a.type, a.currency_code,
                            COALESCE((
                                SELECT SUM(e.quantity_minor)
                                FROM entries e
                                CROSS JOIN transactions t
                                  ON t.id = e.transaction_id AND t.book_id = e.book_id
                                WHERE e.book_id = a.book_id AND e.account_id = a.id
                                  AND t.transaction_date <= ?1
                            ), 0) AS quantity_balance
                     FROM accounts a
                     WHERE a.book_id = ?2 AND a.type IN ('ASSET', 'LIABILITY')
                     ORDER BY a.type, a.name COLLATE NOCASE, a.id",
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let mapped = stmt
                .query_map(params![as_of_date, book_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            mapped
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
        };

        let mut missing = BTreeSet::new();
        let mut items = Vec::with_capacity(raw_rows.len());
        let mut assets: i64 = 0;
        let mut liabilities: i64 = 0;
        let mut complete = true;

        for (id, name, acc_type, currency, quantity) in raw_rows {
            let mut item_missing = BTreeSet::new();
            let base_value =
                Self::convert_cached(fx_cache, quantity, &currency, as_of_date, &mut item_missing)?;
            missing.extend(item_missing.iter().cloned());
            match base_value {
                None => complete = false,
                Some(v) => {
                    if acc_type == AccountType::Asset.as_str() {
                        assets += v;
                    } else {
                        liabilities += v;
                    }
                }
            }
            items.push(AccountBalanceItem {
                account_id: id,
                name,
                account_type: acc_type,
                currency,
                balance_minor: quantity,
                base_value_minor: base_value,
                complete: base_value.is_some(),
                missing_fx: Self::missing_payload(&item_missing),
            });
        }

        Ok(BalanceOverview {
            assets_minor: if complete { Some(assets) } else { None },
            liabilities_minor: if complete { Some(liabilities) } else { None },
            net_worth_minor: if complete {
                Some(assets + liabilities)
            } else {
                None
            },
            complete,
            accounts: items,
            missing,
        })
    }

    fn build_overview(
        base_currency: &str,
        start_date: &str,
        end_date: &str,
        as_of_date: &str,
        balances: BalanceOverview,
        tx_totals: &[TxFlowTotal],
    ) -> OverviewReport {
        let BalanceOverview {
            assets_minor,
            liabilities_minor,
            net_worth_minor,
            complete: nw_complete,
            accounts,
            mut missing,
        } = balances;
        let mut income: i64 = 0;
        let mut expense: i64 = 0;
        let mut income_complete = true;
        let mut expense_complete = true;

        for flow in tx_totals {
            missing.extend(flow.missing.iter().cloned());
            match flow.converted {
                None => {
                    if flow.account_type == "INCOME" {
                        income_complete = false;
                    } else {
                        expense_complete = false;
                    }
                }
                Some(c) => {
                    if flow.account_type == "INCOME" {
                        income -= c;
                    } else {
                        expense += c;
                    }
                }
            }
        }

        let income_opt = if income_complete { Some(income) } else { None };
        let expense_opt = if expense_complete {
            Some(expense)
        } else {
            None
        };
        let (saving_opt, saving_rate_bps) = match (income_opt, expense_opt) {
            (Some(inc), Some(exp)) => {
                let saving = inc - exp;
                let bps = if inc > 0 {
                    let ratio = Decimal::from(saving) * Decimal::from(10_000) / Decimal::from(inc);
                    let rounded =
                        ratio.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
                    let val = rounded.trunc().mantissa() / 10i128.pow(rounded.trunc().scale());
                    Some(val as i64)
                } else {
                    None
                };
                (Some(saving), bps)
            }
            _ => (None, None),
        };
        let flow_complete = income_complete && expense_complete;

        OverviewReport {
            base_currency: base_currency.to_string(),
            start_date: start_date.to_string(),
            end_date: end_date.to_string(),
            as_of_date: as_of_date.to_string(),
            net_worth_minor,
            assets_minor,
            liabilities_minor,
            net_worth_complete: nw_complete,
            accounts,
            income_minor: income_opt,
            expense_minor: expense_opt,
            saving_minor: saving_opt,
            saving_rate_bps,
            flow_complete,
            complete: nw_complete && flow_complete,
            missing_fx: Self::missing_payload(&missing),
        }
    }

    fn load_flow_rows(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        account_type: Option<&str>,
    ) -> Result<Vec<FlowRow>> {
        let conn = db.connection()?;
        let (sql, has_type) = if account_type.is_some() {
            (
                "SELECT e.transaction_id, e.account_id, e.value_minor,
                        a.name AS account_name, a.type AS account_type,
                        t.transaction_date, t.currency_code, t.payee_id,
                        p.name AS payee_name,
                        COALESCE(o.transaction_date, t.transaction_date) AS rate_date,
                        NOT (
                            (t.kind = 'REVERSAL' AND EXISTS (
                                SELECT 1 FROM transactions o2
                                WHERE o2.book_id = t.book_id AND o2.id = t.reverses_transaction_id
                                  AND o2.transaction_date BETWEEN ?1 AND ?2
                            ))
                            OR EXISTS (
                                SELECT 1 FROM transactions r
                                WHERE r.book_id = t.book_id AND r.reverses_transaction_id = t.id
                                  AND r.transaction_date BETWEEN ?3 AND ?4
                            )
                        ) AS counted
                 FROM entries e
                 JOIN accounts a ON a.id = e.account_id AND a.book_id = e.book_id
                 JOIN transactions t ON t.id = e.transaction_id AND t.book_id = e.book_id
                 LEFT JOIN payees p ON p.id = t.payee_id AND p.book_id = t.book_id
                 LEFT JOIN transactions o
                   ON o.book_id = t.book_id AND o.id = t.reverses_transaction_id
                 WHERE e.book_id = ?5 AND t.transaction_date BETWEEN ?6 AND ?7
                   AND a.type = ?8
                 ORDER BY t.transaction_date, t.id, e.id",
                true,
            )
        } else {
            (
                "SELECT e.transaction_id, e.account_id, e.value_minor,
                        a.name AS account_name, a.type AS account_type,
                        t.transaction_date, t.currency_code, t.payee_id,
                        p.name AS payee_name,
                        COALESCE(o.transaction_date, t.transaction_date) AS rate_date,
                        NOT (
                            (t.kind = 'REVERSAL' AND EXISTS (
                                SELECT 1 FROM transactions o2
                                WHERE o2.book_id = t.book_id AND o2.id = t.reverses_transaction_id
                                  AND o2.transaction_date BETWEEN ?1 AND ?2
                            ))
                            OR EXISTS (
                                SELECT 1 FROM transactions r
                                WHERE r.book_id = t.book_id AND r.reverses_transaction_id = t.id
                                  AND r.transaction_date BETWEEN ?3 AND ?4
                            )
                        ) AS counted
                 FROM entries e
                 JOIN accounts a ON a.id = e.account_id AND a.book_id = e.book_id
                 JOIN transactions t ON t.id = e.transaction_id AND t.book_id = e.book_id
                 LEFT JOIN payees p ON p.id = t.payee_id AND p.book_id = t.book_id
                 LEFT JOIN transactions o
                   ON o.book_id = t.book_id AND o.id = t.reverses_transaction_id
                 WHERE e.book_id = ?5 AND t.transaction_date BETWEEN ?6 AND ?7
                   AND a.type IN ('INCOME', 'EXPENSE')
                 ORDER BY t.transaction_date, t.id, e.id",
                false,
            )
        };

        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<FlowRow> {
            Ok(FlowRow {
                transaction_id: r.get(0)?,
                account_id: r.get(1)?,
                value_minor: r.get(2)?,
                account_name: r.get(3)?,
                account_type: r.get(4)?,
                transaction_date: r.get(5)?,
                currency_code: r.get(6)?,
                payee_id: r.get(7)?,
                payee_name: r.get(8)?,
                rate_date: r.get(9)?,
                counted: r.get::<_, i64>(10)? != 0,
            })
        };

        let mut out = Vec::new();
        if has_type {
            let rows = stmt
                .query_map(
                    params![
                        start_date,
                        end_date,
                        start_date,
                        end_date,
                        book_id,
                        start_date,
                        end_date,
                        account_type.unwrap_or("EXPENSE")
                    ],
                    map_row,
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
            }
        } else {
            let rows = stmt
                .query_map(
                    params![
                        start_date, end_date, start_date, end_date, book_id, start_date, end_date
                    ],
                    map_row,
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
            }
        }
        Ok(out)
    }

    fn transaction_flow_totals(
        fx_cache: &FxRateCache,
        rows: &[FlowRow],
    ) -> Result<Vec<TxFlowTotal>> {
        struct Group<'a> {
            transaction_id: i64,
            account_type: &'a str,
            transaction_date: &'a str,
            rate_date: &'a str,
            currency: &'a str,
            counted: bool,
            payee_id: Option<i64>,
            payee_name: Option<&'a str>,
            raw: i64,
        }
        let mut order: Vec<(i64, &str)> = Vec::new();
        let mut map: HashMap<(i64, &str), Group<'_>> = HashMap::new();
        for r in rows {
            let key = (r.transaction_id, r.account_type.as_str());
            if let Some(g) = map.get_mut(&key) {
                g.raw += r.value_minor;
            } else {
                order.push(key);
                map.insert(
                    key,
                    Group {
                        transaction_id: r.transaction_id,
                        account_type: r.account_type.as_str(),
                        transaction_date: r.transaction_date.as_str(),
                        rate_date: r.rate_date.as_str(),
                        currency: r.currency_code.as_str(),
                        counted: r.counted,
                        payee_id: r.payee_id,
                        payee_name: r.payee_name.as_deref(),
                        raw: r.value_minor,
                    },
                );
            }
        }

        let mut out = Vec::with_capacity(order.len());
        for key in order {
            let g = &map[&key];
            let mut missing = BTreeSet::new();
            let converted =
                Self::convert_cached(fx_cache, g.raw, g.currency, g.rate_date, &mut missing)?;
            out.push(TxFlowTotal {
                transaction_id: g.transaction_id,
                account_type: g.account_type.to_string(),
                transaction_date: g.transaction_date.to_string(),
                counted: g.counted,
                payee_id: g.payee_id,
                payee_name: g.payee_name.map(ToString::to_string),
                converted,
                missing,
            });
        }
        Ok(out)
    }

    fn build_category_report(
        fx_cache: &FxRateCache,
        cat_paths: &HashMap<i64, String>,
        rows: &[&FlowRow],
        category_type: &str,
        limit: Option<usize>,
    ) -> Result<Vec<CategoryReportItem>> {
        // Group rows by (transaction_id, account_type) preserving insertion order for split allocation.
        let mut group_order: Vec<(i64, &str)> = Vec::new();
        let mut groups: HashMap<(i64, &str), Vec<&FlowRow>> = HashMap::new();
        for &r in rows {
            let key = (r.transaction_id, r.account_type.as_str());
            if let Some(vec) = groups.get_mut(&key) {
                vec.push(r);
            } else {
                group_order.push(key);
                groups.insert(key, vec![r]);
            }
        }

        struct Acc {
            account_id: i64,
            name: String,
            path: String,
            amount: i64,
            complete: bool,
            missing: BTreeSet<(String, String)>,
            transactions: HashSet<i64>,
        }
        let mut grouped: HashMap<i64, Acc> = HashMap::new();

        for key in group_order {
            let group_rows = &groups[&key];
            let mut group_missing = BTreeSet::new();
            let raw_total: i64 = group_rows.iter().map(|r| r.value_minor).sum();
            let ccy = group_rows[0].currency_code.as_str();
            let rate_date = group_rows[0].rate_date.as_str();
            let total_converted =
                Self::convert_cached(fx_cache, raw_total, ccy, rate_date, &mut group_missing)?;

            let mut rounded_values: Vec<Option<i64>> = Vec::with_capacity(group_rows.len());
            let mut row_missing_sets: Vec<BTreeSet<(String, String)>> =
                Vec::with_capacity(group_rows.len());

            for r in group_rows {
                let mut rm = BTreeSet::new();
                let conv = Self::convert_cached(fx_cache, r.value_minor, ccy, rate_date, &mut rm)?;
                group_missing.extend(rm.iter().cloned());
                rounded_values.push(conv);
                row_missing_sets.push(rm);
            }

            if let Some(tot) = total_converted
                && rounded_values.iter().all(Option::is_some)
            {
                let mut concrete: Vec<i64> =
                    rounded_values.iter().map(|v| v.unwrap_or(0)).collect();
                let sum_concrete: i64 = concrete.iter().sum();
                let residual = tot - sum_concrete;
                if residual != 0 {
                    // Python's max() picks the FIRST index attaining the maximum abs(value_minor).
                    let mut target = 0usize;
                    let mut best = group_rows[0].value_minor.unsigned_abs();
                    for (idx, r) in group_rows.iter().enumerate().skip(1) {
                        let mag = r.value_minor.unsigned_abs();
                        if mag > best {
                            best = mag;
                            target = idx;
                        }
                    }
                    concrete[target] += residual;
                }
                for (slot, val) in rounded_values.iter_mut().zip(concrete) {
                    *slot = Some(val);
                }
            }

            for ((r, converted), mut rm) in
                group_rows.iter().zip(rounded_values).zip(row_missing_sets)
            {
                rm.extend(group_missing.iter().cloned());
                let acc = grouped.entry(r.account_id).or_insert_with(|| Acc {
                    account_id: r.account_id,
                    name: r.account_name.clone(),
                    path: cat_paths
                        .get(&r.account_id)
                        .cloned()
                        .unwrap_or_else(|| r.account_name.clone()),
                    amount: 0,
                    complete: true,
                    missing: BTreeSet::new(),
                    transactions: HashSet::new(),
                });
                acc.missing.extend(rm);
                match converted {
                    None => acc.complete = false,
                    Some(c) => {
                        let economic = if category_type == "EXPENSE" { c } else { -c };
                        acc.amount += economic;
                    }
                }
                if r.counted {
                    acc.transactions.insert(r.transaction_id);
                }
            }
        }

        let mut result: Vec<CategoryReportItem> = grouped
            .into_values()
            .filter(|a| !a.transactions.is_empty() || a.amount != 0 || !a.complete)
            .map(|a| CategoryReportItem {
                account_id: a.account_id,
                name: a.name,
                path: a.path,
                amount_minor: if a.complete { Some(a.amount) } else { None },
                transaction_count: a.transactions.len(),
                complete: a.complete,
                missing_fx: Self::missing_payload(&a.missing),
            })
            .collect();

        result.sort_by(|a, b| {
            a.amount_minor
                .is_none()
                .cmp(&b.amount_minor.is_none())
                .then_with(|| {
                    b.amount_minor
                        .unwrap_or(0)
                        .cmp(&a.amount_minor.unwrap_or(0))
                })
                .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
        });
        if let Some(lim) = limit {
            result.truncate(lim);
        }
        Ok(result)
    }

    fn build_merchant_report(
        flows: &[&TxFlowTotal],
        limit: Option<usize>,
    ) -> Vec<MerchantReportItem> {
        struct Acc {
            payee_id: Option<i64>,
            name: String,
            amount: i64,
            complete: bool,
            missing: BTreeSet<(String, String)>,
            transactions: HashSet<i64>,
        }
        let mut grouped: HashMap<Option<i64>, Acc> = HashMap::new();
        for flow in flows {
            let acc = grouped.entry(flow.payee_id).or_insert_with(|| Acc {
                payee_id: flow.payee_id,
                name: flow
                    .payee_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Senza merchant".to_string()),
                amount: 0,
                complete: true,
                missing: BTreeSet::new(),
                transactions: HashSet::new(),
            });
            acc.missing.extend(flow.missing.iter().cloned());
            match flow.converted {
                None => acc.complete = false,
                Some(c) => acc.amount += c,
            }
            if flow.counted {
                acc.transactions.insert(flow.transaction_id);
            }
        }

        let mut result: Vec<MerchantReportItem> = grouped
            .into_values()
            .filter(|a| !a.transactions.is_empty() || a.amount != 0 || !a.complete)
            .map(|a| MerchantReportItem {
                payee_id: a.payee_id,
                name: a.name,
                amount_minor: if a.complete { Some(a.amount) } else { None },
                transaction_count: a.transactions.len(),
                complete: a.complete,
                missing_fx: Self::missing_payload(&a.missing),
            })
            .collect();

        result.sort_by(|a, b| {
            a.amount_minor
                .is_none()
                .cmp(&b.amount_minor.is_none())
                .then_with(|| {
                    b.amount_minor
                        .unwrap_or(0)
                        .cmp(&a.amount_minor.unwrap_or(0))
                })
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        if let Some(lim) = limit {
            result.truncate(lim);
        }
        result
    }

    fn build_cash_flow(flows: &[TxFlowTotal], granularity: &str) -> Vec<CashFlowBucket> {
        struct BucketAcc {
            income: i64,
            expense: i64,
            income_complete: bool,
            expense_complete: bool,
            missing: BTreeSet<(String, String)>,
        }
        let mut buckets: BTreeMap<String, BucketAcc> = BTreeMap::new();
        for flow in flows {
            let label = match granularity {
                "DAY" => flow.transaction_date.clone(),
                "MONTH" => flow.transaction_date[..7].to_string(),
                _ => flow.transaction_date[..4].to_string(),
            };
            let b = buckets.entry(label).or_insert_with(|| BucketAcc {
                income: 0,
                expense: 0,
                income_complete: true,
                expense_complete: true,
                missing: BTreeSet::new(),
            });
            b.missing.extend(flow.missing.iter().cloned());
            match flow.converted {
                None => {
                    if flow.account_type == "INCOME" {
                        b.income_complete = false;
                    } else {
                        b.expense_complete = false;
                    }
                }
                Some(c) => {
                    if flow.account_type == "INCOME" {
                        b.income -= c;
                    } else {
                        b.expense += c;
                    }
                }
            }
        }
        buckets
            .into_iter()
            .map(|(period, b)| {
                let income_minor = if b.income_complete {
                    Some(b.income)
                } else {
                    None
                };
                let expense_minor = if b.expense_complete {
                    Some(b.expense)
                } else {
                    None
                };
                let net_minor = match (income_minor, expense_minor) {
                    (Some(i), Some(e)) => Some(i - e),
                    _ => None,
                };
                CashFlowBucket {
                    period,
                    income_minor,
                    expense_minor,
                    net_minor,
                    complete: b.income_complete && b.expense_complete,
                    missing_fx: Self::missing_payload(&b.missing),
                }
            })
            .collect()
    }

    fn convert_cached(
        fx_cache: &FxRateCache,
        amount_minor: i64,
        currency_code: &str,
        rate_date: &str,
        missing: &mut BTreeSet<(String, String)>,
    ) -> Result<Option<i64>> {
        if amount_minor == 0 {
            return Ok(Some(0));
        }
        match fx_cache.convert_minor(amount_minor, currency_code, rate_date) {
            Ok(v) => Ok(Some(v)),
            Err(FinanceError::FxRateMissing {
                currency_code: c,
                rate_date: d,
            }) => {
                missing.insert((c, d));
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    fn validate_date(raw: &str, name: &str) -> Result<String> {
        let d = parse_iso_date(raw)
            .map_err(|_| FinanceError::Reporting(format!("{name} must be YYYY-MM-DD")))?;
        Ok(d.format("%Y-%m-%d").to_string())
    }

    fn period(start_date: &str, end_date: &str) -> Result<(String, String)> {
        let s = Self::validate_date(start_date, "start_date")?;
        let e = Self::validate_date(end_date, "end_date")?;
        if s > e {
            return Err(FinanceError::Reporting(
                "start_date must not be after end_date".to_string(),
            ));
        }
        Ok((s, e))
    }

    fn validate_limit(limit: Option<usize>) -> Result<()> {
        if let Some(lim) = limit
            && !(1..=500).contains(&lim)
        {
            return Err(FinanceError::Reporting(
                "report limit must be between 1 and 500".to_string(),
            ));
        }
        Ok(())
    }

    fn missing_payload(missing: &BTreeSet<(String, String)>) -> Vec<MissingFx> {
        missing
            .iter()
            .map(|(currency, date)| MissingFx {
                currency: currency.clone(),
                date: date.clone(),
            })
            .collect()
    }
}
