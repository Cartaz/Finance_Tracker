//! Zero-trust bank CSV import and reconciliation service (`core/reconciliation_service.py`).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

use chrono::NaiveDate;
use encoding_rs::WINDOWS_1252;
use ft_domain::{
    FinanceError, PostingKind, PostingPolicy, Result, TrackingBoundaryPolicy,
    TrackingBoundaryStatus, normalize_text_nfkc, parse_iso_date, parse_money,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::account::{Account, AccountService};
use crate::database::Database;
use crate::ledger::LedgerService;
use crate::payee::PayeeService;

const MAX_CSV_BYTES: usize = 10_000_000;
const MAX_CSV_ROWS: usize = 10_000;
pub const DEFAULT_BATCH_LIST_LIMIT: i64 = 50;

/// Single definition of reconciliation-candidate eligibility shared by the per-row and batch
/// queries: a non-reversal, non-reversed transaction posting to account `?2` in book `?1` that
/// is neither linked to nor already matched by an import row of that account. The arguments
/// add result columns, the date predicate (over `?3`, plus `?4` if needed) and an optional
/// `HAVING` clause.
macro_rules! candidate_sql {
    ($extra_cols:literal, $date_filter:literal, $having:literal) => {
        concat!(
            "SELECT t.id, t.kind, t.transaction_date, t.currency_code,
                    t.description, COALESCE(p.name, '') AS payee_name",
            $extra_cols,
            "
             FROM transactions t
             CROSS JOIN entries e ON e.transaction_id=t.id AND +e.book_id=t.book_id
             LEFT JOIN payees p ON p.id=t.payee_id AND p.book_id=t.book_id
             WHERE t.book_id=?1 AND ",
            $date_filter,
            " AND +e.account_id=?2
               AND t.kind <> 'REVERSAL'
               AND NOT EXISTS (
                   SELECT 1 FROM transactions r
                   WHERE r.book_id=t.book_id AND r.reverses_transaction_id=t.id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM reconciliation_links l
                   WHERE l.book_id=t.book_id AND l.account_id=?2 AND l.transaction_id=t.id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM import_rows r
                   JOIN import_batches b ON b.id=r.batch_id AND b.book_id=r.book_id
                   WHERE r.book_id=t.book_id AND b.account_id=?2
                     AND r.matched_transaction_id=t.id
                     AND r.review_state IN ('MATCHED', 'POSTED')
               )
             GROUP BY t.id ",
            $having,
            "
             ORDER BY t.id"
        )
    };
}

const TERMINAL_STATES: [&str; 3] = ["MATCHED", "POSTED", "IGNORED"];
const BLOCKED_POST_STATES: [&str; 2] = ["OUTSIDE_TRACKING", "TRACKING_AMBIGUOUS"];

const DATE_HEADERS: &[&str] = &[
    "date",
    "bookingdate",
    "transactiondate",
    "data",
    "valuedate",
];
const AMOUNT_HEADERS: &[&str] = &[
    "amount",
    "transactionamount",
    "importo",
    "value",
    "ammontare",
];
const CURRENCY_HEADERS: &[&str] = &["currency", "currencycode", "valuta", "ccy"];
const DESCRIPTION_HEADERS: &[&str] = &[
    "description",
    "descrizione",
    "details",
    "causale",
    "memo",
    "narrative",
];
const EXTERNAL_ID_HEADERS: &[&str] = &[
    "externalid",
    "transactionid",
    "bankid",
    "reference",
    "riferimento",
    "id",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub batch_id: i64,
    pub row_count: usize,
    pub summary: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportBatch {
    pub id: i64,
    pub account_id: i64,
    pub account_name: String,
    pub source_name: String,
    pub review_mode: String,
    pub imported_at: String,
    pub row_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateTransaction {
    pub id: i64,
    pub kind: String,
    pub transaction_date: String,
    pub currency_code: String,
    pub description: String,
    pub payee_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRowView {
    pub id: i64,
    pub row_number: i64,
    pub transaction_date: String,
    pub amount_minor: i64,
    pub currency_code: String,
    pub description: String,
    pub external_id: Option<String>,
    pub review_state: String,
    pub matched_transaction_id: Option<i64>,
    pub candidates: Vec<CandidateTransaction>,
    pub posting_capabilities: HashMap<String, Vec<i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowActionResult {
    pub row_id: i64,
    pub transaction_id: Option<i64>,
    pub state: String,
}

struct RawCsvRow {
    line: i64,
    date: String,
    amount: String,
    currency: String,
    description: String,
    external_id: String,
}

struct PreparedRow {
    row_number: i64,
    date: String,
    amount_minor: i64,
    currency: String,
    description: String,
    external_id: Option<String>,
    fingerprint: String,
}

pub struct ReconciliationService;

impl ReconciliationService {
    pub fn import_csv(
        db: &Database,
        book_id: i64,
        account_id: i64,
        source_name: &str,
        csv_text: &str,
        review_mode: &str,
    ) -> Result<ImportResult> {
        if csv_text.len() > MAX_CSV_BYTES {
            return Err(FinanceError::Reconciliation(
                "CSV content exceeds 10 MB".to_string(),
            ));
        }
        Self::stage_csv_text(db, book_id, account_id, source_name, csv_text, review_mode)
    }

    pub fn import_csv_file(
        db: &Database,
        book_id: i64,
        account_id: i64,
        source_name: &str,
        csv_path: &Path,
        review_mode: &str,
    ) -> Result<ImportResult> {
        let mut file = File::open(csv_path)
            .map_err(|_| FinanceError::Reconciliation("CSV file cannot be read".to_string()))?;
        let mut raw = Vec::new();
        file.by_ref()
            .take((MAX_CSV_BYTES + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|_| FinanceError::Reconciliation("CSV file cannot be read".to_string()))?;
        if raw.len() > MAX_CSV_BYTES {
            return Err(FinanceError::Reconciliation(
                "CSV content exceeds 10 MB".to_string(),
            ));
        }
        let decoded = Self::decode_csv(&raw)?;
        Self::stage_csv_text(db, book_id, account_id, source_name, &decoded, review_mode)
    }

    fn stage_csv_text(
        db: &Database,
        book_id: i64,
        account_id: i64,
        source_name: &str,
        csv_text: &str,
        review_mode: &str,
    ) -> Result<ImportResult> {
        let account = AccountService::get_account(db, book_id, account_id)?;
        let Some(ref acc_ccy) = account.currency_code else {
            return Err(FinanceError::Reconciliation(
                "imports require a balance account".to_string(),
            ));
        };
        if !account.account_type.is_balance() {
            return Err(FinanceError::Reconciliation(
                "imports require a balance account".to_string(),
            ));
        }
        if account.archived || account.placeholder {
            return Err(FinanceError::Reconciliation(
                "imports require an active non-placeholder account".to_string(),
            ));
        }

        let source = Self::normalize_source(source_name)?;
        let mode = review_mode.trim().to_ascii_uppercase();
        if mode != "FULL_REVIEW" && mode != "ASSISTED_REVIEW" {
            return Err(FinanceError::Reconciliation(
                "review_mode must be FULL_REVIEW or ASSISTED_REVIEW".to_string(),
            ));
        }
        if csv_text.trim().is_empty() {
            return Err(FinanceError::Reconciliation(
                "CSV content is empty".to_string(),
            ));
        }

        let raw_rows = Self::parse_csv(csv_text)?;
        if raw_rows.is_empty() {
            return Err(FinanceError::Reconciliation(
                "CSV contains no data rows".to_string(),
            ));
        }
        if raw_rows.len() > MAX_CSV_ROWS {
            return Err(FinanceError::Reconciliation(
                "CSV import is limited to 10000 rows".to_string(),
            ));
        }

        let ignore_external_ids = Self::ids_are_row_counters(&raw_rows);
        let file_has_ids = raw_rows.iter().all(|r| !r.external_id.trim().is_empty());

        let acc_spec = db.currency(acc_ccy)?;
        let mut prepared = Vec::with_capacity(raw_rows.len());
        let mut seen_external = HashSet::new();

        for raw in &raw_rows {
            let tx_date = Self::parse_date(&raw.date, raw.line)?;
            let currency = if raw.currency.trim().is_empty() {
                acc_ccy.clone()
            } else {
                raw.currency.trim().to_ascii_uppercase()
            };
            if currency != *acc_ccy {
                return Err(FinanceError::Reconciliation(format!(
                    "row {}: booked currency {} does not match account currency {}",
                    raw.line, currency, acc_ccy
                )));
            }
            let amount_minor = parse_money(&raw.amount, &acc_spec)
                .map_err(|e| FinanceError::Reconciliation(format!("row {}: {e}", raw.line)))?;
            if amount_minor == 0 {
                return Err(FinanceError::Reconciliation(format!(
                    "row {}: zero amount is not importable",
                    raw.line
                )));
            }
            let desc = raw.description.trim().to_string();
            let ext_id = if ignore_external_ids {
                None
            } else {
                let s = raw.external_id.trim();
                if s.is_empty() {
                    None
                } else {
                    if !seen_external.insert(s.to_string()) {
                        return Err(FinanceError::ReconciliationAmbiguous(format!(
                            "duplicate external id inside CSV: {s}"
                        )));
                    }
                    Some(s.to_string())
                }
            };
            let fp = Self::fingerprint(account_id, &tx_date, amount_minor, &currency, &desc);
            prepared.push(PreparedRow {
                row_number: raw.line,
                date: tx_date,
                amount_minor,
                currency,
                description: desc,
                external_id: ext_id,
                fingerprint: fp,
            });
        }

        let mut summary: HashMap<String, usize> = HashMap::new();
        let batch_id = db.with_tx(|conn| {
            conn.execute(
                "INSERT INTO import_batches(
                    book_id, account_id, source_name, review_mode, imported_at, row_count
                 ) VALUES (?1, ?2, ?3, ?4, datetime('now'), ?5)",
                params![book_id, account_id, source, mode, prepared.len() as i64],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let bid = conn.last_insert_rowid();
            for item in &prepared {
                let (state, matched_tx_id) = Self::initial_state(
                    conn,
                    if file_has_ids { Some(bid) } else { None },
                    book_id,
                    account_id,
                    &source,
                    item.external_id.as_deref(),
                    &item.fingerprint,
                    &item.date,
                    item.amount_minor,
                    &mode,
                    account.tracking_start_date.as_deref(),
                    account.tracking_start_time.as_deref(),
                )?;
                conn.execute(
                    "INSERT INTO import_rows(
                        batch_id, book_id, row_number, transaction_date, amount_minor,
                        currency_code, description, external_id, fingerprint, review_state,
                        matched_transaction_id, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, datetime('now'))",
                    params![
                        bid,
                        book_id,
                        item.row_number,
                        item.date,
                        item.amount_minor,
                        item.currency,
                        item.description,
                        item.external_id,
                        item.fingerprint,
                        state,
                        matched_tx_id,
                    ],
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
                *summary.entry(state.to_string()).or_insert(0) += 1;
            }
            Ok(bid)
        })?;

        Ok(ImportResult {
            batch_id,
            row_count: prepared.len(),
            summary,
        })
    }

    pub fn list_batches(db: &Database, book_id: i64, limit: i64) -> Result<Vec<ImportBatch>> {
        if !(1..=200).contains(&limit) {
            return Err(FinanceError::Reconciliation(
                "batch limit must be between 1 and 200".to_string(),
            ));
        }
        let mut stmt = db
            .connection()?
            .prepare(
                "SELECT b.id, b.account_id, a.name AS account_name, b.source_name,
                        b.review_mode, b.imported_at, b.row_count
                 FROM import_batches b
                 JOIN accounts a ON a.id=b.account_id AND a.book_id=b.book_id
                 WHERE b.book_id=?1 ORDER BY b.id DESC LIMIT ?2",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, limit], |r| {
                Ok(ImportBatch {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    account_name: r.get(2)?,
                    source_name: r.get(3)?,
                    review_mode: r.get(4)?,
                    imported_at: r.get(5)?,
                    row_count: r.get(6)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn batch_rows(
        db: &Database,
        book_id: i64,
        batch_id: i64,
        offset: i64,
        limit: Option<i64>,
    ) -> Result<Vec<ImportRowView>> {
        if offset < 0 {
            return Err(FinanceError::Reconciliation(
                "offset must be a non-negative integer".to_string(),
            ));
        }
        if let Some(lim) = limit
            && !(1..=1000).contains(&lim)
        {
            return Err(FinanceError::Reconciliation(
                "page limit must be between 1 and 1000".to_string(),
            ));
        }
        let conn = db.connection()?;
        let (source_account_id, _) = Self::require_batch(conn, book_id, batch_id)?;
        let accounts = AccountService::list_accounts(db, book_id, false)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, row_number, transaction_date, amount_minor, currency_code,
                        description, external_id, review_state, matched_transaction_id
                 FROM import_rows
                 WHERE book_id=?1 AND batch_id=?2
                 ORDER BY row_number LIMIT ?3 OFFSET ?4",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        struct RawBatchRow {
            id: i64,
            row_num: i64,
            tx_date: String,
            amt: i64,
            ccy: String,
            desc: String,
            ext: Option<String>,
            stored_state: String,
            matched_id: Option<i64>,
        }
        let raw_rows: Vec<RawBatchRow> = stmt
            .query_map(
                params![book_id, batch_id, limit.unwrap_or(-1), offset],
                |r| {
                    Ok(RawBatchRow {
                        id: r.get(0)?,
                        row_num: r.get(1)?,
                        tx_date: r.get(2)?,
                        amt: r.get(3)?,
                        ccy: r.get(4)?,
                        desc: r.get(5)?,
                        ext: r.get(6)?,
                        stored_state: r.get(7)?,
                        matched_id: r.get(8)?,
                    })
                },
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        drop(stmt);

        let mut out = Vec::with_capacity(raw_rows.len());
        let mut page_dates: Vec<&str> = raw_rows.iter().map(|r| r.tx_date.as_str()).collect();
        page_dates.sort_unstable();
        page_dates.dedup();
        let candidates_by_key =
            Self::candidates_for_dates(conn, book_id, source_account_id, &page_dates)?;
        // Posting capabilities depend only on currency and amount sign (`PostingPolicy`).
        let mut caps_cache: HashMap<(String, i64), HashMap<String, Vec<i64>>> = HashMap::new();
        for r in raw_rows {
            let RawBatchRow {
                id,
                row_num,
                tx_date,
                amt,
                ccy,
                desc,
                ext,
                stored_state,
                matched_id,
            } = r;
            let candidates = candidates_by_key
                .get(&(tx_date.clone(), amt))
                .cloned()
                .unwrap_or_default();
            let eff_state = Self::effective_state(&stored_state, candidates.len());
            let caps = caps_cache
                .entry((ccy.clone(), amt.signum()))
                .or_insert_with(|| {
                    Self::posting_capabilities(source_account_id, &ccy, amt, &accounts)
                })
                .clone();
            out.push(ImportRowView {
                id,
                row_number: row_num,
                transaction_date: tx_date,
                amount_minor: amt,
                currency_code: ccy,
                description: desc,
                external_id: ext,
                review_state: eff_state.to_string(),
                matched_transaction_id: matched_id,
                candidates,
                posting_capabilities: caps,
            });
        }
        Ok(out)
    }

    pub fn link_existing(
        db: &Database,
        book_id: i64,
        row_id: i64,
        transaction_id: i64,
    ) -> Result<RowActionResult> {
        let conn = db.connection()?;
        let (row, account_id, source_name) = Self::require_row(conn, book_id, row_id)?;
        if TERMINAL_STATES.contains(&row.review_state.as_str()) {
            return Err(FinanceError::Reconciliation(
                "row is already resolved".to_string(),
            ));
        }
        let cands = Self::candidate_details(
            conn,
            book_id,
            account_id,
            &row.transaction_date,
            row.amount_minor,
        )?;
        if !cands.iter().any(|c| c.id == transaction_id) {
            return Err(FinanceError::Reconciliation(
                "transaction is not compatible or is already reconciled".to_string(),
            ));
        }
        db.with_tx(|tx| {
            if let Some(ref ext) = row.external_id {
                Self::insert_link(tx, book_id, account_id, &source_name, ext, transaction_id)?;
            }
            tx.execute(
                "UPDATE import_rows
                 SET review_state='MATCHED', matched_transaction_id=?1
                 WHERE id=?2 AND book_id=?3",
                params![transaction_id, row_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Ok(RowActionResult {
            row_id,
            transaction_id: Some(transaction_id),
            state: "MATCHED".to_string(),
        })
    }

    pub fn post_row(
        db: &Database,
        book_id: i64,
        row_id: i64,
        posting_kind: &str,
        counter_account_id: i64,
        payee_id: Option<i64>,
    ) -> Result<RowActionResult> {
        let conn = db.connection()?;
        let (row, account_id, source_name) = Self::require_row(conn, book_id, row_id)?;
        let cands = Self::candidate_details(
            conn,
            book_id,
            account_id,
            &row.transaction_date,
            row.amount_minor,
        )?;
        let state = Self::effective_state(&row.review_state, cands.len());
        if state == "AMBIGUOUS" {
            return Err(FinanceError::ReconciliationAmbiguous(
                "ambiguous rows must be resolved before posting".to_string(),
            ));
        }
        if TERMINAL_STATES.contains(&state) || BLOCKED_POST_STATES.contains(&state) {
            return Err(FinanceError::Reconciliation(
                "row cannot be posted in its current state".to_string(),
            ));
        }

        let amount = row.amount_minor;
        let kind = PostingPolicy::normalize_kind(posting_kind).map_err(|_| {
            FinanceError::Reconciliation(
                "posting_kind must be EXPENSE, INCOME, REFUND or TRANSFER".to_string(),
            )
        })?;
        if !PostingPolicy::allowed_kinds_for_amount(amount).contains(&kind) {
            return Err(FinanceError::Reconciliation(
                "posting kind is incompatible with imported amount sign".to_string(),
            ));
        }

        let imported_acc = AccountService::get_account(db, book_id, account_id)?;
        let counter = AccountService::get_account(db, book_id, counter_account_id)?;
        let imp_ccy = imported_acc.currency_code.as_deref().ok_or_else(|| {
            FinanceError::Reconciliation("imported account has no native currency".to_string())
        })?;
        if !PostingPolicy::counter_is_eligible(
            kind,
            imported_acc.id,
            imp_ccy,
            counter.id,
            counter.account_type,
            counter.currency_code.as_deref(),
            counter.archived,
            counter.placeholder,
        ) {
            return Err(FinanceError::Reconciliation(
                "counter account is not eligible for this posting kind".to_string(),
            ));
        }

        let tx_id = db.with_tx(|tx| {
            let rec = match kind {
                PostingKind::Expense => LedgerService::create_expense_on(
                    tx,
                    book_id,
                    imported_acc.id,
                    counter.id,
                    -amount,
                    &row.currency_code,
                    &row.transaction_date,
                    None,
                    &row.description,
                )?,
                PostingKind::Income => LedgerService::create_income_on(
                    tx,
                    book_id,
                    imported_acc.id,
                    counter.id,
                    amount,
                    &row.currency_code,
                    &row.transaction_date,
                    None,
                    &row.description,
                )?,
                PostingKind::Refund => LedgerService::create_refund_on(
                    tx,
                    book_id,
                    imported_acc.id,
                    counter.id,
                    amount,
                    &row.currency_code,
                    &row.transaction_date,
                    None,
                    &row.description,
                )?,
                PostingKind::Transfer if amount < 0 => LedgerService::create_transfer_on(
                    tx,
                    book_id,
                    imported_acc.id,
                    counter.id,
                    -amount,
                    &row.currency_code,
                    &row.transaction_date,
                    None,
                    &row.description,
                )?,
                PostingKind::Transfer => LedgerService::create_transfer_on(
                    tx,
                    book_id,
                    counter.id,
                    imported_acc.id,
                    amount,
                    &row.currency_code,
                    &row.transaction_date,
                    None,
                    &row.description,
                )?,
            };

            if let Some(pid) = payee_id {
                PayeeService::assign_transaction_on(tx, book_id, rec.id, Some(pid))?;
            }
            if let Some(ref ext) = row.external_id {
                Self::insert_link(tx, book_id, imported_acc.id, &source_name, ext, rec.id)?;
            }
            tx.execute(
                "UPDATE import_rows
                 SET review_state='POSTED', matched_transaction_id=?1
                 WHERE id=?2 AND book_id=?3",
                params![rec.id, row_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(rec.id)
        })?;

        Ok(RowActionResult {
            row_id,
            transaction_id: Some(tx_id),
            state: "POSTED".to_string(),
        })
    }

    pub fn ignore_row(db: &Database, book_id: i64, row_id: i64) -> Result<RowActionResult> {
        let (row, _, _) = Self::require_row(db.connection()?, book_id, row_id)?;
        if TERMINAL_STATES.contains(&row.review_state.as_str()) {
            return Err(FinanceError::Reconciliation(
                "row is already resolved".to_string(),
            ));
        }
        db.with_tx(|tx| {
            tx.execute(
                "UPDATE import_rows SET review_state='IGNORED' WHERE id=?1 AND book_id=?2",
                params![row_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Ok(RowActionResult {
            row_id,
            transaction_id: None,
            state: "IGNORED".to_string(),
        })
    }

    /// Public for unit-testing encoding parity.
    pub fn decode_csv(raw: &[u8]) -> Result<String> {
        if raw.starts_with(b"\xff\xfe") || raw.starts_with(b"\xfe\xff") || raw.contains(&0) {
            return Err(FinanceError::Reconciliation(
                "CSV encoding must be UTF-8 or Windows-1252".to_string(),
            ));
        }
        let stripped = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        if let Ok(text) = std::str::from_utf8(stripped) {
            return Ok(text.to_string());
        }
        if Self::looks_like_damaged_utf8(raw) {
            return Err(FinanceError::Reconciliation(
                "CSV is not valid UTF-8; re-export it as UTF-8 or Windows-1252".to_string(),
            ));
        }
        // Python cp1252 rejects the 5 undefined bytes 0x81, 0x8D, 0x8F, 0x90, 0x9D.
        if raw
            .iter()
            .any(|&b| matches!(b, 0x81 | 0x8D | 0x8F | 0x90 | 0x9D))
        {
            return Err(FinanceError::Reconciliation(
                "CSV encoding must be UTF-8 or Windows-1252".to_string(),
            ));
        }
        let Some(decoded) = WINDOWS_1252.decode_without_bom_handling_and_without_replacement(raw)
        else {
            return Err(FinanceError::Reconciliation(
                "CSV encoding must be UTF-8 or Windows-1252".to_string(),
            ));
        };
        Ok(decoded.into_owned())
    }

    fn looks_like_damaged_utf8(raw: &[u8]) -> bool {
        let high_bytes = raw.iter().filter(|&&b| b >= 0x80).count();
        if high_bytes == 0 {
            return false;
        }
        let mut matches = 0usize;
        let mut covered = 0usize;
        let mut i = 0usize;
        while i < raw.len() {
            let b = raw[i];
            if (0xC2..=0xDF).contains(&b)
                && i + 1 < raw.len()
                && (0x80..=0xBF).contains(&raw[i + 1])
            {
                matches += 1;
                covered += 2;
                i += 2;
            } else if (0xE0..=0xEF).contains(&b)
                && i + 2 < raw.len()
                && (0x80..=0xBF).contains(&raw[i + 1])
                && (0x80..=0xBF).contains(&raw[i + 2])
            {
                matches += 1;
                covered += 3;
                i += 3;
            } else if (0xF0..=0xF4).contains(&b)
                && i + 3 < raw.len()
                && (0x80..=0xBF).contains(&raw[i + 1])
                && (0x80..=0xBF).contains(&raw[i + 2])
                && (0x80..=0xBF).contains(&raw[i + 3])
            {
                matches += 1;
                covered += 4;
                i += 4;
            } else {
                i += 1;
            }
        }
        matches >= 2 && covered * 5 >= high_bytes * 4
    }

    fn ids_are_row_counters(raw_rows: &[RawCsvRow]) -> bool {
        if raw_rows.len() < 2 {
            return false;
        }
        let mut values = Vec::with_capacity(raw_rows.len());
        for row in raw_rows {
            let s = row.external_id.trim();
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Ok(v) = s.parse::<i128>() else {
                return false;
            };
            values.push(v);
        }
        let step = if values[values.len() - 1] >= values[0] {
            1i128
        } else {
            -1i128
        };
        let min_v = *values.iter().min().unwrap_or(&-1);
        (min_v == 0 || min_v == 1) && values.windows(2).all(|w| w[1] == w[0] + step)
    }

    #[allow(clippy::too_many_arguments)]
    fn initial_state(
        conn: &Connection,
        batch_id: Option<i64>,
        book_id: i64,
        account_id: i64,
        source_name: &str,
        external_id: Option<&str>,
        fingerprint: &str,
        transaction_date: &str,
        amount_minor: i64,
        review_mode: &str,
        tracking_start_date: Option<&str>,
        tracking_start_time: Option<&str>,
    ) -> Result<(&'static str, Option<i64>)> {
        if let Some(ext) = external_id {
            let linked: Option<i64> = conn
                .query_row(
                    "SELECT transaction_id FROM reconciliation_links
                     WHERE book_id=?1 AND account_id=?2 AND source_name=?3 AND external_id=?4",
                    params![book_id, account_id, source_name, ext],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if let Some(linked_id) = linked {
                if Self::transaction_is_compatible(
                    conn,
                    book_id,
                    account_id,
                    linked_id,
                    transaction_date,
                    amount_minor,
                )? {
                    return Ok(("MATCHED", Some(linked_id)));
                }
                return Ok(("AMBIGUOUS", None));
            }
        }

        if let Some(tsd) = tracking_start_date {
            let res = TrackingBoundaryPolicy::classify(
                tsd,
                tracking_start_time,
                transaction_date,
                None,
                false,
            )?;
            match res.status {
                TrackingBoundaryStatus::BeforeBoundary => return Ok(("OUTSIDE_TRACKING", None)),
                TrackingBoundaryStatus::Ambiguous => return Ok(("TRACKING_AMBIGUOUS", None)),
                TrackingBoundaryStatus::Valid => {}
            }
        }

        let mut dup: Option<i64> = conn
            .query_row(
                "SELECT 1
                 FROM import_rows r
                 JOIN import_batches b ON b.id=r.batch_id
                 WHERE r.book_id=?1 AND r.fingerprint=?2 AND b.account_id=?3
                   AND (?4 IS NULL OR r.batch_id <> ?5)
                   AND (r.external_id IS NULL OR ?6 IS NULL OR r.external_id = ?7)
                 LIMIT 1",
                params![
                    book_id,
                    fingerprint,
                    account_id,
                    batch_id,
                    batch_id,
                    external_id,
                    external_id
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;

        if dup.is_none()
            && let Some(ext) = external_id
        {
            dup = conn
                .query_row(
                    "SELECT 1
                     FROM import_rows r
                     JOIN import_batches b ON b.id=r.batch_id
                     WHERE r.book_id=?1 AND r.external_id=?2 AND b.account_id=?3
                       AND b.source_name=?4
                     LIMIT 1",
                    params![book_id, ext, account_id, source_name],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        }

        if dup.is_some() {
            return Ok(("DUPLICATE_REVIEW", None));
        }

        if review_mode == "FULL_REVIEW" {
            return Ok(("REVIEW_REQUIRED", None));
        }
        let cand_count =
            Self::candidate_details(conn, book_id, account_id, transaction_date, amount_minor)?
                .len();
        if cand_count == 1 {
            Ok(("SUGGESTED", None))
        } else if cand_count > 1 {
            Ok(("AMBIGUOUS", None))
        } else {
            Ok(("UNMATCHED", None))
        }
    }

    fn effective_state(stored: &str, candidate_count: usize) -> &str {
        if stored == "SUGGESTED" && candidate_count != 1 {
            if candidate_count == 0 {
                "UNMATCHED"
            } else {
                "AMBIGUOUS"
            }
        } else {
            stored
        }
    }

    fn posting_capabilities(
        source_account_id: i64,
        currency_code: &str,
        amount_minor: i64,
        accounts: &[Account],
    ) -> HashMap<String, Vec<i64>> {
        let mut caps = HashMap::new();
        for &kind in PostingPolicy::allowed_kinds_for_amount(amount_minor) {
            let ids: Vec<i64> = accounts
                .iter()
                .filter(|acc| {
                    PostingPolicy::counter_is_eligible(
                        kind,
                        source_account_id,
                        currency_code,
                        acc.id,
                        acc.account_type,
                        acc.currency_code.as_deref(),
                        acc.archived,
                        acc.placeholder,
                    )
                })
                .map(|acc| acc.id)
                .collect();
            caps.insert(kind.as_str().to_string(), ids);
        }
        caps
    }

    fn candidate_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CandidateTransaction> {
        Ok(CandidateTransaction {
            id: r.get(0)?,
            kind: r.get(1)?,
            transaction_date: r.get(2)?,
            currency_code: r.get(3)?,
            description: r.get(4)?,
            payee_name: r.get(5)?,
        })
    }

    /// Batch form of [`Self::candidate_details`]: every eligible candidate dated on one of
    /// `dates` (exact days, so sparse pages never scan the span between them), keyed by
    /// `(transaction_date, net quantity on the account)`.
    fn candidates_for_dates(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        dates: &[&str],
    ) -> Result<HashMap<(String, i64), Vec<CandidateTransaction>>> {
        if dates.is_empty() {
            return Ok(HashMap::new());
        }
        let dates_json = serde_json::to_string(dates)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut stmt = conn
            .prepare_cached(candidate_sql!(
                ", SUM(e.quantity_minor) AS net_qty",
                "t.transaction_date IN (SELECT value FROM json_each(?3))",
                ""
            ))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, account_id, dates_json], |r| {
                Ok((Self::candidate_from_row(r)?, r.get::<_, Option<i64>>(6)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut by_key: HashMap<(String, i64), Vec<CandidateTransaction>> = HashMap::new();
        for r in rows {
            let (cand, net_qty) = r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if let Some(qty) = net_qty {
                let date = cand.transaction_date.clone();
                by_key.entry((date, qty)).or_default().push(cand);
            }
        }
        Ok(by_key)
    }

    /// Eligible candidates on `transaction_date` whose net quantity on the account equals
    /// `amount_minor`.
    fn candidate_details(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        transaction_date: &str,
        amount_minor: i64,
    ) -> Result<Vec<CandidateTransaction>> {
        let mut stmt = conn
            .prepare_cached(candidate_sql!(
                "",
                "t.transaction_date=?3",
                "HAVING SUM(e.quantity_minor)=?4"
            ))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![book_id, account_id, transaction_date, amount_minor],
                Self::candidate_from_row,
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))
    }

    fn transaction_is_compatible(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        transaction_id: i64,
        transaction_date: &str,
        amount_minor: i64,
    ) -> Result<bool> {
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1
                 FROM transactions t
                 JOIN entries e ON e.transaction_id=t.id AND e.book_id=t.book_id
                 WHERE t.id=?1 AND t.book_id=?2 AND e.account_id=?3
                   AND t.transaction_date=?4 AND t.kind <> 'REVERSAL'
                   AND NOT EXISTS (
                       SELECT 1 FROM transactions r
                       WHERE r.book_id=t.book_id AND r.reverses_transaction_id=t.id
                   )
                 GROUP BY t.id HAVING SUM(e.quantity_minor)=?5
                 LIMIT 1",
                params![
                    transaction_id,
                    book_id,
                    account_id,
                    transaction_date,
                    amount_minor
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(found.is_some())
    }

    fn require_batch(conn: &Connection, book_id: i64, batch_id: i64) -> Result<(i64, String)> {
        conn.query_row(
            "SELECT account_id, source_name FROM import_batches WHERE id=?1 AND book_id=?2",
            params![batch_id, book_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
        .ok_or_else(|| FinanceError::Reconciliation("unknown import batch".to_string()))
    }

    fn require_row(
        conn: &Connection,
        book_id: i64,
        row_id: i64,
    ) -> Result<(StoredImportRow, i64, String)> {
        let row = conn
            .query_row(
                "SELECT batch_id, transaction_date, amount_minor, currency_code,
                        description, external_id, review_state
                 FROM import_rows WHERE id=?1 AND book_id=?2",
                params![row_id, book_id],
                |r| {
                    Ok(StoredImportRow {
                        batch_id: r.get(0)?,
                        transaction_date: r.get(1)?,
                        amount_minor: r.get(2)?,
                        currency_code: r.get(3)?,
                        description: r.get(4)?,
                        external_id: r.get(5)?,
                        review_state: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .ok_or_else(|| FinanceError::Reconciliation("unknown import row".to_string()))?;
        let (acc_id, source) = Self::require_batch(conn, book_id, row.batch_id)?;
        Ok((row, acc_id, source))
    }

    fn insert_link(
        conn: &Connection,
        book_id: i64,
        account_id: i64,
        source_name: &str,
        external_id: &str,
        transaction_id: i64,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO reconciliation_links(
                book_id, account_id, source_name, external_id, transaction_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))",
            params![
                book_id,
                account_id,
                source_name,
                external_id,
                transaction_id
            ],
        )
        .map_err(|_| {
            FinanceError::ReconciliationAmbiguous(
                "reconciliation identity is already linked".to_string(),
            )
        })?;
        Ok(())
    }

    fn sniff_delimiter(text: &str) -> u8 {
        let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let candidates = *b",;\t";
        let mut best = b',';
        let mut best_count = 0usize;
        for delim in candidates {
            let mut in_quotes = false;
            let mut count = 0usize;
            for b in first_line.bytes() {
                if b == b'"' {
                    in_quotes = !in_quotes;
                } else if !in_quotes && b == delim {
                    count += 1;
                }
            }
            if count > best_count {
                best_count = count;
                best = delim;
            }
        }
        best
    }

    fn parse_csv(text: &str) -> Result<Vec<RawCsvRow>> {
        let clean = text.trim_start_matches('\u{feff}');
        let delimiter = Self::sniff_delimiter(clean);
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .has_headers(true)
            .from_reader(clean.as_bytes());

        let header_rec = reader
            .headers()
            .map_err(|e| FinanceError::Reconciliation(format!("invalid CSV structure: {e}")))?
            .clone();
        if header_rec.is_empty() {
            return Err(FinanceError::Reconciliation(
                "CSV header is missing".to_string(),
            ));
        }

        let headers: Vec<(String, String, usize)> = header_rec
            .iter()
            .enumerate()
            .map(|(idx, name)| (Self::normalize_header(name), name.to_string(), idx))
            .collect();
        let mut seen_norm = HashSet::new();
        for (norm, _, _) in &headers {
            if !seen_norm.insert(norm.clone()) {
                return Err(FinanceError::ReconciliationAmbiguous(
                    "CSV contains duplicate normalized headers".to_string(),
                ));
            }
        }

        let date_idx =
            Self::find_header(&headers, DATE_HEADERS, Some("date"))?.ok_or_else(|| {
                FinanceError::Reconciliation("missing required date column".to_string())
            })?;
        let amount_idx =
            Self::find_header(&headers, AMOUNT_HEADERS, Some("amount"))?.ok_or_else(|| {
                FinanceError::Reconciliation("missing required amount column".to_string())
            })?;
        let currency_idx = Self::find_header(&headers, CURRENCY_HEADERS, None)?;
        let desc_idx = Self::find_header(&headers, DESCRIPTION_HEADERS, None)?;
        let ext_idx = Self::find_header(&headers, EXTERNAL_ID_HEADERS, None)?;
        let expected_cols = headers.len();

        let mut result = Vec::new();
        let mut line_num = 1i64;
        for rec_res in reader.records() {
            line_num += 1;
            let rec = rec_res
                .map_err(|e| FinanceError::Reconciliation(format!("invalid CSV structure: {e}")))?;
            if rec.iter().all(|v| v.trim().is_empty()) {
                continue;
            }
            if rec.len() != expected_cols {
                return Err(FinanceError::Reconciliation(format!(
                    "row {line_num}: column count does not match header"
                )));
            }
            result.push(RawCsvRow {
                line: line_num,
                date: rec.get(date_idx).unwrap_or("").trim().to_string(),
                amount: rec.get(amount_idx).unwrap_or("").trim().to_string(),
                currency: currency_idx
                    .and_then(|i| rec.get(i))
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                description: desc_idx
                    .and_then(|i| rec.get(i))
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                external_id: ext_idx
                    .and_then(|i| rec.get(i))
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            });
            if result.len() > MAX_CSV_ROWS {
                return Err(FinanceError::Reconciliation(
                    "CSV import is limited to 10000 rows".to_string(),
                ));
            }
        }
        Ok(result)
    }

    fn normalize_header(value: &str) -> String {
        value
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect()
    }

    fn find_header(
        headers: &[(String, String, usize)],
        aliases: &[&str],
        required: Option<&str>,
    ) -> Result<Option<usize>> {
        let matches: Vec<(&str, usize)> = headers
            .iter()
            .filter(|(norm, _, _)| aliases.contains(&norm.as_str()))
            .map(|(_, orig, idx)| (orig.as_str(), *idx))
            .collect();
        if matches.len() > 1 {
            let label = required.unwrap_or("optional field");
            let names: Vec<&str> = matches.iter().map(|(n, _)| *n).collect();
            return Err(FinanceError::ReconciliationAmbiguous(format!(
                "CSV has multiple candidate columns for {label}: {}",
                names.join(", ")
            )));
        }
        if let Some(&(_, idx)) = matches.first() {
            return Ok(Some(idx));
        }
        if let Some(req) = required {
            return Err(FinanceError::Reconciliation(format!(
                "CSV column not found: {req}"
            )));
        }
        Ok(None)
    }

    fn parse_date(value: &str, row_number: i64) -> Result<String> {
        let raw = value.trim();
        if let Ok(d) = parse_iso_date(raw) {
            return Ok(d.format("%Y-%m-%d").to_string());
        }
        for sep in ['/', '-'] {
            let parts: Vec<&str> = raw.split(sep).map(str::trim).collect();
            if parts.len() != 3 || parts[2].len() != 4 {
                continue;
            }
            if let (Ok(day), Ok(month), Ok(year)) = (
                parts[0].parse::<u32>(),
                parts[1].parse::<u32>(),
                parts[2].parse::<i32>(),
            ) && let Some(d) = NaiveDate::from_ymd_opt(year, month, day)
            {
                return Ok(d.format("%Y-%m-%d").to_string());
            }
        }
        Err(FinanceError::Reconciliation(format!(
            "row {row_number}: invalid date (use YYYY-MM-DD or DD/MM/YYYY)"
        )))
    }

    fn normalize_source(value: &str) -> Result<String> {
        let norm = normalize_text_nfkc(value);
        if norm.is_empty() {
            return Err(FinanceError::Reconciliation(
                "source_name is required".to_string(),
            ));
        }
        Ok(norm)
    }

    pub fn fingerprint(
        account_id: i64,
        transaction_date: &str,
        amount_minor: i64,
        currency_code: &str,
        description: &str,
    ) -> String {
        let norm_desc = normalize_text_nfkc(description);
        let payload =
            format!("{account_id}|{transaction_date}|{amount_minor}|{currency_code}|{norm_desc}");
        let digest = Sha256::digest(payload.as_bytes());
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }
}

struct StoredImportRow {
    batch_id: i64,
    transaction_date: String,
    amount_minor: i64,
    currency_code: String,
    description: String,
    external_id: Option<String>,
    review_state: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_setup::{AccountSetupService, CreateBalanceAccountInput};
    use crate::book::BookService;
    use crate::category::CategoryService;

    /// The batch candidate map must agree with the per-row query for every `(date, amount)`
    /// key, including ties, multi-candidate keys, reversed and already-matched transactions.
    #[test]
    fn batch_candidates_match_per_row_candidates() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut db = Database::new(dir.path().join("finance.db"));
        db.open().unwrap();
        db.migrate().unwrap();
        let book_id = BookService::create_personal_book(&db, "User", "Book", "EUR")
            .unwrap()
            .id;
        let bank = AccountSetupService::create_balance_account(
            &db,
            CreateBalanceAccountInput {
                book_id,
                account_type: "ASSET",
                name: "Bank",
                currency_code: "EUR",
                tracking_start_date: "2026-01-01",
                tracking_start_time: None,
                placeholder: false,
                opening_balance_minor: Some(1_000_000),
                opening_balance_direction: Some("POSITIVE"),
            },
        )
        .unwrap();
        let food =
            CategoryService::create_category(&db, book_id, "EXPENSE", "Food", None, false).unwrap();
        let conn = db.connection().unwrap();
        let mut ids = Vec::new();
        for i in 0..24_i64 {
            let date = format!("2026-03-{:02}", 1 + i % 4);
            let tx = LedgerService::create_expense_on(
                conn,
                book_id,
                bank.id,
                food.id,
                500 + (i % 3) * 100,
                "EUR",
                &date,
                None,
                &format!("Spesa {i}"),
            )
            .unwrap();
            ids.push(tx.id);
        }
        LedgerService::create_reversal(&db, book_id, ids[0], "2026-03-01", None).unwrap();
        let csv = "date,amount,description\n2026-03-02,-6.00,Row A\n2026-03-03,-7.00,Row B\n";
        let res = ReconciliationService::import_csv(
            &db,
            book_id,
            bank.id,
            "Bank",
            csv,
            "ASSISTED_REVIEW",
        )
        .unwrap();
        let rows = ReconciliationService::batch_rows(&db, book_id, res.batch_id, 0, None).unwrap();
        let matchable = rows
            .iter()
            .find(|r| r.candidates.len() == 1)
            .or_else(|| rows.iter().find(|r| !r.candidates.is_empty()))
            .unwrap();
        ReconciliationService::link_existing(
            &db,
            book_id,
            matchable.id,
            matchable.candidates[0].id,
        )
        .unwrap();

        let batch = ReconciliationService::candidates_for_dates(
            conn,
            book_id,
            bank.id,
            &["2026-03-01", "2026-03-02", "2026-03-04"],
        )
        .unwrap();
        let (mut checked, mut skipped) = (0, 0);
        for day in 1..=4 {
            let date = format!("2026-03-{day:02}");
            for amount in [-500_i64, -600, -700, -800, 1_000_000] {
                let single =
                    ReconciliationService::candidate_details(conn, book_id, bank.id, &date, amount)
                        .unwrap();
                let from_batch = batch
                    .get(&(date.clone(), amount))
                    .cloned()
                    .unwrap_or_default();
                if day == 3 {
                    // Days outside the requested set are never loaded, even inside the span.
                    assert!(from_batch.is_empty(), "date {date} was not requested");
                    skipped += single.len();
                    continue;
                }
                assert_eq!(single, from_batch, "date {date} amount {amount}");
                checked += single.len();
            }
        }
        assert!(checked > 10, "fixture must exercise multi-candidate keys");
        assert!(
            skipped > 0,
            "the unrequested day must have candidates to exclude"
        );
        let all_ids: Vec<i64> = batch.values().flatten().map(|c| c.id).collect();
        assert!(
            !all_ids.contains(&ids[0]),
            "reversed transaction is not a candidate"
        );
        assert!(
            !all_ids.contains(&matchable.candidates[0].id),
            "already matched transaction is not a candidate"
        );
    }
}
