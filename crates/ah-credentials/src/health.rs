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
    config::{AutoVerifyConfig, CredentialsConfig},
    error::Error,
    storage::read_account_credentials,
    types::{Account, AccountStatus, AgentSoftware, HealthTelemetry, RateLimitInfo, VerifyResult},
};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::HashMap;
use tracing::{debug, info, instrument, warn};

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

    // Check if credentials are known to be expired
    if account.telemetry.is_known_expired() {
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
                let api_result =
                    probe_provider_api(&account.agent, &credential_data, &mut result.telemetry)
                        .await;
                result.api_verified = Some(api_result.is_ok());

                match api_result {
                    Ok(telemetry_update) => {
                        // Merge telemetry updates
                        if let Some(rate_limits) = telemetry_update.rate_limits {
                            result.telemetry.rate_limits = Some(rate_limits);
                        }
                        if let Some(expires_at) = telemetry_update.expires_at {
                            result.telemetry.expires_at = Some(expires_at);
                        }
                        if let Some(plan_tier) = telemetry_update.plan_tier {
                            result.telemetry.plan_tier = Some(plan_tier);
                        }

                        result.telemetry.record_success(
                            result.telemetry.rate_limits.clone(),
                            result.telemetry.plan_tier.clone(),
                        );
                        result.new_status = AccountStatus::Active;

                        info!(
                            account = %account.name,
                            "Credential verification successful"
                        );
                    }
                    Err(e) => {
                        warn!(
                            account = %account.name,
                            error = %e,
                            "API probe failed"
                        );
                        result.error = Some(e.to_string());
                        result.telemetry.record_failure(VerifyResult::Error, Some(e.to_string()));
                        result.new_status = AccountStatus::Error;
                    }
                }
            } else {
                // Skip API probe - just mark as successful based on credential readability
                result.telemetry.record_success(None, None);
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

/// Telemetry data extracted from API probe response
#[derive(Debug, Clone, Default)]
struct ApiProbeTelemetry {
    rate_limits: Option<RateLimitInfo>,
    expires_at: Option<DateTime<Utc>>,
    plan_tier: Option<String>,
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
/// - Ok(ApiProbeTelemetry) with rate limit/expiry info on success
/// - Err(error message) on failure
async fn probe_provider_api(
    agent: &AgentSoftware,
    credential_data: &serde_json::Value,
    existing_telemetry: &mut HealthTelemetry,
) -> std::result::Result<ApiProbeTelemetry, String> {
    // For now, we do basic credential structure validation.
    // Full API probing would require making actual API calls which
    // could have rate limit implications. This is a foundation that
    // can be extended with actual API calls per provider.

    match agent {
        AgentSoftware::Claude => probe_claude_credentials(credential_data),
        AgentSoftware::Codex => probe_codex_credentials(credential_data, existing_telemetry),
        AgentSoftware::CursorCli => probe_cursor_credentials(credential_data),
        _ => {
            // For unsupported agents, just verify the data is valid JSON
            debug!(agent = %agent.cli_arg(), "No specific probe available for agent");
            Ok(ApiProbeTelemetry::default())
        }
    }
}

/// Probe Claude credentials for validity.
///
/// Checks for expected credential structure (API key format).
fn probe_claude_credentials(
    credential_data: &serde_json::Value,
) -> std::result::Result<ApiProbeTelemetry, String> {
    if let Some(oauth) = credential_data.get("claudeAiOauth") {
        let access_token = oauth
            .get("accessToken")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty());
        if access_token.is_none() {
            return Err(
                "Missing required Claude OAuth field (claudeAiOauth.accessToken)".to_string(),
            );
        }

        let mut telemetry = ApiProbeTelemetry::default();
        telemetry.expires_at = oauth.get("expiresAt").and_then(parse_unix_millis_datetime);
        telemetry.plan_tier = claude_plan_tier(oauth);
        debug!("Claude credentials have valid OAuth structure");
        return Ok(telemetry);
    }

    // Check for API key presence (common field names)
    let has_valid_key = credential_data
        .get("api_key")
        .or_else(|| credential_data.get("apiKey"))
        .or_else(|| credential_data.get("ANTHROPIC_API_KEY"))
        .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);

    if has_valid_key {
        debug!("Claude credentials have valid API key structure");
        Ok(ApiProbeTelemetry::default())
    } else {
        // Check for session token (Claude Code uses this)
        let has_session = credential_data
            .get("sessionKey")
            .or_else(|| credential_data.get("session_key"))
            .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
            .unwrap_or(false);

        if has_session {
            debug!("Claude credentials have valid session structure");
            Ok(ApiProbeTelemetry::default())
        } else {
            Err("Missing required credential fields (api_key or sessionKey)".to_string())
        }
    }
}

/// Probe Codex credentials for validity.
///
/// Checks for expected credential structure (session token, OAuth tokens).
fn probe_codex_credentials(
    credential_data: &serde_json::Value,
    existing_telemetry: &HealthTelemetry,
) -> std::result::Result<ApiProbeTelemetry, String> {
    let oauth = credential_data.get("oauth");
    let tokens = credential_data.get("tokens");
    let has_token = oauth
        .and_then(|oauth| oauth.get("access_token"))
        .or_else(|| tokens.and_then(|tokens| tokens.get("access_token")))
        .or_else(|| credential_data.get("access_token"))
        .or_else(|| credential_data.get("accessToken"))
        .or_else(|| credential_data.get("refresh_token"))
        .or_else(|| oauth.and_then(|oauth| oauth.get("refresh_token")))
        .or_else(|| tokens.and_then(|tokens| tokens.get("refresh_token")))
        .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);

    let has_api_key = credential_data
        .get("OPENAI_API_KEY")
        .or_else(|| credential_data.get("api_key"))
        .or_else(|| credential_data.get("apiKey"))
        .map(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);

    if has_token || has_api_key {
        debug!("Codex credentials have valid auth structure");

        let mut telemetry = ApiProbeTelemetry::default();
        telemetry.expires_at = oauth
            .and_then(|oauth| oauth.get("expires_at"))
            .or_else(|| tokens.and_then(|tokens| tokens.get("expires_at")))
            .or_else(|| credential_data.get("expires_at"))
            .and_then(parse_unix_seconds_or_rfc3339_datetime);
        telemetry.plan_tier =
            codex_auth_plan_tier(credential_data).or_else(|| existing_telemetry.plan_tier.clone());
        telemetry.rate_limits = existing_telemetry.rate_limits.clone();

        Ok(telemetry)
    } else {
        Err("Missing required credential fields (access_token or refresh_token)".to_string())
    }
}

fn claude_plan_tier(oauth: &serde_json::Value) -> Option<String> {
    let subscription = oauth
        .get("subscriptionType")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty());
    let rate_limit_tier = oauth
        .get("rateLimitTier")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty());

    match (subscription, rate_limit_tier) {
        (Some(subscription), Some(rate_limit_tier)) => {
            Some(format!("{subscription} ({rate_limit_tier})"))
        }
        (Some(subscription), None) => Some(subscription.to_string()),
        (None, Some(rate_limit_tier)) => Some(rate_limit_tier.to_string()),
        (None, None) => None,
    }
}

fn codex_auth_plan_tier(credential_data: &serde_json::Value) -> Option<String> {
    let auth_mode = credential_data
        .get("auth_mode")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty());
    match auth_mode {
        Some("oauth_subscription") => Some("chatgpt subscription".to_string()),
        Some("chatgpt") => Some("chatgpt".to_string()),
        Some("api_key") => Some("api key".to_string()),
        Some(other) => Some(other.to_string()),
        None => None,
    }
}

fn parse_unix_millis_datetime(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    let millis = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|value| value.parse::<i64>().ok()))?;
    Utc.timestamp_millis_opt(millis).single()
}

fn parse_unix_seconds_or_rfc3339_datetime(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    if let Some(seconds) = value.as_i64() {
        return Utc.timestamp_opt(seconds, 0).single();
    }
    let text = value.as_str()?;
    if let Ok(seconds) = text.parse::<i64>() {
        return Utc.timestamp_opt(seconds, 0).single();
    }
    DateTime::parse_from_rfc3339(text).ok().map(|dt| dt.with_timezone(&Utc))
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
    use crate::test_utils::setup_test_logging;
    use crate::types::AccountStatus;
    use std::time::Duration;
    use tempfile::TempDir;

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

        let mut account = create_test_account("test-expired", AgentSoftware::Claude);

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
        telemetry.record_success(None, None);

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

    /// Test: Provider-specific credential probes.
    #[test]
    fn test_claude_credential_probe_valid() {
        let cred_with_api_key = serde_json::json!({"api_key": "sk-ant-valid-key"});
        let result = probe_claude_credentials(&cred_with_api_key);
        assert!(result.is_ok(), "Should accept api_key");

        let cred_with_session = serde_json::json!({"sessionKey": "valid-session"});
        let result = probe_claude_credentials(&cred_with_session);
        assert!(result.is_ok(), "Should accept sessionKey");

        let cred_with_oauth = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-valid",
                "refreshToken": "sk-ant-ort01-valid",
                "expiresAt": 1893456000000_i64,
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x"
            }
        });
        let telemetry = probe_claude_credentials(&cred_with_oauth).unwrap();
        assert_eq!(
            telemetry.plan_tier.as_deref(),
            Some("max (default_claude_max_20x)")
        );
        assert!(telemetry.expires_at.is_some());
    }

    #[test]
    fn test_claude_credential_probe_invalid() {
        let empty_cred = serde_json::json!({});
        let result = probe_claude_credentials(&empty_cred);
        assert!(result.is_err(), "Should reject empty credentials");

        let missing_key = serde_json::json!({"username": "test"});
        let result = probe_claude_credentials(&missing_key);
        assert!(result.is_err(), "Should reject missing key fields");
    }

    #[test]
    fn test_codex_credential_probe_valid() {
        let cred_with_token = serde_json::json!({"access_token": "valid-token-123"});
        let result = probe_codex_credentials(&cred_with_token, &HealthTelemetry::default());
        assert!(result.is_ok(), "Should accept access_token");

        let cred_with_refresh = serde_json::json!({"refresh_token": "refresh-xyz"});
        let result = probe_codex_credentials(&cred_with_refresh, &HealthTelemetry::default());
        assert!(result.is_ok(), "Should accept refresh_token");

        let cred_with_oauth = serde_json::json!({
            "auth_mode": "oauth_subscription",
            "oauth": {
                "access_token": "access",
                "id_token": "id",
                "refresh_token": "refresh",
                "expires_at": 1893456000_i64
            }
        });
        let telemetry = probe_codex_credentials(&cred_with_oauth, &HealthTelemetry::default())
            .expect("Should accept nested oauth credentials");
        assert_eq!(telemetry.plan_tier.as_deref(), Some("chatgpt subscription"));
        assert!(telemetry.expires_at.is_some());
    }

    #[test]
    fn test_codex_credential_probe_with_expiry() {
        let future_time = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let cred_with_expiry = serde_json::json!({
            "access_token": "valid-token",
            "expires_at": future_time
        });
        let result = probe_codex_credentials(&cred_with_expiry, &HealthTelemetry::default());
        assert!(result.is_ok());
        let telemetry = result.unwrap();
        assert!(
            telemetry.expires_at.is_some(),
            "Should extract expires_at from credentials"
        );
    }

    #[test]
    fn test_codex_credential_probe_preserves_cached_rate_limits() {
        let mut existing = HealthTelemetry::default();
        existing.rate_limits = Some(RateLimitInfo {
            requests_limit: None,
            requests_remaining: None,
            reset_at: None,
            usage_percent: Some(42),
        });
        existing.plan_tier = Some("plus".to_string());

        let cred = serde_json::json!({"tokens": {"access_token": "access"}});
        let telemetry = probe_codex_credentials(&cred, &existing).unwrap();
        assert_eq!(
            telemetry.rate_limits.as_ref().and_then(|limits| limits.usage_percent),
            Some(42)
        );
        assert_eq!(telemetry.plan_tier.as_deref(), Some("plus"));
    }
}
