//! Application state, messages, controller wiring, background tasks and subscriptions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate};
use ft_core::AppPaths;
use ft_core::app_state::{AccountView, AppSnapshot, TransactionView};
use ft_core::backup::{BackupController, BackupInfo, BackupService, RestorePlan};
use ft_core::budget::BudgetPeriodStatus;
use ft_core::controller::{AppController, InitialState, ScheduledView};
use ft_core::database::Database;
use ft_core::forecast::CashFlowForecast;
use ft_core::fx::FxRate;
use ft_core::loan::{
    AmortizationPlan, LoanCreationCapabilities, LoanPaymentRecord, LoanRateRevision, LoanStatus,
};
use ft_core::payee::PayeeSuggestion;
use ft_core::reconciliation::{
    DEFAULT_BATCH_LIST_LIMIT, ImportBatch, ImportResult, ImportRowView, ReconciliationService,
};
use ft_core::reporting::{AccountHistoryReport, DashboardReport};
use ft_core::settings::SettingsStore;
use ft_domain::{AccountType, format_money, format_percent_bps, shift_months};
use iced::{Subscription, Task, keyboard, window};
use tracing::{error, info};

use crate::widgets::ChoiceOption;

const IMPORT_PAGE_SIZE: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKey {
    Transactions = 0,
    ImportRows = 1,
    LoanPlan = 2,
    LoanPayments = 3,
    ForecastOccurrences = 4,
}

impl ListKey {
    const ALL: [ListKey; 5] = [
        ListKey::Transactions,
        ListKey::ImportRows,
        ListKey::LoanPlan,
        ListKey::LoanPayments,
        ListKey::ForecastOccurrences,
    ];

    /// Stable `scrollable` id of the list, used to keep iced's scroll state in lockstep.
    pub fn scroll_id(self) -> iced::widget::Id {
        iced::widget::Id::from(match self {
            ListKey::Transactions => "ft-list-transactions",
            ListKey::ImportRows => "ft-list-import-rows",
            ListKey::LoanPlan => "ft-list-loan-plan",
            ListKey::LoanPayments => "ft-list-loan-payments",
            ListKey::ForecastOccurrences => "ft-list-forecast-occurrences",
        })
    }
}

/// App-owned scroll offsets of the viewport-windowed lists, mirroring iced's own `scrollable`
/// offsets (reported through `Message::ListScrolled`). The app never moves a list on its own:
/// it queues a `snap_to` operation on the list's stable id, and the offset follows iced's
/// notification once the snap lands, so the rendered row window always matches the viewport.
#[derive(Debug, Default)]
pub struct ListScroll {
    offsets: [f32; ListKey::ALL.len()],
    pending_snap: [bool; ListKey::ALL.len()],
}

impl ListScroll {
    pub fn offset(&self, key: ListKey) -> f32 {
        self.offsets[key as usize]
    }

    fn scrolled(&mut self, key: ListKey, y: f32) {
        self.offsets[key as usize] = y.max(0.0);
    }

    /// The list now shows different data in the same widget slot: scroll it back to the top.
    fn snap_to_top(&mut self, key: ListKey) {
        self.pending_snap[key as usize] = true;
    }

    /// The list left the view and comes back as a new `scrollable`: start it at offset 0 and
    /// snap iced's state too, in case the widget slot inherited another scrollable's offset.
    fn reset(&mut self, key: ListKey) {
        self.offsets[key as usize] = 0.0;
        self.pending_snap[key as usize] = true;
    }

    /// Page change: every list of the new page starts from the top.
    fn reset_all(&mut self) {
        for key in ListKey::ALL {
            self.reset(key);
        }
    }

    fn take_snap_tasks(&mut self) -> Option<Task<Message>> {
        let mut tasks = Vec::new();
        for key in ListKey::ALL {
            if std::mem::take(&mut self.pending_snap[key as usize]) {
                tasks.push(iced::widget::operation::snap_to(
                    key.scroll_id(),
                    iced::widget::operation::RelativeOffset::START,
                ));
            }
        }
        (!tasks.is_empty()).then(|| Task::batch(tasks))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Transactions,
    Accounts,
    Budgets,
    Forecast,
    Loans,
    Scheduled,
    Tools,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Dashboard,
        Page::Transactions,
        Page::Accounts,
        Page::Budgets,
        Page::Forecast,
        Page::Loans,
        Page::Scheduled,
        Page::Tools,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "Dashboard",
            Page::Transactions => "Transazioni",
            Page::Accounts => "Conti",
            Page::Budgets => "Budget",
            Page::Forecast => "Forecast",
            Page::Loans => "Prestiti",
            Page::Scheduled => "Programmate",
            Page::Tools => "Strumenti",
        }
    }

    pub fn kicker(self) -> &'static str {
        match self {
            Page::Dashboard => "DASHBOARD",
            Page::Transactions => "TRANSAZIONI",
            Page::Accounts => "CONTI",
            Page::Budgets => "BUDGET",
            Page::Forecast => "FORECAST",
            Page::Loans => "PRESTITI",
            Page::Scheduled => "PROGRAMMATE",
            Page::Tools => "STRUMENTI",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ModalState {
    PromptRename { account_id: i64, value: String },
    PromptReversalDate { transaction_id: i64, value: String },
    ConfirmReversal { transaction_id: i64 },
    ConfirmManagedRestore { name: String },
    ConfirmExternalRestore,
}

/// A committed CSV import plus the worker's preload of the batch list and first row page.
/// A failed preload never turns the committed import into an error.
#[derive(Debug, Clone)]
pub struct CsvImportBundle {
    pub result: ImportResult,
    pub preload: Result<(Vec<ImportBatch>, Vec<ImportRowView>), String>,
}

/// Runs CSV import + reconciliation batch/page preload on a background worker DB connection
/// so `BgOutcome::CsvImported` normally updates UI state with no SQLite work on the UI thread.
pub fn run_csv_import_worker(
    db_path: &Path,
    book_id: i64,
    account_id: i64,
    source_name: &str,
    csv_path: &Path,
    review_mode: &str,
) -> Result<CsvImportBundle, String> {
    let mut worker_db = Database::new(db_path);
    worker_db.open().map_err(|e| e.to_string())?;
    let outcome = (|| -> Result<CsvImportBundle, String> {
        let result = ReconciliationService::import_csv_file(
            &worker_db,
            book_id,
            account_id,
            source_name,
            csv_path,
            review_mode,
        )
        .map_err(|e| e.to_string())?;
        let preload =
            ReconciliationService::list_batches(&worker_db, book_id, DEFAULT_BATCH_LIST_LIMIT)
                .and_then(|batches| {
                    let rows = ReconciliationService::batch_rows(
                        &worker_db,
                        book_id,
                        result.batch_id,
                        0,
                        Some(IMPORT_PAGE_SIZE + 1),
                    )?;
                    Ok((batches, rows))
                })
                .map_err(|e| e.to_string());
        Ok(CsvImportBundle { result, preload })
    })();
    worker_db.close();
    outcome
}

/// Creates a managed backup and reloads the canonical `BackupService` listing on the worker,
/// so retention/pruning rules stay owned by `ft-core` and the UI thread does no filesystem I/O.
pub fn run_managed_backup_worker(bc: &BackupController) -> Result<ManagedBackupDone, String> {
    bc.create_backup().map_err(|e| e.to_string())?;
    Ok(ManagedBackupDone {
        listing: bc.list_backups().map_err(|e| e.to_string()),
    })
}

/// A managed backup that was written; refreshing the listing afterwards may still fail
/// without turning the successful backup into an error.
#[derive(Debug, Clone)]
pub struct ManagedBackupDone {
    pub listing: Result<Vec<BackupInfo>, String>,
}

#[derive(Debug, Clone)]
pub enum BgOutcome {
    BackupCreated(Result<ManagedBackupDone, String>),
    BackupExported(Option<Result<BackupInfo, String>>),
    RestorePrepared(Option<Result<RestorePlan, String>>),
    CsvImported(Option<Result<CsvImportBundle, String>>),
}

#[derive(Debug, Clone)]
pub enum Message {
    // Shell & lifecycle
    RetryBoot,
    SelectPage(Page),
    ListScrolled(ListKey, f32),
    RefreshAll,
    DismissToast(u64),
    ModalInputChanged(String),
    ModalAccept,
    ModalCancel,
    WindowCloseRequested(window::Id),
    KeyboardShortcut(keyboard::Key, keyboard::Modifiers),
    SignalShutdown,
    BgDone(BgOutcome),

    // Setup page
    SetupUserChanged(String),
    SetupBookChanged(String),
    SetupCurrencySelected(String),
    SetupSubmit,

    // Dashboard
    DashStartChanged(String),
    DashEndChanged(String),
    DashAsOfChanged(String),
    DashApply,

    // Transactions
    TxTabSelected(usize),
    ExpAccountSelected(String),
    ExpCategorySelected(String),
    ExpPayeeChanged(String),
    ExpPayeePicked(i64, String),
    ExpAmountChanged(String),
    ExpDateChanged(String),
    ExpTimeChanged(String),
    ExpDescChanged(String),
    ExpSubmit,
    IncAccountSelected(String),
    IncCategorySelected(String),
    IncPayeeChanged(String),
    IncPayeePicked(i64, String),
    IncAmountChanged(String),
    IncDateChanged(String),
    IncTimeChanged(String),
    IncDescChanged(String),
    IncSubmit,
    TrfSourceSelected(String),
    TrfDestSelected(String),
    TrfAmountChanged(String),
    TrfDateChanged(String),
    TrfTimeChanged(String),
    TrfDescChanged(String),
    TrfSubmit,
    RequestReverseTx(i64, bool, String),

    // Accounts
    AccCreateTabSelected(usize),
    AccOverviewTabSelected(usize),
    AccToggleTypeHelp,
    AccTypeSelected(String),
    AccNameChanged(String),
    AccCurrencySelected(String),
    AccTrackingDateChanged(String),
    AccTrackingTimeChanged(String),
    AccOpeningBalanceChanged(String),
    AccOpeningDirSelected(String),
    AccPlaceholderToggled(bool),
    AccSubmit,
    CatTypeSelected(String),
    CatNameChanged(String),
    CatParentSelected(String),
    CatPlaceholderToggled(bool),
    CatSubmit,
    RequestRenameAccount(i64, String),
    ToggleArchiveAccount(i64, bool),
    HistAccountSelected(String),
    HistStartChanged(String),
    HistEndChanged(String),
    HistLoad,

    // Budgets
    BudgetPeriodChanged(String),
    BudgetCategorySelected(String),
    BudgetAmountChanged(String),
    BudgetSubmit,
    BudgetReload,
    BudgetDelete(i64),

    // Forecast
    FcStartChanged(String),
    FcEndChanged(String),
    FcGranularitySelected(String),
    FcApply,

    // Loans
    LoanNameChanged(String),
    LoanLiabilitySelected(String),
    LoanModeSelected(String),
    LoanPaymentAccSelected(String),
    LoanInterestAccSelected(String),
    LoanRateTypeSelected(String),
    LoanAmortTypeSelected(String),
    LoanRecastSelected(String),
    LoanRateChanged(String),
    LoanTermChanged(String),
    LoanFirstDueChanged(String),
    LoanFundingAccSelected(String),
    LoanPrincipalChanged(String),
    LoanStartDateChanged(String),
    LoanSubmit,
    LoanSelectDetail(i64),
    LoanPostNext(i64),
    LoanCustomAmountChanged(String),
    LoanCustomRecastSelected(String),
    LoanPostCustom,
    LoanVarEffDateChanged(String),
    LoanVarRateChanged(String),
    LoanSaveVarRate,

    // Scheduled
    SchedKindSelected(String),
    SchedSourceSelected(String),
    SchedCounterSelected(String),
    SchedAmountChanged(String),
    SchedFreqSelected(String),
    SchedIntervalChanged(String),
    SchedStartChanged(String),
    SchedEndChanged(String),
    SchedDescChanged(String),
    SchedSubmit,
    SchedAsOfChanged(String),
    SchedPostDue(Option<i64>),
    SchedToggleActive(i64, bool),

    // Tools
    ToolsTabSelected(usize),
    BackupCreate,
    BackupExport,
    RequestExternalRestore,
    RequestManagedRestore(String),
    ImportAccountSelected(String),
    ImportSourceChanged(String),
    ImportReviewModeSelected(String),
    ImportStartCsv,
    ImportOpenBatch(i64, i64),
    ImportRowKindSelected(i64, String),
    ImportRowCounterSelected(i64, String),
    ImportRowLink(i64, i64),
    ImportRowPost(i64),
    ImportRowIgnore(i64),
    FxCurrencySelected(String),
    FxDateChanged(String),
    FxRateChanged(String),
    FxSubmit,
}

type DbFreshToken = (i64, ft_core::database::FreshnessToken);

/// Tracks canonical SQLite freshness tokens (`AppController::db_freshness_token`) + active query
/// filters for read-only page views so unchanged page switches avoid redundant SQLite scans while
/// automatically invalidating on any local, background-worker, or external DB write.
#[derive(Debug, Default)]
struct PageFreshness {
    dashboard: Option<(DbFreshToken, String, String, String)>,
    budgets: Option<(DbFreshToken, String)>,
    forecast: Option<(DbFreshToken, String, String, String)>,
    loans: Option<(DbFreshToken, Option<i64>)>,
    scheduled: Option<DbFreshToken>,
    fx_rates: Option<DbFreshToken>,
    reconciliation: Option<(DbFreshToken, Option<i64>, i64)>,
}

impl PageFreshness {
    fn clear(&mut self) {
        *self = Self::default();
    }
}

pub struct FinanceApp {
    pub paths: AppPaths,
    pub controller: Option<AppController>,
    pub backup_ctrl: Arc<BackupController>,
    pub initial: Option<InitialState>,
    pub snapshot: Option<AppSnapshot>,
    pub currency_digits: HashMap<String, u32>,
    pub boot_error: Option<String>,
    pub status_text: String,
    pub busy: bool,
    pub maintenance: bool,
    pub page: Page,
    pub redraw_epoch: u32,
    pub list_scroll: ListScroll,
    pub toast: Option<(String, bool, u64)>,
    toast_seq: u64,
    pub modal: Option<ModalState>,

    // Setup form
    pub setup_user: String,
    pub setup_book: String,
    pub setup_currency: String,

    // Dashboard
    pub dash_start: String,
    pub dash_end: String,
    pub dash_as_of: String,
    pub dash_report: Option<DashboardReport>,

    // Transactions
    pub tx_tab: usize,
    pub exp_account: String,
    pub exp_category: String,
    pub exp_payee_text: String,
    pub exp_payee_id: Option<i64>,
    pub exp_payee_suggestions: Vec<PayeeSuggestion>,
    pub exp_amount: String,
    pub exp_date: String,
    pub exp_time: String,
    pub exp_desc: String,

    pub inc_account: String,
    pub inc_category: String,
    pub inc_payee_text: String,
    pub inc_payee_id: Option<i64>,
    pub inc_payee_suggestions: Vec<PayeeSuggestion>,
    pub inc_amount: String,
    pub inc_date: String,
    pub inc_time: String,
    pub inc_desc: String,

    pub trf_source: String,
    pub trf_dest: String,
    pub trf_amount: String,
    pub trf_date: String,
    pub trf_time: String,
    pub trf_desc: String,

    // Accounts
    pub acc_create_tab: usize,
    pub acc_overview_tab: usize,
    pub acc_type_help: bool,
    pub acc_type: String,
    pub acc_name: String,
    pub acc_currency: String,
    pub acc_tracking_date: String,
    pub acc_tracking_time: String,
    pub acc_opening_balance: String,
    pub acc_opening_dir: String,
    pub acc_placeholder: bool,
    pub cat_type: String,
    pub cat_name: String,
    pub cat_parent: String,
    pub cat_placeholder: bool,
    pub hist_account: String,
    pub hist_start: String,
    pub hist_end: String,
    pub hist_report: Option<AccountHistoryReport>,

    // Budgets
    pub budget_period: String,
    pub budget_category: String,
    pub budget_amount: String,
    pub budget_status: Option<BudgetPeriodStatus>,

    // Forecast
    pub fc_start: String,
    pub fc_end: String,
    pub fc_granularity: String,
    pub fc_report: Option<CashFlowForecast>,

    // Loans
    pub loan_caps: Option<LoanCreationCapabilities>,
    pub loans: Vec<LoanStatus>,
    pub selected_loan_id: Option<i64>,
    pub loan_plan: Option<AmortizationPlan>,
    pub loan_payments: Vec<LoanPaymentRecord>,
    pub loan_revisions: Vec<LoanRateRevision>,
    pub loan_name: String,
    pub loan_liability: String,
    pub loan_mode: String,
    pub loan_payment_acc: String,
    pub loan_interest_acc: String,
    pub loan_rate_type: String,
    pub loan_amort_type: String,
    pub loan_recast: String,
    pub loan_rate: String,
    pub loan_term: String,
    pub loan_first_due: String,
    pub loan_funding_acc: String,
    pub loan_principal: String,
    pub loan_start_date: String,
    pub loan_custom_amount: String,
    pub loan_custom_recast: String,
    pub loan_var_eff_date: String,
    pub loan_var_rate: String,

    // Scheduled
    pub sched_kind: String,
    pub sched_source: String,
    pub sched_counter: String,
    pub sched_amount: String,
    pub sched_freq: String,
    pub sched_interval: String,
    pub sched_start: String,
    pub sched_end: String,
    pub sched_desc: String,
    pub sched_as_of: String,
    pub schedules: Vec<ScheduledView>,

    // Tools
    pub tools_tab: usize,
    pub backups: Vec<BackupInfo>,
    pub fx_currency: String,
    pub fx_date: String,
    pub fx_rate: String,
    pub fx_rates: Vec<FxRate>,
    pub import_account: String,
    pub import_source: String,
    pub import_review_mode: String,
    pub import_batches: Vec<ImportBatch>,
    pub import_batch_id: Option<i64>,
    pub import_page_index: i64,
    pub import_rows: Vec<ImportRowView>,
    pub import_has_next: bool,
    pub import_row_kind: HashMap<i64, String>,
    pub import_row_counter: HashMap<i64, String>,

    // Cached dropdown options (borrowed by pick_list during view())
    pub opt_currencies_all: Vec<ChoiceOption>,
    pub opt_currencies_foreign: Vec<ChoiceOption>,
    pub opt_balance_postable: Vec<ChoiceOption>,
    pub opt_balance_all: Vec<ChoiceOption>,
    pub opt_exp_counters: Vec<ChoiceOption>,
    pub opt_inc_counters: Vec<ChoiceOption>,
    pub opt_trf_counters: Vec<ChoiceOption>,
    pub opt_acc_types: Vec<ChoiceOption>,
    pub opt_cat_types: Vec<ChoiceOption>,
    pub opt_opening_dirs: Vec<ChoiceOption>,
    pub opt_cat_parents: Vec<ChoiceOption>,
    pub opt_budget_targets: Vec<ChoiceOption>,
    pub opt_granularities: Vec<ChoiceOption>,
    pub opt_loan_liabilities: Vec<ChoiceOption>,
    pub opt_loan_modes: Vec<ChoiceOption>,
    pub opt_loan_payment_accs: Vec<ChoiceOption>,
    pub opt_loan_funding_accs: Vec<ChoiceOption>,
    pub opt_loan_interest_accs: Vec<ChoiceOption>,
    pub opt_loan_rate_types: Vec<ChoiceOption>,
    pub opt_loan_amort_types: Vec<ChoiceOption>,
    pub opt_loan_recasts: Vec<ChoiceOption>,
    pub opt_loan_custom_recasts: Vec<ChoiceOption>,
    pub opt_sched_kinds: Vec<ChoiceOption>,
    pub opt_sched_counters: Vec<ChoiceOption>,
    pub opt_sched_freqs: Vec<ChoiceOption>,
    pub opt_review_modes: Vec<ChoiceOption>,
    pub opt_import_row_kinds: HashMap<i64, Arc<[ChoiceOption]>>,
    pub opt_import_row_counters: HashMap<i64, Arc<[ChoiceOption]>>,
    fresh: PageFreshness,
}

impl FinanceApp {
    pub fn new() -> (Self, Task<Message>) {
        let paths = AppPaths::from_xdg();
        let backup_svc = BackupService::new(&paths.database_path, &paths.backup_dir);
        let backup_ctrl = Arc::new(BackupController::new(backup_svc));

        let today = today_iso();
        let month_start = month_start_iso();
        let current_month = current_month_iso();
        let six_months = months_from_today_iso(6);
        let one_month = months_from_today_iso(1);

        let mut app = Self {
            paths,
            controller: None,
            backup_ctrl,
            initial: None,
            snapshot: None,
            currency_digits: HashMap::new(),
            boot_error: None,
            status_text: "Backend…".to_string(),
            busy: false,
            maintenance: false,
            page: Page::Dashboard,
            redraw_epoch: 0,
            list_scroll: ListScroll::default(),
            toast: None,
            toast_seq: 0,
            modal: None,
            setup_user: String::new(),
            setup_book: "Personale".to_string(),
            setup_currency: "EUR".to_string(),
            dash_start: month_start.clone(),
            dash_end: today.clone(),
            dash_as_of: today.clone(),
            dash_report: None,
            tx_tab: 0,
            exp_account: String::new(),
            exp_category: String::new(),
            exp_payee_text: String::new(),
            exp_payee_id: None,
            exp_payee_suggestions: Vec::new(),
            exp_amount: String::new(),
            exp_date: today.clone(),
            exp_time: String::new(),
            exp_desc: String::new(),
            inc_account: String::new(),
            inc_category: String::new(),
            inc_payee_text: String::new(),
            inc_payee_id: None,
            inc_payee_suggestions: Vec::new(),
            inc_amount: String::new(),
            inc_date: today.clone(),
            inc_time: String::new(),
            inc_desc: String::new(),
            trf_source: String::new(),
            trf_dest: String::new(),
            trf_amount: String::new(),
            trf_date: today.clone(),
            trf_time: String::new(),
            trf_desc: String::new(),
            acc_create_tab: 0,
            acc_overview_tab: 0,
            acc_type_help: false,
            acc_type: "ASSET".to_string(),
            acc_name: String::new(),
            acc_currency: "EUR".to_string(),
            acc_tracking_date: today.clone(),
            acc_tracking_time: String::new(),
            acc_opening_balance: String::new(),
            acc_opening_dir: "POSITIVE".to_string(),
            acc_placeholder: false,
            cat_type: "EXPENSE".to_string(),
            cat_name: String::new(),
            cat_parent: String::new(),
            cat_placeholder: false,
            hist_account: String::new(),
            hist_start: month_start,
            hist_end: today.clone(),
            hist_report: None,
            budget_period: current_month,
            budget_category: String::new(),
            budget_amount: String::new(),
            budget_status: None,
            fc_start: today.clone(),
            fc_end: six_months,
            fc_granularity: "MONTH".to_string(),
            fc_report: None,
            loan_caps: None,
            loans: Vec::new(),
            selected_loan_id: None,
            loan_plan: None,
            loan_payments: Vec::new(),
            loan_revisions: Vec::new(),
            loan_name: String::new(),
            loan_liability: String::new(),
            loan_mode: String::new(),
            loan_payment_acc: String::new(),
            loan_interest_acc: String::new(),
            loan_rate_type: "FIXED".to_string(),
            loan_amort_type: "FRENCH".to_string(),
            loan_recast: "REDUCE_PAYMENT".to_string(),
            loan_rate: String::new(),
            loan_term: "12".to_string(),
            loan_first_due: one_month,
            loan_funding_acc: String::new(),
            loan_principal: String::new(),
            loan_start_date: today.clone(),
            loan_custom_amount: String::new(),
            loan_custom_recast: String::new(),
            loan_var_eff_date: today.clone(),
            loan_var_rate: String::new(),
            sched_kind: "EXPENSE".to_string(),
            sched_source: String::new(),
            sched_counter: String::new(),
            sched_amount: String::new(),
            sched_freq: "MONTHLY".to_string(),
            sched_interval: "1".to_string(),
            sched_start: today.clone(),
            sched_end: String::new(),
            sched_desc: String::new(),
            sched_as_of: today.clone(),
            schedules: Vec::new(),
            tools_tab: 0,
            backups: Vec::new(),
            fx_currency: String::new(),
            fx_date: today,
            fx_rate: String::new(),
            fx_rates: Vec::new(),
            import_account: String::new(),
            import_source: String::new(),
            import_review_mode: "FULL_REVIEW".to_string(),
            import_batches: Vec::new(),
            import_batch_id: None,
            import_page_index: 0,
            import_rows: Vec::new(),
            import_has_next: false,
            import_row_kind: HashMap::new(),
            import_row_counter: HashMap::new(),
            opt_currencies_all: Vec::new(),
            opt_currencies_foreign: Vec::new(),
            opt_balance_postable: Vec::new(),
            opt_balance_all: Vec::new(),
            opt_exp_counters: Vec::new(),
            opt_inc_counters: Vec::new(),
            opt_trf_counters: Vec::new(),
            opt_acc_types: vec![
                ChoiceOption::new("ASSET", "Conto / disponibilità"),
                ChoiceOption::new("LIABILITY", "Debito / passività"),
            ],
            opt_cat_types: vec![
                ChoiceOption::new("EXPENSE", "Categoria di spesa"),
                ChoiceOption::new("INCOME", "Categoria di entrata"),
            ],
            opt_opening_dirs: Vec::new(),
            opt_cat_parents: Vec::new(),
            opt_budget_targets: Vec::new(),
            opt_granularities: vec![
                ChoiceOption::new("MONTH", "Mese"),
                ChoiceOption::new("DAY", "Giorno"),
                ChoiceOption::new("YEAR", "Anno"),
            ],
            opt_loan_liabilities: Vec::new(),
            opt_loan_modes: Vec::new(),
            opt_loan_payment_accs: Vec::new(),
            opt_loan_funding_accs: Vec::new(),
            opt_loan_interest_accs: Vec::new(),
            opt_loan_rate_types: vec![
                ChoiceOption::new("FIXED", "Fisso"),
                ChoiceOption::new("VARIABLE", "Variabile"),
            ],
            opt_loan_amort_types: vec![
                ChoiceOption::new("FRENCH", "Francese · rata tendenzialmente costante"),
                ChoiceOption::new("ITALIAN", "Italiano · capitale costante"),
                ChoiceOption::new("BULLET", "Bullet · capitale a scadenza"),
            ],
            opt_loan_recasts: Vec::new(),
            opt_loan_custom_recasts: Vec::new(),
            opt_sched_kinds: vec![
                ChoiceOption::new("EXPENSE", "Spesa"),
                ChoiceOption::new("INCOME", "Entrata"),
                ChoiceOption::new("REFUND", "Rimborso"),
                ChoiceOption::new("TRANSFER", "Giroconto"),
            ],
            opt_sched_counters: Vec::new(),
            opt_sched_freqs: vec![
                ChoiceOption::new("MONTHLY", "Mensile"),
                ChoiceOption::new("WEEKLY", "Settimanale"),
                ChoiceOption::new("DAILY", "Giornaliera"),
                ChoiceOption::new("YEARLY", "Annuale"),
            ],
            opt_review_modes: vec![
                ChoiceOption::new("FULL_REVIEW", "Revisione completa"),
                ChoiceOption::new("ASSISTED_REVIEW", "Revisione assistita"),
            ],
            opt_import_row_kinds: HashMap::new(),
            opt_import_row_counters: HashMap::new(),
            fresh: PageFreshness::default(),
        };
        app.refresh_opening_directions();
        app.boot();
        (app, Task::none())
    }

    pub fn title(&self) -> String {
        "Finance Tracker".to_string()
    }

    pub fn theme(&self) -> iced::Theme {
        suite_ui::theme::app_theme()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let close_sub = window::close_requests().map(Message::WindowCloseRequested);
        let key_sub = keyboard::listen().filter_map(|event| {
            let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
                return None;
            };
            let is_ctrl = modifiers.control();
            match key {
                keyboard::Key::Named(keyboard::key::Named::Escape) => {
                    Some(Message::KeyboardShortcut(key, modifiers))
                }
                keyboard::Key::Named(keyboard::key::Named::F5) => {
                    Some(Message::KeyboardShortcut(key, modifiers))
                }
                keyboard::Key::Character(ref c)
                    if is_ctrl && (c == "q" || c == "Q" || c == "r" || c == "R") =>
                {
                    Some(Message::KeyboardShortcut(key, modifiers))
                }
                _ => None,
            }
        });
        let sig_sub = Subscription::run(posix_signal_stream);
        Subscription::batch([close_sub, key_sub, sig_sub])
    }

    pub fn has_book(&self) -> bool {
        self.initial.as_ref().is_some_and(|i| !i.needs_setup) && self.snapshot.is_some()
    }

    pub fn base_currency(&self) -> &str {
        self.snapshot
            .as_ref()
            .map(|s| s.book.base_currency_code.as_str())
            .unwrap_or("EUR")
    }

    pub fn fmt_money(&self, minor: Option<i64>, currency: &str) -> String {
        let Some(m) = minor else {
            return format_money(None, currency, 0);
        };
        if currency.is_empty() {
            return "—".to_string();
        }
        let Some(&digits) = self.currency_digits.get(currency) else {
            return "—".to_string();
        };
        format_money(Some(m), currency, digits)
    }

    pub fn fmt_bps(&self, bps: Option<i64>) -> String {
        format_percent_bps(bps)
    }

    pub fn category_path_for(&self, acc: &AccountView) -> String {
        let Some(snap) = self.snapshot.as_ref() else {
            return acc.name.clone();
        };
        let mut names = vec![acc.name.as_str()];
        let mut cur = acc;
        let mut seen = std::collections::HashSet::new();
        seen.insert(acc.id);
        while let Some(pid) = cur.parent_id {
            if !seen.insert(pid) {
                break;
            }
            if let Some(parent) = snap.accounts.iter().find(|a| a.id == pid) {
                names.push(parent.name.as_str());
                cur = parent;
            } else {
                break;
            }
        }
        names.reverse();
        names.join(" › ")
    }

    pub fn account_label(&self, acc: &AccountView) -> String {
        if acc.account_type.is_category() {
            self.category_path_for(acc)
        } else if let Some(ref ccy) = acc.currency {
            format!("{} · {}", acc.name, ccy)
        } else {
            acc.name.clone()
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>, bad: bool) -> Task<Message> {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some((msg.into(), bad, seq));
        Task::perform(
            async move {
                tokio::time::sleep(Duration::from_millis(3600)).await;
                seq
            },
            Message::DismissToast,
        )
    }

    fn boot(&mut self) {
        self.boot_error = None;
        if let Err(err) = self.paths.ensure_directories() {
            self.boot_error = Some(format!("Impossibile creare directory dati: {err}"));
            return;
        }
        let settings = SettingsStore::new(&self.paths.settings_path).load();
        let mut db = Database::new(&self.paths.database_path);
        let init_res = (|| -> ft_domain::Result<AppController> {
            db.open()?;
            db.migrate()?;
            db.integrity_check()?;
            Ok(AppController::new(db, settings))
        })();
        match init_res {
            Ok(ctrl) => {
                self.controller = Some(ctrl);
                if let Err(err) = self.reload_initial_and_snapshot() {
                    self.boot_error = Some(err.to_string());
                } else {
                    self.status_text = "Backend connesso".to_string();
                }
            }
            Err(err) => {
                error!("Finance Tracker boot error: {err}");
                self.boot_error = Some(err.to_string());
            }
        }
    }

    fn reload_initial_and_snapshot(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let init = ctrl.initial_state()?;
        self.currency_digits.clear();
        for c in &init.currencies {
            self.currency_digits
                .insert(c.code.clone(), c.minor_unit_digits);
        }
        self.setup_currency = init.book_currency.clone();
        self.import_review_mode = init.reconciliation_review_mode.clone();
        let snap = if init.needs_setup {
            None
        } else {
            Some(ctrl.snapshot()?)
        };
        self.initial = Some(init);
        self.snapshot = snap;
        if let Some(s) = self.snapshot.as_ref() {
            self.acc_currency = s.book.base_currency_code.clone();
        }
        self.rebuild_common_options();
        self.fresh.clear();
        if self.has_book() {
            let _ = self.reload_active_page(true);
        }
        Ok(())
    }

    fn apply_new_snapshot(&mut self, snap: AppSnapshot) {
        self.snapshot = Some(snap);
        self.rebuild_common_options();
        self.fresh.clear();
        let _ = self.reload_active_page(true);
    }

    fn rebuild_common_options(&mut self) {
        let base = self.base_currency().to_string();
        if let Some(ref init) = self.initial {
            self.opt_currencies_all = init
                .currencies
                .iter()
                .map(|c| ChoiceOption::new(&c.code, &c.code))
                .collect();
            self.opt_currencies_foreign = init
                .currencies
                .iter()
                .filter(|c| c.code != base)
                .map(|c| ChoiceOption::new(&c.code, &c.code))
                .collect();
            keep_or_first(&mut self.setup_currency, &self.opt_currencies_all);
            keep_or_first(&mut self.acc_currency, &self.opt_currencies_all);
            keep_or_first(&mut self.fx_currency, &self.opt_currencies_foreign);
        }

        if let Some(ref snap) = self.snapshot {
            let mut postable = Vec::new();
            let mut all_bal = Vec::new();
            for acc in &snap.accounts {
                if acc.account_type.is_balance() {
                    let opt = ChoiceOption::new(acc.id.to_string(), self.account_label(acc));
                    if !acc.archived && !acc.placeholder {
                        postable.push(opt.clone());
                    }
                    all_bal.push(opt);
                }
            }
            self.opt_balance_postable = postable;
            self.opt_balance_all = all_bal;

            keep_or_first(&mut self.exp_account, &self.opt_balance_postable);
            keep_or_first(&mut self.inc_account, &self.opt_balance_postable);
            keep_or_first(&mut self.trf_source, &self.opt_balance_postable);
            keep_or_first(&mut self.sched_source, &self.opt_balance_postable);
            keep_or_first(&mut self.import_account, &self.opt_balance_postable);
            keep_or_first(&mut self.hist_account, &self.opt_balance_all);

            self.refresh_tx_counters();
            self.refresh_sched_counters();
            self.refresh_cat_parents();
        }
    }

    fn counter_options_for(&self, source_id_str: &str, kind: &str) -> Vec<ChoiceOption> {
        let Ok(sid) = source_id_str.parse::<i64>() else {
            return Vec::new();
        };
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let Some(src) = snap.accounts.iter().find(|a| a.id == sid) else {
            return Vec::new();
        };
        let Some(allowed) = src.posting_capabilities.get(kind) else {
            return Vec::new();
        };
        snap.accounts
            .iter()
            .filter(|a| allowed.contains(&a.id))
            .map(|a| ChoiceOption::new(a.id.to_string(), self.account_label(a)))
            .collect()
    }

    fn id_options(&self, ids: &[i64]) -> Vec<ChoiceOption> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        snap.accounts
            .iter()
            .filter(|a| ids.contains(&a.id))
            .map(|a| ChoiceOption::new(a.id.to_string(), self.account_label(a)))
            .collect()
    }

    fn refresh_tx_counters(&mut self) {
        self.opt_exp_counters = self.counter_options_for(&self.exp_account, "EXPENSE");
        self.opt_inc_counters = self.counter_options_for(&self.inc_account, "INCOME");
        self.opt_trf_counters = self.counter_options_for(&self.trf_source, "TRANSFER");
        keep_or_first(&mut self.exp_category, &self.opt_exp_counters);
        keep_or_first(&mut self.inc_category, &self.opt_inc_counters);
        keep_or_first(&mut self.trf_dest, &self.opt_trf_counters);
    }

    fn refresh_sched_counters(&mut self) {
        self.opt_sched_counters = self.counter_options_for(&self.sched_source, &self.sched_kind);
        keep_or_first(&mut self.sched_counter, &self.opt_sched_counters);
    }

    fn refresh_opening_directions(&mut self) {
        self.opt_opening_dirs = if self.acc_type == "LIABILITY" {
            vec![
                ChoiceOption::new("NEGATIVE", "Debito da pagare (−)"),
                ChoiceOption::new("POSITIVE", "Credito a tuo favore (+)"),
            ]
        } else {
            vec![
                ChoiceOption::new("POSITIVE", "Saldo disponibile (+)"),
                ChoiceOption::new("NEGATIVE", "Saldo in rosso (−)"),
            ]
        };
        self.acc_opening_dir = self.opt_opening_dirs[0].value.clone();
    }

    fn refresh_cat_parents(&mut self) {
        let mut opts = vec![ChoiceOption::new("", "Nessuna (categoria principale)")];
        if let Some(ref snap) = self.snapshot {
            let target_type = if self.cat_type == "INCOME" {
                AccountType::Income
            } else {
                AccountType::Expense
            };
            let mut items: Vec<(String, i64, bool)> = snap
                .accounts
                .iter()
                .filter(|a| a.account_type == target_type && !a.archived)
                .map(|a| (self.category_path_for(a), a.id, a.placeholder))
                .collect();
            items.sort_by_key(|a| a.0.to_lowercase());
            for (path, id, ph) in items {
                let lbl = if ph {
                    format!("{path} · contenitore")
                } else {
                    path
                };
                opts.push(ChoiceOption::new(id.to_string(), lbl));
            }
        }
        self.opt_cat_parents = opts;
        keep_or_first(&mut self.cat_parent, &self.opt_cat_parents);
    }

    fn current_db_token(&self) -> Option<DbFreshToken> {
        self.controller
            .as_ref()
            .and_then(|c| c.db_freshness_token().ok())
    }

    fn reload_active_page(&mut self, force: bool) -> ft_domain::Result<()> {
        if !self.has_book() {
            return Ok(());
        }
        let tok = if force { None } else { self.current_db_token() };
        match self.page {
            Page::Dashboard => {
                if let Some(t) = tok
                    && self.dash_report.is_some()
                    && self.fresh.dashboard.as_ref().is_some_and(|(ft, s, e, a)| {
                        *ft == t
                            && s == &self.dash_start
                            && e == &self.dash_end
                            && a == &self.dash_as_of
                    })
                {
                    return Ok(());
                }
                self.reload_dashboard()
            }
            Page::Transactions => Ok(()),
            Page::Accounts => Ok(()),
            Page::Budgets => {
                if let Some(t) = tok
                    && self.budget_status.is_some()
                    && self
                        .fresh
                        .budgets
                        .as_ref()
                        .is_some_and(|(ft, p)| *ft == t && p == &self.budget_period)
                {
                    return Ok(());
                }
                self.reload_budgets()
            }
            Page::Forecast => {
                if let Some(t) = tok
                    && self.fc_report.is_some()
                    && self.fresh.forecast.as_ref().is_some_and(|(ft, s, e, g)| {
                        *ft == t
                            && s == &self.fc_start
                            && e == &self.fc_end
                            && g == &self.fc_granularity
                    })
                {
                    return Ok(());
                }
                self.reload_forecast()
            }
            Page::Loans => {
                if let Some(t) = tok
                    && self.loan_caps.is_some()
                    && self.fresh.loans == Some((t, self.selected_loan_id))
                {
                    return Ok(());
                }
                self.reload_loans()
            }
            Page::Scheduled => {
                if let Some(t) = tok
                    && self.fresh.scheduled == Some(t)
                {
                    return Ok(());
                }
                self.reload_scheduled()
            }
            Page::Tools => self.reload_tools(force),
        }
    }

    fn reload_dashboard(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        self.dash_report =
            Some(ctrl.dashboard(&self.dash_start, &self.dash_end, &self.dash_as_of)?);
        self.fresh.dashboard = tok.map(|t| {
            (
                t,
                self.dash_start.clone(),
                self.dash_end.clone(),
                self.dash_as_of.clone(),
            )
        });
        Ok(())
    }

    fn reload_budgets(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        let st = ctrl.budget_status(&self.budget_period)?;
        self.opt_budget_targets = st
            .targets
            .iter()
            .map(|t| {
                let mut lbl = t.category_path.clone();
                if t.placeholder {
                    lbl.push_str(" · gruppo");
                }
                if t.has_budget {
                    lbl.push_str(" · budget esistente");
                }
                ChoiceOption::new(t.category_account_id.to_string(), lbl)
            })
            .collect();
        keep_or_first(&mut self.budget_category, &self.opt_budget_targets);
        self.budget_status = Some(st);
        self.fresh.budgets = tok.map(|t| (t, self.budget_period.clone()));
        Ok(())
    }

    fn reload_forecast(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        self.fc_report = Some(ctrl.forecast(&self.fc_start, &self.fc_end, &self.fc_granularity)?);
        self.fresh.forecast = tok.map(|t| {
            (
                t,
                self.fc_start.clone(),
                self.fc_end.clone(),
                self.fc_granularity.clone(),
            )
        });
        Ok(())
    }

    fn reload_loans(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        let caps = ctrl.loan_capabilities()?;
        let loans = ctrl.list_loans()?;
        self.opt_loan_liabilities = caps
            .targets
            .iter()
            .map(|t| {
                ChoiceOption::new(
                    t.liability_account_id.to_string(),
                    format!("{} · {}", t.name, t.currency),
                )
            })
            .collect();
        self.opt_loan_interest_accs = caps
            .interest_expense_accounts
            .iter()
            .map(|a| ChoiceOption::new(a.id.to_string(), &a.name))
            .collect();
        keep_or_first(&mut self.loan_liability, &self.opt_loan_liabilities);
        keep_or_first(&mut self.loan_interest_acc, &self.opt_loan_interest_accs);
        self.loan_caps = Some(caps);
        self.refresh_loan_target_options();

        self.loans = loans;
        let keep_id = self
            .selected_loan_id
            .filter(|id| self.loans.iter().any(|l| l.id == *id))
            .or_else(|| self.loans.first().map(|l| l.id));
        if let Some(lid) = keep_id {
            self.load_loan_detail(lid)?;
        } else {
            self.selected_loan_id = None;
            self.loan_plan = None;
            self.loan_payments.clear();
            self.loan_revisions.clear();
        }
        self.fresh.loans = tok.map(|t| (t, self.selected_loan_id));
        Ok(())
    }

    fn refresh_loan_target_options(&mut self) {
        let target_info = self.loan_caps.as_ref().and_then(|caps| {
            let lid = self.loan_liability.parse::<i64>().ok()?;
            caps.targets
                .iter()
                .find(|t| t.liability_account_id == lid)
                .cloned()
        });
        if let Some(t) = target_info {
            self.opt_loan_payment_accs = self.id_options(&t.payment_account_ids);
            self.opt_loan_funding_accs = self.id_options(&t.funding_account_ids);
            self.opt_loan_modes = t
                .allowed_modes
                .iter()
                .map(|m| {
                    let lbl = match m.as_str() {
                        "NEW_DISBURSEMENT" => "Nuova erogazione",
                        "EXISTING_BALANCE" => "Saldo già presente",
                        other => other,
                    };
                    ChoiceOption::new(m, lbl)
                })
                .collect();
        } else {
            self.opt_loan_payment_accs.clear();
            self.opt_loan_funding_accs.clear();
            self.opt_loan_modes.clear();
        }
        keep_or_first(&mut self.loan_payment_acc, &self.opt_loan_payment_accs);
        keep_or_first(&mut self.loan_funding_acc, &self.opt_loan_funding_accs);
        keep_or_first(&mut self.loan_mode, &self.opt_loan_modes);
        self.refresh_loan_recast_options();
    }

    fn refresh_loan_recast_options(&mut self) {
        self.opt_loan_recasts =
            self.recast_options_for(&self.loan_rate_type, &self.loan_amort_type);
        keep_or_first(&mut self.loan_recast, &self.opt_loan_recasts);
    }

    fn recast_options_for(&self, rate_type: &str, amort_type: &str) -> Vec<ChoiceOption> {
        let Some(ref caps) = self.loan_caps else {
            return Vec::new();
        };
        let combo = caps.policy_combinations.iter().find(|c| {
            c.rate_type.as_str() == rate_type && c.amortization_type.as_str() == amort_type
        });
        let Some(c) = combo else {
            return Vec::new();
        };
        c.recast_strategies
            .iter()
            .map(|r| {
                let lbl = match r.as_str() {
                    "REDUCE_PAYMENT" => "Ricalcola rata · scadenza invariata",
                    "REDUCE_TERM" => "Mantieni rata · riduci durata",
                    other => other,
                };
                ChoiceOption::new(r.as_str(), lbl)
            })
            .collect()
    }

    fn load_loan_detail(&mut self, loan_id: i64) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let Some(loan) = self.loans.iter().find(|l| l.id == loan_id).cloned() else {
            return Ok(());
        };
        let changed = self.selected_loan_id != Some(loan_id) || self.loan_var_eff_date.is_empty();
        if self.selected_loan_id != Some(loan_id) {
            self.list_scroll.snap_to_top(ListKey::LoanPlan);
            self.list_scroll.snap_to_top(ListKey::LoanPayments);
        }
        self.selected_loan_id = Some(loan_id);
        self.loan_plan = Some(ctrl.loan_plan(loan_id)?);
        self.loan_payments = ctrl.loan_payments(loan_id)?;
        self.loan_revisions = ctrl.loan_rate_revisions(loan_id)?;
        self.opt_loan_custom_recasts =
            self.recast_options_for(loan.rate_type.as_str(), loan.amortization_type.as_str());
        keep_or_first(&mut self.loan_custom_recast, &self.opt_loan_custom_recasts);
        if changed {
            self.loan_var_eff_date = loan.next_due_date.unwrap_or_else(today_iso);
        }
        Ok(())
    }

    fn reload_scheduled(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        self.schedules = ctrl.list_scheduled_transactions()?;
        self.fresh.scheduled = tok;
        Ok(())
    }

    fn reload_backups(&mut self) -> ft_domain::Result<()> {
        self.backups = self.backup_ctrl.list_backups()?;
        Ok(())
    }

    fn reload_fx_rates(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        self.fx_rates = ctrl.list_fx_rates()?;
        self.fresh.fx_rates = tok;
        Ok(())
    }

    fn reload_reconciliation(&mut self) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let tok = ctrl.db_freshness_token().ok();
        self.import_batches = ctrl.list_import_batches()?;
        if let Some(bid) = self.import_batch_id {
            self.load_import_batch(bid, self.import_page_index)?;
        }
        self.fresh.reconciliation = tok.map(|t| (t, self.import_batch_id, self.import_page_index));
        Ok(())
    }

    fn reload_tools(&mut self, force: bool) -> ft_domain::Result<()> {
        self.reload_backups()?;
        let tok = if force { None } else { self.current_db_token() };
        if tok.is_none() || self.fresh.fx_rates != tok {
            self.reload_fx_rates()?;
        }
        if tok.is_none()
            || self.fresh.reconciliation
                != tok.map(|t| (t, self.import_batch_id, self.import_page_index))
        {
            self.reload_reconciliation()?;
        }
        Ok(())
    }

    fn load_import_batch(&mut self, batch_id: i64, page_idx: i64) -> ft_domain::Result<()> {
        let Some(ctrl) = self.controller.as_ref() else {
            return Ok(());
        };
        let rows = ctrl.import_batch_rows(
            batch_id,
            page_idx * IMPORT_PAGE_SIZE,
            Some(IMPORT_PAGE_SIZE + 1),
        )?;
        self.apply_import_batch_rows(batch_id, page_idx, rows);
        Ok(())
    }

    fn apply_import_batch_rows(
        &mut self,
        batch_id: i64,
        page_idx: i64,
        mut rows: Vec<ImportRowView>,
    ) {
        let batch_changed = self.import_batch_id != Some(batch_id);
        let page_changed = self.import_page_index != page_idx;
        if batch_changed || page_changed {
            self.list_scroll.snap_to_top(ListKey::ImportRows);
        }
        self.import_batch_id = Some(batch_id);
        self.import_page_index = page_idx;
        self.import_has_next = rows.len() > IMPORT_PAGE_SIZE as usize;
        rows.truncate(IMPORT_PAGE_SIZE as usize);
        if batch_changed {
            let active_ids: std::collections::HashSet<i64> = rows.iter().map(|r| r.id).collect();
            self.import_row_kind.retain(|id, _| active_ids.contains(id));
            self.import_row_counter
                .retain(|id, _| active_ids.contains(id));
        }
        self.import_rows = rows;
        self.rebuild_import_row_options();
        self.redraw_epoch = self.redraw_epoch.wrapping_add(1);
    }

    fn rebuild_import_row_options(&mut self) {
        self.opt_import_row_kinds.clear();
        self.opt_import_row_counters.clear();
        // Memoize `id_options` by allowed-account slice across rows in the batch and share
        // `Arc<[ChoiceOption]>` slices so 100 rows allocate ~70 strings instead of ~7,000.
        let mut counter_cache: HashMap<Vec<i64>, Arc<[ChoiceOption]>> = HashMap::new();
        let mut kind_cache: HashMap<Vec<String>, Arc<[ChoiceOption]>> = HashMap::new();
        for row_idx in 0..self.import_rows.len() {
            self.rebuild_import_row_at(row_idx, &mut kind_cache, &mut counter_cache);
        }
    }

    fn rebuild_single_import_row_options(&mut self, row_id: i64) {
        let Some(row_idx) = self.import_rows.iter().position(|r| r.id == row_id) else {
            return;
        };
        let mut kind_cache = HashMap::new();
        let mut counter_cache = HashMap::new();
        self.rebuild_import_row_at(row_idx, &mut kind_cache, &mut counter_cache);
    }

    fn rebuild_import_row_at(
        &mut self,
        row_idx: usize,
        kind_cache: &mut HashMap<Vec<String>, Arc<[ChoiceOption]>>,
        counter_cache: &mut HashMap<Vec<i64>, Arc<[ChoiceOption]>>,
    ) {
        let row_id = self.import_rows[row_idx].id;
        let mut kinds: Vec<String> = self.import_rows[row_idx]
            .posting_capabilities
            .keys()
            .cloned()
            .collect();
        kinds.sort();
        let k_opts = Arc::clone(kind_cache.entry(kinds).or_insert_with_key(|ks| {
            let built: Vec<ChoiceOption> = ks
                .iter()
                .map(|k| ChoiceOption::new(k, kind_label(k)))
                .collect();
            Arc::from(built)
        }));
        let sel_kind = self
            .import_row_kind
            .entry(row_id)
            .or_insert_with(|| k_opts.first().map(|o| o.value.clone()).unwrap_or_default());
        keep_or_first(sel_kind, &k_opts);
        let sel_kind_val = sel_kind.clone();
        let allowed_ids: Vec<i64> = self.import_rows[row_idx]
            .posting_capabilities
            .get(sel_kind_val.as_str())
            .cloned()
            .unwrap_or_default();
        let c_opts = if let Some(cached) = counter_cache.get(&allowed_ids) {
            Arc::clone(cached)
        } else {
            let built: Arc<[ChoiceOption]> = Arc::from(self.id_options(&allowed_ids));
            counter_cache.insert(allowed_ids, Arc::clone(&built));
            built
        };
        let sel_cnt = self
            .import_row_counter
            .entry(row_id)
            .or_insert_with(|| c_opts.first().map(|o| o.value.clone()).unwrap_or_default());
        keep_or_first(sel_cnt, &c_opts);
        self.opt_import_row_kinds.insert(row_id, k_opts);
        self.opt_import_row_counters.insert(row_id, c_opts);
    }

    fn reject_if_maintenance(&mut self) -> Option<Task<Message>> {
        if self.maintenance {
            Some(self.show_toast("Operazione sui dati in corso… riprova al termine.", true))
        } else {
            None
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle_message(message);
        match self.list_scroll.take_snap_tasks() {
            Some(snaps) => Task::batch([task, snaps]),
            None => task,
        }
    }

    fn handle_message(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::RetryBoot => {
                self.boot();
                Task::none()
            }
            Message::SelectPage(p) => {
                if self.page != p {
                    self.list_scroll.reset_all();
                }
                self.page = p;
                if let Err(err) = self.reload_active_page(false) {
                    return self.show_toast(err.to_string(), true);
                }
                Task::none()
            }
            Message::ListScrolled(key, y) => {
                self.list_scroll.scrolled(key, y);
                Task::none()
            }
            Message::RefreshAll => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                match self.reload_initial_and_snapshot() {
                    Ok(()) => Task::none(),
                    Err(err) => self.show_toast(err.to_string(), true),
                }
            }
            Message::DismissToast(seq) => {
                if self.toast.as_ref().is_some_and(|t| t.2 == seq) {
                    self.toast = None;
                }
                Task::none()
            }
            Message::WindowCloseRequested(_id) => {
                if self.busy || self.maintenance {
                    return self.show_toast(
                        "Attendi il completamento dell'importazione, del backup o del ripristino prima di chiudere Finance Tracker.",
                        true,
                    );
                }
                if let Some(ctrl) = self.controller.as_mut() {
                    ctrl.database_mut().close();
                }
                iced::exit()
            }
            Message::SignalShutdown => {
                info!("Received shutdown signal; closing database cleanly");
                if !self.busy && !self.maintenance {
                    if let Some(ctrl) = self.controller.as_mut() {
                        ctrl.database_mut().close();
                    }
                    return iced::exit();
                }
                self.show_toast("Chiusura differita: operazione sui dati in corso.", true)
            }
            Message::KeyboardShortcut(key, modifiers) => match key {
                keyboard::Key::Named(keyboard::key::Named::Escape) => {
                    self.modal = None;
                    Task::none()
                }
                keyboard::Key::Named(keyboard::key::Named::F5) => self.update(Message::RefreshAll),
                keyboard::Key::Character(c) if modifiers.control() && (c == "r" || c == "R") => {
                    self.update(Message::RefreshAll)
                }
                keyboard::Key::Character(c) if modifiers.control() && (c == "q" || c == "Q") => {
                    if self.busy || self.maintenance {
                        return self.show_toast(
                            "Attendi il completamento dell'importazione, del backup o del ripristino prima di chiudere Finance Tracker.",
                            true,
                        );
                    }
                    if let Some(ctrl) = self.controller.as_mut() {
                        ctrl.database_mut().close();
                    }
                    iced::exit()
                }
                _ => Task::none(),
            },
            Message::ModalInputChanged(val) => {
                if let Some(
                    ModalState::PromptRename { value, .. }
                    | ModalState::PromptReversalDate { value, .. },
                ) = self.modal.as_mut()
                {
                    *value = val;
                }
                Task::none()
            }
            Message::ModalCancel => {
                self.modal = None;
                Task::none()
            }
            Message::ModalAccept => {
                let Some(modal) = self.modal.take() else {
                    return Task::none();
                };
                match modal {
                    ModalState::PromptRename { account_id, value } => {
                        if let Some(t) = self.reject_if_maintenance() {
                            return t;
                        }
                        let res = self
                            .controller
                            .as_ref()
                            .ok_or_else(|| "Backend non pronto".to_string())
                            .and_then(|c| {
                                c.rename_account(account_id, &value)
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok(snap) => {
                                self.apply_new_snapshot(snap);
                                self.show_toast("Nome aggiornato", false)
                            }
                            Err(msg) => self.show_toast(msg, true),
                        }
                    }
                    ModalState::PromptReversalDate {
                        transaction_id,
                        value,
                    } => {
                        if let Some(t) = self.reject_if_maintenance() {
                            return t;
                        }
                        let res = self
                            .controller
                            .as_ref()
                            .ok_or_else(|| "Backend non pronto".to_string())
                            .and_then(|c| {
                                c.reverse_transaction(transaction_id, Some(&value))
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok((_, snap)) => {
                                self.apply_new_snapshot(snap);
                                self.show_toast("Transazione stornata", false)
                            }
                            Err(msg) => self.show_toast(msg, true),
                        }
                    }
                    ModalState::ConfirmReversal { transaction_id } => {
                        if let Some(t) = self.reject_if_maintenance() {
                            return t;
                        }
                        let res = self
                            .controller
                            .as_ref()
                            .ok_or_else(|| "Backend non pronto".to_string())
                            .and_then(|c| {
                                c.reverse_transaction(transaction_id, None)
                                    .map_err(|e| e.to_string())
                            });
                        match res {
                            Ok((_, snap)) => {
                                self.apply_new_snapshot(snap);
                                self.show_toast("Transazione stornata", false)
                            }
                            Err(msg) => self.show_toast(msg, true),
                        }
                    }
                    ModalState::ConfirmManagedRestore { name } => self.start_managed_restore(name),
                    ModalState::ConfirmExternalRestore => self.start_external_restore(),
                }
            }
            Message::BgDone(outcome) => self.handle_bg_done(outcome),

            // ---- Setup ----
            Message::SetupUserChanged(v) => {
                self.setup_user = v;
                Task::none()
            }
            Message::SetupBookChanged(v) => {
                self.setup_book = v;
                Task::none()
            }
            Message::SetupCurrencySelected(v) => {
                self.setup_currency = v;
                Task::none()
            }
            Message::SetupSubmit => {
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.setup(&self.setup_user, &self.setup_book, &self.setup_currency)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok(_) => {
                        self.page = Page::Dashboard;
                        if let Err(err) = self.reload_initial_and_snapshot() {
                            return self.show_toast(err.to_string(), true);
                        }
                        self.show_toast("Book creato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }

            // ---- Dashboard ----
            Message::DashStartChanged(v) => {
                self.dash_start = v;
                Task::none()
            }
            Message::DashEndChanged(v) => {
                self.dash_end = v;
                Task::none()
            }
            Message::DashAsOfChanged(v) => {
                self.dash_as_of = v;
                Task::none()
            }
            Message::DashApply => match self.reload_dashboard() {
                Ok(()) => Task::none(),
                Err(err) => self.show_toast(err.to_string(), true),
            },

            // ---- Transactions ----
            Message::TxTabSelected(i) => {
                self.tx_tab = i;
                Task::none()
            }
            Message::ExpAccountSelected(v) => {
                self.exp_account = v;
                self.refresh_tx_counters();
                Task::none()
            }
            Message::ExpCategorySelected(v) => {
                self.exp_category = v;
                Task::none()
            }
            Message::ExpPayeeChanged(v) => {
                self.exp_payee_text = v.clone();
                self.exp_payee_id = None;
                self.exp_payee_suggestions = if v.trim().is_empty() {
                    Vec::new()
                } else {
                    self.controller
                        .as_ref()
                        .and_then(|c| c.suggest_payees(&v).ok())
                        .unwrap_or_default()
                };
                Task::none()
            }
            Message::ExpPayeePicked(id, name) => {
                self.exp_payee_id = Some(id);
                self.exp_payee_text = name;
                self.exp_payee_suggestions.clear();
                Task::none()
            }
            Message::ExpAmountChanged(v) => {
                self.exp_amount = v;
                Task::none()
            }
            Message::ExpDateChanged(v) => {
                self.exp_date = v;
                Task::none()
            }
            Message::ExpTimeChanged(v) => {
                self.exp_time = v;
                Task::none()
            }
            Message::ExpDescChanged(v) => {
                self.exp_desc = v;
                Task::none()
            }
            Message::ExpSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<AppSnapshot, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let src = parse_id(&self.exp_account)?;
                    let cat = parse_id(&self.exp_category)?;
                    let (_, snap) = ctrl
                        .create_expense(
                            src,
                            cat,
                            &self.exp_amount,
                            &self.exp_date,
                            opt_str(&self.exp_time),
                            &self.exp_desc,
                            self.exp_payee_id,
                            opt_str(&self.exp_payee_text),
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(snap)
                })();
                match res {
                    Ok(snap) => {
                        self.exp_amount.clear();
                        self.exp_time.clear();
                        self.exp_desc.clear();
                        self.exp_payee_text.clear();
                        self.exp_payee_id = None;
                        self.exp_payee_suggestions.clear();
                        self.apply_new_snapshot(snap);
                        self.show_toast("Spesa registrata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::IncAccountSelected(v) => {
                self.inc_account = v;
                self.refresh_tx_counters();
                Task::none()
            }
            Message::IncCategorySelected(v) => {
                self.inc_category = v;
                Task::none()
            }
            Message::IncPayeeChanged(v) => {
                self.inc_payee_text = v.clone();
                self.inc_payee_id = None;
                self.inc_payee_suggestions = if v.trim().is_empty() {
                    Vec::new()
                } else {
                    self.controller
                        .as_ref()
                        .and_then(|c| c.suggest_payees(&v).ok())
                        .unwrap_or_default()
                };
                Task::none()
            }
            Message::IncPayeePicked(id, name) => {
                self.inc_payee_id = Some(id);
                self.inc_payee_text = name;
                self.inc_payee_suggestions.clear();
                Task::none()
            }
            Message::IncAmountChanged(v) => {
                self.inc_amount = v;
                Task::none()
            }
            Message::IncDateChanged(v) => {
                self.inc_date = v;
                Task::none()
            }
            Message::IncTimeChanged(v) => {
                self.inc_time = v;
                Task::none()
            }
            Message::IncDescChanged(v) => {
                self.inc_desc = v;
                Task::none()
            }
            Message::IncSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<AppSnapshot, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let dest = parse_id(&self.inc_account)?;
                    let cat = parse_id(&self.inc_category)?;
                    let (_, snap) = ctrl
                        .create_income(
                            dest,
                            cat,
                            &self.inc_amount,
                            &self.inc_date,
                            opt_str(&self.inc_time),
                            &self.inc_desc,
                            self.inc_payee_id,
                            opt_str(&self.inc_payee_text),
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(snap)
                })();
                match res {
                    Ok(snap) => {
                        self.inc_amount.clear();
                        self.inc_time.clear();
                        self.inc_desc.clear();
                        self.inc_payee_text.clear();
                        self.inc_payee_id = None;
                        self.inc_payee_suggestions.clear();
                        self.apply_new_snapshot(snap);
                        self.show_toast("Entrata registrata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::TrfSourceSelected(v) => {
                self.trf_source = v;
                self.refresh_tx_counters();
                Task::none()
            }
            Message::TrfDestSelected(v) => {
                self.trf_dest = v;
                Task::none()
            }
            Message::TrfAmountChanged(v) => {
                self.trf_amount = v;
                Task::none()
            }
            Message::TrfDateChanged(v) => {
                self.trf_date = v;
                Task::none()
            }
            Message::TrfTimeChanged(v) => {
                self.trf_time = v;
                Task::none()
            }
            Message::TrfDescChanged(v) => {
                self.trf_desc = v;
                Task::none()
            }
            Message::TrfSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<AppSnapshot, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let src = parse_id(&self.trf_source)?;
                    let dst = parse_id(&self.trf_dest)?;
                    let (_, snap) = ctrl
                        .create_transfer(
                            src,
                            dst,
                            &self.trf_amount,
                            &self.trf_date,
                            opt_str(&self.trf_time),
                            &self.trf_desc,
                            None,
                            None,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(snap)
                })();
                match res {
                    Ok(snap) => {
                        self.trf_amount.clear();
                        self.trf_time.clear();
                        self.trf_desc.clear();
                        self.apply_new_snapshot(snap);
                        self.show_toast("Giroconto registrato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::RequestReverseTx(id, needs_date, tx_date) => {
                self.modal = if needs_date {
                    let next_day = add_days_iso(&tx_date, 1);
                    Some(ModalState::PromptReversalDate {
                        transaction_id: id,
                        value: next_day,
                    })
                } else {
                    Some(ModalState::ConfirmReversal { transaction_id: id })
                };
                Task::none()
            }

            // ---- Accounts ----
            Message::AccCreateTabSelected(i) => {
                self.acc_create_tab = i;
                Task::none()
            }
            Message::AccOverviewTabSelected(i) => {
                self.acc_overview_tab = i;
                Task::none()
            }
            Message::AccToggleTypeHelp => {
                self.acc_type_help = !self.acc_type_help;
                Task::none()
            }
            Message::AccTypeSelected(v) => {
                self.acc_type = v;
                self.refresh_opening_directions();
                Task::none()
            }
            Message::AccNameChanged(v) => {
                self.acc_name = v;
                Task::none()
            }
            Message::AccCurrencySelected(v) => {
                self.acc_currency = v;
                Task::none()
            }
            Message::AccTrackingDateChanged(v) => {
                self.acc_tracking_date = v;
                Task::none()
            }
            Message::AccTrackingTimeChanged(v) => {
                self.acc_tracking_time = v;
                Task::none()
            }
            Message::AccOpeningBalanceChanged(v) => {
                self.acc_opening_balance = v;
                Task::none()
            }
            Message::AccOpeningDirSelected(v) => {
                self.acc_opening_dir = v;
                Task::none()
            }
            Message::AccPlaceholderToggled(b) => {
                self.acc_placeholder = b;
                Task::none()
            }
            Message::AccSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.create_balance_account(
                            &self.acc_type,
                            &self.acc_name,
                            &self.acc_currency,
                            &self.acc_tracking_date,
                            opt_str(&self.acc_tracking_time),
                            self.acc_placeholder,
                            &self.acc_opening_balance,
                            opt_str(&self.acc_opening_dir),
                        )
                        .map_err(|e| e.to_string())
                    });
                match res {
                    Ok((_, snap)) => {
                        self.acc_name.clear();
                        self.acc_tracking_time.clear();
                        self.acc_opening_balance.clear();
                        self.acc_placeholder = false;
                        self.refresh_opening_directions();
                        self.apply_new_snapshot(snap);
                        self.show_toast("Conto creato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::CatTypeSelected(v) => {
                self.cat_type = v;
                self.refresh_cat_parents();
                Task::none()
            }
            Message::CatNameChanged(v) => {
                self.cat_name = v;
                Task::none()
            }
            Message::CatParentSelected(v) => {
                self.cat_parent = v;
                Task::none()
            }
            Message::CatPlaceholderToggled(b) => {
                self.cat_placeholder = b;
                Task::none()
            }
            Message::CatSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let parent_id = if self.cat_parent.trim().is_empty() {
                    None
                } else {
                    match parse_id(&self.cat_parent) {
                        Ok(id) => Some(id),
                        Err(e) => return self.show_toast(e, true),
                    }
                };
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.create_category(
                            &self.cat_type,
                            &self.cat_name,
                            parent_id,
                            self.cat_placeholder,
                        )
                        .map_err(|e| e.to_string())
                    });
                match res {
                    Ok((_, snap)) => {
                        self.cat_name.clear();
                        self.cat_placeholder = false;
                        self.apply_new_snapshot(snap);
                        self.show_toast("Categoria creata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::RequestRenameAccount(id, current_name) => {
                self.modal = Some(ModalState::PromptRename {
                    account_id: id,
                    value: current_name,
                });
                Task::none()
            }
            Message::ToggleArchiveAccount(id, archived) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.set_account_archived(id, archived)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok(snap) => {
                        self.apply_new_snapshot(snap);
                        self.show_toast(
                            if archived {
                                "Archiviato"
                            } else {
                                "Ripristinato"
                            },
                            false,
                        )
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::HistAccountSelected(v) => {
                self.hist_account = v;
                Task::none()
            }
            Message::HistStartChanged(v) => {
                self.hist_start = v;
                Task::none()
            }
            Message::HistEndChanged(v) => {
                self.hist_end = v;
                Task::none()
            }
            Message::HistLoad => {
                let res = (|| -> Result<AccountHistoryReport, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let id = parse_id(&self.hist_account)?;
                    ctrl.account_history(id, &self.hist_start, &self.hist_end)
                        .map_err(|e| e.to_string())
                })();
                match res {
                    Ok(r) => {
                        self.hist_report = Some(r);
                        Task::none()
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }

            // ---- Budgets ----
            Message::BudgetPeriodChanged(v) => {
                self.budget_period = v;
                Task::none()
            }
            Message::BudgetCategorySelected(v) => {
                self.budget_category = v;
                Task::none()
            }
            Message::BudgetAmountChanged(v) => {
                self.budget_amount = v;
                Task::none()
            }
            Message::BudgetReload => match self.reload_budgets() {
                Ok(()) => Task::none(),
                Err(err) => self.show_toast(err.to_string(), true),
            },
            Message::BudgetSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<(), String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let cid = parse_id(&self.budget_category)?;
                    ctrl.set_budget(cid, &self.budget_period, &self.budget_amount)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })();
                match res {
                    Ok(()) => {
                        self.budget_amount.clear();
                        let _ = self.reload_budgets();
                        self.show_toast("Budget salvato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::BudgetDelete(id) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| c.delete_budget(id).map_err(|e| e.to_string()));
                match res {
                    Ok(()) => {
                        let _ = self.reload_budgets();
                        self.show_toast("Budget eliminato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }

            // ---- Forecast ----
            Message::FcStartChanged(v) => {
                self.fc_start = v;
                Task::none()
            }
            Message::FcEndChanged(v) => {
                self.fc_end = v;
                Task::none()
            }
            Message::FcGranularitySelected(v) => {
                self.fc_granularity = v;
                Task::none()
            }
            Message::FcApply => match self.reload_forecast() {
                Ok(()) => {
                    // A new range is a different report: show it from its first occurrence.
                    self.list_scroll.snap_to_top(ListKey::ForecastOccurrences);
                    Task::none()
                }
                Err(err) => self.show_toast(err.to_string(), true),
            },

            // ---- Loans ----
            Message::LoanNameChanged(v) => {
                self.loan_name = v;
                Task::none()
            }
            Message::LoanLiabilitySelected(v) => {
                self.loan_liability = v;
                self.refresh_loan_target_options();
                Task::none()
            }
            Message::LoanModeSelected(v) => {
                self.loan_mode = v;
                Task::none()
            }
            Message::LoanPaymentAccSelected(v) => {
                self.loan_payment_acc = v;
                Task::none()
            }
            Message::LoanInterestAccSelected(v) => {
                self.loan_interest_acc = v;
                Task::none()
            }
            Message::LoanRateTypeSelected(v) => {
                self.loan_rate_type = v;
                self.refresh_loan_recast_options();
                Task::none()
            }
            Message::LoanAmortTypeSelected(v) => {
                self.loan_amort_type = v;
                self.refresh_loan_recast_options();
                Task::none()
            }
            Message::LoanRecastSelected(v) => {
                self.loan_recast = v;
                Task::none()
            }
            Message::LoanRateChanged(v) => {
                self.loan_rate = v;
                Task::none()
            }
            Message::LoanTermChanged(v) => {
                self.loan_term = v;
                Task::none()
            }
            Message::LoanFirstDueChanged(v) => {
                self.loan_first_due = v;
                Task::none()
            }
            Message::LoanFundingAccSelected(v) => {
                self.loan_funding_acc = v;
                Task::none()
            }
            Message::LoanPrincipalChanged(v) => {
                self.loan_principal = v;
                Task::none()
            }
            Message::LoanStartDateChanged(v) => {
                self.loan_start_date = v;
                Task::none()
            }
            Message::LoanSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<i64, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let liab = parse_id(&self.loan_liability)?;
                    let pay = parse_id(&self.loan_payment_acc)?;
                    let int_acc = parse_id(&self.loan_interest_acc)?;
                    let term: u32 = self
                        .loan_term
                        .trim()
                        .parse()
                        .map_err(|_| "Durata non valida".to_string())?;
                    let funding = if self.loan_mode == "NEW_DISBURSEMENT" {
                        Some(parse_id(&self.loan_funding_acc)?)
                    } else {
                        None
                    };
                    let start = if self.loan_mode == "NEW_DISBURSEMENT" {
                        Some(self.loan_start_date.as_str())
                    } else {
                        None
                    };
                    let created = ctrl
                        .create_loan(
                            &self.loan_name,
                            liab,
                            pay,
                            int_acc,
                            &self.loan_rate,
                            term,
                            &self.loan_first_due,
                            &self.loan_mode,
                            &self.loan_principal,
                            funding,
                            start,
                            &self.loan_rate_type,
                            &self.loan_amort_type,
                            &self.loan_recast,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(created.id)
                })();
                match res {
                    Ok(lid) => {
                        self.selected_loan_id = Some(lid);
                        self.loan_name.clear();
                        self.loan_rate.clear();
                        self.loan_principal.clear();
                        let _ = self.reload_initial_and_snapshot();
                        self.show_toast("Prestito creato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::LoanSelectDetail(id) => match self.load_loan_detail(id) {
                Ok(()) => Task::none(),
                Err(err) => self.show_toast(err.to_string(), true),
            },
            Message::LoanPostNext(id) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| c.post_next_loan_payment(id).map_err(|e| e.to_string()));
                match res {
                    Ok((_, snap)) => {
                        self.selected_loan_id = Some(id);
                        self.apply_new_snapshot(snap);
                        self.show_toast("Rata registrata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::LoanCustomAmountChanged(v) => {
                self.loan_custom_amount = v;
                Task::none()
            }
            Message::LoanCustomRecastSelected(v) => {
                self.loan_custom_recast = v;
                Task::none()
            }
            Message::LoanPostCustom => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let Some(lid) = self.selected_loan_id else {
                    return self.show_toast("Seleziona un prestito", true);
                };
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.post_custom_loan_payment(
                            lid,
                            &self.loan_custom_amount,
                            opt_str(&self.loan_custom_recast),
                        )
                        .map_err(|e| e.to_string())
                    });
                match res {
                    Ok((_, snap)) => {
                        self.loan_custom_amount.clear();
                        self.apply_new_snapshot(snap);
                        self.show_toast("Pagamento personalizzato registrato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::LoanVarEffDateChanged(v) => {
                self.loan_var_eff_date = v;
                Task::none()
            }
            Message::LoanVarRateChanged(v) => {
                self.loan_var_rate = v;
                Task::none()
            }
            Message::LoanSaveVarRate => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let Some(lid) = self.selected_loan_id else {
                    return self.show_toast("Seleziona un prestito", true);
                };
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.set_loan_variable_rate(lid, &self.loan_var_eff_date, &self.loan_var_rate)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok(_) => {
                        self.loan_var_rate.clear();
                        let _ = self.reload_loans();
                        self.show_toast("Tasso variabile aggiornato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }

            // ---- Scheduled ----
            Message::SchedKindSelected(v) => {
                self.sched_kind = v;
                self.refresh_sched_counters();
                Task::none()
            }
            Message::SchedSourceSelected(v) => {
                self.sched_source = v;
                self.refresh_sched_counters();
                Task::none()
            }
            Message::SchedCounterSelected(v) => {
                self.sched_counter = v;
                Task::none()
            }
            Message::SchedAmountChanged(v) => {
                self.sched_amount = v;
                Task::none()
            }
            Message::SchedFreqSelected(v) => {
                self.sched_freq = v;
                Task::none()
            }
            Message::SchedIntervalChanged(v) => {
                self.sched_interval = v;
                Task::none()
            }
            Message::SchedStartChanged(v) => {
                self.sched_start = v;
                Task::none()
            }
            Message::SchedEndChanged(v) => {
                self.sched_end = v;
                Task::none()
            }
            Message::SchedDescChanged(v) => {
                self.sched_desc = v;
                Task::none()
            }
            Message::SchedSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = (|| -> Result<(), String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let src = parse_id(&self.sched_source)?;
                    let cnt = parse_id(&self.sched_counter)?;
                    let interval: i64 = self
                        .sched_interval
                        .trim()
                        .parse()
                        .map_err(|_| "Intervallo non valido".to_string())?;
                    ctrl.create_scheduled_transaction(
                        &self.sched_kind,
                        src,
                        cnt,
                        &self.sched_amount,
                        &self.sched_freq,
                        interval,
                        &self.sched_start,
                        opt_str(&self.sched_end),
                        &self.sched_desc,
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(())
                })();
                match res {
                    Ok(()) => {
                        self.sched_amount.clear();
                        self.sched_end.clear();
                        self.sched_desc.clear();
                        self.sched_interval = "1".to_string();
                        let _ = self.reload_scheduled();
                        self.show_toast("Programmazione creata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::SchedAsOfChanged(v) => {
                self.sched_as_of = v;
                Task::none()
            }
            Message::SchedPostDue(sid) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.post_due_scheduled(&self.sched_as_of, sid, 1000, None)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok((posted, snap)) => {
                        let count = posted.len();
                        self.apply_new_snapshot(snap);
                        self.show_toast(format!("{count} scadenze registrate"), false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::SchedToggleActive(id, active) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.set_scheduled_active(id, active)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok(_) => {
                        let _ = self.reload_scheduled();
                        self.show_toast("Programmazione aggiornata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }

            // ---- Tools ----
            Message::ToolsTabSelected(i) => {
                if self.tools_tab != i {
                    // The import rows list is only built on the reconciliation tab.
                    self.list_scroll.reset(ListKey::ImportRows);
                }
                self.tools_tab = i;
                Task::none()
            }
            Message::BackupCreate => self.start_managed_backup(),
            Message::BackupExport => self.start_export_backup(),
            Message::RequestExternalRestore => {
                self.modal = Some(ModalState::ConfirmExternalRestore);
                Task::none()
            }
            Message::RequestManagedRestore(name) => {
                self.modal = Some(ModalState::ConfirmManagedRestore { name });
                Task::none()
            }
            Message::ImportAccountSelected(v) => {
                self.import_account = v;
                Task::none()
            }
            Message::ImportSourceChanged(v) => {
                self.import_source = v;
                Task::none()
            }
            Message::ImportReviewModeSelected(v) => {
                self.import_review_mode = v;
                Task::none()
            }
            Message::ImportStartCsv => self.start_csv_import(),
            Message::ImportOpenBatch(bid, page_idx) => {
                match self.load_import_batch(bid, page_idx) {
                    Ok(()) => Task::none(),
                    Err(err) => self.show_toast(err.to_string(), true),
                }
            }
            Message::ImportRowKindSelected(row_id, kind) => {
                self.import_row_kind.insert(row_id, kind);
                self.rebuild_single_import_row_options(row_id);
                Task::none()
            }
            Message::ImportRowCounterSelected(row_id, cnt) => {
                self.import_row_counter.insert(row_id, cnt);
                Task::none()
            }
            Message::ImportRowLink(row_id, tx_id) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| c.link_import_row(row_id, tx_id).map_err(|e| e.to_string()));
                match res {
                    Ok(_) => {
                        let _ = self.reload_reconciliation();
                        self.show_toast("Riconciliazione aggiornata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::ImportRowPost(row_id) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let kind = self
                    .import_row_kind
                    .get(&row_id)
                    .cloned()
                    .unwrap_or_default();
                let cnt_str = self
                    .import_row_counter
                    .get(&row_id)
                    .cloned()
                    .unwrap_or_default();
                let res = (|| -> Result<AppSnapshot, String> {
                    let ctrl = self.controller.as_ref().ok_or("Backend non pronto")?;
                    let cid = parse_id(&cnt_str)?;
                    let (_, snap) = ctrl
                        .post_import_row(row_id, &kind, cid, None)
                        .map_err(|e| e.to_string())?;
                    Ok(snap)
                })();
                match res {
                    Ok(snap) => {
                        self.apply_new_snapshot(snap);
                        self.show_toast("Riconciliazione aggiornata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::ImportRowIgnore(row_id) => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| c.ignore_import_row(row_id).map_err(|e| e.to_string()));
                match res {
                    Ok(_) => {
                        let _ = self.reload_reconciliation();
                        self.show_toast("Riconciliazione aggiornata", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
            Message::FxCurrencySelected(v) => {
                self.fx_currency = v;
                Task::none()
            }
            Message::FxDateChanged(v) => {
                self.fx_date = v;
                Task::none()
            }
            Message::FxRateChanged(v) => {
                self.fx_rate = v;
                Task::none()
            }
            Message::FxSubmit => {
                if let Some(t) = self.reject_if_maintenance() {
                    return t;
                }
                let res = self
                    .controller
                    .as_ref()
                    .ok_or_else(|| "Backend non pronto".to_string())
                    .and_then(|c| {
                        c.set_fx_rate(&self.fx_currency, &self.fx_date, &self.fx_rate)
                            .map_err(|e| e.to_string())
                    });
                match res {
                    Ok(_) => {
                        self.fx_rate.clear();
                        let _ = self.reload_fx_rates();
                        self.show_toast("Tasso FX salvato", false)
                    }
                    Err(msg) => self.show_toast(msg, true),
                }
            }
        }
    }

    fn start_managed_backup(&mut self) -> Task<Message> {
        if self.busy || self.maintenance {
            return self.show_toast("Un'altra operazione sui dati è già in corso", true);
        }
        self.busy = true;
        let bc = Arc::clone(&self.backup_ctrl);
        let toast = self.show_toast("Creazione backup avviata", false);
        let task = Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || run_managed_backup_worker(&bc))
                    .await
                    .unwrap_or_else(|e| Err(format!("worker error: {e}")));
                BgOutcome::BackupCreated(res)
            },
            Message::BgDone,
        );
        Task::batch([toast, task])
    }

    fn start_export_backup(&mut self) -> Task<Message> {
        if self.busy || self.maintenance {
            return self.show_toast("Un'altra operazione sui dati è già in corso", true);
        }
        self.busy = true;
        let bc = Arc::clone(&self.backup_ctrl);
        let dir = self.paths.backup_dir.clone();
        Task::perform(
            async move {
                let picked = suite_dbus::save_file_dialog_in(
                    "Esporta backup Finance Tracker",
                    &dir,
                    "finance-tracker-backup.sqlite3",
                    "Finance Tracker backup",
                    &["sqlite3"],
                )
                .await;
                let Some(dest) = picked else {
                    return BgOutcome::BackupExported(None);
                };
                let res = tokio::task::spawn_blocking(move || {
                    bc.export_backup(&dest).map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(format!("worker error: {e}")));
                BgOutcome::BackupExported(Some(res))
            },
            Message::BgDone,
        )
    }

    fn start_managed_restore(&mut self, name: String) -> Task<Message> {
        if self.busy || self.maintenance {
            return self.show_toast("Un'altra operazione sui dati è già in corso", true);
        }
        self.busy = true;
        self.maintenance = true;
        let bc = Arc::clone(&self.backup_ctrl);
        let toast = self.show_toast("Verifica del backup avviata", false);
        let task = Task::perform(
            async move {
                let res = tokio::task::spawn_blocking(move || {
                    bc.prepare_managed_restore(&name).map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(format!("worker error: {e}")));
                BgOutcome::RestorePrepared(Some(res))
            },
            Message::BgDone,
        );
        Task::batch([toast, task])
    }

    fn start_external_restore(&mut self) -> Task<Message> {
        if self.busy || self.maintenance {
            return self.show_toast("Un'altra operazione sui dati è già in corso", true);
        }
        self.busy = true;
        self.maintenance = true;
        let bc = Arc::clone(&self.backup_ctrl);
        let dir = self.paths.backup_dir.clone();
        Task::perform(
            async move {
                let picked = suite_dbus::open_file_dialog_in(
                    "Ripristina backup Finance Tracker",
                    &dir,
                    "Finance Tracker backup / SQLite",
                    &["sqlite3", "db", "sqlite"],
                )
                .await;
                let Some(src) = picked else {
                    return BgOutcome::RestorePrepared(None);
                };
                let res = tokio::task::spawn_blocking(move || {
                    bc.prepare_external_restore(&src).map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(format!("worker error: {e}")));
                BgOutcome::RestorePrepared(Some(res))
            },
            Message::BgDone,
        )
    }

    fn start_csv_import(&mut self) -> Task<Message> {
        if self.busy || self.maintenance {
            return self.show_toast("Un'altra operazione sui dati è già in corso", true);
        }
        let book_id = match self.snapshot.as_ref() {
            Some(s) => s.book.id,
            None => return self.show_toast("Book non configurato", true),
        };
        let account_id = match parse_id(&self.import_account) {
            Ok(id) => id,
            Err(e) => return self.show_toast(e, true),
        };
        let source_name = self.import_source.clone();
        let review_mode = self.import_review_mode.clone();
        let db_path = self.paths.database_path.clone();
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        self.busy = true;
        self.maintenance = true;
        Task::perform(
            async move {
                let picked = suite_dbus::open_file_dialog_in(
                    "Importa CSV bancario",
                    &home,
                    "CSV bancario",
                    &["csv", "txt"],
                )
                .await;
                let Some(csv_path) = picked else {
                    return BgOutcome::CsvImported(None);
                };
                let res = tokio::task::spawn_blocking(move || {
                    run_csv_import_worker(
                        &db_path,
                        book_id,
                        account_id,
                        &source_name,
                        &csv_path,
                        &review_mode,
                    )
                })
                .await
                .unwrap_or_else(|e| Err(format!("worker error: {e}")));
                BgOutcome::CsvImported(Some(res))
            },
            Message::BgDone,
        )
    }

    fn handle_bg_done(&mut self, outcome: BgOutcome) -> Task<Message> {
        self.busy = false;
        self.maintenance = false;
        match outcome {
            BgOutcome::BackupCreated(Ok(done)) => {
                match done.listing {
                    Ok(backups) => self.backups = backups,
                    Err(e) => error!("backup created but listing failed: {e}"),
                }
                self.show_toast("Backup locale creato", false)
            }
            BgOutcome::BackupCreated(Err(e)) => self.show_toast(e, true),
            BgOutcome::BackupExported(None) => Task::none(),
            BgOutcome::BackupExported(Some(Ok(_))) => {
                let _ = self.reload_backups();
                self.show_toast("Backup esportato", false)
            }
            BgOutcome::BackupExported(Some(Err(e))) => self.show_toast(e, true),
            BgOutcome::RestorePrepared(None) => Task::none(),
            BgOutcome::RestorePrepared(Some(Err(e))) => self.show_toast(e, true),
            BgOutcome::RestorePrepared(Some(Ok(plan))) => {
                let Some(ctrl) = self.controller.as_mut() else {
                    self.backup_ctrl.cancel_restore(&plan);
                    return self.show_toast("Backend non pronto", true);
                };
                match self
                    .backup_ctrl
                    .finalize_restore(ctrl.database_mut(), &plan)
                {
                    Ok(res) => {
                        self.import_batch_id = None;
                        self.import_rows.clear();
                        self.hist_report = None;
                        self.selected_loan_id = None;
                        if let Err(err) = self.reload_initial_and_snapshot() {
                            return self.show_toast(err.to_string(), true);
                        }
                        self.show_toast(
                            format!(
                                "Ripristino completato. Backup di sicurezza: {}.",
                                res.safety_backup
                            ),
                            false,
                        )
                    }
                    Err(e) => self.show_toast(e.to_string(), true),
                }
            }
            BgOutcome::CsvImported(None) => Task::none(),
            BgOutcome::CsvImported(Some(Err(e))) => self.show_toast(e, true),
            BgOutcome::CsvImported(Some(Ok(bundle))) => {
                self.tools_tab = 1;
                let batch_id = bundle.result.batch_id;
                match bundle.preload {
                    Ok((batches, rows)) => {
                        self.import_batches = batches;
                        self.apply_import_batch_rows(batch_id, 0, rows);
                        self.fresh.reconciliation = self
                            .current_db_token()
                            .map(|t| (t, self.import_batch_id, self.import_page_index));
                    }
                    Err(e) => {
                        // The import is committed: load it here instead of reporting failure.
                        error!("CSV import committed but its preload failed: {e}");
                        let fallback = self.load_import_batch(batch_id, 0).and_then(|()| {
                            if let Some(ctrl) = self.controller.as_ref() {
                                self.import_batches = ctrl.list_import_batches()?;
                            }
                            Ok(())
                        });
                        if let Err(e) = fallback {
                            error!("reloading the imported batch failed: {e}");
                        }
                    }
                }
                self.show_toast(
                    format!("Importate {} righe", bundle.result.row_count),
                    false,
                )
            }
        }
    }
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "EXPENSE" => "Spesa",
        "INCOME" => "Entrata",
        "TRANSFER" => "Giroconto",
        "REFUND" => "Rimborso",
        "OPENING_BALANCE" => "Saldo iniziale",
        "ADJUSTMENT" => "Rettifica",
        "REVERSAL" => "Storno",
        "LOAN_PAYMENT" => "Rata prestito",
        _ => "Altro",
    }
}

pub fn account_type_label(t: AccountType) -> &'static str {
    match t {
        AccountType::Asset => "Conto",
        AccountType::Liability => "Debito",
        AccountType::Expense => "Spesa",
        AccountType::Income => "Entrata",
        AccountType::Equity => "Sistema",
    }
}

pub fn freq_label(freq: &str) -> &'static str {
    match freq {
        "DAILY" => "Giornaliera",
        "WEEKLY" => "Settimanale",
        "MONTHLY" => "Mensile",
        "YEARLY" => "Annuale",
        _ => "Altro",
    }
}

pub fn tx_flow_text(t: &TransactionView) -> String {
    match (
        !t.source_account_names.is_empty(),
        !t.destination_account_names.is_empty(),
    ) {
        (true, true) => format!(
            "{} → {}",
            t.source_account_names.join(", "),
            t.destination_account_names.join(", ")
        ),
        (true, false) => format!("Da {}", t.source_account_names.join(", ")),
        (false, true) => format!("A {}", t.destination_account_names.join(", ")),
        (false, false) => "—".to_string(),
    }
}

pub fn tx_amount_text(app: &FinanceApp, t: &TransactionView) -> String {
    let Some(amt) = t.amount_minor else {
        return "—".to_string();
    };
    let formatted = app.fmt_money(Some(amt), &t.currency_code);
    let has_src = !t.source_account_names.is_empty();
    let has_dst = !t.destination_account_names.is_empty();
    if has_src && !has_dst {
        format!("−{formatted}")
    } else if !has_src && has_dst {
        format!("+{formatted}")
    } else {
        formatted
    }
}

fn keep_or_first(slot: &mut String, options: &[ChoiceOption]) {
    if !options.iter().any(|o| o.value == *slot) {
        *slot = options.first().map(|o| o.value.clone()).unwrap_or_default();
    }
}

fn parse_id(raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|&v| v >= 1)
        .ok_or_else(|| "Seleziona una voce valida".to_string())
}

fn opt_str(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.is_empty() { None } else { Some(t) }
}

fn today_iso() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

fn month_start_iso() -> String {
    let d = Local::now().date_naive();
    format!("{:04}-{:02}-01", d.year(), d.month())
}

fn current_month_iso() -> String {
    let d = Local::now().date_naive();
    format!("{:04}-{:02}", d.year(), d.month())
}

fn months_from_today_iso(months: i32) -> String {
    let d = Local::now().date_naive();
    shift_months(d, months, d.day())
        .format("%Y-%m-%d")
        .to_string()
}

fn add_days_iso(raw: &str, days: i64) -> String {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map(|d| {
            (d + chrono::Duration::days(days))
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|_| today_iso())
}

fn posix_signal_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        4,
        |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
            use iced::futures::SinkExt;
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sigint = signal(SignalKind::interrupt()).ok();
            match (&mut sigterm, &mut sigint) {
                (Some(t), Some(i)) => {
                    tokio::select! {
                        _ = t.recv() => {}
                        _ = i.recv() => {}
                    }
                }
                (Some(t), None) => {
                    t.recv().await;
                }
                (None, Some(i)) => {
                    i.recv().await;
                }
                (None, None) => {
                    std::future::pending::<()>().await;
                }
            }
            let _ = output.send(Message::SignalShutdown).await;
            std::future::pending::<()>().await;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_scroll_mirrors_iced_and_snaps_only_after_resets() {
        let mut s = ListScroll::default();
        s.scrolled(ListKey::ImportRows, 500.0);
        assert!(s.take_snap_tasks().is_none(), "user scrolling never snaps");

        // New data in the same slot: snap queued, offset keeps mirroring iced until it reports.
        s.snap_to_top(ListKey::ImportRows);
        assert_eq!(s.offset(ListKey::ImportRows), 500.0);
        assert!(s.take_snap_tasks().is_some());
        assert!(s.take_snap_tasks().is_none(), "snaps are flushed once");

        // A list leaving the view (e.g. tools tab switch) restarts at 0 and snaps iced too.
        s.scrolled(ListKey::ImportRows, 900.0);
        s.scrolled(ListKey::Transactions, 300.0);
        s.reset(ListKey::ImportRows);
        assert_eq!(s.offset(ListKey::ImportRows), 0.0);
        assert_eq!(
            s.offset(ListKey::Transactions),
            300.0,
            "other lists untouched"
        );
        assert!(s.take_snap_tasks().is_some());

        // Page change: fresh scrollables start at 0, so offsets reset immediately.
        s.reset_all();
        assert!(ListKey::ALL.iter().all(|k| s.offset(*k) == 0.0));
        assert!(s.take_snap_tasks().is_some());
    }
}
