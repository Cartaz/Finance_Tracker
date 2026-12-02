//! Canonical temporal tracking-boundary semantics.
//! Direct port of `core/tracking_policy.py`.

use serde::{Deserialize, Serialize};

use crate::calendar::{parse_iso_date, parse_iso_time};
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackingBoundaryStatus {
    Valid,
    BeforeBoundary,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackingBoundaryResult {
    pub status: TrackingBoundaryStatus,
}

pub struct TrackingBoundaryPolicy;

impl TrackingBoundaryPolicy {
    pub fn classify(
        tracking_start_date: &str,
        tracking_start_time: Option<&str>,
        transaction_date: &str,
        transaction_time: Option<&str>,
        opening_balance: bool,
    ) -> Result<TrackingBoundaryResult> {
        let start_date = parse_iso_date(tracking_start_date)?;
        let posting_date = parse_iso_date(transaction_date)?;

        if posting_date < start_date {
            return Ok(TrackingBoundaryResult {
                status: TrackingBoundaryStatus::BeforeBoundary,
            });
        }
        if posting_date > start_date {
            return Ok(TrackingBoundaryResult {
                status: TrackingBoundaryStatus::Valid,
            });
        }

        if opening_balance && transaction_time == tracking_start_time {
            return Ok(TrackingBoundaryResult {
                status: TrackingBoundaryStatus::Valid,
            });
        }
        let (Some(start_t_str), Some(post_t_str)) = (tracking_start_time, transaction_time) else {
            return Ok(TrackingBoundaryResult {
                status: TrackingBoundaryStatus::Ambiguous,
            });
        };

        let (start_time, _) = parse_iso_time(start_t_str)?;
        let (posting_time, _) = parse_iso_time(post_t_str)?;
        if posting_time < start_time {
            return Ok(TrackingBoundaryResult {
                status: TrackingBoundaryStatus::BeforeBoundary,
            });
        }
        Ok(TrackingBoundaryResult {
            status: TrackingBoundaryStatus::Valid,
        })
    }
}
