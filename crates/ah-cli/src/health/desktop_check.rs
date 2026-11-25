// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `desktop` check of the registry (GA8, HLTH-AREQ1; `specs/CLI/repo.md` §
//! "Check registry and issues", "One grant target: Agent Harbor").
//!
//! It is the one builder of the desktop automation report. `ah health` shows it
//! as the `desktop_automation` section, and `ah desktop doctor` (the deprecated
//! alias, D2) prints the same report, so the two cannot disagree.
//!
//! Where the desktop grants exist (macOS, or a debug build under a scripted
//! grant service) the report is built from the daemon's grant snapshot, and
//! the findings name Agent Harbor. Where the grants do not exist the report is
//! the platform's capability list, and missing dependencies are findings with
//! no fix. A GuiAssert substrate is reported through GuiAssert, as
//! `ah desktop doctor` always did.

use ah_core::desktop_input::Grant;
use async_trait::async_trait;

use super::checks::{
    CheckReport, CheckStatus, Finding, FixRef, HealthCheck, HealthContext, Severity,
};
use super::grants::{GrantRead, GrantService};
use crate::use_cmd::desktop::doctor::{self, CapabilityReport, CapabilityState};

/// The desktop check (`--checks desktop`).
pub struct DesktopCheck;

/// The desktop report and what it found, as the check and the alias share it.
pub struct DesktopBuild {
    /// The capability report: `ah health`'s `desktop_automation` section, and
    /// `ah desktop doctor`'s output.
    pub report: CapabilityReport,
    pub status: CheckStatus,
    pub findings: Vec<Finding>,
    /// The GuiAssert backends line, when GuiAssert is the substrate.
    pub backends: Option<String>,
}

#[async_trait]
impl HealthCheck for DesktopCheck {
    fn id(&self) -> &'static str {
        "desktop"
    }

    async fn run(&self, ctx: &HealthContext) -> CheckReport {
        match build_desktop(ctx.grants.as_ref()).await {
            Ok(build) => CheckReport {
                id: "desktop",
                status: build.status,
                section: serde_json::to_value(&build.report).ok(),
                findings: build.findings,
            },
            Err(error) => CheckReport {
                id: "desktop",
                status: CheckStatus::Failed,
                section: Some(serde_json::json!({ "error": format!("{error:#}") })),
                findings: Vec::new(),
            },
        }
    }
}

/// Build the desktop report and its findings. Read-only: a stopped daemon is
/// reported, not started.
///
/// # Errors
/// The selected GuiAssert substrate cannot be bound or probed.
pub async fn build_desktop(grants: &dyn GrantService) -> anyhow::Result<DesktopBuild> {
    if grants.applicable() {
        let read = grants.read().await;
        let report = doctor::grant_capability_report(&read);
        let findings = grant_findings(&read);
        let status = match read {
            GrantRead::NotRunning | GrantRead::Unreachable(_) => CheckStatus::Unknown,
            GrantRead::NotApplicable => CheckStatus::NotApplicable,
            GrantRead::Snapshot(_) => status_of(&findings),
        };
        return Ok(DesktopBuild {
            report,
            status,
            findings,
            backends: None,
        });
    }
    // The GuiAssert substrate reports its own capabilities where no desktop
    // grant of Agent Harbor's applies (Linux by default).
    if let Some(ga) = crate::use_cmd::desktop::substrate::binding()? {
        let (report, backends) = crate::use_cmd::desktop::substrate::guiassert_report(&ga).await?;
        let findings = dependency_findings(&report);
        return Ok(DesktopBuild {
            status: status_of(&findings),
            report,
            findings,
            backends: Some(backends),
        });
    }
    let report = doctor::platform_capability_report();
    let findings = dependency_findings(&report);
    Ok(DesktopBuild {
        status: status_of(&findings),
        report,
        findings,
        backends: None,
    })
}

fn status_of(findings: &[Finding]) -> CheckStatus {
    if findings.is_empty() {
        CheckStatus::Ok
    } else {
        CheckStatus::Warning
    }
}

/// The findings for the desktop grants (HLTH-AREQ1). Issue text names Agent
/// Harbor and never the terminal or tmux: the grant belongs to the daemon.
pub fn grant_findings(read: &GrantRead) -> Vec<Finding> {
    match read {
        GrantRead::Snapshot(snapshot) => {
            // No finding for how the daemon was started: on macOS a daemon
            // that launchd did not start is handed over to one it did before
            // it serves a desktop request (DMI-AREQ1 decision D6), so that
            // state never reaches the user.
            // A daemon that does not run the app bundle's daemon binary
            // cannot hold the grants at all (a Mac without the Agent Harbor
            // app bundle): the one finding names the operator's action
            // (`app-bundle-required`, operator decision of 2026-11-21).
            if let Some(message) = &snapshot.app_bundle_required {
                return vec![Finding {
                    id: "desktop.app-bundle-required".to_string(),
                    severity: Severity::Warning,
                    summary: "Desktop automation needs the Agent Harbor app bundle: the daemon runs \
                              a build that cannot hold the macOS Accessibility and Screen \
                              Recording permissions."
                        .to_string(),
                    detail: Some(message.clone()),
                    fix: None,
                }];
            }
            let mut findings = Vec::new();
            if snapshot.accessibility != ah_core::desktop_input::GrantState::Granted {
                findings.push(grant_missing(Grant::Accessibility));
            }
            if snapshot.screen_recording != ah_core::desktop_input::GrantState::Granted {
                findings.push(grant_missing(Grant::ScreenRecording));
            }
            findings
        }
        GrantRead::NotRunning => vec![Finding {
            id: "daemon.not-running".to_string(),
            severity: Severity::Warning,
            summary: "The Agent Harbor daemon is not running, so the desktop grants cannot be read.".to_string(),
            detail: Some("Run `ah health fix-daemon` to start it.".to_string()),
            fix: Some(FixRef::health("fix-daemon", true, false)),
        }],
        GrantRead::Unreachable(detail) => vec![Finding {
            id: "daemon.unreachable".to_string(),
            severity: Severity::Warning,
            summary: "The Agent Harbor daemon is running but does not answer, so the desktop grants are unknown.".to_string(),
            detail: Some(detail.clone()),
            fix: Some(FixRef::health("fix-daemon", true, false)),
        }],
        GrantRead::NotApplicable => Vec::new(),
    }
}

fn grant_missing(grant: Grant) -> Finding {
    let (id, pane, action) = match grant {
        Grant::Accessibility => (
            "desktop.accessibility-grant-missing",
            "Accessibility",
            "fix-accessibility",
        ),
        Grant::ScreenRecording => (
            "desktop.screen-recording-grant-missing",
            "Screen Recording",
            "fix-screen-recording",
        ),
    };
    Finding {
        id: id.to_string(),
        severity: Severity::Warning,
        summary: format!(
            "Agent Harbor does not have the {pane} permission, so desktop automation cannot {}.",
            match grant {
                Grant::Accessibility => "read or control applications",
                Grant::ScreenRecording => "capture the screen",
            }
        ),
        detail: Some(format!(
            "Run `ah health {action}`, then switch on Agent Harbor in System Settings → Privacy & Security → {pane}."
        )),
        fix: Some(FixRef::health(action, true, false)),
    }
}

/// The findings for a platform report: each unavailable capability names its
/// missing dependency, with no fix (the remedy is text).
fn dependency_findings(report: &CapabilityReport) -> Vec<Finding> {
    report
        .capabilities
        .iter()
        .filter(|entry| entry.state == CapabilityState::Unavailable)
        .map(|entry| Finding {
            id: format!("desktop.dependency-missing.{}", entry.feature),
            severity: Severity::Info,
            summary: format!("{} is unavailable on this host.", entry.feature),
            detail: entry.details.clone(),
            fix: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::desktop_input::{GrantSnapshot, GrantState};

    /// A daemon that cannot hold the grants (a Mac without the Agent Harbor
    /// app bundle) is reported as one explicit finding naming the operator's
    /// action, not as two missing grants the user could never give.
    #[test]
    fn a_daemon_without_the_app_bundle_is_one_finding_naming_the_app_bundle() {
        let snapshot = |required: Option<&str>| GrantSnapshot {
            accessibility: GrantState::Denied,
            screen_recording: GrantState::Denied,
            holder: "ah".to_string(),
            automating: false,
            app_bundle_required: required.map(str::to_string),
        };
        let findings = grant_findings(&GrantRead::Snapshot(snapshot(Some(
            "install the Agent Harbor app bundle",
        ))));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "desktop.app-bundle-required");
        assert!(
            findings[0]
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("install the Agent Harbor app bundle")),
            "{findings:?}"
        );
        let findings = grant_findings(&GrantRead::Snapshot(snapshot(None)));
        assert_eq!(
            findings.len(),
            2,
            "the grants are reported as usual: {findings:?}"
        );
    }
}
