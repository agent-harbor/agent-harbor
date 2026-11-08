// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The setup-token probe, `anthropic.unified_probe`
//! (`specs/Account-Limits-Dashboard.md` § "Staleness-triggered refresh and
//! the setup-token probe"; milestone AL25 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A Claude account that holds only a `claude setup-token` credential
//! (`user:inference` scope) has no quota-free usage source: Claude Code
//! never calls `/api/oauth/usage` with one (module docs of
//! [`crate::api_collectors`]). What every Messages API answer carries is the
//! `anthropic-ratelimit-unified-*` header family, which the proxy already
//! records for the account's own traffic. So the probe sends **one minimal
//! inference request** and reads those headers through the proxy capture's
//! own path, [`crate::headers::read_limit_headers`] and
//! [`crate::headers::HeaderWindow::into_observation_tagged`]: its windows are
//! `proxy_header` observations of the `anthropic-ratelimit-unified` family
//! exactly as the proxy would record them, except that their `source_detail`
//! is [`SETUP_TOKEN_PROBE_SOURCE_DETAIL`], so the probe's calls (the only
//! quota the dashboard spends) can be counted apart from the account's
//! traffic.
//!
//! It is the one collector that spends model quota (the spec's single,
//! bounded exception to AL-AREQ11), so:
//!
//! * it supports only a setup-token account (limit provider `anthropic`,
//!   kind `long-lived-issued-token`, with an `authorization` header), never a
//!   Claude OAuth login (whose usage API is free) or an API key;
//! * the request is the smallest there is, and fixed
//!   ([`probe_request_body`]): `max_tokens` 1, one message with a fixed
//!   trivial prompt, the model `ah_credentials::cdp_mint::probe_organization`
//!   uses, and the client identity a Claude subscription credential is
//!   served with (Claude Code's system prompt, betas and agent string, as
//!   the proxy's subscription mode sends them; [`PROBE_CLIENT_HEADERS`]);
//! * its rank is [`CollectorRank::QuotaProbe`], which no
//!   `credentials.account-limits.collectors` entry names: the scheduler runs
//!   it only within the bounds of `[credentials.account-limits.probe]`;
//! * the response body is drained up to [`MAX_PROBE_BODY_BYTES`] and
//!   discarded unread, and no error carries a header value, a body or the
//!   token ([`CollectError`] holds typed values only).
//!
//! Which of that client identity the Messages API requires of a setup token
//! on the smallest model is unconfirmed; the milestone's live step settles
//! it, and a refusal shows as a transport error with its status class,
//! never as an invalid credential.

use std::time::Duration;

use async_trait::async_trait;

use crate::api_collectors::{
    ANTHROPIC_API_BASE_URL, ANTHROPIC_BASE_URL_OVERRIDE_ENV, daemon_base_url,
};
use crate::collector::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank, HttpStatusClass,
};
use crate::headers::{HeaderFamily, read_limit_headers};
use crate::model::{CredentialKindFact, LimitProvider, WindowKind};
use crate::schedule::parse_retry_after;

/// The `source_detail` of every window the probe records. The probe reads the
/// proxy's header family through the proxy's own parser, so without a tag of
/// its own its rows are indistinguishable from the account's real traffic and
/// its quota spend cannot be counted. The source stays `proxy_header`; the
/// operator's counting query is in `specs/Account-Limits-Dashboard.md`
/// § "Counting probe calls". Rows recorded before this tag existed carry the
/// header family and are not reclassified.
pub const SETUP_TOKEN_PROBE_SOURCE_DETAIL: &str = "setup-token-probe";

/// Whether a stored `source_detail` is the probe's tag.
pub fn is_probe_source_detail(source_detail: Option<&str>) -> bool {
    source_detail == Some(SETUP_TOKEN_PROBE_SOURCE_DETAIL)
}

/// The `anthropic.unified_probe` collector id.
pub const ANTHROPIC_UNIFIED_PROBE: CollectorId = CollectorId("anthropic.unified_probe");

/// The Messages API path the probe posts to.
pub const PROBE_PATH: &str = "/v1/messages";

/// The model the probe asks for: the smallest current Claude model, the one
/// `ah_credentials::cdp_mint::probe_organization` uses
/// ([`ah_domain_types::model_defaults::ANTHROPIC_PROBE`]).
pub const PROBE_MODEL: &str = ah_domain_types::model_defaults::ANTHROPIC_PROBE;

/// The probe's fixed, trivial prompt.
pub const PROBE_PROMPT: &str = "ping";

/// The system prompt Claude Code opens every Messages request with: the
/// identity under which the API serves a Claude subscription credential
/// (a setup token is one) to a client other than Claude Code. A request
/// without it is reported to be refused for such a credential; whether
/// the smallest model needs it is unconfirmed (**U**, settled by the
/// milestone's live step), and it costs a handful of input tokens.
pub const PROBE_SYSTEM: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// The most output the probe may cause: one token.
pub const PROBE_MAX_TOKENS: u32 = 1;

/// The fixed request body: the smallest Messages API request
/// (<https://docs.anthropic.com/en/api/messages>) a Claude subscription
/// credential is served with, [`PROBE_MODEL`], [`PROBE_MAX_TOKENS`],
/// [`PROBE_SYSTEM`] and [`PROBE_PROMPT`]. Built from those constants, so the
/// model has its one source (`ah_domain_types::model_defaults`).
pub fn probe_request_body() -> String {
    serde_json::json!({
        "model": PROBE_MODEL,
        "max_tokens": PROBE_MAX_TOKENS,
        "system": PROBE_SYSTEM,
        "messages": [{"role": "user", "content": PROBE_PROMPT}],
    })
    .to_string()
}

/// The Anthropic API version every Messages request names
/// (<https://docs.anthropic.com/en/api/versioning>).
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The `anthropic-beta` features of the probe: the OAuth beta that admits a
/// subscription bearer on the Messages API
/// ([`crate::api_collectors::ANTHROPIC_OAUTH_BETA`]) and
/// Claude Code's own `claude-code-20250219`, the pair the proxy's
/// subscription mode sends with a Claude subscription token
/// (`llm_api_proxy::subscription_mode::ANTHROPIC_BETA_FEATURES`, whose other
/// features concern tool use and thinking, which the probe does not use).
pub const PROBE_ANTHROPIC_BETA: &str = "oauth-2025-04-20,claude-code-20250219";

/// The `User-Agent` of the probe: Claude Code's (`claude-cli/<version>
/// (external, cli)`, the version whose client the Account Limits collectors
/// were read from), as the proxy's subscription mode sends a Claude CLI
/// agent string with a subscription token.
pub const PROBE_USER_AGENT: &str = "claude-cli/2.1.300 (external, cli)";

/// The fixed, non-secret headers of the probe: the API version, the betas
/// and client identity a Claude subscription credential is served with
/// ([`PROBE_ANTHROPIC_BETA`], [`PROBE_USER_AGENT`], Claude Code's `x-app:
/// cli`) and the body's type. The bearer is the [`AccountRef`]'s.
pub const PROBE_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("anthropic-version", ANTHROPIC_VERSION),
    ("anthropic-beta", PROBE_ANTHROPIC_BETA),
    ("user-agent", PROBE_USER_AGENT),
    ("x-app", "cli"),
    ("content-type", "application/json"),
    ("accept", "application/json"),
];

/// The most of the response body read before it is discarded (a minimal
/// answer is a few hundred bytes).
pub const MAX_PROBE_BODY_BYTES: usize = 64 * 1024;

/// How long one probe may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// The [`CollectError::Transport`] code of an answer that carried no
/// `anthropic-ratelimit-unified-*` header.
pub const NO_LIMIT_HEADERS: &str = "no_limit_headers";

/// The setup-token probe (module docs).
#[derive(Debug, Clone)]
pub struct AnthropicUnifiedProbeCollector {
    client: reqwest::Client,
    base_url: String,
}

impl AnthropicUnifiedProbeCollector {
    /// The probe against `api.anthropic.com`.
    pub fn new() -> Self {
        Self::with_base_url(ANTHROPIC_API_BASE_URL)
    }

    /// The probe against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        let client = reqwest::Client::builder()
            // A redirect could carry the bearer to another origin.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PROBE_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    /// The probe the daemon runs: against `api.anthropic.com`; only a build
    /// with the `test-support` feature honours the Anthropic loopback
    /// override ([`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]), as the usage collector
    /// does.
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            ANTHROPIC_BASE_URL_OVERRIDE_ENV,
            ANTHROPIC_API_BASE_URL,
        ))
    }

    /// Whether `account` is a setup-token Claude account the probe serves.
    pub fn serves(account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::Anthropic
            && account.credential_kind == Some(CredentialKindFact::LongLivedIssuedToken)
            && account.headers.get("authorization").is_some()
    }
}

impl Default for AnthropicUnifiedProbeCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for AnthropicUnifiedProbeCollector {
    fn id(&self) -> CollectorId {
        ANTHROPIC_UNIFIED_PROBE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::QuotaProbe
    }

    fn supports(&self, account: &AccountRef) -> bool {
        Self::serves(account)
    }

    fn host(&self, _account: &AccountRef) -> String {
        reqwest::Url::parse(&self.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| self.base_url.clone())
    }

    fn expected_windows(&self, _account: &AccountRef) -> Vec<(WindowKind, String)> {
        vec![
            (WindowKind::Rolling5h, String::new()),
            (WindowKind::Weekly, String::new()),
        ]
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        let mut request = self
            .client
            .post(format!("{}{PROBE_PATH}", self.base_url))
            .body(probe_request_body());
        for (name, value) in PROBE_CLIENT_HEADERS {
            request = request.header(*name, *value);
        }
        // The account-bound headers (the bearer); one that names a fixed
        // header too (an `anthropic-beta` of its own) replaces it.
        for (name, value) in account.headers.iter() {
            if PROBE_CLIENT_HEADERS.iter().any(|(fixed, _)| fixed.eq_ignore_ascii_case(name)) {
                continue;
            }
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| {
            CollectError::transport(if error.is_timeout() {
                "timeout"
            } else {
                "connect"
            })
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_retry_after(value, ctx.now_ms));
        // The headers, read before the body is drained.
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
            })
            .collect();
        drain_body(response).await;
        match status {
            // A limited account's 429 carries the `rejected` status and the
            // reset: both are readings.
            200..=299 | 429 => {}
            401 => {
                return Err(CollectError::Invalid {
                    status: Some(HttpStatusClass::Unauthorized),
                });
            }
            // The credential may not use this model or endpoint; it may
            // still serve the agent. Never a verdict on the credential.
            403 => return Err(CollectError::NoUsageScope),
            500..=599 => {
                return Err(CollectError::Transport {
                    code: "status_5xx",
                    status: Some(HttpStatusClass::ServerError),
                });
            }
            other => {
                return Err(CollectError::Transport {
                    code: "status_other",
                    status: Some(HttpStatusClass::of(other)),
                });
            }
        }
        let observed = account.observed_account();
        let reading = read_limit_headers(LimitProvider::Anthropic, headers, ctx.now_ms);
        if !reading
            .windows
            .iter()
            .any(|window| window.family == HeaderFamily::AnthropicUnified)
        {
            return Err(CollectError::transport(NO_LIMIT_HEADERS));
        }
        let windows = reading
            .windows
            .into_iter()
            .map(|window| {
                window.into_observation_tagged(
                    &observed,
                    &ctx.device_id,
                    ctx.now_ms,
                    SETUP_TOKEN_PROBE_SOURCE_DETAIL,
                )
            })
            .collect();
        Ok(CollectedLimits {
            windows,
            facts: None,
            retry_after,
            variant: None,
            member_drifts: Vec::new(),
        })
    }
}

/// Read and discard at most [`MAX_PROBE_BODY_BYTES`] of `response`'s body,
/// so the connection can be reused; nothing of it is kept or logged.
async fn drain_body(mut response: reqwest::Response) {
    let mut read = 0usize;
    while read < MAX_PROBE_BODY_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => read = read.saturating_add(chunk.len()),
            Ok(None) | Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixed body is the smallest request: one output token, one fixed
    /// message, the smallest model.
    #[test]
    fn the_probe_body_is_minimal() {
        let body: serde_json::Value = serde_json::from_str(&probe_request_body()).expect("json");
        assert_eq!(body["max_tokens"], PROBE_MAX_TOKENS);
        assert_eq!(body["model"], PROBE_MODEL);
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["messages"][0]["content"], PROBE_PROMPT);
        assert_eq!(body["system"], PROBE_SYSTEM);
        assert_eq!(body.as_object().map(|object| object.len()), Some(4));
    }

    /// The probe names the OAuth beta the usage collector sends, and Claude
    /// Code's own beta, as the proxy's subscription mode does.
    #[test]
    fn the_probe_betas_are_the_subscription_pair() {
        let betas: Vec<&str> = PROBE_ANTHROPIC_BETA.split(',').collect();
        assert_eq!(
            betas,
            [
                crate::api_collectors::ANTHROPIC_OAUTH_BETA,
                "claude-code-20250219"
            ]
        );
    }
}
