// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `inbox` check of the registry (`specs/CLI/repo.md` § "Check registry
//! and issues"): how far the daemon has come building each session's
//! persisted wait state (`specs/Session-Activity-States.md` § The wait state
//! is kept per session, "Backfill"; milestone M16).
//!
//! Until the backfill has built a row for every session the daemon had before
//! it kept them, the inbox lists only the sessions whose wait is known, so a
//! partial inbox could look complete. The daemon's `GET /api/v1/inbox` says
//! how far it is (`backfill {done, total}`) and how many sessions are not
//! indexed yet (`unknown`); this check shows both as an `info` finding:
//! `inbox backfill: 4380/4612 sessions indexed, 232 not yet indexed`.
//!
//! It reads that one response, which reads rows only and never a session's
//! history, with a short timeout, and only from a daemon the PID file says is
//! running: it starts nothing, and a daemon that does not answer leaves the
//! check `unknown` without a finding.

use std::time::Duration;

use ah_rest_api_contract::InboxResponse;
use async_trait::async_trait;

use super::checks::{CheckReport, CheckStatus, Finding, HealthCheck, HealthContext, Severity};

/// How long the check waits for the daemon's inbox.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The inbox check (`--checks inbox`).
pub struct InboxCheck;

#[async_trait]
impl HealthCheck for InboxCheck {
    fn id(&self) -> &'static str {
        "inbox"
    }

    async fn run(&self, ctx: &HealthContext) -> CheckReport {
        if !ah_server::pidfile::daemon_instance_running(&ctx.pid_file) {
            // The daemon check reports a daemon that is not running.
            return report(CheckStatus::NotApplicable, Vec::new());
        }
        let read = async {
            let base_url = crate::rest_cli::discover_local_daemon_rest_base_url()?;
            let target = crate::rest_cli::RestTarget::from_base_url(
                &base_url,
                crate::rest_cli::resolve_auth(&crate::rest_cli::RestTargetArgs::default()),
            )?;
            Ok::<_, anyhow::Error>(target.rest_client().get_inbox().await?)
        };
        match tokio::time::timeout(READ_TIMEOUT, read).await {
            Ok(Ok(inbox)) => report_for(&inbox),
            Ok(Err(error)) => {
                tracing::debug!(error = %format!("{error:#}"), "health: the daemon's inbox could not be read");
                report(CheckStatus::Unknown, Vec::new())
            }
            Err(_) => {
                tracing::debug!("health: the daemon's inbox did not answer in time");
                report(CheckStatus::Unknown, Vec::new())
            }
        }
    }
}

fn report(status: CheckStatus, findings: Vec<Finding>) -> CheckReport {
    CheckReport {
        id: "inbox",
        status,
        section: None,
        findings,
    }
}

/// The line `ah health` shows for an inbox: the backfill's progress while it
/// runs, else how many sessions are not indexed when any are; `None` when
/// every session's wait is known (or the server keeps no wait state).
pub(crate) fn backfill_line(inbox: &InboxResponse) -> Option<String> {
    match (&inbox.backfill, inbox.unknown) {
        (Some(backfill), 0) => Some(format!(
            "inbox backfill: {}/{} sessions indexed",
            backfill.done, backfill.total
        )),
        (Some(backfill), unknown) => Some(format!(
            "inbox backfill: {}/{} sessions indexed, {unknown} not yet indexed",
            backfill.done, backfill.total
        )),
        (None, 0) => None,
        (None, unknown) => Some(format!("inbox: {unknown} sessions not yet indexed")),
    }
}

/// The check's report of `inbox`: `ok`, with an `info` finding carrying
/// [`backfill_line`] while the wait state is incomplete. An incomplete
/// backfill is progress, not a fault: it changes no status.
pub(crate) fn report_for(inbox: &InboxResponse) -> CheckReport {
    let findings = backfill_line(inbox)
        .map(|line| Finding {
            id: "inbox.backfill-in-progress".to_string(),
            severity: Severity::Info,
            summary: line,
            detail: Some(
                "The inbox lists only the sessions whose wait is known; the daemon builds \
                 the others' in the background."
                    .to_string(),
            ),
            fix: None,
        })
        .into_iter()
        .collect();
    report(CheckStatus::Ok, findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inbox(backfill: Option<(u64, u64)>, unknown: u64) -> InboxResponse {
        InboxResponse {
            items: Vec::new(),
            generated_at: chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
            next_change_at: None,
            degraded: Vec::new(),
            backfill: backfill
                .map(|(done, total)| ah_rest_api_contract::InboxBackfill { done, total }),
            unknown,
            cursor: None,
        }
    }

    /// M16: `ah health` shows the backfill's progress and the sessions not
    /// indexed yet as one `info` line, and nothing once every session's wait
    /// is known; the check's status stays `ok` throughout.
    #[test]
    fn the_inbox_check_shows_the_backfill_progress_line() {
        let running = report_for(&inbox(Some((4380, 4612)), 232));
        assert_eq!(running.status, CheckStatus::Ok);
        assert_eq!(running.findings.len(), 1);
        assert_eq!(running.findings[0].id, "inbox.backfill-in-progress");
        assert_eq!(running.findings[0].severity, Severity::Info);
        assert_eq!(
            running.findings[0].summary,
            "inbox backfill: 4380/4612 sessions indexed, 232 not yet indexed"
        );

        assert_eq!(
            backfill_line(&inbox(Some((10, 12)), 0)).as_deref(),
            Some("inbox backfill: 10/12 sessions indexed"),
            "rows of an older fold version are being refolded: none unknown"
        );
        assert_eq!(
            backfill_line(&inbox(None, 3)).as_deref(),
            Some("inbox: 3 sessions not yet indexed"),
            "a live event started rows the backfill has not completed yet"
        );

        let done = report_for(&inbox(None, 0));
        assert_eq!(done.status, CheckStatus::Ok);
        assert!(
            done.findings.is_empty(),
            "a complete wait state says nothing"
        );
    }
}
