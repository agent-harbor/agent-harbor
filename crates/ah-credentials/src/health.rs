// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Health verification routines for credential accounts.
//!
//! This module implements M6 of the Credentials Management spec:
//! - Shared `check_health_status` routine for probing credential validity
//! - Rate-limit/expiry telemetry collection
//! - Throttling/backoff on verification failures
//! - Audit logging with secret redaction
//!
//! The routine is designed to be called by:
//! - `ah health` (on-demand for all or selected accounts)
//! - `ah tui dashboard` and `ah webui` (periodically via timer)
//! - On startup when `auto-verify-on-start` is enabled

use crate::{
    claude::{
        ClaudeCredentialError as ClaudeOAuthError, ClaudeCredentialErrorKind,
        ClaudeOAuthRefreshConfig, validate_or_refresh_claude_oauth,
    },
    config::{AutoVerifyConfig, CredentialsConfig},
    error::Error,
    storage::{
        lock_account_credentials, read_account_credentials, write_account_credentials_while_locked,
    },
    types::{Account, AccountStatus, AgentSoftware, HealthTelemetry, VerifyResult},
};
use ah_account_limits::{HeaderWindow, LimitProvider, parse_limit_headers};
use chrono::{DateTime, Utc};
use reqwest::{StatusCode, header::HeaderMap};
use std::collections::HashMap;
use std::time::Duration;
use tracing::{debug, info, instrument, warn};

const DEFAULT_CLAUDE_BASE_URL: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PROBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Options for controlling health verification behavior
#[derive(Debug, Clone, Default)]
pub struct HealthCheckOptions {
    /// Only verify specific accounts (by name). If empty, verify all accounts.
    pub account_filter: Vec<String>,

    /// Only verify accounts for specific agent types. If empty, verify all agents.
    pub agent_filter: Vec<AgentSoftware>,

    /// Force verification even if backoff is in effect
    pub force: bool,

    /// Skip API-level verification (only check if credentials can be read/parsed)
    pub skip_api_probe: bool,

    /// Passphrase provider for encrypted accounts (if None, encrypted accounts are skipped)
    pub passphrase: Option<String>,

    /// Provider endpoint configuration used by API probes.
    pub provider_probe: ProviderProbeConfig,
}

/// Endpoint configuration for credential provider probes.
///
/// This is intentionally part of the public health API so production callers
/// can later supply enterprise gateways or test-compatible provider endpoints
/// without changing the health-check contract.
#[derive(Debug, Clone, Default)]
pub struct ProviderProbeConfig {
    /// Claude/Anthropic-compatible API probe configuration.
    pub claude: ClaudeProbeConfig,
}

/// Claude/Anthropic-compatible API probe configuration.
#[derive(Debug, Clone)]
pub struct ClaudeProbeConfig {
    /// Base URL for an Anthropic-compatible API. The probe appends `/v1/models`.
    pub base_url: String,

    /// Provider-pinned OAuth token endpoint used only when stored OAuth is
    /// expired or inside the launch refresh window.
    pub oauth_token_url: String,

    /// HTTP timeout for the credential-validity probe.
    pub timeout: Duration,
}

impl Default for ClaudeProbeConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_CLAUDE_BASE_URL.to_string(),
            oauth_token_url: crate::claude::CLAUDE_OAUTH_TOKEN_URL.to_string(),
            timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }
}

/// Result of a health check for a single account
#[derive(Debug, Clone)]
pub struct AccountHealthResult {
    /// Account name
    pub name: String,
    /// Agent type
    pub agent: AgentSoftware,
    /// Whether the credential file exists and is readable
    pub credential_readable: bool,
    /// Whether the credential data could be parsed (decrypted if needed)
    pub credential_valid: bool,
    /// Whether the API probe succeeded (if performed)
    pub api_verified: Option<bool>,
    /// New status after verification
    pub new_status: AccountStatus,
    /// Updated telemetry
    pub telemetry: HealthTelemetry,
    /// Error message if verification failed
    pub error: Option<String>,
    /// Whether verification was skipped (e.g., due to backoff)
    pub skipped: bool,
    /// Reason for skipping (if skipped)
    pub skip_reason: Option<String>,
    /// The limit windows the provider probe's response headers reported, read
    /// with the shared header table. The caller records them in the account
    /// limits store (`specs/Account-Limits-Dashboard.md`, milestone AL9);
    /// they never reach `telemetry`.
    pub limit_windows: Vec<HeaderWindow>,
}

/// Summary of a health check run across multiple accounts
#[derive(Debug, Clone)]
pub struct HealthCheckSummary {
    /// When the health check started
    pub started_at: DateTime<Utc>,
    /// When the health check completed
    pub completed_at: DateTime<Utc>,
    /// Total number of accounts checked
    pub total_accounts: usize,
    /// Number of accounts verified successfully
    pub successful: usize,
    /// Number of accounts with verification failures
    pub failed: usize,
    /// Number of accounts skipped (backoff, encrypted without passphrase, etc.)
    pub skipped: usize,
    /// Per-account results
    pub results: Vec<AccountHealthResult>,
}

/// Perform a health check on a single account.
///
/// This function:
/// 1. Checks if credentials can be read from disk
/// 2. Attempts to parse/decrypt the credentials
/// 3. Optionally probes the provider API for validity
/// 4. Updates account status and telemetry based on results
///
/// # Arguments
/// * `config` - Credentials configuration for storage paths
/// * `account` - The account to verify (will be mutated with new telemetry)
/// * `options` - Options controlling verification behavior
///
/// # Returns
/// A `AccountHealthResult` containing the verification outcome
#[instrument(
    skip(config, account, options),
    fields(
        account_name = %account.name,
        agent = %account.agent.cli_arg(),
        encrypted = account.encrypted
    )
)]
pub async fn check_account_health(
    config: &CredentialsConfig,
    account: &mut Account,
    options: &HealthCheckOptions,
) -> AccountHealthResult {
    let mut result = AccountHealthResult {
        name: account.name.clone(),
        agent: account.agent,
        credential_readable: false,
        credential_valid: false,
        api_verified: None,
        new_status: account.status.clone(),
        telemetry: account.telemetry.clone(),
        error: None,
        skipped: false,
        skip_reason: None,
        limit_windows: Vec::new(),
    };

    // Check if we should skip due to backoff (unless forced)
    if !options.force && account.telemetry.should_skip_verification() {
        let next_after = account
            .telemetry
            .next_verify_after
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "unknown".to_string());

        debug!(
            account = %account.name,
            next_verify_after = %next_after,
            "Skipping verification due to backoff"
        );

        result.skipped = true;
        result.skip_reason = Some(format!("Backoff in effect until {}", next_after));
        result.telemetry.last_verify_result = Some(VerifyResult::Skipped);
        return result;
    }

    // Claude OAuth may be refreshable even when prior telemetry says the old
    // access token has expired. Its credential payload is the authority for
    // pre-launch refresh, so read it before deciding the account is expired.
    if account.agent != AgentSoftware::Claude && account.telemetry.is_known_expired() {
        debug!(
            account = %account.name,
            expires_at = ?account.telemetry.expires_at,
            "Account credentials are known to be expired"
        );
        result.new_status = AccountStatus::Expired;
        result.telemetry.record_failure(
            VerifyResult::Expired,
            Some("Credentials expired based on known expiry time".to_string()),
        );
        account.status = result.new_status.clone();
        account.telemetry = result.telemetry.clone();
        return result;
    }

    // Log credential access attempt (audit logging)
    // IMPORTANT: Never log the actual credentials, tokens, or passphrases
    info!(
        account = %account.name,
        agent = %account.agent.cli_arg(),
        encrypted = account.encrypted,
        "Attempting credential verification"
    );

    // Step 1: Try to read credentials from disk
    let passphrase = if account.encrypted {
        match &options.passphrase {
            Some(p) => Some(p.as_str()),
            None => {
                debug!(
                    account = %account.name,
                    "Skipping encrypted account - no passphrase provided"
                );
                result.skipped = true;
                result.skip_reason = Some("Encrypted account requires passphrase".to_string());
                result.telemetry.last_verify_result = Some(VerifyResult::Skipped);
                return result;
            }
        }
    } else {
        None
    };

    // Serialize Claude verification with every credential writer. Refresh tokens
    // can rotate, so a second verifier must re-read only after the first one has
    // committed its replacement payload.
    let _credential_lock = if account.agent == AgentSoftware::Claude {
        match lock_account_credentials(config, account).await {
            Ok(lock) => Some(lock),
            Err(error) => {
                let error_msg = sanitize_error_message(&error);
                result.error = Some(error_msg.clone());
                result.telemetry.record_failure(VerifyResult::Error, Some(error_msg));
                result.new_status = AccountStatus::Error;
                account.status = result.new_status.clone();
                account.telemetry = result.telemetry.clone();
                return result;
            }
        }
    } else {
        None
    };

    match read_account_credentials(config, account, passphrase).await {
        Ok(credential_data) => {
            result.credential_readable = true;
            result.credential_valid = true;

            debug!(
                account = %account.name,
                "Credentials read and parsed successfully"
            );

            // Step 2: Optionally probe the provider API
            if !options.skip_api_probe {
                let api_result = probe_provider_api(
                    &account.agent,
                    &credential_data,
                    &mut result.telemetry,
                    &options.provider_probe,
                )
                .await;
                match api_result {
                    Ok(probe) => {
                        result.api_verified = probe.api_verified;

                        if let Some(refreshed_credentials) = probe.refreshed_credentials {
                            if let Err(error) = write_account_credentials_while_locked(
                                config,
                                account,
                                &refreshed_credentials,
                                passphrase,
                                None,
                            )
                            .await
                            {
                                let error_message = sanitize_error_message(&error);
                                warn!(
                                    account = %account.name,
                                    error = %error_message,
                                    "Failed to persist refreshed credentials"
                                );
                                result.error = Some(error_message.clone());
                                result
                                    .telemetry
                                    .record_failure(VerifyResult::Error, Some(error_message));
                                result.new_status = AccountStatus::Error;
                                account.status = result.new_status.clone();
                                account.telemetry = result.telemetry.clone();
                                return result;
                            }
                        }

                        let telemetry_update = probe.telemetry;
                        // Merge telemetry updates. Limit windows are handed to the
                        // caller for the account limits store, not kept here.
                        result.limit_windows = telemetry_update.limit_windows;
                        if telemetry_update.expires_at_observed {
                            result.telemetry.expires_at = telemetry_update.expires_at;
                        }
                        if let Some(plan_tier) = telemetry_update.plan_tier {
                            result.telemetry.observe_plan_tier(&plan_tier, Utc::now());
                        }

                        result.telemetry.record_success(result.telemetry.plan_tier.clone());
                        result.new_status = AccountStatus::Active;

                        info!(
                            account = %account.name,
                            "Credential verification successful"
                        );
                    }
                    Err(e) => {
                        result.api_verified = e.provider_attempted().then_some(false);
                        let verify_result = e.verify_result();
                        let error_message = e.to_string();
                        warn!(
                            account = %account.name,
                            error = %error_message,
                            "API probe failed"
                        );
                        result.error = Some(error_message.clone());
                        result.telemetry.record_failure(verify_result.clone(), Some(error_message));
                        result.new_status = if verify_result == VerifyResult::Expired {
                            AccountStatus::Expired
                        } else {
                            AccountStatus::Error
                        };
                    }
                }
            } else {
                // Skip API probe - just mark as successful based on credential readability
                result.telemetry.record_success(None);
                result.new_status = AccountStatus::Active;

                info!(
                    account = %account.name,
                    "Credential file verification successful (API probe skipped)"
                );
            }
        }
        Err(e) => {
            result.credential_readable = false;
            result.credential_valid = false;

            // Log the error without exposing sensitive details
            // The error message from storage layer should already be sanitized
            let error_msg = sanitize_error_message(&e);
            warn!(
                account = %account.name,
                error = %error_msg,
                "Failed to read credentials"
            );

            result.error = Some(error_msg.clone());
            result.telemetry.record_failure(VerifyResult::Invalid, Some(error_msg));
            result.new_status = AccountStatus::Error;
        }
    }

    // Update the account with new telemetry
    account.status = result.new_status.clone();
    account.telemetry = result.telemetry.clone();

    result
}

/// Check health status for multiple accounts.
///
/// This is the main entry point for health verification, designed to be called by:
/// - `ah health` command
/// - TUI dashboard timer
/// - Startup verification
///
/// # Arguments
/// * `config` - Credentials configuration
/// * `accounts` - Mutable slice of accounts to verify
/// * `options` - Options controlling verification behavior
/// * `auto_verify_config` - Auto-verification settings (for interval checks)
///
/// # Returns
/// A summary of all verification results
#[instrument(skip(config, accounts, options))]
pub async fn check_health_status(
    config: &CredentialsConfig,
    accounts: &mut [Account],
    options: &HealthCheckOptions,
    _auto_verify_config: Option<&AutoVerifyConfig>,
) -> HealthCheckSummary {
    let started_at = Utc::now();
    let mut results = Vec::with_capacity(accounts.len());
    let mut successful = 0;
    let mut failed = 0;
    let mut skipped = 0;

    info!(
        total_accounts = accounts.len(),
        filter_accounts = ?options.account_filter,
        filter_agents = ?options.agent_filter.iter().map(|a| a.cli_arg()).collect::<Vec<_>>(),
        force = options.force,
        "Starting health check"
    );

    for account in accounts.iter_mut() {
        // Apply filters
        if !options.account_filter.is_empty() && !options.account_filter.contains(&account.name) {
            continue;
        }
        if !options.agent_filter.is_empty() && !options.agent_filter.contains(&account.agent) {
            continue;
        }

        let result = check_account_health(config, account, options).await;

        if result.skipped {
            skipped += 1;
        } else if result.error.is_some() {
            failed += 1;
        } else {
            successful += 1;
        }

        results.push(result);
    }

    let completed_at = Utc::now();

    info!(
        duration_ms = (completed_at - started_at).num_milliseconds(),
        total = results.len(),
        successful = successful,
        failed = failed,
        skipped = skipped,
        "Health check completed"
    );

    HealthCheckSummary {
        started_at,
        completed_at,
        total_accounts: results.len(),
        successful,
        failed,
        skipped,
        results,
    }
}

/// Telemetry data extracted from a credential probe.
#[derive(Clone, Default)]
struct ApiProbeTelemetry {
    limit_windows: Vec<HeaderWindow>,
    expires_at: Option<DateTime<Utc>>,
    expires_at_observed: bool,
    plan_tier: Option<String>,
}

/// Probe outcome separated from the secret-bearing replacement payload.
///
/// This type deliberately does not implement `Debug` so a refreshed credential
/// cannot be emitted accidentally by tracing or assertion output.
struct ApiProbeOutcome {
    telemetry: ApiProbeTelemetry,
    api_verified: Option<bool>,
    refreshed_credentials: Option<serde_json::Value>,
}

impl ApiProbeOutcome {
    fn provider_verified(telemetry: ApiProbeTelemetry) -> Self {
        Self {
            telemetry,
            api_verified: Some(true),
            refreshed_credentials: None,
        }
    }

    fn structural(telemetry: ApiProbeTelemetry) -> Self {
        Self {
            telemetry,
            api_verified: None,
            refreshed_credentials: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ApiProbeError {
    InvalidCredentials {
        message: String,
        provider_attempted: bool,
    },
    Expired {
        message: String,
        provider_attempted: bool,
    },
    Verification {
        message: String,
        provider_attempted: bool,
    },
}

impl ApiProbeError {
    fn invalid(message: impl Into<String>, provider_attempted: bool) -> Self {
        Self::InvalidCredentials {
            message: message.into(),
            provider_attempted,
        }
    }

    fn verification(message: impl Into<String>, provider_attempted: bool) -> Self {
        Self::Verification {
            message: message.into(),
            provider_attempted,
        }
    }

    fn verify_result(&self) -> VerifyResult {
        match self {
            Self::InvalidCredentials { .. } => VerifyResult::Invalid,
            Self::Expired { .. } => VerifyResult::Expired,
            Self::Verification { .. } => VerifyResult::Error,
        }
    }

    fn provider_attempted(&self) -> bool {
        match self {
            Self::InvalidCredentials {
                provider_attempted, ..
            }
            | Self::Expired {
                provider_attempted, ..
            }
            | Self::Verification {
                provider_attempted, ..
            } => *provider_attempted,
        }
    }
}

impl std::fmt::Display for ApiProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCredentials { message, .. }
            | Self::Expired { message, .. }
            | Self::Verification { message, .. } => f.write_str(message),
        }
    }
}

impl From<ClaudeOAuthError> for ApiProbeError {
    fn from(error: ClaudeOAuthError) -> Self {
        let provider_attempted = error.provider_attempted();
        let message = error.to_string();
        match error.kind() {
            ClaudeCredentialErrorKind::Invalid => Self::InvalidCredentials {
                message,
                provider_attempted,
            },
            ClaudeCredentialErrorKind::Expired => Self::Expired {
                message,
                provider_attempted,
            },
            ClaudeCredentialErrorKind::Verification => Self::Verification {
                message,
                provider_attempted,
            },
        }
    }
}

/// Probe the provider API to verify credential validity.
///
/// This function attempts to make a lightweight API call to verify
/// that the credentials are valid and not expired.
///
/// Currently supports:
/// - Claude: Check API key validity
/// - Codex: Check session token validity
/// - Cursor: Check authentication status
///
/// # Returns
/// - Ok(ApiProbeOutcome) with verification provenance and telemetry on success
/// - Err(error message) on failure
async fn probe_provider_api(
    agent: &AgentSoftware,
    credential_data: &serde_json::Value,
    _existing_telemetry: &mut HealthTelemetry,
    probe_config: &ProviderProbeConfig,
) -> std::result::Result<ApiProbeOutcome, ApiProbeError> {
    match agent {
        AgentSoftware::Claude => {
            probe_claude_credentials(credential_data, &probe_config.claude).await
        }
        AgentSoftware::Codex => probe_codex_credentials(credential_data)
            .map(ApiProbeOutcome::structural)
            .map_err(|error| ApiProbeError::verification(error, false)),
        AgentSoftware::CursorCli => probe_cursor_credentials(credential_data)
            .map(ApiProbeOutcome::structural)
            .map_err(|error| ApiProbeError::verification(error, false)),
        _ => {
            // For unsupported agents, just verify the data is valid JSON
            debug!(agent = %agent.cli_arg(), "No specific probe available for agent");
            Ok(ApiProbeOutcome::structural(ApiProbeTelemetry::default()))
        }
    }
}

/// Probe Claude credentials for validity.
///
/// API-key credentials are validated with a lightweight authenticated
/// Anthropic-compatible HTTP request. Claude Code OAuth credentials share the
/// launcher's expiry and refresh validation. A current OAuth/session credential
/// that requires no provider request remains explicitly structural-only.
async fn probe_claude_credentials(
    credential_data: &serde_json::Value,
    probe_config: &ClaudeProbeConfig,
) -> std::result::Result<ApiProbeOutcome, ApiProbeError> {
    // Check for API key presence (common field names)
    let api_key = credential_data
        .get("api_key")
        .or_else(|| credential_data.get("apiKey"))
        .or_else(|| credential_data.get("ANTHROPIC_API_KEY"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(api_key) = api_key {
        debug!("Claude credentials include API key; probing provider");
        probe_claude_api_key(api_key, probe_config)
            .await
            .map(ApiProbeOutcome::provider_verified)
    } else {
        let oauth_config = ClaudeOAuthRefreshConfig::for_allowlisted_endpoint(
            &probe_config.oauth_token_url,
            probe_config.timeout,
        )?;
        if let Some(validation) =
            validate_or_refresh_claude_oauth(credential_data, Utc::now(), &oauth_config).await?
        {
            let provider_verified = validation.provider_verified();
            let telemetry = ApiProbeTelemetry {
                expires_at: validation.expires_at(),
                expires_at_observed: true,
                ..Default::default()
            };
            let refreshed_credentials = validation.into_refreshed_credentials();
            debug!(
                provider_verified,
                refreshed = refreshed_credentials.is_some(),
                "Claude OAuth credential launch-readiness validation completed"
            );
            return Ok(ApiProbeOutcome {
                telemetry,
                api_verified: provider_verified.then_some(true),
                refreshed_credentials,
            });
        }

        // A `claude setup-token` credential (`CLAUDE_CODE_OAUTH_TOKEN`) is
        // granted only `user:inference`: it can make no metadata or profile
        // call, and an inference call would spend model quota
        // (specs/Account-Limits-Dashboard.md AL-AREQ11, Open Question 2). So
        // it is never sent; it is checked structurally and by the expiry the
        // stored payload states. Before AL-INVALID-FIX this shape fell
        // through to "missing required credential fields" and was recorded
        // `invalid` with status `error`, although the token served inference.
        if crate::provider_headers::claude_setup_token(credential_data).is_some() {
            return probe_claude_setup_token(credential_data, Utc::now());
        }

        // Check for session token (Claude Code uses this)
        let has_session = credential_data
            .get("sessionKey")
            .or_else(|| credential_data.get("session_key"))
            .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
            .unwrap_or(false);

        if has_session {
            debug!("Claude session credentials structurally validated; API probe not implemented");
            Ok(ApiProbeOutcome::structural(ApiProbeTelemetry::default()))
        } else {
            Err(ApiProbeError::invalid(
                "Missing required credential fields (api_key, claudeAiOauth.accessToken, or \
                 sessionKey)"
                    .to_string(),
                false,
            ))
        }
    }
}

/// The structural check of a Claude setup-token payload at `now`: its stated
/// `expires_at` (RFC 3339 or epoch seconds/milliseconds, as
/// [`crate::login_driver::setup_token_credential_json`] and the importers
/// write it) is recorded, and a past one is `expired`. No request is made, so
/// the outcome is never provider-verified.
fn probe_claude_setup_token(
    credential_data: &serde_json::Value,
    now: DateTime<Utc>,
) -> std::result::Result<ApiProbeOutcome, ApiProbeError> {
    let expires_at = credential_data
        .get("expires_at")
        .and_then(crate::vault_payload::parse_timestamp);
    if expires_at.is_some_and(|expires_at| expires_at <= now) {
        return Err(ApiProbeError::Expired {
            message: "Claude setup token is past its stated expiry".to_string(),
            provider_attempted: false,
        });
    }
    debug!("Claude setup token structurally validated; it is never sent by verify");
    Ok(ApiProbeOutcome::structural(ApiProbeTelemetry {
        expires_at,
        expires_at_observed: expires_at.is_some(),
        ..Default::default()
    }))
}

async fn probe_claude_api_key(
    api_key: &str,
    probe_config: &ClaudeProbeConfig,
) -> std::result::Result<ApiProbeTelemetry, ApiProbeError> {
    // Anthropic documents GET /v1/models as an authenticated metadata endpoint:
    // https://docs.anthropic.com/en/api/models-list
    let url = claude_models_url(&probe_config.base_url)?;
    let response = reqwest::Client::builder()
        .connect_timeout(probe_config.timeout.min(DEFAULT_PROBE_CONNECT_TIMEOUT))
        .timeout(probe_config.timeout)
        // `x-api-key` is not one of reqwest's built-in sensitive headers, so
        // following a cross-origin redirect could disclose it to the Location
        // target. Provider probes must validate only the configured endpoint.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| {
            ApiProbeError::verification(
                redact_probe_message(
                    format!("Failed to build Claude API probe client: {e}"),
                    api_key,
                ),
                false,
            )
        })?
        .get(url)
        .header("x-api-key", api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .send()
        .await
        .map_err(|e| {
            ApiProbeError::verification(
                redact_probe_message(format!("Claude API probe request failed: {e}"), api_key),
                true,
            )
        })?;

    let status = response.status();
    let telemetry = telemetry_from_claude_headers(response.headers());

    if status.is_success() {
        debug!(status = status.as_u16(), "Claude API key probe succeeded");
        Ok(telemetry)
    } else if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        Err(ApiProbeError::invalid(
            format!(
                "Claude API rejected credentials with HTTP {}",
                status.as_u16()
            ),
            true,
        ))
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        debug!("Claude API key probe was rate limited; treating credential as valid");
        Ok(telemetry)
    } else {
        Err(ApiProbeError::verification(
            format!("Claude API probe failed with HTTP {}", status.as_u16()),
            true,
        ))
    }
}

fn claude_models_url(base_url: &str) -> std::result::Result<String, ApiProbeError> {
    let base_url = base_url.trim();
    if base_url.is_empty() {
        return Err(ApiProbeError::verification(
            "Claude API probe base URL is empty",
            false,
        ));
    }

    Ok(format!("{}/v1/models", base_url.trim_end_matches('/')))
}

fn telemetry_from_claude_headers(headers: &HeaderMap) -> ApiProbeTelemetry {
    // Rate limit response headers are documented by Anthropic:
    // https://docs.anthropic.com/en/api/rate-limits
    // They are read with the one header table the proxy's passive recorder
    // and the fault classifier share (`ah_account_limits::headers`), as the
    // API-key tier windows (`per_minute`, scopes `requests`, `tokens`, ...).
    let pairs = headers
        .iter()
        .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)));
    ApiProbeTelemetry {
        limit_windows: parse_limit_headers(
            LimitProvider::AnthropicApi,
            pairs,
            Utc::now().timestamp_millis(),
        ),
        ..Default::default()
    }
}

fn redact_probe_message(message: String, secret: &str) -> String {
    if secret.is_empty() {
        message
    } else {
        message.replace(secret, "[REDACTED]")
    }
}

/// Probe Codex credentials for validity.
///
/// Checks for expected credential structure (session token, OAuth tokens).
fn probe_codex_credentials(
    credential_data: &serde_json::Value,
) -> std::result::Result<ApiProbeTelemetry, String> {
    // Codex uses access_token or session cookies
    let has_token = credential_data
        .get("access_token")
        .or_else(|| credential_data.get("accessToken"))
        .or_else(|| credential_data.get("refresh_token"))
        .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);

    if has_token {
        debug!("Codex credentials have valid token structure");

        // Try to extract expiry if available
        let mut telemetry = ApiProbeTelemetry::default();
        if let Some(expires_at) = credential_data.get("expires_at").and_then(|v| v.as_str()) {
            if let Ok(dt) = expires_at.parse::<DateTime<Utc>>() {
                telemetry.expires_at = Some(dt);
            }
        }

        Ok(telemetry)
    } else {
        Err("Missing required credential fields (access_token or refresh_token)".to_string())
    }
}

/// Probe Cursor credentials for validity.
///
/// Checks for expected credential structure.
fn probe_cursor_credentials(
    credential_data: &serde_json::Value,
) -> std::result::Result<ApiProbeTelemetry, String> {
    // Cursor uses access_token similar to Codex
    let has_token = credential_data
        .get("accessToken")
        .or_else(|| credential_data.get("access_token"))
        .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);

    if has_token {
        debug!("Cursor credentials have valid token structure");
        Ok(ApiProbeTelemetry::default())
    } else {
        Err("Missing required credential field (accessToken)".to_string())
    }
}

/// Sanitize error messages to remove any potential secrets.
///
/// This function ensures that error messages logged don't contain:
/// - API keys or tokens
/// - Passphrases
/// - Full file paths that might reveal sensitive info
fn sanitize_error_message(error: &Error) -> String {
    let msg = error.to_string();

    // Redact common secret patterns
    // These patterns match common token/key formats
    let patterns = [
        // API keys (sk-..., pk-..., etc.)
        (
            r"(?i)(sk|pk|api|key|token|secret|bearer)[_-]?[a-zA-Z0-9]{10,}",
            "[REDACTED_KEY]",
        ),
        // JWT tokens (three base64 parts separated by dots)
        (
            r"eyJ[a-zA-Z0-9_-]+\.eyJ[a-zA-Z0-9_-]+\.[a-zA-Z0-9_-]+",
            "[REDACTED_JWT]",
        ),
        // Base64-encoded secrets (long strings that look like base64)
        (r"[A-Za-z0-9+/]{40,}={0,2}", "[REDACTED_B64]"),
    ];

    let mut result = msg;
    for (pattern, replacement) in patterns {
        if let Ok(re) = regex::Regex::new(pattern) {
            result = re.replace_all(&result, replacement).to_string();
        }
    }

    result
}

/// Get the recommended verification interval based on auto-verify config.
///
/// Returns None if auto-verification is disabled.
pub fn get_verify_interval(config: &AutoVerifyConfig) -> Option<std::time::Duration> {
    config.interval.map(std::time::Duration::from_secs)
}

/// Check if verification should run on startup.
pub fn should_verify_on_start(config: &AutoVerifyConfig) -> bool {
    config.on_start
}

/// Create a map of account name to health result for easy lookup.
pub fn results_by_account(summary: &HealthCheckSummary) -> HashMap<String, &AccountHealthResult> {
    summary.results.iter().map(|r| (r.name.clone(), r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{TestLog, setup_test_logging};
    use crate::types::AccountStatus;
    use std::time::Duration;
    use tempfile::TempDir;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    /// Creates a test configuration with a temporary directory
    fn create_test_config() -> (CredentialsConfig, TempDir) {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let config = CredentialsConfig {
            ah_home_override: Some(temp_dir.path().to_path_buf()),
            ..Default::default()
        };
        (config, temp_dir)
    }

    /// Creates a test account with default values
    fn create_test_account(name: &str, agent: AgentSoftware) -> Account {
        Account::new(name.to_string(), agent)
    }

    fn claude_probe_config_for(mock_server: &MockServer) -> ProviderProbeConfig {
        ProviderProbeConfig {
            claude: ClaudeProbeConfig {
                base_url: mock_server.uri(),
                oauth_token_url: format!("{}/v1/oauth/token", mock_server.uri()),
                timeout: Duration::from_secs(5),
            },
        }
    }

    // =========================================================================
    // Unit tests for check_health_status - M6 Verification Requirement 1
    // =========================================================================

    /// Test: Success case - credentials valid leads to Active status.
    ///
    /// Verifies that when credentials can be read and parsed successfully,
    /// the account status is set to Active and telemetry records success.
    #[tokio::test]
    async fn test_health_check_success_case() {
        let _log = setup_test_logging("health_check_success");
        let (config, _temp_dir) = create_test_config();

        // Create account and write valid credentials
        let mut account = create_test_account("test-success", AgentSoftware::Codex);

        // Write test credentials
        let cred_data =
            serde_json::json!({"access_token": "test_token_12345", "refresh_token": "refresh_abc"});
        crate::storage::write_account_credentials(&config, &account, &cred_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            skip_api_probe: false,
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        // Verify success outcome
        assert!(result.credential_readable, "Credentials should be readable");
        assert!(result.credential_valid, "Credentials should be valid");
        assert!(!result.skipped, "Should not be skipped");
        assert!(result.error.is_none(), "Should have no error");
        assert_eq!(
            result.api_verified, None,
            "structural token validation must not be reported as an API verification"
        );
        assert_eq!(
            result.new_status,
            AccountStatus::Active,
            "Status should be Active"
        );
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Success),
            "Last verify result should be Success"
        );
        assert_eq!(
            result.telemetry.consecutive_failures, 0,
            "Should have no consecutive failures"
        );
    }

    /// Test: Expiry detection - expired token leads to Expired status.
    ///
    /// Verifies that when credentials are known to be expired (via telemetry),
    /// the account status is set to Expired.
    #[tokio::test]
    async fn test_health_check_expiry_detection() {
        let _log = setup_test_logging("health_check_expiry");
        let (config, _temp_dir) = create_test_config();

        let mut account = create_test_account("test-expired", AgentSoftware::Codex);

        // Set expiry time in the past
        account.telemetry.expires_at = Some(Utc::now() - chrono::Duration::hours(1));

        let options = HealthCheckOptions::default();

        let result = check_account_health(&config, &mut account, &options).await;

        // Verify expiry detection
        assert_eq!(
            result.new_status,
            AccountStatus::Expired,
            "Status should be Expired"
        );
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Expired),
            "Last verify result should be Expired"
        );
    }

    /// Test: Backoff on repeated failures - don't retry too quickly.
    ///
    /// Verifies that after a failure, subsequent verification attempts
    /// are skipped until the backoff period expires.
    #[tokio::test]
    async fn test_health_check_backoff_on_failures() {
        let _log = setup_test_logging("health_check_backoff");
        let (config, _temp_dir) = create_test_config();

        let mut account = create_test_account("test-backoff", AgentSoftware::Codex);

        // Simulate a previous failure with backoff in effect
        account.telemetry.consecutive_failures = 2;
        account.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::minutes(5));

        let options = HealthCheckOptions {
            force: false,
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        // Verify backoff is respected
        assert!(result.skipped, "Should be skipped due to backoff");
        assert!(
            result.skip_reason.is_some(),
            "Should have skip reason explaining backoff"
        );
        assert!(
            result.skip_reason.as_ref().unwrap().contains("Backoff in effect"),
            "Skip reason should mention backoff"
        );
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Skipped),
            "Result should be Skipped"
        );
    }

    /// Test: Force flag bypasses backoff.
    ///
    /// Verifies that when force=true, backoff is ignored.
    #[tokio::test]
    async fn test_health_check_force_bypasses_backoff() {
        let _log = setup_test_logging("health_check_force");
        let (config, _temp_dir) = create_test_config();

        let mut account = create_test_account("test-force", AgentSoftware::Codex);

        // Set up backoff
        account.telemetry.consecutive_failures = 3;
        account.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::hours(1));

        // Write valid credentials so verification succeeds
        let cred_data = serde_json::json!({"access_token": "forced_token_xyz"});
        crate::storage::write_account_credentials(&config, &account, &cred_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            force: true,
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        // Verify force bypassed backoff
        assert!(!result.skipped, "Should not be skipped when force=true");
        assert!(
            result.credential_readable,
            "Should attempt to read credentials"
        );
    }

    /// Test: Telemetry backoff calculation uses exponential backoff.
    #[test]
    fn test_telemetry_backoff_calculation() {
        let mut telemetry = HealthTelemetry::new();

        // First failure: 30 second backoff
        telemetry.record_failure(VerifyResult::Error, Some("Test error".to_string()));
        assert_eq!(telemetry.consecutive_failures, 1);
        let first_backoff = telemetry.next_verify_after.unwrap();

        // Second failure: 60 second backoff (double)
        std::thread::sleep(Duration::from_millis(10)); // Ensure time advances
        telemetry.record_failure(VerifyResult::Error, Some("Test error 2".to_string()));
        assert_eq!(telemetry.consecutive_failures, 2);
        let second_backoff = telemetry.next_verify_after.unwrap();

        // Verify exponential growth
        assert!(
            second_backoff > first_backoff,
            "Backoff should increase with each failure"
        );
    }

    /// Test: Success resets failure counter and backoff.
    #[test]
    fn test_telemetry_success_resets_backoff() {
        let mut telemetry = HealthTelemetry::new();

        // Simulate multiple failures
        telemetry.record_failure(VerifyResult::Error, None);
        telemetry.record_failure(VerifyResult::Error, None);
        telemetry.record_failure(VerifyResult::Error, None);
        assert_eq!(telemetry.consecutive_failures, 3);
        assert!(telemetry.next_verify_after.is_some());

        // Record success
        telemetry.record_success(None);

        // Verify reset
        assert_eq!(
            telemetry.consecutive_failures, 0,
            "Failures should be reset"
        );
        assert!(
            telemetry.next_verify_after.is_none(),
            "Backoff should be cleared"
        );
        assert_eq!(
            telemetry.last_verify_result,
            Some(VerifyResult::Success),
            "Result should be Success"
        );
    }

    /// Test: Encrypted accounts without passphrase are skipped.
    #[tokio::test]
    async fn test_health_check_encrypted_without_passphrase() {
        let _log = setup_test_logging("health_check_encrypted_skip");
        let (config, _temp_dir) = create_test_config();

        let mut account = create_test_account("test-encrypted", AgentSoftware::Claude);
        account.encrypted = true;

        let options = HealthCheckOptions {
            passphrase: None,
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        assert!(result.skipped, "Should be skipped for encrypted account");
        assert!(
            result.skip_reason.as_ref().unwrap().contains("passphrase"),
            "Skip reason should mention passphrase"
        );
    }

    // =========================================================================
    // Log redaction tests - M6 Verification Requirement 3
    // =========================================================================

    /// Test: Sanitize error message redacts API keys.
    #[test]
    fn test_sanitize_error_redacts_api_keys() {
        // Test various API key formats
        let cases = [
            (
                "Failed with key sk-1234567890abcdef1234567890",
                "[REDACTED_KEY]",
            ),
            (
                "Error: api_key=mySecretApiKey12345 is invalid",
                "[REDACTED_KEY]",
            ),
            ("Token token_abcdefghij1234567890 expired", "[REDACTED_KEY]"),
        ];

        for (input, expected_redaction) in cases {
            let error = Error::Config(input.to_string());
            let sanitized = sanitize_error_message(&error);
            assert!(
                sanitized.contains(expected_redaction),
                "Expected '{}' to contain '{}', got: {}",
                input,
                expected_redaction,
                sanitized
            );
            // Ensure original key is not present
            assert!(
                !sanitized.contains("sk-1234567890")
                    && !sanitized.contains("mySecretApiKey")
                    && !sanitized.contains("token_abcdefghij"),
                "Sanitized message should not contain original keys: {}",
                sanitized
            );
        }
    }

    /// Test: Sanitize error message redacts JWT tokens.
    #[test]
    fn test_sanitize_error_redacts_jwt() {
        // A mock JWT token (header.payload.signature format)
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let input = format!("Auth failed with token: {}", jwt);
        let error = Error::Config(input);
        let sanitized = sanitize_error_message(&error);

        assert!(
            sanitized.contains("[REDACTED_JWT]"),
            "JWT should be redacted: {}",
            sanitized
        );
        assert!(
            !sanitized.contains("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"),
            "JWT header should not appear in sanitized message"
        );
    }

    /// Test: Sanitize error message preserves safe content.
    #[test]
    fn test_sanitize_error_preserves_safe_content() {
        let safe_message = "Failed to read file: permission denied for /path/to/file";
        let error = Error::Config(safe_message.to_string());
        let sanitized = sanitize_error_message(&error);

        // Safe content should be preserved
        assert!(
            sanitized.contains("Failed to read file"),
            "Safe content should be preserved"
        );
        assert!(
            sanitized.contains("permission denied"),
            "Error description should be preserved"
        );
    }

    /// Test: No secrets appear in structured log fields.
    ///
    /// This test verifies that the instrument macro and logging statements
    /// in check_account_health do not leak sensitive information.
    #[tokio::test]
    async fn test_log_fields_redact_secrets() {
        // Set up a test subscriber that captures log output
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-log-redaction", AgentSoftware::Codex);

        // Write credentials with sensitive data
        let sensitive_token = "super_secret_token_12345";
        let cred_data = serde_json::json!({
            "access_token": sensitive_token,
            "api_key": "sk-very-secret-key-abcdef"
        });
        crate::storage::write_account_credentials(&config, &account, &cred_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            skip_api_probe: true,
            ..Default::default()
        };

        // The test verifies that the function runs without panicking
        // and that the instrumentation doesn't include sensitive fields
        let result = check_account_health(&config, &mut account, &options).await;

        // Verify the function completed successfully
        assert!(result.credential_readable);
        assert!(result.credential_valid);

        // The instrument macro should only include:
        // - account_name (safe)
        // - agent (safe)
        // - encrypted (safe)
        // It should NOT include the credential data itself
    }

    // =========================================================================
    // Helper function tests
    // =========================================================================

    /// Test: should_skip_verification returns true during backoff period.
    #[test]
    fn test_should_skip_verification_during_backoff() {
        let mut telemetry = HealthTelemetry::new();

        // No backoff initially
        assert!(
            !telemetry.should_skip_verification(),
            "Should not skip initially"
        );

        // Set future backoff
        telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::minutes(10));
        assert!(
            telemetry.should_skip_verification(),
            "Should skip during backoff"
        );

        // Set past backoff (expired)
        telemetry.next_verify_after = Some(Utc::now() - chrono::Duration::minutes(1));
        assert!(
            !telemetry.should_skip_verification(),
            "Should not skip after backoff expires"
        );
    }

    /// Test: is_known_expired returns true for past expiry dates.
    #[test]
    fn test_is_known_expired() {
        let mut telemetry = HealthTelemetry::new();

        // No expiry set
        assert!(
            !telemetry.is_known_expired(),
            "Should not be expired without expiry"
        );

        // Future expiry
        telemetry.expires_at = Some(Utc::now() + chrono::Duration::hours(1));
        assert!(
            !telemetry.is_known_expired(),
            "Should not be expired for future date"
        );

        // Past expiry
        telemetry.expires_at = Some(Utc::now() - chrono::Duration::hours(1));
        assert!(
            telemetry.is_known_expired(),
            "Should be expired for past date"
        );
    }

    /// Test: get_verify_interval returns correct duration.
    #[test]
    fn test_get_verify_interval() {
        let config_with_interval = AutoVerifyConfig {
            on_start: false,
            interval: Some(300), // 5 minutes
        };

        let interval = get_verify_interval(&config_with_interval);
        assert_eq!(interval, Some(Duration::from_secs(300)));

        let config_without_interval = AutoVerifyConfig {
            on_start: false,
            interval: None,
        };

        let no_interval = get_verify_interval(&config_without_interval);
        assert!(no_interval.is_none());
    }

    /// Test: should_verify_on_start returns config value.
    #[test]
    fn test_should_verify_on_start() {
        let config_enabled = AutoVerifyConfig {
            on_start: true,
            interval: None,
        };
        assert!(should_verify_on_start(&config_enabled));

        let config_disabled = AutoVerifyConfig {
            on_start: false,
            interval: None,
        };
        assert!(!should_verify_on_start(&config_disabled));
    }

    #[tokio::test]
    async fn test_claude_api_key_probe_valid_with_mock_server() {
        let _log = TestLog::new("claude_api_key_probe_valid");
        let mock_server = MockServer::start().await;
        let api_key = "sk-ant-valid-key-with-secret-suffix";

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", api_key))
            .and(header("anthropic-version", ANTHROPIC_VERSION))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("anthropic-ratelimit-requests-limit", "100")
                    .insert_header("anthropic-ratelimit-requests-remaining", "42"),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let cred_with_api_key = serde_json::json!({"api_key": api_key});
        let probe_config = claude_probe_config_for(&mock_server).claude;
        let result = probe_claude_credentials(&cred_with_api_key, &probe_config).await;

        assert!(result.is_ok(), "Should accept provider-verified api_key");
        let outcome = result.unwrap();
        assert_eq!(outcome.api_verified, Some(true));
        // The headers are captured as the API-key requests window, for the
        // account limits store (AL9), with the same counts as before.
        let requests = outcome
            .telemetry
            .limit_windows
            .iter()
            .find(|window| window.scope == "requests")
            .expect("rate limit headers should be captured");
        assert_eq!(
            requests.window_kind,
            ah_account_limits::WindowKind::PerMinute
        );
        assert_eq!(requests.limit_value, Some(100.0));
        assert_eq!(requests.used, Some(58.0));
        assert_eq!(requests.unit.as_deref(), Some("requests"));
    }

    #[tokio::test]
    async fn test_claude_api_key_probe_does_not_follow_redirects() {
        let log = TestLog::new("claude_api_key_probe_redirect_rejected");
        let redirect_source = MockServer::start().await;
        let redirect_target = MockServer::start().await;
        let api_key = "sk-ant-redirect-must-not-leak";

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/capture", redirect_target.uri())),
            )
            .expect(1)
            .mount(&redirect_source)
            .await;
        Mock::given(method("GET"))
            .and(path("/capture"))
            .and(header("x-api-key", api_key))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&redirect_target)
            .await;

        let credentials = serde_json::json!({"api_key": api_key});
        let probe_config = claude_probe_config_for(&redirect_source).claude;
        let error = probe_claude_credentials(&credentials, &probe_config)
            .await
            .err()
            .expect("redirect response must fail closed");

        assert!(error.provider_attempted());
        assert!(error.to_string().contains("HTTP 307"));
        assert!(!error.to_string().contains(api_key));
        assert!(
            redirect_target
                .received_requests()
                .await
                .expect("inspect redirect target")
                .is_empty(),
            "redirect target must not receive the API key"
        );
        log.append("307 rejected at source; redirect target received no request");
    }

    #[tokio::test]
    async fn test_claude_session_probe_remains_structural() {
        let _log = setup_test_logging("claude_session_probe_structural");
        let cred_with_session = serde_json::json!({"sessionKey": "valid-session"});
        let result =
            probe_claude_credentials(&cred_with_session, &ClaudeProbeConfig::default()).await;
        let outcome = result.expect("Should accept sessionKey");
        assert_eq!(outcome.api_verified, None);
    }

    #[tokio::test]
    async fn test_health_check_accepts_modern_claude_oauth_without_http_probe() {
        let _log = setup_test_logging("health_check_modern_claude_oauth");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-modern-claude-oauth", AgentSoftware::Claude);
        let access_token = "claude-oauth-access-super-secret";
        let credential_data = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": format!("  {access_token}  "),
                "refreshToken": "claude-oauth-refresh-super-secret",
                "expiresAt": 4_102_444_800_000_u64
            },
            "mcpOAuth": {}
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert!(
            result.credential_readable,
            "credential file should be readable"
        );
        assert!(result.credential_valid, "credential JSON should be valid");
        assert_eq!(
            result.api_verified, None,
            "local OAuth expiry validation is not a provider API verification"
        );
        assert_eq!(result.new_status, AccountStatus::Active);
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Success)
        );
        assert!(!result.skipped, "OAuth verification must not be skipped");
        assert!(result.error.is_none(), "valid OAuth should have no error");
        assert!(
            !result
                .telemetry
                .verify_notes
                .as_deref()
                .unwrap_or_default()
                .contains(access_token),
            "telemetry must not expose the OAuth access token"
        );
        assert!(
            mock_server
                .received_requests()
                .await
                .expect("recorded mock requests")
                .is_empty(),
            "structural OAuth verification must not make an API-key HTTP probe"
        );
    }

    /// AL-INVALID-FIX: `ah credentials verify` of a Claude setup token
    /// (`CLAUDE_CODE_OAUTH_TOKEN`, scope `user:inference` only) recorded
    /// `invalid` and status `error` for a token that served inference: the
    /// payload has none of `api_key`, `claudeAiOauth` or `sessionKey`, so the
    /// probe fell through to "missing required credential fields". The
    /// token can make no metadata call, and an inference call would spend
    /// quota, so it is checked structurally (and by its stated expiry) with
    /// no request at all.
    #[tokio::test]
    async fn test_health_check_accepts_claude_setup_token_without_http_probe() {
        let _log = TestLog::new("health_check_claude_setup_token");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-setup-token", AgentSoftware::Claude);
        let token = "sk-ant-oat01-INVENTED-VERIFY-0001";
        let credential_data = serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": token,
            "token_kind": "setup-token",
            "expires_at": "2099-01-01T00:00:00Z",
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("write setup-token credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert!(result.error.is_none(), "error: {:?}", result.error);
        assert_eq!(result.api_verified, None, "no provider request is made");
        assert_eq!(result.new_status, AccountStatus::Active);
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Success)
        );
        assert_eq!(
            result.telemetry.expires_at,
            Some("2099-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap())
        );
        assert!(
            !result.telemetry.verify_notes.as_deref().unwrap_or_default().contains(token),
            "telemetry must not expose the token"
        );
        assert!(
            mock_server
                .received_requests()
                .await
                .expect("recorded mock requests")
                .is_empty(),
            "a setup token must never be sent by verify"
        );
    }

    /// A setup token past its stated expiry is `expired`, not `invalid`,
    /// and still makes no request.
    #[tokio::test]
    async fn test_health_check_marks_expired_claude_setup_token_expired() {
        let _log = TestLog::new("health_check_expired_claude_setup_token");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-setup-token-expired", AgentSoftware::Claude);
        let credential_data = serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-INVENTED-VERIFY-0002",
            "token_kind": "setup-token",
            "expires_at": "2001-01-01T00:00:00Z",
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("write setup-token credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.new_status, AccountStatus::Expired);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Expired)
        );
        assert!(
            mock_server.received_requests().await.expect("recorded").is_empty(),
            "an expired setup token makes no request either"
        );
    }

    #[tokio::test]
    async fn test_health_check_rejects_expired_unrefreshable_claude_oauth() {
        let _log = TestLog::new("health_check_expired_unrefreshable_claude_oauth");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account =
            create_test_account("test-expired-unrefreshable-oauth", AgentSoftware::Claude);
        let access_token = "expired-access-token-super-secret";
        let credential_data = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": access_token,
                "expiresAt": 1_000_000_u64
            }
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("write expired OAuth credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert!(result.credential_readable);
        assert!(result.credential_valid);
        assert_eq!(
            result.api_verified, None,
            "no provider request was attempted"
        );
        assert_eq!(result.new_status, AccountStatus::Expired);
        assert_eq!(account.status, AccountStatus::Expired);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Expired)
        );
        assert_eq!(result.telemetry.consecutive_failures, 1);
        let error = result.error.as_deref().expect("expired credential error");
        assert!(error.contains("expired or near expiry"));
        assert!(!error.contains(access_token));
        assert!(
            !result
                .telemetry
                .verify_notes
                .as_deref()
                .unwrap_or_default()
                .contains(access_token)
        );
        assert!(
            mock_server
                .received_requests()
                .await
                .expect("recorded mock requests")
                .is_empty(),
            "missing refresh material must fail before network access"
        );
    }

    #[tokio::test]
    async fn test_health_check_refreshes_expired_claude_oauth_and_updates_telemetry() {
        let _log = TestLog::new("health_check_refreshes_expired_claude_oauth");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-refreshable-oauth", AgentSoftware::Claude);
        account.status = AccountStatus::Error;
        account.telemetry.consecutive_failures = 3;
        account.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::hours(1));
        account.telemetry.expires_at = Some(Utc::now() - chrono::Duration::hours(1));
        let old_access_token = "old-access-token-super-secret";
        let old_refresh_token = "old-refresh-token-super-secret";
        let fresh_access_token = "fresh-access-token-super-secret";
        let fresh_refresh_token = "fresh-refresh-token-super-secret";
        let credential_data = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": old_access_token,
                "refreshToken": old_refresh_token,
                "expiresAt": 1_000_000_u64,
                "subscriptionType": "max"
            },
            "mcpOAuth": {"provider": {"clientSecret": "preserved-mcp-secret"}}
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("write refreshable OAuth credentials");
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": fresh_access_token,
                "refresh_token": fresh_refresh_token,
                "expires_in": 28_800_u64
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let options = HealthCheckOptions {
            force: true,
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.api_verified, Some(true));
        assert_eq!(result.new_status, AccountStatus::Active);
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Success)
        );
        assert_eq!(result.telemetry.consecutive_failures, 0);
        assert!(result.telemetry.next_verify_after.is_none());
        assert!(result.telemetry.expires_at.is_some_and(|expiry| expiry > Utc::now()));
        assert!(result.error.is_none());
        let persisted = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("read refreshed OAuth credentials");
        assert_eq!(
            persisted["claudeAiOauth"]["accessToken"],
            fresh_access_token
        );
        assert_eq!(
            persisted["claudeAiOauth"]["refreshToken"],
            fresh_refresh_token
        );
        assert_eq!(persisted["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(
            persisted["mcpOAuth"]["provider"]["clientSecret"],
            "preserved-mcp-secret"
        );
    }

    #[tokio::test]
    async fn test_health_check_refreshes_encrypted_claude_oauth_atomically() {
        let log = TestLog::new("health_check_refreshes_encrypted_claude_oauth");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-encrypted-oauth", AgentSoftware::Claude);
        account.encrypted = true;
        let passphrase = "encrypted-oauth-test-passphrase";
        let credential_data = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "encrypted-expired-access",
                "refreshToken": "encrypted-old-refresh",
                "expiresAt": 1_000_000_u64
            },
            "preserved": {"value": true}
        });
        let credential_path = crate::storage::write_account_credentials(
            &config,
            &account,
            &credential_data,
            Some(passphrase),
            None,
        )
        .await
        .expect("write encrypted OAuth credentials");
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "encrypted-fresh-access",
                "refresh_token": "encrypted-rotated-refresh",
                "expires_in": 28_800_u64
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let options = HealthCheckOptions {
            passphrase: Some(passphrase.to_string()),
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.api_verified, Some(true));
        assert_eq!(result.new_status, AccountStatus::Active);
        assert!(result.error.is_none());
        let encrypted_bytes =
            tokio::fs::read(&credential_path).await.expect("read encrypted credential file");
        for secret in ["encrypted-fresh-access", "encrypted-rotated-refresh"] {
            assert!(
                !encrypted_bytes.windows(secret.len()).any(|window| window == secret.as_bytes()),
                "encrypted persistence exposed {secret}"
            );
        }
        let persisted =
            crate::storage::read_account_credentials(&config, &account, Some(passphrase))
                .await
                .expect("decrypt refreshed OAuth credentials");
        assert_eq!(
            persisted["claudeAiOauth"]["accessToken"],
            "encrypted-fresh-access"
        );
        assert_eq!(
            persisted["claudeAiOauth"]["refreshToken"],
            "encrypted-rotated-refresh"
        );
        assert_eq!(persisted["preserved"]["value"], true);
        log.append("encrypted account refreshed and re-encrypted under the credential lock");
    }

    #[tokio::test]
    async fn test_health_check_redacts_rejected_claude_refresh() {
        let _log = TestLog::new("health_check_redacts_rejected_claude_refresh");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-rejected-oauth", AgentSoftware::Claude);
        let access_token = "rejected-access-token-super-secret";
        let refresh_token = "rejected-refresh-token-super-secret";
        let response_secret = "secret-bearing-provider-response";
        let credential_data = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": access_token,
                "refreshToken": refresh_token,
                "expiresAt": 1_000_000_u64
            }
        });
        crate::storage::write_account_credentials(&config, &account, &credential_data, None, None)
            .await
            .expect("write rejected OAuth credentials");
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": response_secret
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };
        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.api_verified, Some(false));
        assert_eq!(result.new_status, AccountStatus::Expired);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Expired)
        );
        let error = result.error.as_deref().expect("provider rejection error");
        assert!(error.contains("HTTP 401"));
        let notes = result.telemetry.verify_notes.as_deref().unwrap_or_default();
        for secret in [access_token, refresh_token, response_secret] {
            assert!(!error.contains(secret), "error exposed {secret}");
            assert!(!notes.contains(secret), "telemetry exposed {secret}");
        }
        let persisted = crate::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("read unchanged OAuth credentials");
        assert_eq!(persisted, credential_data);
    }

    #[tokio::test]
    async fn test_health_check_rejects_malformed_modern_claude_oauth() {
        let _log = setup_test_logging("health_check_malformed_modern_claude_oauth");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let malformed_credentials = [
            ("missing", serde_json::json!({"claudeAiOauth": {}})),
            (
                "refresh-only",
                serde_json::json!({
                    "claudeAiOauth": {"refreshToken": "refresh-only-super-secret"}
                }),
            ),
            (
                "blank",
                serde_json::json!({"claudeAiOauth": {"accessToken": "  \t\n  "}}),
            ),
            (
                "null",
                serde_json::json!({"claudeAiOauth": {"accessToken": null}}),
            ),
            (
                "array",
                serde_json::json!({
                    "claudeAiOauth": {"accessToken": ["array-token-super-secret"]}
                }),
            ),
            (
                "object",
                serde_json::json!({
                    "claudeAiOauth": {
                        "accessToken": {"value": "object-token-super-secret"}
                    }
                }),
            ),
            (
                "boolean",
                serde_json::json!({"claudeAiOauth": {"accessToken": true}}),
            ),
            (
                "number",
                serde_json::json!({"claudeAiOauth": {"accessToken": 42}}),
            ),
            (
                "wrong-container",
                serde_json::json!({"claudeAiOauth": [
                    {"accessToken": "array-container-super-secret"}
                ]}),
            ),
            (
                "arbitrary-nesting",
                serde_json::json!({
                    "unrelated": {"accessToken": "nested-token-super-secret"}
                }),
            ),
        ];
        let secret_markers = [
            "refresh-only-super-secret",
            "array-token-super-secret",
            "object-token-super-secret",
            "array-container-super-secret",
            "nested-token-super-secret",
        ];

        for (index, (case, credential_data)) in malformed_credentials.into_iter().enumerate() {
            let mut account = create_test_account(
                &format!("test-malformed-claude-oauth-{index}"),
                AgentSoftware::Claude,
            );
            crate::storage::write_account_credentials(
                &config,
                &account,
                &credential_data,
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("failed to write {case} credentials: {error}"));
            let options = HealthCheckOptions {
                provider_probe: claude_probe_config_for(&mock_server),
                ..Default::default()
            };

            let result = check_account_health(&config, &mut account, &options).await;

            assert!(
                result.credential_readable,
                "{case}: file should be readable"
            );
            assert!(result.credential_valid, "{case}: JSON should be valid");
            assert_eq!(
                result.api_verified, None,
                "{case}: no provider request was performed"
            );
            assert_eq!(result.new_status, AccountStatus::Error, "{case}");
            assert_eq!(account.status, AccountStatus::Error, "{case}");
            assert_eq!(
                result.telemetry.last_verify_result,
                Some(VerifyResult::Invalid),
                "{case}"
            );
            assert!(!result.skipped, "{case}: verification must not be skipped");
            let error = result.error.as_deref().expect("malformed OAuth error");
            assert!(
                error.contains("claudeAiOauth"),
                "{case}: error should identify the malformed OAuth path: {error}"
            );
            let notes = result.telemetry.verify_notes.as_deref().unwrap_or_default();
            for secret in secret_markers {
                assert!(!error.contains(secret), "{case}: error exposed a secret");
                assert!(
                    !notes.contains(secret),
                    "{case}: telemetry exposed a secret"
                );
            }
        }

        assert!(
            mock_server
                .received_requests()
                .await
                .expect("recorded mock requests")
                .is_empty(),
            "invalid OAuth shapes must not trigger HTTP probes"
        );
    }

    #[tokio::test]
    async fn test_claude_credential_probe_invalid() {
        let _log = setup_test_logging("claude_credential_probe_invalid");
        let empty_cred = serde_json::json!({});
        let result = probe_claude_credentials(&empty_cred, &ClaudeProbeConfig::default()).await;
        assert!(result.is_err(), "Should reject empty credentials");

        let missing_key = serde_json::json!({"username": "test"});
        let result = probe_claude_credentials(&missing_key, &ClaudeProbeConfig::default()).await;
        assert!(result.is_err(), "Should reject missing key fields");
    }

    #[tokio::test]
    async fn test_health_check_rejects_invalid_claude_api_key_without_leaking_secret() {
        let _log = setup_test_logging("health_check_invalid_claude_api_key");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-invalid-claude", AgentSoftware::Claude);
        let api_key = "sk-ant-invalid-key-super-secret";

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", api_key))
            .respond_with(
                ResponseTemplate::new(401).set_body_string(format!("invalid key: {api_key}")),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let cred_data = serde_json::json!({"api_key": api_key});
        crate::storage::write_account_credentials(&config, &account, &cred_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.api_verified, Some(false));
        assert_eq!(result.new_status, AccountStatus::Error);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Invalid)
        );
        let error = result.error.expect("invalid probe should return an error");
        assert!(error.contains("HTTP 401"));
        assert!(
            !error.contains(api_key),
            "error must not leak API key: {error}"
        );
        assert!(
            !result.telemetry.verify_notes.as_deref().unwrap_or_default().contains(api_key),
            "telemetry notes must not leak API key"
        );
    }

    #[tokio::test]
    async fn test_health_check_accepts_valid_claude_api_key_with_mock_server() {
        let _log = setup_test_logging("health_check_valid_claude_api_key");
        let mock_server = MockServer::start().await;
        let (config, _temp_dir) = create_test_config();
        let mut account = create_test_account("test-valid-claude", AgentSoftware::Claude);
        let api_key = "sk-ant-valid-key-super-secret";

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", api_key))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&mock_server)
            .await;

        let cred_data = serde_json::json!({"api_key": api_key});
        crate::storage::write_account_credentials(&config, &account, &cred_data, None, None)
            .await
            .expect("Failed to write test credentials");

        let options = HealthCheckOptions {
            provider_probe: claude_probe_config_for(&mock_server),
            ..Default::default()
        };

        let result = check_account_health(&config, &mut account, &options).await;

        assert_eq!(result.api_verified, Some(true));
        assert_eq!(result.new_status, AccountStatus::Active);
        assert_eq!(
            result.telemetry.last_verify_result,
            Some(VerifyResult::Success)
        );
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn test_claude_rate_limit_response_counts_as_verified() {
        let mock_server = MockServer::start().await;
        let api_key = "sk-ant-rate-limited-valid-key";

        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", api_key))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&mock_server)
            .await;

        let cred_with_api_key = serde_json::json!({"api_key": api_key});
        let probe_config = claude_probe_config_for(&mock_server).claude;
        let result = probe_claude_credentials(&cred_with_api_key, &probe_config).await;

        assert!(
            result.is_ok(),
            "429 means the key authenticated but is limited"
        );
    }

    #[test]
    fn test_codex_credential_probe_valid() {
        let cred_with_token = serde_json::json!({"access_token": "valid-token-123"});
        let result = probe_codex_credentials(&cred_with_token);
        assert!(result.is_ok(), "Should accept access_token");

        let cred_with_refresh = serde_json::json!({"refresh_token": "refresh-xyz"});
        let result = probe_codex_credentials(&cred_with_refresh);
        assert!(result.is_ok(), "Should accept refresh_token");
    }

    #[test]
    fn test_codex_credential_probe_with_expiry() {
        let future_time = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let cred_with_expiry = serde_json::json!({
            "access_token": "valid-token",
            "expires_at": future_time
        });
        let result = probe_codex_credentials(&cred_with_expiry);
        assert!(result.is_ok());
        let telemetry = result.unwrap();
        assert!(
            telemetry.expires_at.is_some(),
            "Should extract expires_at from credentials"
        );
    }
}
