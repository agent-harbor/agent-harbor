// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 — headless usage-limit **reset adapter**.
//!
//! Some providers (currently OpenAI Codex/ChatGPT, gated by
//! [`crate::types::supports_usage_reset`]) grant a stock of consumable,
//! expiring **usage-limit resets** that reset an account's weekly limit ahead
//! of its natural window boundary. Spending one is a provider *action*,
//! analogous to the refresh adapters in [`crate::refresh`]: the capacity
//! planner in [`crate::selection`] decides *which* account to reset and *when*,
//! and this adapter performs the reset headlessly.
//!
//! [`ResetAction`] is a trait so the planner/scheduling logic is exercised
//! hermetically while the concrete adapter drives the M0 mock's `/api/reset`
//! endpoint over loopback ([`HttpResetAdapter`]). The live provider trigger
//! (real Codex/ChatGPT CLI or WebUI action) is the remaining open item of
//! discovery D6 and is out of hermetic reach; it slots behind the same trait.

use crate::error::{Error, Result};
use serde::Deserialize;

/// Outcome of a successful reset trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetOutcome {
    /// Provider/mock-reported count of resets performed against the account
    /// so far. From the mock this is a monotonic counter; from a live provider
    /// it is whatever the trigger surface returns (best-effort).
    pub reset_count: u64,
}

/// A provider action that spends one banked usage-limit reset on `account`,
/// headlessly. `Ok` restores the account's quota window; `Err` counts as a
/// reset failure the caller may back off on.
pub trait ResetAction {
    /// Trigger a reset for `account`.
    fn trigger_reset(
        &self,
        account: &str,
    ) -> impl std::future::Future<Output = Result<ResetOutcome>> + Send;
}

#[derive(Debug, Deserialize)]
struct ResetResponse {
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    reset_count: u64,
}

/// A reqwest-backed [`ResetAction`] that drives the hermetic M0 mock provider's
/// `POST /api/reset` endpoint (`ah-cred-test-server`). This is the offline,
/// no-secrets test transport; the real-provider trigger is deferred (D6).
pub struct HttpResetAdapter {
    base: String,
    client: reqwest::Client,
}

impl HttpResetAdapter {
    /// Build an adapter targeting the mock provider rooted at `base`
    /// (e.g. `http://127.0.0.1:PORT`).
    pub fn new(base: impl Into<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| Error::UsageReset(format!("failed to build reset transport: {e}")))?;
        Ok(Self {
            base: base.into(),
            client,
        })
    }
}

impl ResetAction for HttpResetAdapter {
    async fn trigger_reset(&self, _account: &str) -> Result<ResetOutcome> {
        let url = format!("{}/api/reset", self.base.trim_end_matches('/'));
        let response = self
            .client
            .post(&url)
            .send()
            .await
            .map_err(|e| Error::UsageReset(format!("reset request failed: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::UsageReset(format!(
                "reset endpoint returned status {}",
                status.as_u16()
            )));
        }
        let parsed: ResetResponse = response
            .json()
            .await
            .map_err(|e| Error::UsageReset(format!("failed to parse reset response: {e}")))?;
        if !parsed.reset {
            return Err(Error::UsageReset(
                "provider did not confirm the reset".to_string(),
            ));
        }
        Ok(ResetOutcome {
            reset_count: parsed.reset_count,
        })
    }
}
