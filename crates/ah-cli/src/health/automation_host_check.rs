// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `automation-host` check of the registry (`specs/CLI/repo.md` § "Check
//! registry and issues"; specs/Packaging.md § Package Hierarchy, last
//! paragraph; milestone BPP-M2p).
//!
//! Browser automation runs in the Electron app's automation host. `ah`
//! starts without it, so `ah health` lists what a command that needs the host
//! would fail on: the app is missing, a library the dynamic loader cannot
//! find, or, on a Linux host without a display, `sway`. The findings are
//! [`ah_core::automation_host::diagnose`]'s, the same resolution the commands
//! use, so the check and a failing command name the same thing. A finding is a
//! warning with remedy text and no fix action: the remedy is a package
//! install, which `ah` does not perform.
//!
//! Read-only: the only process it starts is the loader listing (`ldd`).

use ah_core::automation_host::{AutomationHostDiagnosis, AutomationHostProblem};
use async_trait::async_trait;

use super::checks::{CheckReport, CheckStatus, Finding, HealthCheck, HealthContext, Severity};

/// The automation-host check (`--checks automation-host`).
pub struct AutomationHostCheck;

#[async_trait]
impl HealthCheck for AutomationHostCheck {
    fn id(&self) -> &'static str {
        "automation-host"
    }

    async fn run(&self, _ctx: &HealthContext) -> CheckReport {
        match tokio::task::spawn_blocking(ah_core::automation_host::diagnose).await {
            Ok(diagnosis) => report_for(&diagnosis),
            Err(error) => CheckReport {
                id: "automation-host",
                status: CheckStatus::Unknown,
                section: Some(serde_json::json!({ "error": error.to_string() })),
                findings: Vec::new(),
            },
        }
    }
}

/// The finding for one problem: its stable id, its summary, and the remedy as
/// the detail.
pub(crate) fn finding_for(problem: &AutomationHostProblem) -> Finding {
    Finding {
        id: problem.issue_id().to_string(),
        severity: Severity::Warning,
        summary: problem.summary(),
        detail: Some(problem.remedy()),
        fix: None,
    }
}

/// The check's report: `ok` with no findings when the host can start,
/// `warning` with one finding per problem otherwise. The section names the
/// app that was found (or `null`) and the issue ids.
pub(crate) fn report_for(diagnosis: &AutomationHostDiagnosis) -> CheckReport {
    let findings: Vec<Finding> = diagnosis.problems.iter().map(finding_for).collect();
    CheckReport {
        id: "automation-host",
        status: if findings.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        section: Some(serde_json::json!({
            "app": diagnosis.app.as_ref().map(|path| path.display().to_string()),
            "problems": diagnosis.problems.iter().map(AutomationHostProblem::issue_id).collect::<Vec<_>>(),
        })),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_host_that_can_start_is_ok_without_findings() {
        let report = report_for(&AutomationHostDiagnosis {
            app: Some(PathBuf::from("/x/agent-harbor-gui")),
            problems: Vec::new(),
        });
        assert_eq!(report.status, CheckStatus::Ok);
        assert!(report.findings.is_empty());
        assert_eq!(report.section.unwrap()["app"], "/x/agent-harbor-gui");
    }

    /// Both problems of a headless host with a broken install are listed,
    /// each as a warning naming what is missing.
    #[test]
    fn each_problem_is_a_warning_finding() {
        let report = report_for(&AutomationHostDiagnosis {
            app: None,
            problems: vec![
                AutomationHostProblem::LibrariesMissing {
                    binary: PathBuf::from("/x/agent-harbor-gui"),
                    sonames: vec!["libgtk-3.so.0".to_string()],
                },
                AutomationHostProblem::SwayMissing,
            ],
        });
        assert_eq!(report.status, CheckStatus::Warning);
        let ids: Vec<&str> = report.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "automation-host.library-missing",
                "automation-host.sway-missing"
            ]
        );
        assert!(report.findings[0].summary.contains("libgtk-3.so.0"));
        assert!(report.findings[1].summary.contains("`sway`"));
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.severity == Severity::Warning && f.fix.is_none())
        );
    }
}
