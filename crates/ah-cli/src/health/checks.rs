// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The check registry of `ah health` (GA8, HLTH-AREQ1; `specs/CLI/repo.md` §
//! "Check registry and issues").
//!
//! The collectors `ah health` ran before GA8 are not rewritten. The registry is
//! added beside them: each entry is a [`HealthCheck`] that reports a
//! [`CheckStatus`], the legacy section it wraps (when it has one) and
//! [`Finding`]s. A finding has a stable id (`desktop.accessibility-grant-missing`),
//! a severity, one sentence for the person and, where a command fixes it, the
//! [`FixRef`] of that command, so the Electron Health page and a script read the
//! same issues.
//!
//! A check is read-only: it never raises an OS prompt and never starts a
//! daemon. Findings never change the exit status of `ah health`.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::Serialize;

use super::grants::GrantService;
use super::proxy_trust::CaCheck;

/// The `schemaVersion` of `ah health --checks` output.
pub const SCHEMA_VERSION: u32 = 1;

/// The registry's check ids, in the order the registry runs them.
pub const CHECK_IDS: [&str; 7] = [
    "desktop",
    "daemon",
    "proxy-trust",
    "inbox",
    "automation-host",
    "snapshot-daemon",
    "session-trust",
];

/// The outcome of one check as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckStatus {
    /// Nothing to report.
    Ok,
    /// At least one finding.
    Warning,
    /// The check could not do its work, or what it checks has failed (an
    /// overdue snapshot-daemon replacement).
    Failed,
    /// This platform has nothing to check.
    NotApplicable,
    /// The check could not read what it needs (a daemon that does not answer).
    Unknown,
}

/// How much a finding matters. Findings never change the exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// The command that fixes a finding, for a button or a script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixRef {
    /// The fix's subcommand name, such as `fix-accessibility`.
    pub action: &'static str,
    /// The command line, `["ah", "health", "fix-accessibility"]`.
    pub argv: Vec<String>,
    /// Whether the fix raises an OS dialog or needs the user at the screen.
    pub interactive: bool,
    /// Whether the fix changes trust settings with administrator rights.
    pub privileged: bool,
}

impl FixRef {
    /// The `ah health <action>` fix.
    pub fn health(action: &'static str, interactive: bool, privileged: bool) -> Self {
        Self {
            action,
            argv: vec!["ah".into(), "health".into(), action.into()],
            interactive,
            privileged,
        }
    }
}

/// One thing a check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The stable issue id, such as `desktop.accessibility-grant-missing`.
    pub id: String,
    pub severity: Severity,
    /// One sentence for the person. It names no secret.
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The fix, or `None` when the remedy is text only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<FixRef>,
}

/// What one check reports.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckReport {
    pub id: &'static str,
    pub status: CheckStatus,
    /// The legacy section the check wraps, if it has one. The desktop check's
    /// section is the `desktop_automation` key of `ah health --json`.
    #[serde(skip)]
    pub section: Option<serde_json::Value>,
    #[serde(skip)]
    pub findings: Vec<Finding>,
}

/// Everything a check may read. The proxy trust collector runs at most once per
/// run, because the legacy section and the registry share its result.
pub struct HealthContext {
    /// The desktop grants and the daemon, behind the platform seam.
    pub grants: Arc<dyn GrantService>,
    /// The daemon's PID file, read by the daemon check.
    pub pid_file: PathBuf,
    /// `--proxy-state-dir`, for the proxy trust check.
    pub proxy_state_dir: Option<PathBuf>,
    proxy: OnceLock<Result<Vec<CaCheck>, String>>,
}

impl HealthContext {
    /// A context over the given grant service and daemon paths.
    pub fn new(
        grants: Arc<dyn GrantService>,
        pid_file: PathBuf,
        proxy_state_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            grants,
            pid_file,
            proxy_state_dir,
            proxy: OnceLock::new(),
        }
    }

    /// The proxy trust checks, collected on first use and reused after.
    pub fn proxy_trust(&self) -> &Result<Vec<CaCheck>, String> {
        self.proxy.get_or_init(|| {
            super::proxy_trust::collect_for_health(self.proxy_state_dir.clone())
                .map_err(|error| error.to_string())
        })
    }
}

/// One entry of the registry.
#[async_trait]
pub trait HealthCheck: Send + Sync {
    /// The check's id, as `--checks` names it.
    fn id(&self) -> &'static str;

    /// Run the check. Read-only.
    async fn run(&self, ctx: &HealthContext) -> CheckReport;
}

/// The registry's entries, in run order.
pub fn registry() -> Vec<Box<dyn HealthCheck>> {
    vec![
        Box::new(super::desktop_check::DesktopCheck),
        Box::new(super::daemon_check::DaemonCheck),
        Box::new(super::proxy_check::ProxyTrustCheck),
        Box::new(super::inbox_check::InboxCheck),
        Box::new(super::automation_host_check::AutomationHostCheck),
        Box::new(super::snapshot_daemon_check::SnapshotDaemonCheck),
        Box::new(super::session_trust_check::SessionTrustCheck),
    ]
}

/// Parse a `--checks` value: `all`, or a comma-separated list of check ids.
///
/// # Errors
/// An id that is not in the registry, or an empty list.
pub fn parse_selection(value: &str) -> Result<Vec<&'static str>, String> {
    if value.trim() == "all" {
        return Ok(CHECK_IDS.to_vec());
    }
    let mut ids: Vec<&'static str> = Vec::new();
    for part in value.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let id: &'static str =
            CHECK_IDS.iter().copied().find(|id| *id == part).ok_or_else(|| {
                format!(
                    "unknown check `{part}`; use all or a list of: {}",
                    CHECK_IDS.join(", ")
                )
            })?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Err("no check is named; use all or a list of checks".to_string());
    }
    Ok(ids)
}

/// The checks a default `ah health` run includes (D3: the desktop check is on
/// unless `--skip-desktop`).
pub fn default_selection(skip_desktop: bool) -> Vec<&'static str> {
    CHECK_IDS
        .iter()
        .copied()
        .filter(|id| !(skip_desktop && *id == "desktop"))
        .collect()
}

/// Run the named checks, in registry order.
pub async fn run_checks(selection: &[&str], ctx: &HealthContext) -> Vec<CheckReport> {
    let mut reports = Vec::new();
    for check in registry() {
        if selection.contains(&check.id()) {
            reports.push(check.run(ctx).await);
        }
    }
    reports
}

/// Every finding of `reports`, each issue id once, in report order.
pub fn issues(reports: &[CheckReport]) -> Vec<Finding> {
    let mut issues: Vec<Finding> = Vec::new();
    for finding in reports.iter().flat_map(|report| report.findings.iter()) {
        if !issues.iter().any(|known| known.id == finding.id) {
            issues.push(finding.clone());
        }
    }
    issues
}

/// The `--checks --json` document: `{schemaVersion, checks: [{id, status}],
/// issues}`. It carries no other key, so a caller that needs only the issues
/// receives no account data.
pub fn checks_json(reports: &[CheckReport]) -> serde_json::Value {
    #[derive(Serialize)]
    struct Summary {
        id: &'static str,
        status: CheckStatus,
    }
    let checks: Vec<Summary> = reports
        .iter()
        .map(|report| Summary {
            id: report.id,
            status: report.status,
        })
        .collect();
    serde_json::json!({
        "schemaVersion": SCHEMA_VERSION,
        "checks": checks,
        "issues": issues(reports),
    })
}

/// The issues as text: one line each, with the fix command under it.
pub fn format_issues_human(issues: &[Finding]) -> String {
    if issues.is_empty() {
        return "\nHealth issues: none\n".to_string();
    }
    let mut out = String::from("\nHealth issues:\n");
    for issue in issues {
        let severity = match issue.severity {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        out.push_str(&format!("  [{severity}] {}: {}\n", issue.id, issue.summary));
        if let Some(detail) = &issue.detail {
            // Every line of a multi-line detail under the issue, not only
            // its first (the automation-host remedy lists the places checked).
            for line in detail.lines() {
                out.push_str(&format!("      {line}\n"));
            }
        }
        if let Some(fix) = &issue.fix {
            out.push_str(&format!("      fix: {}\n", fix.argv.join(" ")));
        }
    }
    out
}

/// The status as the human output and the JSON name it.
pub fn status_name(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Ok => "ok",
        CheckStatus::Warning => "warning",
        CheckStatus::Failed => "failed",
        CheckStatus::NotApplicable => "not-applicable",
        CheckStatus::Unknown => "unknown",
    }
}

/// The `--checks` text: each check's status, then its issues.
pub fn format_checks_human(reports: &[CheckReport]) -> String {
    let mut out = String::new();
    for report in reports {
        out.push_str(&format!(
            "{:<12} {}\n",
            report.id,
            status_name(report.status)
        ));
    }
    out.push_str(&format_issues_human(&issues(reports)));
    out
}
