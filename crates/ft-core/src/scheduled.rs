//! Canonical recurring scheduled transaction templates, projections and posting (`core/scheduled_transaction_service.py`).

use chrono::{Datelike, Duration, Local, NaiveDate};
use ft_domain::{
    FinanceError, PostingKind, PostingPolicy, Result, TrackingBoundaryPolicy,
    TrackingBoundaryStatus, parse_iso_date, shift_months,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::account::{Account, AccountService};
use crate::database::Database;
use crate::ledger::LedgerService;
use crate::payee::PayeeService;

const FREQUENCIES: [&str; 4] = ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"];
const MAX_PROJECTION_ADVANCES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTransaction {
    pub id: i64,
    pub book_id: i64,
    pub kind: PostingKind,
    pub source_account_id: i64,
    pub counter_account_id: i64,
    pub amount_minor: i64,
    pub currency_code: String,
    pub frequency: String,
    pub interval: i64,
    pub start_date: String,
    pub next_due_date: String,
    pub end_date: Option<String>,
    pub description: String,
    pub payee_id: Option<i64>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedOccurrence {
    pub schedule_id: i64,
    pub due_date: String,
    pub kind: PostingKind,
    pub source_account_id: i64,
    pub counter_account_id: i64,
    pub amount_minor: i64,
    pub currency: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedOccurrence {
    pub schedule_id: i64,
    pub due_date: String,
    pub transaction_id: i64,
    pub already_posted: bool,
}

#[derive(Debug, Clone)]
pub struct CreateScheduleInput<'a> {
    pub book_id: i64,
    pub kind: &'a str,
    pub source_account_id: i64,
    pub counter_account_id: i64,
    pub amount_minor: i64,
    pub frequency: &'a str,
    pub interval: i64,
    pub start_date: &'a str,
    pub end_date: Option<&'a str>,
    pub description: &'a str,
    pub payee_id: Option<i64>,
}

pub struct ScheduledTransactionService;

impl ScheduledTransactionService {
    pub fn create_schedule(
        db: &Database,
        input: CreateScheduleInput<'_>,
    ) -> Result<ScheduledTransaction> {
        let kind = PostingPolicy::normalize_kind(input.kind).map_err(|_| {
            FinanceError::ScheduledTransaction(
                "kind must be EXPENSE, INCOME, REFUND or TRANSFER".to_string(),
            )
        })?;
        let freq = Self::normalize_frequency(input.frequency)?;
        if !(1..=365).contains(&input.interval) {
            return Err(FinanceError::ScheduledTransaction(
                "interval must be between 1 and 365".to_string(),
            ));
        }
        if input.amount_minor <= 0 {
            return Err(FinanceError::ScheduledTransaction(
                "amount_minor must be a positive integer".to_string(),
            ));
        }
        let start = Self::parse_date(input.start_date, "start_date")?;
        let end = match input.end_date.map(str::trim).filter(|s| !s.is_empty()) {
            Some(e) => Some(Self::parse_date(e, "end_date")?),
            None => None,
        };
        if let Some(e) = end
            && e < start
        {
            return Err(FinanceError::ScheduledTransaction(
                "end_date cannot precede start_date".to_string(),
            ));
        }

        let source = AccountService::get_account(db, input.book_id, input.source_account_id)?;
        let counter = AccountService::get_account(db, input.book_id, input.counter_account_id)?;
        Self::validate_accounts(kind, &source, &counter)?;
        let source_ccy = source.currency_code.as_deref().ok_or_else(|| {
            FinanceError::ScheduledTransaction("source account has no native currency".to_string())
        })?;

        let start_str = start.format("%Y-%m-%d").to_string();
        let balance_accounts: Vec<&Account> = if kind == PostingKind::Transfer {
            vec![&source, &counter]
        } else {
            vec![&source]
        };
        for acc in balance_accounts {
            let tsd = acc.tracking_start_date.as_deref().ok_or_else(|| {
                FinanceError::ScheduledTransaction("missing tracking_start_date".to_string())
            })?;
            let res = TrackingBoundaryPolicy::classify(
                tsd,
                acc.tracking_start_time.as_deref(),
                &start_str,
                None,
                false,
            )?;
            if res.status != TrackingBoundaryStatus::Valid {
                return Err(FinanceError::ScheduledTransaction(format!(
                    "scheduled start_date must be after account {} tracking boundary",
                    acc.id
                )));
            }
        }

        if let Some(pid) = input.payee_id {
            let payee = PayeeService::get_payee(db, input.book_id, pid)?;
            if payee.archived {
                return Err(FinanceError::ScheduledTransaction(
                    "payee must be active".to_string(),
                ));
            }
        }

        let end_str = end.map(|e| e.format("%Y-%m-%d").to_string());
        let sched_id = db.with_tx(|conn| {
            conn.execute(
                "INSERT INTO scheduled_transactions(
                    book_id, kind, source_account_id, counter_account_id,
                    amount_minor, currency_code, frequency, interval_count,
                    start_date, next_due_date, end_date, description, payee_id,
                    active, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1,
                           datetime('now'), datetime('now'))",
                params![
                    input.book_id,
                    kind.as_str(),
                    source.id,
                    counter.id,
                    input.amount_minor,
                    source_ccy,
                    freq,
                    input.interval,
                    start_str,
                    start_str,
                    end_str,
                    input.description.trim(),
                    input.payee_id,
                ],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(conn.last_insert_rowid())
        })?;
        Self::get_schedule(db, input.book_id, sched_id)
    }

    pub fn get_schedule(
        db: &Database,
        book_id: i64,
        schedule_id: i64,
    ) -> Result<ScheduledTransaction> {
        Self::get_schedule_on(db.connection()?, book_id, schedule_id)
    }

    fn get_schedule_on(
        conn: &Connection,
        book_id: i64,
        schedule_id: i64,
    ) -> Result<ScheduledTransaction> {
        conn.query_row(
            "SELECT id, book_id, kind, source_account_id, counter_account_id,
                    amount_minor, currency_code, frequency, interval_count,
                    start_date, next_due_date, end_date, description, payee_id, active
             FROM scheduled_transactions WHERE id=?1 AND book_id=?2",
            params![schedule_id, book_id],
            Self::row_to_schedule,
        )
        .optional()
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
        .ok_or_else(|| {
            FinanceError::ScheduledTransaction("unknown scheduled transaction".to_string())
        })
    }

    pub fn list_schedules(
        db: &Database,
        book_id: i64,
        include_inactive: bool,
    ) -> Result<Vec<ScheduledTransaction>> {
        let sql = if include_inactive {
            "SELECT id, book_id, kind, source_account_id, counter_account_id,
                    amount_minor, currency_code, frequency, interval_count,
                    start_date, next_due_date, end_date, description, payee_id, active
             FROM scheduled_transactions WHERE book_id=?1 ORDER BY next_due_date, id"
        } else {
            "SELECT id, book_id, kind, source_account_id, counter_account_id,
                    amount_minor, currency_code, frequency, interval_count,
                    start_date, next_due_date, end_date, description, payee_id, active
             FROM scheduled_transactions WHERE book_id=?1 AND active=1 ORDER BY next_due_date, id"
        };
        let mut stmt = db
            .connection()?
            .prepare(sql)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map([book_id], Self::row_to_schedule)
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn project_occurrences(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        max_occurrences: usize,
    ) -> Result<Vec<ProjectedOccurrence>> {
        let start = Self::parse_date(start_date, "start_date")?;
        let end = Self::parse_date(end_date, "end_date")?;
        if end < start {
            return Err(FinanceError::ScheduledTransaction(
                "end_date cannot precede start_date".to_string(),
            ));
        }
        if !(1..=10_000).contains(&max_occurrences) {
            return Err(FinanceError::ScheduledTransaction(
                "max_occurrences must be between 1 and 10000".to_string(),
            ));
        }

        let mut projected = Vec::new();
        for sched in Self::list_schedules(db, book_id, false)? {
            if !sched.active {
                continue;
            }
            Self::materializable_accounts_on(db.connection()?, &sched)?;
            let mut current = Self::parse_date(&sched.next_due_date, "next_due_date")?;
            let sched_end = match sched.end_date.as_deref() {
                Some(e) => Some(Self::parse_date(e, "end_date")?),
                None => None,
            };
            let mut advances = 0usize;
            while current < start && sched_end.is_none_or(|se| current <= se) {
                advances += 1;
                if advances > MAX_PROJECTION_ADVANCES {
                    return Err(FinanceError::ScheduledTransaction(
                        "projection advance limit reached".to_string(),
                    ));
                }
                current =
                    Self::advance(current, &sched.frequency, sched.interval, &sched.start_date)?;
            }
            while current <= end && sched_end.is_none_or(|se| current <= se) {
                if projected.len() >= max_occurrences {
                    return Err(FinanceError::ScheduledTransaction(
                        "projected occurrence limit reached".to_string(),
                    ));
                }
                projected.push(ProjectedOccurrence {
                    schedule_id: sched.id,
                    due_date: current.format("%Y-%m-%d").to_string(),
                    kind: sched.kind,
                    source_account_id: sched.source_account_id,
                    counter_account_id: sched.counter_account_id,
                    amount_minor: sched.amount_minor,
                    currency: sched.currency_code.clone(),
                    description: sched.description.clone(),
                });
                current =
                    Self::advance(current, &sched.frequency, sched.interval, &sched.start_date)?;
            }
        }
        projected.sort_by(|a, b| {
            a.due_date
                .cmp(&b.due_date)
                .then_with(|| a.schedule_id.cmp(&b.schedule_id))
        });
        Ok(projected)
    }

    pub fn set_active(
        db: &Database,
        book_id: i64,
        schedule_id: i64,
        active: bool,
    ) -> Result<ScheduledTransaction> {
        let sched = Self::get_schedule(db, book_id, schedule_id)?;
        if active {
            if let Some(ref e) = sched.end_date
                && Self::parse_date(&sched.next_due_date, "next_due_date")?
                    > Self::parse_date(e, "end_date")?
            {
                return Err(FinanceError::ScheduledTransaction(
                    "completed schedule cannot be reactivated".to_string(),
                ));
            }
            Self::materializable_accounts_on(db.connection()?, &sched)?;
        }
        db.with_tx(|conn| {
            conn.execute(
                "UPDATE scheduled_transactions SET active=?1, updated_at=datetime('now') WHERE id=?2 AND book_id=?3",
                params![i64::from(active), schedule_id, book_id],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Self::get_schedule(db, book_id, schedule_id)
    }

    pub fn post_due(
        db: &Database,
        book_id: i64,
        as_of_date: &str,
        schedule_id: Option<i64>,
        max_occurrences: usize,
        today_override: Option<NaiveDate>,
    ) -> Result<Vec<PostedOccurrence>> {
        let as_of = Self::parse_date(as_of_date, "as_of_date")?;
        let today = today_override.unwrap_or_else(|| Local::now().date_naive());
        if as_of > today {
            return Err(FinanceError::ScheduledTransaction(
                "scheduled occurrences can be posted only up to today".to_string(),
            ));
        }
        if !(1..=10_000).contains(&max_occurrences) {
            return Err(FinanceError::ScheduledTransaction(
                "max_occurrences must be between 1 and 10000".to_string(),
            ));
        }
        let schedules = match schedule_id {
            Some(sid) => vec![Self::get_schedule(db, book_id, sid)?],
            None => Self::list_schedules(db, book_id, false)?,
        };
        let mut due_count = 0usize;
        for s in &schedules {
            if s.active {
                due_count += Self::count_due(s, as_of)?;
            }
        }
        if due_count > max_occurrences {
            return Err(FinanceError::ScheduledTransaction(
                "due occurrence limit reached".to_string(),
            ));
        }

        let mut posted = Vec::new();
        db.with_tx(|conn| {
            for mut sched in schedules {
                if !sched.active {
                    continue;
                }
                let mut current = Self::parse_date(&sched.next_due_date, "next_due_date")?;
                let end = match sched.end_date.as_deref() {
                    Some(e) => Some(Self::parse_date(e, "end_date")?),
                    None => None,
                };
                while current <= as_of && end.is_none_or(|e| current <= e) {
                    posted.push(Self::post_occurrence_on(conn, &sched, current)?);
                    sched = Self::get_schedule_on(conn, book_id, sched.id)?;
                    current = Self::parse_date(&sched.next_due_date, "next_due_date")?;
                    if !sched.active {
                        break;
                    }
                }
            }
            Ok(())
        })?;
        Ok(posted)
    }

    fn count_due(sched: &ScheduledTransaction, as_of: NaiveDate) -> Result<usize> {
        let mut current = Self::parse_date(&sched.next_due_date, "next_due_date")?;
        let end = match sched.end_date.as_deref() {
            Some(e) => Some(Self::parse_date(e, "end_date")?),
            None => None,
        };
        let mut count = 0usize;
        while current <= as_of && end.is_none_or(|e| current <= e) {
            count += 1;
            if count > 10_000 {
                return Ok(count);
            }
            current = Self::advance(current, &sched.frequency, sched.interval, &sched.start_date)?;
        }
        Ok(count)
    }

    fn post_occurrence_on(
        conn: &Connection,
        sched: &ScheduledTransaction,
        due: NaiveDate,
    ) -> Result<PostedOccurrence> {
        let due_str = due.format("%Y-%m-%d").to_string();
        let existing: Option<i64> = conn
            .query_row(
                "SELECT transaction_id FROM scheduled_occurrences WHERE schedule_id=?1 AND due_date=?2",
                params![sched.id, due_str],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(tx_id) = existing {
            let next_due = Self::advance(due, &sched.frequency, sched.interval, &sched.start_date)?;
            Self::advance_schedule_on(conn, sched, next_due)?;
            return Ok(PostedOccurrence {
                schedule_id: sched.id,
                due_date: due_str,
                transaction_id: tx_id,
                already_posted: true,
            });
        }

        let (source, counter) = Self::materializable_accounts_on(conn, sched)?;
        let next_due = Self::advance(due, &sched.frequency, sched.interval, &sched.start_date)?;

        let tx = match sched.kind {
            PostingKind::Expense => LedgerService::create_expense_on(
                conn,
                sched.book_id,
                source.id,
                counter.id,
                sched.amount_minor,
                &sched.currency_code,
                &due_str,
                None,
                &sched.description,
            )?,
            PostingKind::Income => LedgerService::create_income_on(
                conn,
                sched.book_id,
                source.id,
                counter.id,
                sched.amount_minor,
                &sched.currency_code,
                &due_str,
                None,
                &sched.description,
            )?,
            PostingKind::Refund => LedgerService::create_refund_on(
                conn,
                sched.book_id,
                source.id,
                counter.id,
                sched.amount_minor,
                &sched.currency_code,
                &due_str,
                None,
                &sched.description,
            )?,
            PostingKind::Transfer => LedgerService::create_transfer_on(
                conn,
                sched.book_id,
                source.id,
                counter.id,
                sched.amount_minor,
                &sched.currency_code,
                &due_str,
                None,
                &sched.description,
            )?,
        };

        if let Some(pid) = sched.payee_id {
            PayeeService::assign_transaction_on(conn, sched.book_id, tx.id, Some(pid))?;
        }
        conn.execute(
            "INSERT INTO scheduled_occurrences(
                schedule_id, book_id, due_date, transaction_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, datetime('now'))",
            params![sched.id, sched.book_id, due_str, tx.id],
        )
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Self::advance_schedule_on(conn, sched, next_due)?;
        Ok(PostedOccurrence {
            schedule_id: sched.id,
            due_date: due_str,
            transaction_id: tx.id,
            already_posted: false,
        })
    }

    fn materializable_accounts_on(
        conn: &Connection,
        sched: &ScheduledTransaction,
    ) -> Result<(Account, Account)> {
        let source = AccountService::get_account_on(conn, sched.book_id, sched.source_account_id)?;
        let counter =
            AccountService::get_account_on(conn, sched.book_id, sched.counter_account_id)?;
        Self::validate_accounts(sched.kind, &source, &counter)?;
        if source.currency_code.as_deref() != Some(sched.currency_code.as_str()) {
            return Err(FinanceError::ScheduledTransaction(
                "source account currency changed".to_string(),
            ));
        }
        if let Some(pid) = sched.payee_id {
            let payee = PayeeService::get_payee_on(conn, sched.book_id, pid)?;
            if payee.archived {
                return Err(FinanceError::ScheduledTransaction(
                    "scheduled payee must be active".to_string(),
                ));
            }
        }
        Ok((source, counter))
    }

    fn advance_schedule_on(
        conn: &Connection,
        sched: &ScheduledTransaction,
        next_due: NaiveDate,
    ) -> Result<()> {
        let active = match sched.end_date.as_deref() {
            Some(e) if next_due > Self::parse_date(e, "end_date")? => 0i64,
            _ => 1i64,
        };
        conn.execute(
            "UPDATE scheduled_transactions
             SET next_due_date=?1, active=?2, updated_at=datetime('now')
             WHERE id=?3 AND book_id=?4",
            params![
                next_due.format("%Y-%m-%d").to_string(),
                active,
                sched.id,
                sched.book_id
            ],
        )
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(())
    }

    fn advance(
        current: NaiveDate,
        frequency: &str,
        interval: i64,
        anchor_date: &str,
    ) -> Result<NaiveDate> {
        match frequency {
            "DAILY" => Ok(current + Duration::days(interval)),
            "WEEKLY" => Ok(current + Duration::weeks(interval)),
            "MONTHLY" => {
                let anchor = Self::parse_date(anchor_date, "start_date")?;
                Ok(shift_months(current, interval as i32, anchor.day()))
            }
            "YEARLY" => {
                let anchor = Self::parse_date(anchor_date, "start_date")?;
                let base = NaiveDate::from_ymd_opt(current.year(), anchor.month(), 1).ok_or_else(
                    || FinanceError::ScheduledTransaction("invalid date".to_string()),
                )?;
                Ok(shift_months(base, (12 * interval) as i32, anchor.day()))
            }
            _ => Err(FinanceError::ScheduledTransaction(
                "frequency must be DAILY, WEEKLY, MONTHLY or YEARLY".to_string(),
            )),
        }
    }

    fn parse_date(value: &str, field: &str) -> Result<NaiveDate> {
        parse_iso_date(value)
            .map_err(|_| FinanceError::ScheduledTransaction(format!("invalid {field}")))
    }

    fn normalize_frequency(value: &str) -> Result<String> {
        let up = value.trim().to_ascii_uppercase();
        if !FREQUENCIES.contains(&up.as_str()) {
            return Err(FinanceError::ScheduledTransaction(
                "frequency must be DAILY, WEEKLY, MONTHLY or YEARLY".to_string(),
            ));
        }
        Ok(up)
    }

    fn validate_accounts(kind: PostingKind, source: &Account, counter: &Account) -> Result<()> {
        if source.archived || source.placeholder {
            return Err(FinanceError::ScheduledTransaction(
                "scheduled source account must be active and selectable".to_string(),
            ));
        }
        let Some(ccy) = source.currency_code.as_deref() else {
            return Err(FinanceError::ScheduledTransaction(
                "source must be a balance account".to_string(),
            ));
        };
        if !source.account_type.is_balance() {
            return Err(FinanceError::ScheduledTransaction(
                "source must be a balance account".to_string(),
            ));
        }
        if !PostingPolicy::counter_is_eligible(
            kind,
            source.id,
            ccy,
            counter.id,
            counter.account_type,
            counter.currency_code.as_deref(),
            counter.archived,
            counter.placeholder,
        ) {
            return Err(FinanceError::ScheduledTransaction(
                "counter account is not eligible for this posting kind".to_string(),
            ));
        }
        Ok(())
    }

    fn row_to_schedule(row: &Row<'_>) -> rusqlite::Result<ScheduledTransaction> {
        let kind_s: String = row.get(2)?;
        let kind = PostingKind::parse(&kind_s).unwrap_or(PostingKind::Expense);
        Ok(ScheduledTransaction {
            id: row.get(0)?,
            book_id: row.get(1)?,
            kind,
            source_account_id: row.get(3)?,
            counter_account_id: row.get(4)?,
            amount_minor: row.get(5)?,
            currency_code: row.get(6)?,
            frequency: row.get(7)?,
            interval: row.get(8)?,
            start_date: row.get(9)?,
            next_due_date: row.get(10)?,
            end_date: row.get(11)?,
            description: row.get(12)?,
            payee_id: row.get(13)?,
            active: row.get::<_, i64>(14)? != 0,
        })
    }
}
