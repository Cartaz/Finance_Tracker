//! Pure deterministic loan amortization and recast compatibility policy.
//! Direct port of `core/loan_policies.py` using exact rational `BigInt` math
//! with `ROUND_HALF_UP` (`MidpointAwayFromZero`), guaranteeing bit-for-bit parity
//! with Python's `localcontext(prec=50)`.

use num_bigint::BigUint;
use num_traits::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::{FinanceError, Result};
use crate::rates::MAX_ANNUAL_RATE_BPS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AmortizationType {
    Bullet,
    French,
    Italian,
}

impl AmortizationType {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "FRENCH" => Ok(Self::French),
            "ITALIAN" => Ok(Self::Italian),
            "BULLET" => Ok(Self::Bullet),
            _ => Err(FinanceError::Loan(
                "amortization_type must be FRENCH, ITALIAN or BULLET".to_string(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::French => "FRENCH",
            Self::Italian => "ITALIAN",
            Self::Bullet => "BULLET",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RateType {
    Fixed,
    Variable,
}

impl RateType {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "FIXED" => Ok(Self::Fixed),
            "VARIABLE" => Ok(Self::Variable),
            _ => Err(FinanceError::Loan(
                "rate_type must be FIXED or VARIABLE".to_string(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "FIXED",
            Self::Variable => "VARIABLE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecastStrategy {
    ReducePayment,
    ReduceTerm,
}

impl RecastStrategy {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "REDUCE_PAYMENT" => Ok(Self::ReducePayment),
            "REDUCE_TERM" => Ok(Self::ReduceTerm),
            _ => Err(FinanceError::Loan(
                "recast_strategy must be REDUCE_PAYMENT or REDUCE_TERM".to_string(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReducePayment => "REDUCE_PAYMENT",
            Self::ReduceTerm => "REDUCE_TERM",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallmentTerms {
    pub principal_minor: i64,
    pub interest_minor: i64,
    pub payment_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyCompatibility {
    pub rate_type: RateType,
    pub amortization_type: AmortizationType,
    pub recast_strategies: Vec<RecastStrategy>,
}

/// Round exact non-negative fraction `num / den` using `ROUND_HALF_UP` (`MidpointAwayFromZero`).
#[inline]
fn round_half_up_u128(num: u128, den: u128) -> i64 {
    ((2 * num + den) / (2 * den)) as i64
}

/// Round exact non-negative `BigUint` fraction `num / den` using `ROUND_HALF_UP`.
fn round_half_up_biguint(num: &BigUint, den: &BigUint) -> Result<i64> {
    let twice_num: BigUint = num << 1u32;
    let twice_den: BigUint = den << 1u32;
    let q: BigUint = (twice_num + den) / twice_den;
    q.to_i64()
        .ok_or_else(|| FinanceError::MoneyRange("amortization payment exceeds i64".to_string()))
}

pub struct AmortizationPolicy;

impl AmortizationPolicy {
    pub fn allowed_recast_strategies(
        rate_type: RateType,
        amortization_type: AmortizationType,
    ) -> &'static [RecastStrategy] {
        match (rate_type, amortization_type) {
            (RateType::Fixed, AmortizationType::French)
            | (RateType::Fixed, AmortizationType::Italian)
            | (RateType::Variable, AmortizationType::Italian) => {
                &[RecastStrategy::ReducePayment, RecastStrategy::ReduceTerm]
            }
            (RateType::Fixed, AmortizationType::Bullet)
            | (RateType::Variable, AmortizationType::French)
            | (RateType::Variable, AmortizationType::Bullet) => &[RecastStrategy::ReducePayment],
        }
    }

    pub fn validate_contract_policy(
        rate_type: RateType,
        amortization_type: AmortizationType,
        recast_strategy: RecastStrategy,
    ) -> Result<()> {
        let allowed = Self::allowed_recast_strategies(rate_type, amortization_type);
        if !allowed.contains(&recast_strategy) {
            return Err(FinanceError::Loan(format!(
                "{} is not supported for {} {} loans",
                recast_strategy.as_str(),
                rate_type.as_str(),
                amortization_type.as_str()
            )));
        }
        Ok(())
    }

    pub fn compatibility_matrix() -> Vec<PolicyCompatibility> {
        let pairs = [
            (RateType::Fixed, AmortizationType::Bullet),
            (RateType::Fixed, AmortizationType::French),
            (RateType::Fixed, AmortizationType::Italian),
            (RateType::Variable, AmortizationType::Bullet),
            (RateType::Variable, AmortizationType::French),
            (RateType::Variable, AmortizationType::Italian),
        ];
        pairs
            .into_iter()
            .map(|(rate_type, amortization_type)| PolicyCompatibility {
                rate_type,
                amortization_type,
                recast_strategies: Self::allowed_recast_strategies(rate_type, amortization_type)
                    .to_vec(),
            })
            .collect()
    }

    /// Exact monthly interest in minor units (`ROUND_HALF_UP`).
    pub fn interest_minor(balance_minor: i64, annual_rate_bps: i64) -> i64 {
        if annual_rate_bps == 0 || balance_minor == 0 {
            return 0;
        }
        let num = (balance_minor as u128) * (annual_rate_bps as u128);
        round_half_up_u128(num, 120_000)
    }

    /// Exact constant French installment payment using arbitrary-precision rational arithmetic
    /// (`P * r * (1+r)^n / ((1+r)^n - 1)` where `r = annual_rate_bps / 120_000`),
    /// rounded with `ROUND_HALF_UP`.
    pub fn french_payment_minor(
        principal_minor: i64,
        annual_rate_bps: i64,
        term_months: u32,
    ) -> Result<i64> {
        if principal_minor <= 0 || term_months == 0 {
            return Err(FinanceError::Loan(
                "invalid French amortization inputs".to_string(),
            ));
        }
        if annual_rate_bps == 0 {
            return Ok(round_half_up_u128(principal_minor as u128, term_months as u128).max(1));
        }
        let den_base = BigUint::from(120_000u64);
        let num_base = BigUint::from(120_000u64 + annual_rate_bps as u64);
        let a_n = num_base.pow(term_months);
        let b_n = den_base.pow(term_months);
        let diff = &a_n - &b_n;
        let numer =
            BigUint::from(principal_minor as u64) * BigUint::from(annual_rate_bps as u64) * a_n;
        let denom = den_base * diff;
        Ok(round_half_up_biguint(&numer, &denom)?.max(1))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn installment(
        amortization_type: AmortizationType,
        outstanding_minor: i64,
        annual_rate_bps: i64,
        remaining_installments: u32,
        original_principal_minor: i64,
        original_term_months: u32,
        _installment_number: u32,
        recast_strategy: RecastStrategy,
        fixed_french_payment_minor: Option<i64>,
    ) -> Result<InstallmentTerms> {
        if outstanding_minor <= 0 {
            return Err(FinanceError::Loan(
                "outstanding principal must be positive".to_string(),
            ));
        }
        if remaining_installments == 0 {
            return Err(FinanceError::Loan(
                "loan has no remaining contractual installments".to_string(),
            ));
        }
        if !(0..=MAX_ANNUAL_RATE_BPS).contains(&annual_rate_bps) {
            return Err(FinanceError::Loan(
                "annual rate is outside supported range".to_string(),
            ));
        }

        let interest = Self::interest_minor(outstanding_minor, annual_rate_bps);
        let is_last = remaining_installments == 1;

        match amortization_type {
            AmortizationType::Bullet => {
                let principal = if is_last { outstanding_minor } else { 0 };
                Ok(InstallmentTerms {
                    principal_minor: principal,
                    interest_minor: interest,
                    payment_minor: principal + interest,
                })
            }
            AmortizationType::Italian => {
                let raw_principal = match recast_strategy {
                    RecastStrategy::ReducePayment => round_half_up_u128(
                        outstanding_minor as u128,
                        remaining_installments as u128,
                    ),
                    RecastStrategy::ReduceTerm => round_half_up_u128(
                        original_principal_minor as u128,
                        original_term_months as u128,
                    ),
                };
                let principal = if is_last {
                    outstanding_minor
                } else {
                    outstanding_minor.min(raw_principal.max(1))
                };
                Ok(InstallmentTerms {
                    principal_minor: principal,
                    interest_minor: interest,
                    payment_minor: principal + interest,
                })
            }
            AmortizationType::French => {
                let payment = match fixed_french_payment_minor {
                    Some(p) => p,
                    None => Self::french_payment_minor(
                        outstanding_minor,
                        annual_rate_bps,
                        remaining_installments,
                    )?,
                };
                let principal = payment - interest;
                if principal <= 0 {
                    return Err(FinanceError::Loan(
                        "contract payment does not amortize principal".to_string(),
                    ));
                }
                let final_principal = if is_last {
                    outstanding_minor
                } else {
                    outstanding_minor.min(principal)
                };
                Ok(InstallmentTerms {
                    principal_minor: final_principal,
                    interest_minor: interest,
                    payment_minor: final_principal + interest,
                })
            }
        }
    }
}
