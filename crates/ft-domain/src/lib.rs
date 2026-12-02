//! Pure financial domain rules for Finance Tracker.
//!
//! Zero I/O, zero SQLite, zero UI/OS dependencies.
//! All monetary values are represented as exact signed 64-bit integer minor units
//! (`|v| <= MAX_PERSISTED_MINOR`) and all rate/amortization/FX math uses exact
//! decimal/rational arithmetic with explicit `MidpointAwayFromZero` (`ROUND_HALF_UP`).

pub mod calendar;
pub mod error;
pub mod loan_policy;
pub mod money;
pub mod posting;
pub mod rates;
pub mod tracking;

pub use calendar::{parse_iso_date, parse_iso_time, shift_months};
pub use error::{FinanceError, Result};
pub use loan_policy::{
    AmortizationPolicy, AmortizationType, InstallmentTerms, PolicyCompatibility, RateType,
    RecastStrategy,
};
pub use money::{
    CurrencySpec, MAX_PERSISTED_MINOR, decimal_to_minor, format_money, format_percent_bps,
    minor_to_decimal, normalize_decimal_text, normalize_text_nfkc, parse_money,
    parse_money_magnitude, require_persistable_minor,
};
pub use posting::{AccountType, CashFlowDirection, PostingKind, PostingPolicy};
pub use rates::{MAX_ANNUAL_RATE_BPS, parse_annual_rate_bps};
pub use tracking::{TrackingBoundaryPolicy, TrackingBoundaryResult, TrackingBoundaryStatus};
