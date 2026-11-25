// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `snapshot-daemon` check of the registry (`specs/CLI/repo.md` § "Check
//! registry and issues", "Snapshot daemon replacement"; milestone IS-M6).
//!
//! The privileged snapshot daemon keeps the state of a replacement it has not
//! made yet beside its socket, in `/run/agentharborfsd/replacement-status.json`
//! (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec", "Deadline").
//! A `pending` replacement is information; an `overdue` or `failed` one is a
//! failing check, because the host keeps running an old privileged binary.
//!
//! Read-only: it reads that one file and connects to nothing, so a wedged
//! daemon cannot hang it. There is no fix action: the step that forces the
//! replacement (`rc-service ah-fs-snapshots-daemon restart`) stops the live
//! work that holds it, which is the operator's decision.

use std::path::Path;

use async_trait::async_trait;

use super::checks::{CheckReport, CheckStatus, Finding, HealthCheck, HealthContext};
// Only the Linux findings (the system daemon runs only there) name a severity.
#[cfg(target_os = "linux")]
use super::checks::Severity;

/// The directory of the system snapshot daemon's socket under the services.
pub(crate) const SOCKET_DIR: &str = "/run/agentharborfsd";

/// The command that forces a replacement, stopping the live work (named
/// only by the Linux findings).
#[cfg(target_os = "linux")]
const FORCE_STEP: &str = "sudo rc-service ah-fs-snapshots-daemon restart";

/// The snapshot-daemon check (`--checks snapshot-daemon`).
pub struct SnapshotDaemonCheck;

#[async_trait]
impl HealthCheck for SnapshotDaemonCheck {
    fn id(&self) -> &'static str {
        "snapshot-daemon"
    }

    async fn run(&self, _ctx: &HealthContext) -> CheckReport {
        report_at(Path::new(SOCKET_DIR))
    }
}

fn report(status: CheckStatus, section: serde_json::Value, findings: Vec<Finding>) -> CheckReport {
    CheckReport {
        id: "snapshot-daemon",
        status,
        section: Some(section),
        findings,
    }
}

/// The check's report for the daemon whose socket directory is `socket_dir`.
#[cfg(target_os = "linux")]
pub(crate) fn report_at(socket_dir: &Path) -> CheckReport {
    use ah_fs_snapshots_daemon::replacement::{ReplacementStatus, STATUS_FILE_NAME};

    if !socket_dir.is_dir() {
        return report(
            CheckStatus::NotApplicable,
            serde_json::json!({ "state": null }),
            Vec::new(),
        );
    }
    let path = socket_dir.join(STATUS_FILE_NAME);
    match ReplacementStatus::read(&path) {
        Ok(None) => report(
            CheckStatus::Ok,
            serde_json::json!({ "state": null }),
            Vec::new(),
        ),
        Ok(Some(status)) => report_for_status(&status),
        Err(error) => report(
            CheckStatus::Unknown,
            serde_json::json!({ "error": format!("{}: {error}", path.display()) }),
            Vec::new(),
        ),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn report_at(_socket_dir: &Path) -> CheckReport {
    report(
        CheckStatus::NotApplicable,
        serde_json::json!({ "state": null }),
        Vec::new(),
    )
}

/// The report for a kept replacement state: `pending` is an info finding
/// and leaves the check `ok`; `overdue` and `failed` are error findings and
/// fail it.
#[cfg(target_os = "linux")]
pub(crate) fn report_for_status(
    status: &ah_fs_snapshots_daemon::replacement::ReplacementStatus,
) -> CheckReport {
    use ah_fs_snapshots_daemon::replacement::ReplacementState;

    let versions = match &status.activated_version {
        Some(activated) => format!("{}, activated: {activated}", status.version),
        None => status.version.clone(),
    };
    let live_work = if status.live_work_text.is_empty() {
        "no live work recorded".to_string()
    } else {
        status.live_work_text.clone()
    };
    let waited = format!(
        "Held by: {live_work}; waited {} against a deadline of {}.",
        hours(status.waited_secs),
        hours(status.deadline_secs)
    );
    let (id, severity, check_status, summary, detail) = match status.state {
        ReplacementState::Pending => (
            "snapshot-daemon.replacement-pending",
            Severity::Info,
            CheckStatus::Ok,
            format!(
                "The snapshot daemon will replace itself with the activated version once its live work ends (running {versions})."
            ),
            format!("{waited}\nTo replace it now, stopping that work: {FORCE_STEP}"),
        ),
        ReplacementState::Overdue => (
            "snapshot-daemon.replacement-overdue",
            Severity::Error,
            CheckStatus::Failed,
            format!(
                "The snapshot daemon's replacement is overdue: it still runs its old binary (running {versions})."
            ),
            format!(
                "{waited}\nIt replaces itself once that work ends. To replace it now, stopping that work: {FORCE_STEP}"
            ),
        ),
        ReplacementState::Failed => (
            "snapshot-daemon.replacement-failed",
            Severity::Error,
            CheckStatus::Failed,
            format!(
                "The snapshot daemon's replacement failed: it still runs its old binary (running {versions})."
            ),
            format!(
                "Reason: {}\nThe next upgrade request retries; to replace it now: {FORCE_STEP}",
                status.reason.as_deref().unwrap_or("not recorded; see the daemon's log")
            ),
        ),
    };
    report(
        check_status,
        serde_json::json!({
            "state": status.state.as_str(),
            "version": status.version,
            "activatedVersion": status.activated_version,
            "waitedSecs": status.waited_secs,
            "deadlineSecs": status.deadline_secs,
            "liveWork": status.live_work,
        }),
        vec![Finding {
            id: id.to_string(),
            severity,
            summary,
            detail: Some(detail),
            fix: None,
        }],
    )
}

/// `N h` for whole hours of at least one, else `N s`.
#[cfg(target_os = "linux")]
fn hours(secs: u64) -> String {
    if secs >= 3600 && secs.is_multiple_of(3600) {
        format!("{} h", secs / 3600)
    } else if secs >= 3600 {
        format!("{:.1} h", secs as f64 / 3600.0)
    } else {
        format!("{secs} s")
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ah_fs_snapshots_daemon::replacement::{
        LiveWork, ReplacementState, ReplacementStatus, STATUS_FILE_NAME, write_status,
    };

    fn status(state: ReplacementState) -> ReplacementStatus {
        ReplacementStatus {
            state,
            version: "0.7.0".to_string(),
            activated_version: Some("ah-fs-snapshots-daemon 0.7.1".to_string()),
            requested_at_unix: 1,
            updated_at_unix: 2,
            waited_secs: 90_000,
            deadline_secs: 86_400,
            live_work: vec![LiveWork::new("AgentHarborFS FUSE mount host", 2)],
            live_work_text: "AgentHarborFS FUSE mount host (2)".to_string(),
            reason: (state == ReplacementState::Failed)
                .then(|| "execve failed: ENOENT".to_string()),
        }
    }

    #[test]
    fn no_socket_directory_is_not_applicable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let report = report_at(&temp.path().join("absent"));
        assert_eq!(report.status, CheckStatus::NotApplicable);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn no_state_file_is_ok() {
        let temp = tempfile::tempdir().expect("tempdir");
        let report = report_at(temp.path());
        assert_eq!(report.status, CheckStatus::Ok);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn a_pending_replacement_is_information() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_status(
            &temp.path().join(STATUS_FILE_NAME),
            &status(ReplacementState::Pending),
        )
        .expect("write");
        let report = report_at(temp.path());
        assert_eq!(report.status, CheckStatus::Ok);
        assert_eq!(report.findings.len(), 1);
        let finding = &report.findings[0];
        assert_eq!(finding.id, "snapshot-daemon.replacement-pending");
        assert_eq!(finding.severity, Severity::Info);
        assert!(finding.summary.contains("0.7.0"), "{}", finding.summary);
        assert!(finding.summary.contains("0.7.1"), "{}", finding.summary);
    }

    #[test]
    fn an_overdue_or_failed_replacement_fails_the_check() {
        for (state, id) in [
            (
                ReplacementState::Overdue,
                "snapshot-daemon.replacement-overdue",
            ),
            (
                ReplacementState::Failed,
                "snapshot-daemon.replacement-failed",
            ),
        ] {
            let report = report_for_status(&status(state));
            assert_eq!(report.status, CheckStatus::Failed, "{state:?}");
            let finding = &report.findings[0];
            assert_eq!(finding.id, id);
            assert_eq!(finding.severity, Severity::Error);
            assert!(
                finding.fix.is_none(),
                "forcing it is the operator's decision"
            );
            let detail = finding.detail.as_deref().unwrap_or_default();
            assert!(detail.contains(FORCE_STEP), "{detail}");
            if state == ReplacementState::Overdue {
                assert!(
                    detail.contains("AgentHarborFS FUSE mount host (2)"),
                    "{detail}"
                );
                assert!(
                    detail.contains("waited 25 h against a deadline of 24 h"),
                    "{detail}"
                );
            } else {
                assert!(detail.contains("execve failed: ENOENT"), "{detail}");
            }
        }
    }

    #[test]
    fn an_unreadable_state_file_is_unknown() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join(STATUS_FILE_NAME), "garbage").expect("write");
        let report = report_at(temp.path());
        assert_eq!(report.status, CheckStatus::Unknown);
        assert!(report.findings.is_empty());
    }
}
