// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage-limit refresh plumbing for browser-backed credential telemetry.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialsConfig, UsageRecord,
    storage::{load_registry, save_registry},
};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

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
    service: &'static str,
    browser_profile: String,
}

pub async fn run_refresh_usage_command(
    config: &CredentialsConfig,
    account: Option<&str>,
    once: bool,
    fixture_json: Option<&Path>,
    json_output: bool,
) -> Result<()> {
    if let Some(path) = fixture_json {
        let runner = FixtureUsageRunner::from_path(path)?;
        let report = refresh_usage_once(config, account, &runner).await?;
        print_refresh_report(&report, json_output)?;
        return finish_refresh_report(report);
    }

    if !config.usage_refresh.enabled {
        bail!("credential usage refresh is disabled; set credentials.usage-refresh.enabled = true");
    }

    let runner = BrowserUsageRunner;
    if once {
        let report = refresh_usage_once(config, account, &runner).await?;
        print_refresh_report(&report, json_output)?;
        return finish_refresh_report(report);
    }

    run_usage_refresh_loop(config, account, &runner, json_output).await
}

async fn run_usage_refresh_loop<R>(
    config: &CredentialsConfig,
    account: Option<&str>,
    runner: &R,
    json_output: bool,
) -> Result<()>
where
    R: UsageRecordRunner + Sync,
{
    let interval = Duration::from_secs(config.usage_refresh.interval_seconds.max(1));
    loop {
        let report = refresh_usage_once(config, account, runner).await?;
        print_refresh_report(&report, json_output)?;
        tokio::time::sleep(interval).await;
    }
}

async fn refresh_usage_once<R>(
    config: &CredentialsConfig,
    account_filter: Option<&str>,
    runner: &R,
) -> Result<UsageRefreshReport>
where
    R: UsageRecordRunner + Sync,
{
    let mut registry = load_registry(config).await?;
    let mut found_filter = account_filter.is_none();
    let mut changed = false;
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
            service,
            browser_profile,
        };

        match runner.collect_usage(&request).await {
            Ok(record) => {
                account.telemetry.record_usage_observation(&record);
                changed = true;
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

    if changed {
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

struct BrowserUsageRunner;

#[async_trait]
impl UsageRecordRunner for BrowserUsageRunner {
    async fn collect_usage(&self, request: &UsageRefreshRequest) -> Result<UsageRecord> {
        let executable = std::env::current_exe().context("resolving current ah executable")?;
        let service = request.service;
        let mut child = Command::new(executable)
            .args([
                "browser",
                "run-script",
                "--profile",
                &request.browser_profile,
                "--service",
                service,
                "--json",
                "--timeout",
                "60",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting browser usage adapter for {service}"))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("browser usage adapter stdin unavailable"))?;
        stdin
            .write_all(b"return await globalThis.ahBrowserUsage.getUsageInfo();\n")
            .await?;
        drop(stdin);

        let output = child.wait_with_output().await?;
        if !output.status.success() {
            bail!(
                "browser usage adapter for {service} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let envelope: Value = serde_json::from_slice(&output.stdout)
            .with_context(|| format!("parsing browser usage adapter JSON for {service}"))?;
        let payload = envelope
            .pointer("/result/payload")
            .cloned()
            .ok_or_else(|| anyhow!("browser usage adapter response missing result.payload"))?;
        serde_json::from_value(payload)
            .with_context(|| format!("parsing {service} UsageRecord from browser output"))
    }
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
