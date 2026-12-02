//! Canonical double-entry ledger service — THE ONLY WRITER of `transactions` and `entries`.
//! Direct port of `core/ledger_service.py`.

use std::collections::{BTreeSet, HashMap};

use ft_domain::{
    AccountType, FinanceError, MAX_PERSISTED_MINOR, Result, TrackingBoundaryPolicy,
    TrackingBoundaryStatus, parse_iso_date, parse_iso_time,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::currency::CurrencyRegistry;
use crate::database::{Database, with_conn_tx};

const TRANSACTION_KINDS: [&str; 7] = [
    "EXPENSE",
    "INCOME",
    "TRANSFER",
    "OPENING_BALANCE",
    "ADJUSTMENT",
    "REFUND",
    "REVERSAL",
];

pub fn reversal_blocker_message(code: &str) -> &'static str {
    match code {
        "REVERSAL" => "uno storno non può essere stornato",
        "REVERSED" => "la transazione è già stata stornata",
        "LOAN" => "appartiene a un prestito",
        "SCHEDULED" => "è un'occorrenza di una transazione programmata",
        "RECONCILED" => "è collegata a un movimento bancario riconciliato",
        "INVALID" => "i conti coinvolti non accettano più registrazioni (archiviati o contenitori)",
        "BOUNDARY" => {
            "cade sull'inizio del monitoraggio di un conto, dove senza un'ora non si può ordinare una nuova registrazione"
        }
        _ => "storno non consentito",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryDraft {
    pub account_id: i64,
    pub value_minor: i64,
    pub quantity_minor: Option<i64>,
    pub memo: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionDraft {
    pub book_id: i64,
    pub kind: String,
    pub transaction_date: String,
    pub transaction_time: Option<String>,
    pub currency_code: String,
    pub description: String,
    pub notes: String,
    pub original_amount_minor: Option<i64>,
    pub original_currency_code: Option<String>,
    pub reverses_transaction_id: Option<i64>,
    pub created_by_user_id: Option<i64>,
    pub entries: Vec<EntryDraft>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRecord {
    pub id: i64,
    pub account_id: i64,
    pub value_minor: i64,
    pub quantity_minor: Option<i64>,
    pub memo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionRecord {
    pub id: i64,
    pub book_id: i64,
    pub kind: String,
    pub transaction_date: String,
    pub transaction_time: Option<String>,
    pub currency_code: String,
    pub description: String,
    pub notes: String,
    pub reverses_transaction_id: Option<i64>,
    pub entries: Vec<EntryRecord>,
}

struct AccountCheckRow {
    id: i64,
    account_type: AccountType,
    tracking_start_date: Option<String>,
    tracking_start_time: Option<String>,
    placeholder: bool,
    archived: bool,
}

pub struct LedgerService;

impl LedgerService {
    pub fn create_transaction(
        db: &Database,
        draft: &TransactionDraft,
    ) -> Result<TransactionRecord> {
        let conn = db.connection()?;
        Self::create_transaction_on(conn, draft)
    }

    pub fn create_transaction_on(
        conn: &Connection,
        draft: &TransactionDraft,
    ) -> Result<TransactionRecord> {
        let tx_id = with_conn_tx(conn, |tx| Self::insert_transaction(tx, draft))?;
        Self::get_transaction_on(conn, draft.book_id, tx_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_expense_on(
        conn: &Connection,
        book_id: i64,
        source_account_id: i64,
        expense_account_id: i64,
        amount_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_positive_minor(amount_minor)?;
        Self::require_native_currency(conn, book_id, source_account_id, currency_code)?;
        Self::require_account_type(conn, book_id, expense_account_id, AccountType::Expense)?;
        let draft = TransactionDraft {
            book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: source_account_id,
                    value_minor: -amount_minor,
                    quantity_minor: Some(-amount_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: expense_account_id,
                    value_minor: amount_minor,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_income_on(
        conn: &Connection,
        book_id: i64,
        destination_account_id: i64,
        income_account_id: i64,
        amount_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_positive_minor(amount_minor)?;
        Self::require_native_currency(conn, book_id, destination_account_id, currency_code)?;
        Self::require_account_type(conn, book_id, income_account_id, AccountType::Income)?;
        let draft = TransactionDraft {
            book_id,
            kind: "INCOME".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: destination_account_id,
                    value_minor: amount_minor,
                    quantity_minor: Some(amount_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: income_account_id,
                    value_minor: -amount_minor,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_refund_on(
        conn: &Connection,
        book_id: i64,
        destination_account_id: i64,
        expense_account_id: i64,
        amount_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_positive_minor(amount_minor)?;
        Self::require_native_currency(conn, book_id, destination_account_id, currency_code)?;
        Self::require_account_type(conn, book_id, expense_account_id, AccountType::Expense)?;
        let draft = TransactionDraft {
            book_id,
            kind: "REFUND".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: destination_account_id,
                    value_minor: amount_minor,
                    quantity_minor: Some(amount_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: expense_account_id,
                    value_minor: -amount_minor,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_transfer_on(
        conn: &Connection,
        book_id: i64,
        source_account_id: i64,
        destination_account_id: i64,
        amount_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_positive_minor(amount_minor)?;
        Self::require_native_currency(conn, book_id, source_account_id, currency_code)?;
        Self::require_native_currency(conn, book_id, destination_account_id, currency_code)?;
        let draft = TransactionDraft {
            book_id,
            kind: "TRANSFER".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: source_account_id,
                    value_minor: -amount_minor,
                    quantity_minor: Some(-amount_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: destination_account_id,
                    value_minor: amount_minor,
                    quantity_minor: Some(amount_minor),
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_opening_balance_on(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        equity_account_id: i64,
        quantity_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_nonzero_minor(quantity_minor)?;
        Self::require_native_currency(conn, book_id, account_id, currency_code)?;
        Self::require_account_type(conn, book_id, equity_account_id, AccountType::Equity)?;
        let draft = TransactionDraft {
            book_id,
            kind: "OPENING_BALANCE".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id,
                    value_minor: quantity_minor,
                    quantity_minor: Some(quantity_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: equity_account_id,
                    value_minor: -quantity_minor,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_adjustment_on(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        equity_account_id: i64,
        quantity_minor: i64,
        currency_code: &str,
        transaction_date: &str,
        transaction_time: Option<&str>,
        description: &str,
    ) -> Result<TransactionRecord> {
        Self::require_nonzero_minor(quantity_minor)?;
        Self::require_native_currency(conn, book_id, account_id, currency_code)?;
        Self::require_account_type(conn, book_id, equity_account_id, AccountType::Equity)?;
        let draft = TransactionDraft {
            book_id,
            kind: "ADJUSTMENT".to_string(),
            transaction_date: transaction_date.to_string(),
            transaction_time: transaction_time.map(ToString::to_string),
            currency_code: currency_code.to_string(),
            description: description.to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id,
                    value_minor: quantity_minor,
                    quantity_minor: Some(quantity_minor),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: equity_account_id,
                    value_minor: -quantity_minor,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        };
        Self::create_transaction_on(conn, &draft)
    }

    pub fn reversal_blockers_on(
        conn: &Connection,
        book_id: i64,
        transaction_ids: &[i64],
        check_postability: bool,
    ) -> Result<HashMap<i64, &'static str>> {
        if transaction_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders = vec!["?"; transaction_ids.len()].join(",");
        let sql = format!(
            "SELECT t.id, t.kind, t.transaction_date, t.transaction_time,
                    t.kind = 'REVERSAL' AS reversal,
                    EXISTS (SELECT 1 FROM transactions r
                            WHERE r.reverses_transaction_id = t.id) AS reversed,
                    EXISTS (SELECT 1 FROM loan_payments p
                            WHERE p.book_id = t.book_id AND p.transaction_id = t.id)
                    OR EXISTS (SELECT 1 FROM loans l
                               WHERE l.book_id = t.book_id
                                 AND l.origination_transaction_id = t.id) AS loan,
                    EXISTS (SELECT 1 FROM scheduled_occurrences o
                            WHERE o.book_id = t.book_id AND o.transaction_id = t.id) AS scheduled,
                    EXISTS (SELECT 1 FROM reconciliation_links k
                            WHERE k.book_id = t.book_id AND k.transaction_id = t.id)
                    OR EXISTS (SELECT 1 FROM import_rows i
                               WHERE i.book_id = t.book_id
                                 AND i.matched_transaction_id = t.id
                                 AND i.review_state IN ('MATCHED', 'POSTED')) AS reconciled
             FROM transactions t
             WHERE t.book_id = ? AND t.id IN ({placeholders})"
        );
        let mut bind: Vec<i64> = Vec::with_capacity(transaction_ids.len() + 1);
        bind.push(book_id);
        bind.extend_from_slice(transaction_ids);

        struct Candidate {
            id: i64,
            kind: String,
            transaction_date: String,
            transaction_time: Option<String>,
        }

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut blockers: HashMap<i64, &'static str> = HashMap::new();
        let mut candidates: Vec<Candidate> = Vec::new();
        let rows = stmt
            .query_map(params_from_iter(bind.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)? != 0,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, i64>(6)? != 0,
                    r.get::<_, i64>(7)? != 0,
                    r.get::<_, i64>(8)? != 0,
                ))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        for row in rows {
            let (id, kind, tx_date, tx_time, is_rev, is_revd, is_loan, is_sched, is_rec) =
                row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if is_rev {
                blockers.insert(id, "REVERSAL");
            } else if is_revd {
                blockers.insert(id, "REVERSED");
            } else if is_loan {
                blockers.insert(id, "LOAN");
            } else if is_sched {
                blockers.insert(id, "SCHEDULED");
            } else if is_rec {
                blockers.insert(id, "RECONCILED");
            } else {
                candidates.push(Candidate {
                    id,
                    kind,
                    transaction_date: tx_date,
                    transaction_time: tx_time,
                });
            }
        }

        if check_postability && !candidates.is_empty() {
            let cids: Vec<i64> = candidates.iter().map(|c| c.id).collect();
            let ph = vec!["?"; cids.len()].join(",");
            let esql = format!(
                "SELECT e.transaction_id, e.account_id, e.value_minor, e.quantity_minor,
                        a.id, a.type, a.tracking_start_date, a.tracking_start_time,
                        a.placeholder, a.archived
                 FROM entries e
                 JOIN accounts a ON a.id = e.account_id AND a.book_id = e.book_id
                 WHERE e.book_id = ? AND e.transaction_id IN ({ph})"
            );
            let mut ebind: Vec<i64> = Vec::with_capacity(cids.len() + 1);
            ebind.push(book_id);
            ebind.extend_from_slice(&cids);
            let mut estmt = conn
                .prepare(&esql)
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let mut by_tx: HashMap<i64, Vec<(EntryDraft, AccountCheckRow)>> = HashMap::new();
            let erows = estmt
                .query_map(params_from_iter(ebind.iter()), |r| {
                    let tx_id: i64 = r.get(0)?;
                    let acc_id: i64 = r.get(1)?;
                    let val: i64 = r.get(2)?;
                    let qty: Option<i64> = r.get(3)?;
                    let a_id: i64 = r.get(4)?;
                    let a_type_s: String = r.get(5)?;
                    let ts_date: Option<String> = r.get(6)?;
                    let ts_time: Option<String> = r.get(7)?;
                    let ph_i: i64 = r.get(8)?;
                    let arch_i: i64 = r.get(9)?;
                    Ok((
                        tx_id,
                        EntryDraft {
                            account_id: acc_id,
                            value_minor: -val,
                            quantity_minor: qty.map(|q| -q),
                            memo: String::new(),
                        },
                        AccountCheckRow {
                            id: a_id,
                            account_type: AccountType::parse(&a_type_s)
                                .unwrap_or(AccountType::Asset),
                            tracking_start_date: ts_date,
                            tracking_start_time: ts_time,
                            placeholder: ph_i != 0,
                            archived: arch_i != 0,
                        },
                    ))
                })
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for item in erows {
                let (tx_id, ed, acc) =
                    item.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                by_tx.entry(tx_id).or_default().push((ed, acc));
            }
            for cand in &candidates {
                let empty = Vec::new();
                let list = by_tx.get(&cand.id).unwrap_or(&empty);
                let mut invalid_acc = false;
                for (ed, acc) in list {
                    if Self::validate_entry_semantics(ed, acc).is_err() {
                        invalid_acc = true;
                        break;
                    }
                }
                if invalid_acc {
                    blockers.insert(cand.id, "INVALID");
                    continue;
                }
                let boundary_kind = if cand.kind == "OPENING_BALANCE" {
                    "OPENING_BALANCE"
                } else {
                    "REVERSAL"
                };
                for (_, acc) in list {
                    if Self::validate_tracking_boundary(
                        &cand.transaction_date,
                        cand.transaction_time.as_deref(),
                        acc,
                        boundary_kind,
                    )
                    .is_err()
                    {
                        blockers.insert(cand.id, "BOUNDARY");
                        break;
                    }
                }
            }
        }
        Ok(blockers)
    }

    pub fn create_reversal(
        db: &Database,
        book_id: i64,
        transaction_id: i64,
        transaction_date: &str,
        transaction_time: Option<&str>,
    ) -> Result<TransactionRecord> {
        let conn = db.connection()?;
        Self::create_reversal_on(
            conn,
            book_id,
            transaction_id,
            transaction_date,
            transaction_time,
        )
    }

    pub fn create_reversal_on(
        conn: &Connection,
        book_id: i64,
        transaction_id: i64,
        transaction_date: &str,
        transaction_time: Option<&str>,
    ) -> Result<TransactionRecord> {
        let rev_id = with_conn_tx(conn, |tx| {
            let original = Self::get_transaction_on(tx, book_id, transaction_id)?;
            let blockers = Self::reversal_blockers_on(tx, book_id, &[transaction_id], false)?;
            if let Some(&code) = blockers.get(&transaction_id) {
                return Err(FinanceError::LedgerValidation(format!(
                    "storno non consentito: {}",
                    reversal_blocker_message(code)
                )));
            }
            let norm_date = parse_iso_date(transaction_date)
                .map_err(|_| {
                    FinanceError::LedgerValidation(
                        "date must use ISO YYYY-MM-DD format".to_string(),
                    )
                })?
                .format("%Y-%m-%d")
                .to_string();
            let norm_time = match transaction_time {
                Some(t) => Some(
                    parse_iso_time(t)
                        .map_err(|_| {
                            FinanceError::LedgerValidation(
                                "time must use ISO HH:MM[:SS] format".to_string(),
                            )
                        })?
                        .1,
                ),
                None => None,
            };
            if norm_date < original.transaction_date
                || (norm_date == original.transaction_date
                    && norm_time.is_some()
                    && original.transaction_time.is_some()
                    && norm_time < original.transaction_time)
            {
                return Err(FinanceError::LedgerValidation(
                    "a reversal cannot precede the transaction it reverses".to_string(),
                ));
            }
            let draft = TransactionDraft {
                book_id: original.book_id,
                kind: "REVERSAL".to_string(),
                transaction_date: norm_date,
                transaction_time: norm_time,
                currency_code: original.currency_code.clone(),
                description: format!("Reversal of transaction {}", original.id),
                notes: String::new(),
                original_amount_minor: None,
                original_currency_code: None,
                reverses_transaction_id: Some(original.id),
                created_by_user_id: None,
                entries: original
                    .entries
                    .iter()
                    .map(|e| EntryDraft {
                        account_id: e.account_id,
                        value_minor: -e.value_minor,
                        quantity_minor: e.quantity_minor.map(|q| -q),
                        memo: format!("Reversal of entry {}", e.id),
                    })
                    .collect(),
            };
            let reversal_id = Self::insert_transaction(tx, &draft)?;
            tx.execute(
                "UPDATE transactions
                 SET payee_id = (SELECT payee_id FROM transactions WHERE id = ?1 AND book_id = ?2)
                 WHERE id = ?3 AND book_id = ?4",
                params![transaction_id, book_id, reversal_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(reversal_id)
        })?;
        Self::get_transaction_on(conn, book_id, rev_id)
    }

    pub fn get_transaction(
        db: &Database,
        book_id: i64,
        transaction_id: i64,
    ) -> Result<TransactionRecord> {
        Self::get_transaction_on(db.connection()?, book_id, transaction_id)
    }

    pub fn get_transaction_on(
        conn: &Connection,
        book_id: i64,
        transaction_id: i64,
    ) -> Result<TransactionRecord> {
        let header = conn
            .query_row(
                "SELECT id, book_id, kind, transaction_date, transaction_time,
                        currency_code, description, notes, reverses_transaction_id
                 FROM transactions
                 WHERE id = ?1 AND book_id = ?2",
                params![transaction_id, book_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, Option<i64>>(8)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .ok_or_else(|| {
                FinanceError::LedgerValidation(format!(
                    "transaction {transaction_id} does not exist in book {book_id}"
                ))
            })?;

        let mut stmt = conn
            .prepare(
                "SELECT id, account_id, value_minor, quantity_minor, memo
                 FROM entries
                 WHERE transaction_id = ?1 AND book_id = ?2
                 ORDER BY id",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let entries = stmt
            .query_map(params![transaction_id, book_id], |r| {
                Ok(EntryRecord {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    value_minor: r.get(2)?,
                    quantity_minor: r.get(3)?,
                    memo: r.get(4)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        Ok(TransactionRecord {
            id: header.0,
            book_id: header.1,
            kind: header.2,
            transaction_date: header.3,
            transaction_time: header.4,
            currency_code: header.5,
            description: header.6,
            notes: header.7,
            reverses_transaction_id: header.8,
            entries,
        })
    }

    fn insert_transaction(conn: &Connection, draft: &TransactionDraft) -> Result<i64> {
        let (kind, tx_date, tx_time, ccy) = Self::validate_draft(conn, draft)?;
        let orig_ccy = match draft.original_currency_code.as_deref() {
            Some(c) => Some(CurrencyRegistry::get(conn, c)?.code),
            None => None,
        };
        conn.execute(
            "INSERT INTO transactions(
                book_id, kind, transaction_date, transaction_time, currency_code,
                description, notes, original_amount_minor, original_currency_code,
                reverses_transaction_id, created_by_user_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, datetime('now'), datetime('now'))",
            params![
                draft.book_id,
                kind,
                tx_date,
                tx_time,
                ccy,
                draft.description.trim(),
                draft.notes.trim(),
                draft.original_amount_minor,
                orig_ccy,
                draft.reverses_transaction_id,
                draft.created_by_user_id,
            ],
        )
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let tx_id = conn.last_insert_rowid();
        let mut stmt = conn
            .prepare(
                "INSERT INTO entries(
                    transaction_id, book_id, account_id, quantity_minor, value_minor, memo
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for entry in &draft.entries {
            stmt.execute(params![
                tx_id,
                draft.book_id,
                entry.account_id,
                entry.quantity_minor,
                entry.value_minor,
                entry.memo.trim(),
            ])
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        }
        Ok(tx_id)
    }

    fn validate_draft(
        conn: &Connection,
        draft: &TransactionDraft,
    ) -> Result<(String, String, Option<String>, String)> {
        let normalized_kind = draft.kind.to_ascii_uppercase();
        if !TRANSACTION_KINDS.contains(&normalized_kind.as_str()) {
            return Err(FinanceError::LedgerValidation(format!(
                "unsupported transaction kind: {}",
                draft.kind
            )));
        }
        let tx_date = parse_iso_date(&draft.transaction_date)
            .map_err(|_| {
                FinanceError::LedgerValidation("date must use ISO YYYY-MM-DD format".to_string())
            })?
            .format("%Y-%m-%d")
            .to_string();
        let tx_time = match draft.transaction_time.as_deref() {
            Some(t) => Some(
                parse_iso_time(t)
                    .map_err(|_| {
                        FinanceError::LedgerValidation(
                            "time must use ISO HH:MM[:SS] format".to_string(),
                        )
                    })?
                    .1,
            ),
            None => None,
        };
        let ccy = CurrencyRegistry::get(conn, &draft.currency_code)?.code;

        if draft.entries.len() < 2 {
            return Err(FinanceError::LedgerValidation(
                "a transaction requires at least two entries".to_string(),
            ));
        }
        Self::validate_original_amount(draft)?;

        let mut total: i128 = 0;
        for entry in &draft.entries {
            Self::require_storage_range(entry.value_minor, "entry value_minor")?;
            if entry.value_minor == 0 {
                return Err(FinanceError::LedgerValidation(
                    "entry value_minor cannot be zero".to_string(),
                ));
            }
            if let Some(q) = entry.quantity_minor {
                Self::require_storage_range(q, "entry quantity_minor")?;
            }
            total += i128::from(entry.value_minor);
        }
        if total != 0 {
            return Err(FinanceError::UnbalancedTransaction(
                "transaction entry values must sum to zero".to_string(),
            ));
        }

        let mut boundary_kind = normalized_kind.as_str();
        if normalized_kind == "REVERSAL"
            && let Some(rev_id) = draft.reverses_transaction_id
        {
            let orig_kind: Option<String> = conn
                .query_row(
                    "SELECT kind FROM transactions WHERE id = ?1 AND book_id = ?2",
                    params![rev_id, draft.book_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if orig_kind.as_deref() == Some("OPENING_BALANCE") {
                boundary_kind = "OPENING_BALANCE";
            }
        }

        let accounts = Self::load_accounts(conn, draft.book_id, &draft.entries)?;
        for entry in &draft.entries {
            let acc = &accounts[&entry.account_id];
            Self::validate_entry_semantics(entry, acc)?;
            Self::validate_tracking_boundary(&tx_date, tx_time.as_deref(), acc, boundary_kind)?;
        }

        if let Some(rev_id) = draft.reverses_transaction_id {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM transactions WHERE id = ?1 AND book_id = ?2",
                    params![rev_id, draft.book_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if exists.is_none() {
                return Err(FinanceError::CrossBookReference(
                    "reversed transaction does not exist in the requested book".to_string(),
                ));
            }
            let already: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM transactions WHERE reverses_transaction_id = ?1",
                    [rev_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if already.is_some() {
                return Err(FinanceError::LedgerValidation(
                    "transaction has already been reversed".to_string(),
                ));
            }
        }

        Ok((normalized_kind, tx_date, tx_time, ccy))
    }

    fn load_accounts(
        conn: &Connection,
        book_id: i64,
        entries: &[EntryDraft],
    ) -> Result<HashMap<i64, AccountCheckRow>> {
        let ids: Vec<i64> = entries
            .iter()
            .map(|e| e.account_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT id, type, tracking_start_date, tracking_start_time, placeholder, archived
             FROM accounts
             WHERE book_id = ? AND id IN ({placeholders})"
        );
        let mut bind = Vec::with_capacity(ids.len() + 1);
        bind.push(book_id);
        bind.extend_from_slice(&ids);

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut map = HashMap::with_capacity(ids.len());
        let rows = stmt
            .query_map(params_from_iter(bind.iter()), |r| {
                let id: i64 = r.get(0)?;
                let t_str: String = r.get(1)?;
                Ok(AccountCheckRow {
                    id,
                    account_type: AccountType::parse(&t_str).unwrap_or(AccountType::Asset),
                    tracking_start_date: r.get(2)?,
                    tracking_start_time: r.get(3)?,
                    placeholder: r.get::<_, i64>(4)? != 0,
                    archived: r.get::<_, i64>(5)? != 0,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for row in rows {
            let acc = row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            map.insert(acc.id, acc);
        }
        if map.len() == ids.len() {
            return Ok(map);
        }
        let missing: Vec<i64> = ids.into_iter().filter(|id| !map.contains_key(id)).collect();
        for id in &missing {
            let other: Option<i64> = conn
                .query_row("SELECT book_id FROM accounts WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if other.is_some() {
                return Err(FinanceError::CrossBookReference(format!(
                    "account {id} belongs to another book"
                )));
            }
        }
        Err(FinanceError::AccountNotFound(format!(
            "unknown account ids: {missing:?}"
        )))
    }

    fn require_native_currency(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        currency_code: &str,
    ) -> Result<()> {
        let requested = CurrencyRegistry::get(conn, currency_code)?.code;
        let row: Option<(i64, String, Option<String>)> = conn
            .query_row(
                "SELECT book_id, type, currency_code FROM accounts WHERE id = ?1",
                [account_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let Some((acc_book, acc_type, acc_ccy)) = row else {
            return Err(FinanceError::AccountNotFound(format!(
                "unknown account id: {account_id}"
            )));
        };
        if acc_book != book_id {
            return Err(FinanceError::CrossBookReference(format!(
                "account {account_id} belongs to another book"
            )));
        }
        let parsed = AccountType::parse(&acc_type)?;
        if !parsed.is_balance() {
            return Err(FinanceError::LedgerValidation(
                "source/destination account must be an asset or liability".to_string(),
            ));
        }
        if acc_ccy.as_deref() != Some(requested.as_str()) {
            return Err(FinanceError::LedgerValidation(
                "convenience transaction currency must match the balance account currency"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn require_account_type(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        expected: AccountType,
    ) -> Result<()> {
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT book_id, type FROM accounts WHERE id = ?1",
                [account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let Some((acc_book, acc_type)) = row else {
            return Err(FinanceError::AccountNotFound(format!(
                "unknown account id: {account_id}"
            )));
        };
        if acc_book != book_id {
            return Err(FinanceError::CrossBookReference(format!(
                "account {account_id} belongs to another book"
            )));
        }
        if AccountType::parse(&acc_type)? != expected {
            return Err(FinanceError::LedgerValidation(format!(
                "account {account_id} must be of type {}",
                expected.as_str()
            )));
        }
        Ok(())
    }

    fn validate_entry_semantics(entry: &EntryDraft, account: &AccountCheckRow) -> Result<()> {
        if account.archived {
            return Err(FinanceError::AccountArchived(format!(
                "account {} is archived",
                entry.account_id
            )));
        }
        if account.placeholder {
            return Err(FinanceError::AccountPlaceholder(format!(
                "account {} is a placeholder",
                entry.account_id
            )));
        }
        if account.account_type.is_balance() {
            match entry.quantity_minor {
                None => {
                    return Err(FinanceError::LedgerValidation(
                        "asset and liability entries require quantity_minor".to_string(),
                    ));
                }
                Some(0) => {
                    return Err(FinanceError::LedgerValidation(
                        "asset and liability entry quantity_minor cannot be zero".to_string(),
                    ));
                }
                Some(_) => {}
            }
        } else if entry.quantity_minor.is_some() {
            return Err(FinanceError::LedgerValidation(
                "income, expense and equity entries must not have quantity_minor".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_tracking_boundary(
        transaction_date: &str,
        transaction_time: Option<&str>,
        account: &AccountCheckRow,
        boundary_kind: &str,
    ) -> Result<()> {
        if !account.account_type.is_balance() {
            return Ok(());
        }
        let start_date = account.tracking_start_date.as_deref().ok_or_else(|| {
            FinanceError::DatabaseIntegrity(
                "balance account missing tracking_start_date".to_string(),
            )
        })?;
        let res = TrackingBoundaryPolicy::classify(
            start_date,
            account.tracking_start_time.as_deref(),
            transaction_date,
            transaction_time,
            boundary_kind == "OPENING_BALANCE",
        )?;
        match res.status {
            TrackingBoundaryStatus::Valid => Ok(()),
            TrackingBoundaryStatus::BeforeBoundary => Err(FinanceError::TrackingBoundary(format!(
                "transaction precedes tracking start for account {}",
                account.id
            ))),
            TrackingBoundaryStatus::Ambiguous => {
                Err(FinanceError::TrackingBoundaryAmbiguous(format!(
                    "time precision is insufficient for account {} tracking boundary",
                    account.id
                )))
            }
        }
    }

    fn validate_original_amount(draft: &TransactionDraft) -> Result<()> {
        if draft.original_amount_minor.is_some() != draft.original_currency_code.is_some() {
            return Err(FinanceError::LedgerValidation(
                "original amount and original currency must be provided together".to_string(),
            ));
        }
        if let Some(orig) = draft.original_amount_minor {
            Self::require_storage_range(orig, "original_amount_minor")?;
        }
        Ok(())
    }

    fn require_storage_range(value: i64, field: &str) -> Result<()> {
        if i128::from(value).abs() > i128::from(MAX_PERSISTED_MINOR) {
            return Err(FinanceError::LedgerValidation(format!(
                "{field} exceeds supported storage range"
            )));
        }
        Ok(())
    }

    fn require_positive_minor(value: i64) -> Result<()> {
        if value <= 0 {
            return Err(FinanceError::LedgerValidation(
                "amount_minor must be a positive integer".to_string(),
            ));
        }
        Self::require_storage_range(value, "amount_minor")
    }

    fn require_nonzero_minor(value: i64) -> Result<()> {
        if value == 0 {
            return Err(FinanceError::LedgerValidation(
                "amount_minor must be a non-zero integer".to_string(),
            ));
        }
        Self::require_storage_range(value, "amount_minor")
    }
}
