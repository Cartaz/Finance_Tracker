//! Atomic user-facing account & category creation with optional opening balance (`core/account_setup_service.py`).

use ft_domain::{AccountType, FinanceError, Result};

use crate::account::{Account, AccountService, CreateAccountInput};
use crate::category::CategoryService;
use crate::database::Database;
use crate::ledger::LedgerService;

#[derive(Debug, Clone)]
pub struct CreateBalanceAccountInput<'a> {
    pub book_id: i64,
    pub account_type: &'a str,
    pub name: &'a str,
    pub currency_code: &'a str,
    pub tracking_start_date: &'a str,
    pub tracking_start_time: Option<&'a str>,
    pub placeholder: bool,
    pub opening_balance_minor: Option<i64>,
    pub opening_balance_direction: Option<&'a str>,
}

pub struct AccountSetupService;

impl AccountSetupService {
    pub fn create_balance_account(
        db: &Database,
        input: CreateBalanceAccountInput<'_>,
    ) -> Result<Account> {
        let account_type = AccountType::parse(input.account_type)?;
        if !account_type.is_balance() {
            return Err(FinanceError::Validation(
                "balance account type must be ASSET or LIABILITY".to_string(),
            ));
        }

        let direction: Option<String> = if let Some(opening) = input.opening_balance_minor {
            if input.placeholder {
                return Err(FinanceError::Validation(
                    "a placeholder account cannot have an opening balance".to_string(),
                ));
            }
            if opening <= 0 {
                return Err(FinanceError::Validation(
                    "opening balance must be a positive minor-unit magnitude".to_string(),
                ));
            }
            let dir = input
                .opening_balance_direction
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if account_type == AccountType::Asset {
                        "POSITIVE".to_string()
                    } else {
                        "NEGATIVE".to_string()
                    }
                });
            if dir != "POSITIVE" && dir != "NEGATIVE" {
                return Err(FinanceError::Validation(
                    "opening balance direction must be POSITIVE or NEGATIVE".to_string(),
                ));
            }
            Some(dir)
        } else {
            None
        };

        db.with_tx(|conn| {
            let account = AccountService::create_account_on(
                conn,
                CreateAccountInput {
                    book_id: input.book_id,
                    account_type: account_type.as_str(),
                    name: input.name,
                    parent_id: None,
                    currency_code: Some(input.currency_code),
                    tracking_start_date: Some(input.tracking_start_date),
                    tracking_start_time: input.tracking_start_time,
                    placeholder: input.placeholder,
                },
            )?;

            if let (Some(opening), Some(dir)) = (input.opening_balance_minor, direction) {
                let eq_name = format!("Saldo iniziale · {}", account.name);
                let tech_equity = AccountService::create_account_on(
                    conn,
                    CreateAccountInput {
                        book_id: input.book_id,
                        account_type: "EQUITY",
                        name: &eq_name,
                        parent_id: None,
                        currency_code: None,
                        tracking_start_date: None,
                        tracking_start_time: None,
                        placeholder: false,
                    },
                )?;
                let signed_qty = if dir == "POSITIVE" { opening } else { -opening };
                LedgerService::create_opening_balance_on(
                    conn,
                    input.book_id,
                    account.id,
                    tech_equity.id,
                    signed_qty,
                    input.currency_code,
                    input.tracking_start_date,
                    input.tracking_start_time,
                    &eq_name,
                )?;
            }
            Ok(account)
        })
    }

    pub fn create_category(
        db: &Database,
        book_id: i64,
        category_type: &str,
        name: &str,
        parent_id: Option<i64>,
        placeholder: bool,
    ) -> Result<Account> {
        let parsed = AccountType::parse(category_type).map_err(|_| {
            FinanceError::Validation("category type must be EXPENSE or INCOME".to_string())
        })?;
        if !parsed.is_category() {
            return Err(FinanceError::Validation(
                "category type must be EXPENSE or INCOME".to_string(),
            ));
        }
        CategoryService::create_category(db, book_id, parsed.as_str(), name, parent_id, placeholder)
    }
}
