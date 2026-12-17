// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The re-check of an account its organization refuses (RLP-AREQ7,
//! `specs/Remote-LLM-Proxy-Account-Selection.md` § Tracking a refusal to its
//! resolution).
//!
//! An account its provider refuses for a reason outside the fleet (the
//! organization turned subscription access off, or the subscription is
//! paused) leaves rotation at its first refusal
//! ([`super::health::AccountHealthMonitor::record_organization_refusal`]) and
//! stays out until the access returns, at a time nobody tells the proxy. So
//! the proxy asks the provider itself: a task polls for the checks that are
//! due ([`super::health::AccountHealthMonitor::due_rechecks`]: the first
//! `organization-refusal-recheck-interval` after the mark, then one per
//! interval, at most one in flight per account) and makes each one off the
//! request path, attributed to no capture session and no device.
//!
//! A check is one minimal inference request with the account's credential,
//! the request shape of the setup-token probe
//! ([`ah_account_limits::probe`]; `specs/Account-Limits-Dashboard.md`
//! § Staleness-triggered refresh and the setup-token probe): one message, one
//! output token, the cheapest model. It sends to the host the proxy routes
//! `api.anthropic.com` to (the real one, or a test's fixture provider). What
//! it finds:
//!
//! - **refused**: a `401`/`403` that is the organization refusal again. The
//!   provider served nothing, so the check cost no quota.
//! - **restored**: a status below 400, or a `429` that is not the refusal
//!   (the provider authenticated the account and answered with a limit; the
//!   account is then marked limited until the reset the `429` names, as after
//!   any limit). This is the one check per episode that spends quota.
//! - **inconclusive**: anything else, including a timeout and a credential
//!   the proxy cannot load. A check never refreshes a stored login beyond
//!   what a request on it would, and never retries: the next check is one
//!   interval away.
//!
//! The body of an answer is read up to a bound and then dropped: the record
//! keeps the provider's error code or the HTTP status, never a body, and the
//! credential is never logged.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::probe::{
    MAX_PROBE_BODY_BYTES, PROBE_ANTHROPIC_BETA, PROBE_CLIENT_HEADERS, PROBE_PATH,
    probe_request_body,
};
use ah_credentials::account_health::{
    HealthSettings, RecheckOutcome, is_organization_refusal, provider_error_code, recheck_timeout,
};
use ah_credentials::provider_headers::ProviderKind;
use ah_credentials::{LimitSnapshotSource, UpstreamFault, classify_upstream_fault};
use anyhow::Context as _;

use super::health::RecheckTicket;
use super::injection::{AccountSelection, RemoteAccounts};
use super::selection::BACKOFF_WITHOUT_RESET;
use crate::mitm::MitmRoute;

/// The host whose route the re-check goes to: Anthropic's API, which is
/// where the organization refusal is answered.
const ANTHROPIC_API_HOST: &str = "api.anthropic.com";

/// The OAuth beta that admits a subscription bearer; the credential adds it
/// itself ([`super::injection::UpstreamCredential::apply`]), so it is left
/// out of the probe's list and an API key is not sent a beta it does not use.
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Limit details extracted from a re-check `429` or `2xx` inference probe.
#[derive(Debug, PartialEq, Eq)]
enum RecheckLimit {
    /// A `429` time-bounded limit with its response headers.
    TimeBounded {
        reset: ah_credentials::LimitReset,
        headers: Vec<(String, String)>,
        started_at: super::selection::ObservationTime,
        recorded_at: super::selection::ObservationTime,
    },
    /// A `429` limit without a known reset timestamp.
    WithoutReset {
        until_ms: i64,
        started_at: super::selection::ObservationTime,
        recorded_at: super::selection::ObservationTime,
    },
}

/// Response metadata from a `< 400` restored inference probe used to reconcile
/// stale holds in the limit book.
#[derive(Debug, PartialEq, Eq)]
struct RestoredProbe {
    status: u16,
    headers: Vec<(String, String)>,
    started_at: super::selection::ObservationTime,
    observed_at: super::selection::ObservationTime,
}

/// What one check found.
#[derive(Debug, PartialEq, Eq)]
struct Finding {
    outcome: RecheckOutcome,
    /// The provider's error code, the HTTP status, or why the check could
    /// not be made (never a body).
    detail: String,
    /// For a `429` that is not the refusal: the limit hold to record before
    /// ending the unhealthy mark.
    limited: Option<RecheckLimit>,
    /// For a `< 400` restored probe: the response headers and timing to
    /// reconcile against any stale holds in the limit book.
    restored_headers: Option<RestoredProbe>,
}

impl Finding {
    fn new(outcome: RecheckOutcome, detail: impl Into<String>) -> Self {
        Self {
            outcome,
            detail: detail.into(),
            limited: None,
            restored_headers: None,
        }
    }

    fn inconclusive(detail: impl Into<String>) -> Self {
        Self::new(RecheckOutcome::Inconclusive, detail)
    }
}

/// Makes the re-checks of one `serve-remote` process.
pub(crate) struct OrganizationRefusalRechecker {
    accounts: Arc<RemoteAccounts>,
    client: reqwest::Client,
    /// `https://api.anthropic.com/v1/messages`, or where a test routes it.
    url: String,
}

impl OrganizationRefusalRechecker {
    /// A rechecker over `accounts` calling the host `routes` sends
    /// `api.anthropic.com` to, trusting `upstream_ca_cert_path` like the
    /// proxy's other upstream calls.
    pub(crate) fn new(
        accounts: Arc<RemoteAccounts>,
        routes: &HashMap<String, MitmRoute>,
        upstream_ca_cert_path: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let base = routes.get(ANTHROPIC_API_HOST).map_or_else(
            || format!("https://{ANTHROPIC_API_HOST}"),
            |route| route.upstream_base_url.clone(),
        );
        let client = crate::mitm::upstream_client_builder(upstream_ca_cert_path)?
            // A redirect could carry the credential to another origin.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(recheck_timeout())
            .build()
            .context("build the re-check HTTP client")?;
        Ok(Self {
            accounts,
            client,
            url: format!("{}{PROBE_PATH}", base.trim_end_matches('/')),
        })
    }

    /// Start the checks that fall due, every `poll`, until the task is
    /// cancelled (dropping it aborts the checks in flight too).
    pub(crate) async fn run(self, poll: Duration) {
        let this = Arc::new(self);
        let mut checks = tokio::task::JoinSet::new();
        let mut ticks = tokio::time::interval(poll);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            // Reap the finished checks.
            while checks.try_join_next().is_some() {}
            // The interval is re-read every poll, like the rest of the
            // proxy host's configuration.
            let settings = this.accounts.source.settings().health;
            for ticket in this.accounts.book.health().due_rechecks(&settings) {
                let this = this.clone();
                checks.spawn(async move { this.recheck(ticket, settings).await });
            }
        }
    }

    /// Make the check of `ticket` and record what it found.
    async fn recheck(&self, ticket: RecheckTicket, settings: HealthSettings) {
        let finding = self.probe(&ticket).await;
        if let Some(limit) = finding.limited {
            // Before the mark ends: the account must never be selectable in
            // between.
            match limit {
                RecheckLimit::TimeBounded {
                    reset,
                    headers,
                    started_at,
                    recorded_at,
                } => {
                    self.accounts.book.mark_time_bounded_limit(
                        ticket.agent,
                        &ticket.name,
                        &reset,
                        headers.iter().map(|(n, v)| (n.as_str(), v.as_str())),
                        started_at,
                        recorded_at,
                    );
                }
                RecheckLimit::WithoutReset {
                    until_ms,
                    started_at,
                    recorded_at,
                } => {
                    self.accounts.book.mark_windowless_limited_for_request(
                        ticket.agent,
                        &ticket.name,
                        until_ms,
                        started_at,
                        recorded_at,
                    );
                }
            }
        }
        if let Some(restored) = finding.restored_headers {
            self.accounts.book.observe_response(
                ticket.agent,
                &ticket.name,
                super::selection::ResponseObservationContext {
                    status: restored.status,
                    is_inference: true,
                    started_at: restored.started_at,
                    observed_at: restored.observed_at,
                },
                restored.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())),
            );
        }
        self.accounts.book.health().finish_recheck(
            ticket,
            finding.outcome,
            &finding.detail,
            &settings,
        );
    }

    /// The request, and what its answer means.
    async fn probe(&self, ticket: &RecheckTicket) -> Finding {
        let credential = match self
            .accounts
            .source
            .resolve(&AccountSelection {
                agent: ticket.agent,
                account: Some(ticket.name.clone()),
            })
            .await
        {
            Ok(credential) => credential,
            Err(error) => {
                tracing::debug!(
                    account = %ticket.account_id,
                    code = error.code(),
                    "the re-check cannot load the account's credential"
                );
                return Finding::inconclusive(error.code());
            }
        };
        // The organization refusal is Anthropic's; the request shape is its
        // Messages API's.
        if credential.provider() != ProviderKind::Anthropic {
            return Finding::inconclusive("unsupported_provider");
        }
        // A held login is refreshed first when due, as a request on it would.
        let credential = match credential.for_request().await {
            Ok((credential, _generation)) => credential,
            Err(error) => return Finding::inconclusive(error.code()),
        };
        let mut request = self.client.post(&self.url).body(probe_request_body());
        for (name, value) in credential.apply(&probe_headers()) {
            request = request.header(name, value);
        }
        let started_at = super::selection::ObservationTime::now();
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(error) => return Finding::inconclusive(transport_detail(&error)),
        };
        let observed_at = super::selection::ObservationTime::now();
        let status = response.status().as_u16();
        let headers: HashMap<String, String> = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().ok()?.to_string(),
                ))
            })
            .collect();
        // The body decides the outcome of a `4xx` only; read up to a bound
        // and then dropped.
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let room = MAX_PROBE_BODY_BYTES.saturating_sub(body.len());
                    body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    if body.len() >= MAX_PROBE_BODY_BYTES {
                        break;
                    }
                }
                Ok(None) => break,
                // The status was read: a body that fails to arrive does not
                // change what the status says.
                Err(_) => break,
            }
        }
        self.classify(ticket, status, &headers, &body, started_at, observed_at)
    }

    /// What an answer of `status` means for the account.
    fn classify(
        &self,
        ticket: &RecheckTicket,
        status: u16,
        headers: &HashMap<String, String>,
        body: &[u8],
        started_at: super::selection::ObservationTime,
        observed_at: super::selection::ObservationTime,
    ) -> Finding {
        let detail = provider_error_code(body).unwrap_or_else(|| status.to_string());
        if is_organization_refusal(status, body) {
            return Finding::new(RecheckOutcome::Refused, detail);
        }
        if status < 400 {
            let mut finding = Finding::new(RecheckOutcome::Restored, status.to_string());
            finding.restored_headers = Some(RestoredProbe {
                status,
                headers: headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                started_at,
                observed_at,
            });
            return finding;
        }
        if status == 429 {
            // The provider authenticated the account and answered with a
            // limit: the access is back, and the limit holds it back as any
            // limit does.
            let recorded_at = observed_at;
            let now_ms = recorded_at.timestamp_ms;
            let cached = LimitSnapshotSource::exhausted_window(
                &self.accounts.book.snapshots(),
                &ah_account_limits::account_id(ticket.agent, &ticket.name),
                now_ms,
            );
            let fault = classify_upstream_fault(
                status,
                headers,
                &String::from_utf8_lossy(body),
                u64::try_from(now_ms).unwrap_or(0),
                cached.as_ref(),
            );
            let mut finding = Finding::new(RecheckOutcome::Restored, status.to_string());
            finding.limited = match fault {
                UpstreamFault::TimeBoundedLimit(reset) => Some(RecheckLimit::TimeBounded {
                    reset,
                    headers: headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    started_at,
                    recorded_at,
                }),
                UpstreamFault::LimitWithoutReset => Some(RecheckLimit::WithoutReset {
                    until_ms: now_ms
                        + i64::try_from(BACKOFF_WITHOUT_RESET.as_millis()).unwrap_or(i64::MAX),
                    started_at,
                    recorded_at,
                }),
                // A capacity overload is no limit of the account.
                _ => None,
            };
            return finding;
        }
        // Another `401`/`403`, a `5xx`, any other status: proves nothing.
        Finding::inconclusive(detail)
    }
}

/// The probe's fixed request headers, with the OAuth beta left to the
/// credential.
fn probe_headers() -> Vec<(String, String)> {
    PROBE_CLIENT_HEADERS
        .iter()
        .map(|(name, value)| {
            if name.eq_ignore_ascii_case("anthropic-beta") {
                let features: Vec<&str> = PROBE_ANTHROPIC_BETA
                    .split(',')
                    .map(str::trim)
                    .filter(|feature| *feature != OAUTH_BETA)
                    .collect();
                ((*name).to_string(), features.join(","))
            } else {
                ((*name).to_string(), (*value).to_string())
            }
        })
        .collect()
}

/// A fixed word for a transport failure (never the error's text, which can
/// quote the URL).
fn transport_detail(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else {
        "transport"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_headers_leave_the_oauth_beta_to_the_credential() {
        let headers = probe_headers();
        let beta = headers
            .iter()
            .find(|(name, _)| name == "anthropic-beta")
            .map(|(_, value)| value.as_str());
        assert_eq!(beta, Some("claude-code-20250219"));
        assert!(headers.iter().any(|(name, _)| name == "anthropic-version"));
        assert!(
            headers.iter().all(|(name, _)| !name.eq_ignore_ascii_case("authorization")
                && !name.eq_ignore_ascii_case("x-api-key")),
            "the probe's fixed headers carry no credential"
        );
    }
}
