//! Presentation-ready application state snapshot (`core/app_state_service.py`).

use std::collections::HashMap;

use ft_domain::{AccountType, FinanceError, PostingKind, PostingPolicy, Result};
use rusqlite::params_from_iter;
use serde::{Deserialize, Serialize};

use crate::account::{Account, AccountService};
use crate::book::Book;
use crate::currency::{CurrencyRecord, CurrencyRegistry};
use crate::database::Database;
use crate::ledger::LedgerService;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub account_type: AccountType,
    pub currency: Option<String>,
    pub placeholder: bool,
    pub archived: bool,
    pub balance_minor: Option<i64>,
    pub posting_capabilities: HashMap<String, Vec<i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionView {
    pub id: i64,
    pub kind: String,
    pub transaction_date: String,
    pub transaction_time: Option<String>,
    pub currency_code: String,
    pub description: String,
    pub reverses_transaction_id: Option<i64>,
    pub payee_name: Option<String>,
    pub amount_minor: Option<i64>,
    pub source_account_names: Vec<String>,
    pub destination_account_names: Vec<String>,
    pub reversible: bool,
    pub reversal_blocker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub book: Book,
    pub accounts: Vec<AccountView>,
    pub transactions: Vec<TransactionView>,
}

struct TxFlowEntry {
    account_name: String,
    value_minor: i64,
    quantity_minor: i64,
}

pub struct AppStateService;

impl AppStateService {
    pub fn supported_currencies(db: &Database) -> Result<Vec<CurrencyRecord>> {
        CurrencyRegistry::list_active(db.connection()?)
    }

    pub fn snapshot(db: &Database, book: &Book) -> Result<AppSnapshot> {
        let accounts = AccountService::list_accounts(db, book.id, true)?;
        let conn = db.connection()?;

        // Sum entries only for ASSET/LIABILITY balance accounts (skips INCOME/EXPENSE/EQUITY rows).
        let mut bal_stmt = conn
            .prepare(
                "SELECT a.id, COALESCE((
                     SELECT SUM(e.quantity_minor)
                     FROM entries e
                     WHERE e.book_id = a.book_id AND e.account_id = a.id
                 ), 0)
                 FROM accounts a
                 WHERE a.book_id = ?1 AND a.type IN ('ASSET', 'LIABILITY')",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut balances: HashMap<i64, i64> = HashMap::new();
        let brows = bal_stmt
            .query_map([book.id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for r in brows {
            let (aid, bal) = r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            balances.insert(aid, bal);
        }
        drop(bal_stmt);

        let mut account_views = Vec::new();
        for acc in &accounts {
            if acc.account_type == AccountType::Equity {
                continue;
            }
            let caps = Self::account_capabilities(acc, &accounts);
            let bal = if acc.account_type.is_balance() {
                Some(*balances.get(&acc.id).unwrap_or(&0))
            } else {
                None
            };
            account_views.push(AccountView {
                id: acc.id,
                parent_id: acc.parent_id,
                name: acc.name.clone(),
                account_type: acc.account_type,
                currency: acc.currency_code.clone(),
                placeholder: acc.placeholder,
                archived: acc.archived,
                balance_minor: bal,
                posting_capabilities: caps,
            });
        }

        // Use `idx_transactions_book_date` to find the 100th-newest date cutoff first so
        // SQLite never scans and temp-sorts the entire book history to fetch the latest 100 rows.
        let mut tx_stmt = conn
            .prepare(
                "WITH cutoff AS (
                     SELECT transaction_date AS d
                     FROM transactions
                     WHERE book_id = ?1
                     ORDER BY transaction_date DESC
                     LIMIT 1 OFFSET 99
                 )
                 SELECT t.id, t.kind, t.transaction_date, t.transaction_time, t.currency_code,
                        t.description, t.reverses_transaction_id, p.name AS payee_name
                 FROM transactions t
                 LEFT JOIN payees p ON p.id = t.payee_id
                 WHERE t.book_id = ?1
                   AND t.transaction_date >= COALESCE((SELECT d FROM cutoff), '')
                 ORDER BY t.transaction_date DESC, COALESCE(t.transaction_time, '') DESC, t.id DESC
                 LIMIT 100",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        struct TxHeaderRow {
            id: i64,
            kind: String,
            transaction_date: String,
            transaction_time: Option<String>,
            currency_code: String,
            description: String,
            reverses_transaction_id: Option<i64>,
            payee_name: Option<String>,
        }
        let tx_rows: Vec<TxHeaderRow> = tx_stmt
            .query_map([book.id], |r| {
                Ok(TxHeaderRow {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    transaction_date: r.get(2)?,
                    transaction_time: r.get(3)?,
                    currency_code: r.get(4)?,
                    description: r.get(5)?,
                    reverses_transaction_id: r.get(6)?,
                    payee_name: r.get(7)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        drop(tx_stmt);

        let tx_ids: Vec<i64> = tx_rows.iter().map(|r| r.id).collect();
        let flows_map = Self::transaction_flows(conn, book.id, &tx_ids)?;
        let blockers = LedgerService::reversal_blockers_on(conn, book.id, &tx_ids, true)?;

        let mut transactions = Vec::with_capacity(tx_rows.len());
        for row in tx_rows {
            let TxHeaderRow {
                id,
                kind,
                transaction_date: tx_date,
                transaction_time: tx_time,
                currency_code: ccy,
                description: desc,
                reverses_transaction_id: rev_id,
                payee_name,
            } = row;
            let empty = Vec::new();
            let flows = flows_map.get(&id).unwrap_or(&empty);
            let source_names: Vec<String> = flows
                .iter()
                .filter(|f| f.quantity_minor < 0)
                .map(|f| f.account_name.clone())
                .collect();
            let dest_names: Vec<String> = flows
                .iter()
                .filter(|f| f.quantity_minor > 0)
                .map(|f| f.account_name.clone())
                .collect();
            let outgoing: i64 = flows
                .iter()
                .filter(|f| f.quantity_minor < 0 && f.value_minor < 0)
                .map(|f| -f.value_minor)
                .sum();
            let incoming: i64 = flows
                .iter()
                .filter(|f| f.quantity_minor > 0 && f.value_minor > 0)
                .map(|f| f.value_minor)
                .sum();
            let amount_minor = if flows.is_empty() {
                None
            } else {
                Some(outgoing.max(incoming))
            };
            let blocker = blockers.get(&id).map(|s| (*s).to_string());
            transactions.push(TransactionView {
                id,
                kind,
                transaction_date: tx_date,
                transaction_time: tx_time,
                currency_code: ccy,
                description: desc,
                reverses_transaction_id: rev_id,
                payee_name,
                amount_minor,
                source_account_names: source_names,
                destination_account_names: dest_names,
                reversible: blocker.is_none(),
                reversal_blocker: blocker,
            });
        }

        Ok(AppSnapshot {
            book: book.clone(),
            accounts: account_views,
            transactions,
        })
    }

    fn transaction_flows(
        conn: &rusqlite::Connection,
        book_id: i64,
        tx_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<TxFlowEntry>>> {
        if tx_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ph = vec!["?"; tx_ids.len()].join(",");
        let sql = format!(
            "SELECT e.transaction_id, e.value_minor, e.quantity_minor, a.name
             FROM entries e
             JOIN accounts a ON a.id = e.account_id AND a.book_id = e.book_id
             WHERE e.book_id = ?
               AND e.transaction_id IN ({ph})
               AND e.quantity_minor IS NOT NULL
               AND a.type IN ('ASSET', 'LIABILITY')
             ORDER BY e.transaction_id, e.id"
        );
        let mut bind = Vec::with_capacity(tx_ids.len() + 1);
        bind.push(book_id);
        bind.extend_from_slice(tx_ids);
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut map: HashMap<i64, Vec<TxFlowEntry>> = HashMap::new();
        let rows = stmt
            .query_map(params_from_iter(bind.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    TxFlowEntry {
                        value_minor: r.get(1)?,
                        quantity_minor: r.get(2)?,
                        account_name: r.get(3)?,
                    },
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for r in rows {
            let (tid, entry) = r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            map.entry(tid).or_default().push(entry);
        }
        Ok(map)
    }

    fn account_capabilities(account: &Account, all: &[Account]) -> HashMap<String, Vec<i64>> {
        let mut caps = HashMap::new();
        if !account.account_type.is_balance() || account.archived || account.placeholder {
            return caps;
        }
        let Some(ref ccy) = account.currency_code else {
            return caps;
        };
        for kind in [
            PostingKind::Expense,
            PostingKind::Income,
            PostingKind::Refund,
            PostingKind::Transfer,
        ] {
            let ids: Vec<i64> = all
                .iter()
                .filter(|cand| {
                    PostingPolicy::counter_is_eligible(
                        kind,
                        account.id,
                        ccy,
                        cand.id,
                        cand.account_type,
                        cand.currency_code.as_deref(),
                        cand.archived,
                        cand.placeholder,
                    )
                })
                .map(|cand| cand.id)
                .collect();
            caps.insert(kind.as_str().to_string(), ids);
        }
        caps
    }
}
