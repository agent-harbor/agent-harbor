// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capture proxy's record of the organization refusal a local launch
//! meets (`specs/Credentials-Management.md` § Accounts their organization
//! refuses, rule 1).
//!
//! A local launch's transparent capture proxy knows which stored account the
//! agent presents (`--credential-account`). When the account's own provider
//! answers its login with the organization refusal (its organization turned
//! off the agent's subscription access, which no retry gets past) the proxy
//! records it: on the host, in the device's credential store
//! (`--account-health-dir`), and from a sandbox, which cannot reach the
//! store, as a marker in its own capture directory
//! (`--organization-refusal-marker`), which the next local launch imports
//! ([`ah_credentials::account_health::import_organization_refusal_markers`]).
//! The answer itself still reaches the agent: a capture session has no
//! account to switch to.

use std::path::PathBuf;

use ah_credentials::AgentSoftware;
use ah_credentials::account_health::{
    HealthTransition, health_now_ms, is_organization_refusal, record_launch_organization_refusal,
    write_organization_refusal_marker,
};

/// Where a recorder puts the refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalTarget {
    /// The device's credential store (a capture proxy on the host).
    Store(PathBuf),
    /// A marker in the session's capture directory (a sandboxed one).
    Marker(PathBuf),
}

/// Records the organization refusals a capture session meets.
#[derive(Debug, Clone)]
pub struct OrganizationRefusalRecorder {
    /// Where the refusal goes.
    target: RefusalTarget,
    /// The agent whose accounts the session's credentials are.
    agent: AgentSoftware,
}

impl OrganizationRefusalRecorder {
    /// A recorder putting `agent`'s refusals in `target`.
    pub fn new(target: RefusalTarget, agent: AgentSoftware) -> Self {
        Self { target, agent }
    }

    /// Whether `host` is one of the agent's forward-only provider hosts
    /// (telemetry, bootstrap): they carry no inference, so an answer from one
    /// is never the account's refusal.
    pub fn is_forward_only_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.agent
            .provider_model()
            .connect_redirect_hosts()
            .iter()
            .filter(|provider_host| provider_host.forward_only)
            .any(|provider_host| provider_host.host.eq_ignore_ascii_case(&host))
    }

    /// Record the answer `status`/`body` that `origin_host` sent `account`'s
    /// login, when it is the organization refusal from the account's own
    /// provider: the answer to one of the agent's inference requests
    /// (`inference_request`, as the proxy classifies them) on a host the
    /// launch routes to the provider, never a forward-only one (rule 1). The
    /// proxy intercepts only the hosts its routes name, so no third party's
    /// answer reaches this. Awaited by the exchange that met it, so the
    /// record is written before the agent, which stops at the refusal, can
    /// end the session and its proxy; a write that fails is logged and never
    /// fails the request. `local_answer` (the proxy's own answer) is never
    /// one. `account` is the launch's stored account (`--credential-account`):
    /// `None` when the launch named none, and then nothing is recorded.
    /// Returns whether the answer was the refusal.
    pub async fn observe(
        &self,
        account: Option<&str>,
        origin_host: &str,
        inference_request: bool,
        status: u16,
        local_answer: bool,
        body: &[u8],
    ) -> bool {
        if local_answer || !is_organization_refusal(status, body) {
            return false;
        }
        if !inference_request || self.is_forward_only_host(origin_host) {
            tracing::warn!(
                host = origin_host,
                "an organization refusal answered no inference request of the agent's \
                 provider; not recorded"
            );
            return false;
        }
        match account.filter(|account| !account.trim().is_empty()) {
            Some(account) => {
                let account_id = ah_account_limits::account_id(
                    self.agent,
                    ah_domain_types::account_label(account),
                );
                self.record(&account_id, origin_host).await;
            }
            None => tracing::warn!(
                "the provider refused the session's login for its organization, but the \
                 session names no stored account to record it on"
            ),
        }
        true
    }

    /// Put the refusal of `account_id` where it goes.
    async fn record(&self, account_id: &str, origin_host: &str) {
        match &self.target {
            RefusalTarget::Store(credentials_dir) => {
                match record_launch_organization_refusal(
                    credentials_dir,
                    account_id,
                    health_now_ms(),
                )
                .await
                {
                    Ok(HealthTransition::BecameUnhealthy) => tracing::warn!(
                        account = %account_id,
                        "the provider says the account's organization does not allow its \
                         subscription login; recorded, and launches on this device will not \
                         choose it again until it is verified"
                    ),
                    Ok(_) => tracing::debug!(
                        account = %account_id,
                        "organization refusal recorded again"
                    ),
                    Err(error) => tracing::warn!(
                        account = %account_id,
                        %error,
                        "could not record the organization refusal in the credential store"
                    ),
                }
            }
            RefusalTarget::Marker(capture_dir) => {
                match write_organization_refusal_marker(
                    capture_dir,
                    account_id,
                    health_now_ms(),
                    origin_host,
                ) {
                    Ok(()) => tracing::warn!(
                        account = %account_id,
                        "the provider says the account's organization does not allow its \
                         subscription login; the next launch on this device records it"
                    ),
                    Err(error) => tracing::warn!(
                        account = %account_id,
                        %error,
                        "could not write the organization refusal marker"
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::account_health::{
        ORGANIZATION_REFUSAL_MARKER_FILE, OrganizationRefusalMarker, organization_refusals,
    };

    const REFUSAL: &[u8] = br#"{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization."}}"#;

    /// Rule 1: a refusal counts only as the answer to one of the agent's
    /// inference requests, on the launch's stored account, and lands in the
    /// store or, from a sandbox, in a bodiless marker naming that account.
    #[tokio::test]
    async fn a_refusal_counts_only_on_an_inference_request_and_lands_where_it_is_sent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = OrganizationRefusalRecorder::new(
            RefusalTarget::Store(dir.path().to_path_buf()),
            AgentSoftware::Claude,
        );
        assert!(!store.is_forward_only_host("api.anthropic.com"));

        // The same message answering no inference request (a bootstrap or
        // telemetry call) is not the account's refusal.
        let host = "api.anthropic.com";
        assert!(!store.observe(Some("work"), host, false, 403, false, REFUSAL).await);
        assert!(organization_refusals(dir.path()).is_empty());
        // Neither is the proxy's own answer, nor an ordinary 403.
        assert!(!store.observe(Some("work"), host, true, 403, true, REFUSAL).await);
        assert!(!store.observe(Some("work"), host, true, 403, false, b"{}").await);
        // No stored account: the refusal is seen but recorded nowhere.
        assert!(store.observe(None, host, true, 403, false, REFUSAL).await);
        assert!(organization_refusals(dir.path()).is_empty());

        assert!(store.observe(Some("work"), host, true, 403, false, REFUSAL).await);
        assert_eq!(
            organization_refusals(dir.path()).keys().cloned().collect::<Vec<_>>(),
            ["claude:work"]
        );

        let capture = tempfile::tempdir().expect("capture");
        let marker = OrganizationRefusalRecorder::new(
            RefusalTarget::Marker(capture.path().to_path_buf()),
            AgentSoftware::Claude,
        );
        assert!(
            marker
                .observe(
                    Some("claude:work"),
                    "api.anthropic.com",
                    true,
                    401,
                    false,
                    REFUSAL
                )
                .await
        );
        let text = std::fs::read_to_string(capture.path().join(ORGANIZATION_REFUSAL_MARKER_FILE))
            .expect("the marker");
        let written: OrganizationRefusalMarker = serde_json::from_str(&text).expect("a marker");
        assert_eq!(
            (written.account_id.as_str(), written.provider_host.as_str()),
            ("claude:work", "api.anthropic.com")
        );
        assert!(!text.contains("OAuth"), "no body in the marker: {text}");
    }
}
