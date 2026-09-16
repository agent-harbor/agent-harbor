// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential account health status for the `ah health` command.
//!
//! This module implements M5 health augmentation, reporting:
//! - Credential account counts per agent
//! - Per-account status (active, expired, etc.)
//! - Usage/limits if available
//! - Recommendations (e.g., "2 accounts expired, run `ah credentials reauth`")

use ah_credentials::{
    AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig, RateLimitInfo,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::debug;

/// Health status for a single credential account
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountHealthStatus {
    /// Account name
    pub name: String,
    /// Agent software type
    pub agent: String,
    /// Account status (active, expired, etc.)
    pub status: String,
    /// Whether the account is encrypted
    pub encrypted: bool,
    /// Last used timestamp (ISO 8601)
    pub last_used: String,
    /// Account aliases
    pub aliases: Vec<String>,
    /// Whether this is the default account for its agent type
    pub is_default: bool,
    /// Provider-reported or observed plan/tier, when available
    pub plan_tier: Option<String>,
    /// Credential expiry timestamp, when available
    pub expires_at: Option<String>,
    /// Cached rate-limit telemetry, when available
    pub rate_limits: Option<RateLimitInfo>,
}

/// Summary of credential accounts for a specific agent type
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCredentialSummary {
    /// Agent type (e.g., "claude", "codex")
    pub agent: String,
    /// Total account count
    pub total: usize,
    /// Active account count
    pub active: usize,
    /// Expired account count
    pub expired: usize,
    /// Inactive account count
    pub inactive: usize,
    /// Error account count
    pub error: usize,
    /// Default account for this agent (if configured)
    pub default_account: Option<String>,
}

/// Comprehensive credential health report
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialHealthReport {
    /// Whether credentials storage is accessible
    pub storage_accessible: bool,
    /// Storage directory path
    pub storage_path: Option<String>,
    /// Per-agent summaries
    pub agent_summaries: Vec<AgentCredentialSummary>,
    /// All account statuses
    pub accounts: Vec<AccountHealthStatus>,
    /// Health recommendations
    pub recommendations: Vec<String>,
    /// Any errors encountered during health check
    pub errors: Vec<String>,
}

impl CredentialHealthReport {
    /// Create an empty report indicating no credential storage
    #[allow(dead_code)]
    pub fn empty() -> Self {
        Self {
            storage_accessible: false,
            storage_path: None,
            agent_summaries: Vec::new(),
            accounts: Vec::new(),
            recommendations: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Create an error report
    pub fn with_error(error: String) -> Self {
        Self {
            storage_accessible: false,
            storage_path: None,
            agent_summaries: Vec::new(),
            accounts: Vec::new(),
            recommendations: Vec::new(),
            errors: vec![error],
        }
    }

    /// Check if there are any issues requiring attention
    #[allow(dead_code)]
    pub fn has_issues(&self) -> bool {
        !self.recommendations.is_empty() || !self.errors.is_empty()
    }

    /// Get overall status level
    #[allow(dead_code)]
    pub fn status_level(&self) -> super::types::HealthStatusLevel {
        if !self.errors.is_empty() || !self.storage_accessible {
            super::types::HealthStatusLevel::Error
        } else if !self.recommendations.is_empty() {
            super::types::HealthStatusLevel::Warning
        } else {
            super::types::HealthStatusLevel::Ok
        }
    }
}

/// Collect credential account health status.
///
/// This function queries the credential registry and generates a comprehensive
/// health report including per-agent summaries and recommendations.
pub async fn collect_credential_health() -> CredentialHealthReport {
    // Load credentials configuration
    let credentials_config = match load_credentials_config() {
        Ok(config) => config,
        Err(e) => {
            debug!("Failed to load credentials config: {}", e);
            return CredentialHealthReport::with_error(format!(
                "Failed to load credentials configuration: {}",
                e
            ));
        }
    };

    // Check storage accessibility
    let storage_path = match credentials_config.storage_dir() {
        Ok(path) => path,
        Err(e) => {
            return CredentialHealthReport::with_error(format!(
                "Failed to determine credentials storage path: {}",
                e
            ));
        }
    };

    let storage_accessible = storage_path.exists() && storage_path.is_dir();

    if !storage_accessible {
        return CredentialHealthReport {
            storage_accessible: false,
            storage_path: Some(storage_path.display().to_string()),
            agent_summaries: Vec::new(),
            accounts: Vec::new(),
            recommendations: vec![
                "No credential storage found. Run 'ah credentials add <agent>' to store credentials.".to_string()
            ],
            errors: Vec::new(),
        };
    }

    // Load registry
    let registry = AccountRegistry::new(credentials_config.clone());
    if let Err(e) = registry.load().await {
        return CredentialHealthReport::with_error(format!(
            "Failed to load credential registry: {}",
            e
        ));
    }

    // Collect all accounts
    let all_accounts = registry.all_accounts().await;

    if all_accounts.is_empty() {
        return CredentialHealthReport {
            storage_accessible: true,
            storage_path: Some(storage_path.display().to_string()),
            agent_summaries: Vec::new(),
            accounts: Vec::new(),
            recommendations: vec![
                "No credential accounts stored. Run 'ah credentials add <agent>' to add credentials.".to_string()
            ],
            errors: Vec::new(),
        };
    }

    // Build per-agent summaries
    let mut agent_counts: HashMap<AgentSoftware, (usize, usize, usize, usize)> = HashMap::new();
    let mut account_statuses = Vec::new();

    for account in &all_accounts {
        let entry = agent_counts.entry(account.agent).or_insert((0, 0, 0, 0));
        match account.status {
            AccountStatus::Active => entry.0 += 1,
            AccountStatus::Expired => entry.1 += 1,
            AccountStatus::Inactive => entry.2 += 1,
            AccountStatus::Error => entry.3 += 1,
        }

        // Check if this is the default account for its agent type
        let is_default = credentials_config
            .default_account_for_agent(account.agent.cli_arg())
            .map(|name| name == account.name)
            .unwrap_or(false);

        account_statuses.push(AccountHealthStatus {
            name: account.name.clone(),
            agent: account.agent.cli_arg().to_string(),
            status: format!("{:?}", account.status).to_lowercase(),
            encrypted: account.encrypted,
            last_used: account.last_used.to_rfc3339(),
            aliases: account.aliases.clone(),
            is_default,
            plan_tier: account.telemetry.plan_tier.clone(),
            expires_at: account.telemetry.expires_at.map(|value| value.to_rfc3339()),
            rate_limits: account.telemetry.rate_limits.clone(),
        });
    }

    // Build agent summaries
    let agent_summaries: Vec<AgentCredentialSummary> = agent_counts
        .iter()
        .map(|(agent, (active, expired, inactive, error))| {
            let default_account = credentials_config
                .default_account_for_agent(agent.cli_arg())
                .map(|s| s.to_string());

            AgentCredentialSummary {
                agent: agent.cli_arg().to_string(),
                total: active + expired + inactive + error,
                active: *active,
                expired: *expired,
                inactive: *inactive,
                error: *error,
                default_account,
            }
        })
        .collect();

    // Generate recommendations
    let mut recommendations = Vec::new();

    // Check for expired accounts
    let total_expired: usize = agent_counts.values().map(|(_, e, _, _)| e).sum();
    if total_expired > 0 {
        recommendations.push(format!(
            "{} account(s) expired. Run 'ah credentials reauth <account>' to refresh.",
            total_expired
        ));
    }

    // Check for error accounts
    let total_error: usize = agent_counts.values().map(|(_, _, _, e)| e).sum();
    if total_error > 0 {
        recommendations.push(format!(
            "{} account(s) have errors. Run 'ah credentials verify <account>' to diagnose.",
            total_error
        ));
    }

    // Check for agents without default account when multiple accounts exist
    for summary in &agent_summaries {
        if summary.total > 1 && summary.default_account.is_none() {
            recommendations.push(format!(
                "Multiple {} accounts exist but no default is set. Consider setting credentials.defaults.{} in config.",
                summary.agent, summary.agent
            ));
        }
    }

    CredentialHealthReport {
        storage_accessible: true,
        storage_path: Some(storage_path.display().to_string()),
        agent_summaries,
        accounts: account_statuses,
        recommendations,
        errors: Vec::new(),
    }
}

/// Load credentials configuration from the system.
fn load_credentials_config() -> anyhow::Result<CredentialsConfig> {
    // Shared definition — see `ah_core::ah_base_config_dir`.
    let base_config_dir = ah_core::ah_base_config_dir().ok_or_else(|| {
        anyhow::anyhow!("could not determine the Agent Harbor configuration directory")
    })?;

    let config = CredentialsConfig::default().with_base_config_dir(base_config_dir);
    Ok(config)
}

/// Format credential health for human-readable output.
pub fn format_credential_health_human(report: &CredentialHealthReport) -> String {
    use crossterm::style::Stylize;

    let mut output = String::new();

    output.push_str("\n[Credential Accounts]\n");

    if !report.storage_accessible {
        output.push_str(&format!("  {} Storage not accessible\n", "X".red()));
        if let Some(path) = &report.storage_path {
            output.push_str(&format!("    Path: {}\n", path));
        }
        for error in &report.errors {
            output.push_str(&format!("    Error: {}\n", error.as_str().red()));
        }
        return output;
    }

    if report.agent_summaries.is_empty() {
        output.push_str("  No credential accounts stored.\n");
    } else {
        for summary in &report.agent_summaries {
            let status_indicator = if summary.expired > 0 || summary.error > 0 {
                "!".yellow().to_string()
            } else {
                "+".green().to_string()
            };

            output.push_str(&format!(
                "  {} {} ({} total, {} active",
                status_indicator,
                summary.agent.as_str().bold(),
                summary.total,
                summary.active
            ));

            if summary.expired > 0 {
                output.push_str(&format!(
                    ", {} expired",
                    summary.expired.to_string().yellow()
                ));
            }
            if summary.error > 0 {
                output.push_str(&format!(", {} error", summary.error.to_string().red()));
            }
            output.push_str(")\n");

            if let Some(default) = &summary.default_account {
                output.push_str(&format!("    Default: {}\n", default));
            }
        }
    }

    // Show individual accounts with status colors
    if !report.accounts.is_empty() {
        output.push_str("\n  Accounts:\n");
        for account in &report.accounts {
            let status_color = match account.status.as_str() {
                "active" => account.status.as_str().green().to_string(),
                "expired" => account.status.as_str().yellow().to_string(),
                "inactive" => account.status.as_str().dark_grey().to_string(),
                "error" => account.status.as_str().red().to_string(),
                _ => account.status.clone(),
            };

            let default_marker = if account.is_default { " (default)" } else { "" };
            let encrypted_marker = if account.encrypted {
                " [encrypted]"
            } else {
                ""
            };

            output.push_str(&format!(
                "    - {}/{}: [{}]{}{}\n",
                account.agent, account.name, status_color, default_marker, encrypted_marker
            ));
            if let Some(plan_tier) = &account.plan_tier {
                output.push_str(&format!("      Plan: {}\n", plan_tier));
            }
            if let Some(expires_at) = &account.expires_at {
                output.push_str(&format!("      Token expires: {}\n", expires_at));
            }
            if let Some(rate_limits) = &account.rate_limits {
                let usage = rate_limits
                    .usage_percent
                    .map(|value| format!("{}%", value))
                    .unwrap_or_else(|| "unknown".to_string());
                let reset = rate_limits
                    .reset_at
                    .map(|value| value.to_rfc3339())
                    .unwrap_or_else(|| "unknown".to_string());
                output.push_str(&format!("      Usage: {usage}, resets: {reset}\n"));
            }
        }
    }

    // Show recommendations
    if !report.recommendations.is_empty() {
        output.push_str("\n  Recommendations:\n");
        for rec in &report.recommendations {
            output.push_str(&format!("    - {}\n", rec.as_str().yellow()));
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies empty report is generated correctly.
    #[test]
    fn test_empty_report() {
        let report = CredentialHealthReport::empty();
        assert!(!report.storage_accessible);
        assert!(report.accounts.is_empty());
        assert!(report.agent_summaries.is_empty());
    }

    /// Verifies error report contains the error message.
    #[test]
    fn test_error_report() {
        let report = CredentialHealthReport::with_error("Test error".to_string());
        assert!(!report.storage_accessible);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0], "Test error");
    }

    /// Verifies status level based on errors.
    #[test]
    fn test_status_level_error() {
        let report = CredentialHealthReport::with_error("Test".to_string());
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Error
        );
    }

    /// Verifies status level based on recommendations.
    #[test]
    fn test_status_level_warning() {
        let mut report = CredentialHealthReport::empty();
        report.storage_accessible = true;
        report.recommendations.push("Test recommendation".to_string());
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Warning
        );
    }

    /// Verifies OK status level when no issues.
    #[test]
    fn test_status_level_ok() {
        let mut report = CredentialHealthReport::empty();
        report.storage_accessible = true;
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Ok
        );
    }
}
