//! Canonical posting capabilities and high-level cash-flow semantics.
//! Direct port of `core/posting_policy.py`.

use serde::{Deserialize, Serialize};

use crate::error::{FinanceError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AccountType {
    Asset,
    Liability,
    Income,
    Expense,
    Equity,
}

impl AccountType {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "ASSET" => Ok(Self::Asset),
            "LIABILITY" => Ok(Self::Liability),
            "INCOME" => Ok(Self::Income),
            "EXPENSE" => Ok(Self::Expense),
            "EQUITY" => Ok(Self::Equity),
            other => Err(FinanceError::Validation(format!(
                "unsupported account type: {other}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "ASSET",
            Self::Liability => "LIABILITY",
            Self::Income => "INCOME",
            Self::Expense => "EXPENSE",
            Self::Equity => "EQUITY",
        }
    }

    pub fn is_balance(self) -> bool {
        matches!(self, Self::Asset | Self::Liability)
    }

    pub fn is_category(self) -> bool {
        matches!(self, Self::Income | Self::Expense)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PostingKind {
    Expense,
    Income,
    Refund,
    Transfer,
}

impl PostingKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "EXPENSE" => Ok(Self::Expense),
            "INCOME" => Ok(Self::Income),
            "REFUND" => Ok(Self::Refund),
            "TRANSFER" => Ok(Self::Transfer),
            _ => Err(FinanceError::Validation(
                "unsupported posting kind".to_string(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Expense => "EXPENSE",
            Self::Income => "INCOME",
            Self::Refund => "REFUND",
            Self::Transfer => "TRANSFER",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CashFlowDirection {
    Outflow,
    Inflow,
    Transfer,
}

impl CashFlowDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outflow => "OUTFLOW",
            Self::Inflow => "INFLOW",
            Self::Transfer => "TRANSFER",
        }
    }
}

pub struct PostingPolicy;

impl PostingPolicy {
    pub fn normalize_kind(value: &str) -> Result<PostingKind> {
        PostingKind::parse(value)
    }

    pub fn book_cash_flow_direction(kind: PostingKind) -> CashFlowDirection {
        match kind {
            PostingKind::Expense => CashFlowDirection::Outflow,
            PostingKind::Income | PostingKind::Refund => CashFlowDirection::Inflow,
            PostingKind::Transfer => CashFlowDirection::Transfer,
        }
    }

    pub fn allowed_kinds_for_amount(amount_minor: i64) -> &'static [PostingKind] {
        if amount_minor < 0 {
            &[PostingKind::Expense, PostingKind::Transfer]
        } else if amount_minor > 0 {
            &[
                PostingKind::Income,
                PostingKind::Refund,
                PostingKind::Transfer,
            ]
        } else {
            &[]
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn counter_is_eligible(
        kind: PostingKind,
        source_account_id: i64,
        source_currency: &str,
        counter_account_id: i64,
        counter_type: AccountType,
        counter_currency: Option<&str>,
        counter_archived: bool,
        counter_placeholder: bool,
    ) -> bool {
        if counter_archived || counter_placeholder || counter_account_id == source_account_id {
            return false;
        }
        match kind {
            PostingKind::Expense | PostingKind::Refund => counter_type == AccountType::Expense,
            PostingKind::Income => counter_type == AccountType::Income,
            PostingKind::Transfer => {
                counter_type.is_balance() && counter_currency == Some(source_currency)
            }
        }
    }
}
