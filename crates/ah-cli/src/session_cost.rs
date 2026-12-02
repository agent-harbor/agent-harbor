// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session cost` — the per-request and session cost and cache report of
//! one recording (Enabled Practices EP14; `specs/CLI/session.md`).
//!
//! The report itself is `ah_analytics::session_cost_report`; this command
//! only reads the recording, the price table, the credentials registry's
//! accounts and their plan usage (the account limits store of the daemon
//! database, `specs/Account-Limits-Dashboard.md`, milestone AL9), and prints
//! the result.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_analytics::SessionCostReport;
use ah_llm_cost::{PlanQuota, PriceTable, QuotaStatus};
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use clap::Args;

use crate::rest_cli::{print_json, write_stdout};

/// Arguments of `ah session cost`.
#[derive(Args, Debug, Clone)]
pub struct SessionCostArgs {
    /// The AHR recording of the session to report on: its path, or the id of
    /// a session recorded on this machine.
    pub recording: PathBuf,
    /// A price table to use instead of the one built into this binary (TOML,
    /// the format of `crates/ah-llm-cost/data/price-table.toml`).
    #[arg(long, value_name = "PATH")]
    pub price_table: Option<PathBuf>,
    /// The credentials registry (`accounts.toml`) whose accounts the
    /// subscription report lists. Defaults to the configured registry.
    #[arg(long, value_name = "PATH")]
    pub accounts_file: Option<PathBuf>,
    /// The daemon database whose account limits store holds the accounts'
    /// plan usage. Defaults to the daemon database (`AH_DAEMON_DB_PATH`, or
    /// `daemon.sqlite` under `AH_HOME` or the platform data directory).
    #[arg(long, value_name = "PATH")]
    pub limits_db: Option<PathBuf>,
}

/// The recording `arg` names: the file itself when it exists, else, for a
/// bare word that is no path (a session id), the recording the local
/// recordings directory holds for that session (`find`). Anything path-like
/// that does not exist is left for the reader to report.
pub fn resolve_recording(
    arg: &Path,
    find: impl FnOnce(&str) -> Result<Option<PathBuf>>,
) -> Result<PathBuf> {
    if arg.is_file() {
        return Ok(arg.to_path_buf());
    }
    // A trailing separator (`abc/`) names a directory, not an id.
    let text = arg.to_string_lossy();
    if text.ends_with('/') || text.ends_with('\\') {
        return Ok(arg.to_path_buf());
    }
    let mut parts = arg.components();
    let id = match (parts.next(), parts.next(), arg.extension()) {
        (Some(std::path::Component::Normal(word)), None, None) => word.to_str(),
        _ => None,
    };
    let Some(id) = id else {
        return Ok(arg.to_path_buf());
    };
    find(id)?.with_context(|| {
        format!(
            "no recording of session `{id}` on this machine (looked in the local recordings \
             directory); pass the path of an AHR recording instead"
        )
    })
}

/// The session events a recording carries.
pub fn session_events_from_ahr(path: &Path) -> Result<Vec<SessionEvent>> {
    let replay = ah_recorder::replay_ahr_file(path)
        .with_context(|| format!("read AHR recording {}", path.display()))?;
    Ok(replay
        .events
        .into_iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(&payload).ok()
            }
            _ => None,
        })
        .collect())
}

/// Convert an account's plan-usage window into the report's quota form.
pub fn plan_quota_from_rate_limits(info: &ah_credentials::types::RateLimitInfo) -> PlanQuota {
    PlanQuota {
        used: info.requests_used(),
        limit: info.requests_limit,
        remaining: info.requests_remaining,
        used_percent: info.usage_percent,
        window_seconds: info.window_seconds,
        resets_at: info.reset_at,
        observed_at: Some(info.observed_at),
    }
}

/// Plan usage per account name: the accounts of a credentials registry, each
/// with its usage window ([`ah_credentials::AccountLimits::usage_window`]: the
/// weekly window, else the rolling 5-hour one) from the account limits store
/// of the daemon database at `limits_db`. A registry or database that does not
/// exist yet yields no accounts or no usage (every attributed account then
/// reports an unknown quota); one that cannot be read is an error.
async fn account_quotas(
    accounts_file: Option<&Path>,
    limits_db: Option<&Path>,
) -> Result<BTreeMap<String, Option<PlanQuota>>> {
    let mut config = ah_credentials::CredentialsConfig::default();
    if let Some(file) = accounts_file {
        anyhow::ensure!(
            file.file_name().is_some_and(|name| name == "accounts.toml"),
            "--accounts-file must name a credentials registry file called accounts.toml"
        );
        config.storage_path = file.parent().map(Path::to_path_buf);
    }
    let registry = ah_credentials::storage::load_registry(&config)
        .await
        .context("read the credentials registry")?;
    let limits_db = match limits_db {
        Some(path) => path.to_path_buf(),
        None => {
            if let Some(refusal) = crate::daemon::direct_db_open::direct_daemon_db_open_refusal(
                "reading plan usage",
                crate::daemon::direct_db_open::DirectDbOpen::Primary,
            ) {
                anyhow::bail!(refusal);
            }
            ah_local_db::Database::default_daemon_path()
                .context("resolve the daemon database for plan usage")?
        }
    };
    let limits = ah_credentials::StoreLimitSnapshots::load_daemon_database(&limits_db)
        .await
        .context("read the plan usage")?;
    Ok(registry
        .accounts
        .iter()
        .map(|account| {
            use ah_credentials::LimitSnapshotSource as _;
            let quota =
                limits.account_limits(account).usage_window().map(plan_quota_from_rate_limits);
            (account.name.clone(), quota)
        })
        .collect())
}

/// Run `ah session cost`.
pub async fn run(args: SessionCostArgs, json: bool) -> Result<()> {
    let table = match args.price_table.as_ref() {
        Some(path) => {
            let source = std::fs::read_to_string(path)
                .with_context(|| format!("read price table {}", path.display()))?;
            PriceTable::from_toml_str(&source)?
        }
        None => PriceTable::builtin()?,
    };
    let recording = resolve_recording(&args.recording, |id| {
        ah_core::AgentExecutor::find_recording_for_session(id)
    })?;
    let events = session_events_from_ahr(&recording)?;
    let quotas = account_quotas(args.accounts_file.as_deref(), args.limits_db.as_deref()).await?;
    let report = ah_analytics::session_cost_report(&events, &table, &quotas);
    if json {
        print_json(&report)
    } else {
        write_stdout(render_text(&report))
    }
}

fn usd(value: f64) -> String {
    format!("${value:.6}")
}

/// The human-readable form of a report.
pub fn render_text(report: &SessionCostReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "price table {}", report.price_table_version);
    for request in &report.requests {
        let t = &request.tokens;
        let _ = writeln!(
            out,
            "#{:<3} {:<28} in {:>8} read {:>8} write5m {:>7} write1h {:>7} write {:>7} out {:>7}  {:<9} {}",
            request.index,
            request.model,
            t.uncached_input,
            t.cache_read,
            t.cache_write_5m,
            t.cache_write_1h,
            t.cache_write_default,
            t.output,
            format!("{:?}", request.cache.outcome).to_lowercase(),
            request.cost_usd.map(usd).unwrap_or_else(|| "unpriced".to_string()),
        );
    }
    let _ = writeln!(
        out,
        "session: {} requests, cost {}{}, cache hit rate {}",
        report.requests.len(),
        usd(report.cost_usd),
        if report.unpriced_requests > 0 {
            format!(" (+{} unpriced requests)", report.unpriced_requests)
        } else {
            String::new()
        },
        report
            .cache_hit_rate
            .map(|rate| format!("{:.1}%", rate * 100.0))
            .unwrap_or_else(|| "n/a".to_string()),
    );
    for miss in &report.misses_that_should_have_been_hits {
        let _ = writeln!(
            out,
            "miss that should have been a hit: #{} {:?}",
            miss.index, miss.reason
        );
    }
    for account in &report.accounts {
        let quota = match &account.quota {
            QuotaStatus::Reported { quota } => {
                match (quota.used_percent, quota.used, quota.limit) {
                    (Some(percent), _, _) => format!("{percent}% of plan quota used"),
                    (None, Some(used), Some(limit)) => format!("{used}/{limit} of plan quota used"),
                    (None, Some(used), None) => format!("{used} used, limit undisclosed"),
                    _ => "plan quota reported without usage figures".to_string(),
                }
            }
            QuotaStatus::Unknown { reason } => format!("quota unknown: {reason}"),
        };
        let _ = writeln!(
            out,
            "account {}: {} requests, API-equivalent {}; {}",
            account.account,
            account.requests,
            usd(account.api_equivalent_cost_usd),
            quota
        );
    }
    out
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    fn never(_: &str) -> Result<Option<PathBuf>> {
        panic!("an existing path must not be looked up as an id")
    }

    #[test]
    fn test_an_existing_file_is_used_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(resolve_recording(&file, never).unwrap(), file);
    }

    #[test]
    fn test_a_bare_session_id_resolves_to_its_local_recording() {
        let found = PathBuf::from("/rec/abc/recording.ahr");
        let got = resolve_recording(Path::new("abc-123"), |id| {
            assert_eq!(id, "abc-123");
            Ok(Some(found.clone()))
        })
        .unwrap();
        assert_eq!(got, found);
    }

    #[test]
    fn test_an_unknown_session_id_says_so_instead_of_no_such_file() {
        let error = resolve_recording(Path::new("abc-123"), |_| Ok(None)).unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("no recording of session `abc-123`"), "{text}");
        assert!(!text.contains("No such file"), "{text}");
    }

    #[test]
    fn test_a_path_like_argument_that_does_not_exist_is_left_to_the_reader() {
        for arg in [
            "missing.ahr",
            "dir/abc",
            "./abc",
            "/abs/abc",
            "..",
            ".",
            "abc/",
            "",
        ] {
            assert_eq!(
                resolve_recording(Path::new(arg), never).unwrap(),
                PathBuf::from(arg),
                "{arg}"
            );
        }
    }
}
