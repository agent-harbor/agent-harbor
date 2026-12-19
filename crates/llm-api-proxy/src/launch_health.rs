// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capture proxy's record of the organization refusal a local launch
//! meets (`specs/Credentials-Management.md` § Accounts their organization
//! refuses, rule 1).
//!
//! A local launch's transparent capture proxy knows which stored account the
//! agent presents (`--credential-account`, or the active
//! `--account-credential` profile). When the provider answers that account's
//! login with the organization refusal — its organization turned off the
//! agent's subscription access, which no retry gets past — the proxy records
//! it in the device's credential store (`--account-health-dir`), and the
//! launcher's selection then excludes the account
//! ([`ah_credentials::account_health::organization_refusals`]). The answer
//! itself still reaches the agent: a capture session has no account to
//! switch to.

use std::path::PathBuf;

use ah_credentials::AgentSoftware;
use ah_credentials::account_health::{
    HealthTransition, health_now_ms, is_organization_refusal, record_launch_organization_refusal,
};

/// Records the organization refusals a capture session meets in the launch
/// health file of one credential store.
#[derive(Debug, Clone)]
pub struct OrganizationRefusalRecorder {
    /// The credential store's directory.
    credentials_dir: PathBuf,
    /// The agent whose accounts the session's credentials are.
    agent: AgentSoftware,
}

impl OrganizationRefusalRecorder {
    /// A recorder writing to the store `credentials_dir`, for `agent`'s
    /// accounts.
    pub fn new(credentials_dir: PathBuf, agent: AgentSoftware) -> Self {
        Self {
            credentials_dir,
            agent,
        }
    }

    /// Record the answer `status`/`body` the provider sent `account`'s login,
    /// when it is the organization refusal. Awaited by the exchange that met
    /// it, so the record is written before the agent, which stops at the
    /// refusal, can end the session and its proxy; a write that fails is
    /// logged and never fails the request. `local_answer` (the proxy's own
    /// answer) is never one. Returns whether the answer was the refusal.
    pub async fn observe(
        &self,
        account: Option<&str>,
        status: u16,
        local_answer: bool,
        body: &[u8],
    ) -> bool {
        if local_answer || !is_organization_refusal(status, body) {
            return false;
        }
        match account.filter(|account| !account.trim().is_empty()) {
            Some(account) => {
                self.record(&ah_account_limits::account_id(
                    self.agent,
                    ah_domain_types::account_label(account),
                ))
                .await;
            }
            None => tracing::warn!(
                "the provider refused the session's login for its organization, but the \
                 session names no stored account to record it on"
            ),
        }
        true
    }

    /// Write the refusal of `account_id` to the store.
    async fn record(&self, account_id: &str) {
        match record_launch_organization_refusal(&self.credentials_dir, account_id, health_now_ms())
            .await
        {
            Ok(HealthTransition::BecameUnhealthy) => tracing::warn!(
                account = %account_id,
                "the provider says the account's organization does not allow its subscription \
                 login; recorded, and launches on this device will not choose it again until \
                 it is verified"
            ),
            Ok(_) => tracing::debug!(account = %account_id, "organization refusal recorded again"),
            Err(error) => tracing::warn!(
                account = %account_id,
                %error,
                "could not record the organization refusal in the credential store"
            ),
        }
    }
}
