// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential account health status for the `ah health` command.
//!
//! This module implements M5 health augmentation, reporting:
//! - Credential account counts per agent
//! - Per-account status (active, expired, etc.)
//! - Usage/limits if available
//! - Recommendations (e.g., "2 accounts expired, run `ah credentials reauth`")

use ah_credentials::{AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig};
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
    /// On the LLM proxy's store (the custodian): whether its unattended sync
    /// runs and the limit view the proxy reads is fresh (decisions Q75 and
    /// Q86 of `specs/Vault-Account-Registry.md` and
    /// `specs/Vault-Account-Credentials-Operations.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian: Option<ah_credentials::account_limits::view::CustodianHealth>,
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
            custodian: None,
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
            custodian: None,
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

    collect_credential_health_for(credentials_config).await
}

/// Collect credential account health for one explicit credential store.
///
/// Split out from [`collect_credential_health`] so that the report can be
/// exercised against a fixture store rather than the invoking user's real
/// credentials directory.
async fn collect_credential_health_for(
    credentials_config: CredentialsConfig,
) -> CredentialHealthReport {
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
            custodian: None,
        };
    }

    // Load registry
    let registry = AccountRegistry::new(credentials_config.clone());
    if let Err(e) = registry.load().await {
        // Report the *classification* of the failure, never the failure itself.
        //
        // `ah_credentials::Error` renders its source, and `Error::Toml` quotes
        // the offending line of `accounts.toml` verbatim — that line can be a
        // secret, and this report is exactly the text people paste into issue
        // trackers. `3d48bd312` established the rule; this is the same leak in
        // its most exposed position.
        //
        // Blanking it would be its own regression: the fixed `resolve_account`
        // sends users *here* to diagnose the registry, so "something went
        // wrong" would make the recommended next step useless.
        // `public_classification` is derived from the error variant (and, for
        // I/O, `io::ErrorKind`), never from file content, so it distinguishes
        // the repairs that actually differ — a malformed registry needs
        // editing, a permission-denied one needs `chmod`/ACL work, a schema
        // violation needs a field fixed — while disclosing nothing about the
        // file's contents. The registry path is reported too: it is the one
        // other thing the user needs and it is already in the report's
        // `storage_path`. The full cause remains available on demand, and
        // interactively rather than in a shareable artifact, via
        // `ah credentials list`.
        let classification = e.public_classification();
        debug!(
            error_kind = classification,
            "Failed to load credential registry"
        );
        let accounts_file = credentials_config
            .accounts_file()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "the credential registry".to_string());
        return CredentialHealthReport {
            // The storage directory itself was reachable; it is the registry
            // inside it that could not be loaded. Saying otherwise would send
            // the reader looking for a missing directory.
            storage_accessible: true,
            storage_path: Some(storage_path.display().to_string()),
            agent_summaries: Vec::new(),
            accounts: Vec::new(),
            recommendations: vec![format!(
                "Repair {accounts_file} ({classification}), then re-run 'ah health'. \
                 Run 'ah credentials list' to see the underlying error in full; it is \
                 withheld from this report because the report is meant to be shared and \
                 the registry source can contain credentials."
            )],
            errors: vec![format!(
                "Failed to load the credential registry at {accounts_file}: {classification}. \
                 No account status could be collected."
            )],
            custodian: None,
        };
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
            custodian: None,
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
            // A retired copy is unusable here, as an inactive account is.
            AccountStatus::Inactive | AccountStatus::Retired => entry.2 += 1,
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

    // On the LLM proxy's store, the custodian's unattended sync (Q75) and
    // the limit view it leaves for the proxy (Q86).
    let custodian = ah_credentials::proxy_store::is_proxy_store(&credentials_config).then(|| {
        ah_credentials::account_limits::view::custodian_health(&storage_path, chrono::Utc::now())
    });
    if let Some(health) = custodian.as_ref().filter(|health| health.needs_attention()) {
        recommendations.push(format!(
            "This is the LLM proxy's store: its unattended sync is {} and its limit view is \
             {}{}. Run `ah credentials sync` as the proxy's user, or check its timer and the \
             systemd credential agent-harbor.vault-passphrase \
             (specs/Vault-Account-Registry.md, decision Q75).",
            health.custodian_sync,
            health.limit_view.code().unwrap_or("fresh"),
            health
                .last_error
                .as_deref()
                .map(|error| format!(" (last error: {error})"))
                .unwrap_or_default(),
        ));
    }

    CredentialHealthReport {
        storage_accessible: true,
        storage_path: Some(storage_path.display().to_string()),
        agent_summaries,
        accounts: account_statuses,
        recommendations,
        errors: Vec::new(),
        custodian,
    }
}

/// Load credentials configuration from the system.
fn load_credentials_config() -> anyhow::Result<CredentialsConfig> {
    // Shared definition — see `ah_core::ah_base_config_dir`.
    let base_config_dir = ah_core::ah_base_config_dir().ok_or_else(|| {
        anyhow::anyhow!("could not determine the Agent Harbor configuration directory")
    })?;

    // Storage only: the health report lists accounts and never selects one, so
    // it does not read `[credentials.selection]`.
    let config = CredentialsConfig::default().with_base_config_dir(base_config_dir);
    Ok(config)
}

/// Format credential health for human-readable output.
pub fn format_credential_health_human(report: &CredentialHealthReport) -> String {
    use crossterm::style::Stylize;

    let mut output = String::new();

    output.push_str("\n[Credential Accounts]\n");

    // Errors first, and regardless of `storage_accessible`. A reachable storage
    // directory whose registry could not be loaded collects no accounts, and
    // the account-summary path below would render that as "No credential
    // accounts stored." — the same phantom-empty misreading this report exists
    // to expose. Say what failed, then the repair.
    if !report.errors.is_empty() {
        output.push_str(&format!(
            "  {} Credential status could not be determined\n",
            "X".red()
        ));
        if let Some(path) = &report.storage_path {
            output.push_str(&format!("    Path: {}\n", path));
        }
        for error in &report.errors {
            output.push_str(&format!("    Error: {}\n", error.as_str().red()));
        }
        if !report.recommendations.is_empty() {
            output.push_str("\n  Recommendations:\n");
            for rec in &report.recommendations {
                output.push_str(&format!("    - {}\n", rec.as_str().yellow()));
            }
        }
        return output;
    }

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
        }
    }

    // The LLM proxy's store: the custodian's unattended sync (Q75) and the
    // limit view (Q86).
    if let Some(custodian) = &report.custodian {
        let indicator = if custodian.needs_attention() {
            "!".yellow().to_string()
        } else {
            "+".green().to_string()
        };
        let at = |time: Option<&chrono::DateTime<chrono::Utc>>| {
            time.map(|time| format!(" (last {})", time.to_rfc3339())).unwrap_or_default()
        };
        output.push_str(&format!(
            "\n  {indicator} LLM proxy store: custodian sync {}{} · limit view {}{}\n",
            custodian.custodian_sync,
            at(custodian.custodian_sync_succeeded_at.as_ref()),
            custodian.limit_view.code().unwrap_or("fresh"),
            at(custodian.limit_view_written_at.as_ref()),
        ));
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
    #[serial_test::parallel(env)]
    fn test_empty_report() {
        let report = CredentialHealthReport::empty();
        assert!(!report.storage_accessible);
        assert!(report.accounts.is_empty());
        assert!(report.agent_summaries.is_empty());
    }

    /// Verifies error report contains the error message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_report() {
        let report = CredentialHealthReport::with_error("Test error".to_string());
        assert!(!report.storage_accessible);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0], "Test error");
    }

    /// Verifies status level based on errors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_status_level_error() {
        let report = CredentialHealthReport::with_error("Test".to_string());
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Error
        );
    }

    /// Verifies status level based on recommendations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_status_level_warning() {
        let mut report = CredentialHealthReport::empty();
        report.storage_accessible = true;
        report.recommendations.push("Test recommendation".to_string());
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Warning
        );
    }

    fn fixture_config(storage: &tempfile::TempDir) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..Default::default()
        }
    }

    /// Decisions Q75 and Q86: on the LLM proxy's store, `ah health` reports
    /// whether the custodian's unattended sync runs and the limit view is
    /// fresh, and recommends a fix when the sync fails; on any other store it
    /// reports nothing of it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn health_reports_the_custodians_unattended_sync_on_the_proxy_store() {
        use ah_credentials::account_limits::view::{
            CUSTODIAN_SYNC_FORMAT, CustodianSyncRecord, LimitView, write_custodian_sync,
            write_limit_view,
        };
        let storage = tempfile::TempDir::new().expect("credentials storage");
        let config = fixture_config(&storage);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("registry");
        registry
            .add_account(ah_credentials::Account::new(
                "work".into(),
                ah_credentials::AgentSoftware::Codex,
            ))
            .await
            .expect("add");
        registry.save().await.expect("save");
        let report = collect_credential_health_for(config.clone()).await;
        assert!(report.custodian.is_none(), "not the proxy's store");

        let device = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
        std::fs::create_dir_all(storage.path().join("vault")).unwrap();
        std::fs::write(
            storage.path().join("vault/this-device.json"),
            serde_json::json!({ "version": 1, "id": device }).to_string(),
        )
        .unwrap();
        ah_credentials::proxy_store::mark(storage.path(), device).await.expect("mark");
        let now = chrono::Utc::now();
        write_custodian_sync(
            storage.path(),
            &CustodianSyncRecord {
                format: CUSTODIAN_SYNC_FORMAT.into(),
                last_attempt_at: now,
                last_success_at: Some(now - chrono::Duration::hours(2)),
                unlocked_with: Some("systemd-credential".into()),
                last_error: Some("the systemd credential is refused".into()),
                limit_view: Some("written".into()),
            },
        )
        .await
        .unwrap();
        let report = collect_credential_health_for(config.clone()).await;
        let custodian = report.custodian.as_ref().expect("the proxy's store");
        assert_eq!(custodian.custodian_sync, "failing");
        assert!(
            report
                .recommendations
                .iter()
                .any(|line| line.contains("unattended sync is failing")),
            "{:?}",
            report.recommendations
        );
        assert!(format_credential_health_human(&report).contains("custodian sync failing"));

        write_custodian_sync(
            storage.path(),
            &CustodianSyncRecord {
                format: CUSTODIAN_SYNC_FORMAT.into(),
                last_attempt_at: now,
                last_success_at: Some(now),
                unlocked_with: Some("systemd-credential".into()),
                last_error: None,
                limit_view: Some("written".into()),
            },
        )
        .await
        .unwrap();
        write_limit_view(storage.path(), &LimitView::new(now)).await.unwrap();
        let report = collect_credential_health_for(config).await;
        assert_eq!(report.custodian.as_ref().unwrap().custodian_sync, "ok");
        assert!(
            !report.recommendations.iter().any(|line| line.contains("unattended sync")),
            "{:?}",
            report.recommendations
        );
    }

    /// `ah health` must never echo the credential registry's source, and must
    /// still say enough to be worth running.
    ///
    /// This report is the artifact users paste into issue trackers, and
    /// `ah_credentials::Error::Toml` renders the TOML decoder diagnostic, which
    /// quotes the offending line of `accounts.toml` verbatim — that line can be
    /// a secret (`3d48bd312`). Every surface of the report is checked: the
    /// struct's `Debug`, its JSON serialization (the `--json` output) and the
    /// human rendering.
    ///
    /// Withholding alone is not enough. `ah health` is what the fixed
    /// `resolve_account` tells users to run when the registry cannot be loaded,
    /// so a report that says only "something failed" is a regression. The
    /// classification must be present, must be specific enough to pick a
    /// repair, and must actually discriminate between failure modes — so a
    /// second fixture with a different failure is required to produce a
    /// different classification.
    ///
    /// All assertions are over the whole rendered text rather than line by
    /// line, because the leaked decoder diagnostic is multi-line and places the
    /// offending source on a continuation line.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn health_report_classifies_a_bad_registry_without_echoing_it() {
        let storage = tempfile::TempDir::new().expect("credentials storage");
        let config = fixture_config(&storage);
        let accounts_file = config.accounts_file().expect("accounts.toml path");
        std::fs::write(
            &accounts_file,
            "secret = health-report-secret-canary INVALID",
        )
        .unwrap();

        let report = collect_credential_health_for(config.clone()).await;
        let json = serde_json::to_string(&report).expect("serialize health report");
        let human = format_credential_health_human(&report);
        let rendered = format!("{report:?}\n{json}\n{human}");

        // Retain what `ah health` would actually print. What this report says
        // is the substance of the fix, not an implementation detail, so it has
        // to be inspectable after a run rather than reconstructable from format
        // strings.
        let log_path = std::env::temp_dir().join(format!(
            "ah-health-credential-report-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log_path, &rendered).unwrap();
        eprintln!("rendered credential health report: {}", log_path.display());

        assert!(
            !rendered.contains("canary"),
            "the credential registry source leaked into the health report:\n{rendered}"
        );
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Error,
            "an unloadable registry must be reported as an error:\n{rendered}"
        );
        assert!(
            human.contains("malformed TOML"),
            "the report must classify the failure, not merely announce one:\n{human}"
        );
        assert!(
            human.contains(&accounts_file.display().to_string()),
            "the report must name the registry it could not load:\n{human}"
        );
        assert!(
            human.contains("ah credentials list"),
            "the report must point at where the full cause can be obtained:\n{human}"
        );
        assert!(
            !human.contains("No credential accounts stored"),
            "a registry that could not be read must never be rendered as an empty one:\n{human}"
        );

        // A different failure mode must produce a different classification,
        // otherwise the classification carries no diagnostic value at all. A
        // directory where `accounts.toml` belongs is readable as metadata and
        // unreadable as a file on every platform.
        let other_storage = tempfile::TempDir::new().expect("credentials storage");
        let other_config = fixture_config(&other_storage);
        std::fs::create_dir(other_config.accounts_file().unwrap()).unwrap();
        let other = collect_credential_health_for(other_config).await;
        let other_human = format_credential_health_human(&other);

        assert!(
            !other_human.contains("malformed TOML"),
            "an unreadable registry must not be classified as a malformed one:\n{other_human}"
        );
        // The exact wording is platform-dependent (`EISDIR` on unix,
        // `ERROR_ACCESS_DENIED` on Windows), but it must still name a repair
        // rather than collapse every failure into one message — a
        // classification that cannot discriminate is worth no more than the
        // blanked report it replaced.
        assert!(
            other_human.contains("permission denied") || other_human.contains("I/O error"),
            "an unreadable registry must still be classified:\n{other_human}"
        );
        assert_eq!(
            other.status_level(),
            super::super::types::HealthStatusLevel::Error,
            "an unreadable registry must be reported as an error:\n{other_human}"
        );
    }

    /// Verifies OK status level when no issues.
    #[test]
    #[serial_test::parallel(env)]
    fn test_status_level_ok() {
        let mut report = CredentialHealthReport::empty();
        report.storage_accessible = true;
        assert_eq!(
            report.status_level(),
            super::super::types::HealthStatusLevel::Ok
        );
    }
}
