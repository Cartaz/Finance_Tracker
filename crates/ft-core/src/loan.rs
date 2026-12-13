//! Loan contracts, variable-rate history, amortization plans and payments (`core/loan_service.py`).
//!
//! Never persists a parallel outstanding balance: outstanding principal is always
//! derived from `-native_balance(liability_account_id)`.

use std::collections::HashSet;

use chrono::{Datelike, NaiveDate};
use ft_domain::{
    AccountType, AmortizationPolicy, AmortizationType, FinanceError, MAX_ANNUAL_RATE_BPS,
    PolicyCompatibility, RateType, RecastStrategy, Result, TrackingBoundaryPolicy,
    TrackingBoundaryStatus, parse_iso_date, shift_months,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::account::{Account, AccountService};
use crate::database::Database;
use crate::ledger::{EntryDraft, LedgerService, TransactionDraft, TransactionRecord};

const MAX_TERM_MONTHS: u32 = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanRecord {
    pub id: i64,
    pub book_id: i64,
    pub name: String,
    pub liability_account_id: i64,
    pub payment_account_id: i64,
    pub interest_expense_account_id: i64,
    pub currency_code: String,
    pub original_principal_minor: i64,
    pub annual_rate_bps: i64,
    pub term_months: u32,
    pub first_due_date: String,
    pub origination_transaction_id: Option<i64>,
    pub rate_type: RateType,
    pub amortization_type: AmortizationType,
    pub recast_strategy: RecastStrategy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanTargetCapability {
    pub liability_account_id: i64,
    pub name: String,
    pub currency: String,
    pub native_balance_minor: i64,
    pub allowed_modes: Vec<String>,
    pub payment_account_ids: Vec<i64>,
    pub funding_account_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanInterestAccount {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanCreationCapabilities {
    pub targets: Vec<LoanTargetCapability>,
    pub interest_expense_accounts: Vec<LoanInterestAccount>,
    pub rate_types: Vec<RateType>,
    pub amortization_types: Vec<AmortizationType>,
    pub recast_strategies: Vec<RecastStrategy>,
    pub policy_combinations: Vec<PolicyCompatibility>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanStatus {
    pub id: i64,
    pub name: String,
    pub currency: String,
    pub liability_account_id: i64,
    pub payment_account_id: i64,
    pub interest_expense_account_id: i64,
    pub original_principal_minor: i64,
    pub outstanding_principal_minor: i64,
    pub annual_rate_bps: i64,
    pub current_annual_rate_bps: Option<i64>,
    pub rate_type: RateType,
    pub rate_policy: String,
    pub amortization_type: AmortizationType,
    pub recast_strategy: RecastStrategy,
    pub term_months: u32,
    pub fixed_payment_minor: i64,
    pub next_payment_minor: i64,
    pub paid_installments: u32,
    pub last_installment_number: u32,
    pub remaining_installments: u32,
    pub first_due_date: String,
    pub next_due_date: Option<String>,
    pub closed: bool,
    pub origination_transaction_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmortizationRow {
    pub installment_number: u32,
    pub due_date: String,
    pub annual_rate_bps: i64,
    pub principal_minor: i64,
    pub interest_minor: i64,
    pub payment_minor: i64,
    pub remaining_principal_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmortizationPlan {
    pub loan_id: i64,
    pub currency: String,
    pub rate_type: RateType,
    pub rate_policy: String,
    pub amortization_type: AmortizationType,
    pub recast_strategy: RecastStrategy,
    pub plan_basis: String,
    pub rows: Vec<AmortizationRow>,
    pub total_interest_minor: i64,
    pub total_paid_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanPaymentRecord {
    pub installment_number: u32,
    pub due_date: String,
    pub principal_minor: i64,
    pub interest_minor: i64,
    pub payment_minor: i64,
    pub annual_rate_bps: i64,
    pub payment_kind: String,
    pub recast_strategy: Option<String>,
    pub transaction_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoanRateRevision {
    pub effective_date: String,
    pub annual_rate_bps: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedLoanPayment {
    pub loan_id: i64,
    pub installment_number: u32,
    pub due_date: String,
    pub amount_minor: i64,
    pub principal_minor: i64,
    pub interest_minor: i64,
    pub annual_rate_bps: i64,
    pub currency: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedLoanPayment {
    pub loan_id: i64,
    pub installment_number: u32,
    pub due_date: String,
    pub principal_minor: i64,
    pub interest_minor: i64,
    pub payment_minor: i64,
    pub annual_rate_bps: i64,
    pub payment_kind: String,
    pub recast_strategy: Option<String>,
    pub transaction_id: i64,
    pub status: LoanStatus,
}

#[derive(Debug, Clone)]
pub struct CreateLoanInput<'a> {
    pub book_id: i64,
    pub name: &'a str,
    pub liability_account_id: i64,
    pub payment_account_id: i64,
    pub interest_expense_account_id: i64,
    pub annual_rate_bps: i64,
    pub term_months: u32,
    pub first_due_date: &'a str,
    pub mode: &'a str,
    pub principal_minor: Option<i64>,
    pub funding_account_id: Option<i64>,
    pub start_date: Option<&'a str>,
    pub rate_type: &'a str,
    pub amortization_type: &'a str,
    pub recast_strategy: &'a str,
}

pub struct LoanService;

impl LoanService {
    pub fn creation_capabilities(db: &Database, book_id: i64) -> Result<LoanCreationCapabilities> {
        let accounts = AccountService::list_accounts(db, book_id, false)?;
        let conn = db.connection()?;
        let mut stmt = conn
            .prepare("SELECT liability_account_id FROM loans WHERE book_id=?1")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let linked: HashSet<i64> = stmt
            .query_map([book_id], |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<HashSet<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        drop(stmt);

        // Batch native balances for active unlinked liability accounts in one query (avoids N queries).
        let mut bal_stmt = conn
            .prepare(
                "SELECT a.id, COALESCE((
                     SELECT SUM(e.quantity_minor)
                     FROM entries e
                     WHERE e.book_id = a.book_id AND e.account_id = a.id
                 ), 0)
                 FROM accounts a
                 WHERE a.book_id = ?1 AND a.type = 'LIABILITY' AND a.placeholder = 0 AND a.archived = 0",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut liability_balances: std::collections::HashMap<i64, i64> =
            std::collections::HashMap::new();
        let brows = bal_stmt
            .query_map([book_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        for row in brows {
            let (aid, bal) = row.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            liability_balances.insert(aid, bal);
        }
        drop(bal_stmt);

        let interest_accounts: Vec<LoanInterestAccount> = accounts
            .iter()
            .filter(|a| a.account_type == AccountType::Expense && !a.placeholder && !a.archived)
            .map(|a| LoanInterestAccount {
                id: a.id,
                name: a.name.clone(),
            })
            .collect();

        let mut targets = Vec::new();
        for liab in &accounts {
            if liab.account_type != AccountType::Liability
                || liab.placeholder
                || liab.archived
                || linked.contains(&liab.id)
            {
                continue;
            }
            let Some(ref ccy) = liab.currency_code else {
                continue;
            };
            let native = *liability_balances.get(&liab.id).unwrap_or(&0);
            if native > 0 {
                continue;
            }
            let asset_ids: Vec<i64> = accounts
                .iter()
                .filter(|a| {
                    a.account_type == AccountType::Asset
                        && !a.placeholder
                        && !a.archived
                        && a.currency_code.as_deref() == Some(ccy.as_str())
                })
                .map(|a| a.id)
                .collect();
            if asset_ids.is_empty() || interest_accounts.is_empty() {
                continue;
            }
            let mode = if native == 0 {
                "NEW_DISBURSEMENT".to_string()
            } else {
                "EXISTING_BALANCE".to_string()
            };
            targets.push(LoanTargetCapability {
                liability_account_id: liab.id,
                name: liab.name.clone(),
                currency: ccy.clone(),
                native_balance_minor: native,
                allowed_modes: vec![mode],
                payment_account_ids: asset_ids.clone(),
                funding_account_ids: asset_ids,
            });
        }

        Ok(LoanCreationCapabilities {
            targets,
            interest_expense_accounts: interest_accounts,
            rate_types: vec![RateType::Fixed, RateType::Variable],
            amortization_types: vec![
                AmortizationType::French,
                AmortizationType::Italian,
                AmortizationType::Bullet,
            ],
            recast_strategies: vec![RecastStrategy::ReducePayment, RecastStrategy::ReduceTerm],
            policy_combinations: AmortizationPolicy::compatibility_matrix(),
        })
    }

    pub fn create_loan(db: &Database, input: CreateLoanInput<'_>) -> Result<LoanRecord> {
        let clean_name = input.name.trim();
        if clean_name.is_empty() {
            return Err(FinanceError::Loan("loan name cannot be empty".to_string()));
        }
        let rate_bps = Self::validate_rate_bps(input.annual_rate_bps)?;
        let term = Self::validate_term(input.term_months)?;
        let first_due = Self::parse_date(input.first_due_date, "first_due_date")?;
        let rate_type = RateType::parse(input.rate_type)?;
        let amort_type = AmortizationType::parse(input.amortization_type)?;
        let recast = RecastStrategy::parse(input.recast_strategy)?;
        AmortizationPolicy::validate_contract_policy(rate_type, amort_type, recast)?;

        let liability = AccountService::get_account(db, input.book_id, input.liability_account_id)?;
        let payment = AccountService::get_account(db, input.book_id, input.payment_account_id)?;
        let interest =
            AccountService::get_account(db, input.book_id, input.interest_expense_account_id)?;
        Self::validate_contract_accounts(&liability, &payment, &interest)?;
        Self::validate_due_boundary(&liability, first_due)?;
        Self::validate_due_boundary(&payment, first_due)?;
        let liab_ccy = liability.currency_code.as_deref().ok_or_else(|| {
            FinanceError::Loan("loan liability has no native currency".to_string())
        })?;

        let mode = input.mode.trim().to_ascii_uppercase();
        if mode != "EXISTING_BALANCE" && mode != "NEW_DISBURSEMENT" {
            return Err(FinanceError::Loan(
                "mode must be EXISTING_BALANCE or NEW_DISBURSEMENT".to_string(),
            ));
        }

        let first_due_str = first_due.format("%Y-%m-%d").to_string();
        let loan_id = db.with_tx(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM loans WHERE book_id=?1 AND liability_account_id=?2",
                    params![input.book_id, liability.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if exists.is_some() {
                return Err(FinanceError::Loan(
                    "liability account is already linked to a loan".to_string(),
                ));
            }

            let (original_principal, origination_tx_id, rate_effective_date) =
                if mode == "EXISTING_BALANCE" {
                    let outstanding = Self::outstanding_minor_on(conn, input.book_id, liability.id)?;
                    if outstanding <= 0 {
                        return Err(FinanceError::Loan(
                            "existing-balance loan requires a negative liability balance"
                                .to_string(),
                        ));
                    }
                    (outstanding, None, first_due_str.clone())
                } else {
                    let principal = input.principal_minor.filter(|&p| p > 0).ok_or_else(|| {
                        FinanceError::Loan("principal_minor must be a positive integer".to_string())
                    })?;
                    let funding_id = input.funding_account_id.ok_or_else(|| {
                        FinanceError::Loan("new disbursement requires a funding account".to_string())
                    })?;
                    let start_raw = input.start_date.ok_or_else(|| {
                        FinanceError::Loan("new disbursement requires start_date".to_string())
                    })?;
                    let start = Self::parse_date(start_raw, "start_date")?;
                    if first_due <= start {
                        return Err(FinanceError::Loan(
                            "first_due_date must follow start_date".to_string(),
                        ));
                    }
                    if AccountService::native_balance_on(conn, input.book_id, liability.id)? != 0 {
                        return Err(FinanceError::Loan(
                            "new disbursement requires an empty liability account".to_string(),
                        ));
                    }
                    let funding = AccountService::get_account_on(conn, input.book_id, funding_id)?;
                    Self::validate_funding_account(&funding, liab_ccy)?;
                    let start_str = start.format("%Y-%m-%d").to_string();
                    let tx = LedgerService::create_transfer_on(
                        conn,
                        input.book_id,
                        liability.id,
                        funding.id,
                        principal,
                        liab_ccy,
                        &start_str,
                        None,
                        &format!("Loan disbursement · {clean_name}"),
                    )?;
                    (principal, Some(tx.id), start_str)
                };

            conn.execute(
                "INSERT INTO loans(
                    book_id,name,liability_account_id,payment_account_id,
                    interest_expense_account_id,currency_code,
                    original_principal_minor,annual_rate_bps,term_months,
                    first_due_date,origination_transaction_id,
                    rate_type,amortization_type,recast_strategy,
                    created_at,updated_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,datetime('now'),datetime('now'))",
                params![
                    input.book_id,
                    clean_name,
                    liability.id,
                    payment.id,
                    interest.id,
                    liab_ccy,
                    original_principal,
                    rate_bps,
                    i64::from(term),
                    first_due_str,
                    origination_tx_id,
                    rate_type.as_str(),
                    amort_type.as_str(),
                    recast.as_str(),
                ],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            let lid = conn.last_insert_rowid();
            if rate_type == RateType::Variable {
                conn.execute(
                    "INSERT INTO loan_rate_revisions(
                        loan_id,book_id,effective_date,annual_rate_bps,created_at
                     ) VALUES (?1,?2,?3,?4,datetime('now'))",
                    params![lid, input.book_id, rate_effective_date, rate_bps],
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            }
            Ok(lid)
        })?;
        Self::get_loan(db, input.book_id, loan_id)
    }

    pub fn set_variable_rate(
        db: &Database,
        book_id: i64,
        loan_id: i64,
        effective_date: &str,
        annual_rate_bps: i64,
    ) -> Result<LoanRateRevision> {
        let loan = Self::get_loan(db, book_id, loan_id)?;
        if loan.rate_type != RateType::Variable {
            return Err(FinanceError::Loan(
                "rate revisions are only valid for VARIABLE loans".to_string(),
            ));
        }
        let eff = Self::parse_date(effective_date, "effective_date")?;
        let eff_str = eff.format("%Y-%m-%d").to_string();
        let rate = Self::validate_rate_bps(annual_rate_bps)?;
        let posted: Option<String> = db
            .connection()?
            .query_row(
                "SELECT MAX(due_date) FROM loan_payments WHERE book_id=?1 AND loan_id=?2",
                params![book_id, loan.id],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        if let Some(max_due) = posted
            && eff_str <= max_due
        {
            return Err(FinanceError::Loan(
                "rate revision cannot rewrite a posted installment period".to_string(),
            ));
        }
        db.with_tx(|conn| {
            conn.execute(
                "INSERT INTO loan_rate_revisions(
                    loan_id,book_id,effective_date,annual_rate_bps,created_at
                 ) VALUES (?1,?2,?3,?4,datetime('now'))
                 ON CONFLICT(loan_id,effective_date) DO UPDATE SET
                    annual_rate_bps=excluded.annual_rate_bps,
                    created_at=excluded.created_at",
                params![loan.id, book_id, eff_str, rate],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            Ok(())
        })?;
        Ok(LoanRateRevision {
            effective_date: eff_str,
            annual_rate_bps: rate,
        })
    }

    pub fn list_rate_revisions(
        db: &Database,
        book_id: i64,
        loan_id: i64,
    ) -> Result<Vec<LoanRateRevision>> {
        let loan = Self::get_loan(db, book_id, loan_id)?;
        if loan.rate_type != RateType::Variable {
            return Ok(Vec::new());
        }
        let mut stmt = db
            .connection()?
            .prepare(
                "SELECT effective_date, annual_rate_bps
                 FROM loan_rate_revisions
                 WHERE book_id=?1 AND loan_id=?2
                 ORDER BY effective_date",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, loan_id], |r| {
                Ok(LoanRateRevision {
                    effective_date: r.get(0)?,
                    annual_rate_bps: r.get(1)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_loan(db: &Database, book_id: i64, loan_id: i64) -> Result<LoanRecord> {
        db.connection()?
            .query_row(
                "SELECT id, book_id, name, liability_account_id, payment_account_id,
                        interest_expense_account_id, currency_code, original_principal_minor,
                        annual_rate_bps, term_months, first_due_date, origination_transaction_id,
                        rate_type, amortization_type, recast_strategy
                 FROM loans WHERE id=?1 AND book_id=?2",
                params![loan_id, book_id],
                Self::row_to_loan,
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .ok_or_else(|| FinanceError::Loan("unknown loan".to_string()))
    }

    pub fn list_loans(db: &Database, book_id: i64) -> Result<Vec<LoanStatus>> {
        let mut stmt = db
            .connection()?
            .prepare("SELECT id FROM loans WHERE book_id=?1 ORDER BY name COLLATE NOCASE, id")
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let ids: Vec<i64> = stmt
            .query_map([book_id], |r| r.get(0))
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        drop(stmt);
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(Self::status(db, book_id, id)?);
        }
        Ok(out)
    }

    pub fn status(db: &Database, book_id: i64, loan_id: i64) -> Result<LoanStatus> {
        let loan = Self::get_loan(db, book_id, loan_id)?;
        Self::validate_live_contract(db, &loan)?;
        let outstanding = Self::validated_outstanding(db, &loan)?;
        let last_inst = Self::last_installment_number(db, book_id, loan.id)?;
        if outstanding > 0 && last_inst >= loan.term_months {
            return Err(FinanceError::Loan(
                "contractual term ended with outstanding principal".to_string(),
            ));
        }
        let next = if outstanding == 0 {
            None
        } else {
            Some(Self::next_actual_terms(
                db,
                &loan,
                outstanding,
                last_inst + 1,
            )?)
        };
        let paid = Self::payment_count(db, book_id, loan.id)?;
        let rate_policy = if loan.rate_type == RateType::Fixed {
            "FIXED_CONTRACT"
        } else {
            "LATEST_EFFECTIVE_REVISION"
        };
        Ok(LoanStatus {
            id: loan.id,
            name: loan.name,
            currency: loan.currency_code,
            liability_account_id: loan.liability_account_id,
            payment_account_id: loan.payment_account_id,
            interest_expense_account_id: loan.interest_expense_account_id,
            original_principal_minor: loan.original_principal_minor,
            outstanding_principal_minor: outstanding,
            annual_rate_bps: loan.annual_rate_bps,
            current_annual_rate_bps: next.as_ref().map(|n| n.annual_rate_bps),
            rate_type: loan.rate_type,
            rate_policy: rate_policy.to_string(),
            amortization_type: loan.amortization_type,
            recast_strategy: loan.recast_strategy,
            term_months: loan.term_months,
            fixed_payment_minor: next.as_ref().map_or(0, |n| n.payment_minor),
            next_payment_minor: next.as_ref().map_or(0, |n| n.payment_minor),
            paid_installments: paid,
            last_installment_number: last_inst,
            remaining_installments: loan.term_months.saturating_sub(last_inst),
            first_due_date: loan.first_due_date,
            next_due_date: next.map(|n| n.due_date),
            closed: outstanding == 0,
            origination_transaction_id: loan.origination_transaction_id,
        })
    }

    pub fn amortization_plan(
        db: &Database,
        book_id: i64,
        loan_id: i64,
    ) -> Result<AmortizationPlan> {
        let loan = Self::get_loan(db, book_id, loan_id)?;
        Self::validate_live_contract(db, &loan)?;
        let outstanding = Self::validated_outstanding(db, &loan)?;
        let last_inst = Self::last_installment_number(db, book_id, loan.id)?;
        let rows = Self::project_remaining_rows(db, &loan, outstanding, last_inst + 1)?;
        let total_interest: i64 = rows.iter().map(|r| r.interest_minor).sum();
        let total_paid: i64 = rows.iter().map(|r| r.payment_minor).sum();
        let rate_policy = if loan.rate_type == RateType::Fixed {
            "FIXED_CONTRACT"
        } else {
            "LATEST_EFFECTIVE_REVISION"
        };
        Ok(AmortizationPlan {
            loan_id: loan.id,
            currency: loan.currency_code,
            rate_type: loan.rate_type,
            rate_policy: rate_policy.to_string(),
            amortization_type: loan.amortization_type,
            recast_strategy: loan.recast_strategy,
            plan_basis: "CURRENT_LEDGER_STATE".to_string(),
            rows,
            total_interest_minor: total_interest,
            total_paid_minor: total_paid,
        })
    }

    pub fn project_payments(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
    ) -> Result<Vec<ProjectedLoanPayment>> {
        let start = Self::parse_date(start_date, "start_date")?;
        let end = Self::parse_date(end_date, "end_date")?;
        if end < start {
            return Err(FinanceError::Loan(
                "end_date cannot precede start_date".to_string(),
            ));
        }
        let mut projected = Vec::new();
        for st in Self::list_loans(db, book_id)? {
            if st.closed {
                continue;
            }
            let loan = Self::get_loan(db, book_id, st.id)?;
            let rows = Self::project_remaining_rows(
                db,
                &loan,
                st.outstanding_principal_minor,
                st.last_installment_number + 1,
            )?;
            for row in rows {
                let due = Self::parse_date(&row.due_date, "due_date")?;
                if due > end {
                    break;
                }
                if due >= start && row.payment_minor > 0 {
                    projected.push(ProjectedLoanPayment {
                        loan_id: loan.id,
                        installment_number: row.installment_number,
                        due_date: row.due_date,
                        amount_minor: row.payment_minor,
                        principal_minor: row.principal_minor,
                        interest_minor: row.interest_minor,
                        annual_rate_bps: row.annual_rate_bps,
                        currency: loan.currency_code.clone(),
                        description: format!("Loan payment · {}", loan.name),
                    });
                }
            }
        }
        projected.sort_by(|a, b| {
            a.due_date
                .cmp(&b.due_date)
                .then_with(|| a.loan_id.cmp(&b.loan_id))
                .then_with(|| a.installment_number.cmp(&b.installment_number))
        });
        Ok(projected)
    }

    pub fn post_next_payment(
        db: &Database,
        book_id: i64,
        loan_id: i64,
    ) -> Result<PostedLoanPayment> {
        Self::post_payment(db, book_id, loan_id, None, None)
    }

    pub fn post_custom_payment(
        db: &Database,
        book_id: i64,
        loan_id: i64,
        amount_minor: i64,
        recast_strategy: Option<&str>,
    ) -> Result<PostedLoanPayment> {
        if amount_minor <= 0 {
            return Err(FinanceError::Loan(
                "custom payment must be a positive integer magnitude".to_string(),
            ));
        }
        Self::post_payment(db, book_id, loan_id, Some(amount_minor), recast_strategy)
    }

    fn post_payment(
        db: &Database,
        book_id: i64,
        loan_id: i64,
        custom_amount_minor: Option<i64>,
        recast_strategy_override: Option<&str>,
    ) -> Result<PostedLoanPayment> {
        let loan = Self::get_loan(db, book_id, loan_id)?;
        Self::validate_live_contract(db, &loan)?;
        let outstanding = Self::validated_outstanding(db, &loan)?;
        if outstanding <= 0 {
            return Err(FinanceError::Loan("loan is already paid off".to_string()));
        }
        let last_inst = Self::last_installment_number(db, book_id, loan.id)?;
        let next = Self::next_actual_terms(db, &loan, outstanding, last_inst + 1)?;
        let mut strategy = loan.recast_strategy;
        let mut payment_kind = "REGULAR";
        let mut principal = next.principal_minor;
        let interest = next.interest_minor;
        let mut payment = next.payment_minor;

        if let Some(custom) = custom_amount_minor {
            payment_kind = "CUSTOM";
            if let Some(s) = recast_strategy_override.filter(|s| !s.trim().is_empty()) {
                strategy = RecastStrategy::parse(s)?;
            }
            AmortizationPolicy::validate_contract_policy(
                loan.rate_type,
                loan.amortization_type,
                strategy,
            )?;
            if custom < next.payment_minor {
                return Err(FinanceError::Loan(
                    "custom payment below the scheduled payment requires arrears semantics"
                        .to_string(),
                ));
            }
            if custom > outstanding + interest {
                return Err(FinanceError::Loan(
                    "custom payment exceeds outstanding principal plus interest".to_string(),
                ));
            }
            principal = custom - interest;
            if principal <= 0 {
                return Err(FinanceError::Loan(
                    "custom payment must cover accrued interest and reduce principal".to_string(),
                ));
            }
            payment = custom;
        }

        let stored_recast = if payment_kind == "CUSTOM" {
            Some(strategy.as_str().to_string())
        } else {
            None
        };

        let tx_id = db.with_tx(|conn| {
            let tx = Self::post_ledger_payment_on(
                conn,
                &loan,
                &next.due_date,
                principal,
                interest,
                payment,
            )?;
            conn.execute(
                "INSERT INTO loan_payments(
                    loan_id,book_id,installment_number,due_date,
                    principal_minor,interest_minor,payment_minor,annual_rate_bps,
                    payment_kind,recast_strategy,transaction_id,created_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,datetime('now'))",
                params![
                    loan.id,
                    book_id,
                    i64::from(next.installment_number),
                    next.due_date,
                    principal,
                    interest,
                    payment,
                    next.annual_rate_bps,
                    payment_kind,
                    stored_recast,
                    tx.id,
                ],
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            if payment_kind == "CUSTOM" && strategy != loan.recast_strategy {
                conn.execute(
                    "UPDATE loans SET recast_strategy=?1, updated_at=datetime('now') WHERE id=?2 AND book_id=?3",
                    params![strategy.as_str(), loan.id, book_id],
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            }
            Ok(tx.id)
        })?;

        let status = Self::status(db, book_id, loan.id)?;
        Ok(PostedLoanPayment {
            loan_id: loan.id,
            installment_number: next.installment_number,
            due_date: next.due_date,
            principal_minor: principal,
            interest_minor: interest,
            payment_minor: payment,
            annual_rate_bps: next.annual_rate_bps,
            payment_kind: payment_kind.to_string(),
            recast_strategy: stored_recast,
            transaction_id: tx_id,
            status,
        })
    }

    pub fn list_payments(
        db: &Database,
        book_id: i64,
        loan_id: i64,
    ) -> Result<Vec<LoanPaymentRecord>> {
        Self::get_loan(db, book_id, loan_id)?;
        let mut stmt = db
            .connection()?
            .prepare(
                "SELECT installment_number, due_date, principal_minor, interest_minor,
                        payment_minor, annual_rate_bps, payment_kind, recast_strategy, transaction_id
                 FROM loan_payments
                 WHERE book_id=?1 AND loan_id=?2
                 ORDER BY installment_number",
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let rows = stmt
            .query_map(params![book_id, loan_id], |r| {
                Ok(LoanPaymentRecord {
                    installment_number: r.get::<_, i64>(0)? as u32,
                    due_date: r.get(1)?,
                    principal_minor: r.get(2)?,
                    interest_minor: r.get(3)?,
                    payment_minor: r.get(4)?,
                    annual_rate_bps: r.get(5)?,
                    payment_kind: r.get(6)?,
                    recast_strategy: r.get(7)?,
                    transaction_id: r.get(8)?,
                })
            })
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?);
        }
        Ok(out)
    }

    fn project_remaining_rows(
        db: &Database,
        loan: &LoanRecord,
        outstanding_minor: i64,
        start_installment: u32,
    ) -> Result<Vec<AmortizationRow>> {
        if outstanding_minor == 0 {
            return Ok(Vec::new());
        }
        let revisions = if loan.rate_type == RateType::Variable {
            Self::list_rate_revisions(db, loan.book_id, loan.id)?
        } else {
            Vec::new()
        };
        let fixed = Self::french_fixed_payment(db, loan)?;
        let anchor = Self::parse_date(&loan.first_due_date, "first_due_date")?;
        let mut outstanding = outstanding_minor;
        let mut rows = Vec::new();

        for inst_num in start_installment..=loan.term_months {
            let due = shift_months(anchor, (inst_num - 1) as i32, anchor.day());
            let due_str = due.format("%Y-%m-%d").to_string();
            let rate = Self::rate_for_due(loan, &revisions, &due_str)?;
            let remaining = loan.term_months - inst_num + 1;
            let terms = AmortizationPolicy::installment(
                loan.amortization_type,
                outstanding,
                rate,
                remaining,
                loan.original_principal_minor,
                loan.term_months,
                inst_num,
                loan.recast_strategy,
                fixed,
            )?;
            outstanding -= terms.principal_minor;
            rows.push(AmortizationRow {
                installment_number: inst_num,
                due_date: due_str,
                annual_rate_bps: rate,
                principal_minor: terms.principal_minor,
                interest_minor: terms.interest_minor,
                payment_minor: terms.payment_minor,
                remaining_principal_minor: outstanding,
            });
            if outstanding == 0 {
                break;
            }
        }
        if outstanding > 0 {
            return Err(FinanceError::Loan(
                "contractual term cannot amortize current outstanding principal".to_string(),
            ));
        }
        Ok(rows)
    }

    fn next_actual_terms(
        db: &Database,
        loan: &LoanRecord,
        outstanding_minor: i64,
        start_installment: u32,
    ) -> Result<AmortizationRow> {
        for row in Self::project_remaining_rows(db, loan, outstanding_minor, start_installment)? {
            if row.payment_minor > 0 {
                return Ok(row);
            }
        }
        Err(FinanceError::Loan(
            "loan has no payable installment remaining".to_string(),
        ))
    }

    fn french_fixed_payment(db: &Database, loan: &LoanRecord) -> Result<Option<i64>> {
        if loan.amortization_type != AmortizationType::French
            || loan.rate_type == RateType::Variable
        {
            return Ok(None);
        }
        if loan.recast_strategy == RecastStrategy::ReducePayment
            && Self::has_custom_payment(db, loan.book_id, loan.id)?
        {
            return Ok(None);
        }
        Ok(Some(AmortizationPolicy::french_payment_minor(
            loan.original_principal_minor,
            loan.annual_rate_bps,
            loan.term_months,
        )?))
    }

    fn rate_for_due(
        loan: &LoanRecord,
        revisions: &[LoanRateRevision],
        due_str: &str,
    ) -> Result<i64> {
        if loan.rate_type == RateType::Fixed {
            return Ok(loan.annual_rate_bps);
        }
        let pos = revisions.partition_point(|r| r.effective_date.as_str() <= due_str);
        if pos == 0 {
            return Err(FinanceError::Loan(format!(
                "missing variable rate for loan {} on {due_str}",
                loan.id
            )));
        }
        Ok(revisions[pos - 1].annual_rate_bps)
    }

    fn post_ledger_payment_on(
        conn: &Connection,
        loan: &LoanRecord,
        due_str: &str,
        principal_minor: i64,
        interest_minor: i64,
        payment_minor: i64,
    ) -> Result<TransactionRecord> {
        let desc = format!("Loan payment · {}", loan.name);
        if interest_minor == 0 {
            return LedgerService::create_transfer_on(
                conn,
                loan.book_id,
                loan.payment_account_id,
                loan.liability_account_id,
                principal_minor,
                &loan.currency_code,
                due_str,
                None,
                &desc,
            );
        }
        let mut entries = vec![EntryDraft {
            account_id: loan.payment_account_id,
            value_minor: -payment_minor,
            quantity_minor: Some(-payment_minor),
            memo: "Loan payment".to_string(),
        }];
        if principal_minor > 0 {
            entries.push(EntryDraft {
                account_id: loan.liability_account_id,
                value_minor: principal_minor,
                quantity_minor: Some(principal_minor),
                memo: "Principal".to_string(),
            });
        }
        entries.push(EntryDraft {
            account_id: loan.interest_expense_account_id,
            value_minor: interest_minor,
            quantity_minor: None,
            memo: "Interest".to_string(),
        });
        let draft = TransactionDraft {
            book_id: loan.book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: due_str.to_string(),
            transaction_time: None,
            currency_code: loan.currency_code.clone(),
            description: desc,
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries,
        };
        LedgerService::create_transaction_on(conn, &draft)
    }

    fn validate_live_contract(db: &Database, loan: &LoanRecord) -> Result<()> {
        let liab = AccountService::get_account(db, loan.book_id, loan.liability_account_id)?;
        let pay = AccountService::get_account(db, loan.book_id, loan.payment_account_id)?;
        let int = AccountService::get_account(db, loan.book_id, loan.interest_expense_account_id)?;
        Self::validate_contract_accounts(&liab, &pay, &int)?;
        if liab.currency_code.as_deref() != Some(loan.currency_code.as_str()) {
            return Err(FinanceError::Loan(
                "loan liability currency changed".to_string(),
            ));
        }
        if pay.currency_code.as_deref() != Some(loan.currency_code.as_str()) {
            return Err(FinanceError::Loan(
                "loan payment account currency changed".to_string(),
            ));
        }
        let outstanding = Self::outstanding_minor_on(db.connection()?, loan.book_id, liab.id)?;
        if outstanding > loan.original_principal_minor {
            return Err(FinanceError::Loan(
                "loan liability exceeds original contractual principal".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_contract_accounts(
        liability: &Account,
        payment: &Account,
        interest: &Account,
    ) -> Result<()> {
        if liability.archived
            || liability.placeholder
            || liability.account_type != AccountType::Liability
        {
            return Err(FinanceError::Loan(
                "loan account must be an active selectable LIABILITY".to_string(),
            ));
        }
        if payment.archived || payment.placeholder || payment.account_type != AccountType::Asset {
            return Err(FinanceError::Loan(
                "payment account must be an active selectable ASSET".to_string(),
            ));
        }
        if interest.archived
            || interest.placeholder
            || interest.account_type != AccountType::Expense
        {
            return Err(FinanceError::Loan(
                "interest account must be an active selectable EXPENSE".to_string(),
            ));
        }
        if liability.currency_code.is_none() || payment.currency_code != liability.currency_code {
            return Err(FinanceError::Loan(
                "loan and payment account must use the same currency".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_funding_account(account: &Account, currency_code: &str) -> Result<()> {
        if account.archived || account.placeholder || account.account_type != AccountType::Asset {
            return Err(FinanceError::Loan(
                "funding account must be an active selectable ASSET".to_string(),
            ));
        }
        if account.currency_code.as_deref() != Some(currency_code) {
            return Err(FinanceError::Loan(
                "funding account must use the loan currency".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_due_boundary(account: &Account, due: NaiveDate) -> Result<()> {
        let Some(ref tsd) = account.tracking_start_date else {
            return Ok(());
        };
        let res = TrackingBoundaryPolicy::classify(
            tsd,
            account.tracking_start_time.as_deref(),
            &due.format("%Y-%m-%d").to_string(),
            None,
            false,
        )?;
        match res.status {
            TrackingBoundaryStatus::Valid => Ok(()),
            TrackingBoundaryStatus::BeforeBoundary => Err(FinanceError::Loan(
                "first loan installment precedes an account tracking boundary".to_string(),
            )),
            TrackingBoundaryStatus::Ambiguous => Err(FinanceError::Loan(
                "first loan installment is ambiguous against an account tracking boundary"
                    .to_string(),
            )),
        }
    }

    fn validated_outstanding(db: &Database, loan: &LoanRecord) -> Result<i64> {
        let out =
            Self::outstanding_minor_on(db.connection()?, loan.book_id, loan.liability_account_id)?;
        if out > loan.original_principal_minor {
            return Err(FinanceError::Loan(
                "loan liability exceeds original contractual principal".to_string(),
            ));
        }
        Ok(out)
    }

    fn outstanding_minor_on(conn: &Connection, book_id: i64, liability_id: i64) -> Result<i64> {
        let native = AccountService::native_balance_on(conn, book_id, liability_id)?;
        if native > 0 {
            return Err(FinanceError::Loan(
                "loan liability has a positive balance".to_string(),
            ));
        }
        Ok(-native)
    }

    fn payment_count(db: &Database, book_id: i64, loan_id: i64) -> Result<u32> {
        let count: i64 = db
            .connection()?
            .query_row(
                "SELECT COUNT(*) FROM loan_payments WHERE book_id=?1 AND loan_id=?2",
                params![book_id, loan_id],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(count.max(0) as u32)
    }

    fn last_installment_number(db: &Database, book_id: i64, loan_id: i64) -> Result<u32> {
        let last: i64 = db
            .connection()?
            .query_row(
                "SELECT COALESCE(MAX(installment_number), 0) FROM loan_payments WHERE book_id=?1 AND loan_id=?2",
                params![book_id, loan_id],
                |r| r.get(0),
            )
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(last.max(0) as u32)
    }

    fn has_custom_payment(db: &Database, book_id: i64, loan_id: i64) -> Result<bool> {
        let found: Option<i64> = db
            .connection()?
            .query_row(
                "SELECT 1 FROM loan_payments WHERE book_id=?1 AND loan_id=?2 AND payment_kind='CUSTOM' LIMIT 1",
                params![book_id, loan_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
        Ok(found.is_some())
    }

    fn parse_date(value: &str, field: &str) -> Result<NaiveDate> {
        parse_iso_date(value).map_err(|_| FinanceError::Loan(format!("invalid {field}")))
    }

    fn validate_rate_bps(value: i64) -> Result<i64> {
        if !(0..=MAX_ANNUAL_RATE_BPS).contains(&value) {
            return Err(FinanceError::Loan(format!(
                "annual_rate_bps must be between 0 and {MAX_ANNUAL_RATE_BPS}"
            )));
        }
        Ok(value)
    }

    fn validate_term(value: u32) -> Result<u32> {
        if !(1..=MAX_TERM_MONTHS).contains(&value) {
            return Err(FinanceError::Loan(format!(
                "term_months must be between 1 and {MAX_TERM_MONTHS}"
            )));
        }
        Ok(value)
    }

    fn row_to_loan(row: &Row<'_>) -> rusqlite::Result<LoanRecord> {
        let rt_s: String = row.get(12)?;
        let at_s: String = row.get(13)?;
        let rs_s: String = row.get(14)?;
        Ok(LoanRecord {
            id: row.get(0)?,
            book_id: row.get(1)?,
            name: row.get(2)?,
            liability_account_id: row.get(3)?,
            payment_account_id: row.get(4)?,
            interest_expense_account_id: row.get(5)?,
            currency_code: row.get(6)?,
            original_principal_minor: row.get(7)?,
            annual_rate_bps: row.get(8)?,
            term_months: row.get::<_, i64>(9)? as u32,
            first_due_date: row.get(10)?,
            origination_transaction_id: row.get(11)?,
            rate_type: RateType::parse(&rt_s).unwrap_or(RateType::Fixed),
            amortization_type: AmortizationType::parse(&at_s).unwrap_or(AmortizationType::French),
            recast_strategy: RecastStrategy::parse(&rs_s).unwrap_or(RecastStrategy::ReducePayment),
        })
    }
}
