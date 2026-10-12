// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plan quota, as the subscription report states it.
//!
//! A subscription (Claude Pro/Max, ChatGPT Plus/Pro) is not billed per token,
//! so its traffic is reported at the API-EQUIVALENT price beside the share of
//! the plan's quota it consumed. The quota comes from the account's own
//! plan-usage telemetry — `ah_credentials::RateLimitInfo`, fed by provider
//! response headers and the browser usage adapter — which the caller converts
//! into [`PlanQuota`]. Where a provider discloses nothing the report says
//! [`QuotaStatus::Unknown`]; it never estimates a quota from token counts,
//! because plans do not publish a token-denominated limit to estimate against.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// What the account's plan-usage telemetry says, provider-neutrally.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanQuota {
    /// Requests or messages consumed in the current window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    /// The window's limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Requests or messages left in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// Share of the window used, 0–100, when the provider reports a percentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    /// When the telemetry was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
}

impl PlanQuota {
    /// True when the telemetry carries no figure at all.
    pub fn is_empty(&self) -> bool {
        self.used.is_none()
            && self.limit.is_none()
            && self.remaining.is_none()
            && self.used_percent.is_none()
    }
}

/// The quota line of a subscription report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum QuotaStatus {
    /// The provider disclosed plan usage for this account.
    Reported { quota: PlanQuota },
    /// No plan-usage telemetry is recorded for this account. Stated, not
    /// estimated.
    Unknown { reason: String },
}

impl QuotaStatus {
    /// Classify an account's telemetry, if any.
    pub fn from_telemetry(quota: Option<PlanQuota>) -> Self {
        match quota {
            Some(quota) if !quota.is_empty() => Self::Reported { quota },
            Some(_) => Self::Unknown {
                reason: "the account's plan-usage telemetry carries no usage figure".to_string(),
            },
            None => Self::Unknown {
                reason: "no plan-usage telemetry is recorded for this account".to_string(),
            },
        }
    }
}
