// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rank-2 provider API collectors (`specs/Account-Limits-Dashboard.md`
//! § Rank 2: provider API collectors).
//!
//! Milestone AL10 brought the first one, [`AnthropicOauthUsageCollector`]
//! (`GET /api/oauth/usage`), so that the scheduler has a real collector to
//! drive end to end; milestone AL12 (its Claude slice) fixed its client
//! headers and settled what it does with a setup token (below). The ChatGPT
//! and Gemini collectors are milestone AL12b.
//!
//! **Which Claude credentials it uses.** Only a Claude Code OAuth login (a
//! rotating credential), never a setup token, because that is what Claude
//! Code itself does. In the Claude Code 2.1.300 client, `fetchUtilization`
//! (the `/usage` call) returns without making a request unless the
//! credential's scopes include `user:profile`. A `claude /login` credential
//! is granted `user:profile`, `user:inference`, `user:sessions:claude_code`
//! and more, while a setup token (`CLAUDE_CODE_OAUTH_TOKEN`) is given
//! `user:inference` only: the client builds its credential with the default
//! scopes `["user:inference"]`. Whether `api.anthropic.com` would accept a
//! setup token on this endpoint is therefore never exercised by the client,
//! and it is not tried here either. A setup-token account has no API source;
//! its limits come from the proxy's `anthropic-ratelimit-unified-*` headers
//! when the account is used (rank 1) or, later, from the browser page (rank
//! 4, milestone AL13).
//!
//! A login whose stored scopes are known to lack `user:profile` is not
//! called either ([`ANTHROPIC_USAGE_SCOPE`]); one whose scopes are not
//! stored is called, and a 403 from the endpoint is
//! [`CollectError::NoUsageScope`], which leaves the credential's standing
//! alone.
//!
//! **Where the fixed client headers live.** `ah_credentials::provider_headers`
//! supplies the account-bound headers ([`AccountRef::headers`]). The
//! endpoint's fixed, non-secret client headers are this module's
//! [`ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS`] rather than entries of
//! `provider_headers.rs`: this crate must not depend on `ah-credentials`
//! (the structural half of "never logs in", `tests/dependency_closure.rs`).
//!
//! Rules every collector here follows:
//!
//! * it sends the [`AccountRef`]'s account-bound headers and the endpoint's
//!   fixed non-secret headers, nothing else;
//! * it never refreshes a credential: an expired access token is
//!   [`CollectError::CredentialExpiredAwaitingAgentRefresh`] and no request
//!   is made;
//! * it follows no redirect, so the credential is never presented to another
//!   origin;
//! * 401 is [`CollectError::Invalid`]; 403 (the credential may not read the
//!   endpoint, though it may still serve inference) is
//!   [`CollectError::NoUsageScope`], never a verdict on the credential; 429
//!   (and a 503 with `Retry-After`) is [`CollectError::Throttled`], a body
//!   the parser does not know is [`CollectError::Drift`], and no error holds body text.

use std::time::Duration;

use async_trait::async_trait;

use crate::bodies::UsageEndpoint;
use crate::collector::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank,
};
use crate::model::{CredentialKindFact, LimitProvider, LimitSource, WindowKind};
use crate::schedule::parse_retry_after;

/// The `anthropic.oauth_usage` collector id.
pub const ANTHROPIC_OAUTH_USAGE: CollectorId = CollectorId("anthropic.oauth_usage");

/// The environment variable that points the Anthropic usage collector at a
/// loopback fixture (`ah-cred-test-server`) in tests. It is read only by a
/// build with the `test-support` feature
/// ([`AnthropicOauthUsageCollector::for_daemon`]), and honoured there only
/// for an `http(s)` URL whose host is a loopback address, so even a test
/// build never sends a credential to another machine
/// ([`loopback_base_url_override`]).
pub const ANTHROPIC_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_ANTHROPIC_BASE_URL";

/// The Anthropic API origin.
pub const ANTHROPIC_API_BASE_URL: &str = "https://api.anthropic.com";

/// The beta feature Claude Code's OAuth requests carry: the client's
/// `oauth-2025-04-20` constant (Claude Code 2.1.300, defined beside its OAuth
/// scope constants). `llm_api_proxy::subscription_mode::ANTHROPIC_OAUTH_BETA_FEATURE`
/// is the same value for inference requests.
pub const ANTHROPIC_OAUTH_BETA: &str = "oauth-2025-04-20";

/// The OAuth scope Claude Code requires before it calls `GET /api/oauth/usage`
/// (Claude Code 2.1.300: `fetchUtilization` returns without a request unless
/// the credential's scopes include it; module docs).
pub const ANTHROPIC_USAGE_SCOPE: &str = "user:profile";

/// The fixed, non-secret headers of `GET /api/oauth/usage`, as Claude Code
/// 2.1.300 sends them: its `fetchUtilization` issues the GET with
/// `Content-Type: application/json` through its OAuth client, which adds the
/// bearer (here: [`AccountRef::headers`]) and the OAuth beta. `accept` names
/// the only body the parser reads.
pub const ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("anthropic-beta", ANTHROPIC_OAUTH_BETA),
    ("content-type", "application/json"),
    ("accept", "application/json"),
];

/// The largest usage body read (1 MiB). A real body is a few hundred bytes;
/// anything larger is not the known shape.
pub const MAX_USAGE_BODY_BYTES: usize = 1024 * 1024;

/// How long one collection call may take.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// `value` as a base URL when it is an `http`/`https` URL to a loopback host
/// (`localhost`, `127.0.0.0/8`, `::1`), without a trailing slash; otherwise
/// `None`. Used for the test-only base-URL overrides.
pub fn loopback_base_url_override(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let loopback = match url.host()? {
        url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    };
    loopback.then(|| value.trim().trim_end_matches('/').to_string())
}

/// `GET /api/oauth/usage` with the account's OAuth access token (the call
/// Claude Code's `/usage` makes), parsed by
/// [`crate::bodies::parse_anthropic_oauth_usage`].
#[derive(Debug, Clone)]
pub struct AnthropicOauthUsageCollector {
    client: reqwest::Client,
    base_url: String,
}

impl AnthropicOauthUsageCollector {
    /// The collector against `api.anthropic.com`.
    pub fn new() -> Self {
        Self::with_base_url(ANTHROPIC_API_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CALL_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    /// The collector the daemon runs: against `api.anthropic.com`.
    ///
    /// Only a build with the `test-support` feature (the `ah` binary the
    /// `ah-cli` tests spawn) honours [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`], and
    /// only for a loopback URL. A shipped daemon reads no override: the
    /// collector sends an account's OAuth access token, and an environment
    /// variable that redirected it, even to a loopback port another local
    /// user could bind, would be a way to take that token.
    pub fn for_daemon() -> Self {
        #[cfg(feature = "test-support")]
        if let Some(base_url) = std::env::var(ANTHROPIC_BASE_URL_OVERRIDE_ENV)
            .ok()
            .as_deref()
            .and_then(loopback_base_url_override)
        {
            return Self::with_base_url(&base_url);
        }
        Self::new()
    }
}

impl Default for AnthropicOauthUsageCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for AnthropicOauthUsageCollector {
    fn id(&self) -> CollectorId {
        ANTHROPIC_OAUTH_USAGE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::Anthropic
            && account.credential_kind == Some(CredentialKindFact::RotatingToken)
            && account.headers.get("authorization").is_some()
            // Claude Code calls the endpoint only with `user:profile`
            // (module docs); a login known to lack it is not called.
            && !account.lacks_oauth_scope(ANTHROPIC_USAGE_SCOPE)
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
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::AnthropicOauthUsage;
        let mut request = self.client.get(format!("{}{}", self.base_url, endpoint.path()));
        for (name, value) in ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS {
            request = request.header(*name, *value);
        }
        for (name, value) in account.headers.iter() {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| CollectError::Transport {
            code: if error.is_timeout() {
                "timeout"
            } else {
                "connect"
            },
        })?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_retry_after(value, ctx.now_ms));
        match status.as_u16() {
            200..=299 => {}
            401 => return Err(CollectError::Invalid),
            // A 403 refuses this endpoint, not the credential: one without
            // `user:profile` is still good for inference, and marking it
            // invalid would stop its account and report it signed out.
            403 => return Err(CollectError::NoUsageScope),
            429 => return Err(CollectError::Throttled { retry_after }),
            503 if retry_after.is_some() => return Err(CollectError::Throttled { retry_after }),
            500..=599 => return Err(CollectError::Transport { code: "status_5xx" }),
            300..=399 => {
                return Err(CollectError::Drift {
                    surface: endpoint.surface(),
                });
            }
            _ => {
                return Err(CollectError::Transport {
                    code: "status_other",
                });
            }
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_USAGE_BODY_BYTES as u64)
        {
            return Err(CollectError::Drift {
                surface: endpoint.surface(),
            });
        }
        let body = response.bytes().await.map_err(|_| CollectError::Transport { code: "body" })?;
        if body.len() > MAX_USAGE_BODY_BYTES {
            return Err(CollectError::Drift {
                surface: endpoint.surface(),
            });
        }
        let windows = endpoint.parse(&body, ctx.now_ms).map_err(|_| CollectError::Drift {
            surface: endpoint.surface(),
        })?;
        let observed = account.observed_account();
        Ok(CollectedLimits {
            windows: windows
                .into_iter()
                .map(|window| {
                    window.into_observation(
                        &observed,
                        &ctx.device_id,
                        ctx.now_ms,
                        LimitSource::ProviderApi,
                    )
                })
                .collect(),
            facts: None,
            retry_after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_base_urls_are_honoured() {
        assert_eq!(
            loopback_base_url_override("http://127.0.0.1:4242/").as_deref(),
            Some("http://127.0.0.1:4242")
        );
        assert!(loopback_base_url_override("http://localhost:1").is_some());
        assert!(loopback_base_url_override("http://[::1]:1").is_some());
        assert_eq!(loopback_base_url_override("https://api.example.com"), None);
        assert_eq!(loopback_base_url_override("http://192.0.2.10:80"), None);
        assert_eq!(loopback_base_url_override("file:///tmp/x"), None);
        assert_eq!(loopback_base_url_override("not a url"), None);
    }
}
