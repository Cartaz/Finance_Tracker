//! Canonical domain error hierarchy matching `core/errors.py`.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, FinanceError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FinanceError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    MoneyParse(String),
    #[error("{0}")]
    CurrencyPrecision(String),
    #[error("{0}")]
    MoneyRange(String),
    #[error("{0}")]
    UnsupportedCurrency(String),
    #[error("{0}")]
    DatabaseIntegrity(String),
    #[error("{0}")]
    Backup(String),
    #[error("{0}")]
    Account(String),
    #[error("{0}")]
    AccountNotFound(String),
    #[error("{0}")]
    AccountArchived(String),
    #[error("{0}")]
    AccountPlaceholder(String),
    #[error("{0}")]
    AccountHierarchy(String),
    #[error("{0}")]
    CrossBookReference(String),
    #[error("{0}")]
    LedgerValidation(String),
    #[error("{0}")]
    UnbalancedTransaction(String),
    #[error("{0}")]
    TrackingBoundary(String),
    #[error("{0}")]
    TrackingBoundaryAmbiguous(String),
    #[error("{0}")]
    Payee(String),
    #[error("{0}")]
    PayeeNotFound(String),
    #[error("{0}")]
    PayeeArchived(String),
    #[error("{0}")]
    PayeeCollision(String),
    #[error("{0}")]
    Category(String),
    #[error("{0}")]
    FxRate(String),
    #[error("missing FX rate for {currency_code} on or before {rate_date}")]
    FxRateMissing {
        currency_code: String,
        rate_date: String,
    },
    #[error("{0}")]
    Reporting(String),
    #[error("{0}")]
    Reconciliation(String),
    #[error("{0}")]
    ReconciliationAmbiguous(String),
    #[error("{0}")]
    ScheduledTransaction(String),
    #[error("{0}")]
    Budget(String),
    #[error("{0}")]
    Forecast(String),
    #[error("{0}")]
    Loan(String),
}

impl FinanceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation(_) => "ValidationError",
            Self::MoneyParse(_) => "MoneyParseError",
            Self::CurrencyPrecision(_) => "CurrencyPrecisionError",
            Self::MoneyRange(_) => "MoneyRangeError",
            Self::UnsupportedCurrency(_) => "UnsupportedCurrencyError",
            Self::DatabaseIntegrity(_) => "DatabaseIntegrityError",
            Self::Backup(_) => "BackupError",
            Self::Account(_) => "AccountError",
            Self::AccountNotFound(_) => "AccountNotFoundError",
            Self::AccountArchived(_) => "AccountArchivedError",
            Self::AccountPlaceholder(_) => "AccountPlaceholderError",
            Self::AccountHierarchy(_) => "AccountHierarchyError",
            Self::CrossBookReference(_) => "CrossBookReferenceError",
            Self::LedgerValidation(_) => "LedgerValidationError",
            Self::UnbalancedTransaction(_) => "UnbalancedTransactionError",
            Self::TrackingBoundary(_) => "TrackingBoundaryError",
            Self::TrackingBoundaryAmbiguous(_) => "TrackingBoundaryAmbiguousError",
            Self::Payee(_) => "PayeeError",
            Self::PayeeNotFound(_) => "PayeeNotFoundError",
            Self::PayeeArchived(_) => "PayeeArchivedError",
            Self::PayeeCollision(_) => "PayeeCollisionError",
            Self::Category(_) => "CategoryError",
            Self::FxRate(_) => "FxRateError",
            Self::FxRateMissing { .. } => "FxRateMissingError",
            Self::Reporting(_) => "ReportingError",
            Self::Reconciliation(_) => "ReconciliationError",
            Self::ReconciliationAmbiguous(_) => "ReconciliationAmbiguousError",
            Self::ScheduledTransaction(_) => "ScheduledTransactionError",
            Self::Budget(_) => "BudgetError",
            Self::Forecast(_) => "ForecastError",
            Self::Loan(_) => "LoanError",
        }
    }
}
