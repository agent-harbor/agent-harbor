// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording browser-page usage readings (`UsageRecord`s) in the account
//! limits store.
//!
//! `ah credentials refresh-usage` is an alias of `ah credentials status
//! --refresh` (milestone AL11; `specs/Account-Limits-Dashboard.md` § CLI):
//! its foreground loop and its browser runner are gone, and a refresh is the
//! daemon's manual refresh. What stays here is the hidden `--fixture-json`
//! path, which records a fixture's readings exactly as a browser reading is
//! recorded, so the recording rules stay tested until the browser collector
//! (milestone AL13) records its own.
//!
//! Each reading is recorded in the account limits store of the daemon database
//! as one observation per window (`source = browser_page`;
//! `specs/Account-Limits-Dashboard.md` § What happens to the `accounts.toml`
//! snapshot, "Writers move (AL9)"). `accounts.toml` receives only the plan tier
//! a reading reports, never usage.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialsConfig, UsageRecord,
    storage::{load_registry, save_registry},
};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct UsageRefreshReport {
    pub enabled: bool,
    pub interval_seconds: u64,
    pub refreshed: usize,
    pub skipped: usize,
    pub errors: usize,
    pub accounts: Vec<UsageRefreshAccountReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageRefreshAccountReport {
    pub account: String,
    pub agent: String,
    pub browser_profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub status: UsageRefreshStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsageRefreshStatus {
    Refreshed,
    Skipped,
    Error,
}

#[async_trait]
trait UsageRecordRunner {
    async fn collect_usage(&self, request: &UsageRefreshRequest) -> Result<UsageRecord>;
}

struct UsageRefreshRequest {
    account_name: String,
    browser_profile: String,
}

/// `ah credentials refresh-usage --fixture-json <path>`: record the fixture's
/// readings for the registry's accounts (or `account`) as browser readings,
/// and print the report.
pub async fn record_fixture_usage(
    config: &CredentialsConfig,
    account: Option<&str>,
    fixture_json: &Path,
    json_output: bool,
) -> Result<()> {
    let runner = FixtureUsageRunner::from_path(fixture_json)?;
    let store = UsageStore::for_this_device()?;
    let report = refresh_usage_once(config, account, &runner, &store).await?;
    print_refresh_report(&report, json_output)?;
    finish_refresh_report(report)
}

/// Where usage readings are recorded: the account limits store of the daemon
/// database, as observations of this device.
pub(crate) struct UsageStore {
    database_path: PathBuf,
    device_id: String,
}

impl UsageStore {
    /// The daemon database (`AH_DAEMON_DB_PATH`, or `daemon.sqlite` under
    /// `AH_HOME` or the platform data directory) and this host's device id.
    pub(crate) fn for_this_device() -> Result<Self> {
        Ok(Self {
            database_path: ah_local_db::Database::default_daemon_path()
                .context("resolve the daemon database for usage readings")?,
            device_id: crate::daemon::account_limits_import::daemon_device_id()?,
        })
    }

    /// Record `observations` (opening, and migrating, the database once).
    async fn record(&self, observations: &[ah_account_limits::WindowObservation]) -> Result<()> {
        if observations.is_empty() {
            return Ok(());
        }
        if let Some(parent) = self.database_path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("create the daemon database directory {}", parent.display())
            })?;
        }
        let database = ah_local_db::Database::open_sqlite_path(
            &self.database_path,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .with_context(|| format!("open the daemon database {}", self.database_path.display()))?;
        let store = ah_local_db::AccountLimitStore::for_database(&database);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut result = Ok(());
        for observation in observations {
            if let Err(error) = store
                .record_observation(ah_local_db::DEFAULT_TENANT_ID, observation, None, now_ms)
                .await
            {
                result = Err(anyhow!(
                    "record the {} window of {}: {error}",
                    observation.values.window_kind,
                    observation.values.account_id
                ));
                break;
            }
        }
        database.close().await;
        result
    }
}

async fn refresh_usage_once<R>(
    config: &CredentialsConfig,
    account_filter: Option<&str>,
    runner: &R,
    store: &UsageStore,
) -> Result<UsageRefreshReport>
where
    R: UsageRecordRunner + Sync,
{
    let mut registry = load_registry(config).await?;
    let mut found_filter = account_filter.is_none();
    let mut tier_changed = false;
    let mut observations = Vec::new();
    let mut accounts = Vec::new();

    for account in &mut registry.accounts {
        if let Some(filter) = account_filter {
            if account.name != filter && !account.aliases.iter().any(|alias| alias == filter) {
                continue;
            }
            found_filter = true;
        }

        let service = usage_service_for_agent(&account.agent);
        let browser_profile = browser_profile_for_account(account);
        if account.status != AccountStatus::Active {
            accounts.push(UsageRefreshAccountReport {
                account: account.name.clone(),
                agent: account.agent.cli_arg().to_string(),
                browser_profile,
                service: service.map(str::to_string),
                status: UsageRefreshStatus::Skipped,
                usage: None,
                error: Some("account is not active".to_string()),
            });
            continue;
        }

        let Some(service) = service else {
            accounts.push(UsageRefreshAccountReport {
                account: account.name.clone(),
                agent: account.agent.cli_arg().to_string(),
                browser_profile,
                service: None,
                status: UsageRefreshStatus::Skipped,
                usage: None,
                error: Some("agent has no browser usage adapter".to_string()),
            });
            continue;
        };

        let request = UsageRefreshRequest {
            account_name: account.name.clone(),
            browser_profile,
        };

        match runner.collect_usage(&request).await {
            Ok(record) => {
                observations.extend(ah_credentials::account_limits::usage_record_observations(
                    account,
                    &record,
                    &store.device_id,
                    Some(usage_source_detail(service)),
                ));
                let tier = account.telemetry.plan_tier.clone();
                account.telemetry.record_plan_tier(&record);
                tier_changed |= account.telemetry.plan_tier != tier;
                accounts.push(UsageRefreshAccountReport {
                    account: account.name.clone(),
                    agent: account.agent.cli_arg().to_string(),
                    browser_profile: request.browser_profile,
                    service: Some(service.to_string()),
                    status: UsageRefreshStatus::Refreshed,
                    usage: Some(record),
                    error: None,
                });
            }
            Err(error) => {
                accounts.push(UsageRefreshAccountReport {
                    account: account.name.clone(),
                    agent: account.agent.cli_arg().to_string(),
                    browser_profile: request.browser_profile,
                    service: Some(service.to_string()),
                    status: UsageRefreshStatus::Error,
                    usage: None,
                    error: Some(error.to_string()),
                });
            }
        }
    }

    if !found_filter {
        bail!(
            "Account '{}' not found",
            account_filter.expect("checked account_filter above")
        );
    }

    store.record(&observations).await?;
    if tier_changed {
        save_registry(config, &registry).await?;
    }

    let refreshed = accounts
        .iter()
        .filter(|row| row.status == UsageRefreshStatus::Refreshed)
        .count();
    let skipped = accounts.iter().filter(|row| row.status == UsageRefreshStatus::Skipped).count();
    let errors = accounts.iter().filter(|row| row.status == UsageRefreshStatus::Error).count();

    Ok(UsageRefreshReport {
        enabled: config.usage_refresh.enabled,
        interval_seconds: config.usage_refresh.interval_seconds,
        refreshed,
        skipped,
        errors,
        accounts,
    })
}

fn finish_refresh_report(report: UsageRefreshReport) -> Result<()> {
    if report.errors > 0 {
        bail!("usage refresh failed for {} account(s)", report.errors);
    }
    Ok(())
}

fn print_refresh_report(report: &UsageRefreshReport, json_output: bool) -> Result<()> {
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    if json_output {
        writeln!(stdout, "{}", serde_json::to_string_pretty(report)?)?;
        return Ok(());
    }

    writeln!(
        stdout,
        "Usage refresh: {} refreshed, {} skipped, {} error(s)",
        report.refreshed, report.skipped, report.errors
    )?;
    for account in &report.accounts {
        writeln!(
            stdout,
            "- {} [{}]: {:?}",
            account.account, account.agent, account.status
        )?;
    }
    Ok(())
}

/// The page or endpoint a service's readings come from (`source_detail`: a
/// path, no query string, no identifier).
fn usage_source_detail(service: &str) -> &'static str {
    match service {
        "claude" => "/settings/usage",
        "gemini" => "/v1internal:retrieveUserQuota",
        _ => "browser",
    }
}

fn usage_service_for_agent(agent: &AgentSoftware) -> Option<&'static str> {
    match agent {
        AgentSoftware::Claude => Some("claude"),
        AgentSoftware::Gemini => Some("gemini"),
        _ => None,
    }
}

fn browser_profile_for_account(account: &Account) -> String {
    account
        .browser_profile
        .as_deref()
        .filter(|profile| !profile.trim().is_empty())
        .unwrap_or(&account.name)
        .to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum FixtureUsageInput {
    Single(UsageRecord),
    ByAccount(BTreeMap<String, UsageRecord>),
}

struct FixtureUsageRunner {
    input: FixtureUsageInput,
}

impl FixtureUsageRunner {
    fn from_path(path: &Path) -> Result<Self> {
        let body = std::fs::read_to_string(path)
            .with_context(|| format!("reading usage fixture {}", path.display()))?;
        let input = serde_json::from_str(&body)
            .with_context(|| format!("parsing usage fixture {}", path.display()))?;
        Ok(Self { input })
    }
}

#[async_trait]
impl UsageRecordRunner for FixtureUsageRunner {
    async fn collect_usage(&self, request: &UsageRefreshRequest) -> Result<UsageRecord> {
        match &self.input {
            FixtureUsageInput::Single(record) => Ok(record.clone()),
            FixtureUsageInput::ByAccount(records) => {
                records.get(&request.account_name).cloned().ok_or_else(|| {
                    anyhow!(
                        "usage fixture has no record for account '{}'",
                        request.account_name
                    )
                })
            }
        }
    }
}
