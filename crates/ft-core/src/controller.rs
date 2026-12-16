//! Thin application coordinator (`core/app_controller.py`).
//!
//! Coordinates domain services without accumulating SQL or owning business rules.

use chrono::NaiveDate;
use ft_domain::{FinanceError, Result, parse_annual_rate_bps, parse_money_magnitude};
use serde::{Deserialize, Serialize};

use crate::SCHEMA_VERSION;
use crate::account::AccountService;
use crate::account_setup::{AccountSetupService, CreateBalanceAccountInput};
use crate::app_state::{AppSnapshot, AppStateService};
use crate::book::{Book, BookService};
use crate::budget::{Budget, BudgetPeriodStatus, BudgetService};
use crate::category::CategoryService;
use crate::currency::CurrencyRecord;
use crate::database::Database;
use crate::forecast::{CashFlowForecast, ForecastService};
use crate::fx::{FxRate, FxService};
use crate::ledger::LedgerService;
use crate::loan::{
    AmortizationPlan, CreateLoanInput, LoanCreationCapabilities, LoanPaymentRecord,
    LoanRateRevision, LoanService, LoanStatus, PostedLoanPayment,
};
use crate::payee::{Payee, PayeeService, PayeeSuggestion};
use crate::reconciliation::{ImportBatch, ImportRowView, ReconciliationService, RowActionResult};
use crate::reporting::{AccountHistoryReport, DashboardReport, ReportingService};
use crate::scheduled::{
    CreateScheduleInput, PostedOccurrence, ScheduledTransaction, ScheduledTransactionService,
};
use crate::settings::Settings;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitialState {
    pub app: String,
    pub schema_version: i64,
    pub book_currency: String,
    pub reconciliation_review_mode: String,
    pub currencies: Vec<CurrencyRecord>,
    pub needs_setup: bool,
    pub book: Option<Book>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledView {
    pub schedule: ScheduledTransaction,
    pub source_account_name: String,
    pub counter_account_name: String,
}

pub struct AppController {
    database: Database,
    settings: Settings,
}

impl AppController {
    pub fn new(database: Database, settings: Settings) -> Self {
        Self { database, settings }
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn database_mut(&mut self) -> &mut Database {
        &mut self.database
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn initial_state(&self) -> Result<InitialState> {
        let book = BookService::current_book(&self.database)?;
        let currencies = AppStateService::supported_currencies(&self.database)?;
        Ok(InitialState {
            app: "Finance Tracker".to_string(),
            schema_version: SCHEMA_VERSION,
            book_currency: self.settings.book_currency.clone(),
            reconciliation_review_mode: self.settings.reconciliation_review_mode.clone(),
            currencies,
            needs_setup: book.is_none(),
            book,
        })
    }

    pub fn setup(
        &self,
        user_name: &str,
        book_name: &str,
        currency_code: &str,
    ) -> Result<AppSnapshot> {
        let ccy = if currency_code.trim().is_empty() {
            &self.settings.book_currency
        } else {
            currency_code
        };
        BookService::create_personal_book(&self.database, user_name, book_name, ccy)?;
        self.snapshot()
    }

    pub fn require_book(&self) -> Result<Book> {
        BookService::current_book(&self.database)?
            .ok_or_else(|| FinanceError::Validation("initial setup is required".to_string()))
    }

    pub fn snapshot(&self) -> Result<AppSnapshot> {
        let book = self.require_book()?;
        AppStateService::snapshot(&self.database, &book)
    }

    pub fn dashboard(
        &self,
        start_date: &str,
        end_date: &str,
        as_of_date: &str,
    ) -> Result<DashboardReport> {
        let book = self.require_book()?;
        ReportingService::dashboard(&self.database, book.id, start_date, end_date, as_of_date)
    }

    pub fn account_history(
        &self,
        account_id: i64,
        start_date: &str,
        end_date: &str,
    ) -> Result<AccountHistoryReport> {
        let book = self.require_book()?;
        ReportingService::account_history(&self.database, book.id, account_id, start_date, end_date)
    }

    pub fn forecast(
        &self,
        start_date: &str,
        end_date: &str,
        granularity: &str,
    ) -> Result<CashFlowForecast> {
        let book = self.require_book()?;
        ForecastService::cash_flow_forecast(
            &self.database,
            book.id,
            start_date,
            end_date,
            granularity,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_balance_account(
        &self,
        account_type: &str,
        name: &str,
        currency_code: &str,
        tracking_start_date: &str,
        tracking_start_time: Option<&str>,
        placeholder: bool,
        opening_balance_text: &str,
        opening_balance_direction: Option<&str>,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let ccy = if currency_code.trim().is_empty() {
            book.base_currency_code.as_str()
        } else {
            currency_code
        };
        let opening_minor = if opening_balance_text.trim().is_empty() {
            None
        } else {
            let spec = self.database.currency(ccy)?;
            Some(parse_money_magnitude(opening_balance_text, &spec)?)
        };
        let acc = AccountSetupService::create_balance_account(
            &self.database,
            CreateBalanceAccountInput {
                book_id: book.id,
                account_type,
                name,
                currency_code: ccy,
                tracking_start_date,
                tracking_start_time: tracking_start_time.filter(|s| !s.trim().is_empty()),
                placeholder,
                opening_balance_minor: opening_minor,
                opening_balance_direction,
            },
        )?;
        Ok((acc.id, self.snapshot()?))
    }

    pub fn create_category(
        &self,
        category_type: &str,
        name: &str,
        parent_id: Option<i64>,
        placeholder: bool,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let acc = AccountSetupService::create_category(
            &self.database,
            book.id,
            category_type,
            name,
            parent_id,
            placeholder,
        )?;
        Ok((acc.id, self.snapshot()?))
    }

    pub fn rename_account(&self, account_id: i64, name: &str) -> Result<AppSnapshot> {
        let book = self.require_book()?;
        let acc = AccountService::get_account(&self.database, book.id, account_id)?;
        if acc.account_type.is_category() {
            CategoryService::rename_category(&self.database, book.id, account_id, name)?;
        } else {
            AccountService::rename_account(&self.database, book.id, account_id, name)?;
        }
        self.snapshot()
    }

    pub fn set_account_archived(&self, account_id: i64, archived: bool) -> Result<AppSnapshot> {
        let book = self.require_book()?;
        let acc = AccountService::get_account(&self.database, book.id, account_id)?;
        if acc.account_type.is_category() {
            CategoryService::set_archived(&self.database, book.id, account_id, archived)?;
        } else {
            AccountService::set_archived(&self.database, book.id, account_id, archived)?;
        }
        self.snapshot()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_expense(
        &self,
        source_account_id: i64,
        category_account_id: i64,
        amount_text: &str,
        date: &str,
        time: Option<&str>,
        description: &str,
        payee_id: Option<i64>,
        payee_name: Option<&str>,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let source = AccountService::get_account(&self.database, book.id, source_account_id)?;
        let ccy = source
            .currency_code
            .as_deref()
            .filter(|_| source.account_type.is_balance())
            .ok_or_else(|| {
                FinanceError::Validation("source must be a balance account".to_string())
            })?;
        let amount = parse_money_magnitude(amount_text, &self.database.currency(ccy)?)?;
        let tx_id = self.database.with_tx(|conn| {
            let tx = LedgerService::create_expense_on(
                conn,
                book.id,
                source_account_id,
                category_account_id,
                amount,
                ccy,
                date,
                time.filter(|s| !s.trim().is_empty()),
                description.trim(),
            )?;
            Self::assign_optional_payee(conn, book.id, tx.id, payee_id, payee_name)?;
            Ok(tx.id)
        })?;
        Ok((tx_id, self.snapshot()?))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_income(
        &self,
        destination_account_id: i64,
        income_account_id: i64,
        amount_text: &str,
        date: &str,
        time: Option<&str>,
        description: &str,
        payee_id: Option<i64>,
        payee_name: Option<&str>,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let dest = AccountService::get_account(&self.database, book.id, destination_account_id)?;
        let ccy = dest
            .currency_code
            .as_deref()
            .filter(|_| dest.account_type.is_balance())
            .ok_or_else(|| {
                FinanceError::Validation("destination must be a balance account".to_string())
            })?;
        let amount = parse_money_magnitude(amount_text, &self.database.currency(ccy)?)?;
        let tx_id = self.database.with_tx(|conn| {
            let tx = LedgerService::create_income_on(
                conn,
                book.id,
                destination_account_id,
                income_account_id,
                amount,
                ccy,
                date,
                time.filter(|s| !s.trim().is_empty()),
                description.trim(),
            )?;
            Self::assign_optional_payee(conn, book.id, tx.id, payee_id, payee_name)?;
            Ok(tx.id)
        })?;
        Ok((tx_id, self.snapshot()?))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_transfer(
        &self,
        source_account_id: i64,
        destination_account_id: i64,
        amount_text: &str,
        date: &str,
        time: Option<&str>,
        description: &str,
        payee_id: Option<i64>,
        payee_name: Option<&str>,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let source = AccountService::get_account(&self.database, book.id, source_account_id)?;
        let ccy = source
            .currency_code
            .as_deref()
            .filter(|_| source.account_type.is_balance())
            .ok_or_else(|| {
                FinanceError::Validation("source must be a balance account".to_string())
            })?;
        let amount = parse_money_magnitude(amount_text, &self.database.currency(ccy)?)?;
        let tx_id = self.database.with_tx(|conn| {
            let tx = LedgerService::create_transfer_on(
                conn,
                book.id,
                source_account_id,
                destination_account_id,
                amount,
                ccy,
                date,
                time.filter(|s| !s.trim().is_empty()),
                description.trim(),
            )?;
            Self::assign_optional_payee(conn, book.id, tx.id, payee_id, payee_name)?;
            Ok(tx.id)
        })?;
        Ok((tx_id, self.snapshot()?))
    }

    pub fn reverse_transaction(
        &self,
        transaction_id: i64,
        override_date: Option<&str>,
    ) -> Result<(i64, AppSnapshot)> {
        let book = self.require_book()?;
        let original = LedgerService::get_transaction(&self.database, book.id, transaction_id)?;
        let (tx_date, tx_time) = match override_date {
            None => (
                original.transaction_date.clone(),
                original.transaction_time.clone(),
            ),
            Some(req) => {
                let trimmed = req.trim();
                if trimmed.is_empty() {
                    return Err(FinanceError::Validation(
                        "indica la data dello storno".to_string(),
                    ));
                }
                let blockers = LedgerService::reversal_blockers_on(
                    self.database.connection()?,
                    book.id,
                    &[original.id],
                    true,
                )?;
                if blockers.get(&original.id).copied() != Some("BOUNDARY") {
                    return Err(FinanceError::Validation(
                        "una data diversa è consentita solo quando lo storno non può usare quella originale"
                            .to_string(),
                    ));
                }
                (trimmed.to_string(), None)
            }
        };
        let rev = LedgerService::create_reversal(
            &self.database,
            book.id,
            original.id,
            &tx_date,
            tx_time.as_deref(),
        )?;
        Ok((rev.id, self.snapshot()?))
    }

    pub fn set_budget(
        &self,
        category_account_id: i64,
        period: &str,
        amount_text: &str,
    ) -> Result<Budget> {
        let book = self.require_book()?;
        let amount = parse_money_magnitude(
            amount_text,
            &self.database.currency(&book.base_currency_code)?,
        )?;
        BudgetService::set_budget(&self.database, book.id, category_account_id, period, amount)
    }

    pub fn budget_status(&self, period: &str) -> Result<BudgetPeriodStatus> {
        let book = self.require_book()?;
        BudgetService::period_status(&self.database, book.id, period)
    }

    pub fn delete_budget(&self, budget_id: i64) -> Result<()> {
        let book = self.require_book()?;
        BudgetService::delete_budget(&self.database, book.id, budget_id)
    }

    pub fn set_fx_rate(&self, currency: &str, date: &str, rate: &str) -> Result<FxRate> {
        let book = self.require_book()?;
        FxService::set_rate(&self.database, book.id, currency, date, rate)
    }

    pub fn list_fx_rates(&self) -> Result<Vec<FxRate>> {
        let book = self.require_book()?;
        FxService::list_rates(&self.database, book.id, 100)
    }

    pub fn loan_capabilities(&self) -> Result<LoanCreationCapabilities> {
        let book = self.require_book()?;
        LoanService::creation_capabilities(&self.database, book.id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_loan(
        &self,
        name: &str,
        liability_account_id: i64,
        payment_account_id: i64,
        interest_expense_account_id: i64,
        annual_rate_text: &str,
        term_months: u32,
        first_due_date: &str,
        mode: &str,
        principal_text: &str,
        funding_account_id: Option<i64>,
        start_date: Option<&str>,
        rate_type: &str,
        amortization_type: &str,
        recast_strategy: &str,
    ) -> Result<LoanStatus> {
        let book = self.require_book()?;
        let liab = AccountService::get_account(&self.database, book.id, liability_account_id)?;
        let ccy = liab.currency_code.as_deref().ok_or_else(|| {
            FinanceError::Validation("loan liability must have a native currency".to_string())
        })?;
        let norm_mode = mode.trim().to_ascii_uppercase();
        let principal_minor = if norm_mode == "NEW_DISBURSEMENT" {
            Some(parse_money_magnitude(
                principal_text,
                &self.database.currency(ccy)?,
            )?)
        } else {
            None
        };
        let rate_bps = parse_annual_rate_bps(annual_rate_text)?;
        let rec = LoanService::create_loan(
            &self.database,
            CreateLoanInput {
                book_id: book.id,
                name,
                liability_account_id,
                payment_account_id,
                interest_expense_account_id,
                annual_rate_bps: rate_bps,
                term_months,
                first_due_date,
                mode: &norm_mode,
                principal_minor,
                funding_account_id,
                start_date,
                rate_type,
                amortization_type,
                recast_strategy,
            },
        )?;
        LoanService::status(&self.database, book.id, rec.id)
    }

    pub fn list_loans(&self) -> Result<Vec<LoanStatus>> {
        let book = self.require_book()?;
        LoanService::list_loans(&self.database, book.id)
    }

    pub fn loan_plan(&self, loan_id: i64) -> Result<AmortizationPlan> {
        let book = self.require_book()?;
        LoanService::amortization_plan(&self.database, book.id, loan_id)
    }

    pub fn loan_payments(&self, loan_id: i64) -> Result<Vec<LoanPaymentRecord>> {
        let book = self.require_book()?;
        LoanService::list_payments(&self.database, book.id, loan_id)
    }

    pub fn loan_rate_revisions(&self, loan_id: i64) -> Result<Vec<LoanRateRevision>> {
        let book = self.require_book()?;
        LoanService::list_rate_revisions(&self.database, book.id, loan_id)
    }

    pub fn set_loan_variable_rate(
        &self,
        loan_id: i64,
        effective_date: &str,
        annual_rate_text: &str,
    ) -> Result<LoanRateRevision> {
        let book = self.require_book()?;
        let rate_bps = parse_annual_rate_bps(annual_rate_text)?;
        LoanService::set_variable_rate(&self.database, book.id, loan_id, effective_date, rate_bps)
    }

    pub fn post_next_loan_payment(&self, loan_id: i64) -> Result<(PostedLoanPayment, AppSnapshot)> {
        let book = self.require_book()?;
        let pmt = LoanService::post_next_payment(&self.database, book.id, loan_id)?;
        Ok((pmt, self.snapshot()?))
    }

    pub fn post_custom_loan_payment(
        &self,
        loan_id: i64,
        amount_text: &str,
        recast_strategy: Option<&str>,
    ) -> Result<(PostedLoanPayment, AppSnapshot)> {
        let book = self.require_book()?;
        let loan = LoanService::get_loan(&self.database, book.id, loan_id)?;
        let amount =
            parse_money_magnitude(amount_text, &self.database.currency(&loan.currency_code)?)?;
        let pmt = LoanService::post_custom_payment(
            &self.database,
            book.id,
            loan_id,
            amount,
            recast_strategy,
        )?;
        Ok((pmt, self.snapshot()?))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_scheduled_transaction(
        &self,
        kind: &str,
        source_account_id: i64,
        counter_account_id: i64,
        amount_text: &str,
        frequency: &str,
        interval: i64,
        start_date: &str,
        end_date: Option<&str>,
        description: &str,
        payee_id: Option<i64>,
    ) -> Result<ScheduledView> {
        let book = self.require_book()?;
        let source = AccountService::get_account(&self.database, book.id, source_account_id)?;
        let ccy = source.currency_code.as_deref().ok_or_else(|| {
            FinanceError::Validation("scheduled source must be a balance account".to_string())
        })?;
        let amount = parse_money_magnitude(amount_text, &self.database.currency(ccy)?)?;
        let sched = ScheduledTransactionService::create_schedule(
            &self.database,
            CreateScheduleInput {
                book_id: book.id,
                kind,
                source_account_id,
                counter_account_id,
                amount_minor: amount,
                frequency,
                interval,
                start_date,
                end_date,
                description,
                payee_id,
            },
        )?;
        self.scheduled_view(sched)
    }

    pub fn list_scheduled_transactions(&self) -> Result<Vec<ScheduledView>> {
        let book = self.require_book()?;
        let list = ScheduledTransactionService::list_schedules(&self.database, book.id, true)?;
        let mut out = Vec::with_capacity(list.len());
        for s in list {
            out.push(self.scheduled_view(s)?);
        }
        Ok(out)
    }

    pub fn set_scheduled_active(&self, schedule_id: i64, active: bool) -> Result<ScheduledView> {
        let book = self.require_book()?;
        let sched =
            ScheduledTransactionService::set_active(&self.database, book.id, schedule_id, active)?;
        self.scheduled_view(sched)
    }

    pub fn post_due_scheduled(
        &self,
        as_of_date: &str,
        schedule_id: Option<i64>,
        max_occurrences: usize,
        today_override: Option<NaiveDate>,
    ) -> Result<(Vec<PostedOccurrence>, AppSnapshot)> {
        let book = self.require_book()?;
        let posted = ScheduledTransactionService::post_due(
            &self.database,
            book.id,
            as_of_date,
            schedule_id,
            max_occurrences,
            today_override,
        )?;
        Ok((posted, self.snapshot()?))
    }

    /// Active book id + canonical database [`crate::database::FreshnessToken`].
    pub fn db_freshness_token(&self) -> Result<(i64, crate::database::FreshnessToken)> {
        let book = self.require_book()?;
        Ok((book.id, self.database.freshness_token()?))
    }

    pub fn list_import_batches(&self) -> Result<Vec<ImportBatch>> {
        let book = self.require_book()?;
        ReconciliationService::list_batches(
            &self.database,
            book.id,
            crate::reconciliation::DEFAULT_BATCH_LIST_LIMIT,
        )
    }

    pub fn import_batch_rows(
        &self,
        batch_id: i64,
        offset: i64,
        limit: Option<i64>,
    ) -> Result<Vec<ImportRowView>> {
        let book = self.require_book()?;
        ReconciliationService::batch_rows(&self.database, book.id, batch_id, offset, limit)
    }

    pub fn link_import_row(&self, row_id: i64, transaction_id: i64) -> Result<RowActionResult> {
        let book = self.require_book()?;
        ReconciliationService::link_existing(&self.database, book.id, row_id, transaction_id)
    }

    pub fn post_import_row(
        &self,
        row_id: i64,
        posting_kind: &str,
        counter_account_id: i64,
        payee_id: Option<i64>,
    ) -> Result<(RowActionResult, AppSnapshot)> {
        let book = self.require_book()?;
        let res = ReconciliationService::post_row(
            &self.database,
            book.id,
            row_id,
            posting_kind,
            counter_account_id,
            payee_id,
        )?;
        Ok((res, self.snapshot()?))
    }

    pub fn ignore_import_row(&self, row_id: i64) -> Result<RowActionResult> {
        let book = self.require_book()?;
        ReconciliationService::ignore_row(&self.database, book.id, row_id)
    }

    pub fn suggest_payees(&self, query: &str) -> Result<Vec<PayeeSuggestion>> {
        let book = self.require_book()?;
        PayeeService::suggest_payees(&self.database, book.id, query, 5)
    }

    pub fn create_payee(&self, name: &str) -> Result<Payee> {
        let book = self.require_book()?;
        PayeeService::create_payee(&self.database, book.id, name)
    }

    fn scheduled_view(&self, sched: ScheduledTransaction) -> Result<ScheduledView> {
        let src =
            AccountService::get_account(&self.database, sched.book_id, sched.source_account_id)?;
        let cnt =
            AccountService::get_account(&self.database, sched.book_id, sched.counter_account_id)?;
        Ok(ScheduledView {
            schedule: sched,
            source_account_name: src.name,
            counter_account_name: cnt.name,
        })
    }

    fn assign_optional_payee(
        conn: &rusqlite::Connection,
        book_id: i64,
        transaction_id: i64,
        payee_id: Option<i64>,
        payee_name: Option<&str>,
    ) -> Result<()> {
        let resolved = if let Some(pid) = payee_id {
            pid
        } else if let Some(name) = payee_name.map(str::trim).filter(|s| !s.is_empty()) {
            PayeeService::resolve_or_create_on(conn, book_id, name)?
        } else {
            return Ok(());
        };
        PayeeService::assign_transaction_on(conn, book_id, transaction_id, Some(resolved))
    }
}
