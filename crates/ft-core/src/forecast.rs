//! Deterministic read-only cash-flow forecast consuming canonical schedules and loans (`core/forecast_service.py`).

use std::collections::{BTreeMap, BTreeSet};

use ft_domain::{CashFlowDirection, FinanceError, PostingPolicy, Result, parse_iso_date};
use serde::{Deserialize, Serialize};

use crate::database::Database;
use crate::fx::FxRateCache;
use crate::loan::LoanService;
use crate::reporting::MissingFx;
use crate::scheduled::ScheduledTransactionService;

const MAX_HORIZON_DAYS: i64 = 3660;
const MAX_OCCURRENCES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForecastBucket {
    pub period: String,
    pub inflow_minor: Option<i64>,
    pub outflow_minor: Option<i64>,
    pub net_minor: Option<i64>,
    pub complete: bool,
    pub occurrence_count: usize,
    pub transfer_count: usize,
    pub loan_installment_count: usize,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForecastOccurrence {
    pub source: String,
    pub due_date: String,
    pub kind: String,
    pub direction: String,
    pub schedule_id: Option<i64>,
    pub loan_id: Option<i64>,
    pub installment_number: Option<u32>,
    pub amount_minor: i64,
    pub principal_minor: Option<i64>,
    pub interest_minor: Option<i64>,
    pub currency: String,
    pub description: String,
    pub base_amount_minor: Option<i64>,
    pub flow_base_amount_minor: Option<i64>,
    pub complete: bool,
    pub missing_fx: Vec<MissingFx>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashFlowForecast {
    pub start_date: String,
    pub end_date: String,
    pub granularity: String,
    pub base_currency: String,
    pub fx_policy: String,
    pub sources: Vec<String>,
    pub scheduled_only: bool,
    pub complete: bool,
    pub total_inflow_minor: Option<i64>,
    pub total_outflow_minor: Option<i64>,
    pub total_net_minor: Option<i64>,
    pub occurrence_count: usize,
    pub transfer_count: usize,
    pub loan_installment_count: usize,
    pub missing_fx: Vec<MissingFx>,
    pub buckets: Vec<ForecastBucket>,
    pub occurrences: Vec<ForecastOccurrence>,
}

pub struct ForecastService;

impl ForecastService {
    pub fn cash_flow_forecast(
        db: &Database,
        book_id: i64,
        start_date: &str,
        end_date: &str,
        granularity: &str,
        include_loans: bool,
    ) -> Result<CashFlowForecast> {
        let start = parse_iso_date(start_date)
            .map_err(|_| FinanceError::Forecast("invalid start_date".to_string()))?;
        let end = parse_iso_date(end_date)
            .map_err(|_| FinanceError::Forecast("invalid end_date".to_string()))?;
        if end < start {
            return Err(FinanceError::Forecast(
                "end_date cannot precede start_date".to_string(),
            ));
        }
        if (end - start).num_days() > MAX_HORIZON_DAYS {
            return Err(FinanceError::Forecast(
                "forecast horizon cannot exceed 10 years".to_string(),
            ));
        }
        let gran = granularity.trim().to_ascii_uppercase();
        if gran != "DAY" && gran != "MONTH" && gran != "YEAR" {
            return Err(FinanceError::Forecast(
                "granularity must be DAY, MONTH or YEAR".to_string(),
            ));
        }

        let start_str = start.format("%Y-%m-%d").to_string();
        let end_str = end.format("%Y-%m-%d").to_string();
        let fx_cache = FxRateCache::load(db, book_id)?;

        let scheduled = ScheduledTransactionService::project_occurrences(
            db,
            book_id,
            &start_str,
            &end_str,
            MAX_OCCURRENCES,
        )?;
        let loan_payments = if include_loans {
            LoanService::project_payments(db, book_id, &start_str, &end_str)?
        } else {
            Vec::new()
        };

        struct RawItem {
            due_date: String,
            source: &'static str,
            sort_id: i64,
            kind: String,
            direction: CashFlowDirection,
            schedule_id: Option<i64>,
            loan_id: Option<i64>,
            installment_number: Option<u32>,
            amount_minor: i64,
            flow_amount_minor: i64,
            principal_minor: Option<i64>,
            interest_minor: Option<i64>,
            currency: String,
            description: String,
        }

        let mut items = Vec::with_capacity(scheduled.len() + loan_payments.len());
        for s in scheduled {
            let dir = PostingPolicy::book_cash_flow_direction(s.kind);
            items.push(RawItem {
                due_date: s.due_date,
                source: "SCHEDULED_TRANSACTION",
                sort_id: s.schedule_id,
                kind: s.kind.as_str().to_string(),
                direction: dir,
                schedule_id: Some(s.schedule_id),
                loan_id: None,
                installment_number: None,
                amount_minor: s.amount_minor,
                flow_amount_minor: s.amount_minor,
                principal_minor: None,
                interest_minor: None,
                currency: s.currency,
                description: s.description,
            });
        }
        for lp in loan_payments {
            items.push(RawItem {
                due_date: lp.due_date,
                source: "LOAN_INSTALLMENT",
                sort_id: lp.loan_id,
                kind: "LOAN_PAYMENT".to_string(),
                direction: CashFlowDirection::Outflow,
                schedule_id: None,
                loan_id: Some(lp.loan_id),
                installment_number: Some(lp.installment_number),
                amount_minor: lp.amount_minor,
                flow_amount_minor: lp.interest_minor,
                principal_minor: Some(lp.principal_minor),
                interest_minor: Some(lp.interest_minor),
                currency: lp.currency,
                description: lp.description,
            });
        }

        if items.len() > MAX_OCCURRENCES {
            return Err(FinanceError::Forecast(
                "forecast occurrence limit reached".to_string(),
            ));
        }

        items.sort_by(|a, b| {
            a.due_date
                .cmp(&b.due_date)
                .then_with(|| a.source.cmp(b.source))
                .then_with(|| a.sort_id.cmp(&b.sort_id))
        });

        struct BucketAcc {
            inflow: i64,
            outflow: i64,
            complete: bool,
            missing: BTreeSet<(String, String)>,
            occurrence_count: usize,
            transfer_count: usize,
            loan_installment_count: usize,
        }
        let mut buckets: BTreeMap<String, BucketAcc> = BTreeMap::new();
        let mut details = Vec::with_capacity(items.len());
        let mut overall_missing: BTreeSet<(String, String)> = BTreeSet::new();
        let mut total_inflow = 0i64;
        let mut total_outflow = 0i64;
        let mut total_complete = true;
        let mut transfer_count = 0usize;
        let mut loan_installment_count = 0usize;

        for item in items {
            let bucket_key = match gran.as_str() {
                "DAY" => item.due_date.clone(),
                "MONTH" => item.due_date[..7].to_string(),
                _ => item.due_date[..4].to_string(),
            };
            let b = buckets.entry(bucket_key).or_insert_with(|| BucketAcc {
                inflow: 0,
                outflow: 0,
                complete: true,
                missing: BTreeSet::new(),
                occurrence_count: 0,
                transfer_count: 0,
                loan_installment_count: 0,
            });
            b.occurrence_count += 1;
            if item.source == "LOAN_INSTALLMENT" {
                b.loan_installment_count += 1;
                loan_installment_count += 1;
            }

            let mut converted: Option<i64> = None;
            let mut flow_converted: Option<i64> = None;
            let mut missing_pair: Option<(String, String)> = None;

            if item.direction == CashFlowDirection::Transfer {
                b.transfer_count += 1;
                transfer_count += 1;
            } else {
                match fx_cache.convert_minor(item.amount_minor, &item.currency, &item.due_date) {
                    Ok(c) => {
                        let fc = if item.flow_amount_minor == item.amount_minor {
                            Ok(c)
                        } else {
                            fx_cache.convert_minor(
                                item.flow_amount_minor,
                                &item.currency,
                                &item.due_date,
                            )
                        };
                        match fc {
                            Ok(fc_val) => {
                                converted = Some(c);
                                flow_converted = Some(fc_val);
                                if item.direction == CashFlowDirection::Inflow {
                                    b.inflow += fc_val;
                                    total_inflow += fc_val;
                                } else {
                                    b.outflow += fc_val;
                                    total_outflow += fc_val;
                                }
                            }
                            Err(FinanceError::FxRateMissing {
                                currency_code,
                                rate_date,
                            }) => {
                                missing_pair = Some((currency_code.clone(), rate_date.clone()));
                                b.complete = false;
                                b.missing.insert((currency_code.clone(), rate_date.clone()));
                                overall_missing.insert((currency_code, rate_date));
                                total_complete = false;
                            }
                            Err(other) => return Err(other),
                        }
                    }
                    Err(FinanceError::FxRateMissing {
                        currency_code,
                        rate_date,
                    }) => {
                        missing_pair = Some((currency_code.clone(), rate_date.clone()));
                        b.complete = false;
                        b.missing.insert((currency_code.clone(), rate_date.clone()));
                        overall_missing.insert((currency_code, rate_date));
                        total_complete = false;
                    }
                    Err(other) => return Err(other),
                }
            }

            details.push(ForecastOccurrence {
                source: item.source.to_string(),
                due_date: item.due_date,
                kind: item.kind,
                direction: item.direction.as_str().to_string(),
                schedule_id: item.schedule_id,
                loan_id: item.loan_id,
                installment_number: item.installment_number,
                amount_minor: item.amount_minor,
                principal_minor: item.principal_minor,
                interest_minor: item.interest_minor,
                currency: item.currency,
                description: item.description,
                base_amount_minor: converted,
                flow_base_amount_minor: flow_converted,
                complete: missing_pair.is_none(),
                missing_fx: missing_pair
                    .map(|(currency, date)| vec![MissingFx { currency, date }])
                    .unwrap_or_default(),
            });
        }

        let bucket_payload: Vec<ForecastBucket> = buckets
            .into_iter()
            .map(|(period, b)| ForecastBucket {
                period,
                inflow_minor: if b.complete { Some(b.inflow) } else { None },
                outflow_minor: if b.complete { Some(b.outflow) } else { None },
                net_minor: if b.complete {
                    Some(b.inflow - b.outflow)
                } else {
                    None
                },
                complete: b.complete,
                occurrence_count: b.occurrence_count,
                transfer_count: b.transfer_count,
                loan_installment_count: b.loan_installment_count,
                missing_fx: b
                    .missing
                    .into_iter()
                    .map(|(currency, date)| MissingFx { currency, date })
                    .collect(),
            })
            .collect();

        let mut sources = vec!["SCHEDULED_TRANSACTIONS".to_string()];
        if include_loans {
            sources.push("LOAN_INSTALLMENTS".to_string());
        }

        Ok(CashFlowForecast {
            start_date: start_str,
            end_date: end_str,
            granularity: gran,
            base_currency: fx_cache.base_currency.code,
            fx_policy: "LATEST_KNOWN_ON_OR_BEFORE_DUE_DATE".to_string(),
            sources,
            scheduled_only: !include_loans,
            complete: total_complete,
            total_inflow_minor: if total_complete {
                Some(total_inflow)
            } else {
                None
            },
            total_outflow_minor: if total_complete {
                Some(total_outflow)
            } else {
                None
            },
            total_net_minor: if total_complete {
                Some(total_inflow - total_outflow)
            } else {
                None
            },
            occurrence_count: details.len(),
            transfer_count,
            loan_installment_count,
            missing_fx: overall_missing
                .into_iter()
                .map(|(currency, date)| MissingFx { currency, date })
                .collect(),
            buckets: bucket_payload,
            occurrences: details,
        })
    }
}
