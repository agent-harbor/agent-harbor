// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah health fix-daemon` (GA8, decision D4; `specs/CLI/repo.md` § "ah health
//! fix-daemon").
//!
//! It replaces a daemon of another build with one started from this build (on
//! macOS through launchd, `crate::daemon::launchd_start`). A running daemon is
//! stopped only after the operator agreed (`[y/N]`, or `--yes`), because it may
//! be running tasks; the stop is SIGTERM, the daemon's graceful shutdown. A
//! daemon that is stopped is started without a question, as the usual
//! auto-start does.
//!
//! Not yet built (recorded in the GA8 milestone): the hand-over of
//! `Daemon-Hot-Upgrades.md` for a restart, which would let a running daemon
//! finish its tasks first; the restart is the stop-then-start of this module.
//! On macOS a daemon of this build that launchd did not start is handed over
//! to a successor launchd starts (DMI-AREQ1 decision D6), through the same
//! hot-upgrade hand-over the desktop requests use, so its tasks are not
//! interrupted and no question is asked.

use serde::Serialize;

use super::grant_fix::{Change, ChangeOutcome, Mode, Operator, TerminalOperator, mode_for};
use super::grants::{DaemonBuild, GrantRead, GrantService};

/// The options of `ah health fix-daemon`.
#[derive(clap::Args, Debug, Clone)]
pub struct FixDaemonArgs {
    /// Explain the restart and change nothing
    #[arg(long, conflicts_with = "yes")]
    pub dry_run: bool,

    /// Emit the result as JSON (the explanations go to stderr)
    #[arg(long)]
    pub json: bool,

    /// Stop a running daemon without asking
    #[arg(long)]
    pub yes: bool,
}

/// The result of `ah health fix-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonFixReport {
    pub action: &'static str,
    /// `stopped`, `current`, `other`, or `not-applicable` (no desktop grant
    /// daemon on this platform).
    pub before: &'static str,
    /// `already-current`, `restarted`, `started`, `needs-user-action`,
    /// `failed`, or `not-applicable`.
    pub outcome: &'static str,
    pub changes: Vec<Change>,
    pub next_steps: Vec<String>,
}

impl DaemonFixReport {
    /// `0` when the daemon is now this build and answers (or already was), or
    /// the fix does not apply on this platform; `1` otherwise.
    pub fn exit_code(&self) -> i32 {
        match self.outcome {
            "already-current" | "restarted" | "started" | "not-applicable" => 0,
            _ => 1,
        }
    }
}

/// Run the fix against `service`.
pub async fn run_fix_daemon(
    service: &dyn GrantService,
    mode: Mode,
    yes: bool,
    operator: &mut dyn Operator,
) -> DaemonFixReport {
    // No desktop grant daemon exists on Linux and Windows: the fix is not
    // applicable there and exits 0 without touching any daemon, as the other
    // fix actions do.
    if !service.applicable() {
        operator.say(
            "The Agent Harbor daemon's desktop grants need no fix on this platform; nothing to do.",
        );
        return DaemonFixReport {
            action: "fix-daemon",
            before: "not-applicable",
            outcome: "not-applicable",
            changes: Vec::new(),
            next_steps: Vec::new(),
        };
    }
    let build = service.daemon_build().await;
    let read = service.read().await;
    let answers = matches!(read, GrantRead::Snapshot(_));
    let outside_launchd = build != DaemonBuild::Stopped && service.started_outside_launchd().await;
    let before = match build {
        DaemonBuild::Stopped => "stopped",
        DaemonBuild::Current => "current",
        DaemonBuild::Other(_) => "other",
    };
    let mut report = DaemonFixReport {
        action: "fix-daemon",
        before,
        outcome: "needs-user-action",
        changes: Vec::new(),
        next_steps: Vec::new(),
    };

    if build == DaemonBuild::Current && answers && !outside_launchd {
        report.outcome = "already-current";
        operator.say("The Agent Harbor daemon is this build and answers; nothing to do.");
        return report;
    }

    let running = build != DaemonBuild::Stopped;
    if mode == Mode::Explain {
        report.changes.push(Change::new(
            "restart-daemon",
            ChangeOutcome::Skipped,
            Some(
                "no restart: this is a dry run, or there is no terminal without --yes".to_string(),
            ),
        ));
        report.next_steps =
            vec!["Run `ah health fix-daemon` in a terminal, or with --yes.".to_string()];
        operator.say("No change is made (dry run, or no terminal). The fix would restart the Agent Harbor daemon from this build.");
        return report;
    }

    if build == DaemonBuild::Current && outside_launchd {
        match service.hand_over_to_launchd().await {
            Ok(()) => {
                report.outcome = "restarted";
                report.changes.push(Change::new(
                    "restart-daemon",
                    ChangeOutcome::Done,
                    Some("handed over to a daemon launchd started".to_string()),
                ));
                operator.say("The Agent Harbor daemon was handed over to one launchd started.");
            }
            Err(error) => {
                report.outcome = "failed";
                report.changes.push(Change::new(
                    "restart-daemon",
                    ChangeOutcome::Failed,
                    Some(format!("the hand-over to launchd failed: {error}")),
                ));
                report.next_steps = vec![
                    "Run `ah server autostart status`, then `ah health fix-daemon` again."
                        .to_string(),
                ];
                operator.say(&format!("The hand-over to launchd failed: {error}"));
            }
        }
        return report;
    }

    if running && !yes {
        let question = "Stop the running Agent Harbor daemon and start it from this build? Tasks it runs are interrupted. [y/N] ";
        if !operator.confirm(question) {
            report
                .changes
                .push(Change::new("restart-daemon", ChangeOutcome::Declined, None));
            report.next_steps =
                vec!["Run `ah health fix-daemon` again when no task needs the daemon.".to_string()];
            operator.say("Nothing was changed.");
            return report;
        }
    }

    if running {
        if let Err(error) = service.stop_daemon().await {
            report.changes.push(Change::new(
                "restart-daemon",
                ChangeOutcome::Failed,
                Some(format!("the daemon could not be stopped: {error}")),
            ));
            report.outcome = "failed";
            operator.say(&format!("The daemon could not be stopped: {error}"));
            return report;
        }
    }
    if let Err(error) = service.start_daemon().await {
        report.changes.push(Change::new(
            "restart-daemon",
            ChangeOutcome::Failed,
            Some(format!("the daemon could not be started: {error}")),
        ));
        report.outcome = "failed";
        operator.say(&format!("The daemon could not be started: {error}"));
        return report;
    }

    let after = service.read().await;
    match after {
        GrantRead::Snapshot(_) => {
            report.outcome = if running { "restarted" } else { "started" };
            report.changes.push(Change::new("restart-daemon", ChangeOutcome::Done, None));
            operator.say("The Agent Harbor daemon now runs from this build.");
        }
        _ => {
            report.changes.push(Change::new(
                "restart-daemon",
                ChangeOutcome::Failed,
                Some("the daemon started but does not answer its grant status".to_string()),
            ));
            report.outcome = "failed";
            report.next_steps =
                vec!["Run `ah daemon status`, then `ah health` for details.".to_string()];
            operator.say("The daemon started, but it does not answer.");
        }
    }
    report
}

/// `ah health fix-daemon`: runs the fix and prints its report. Returns the
/// exit status.
///
/// # Errors
/// The JSON report cannot be encoded.
pub async fn run_command(args: &FixDaemonArgs) -> anyhow::Result<i32> {
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    let control_sock = crate::daemon::resolve_control_socket_path(None);
    let service = super::grants::grant_service_for_process(&pid_file, &control_sock);
    let mut operator = TerminalOperator {
        to_stderr: args.json,
    };
    let report = run_fix_daemon(
        service.as_ref(),
        mode_for(args.dry_run, args.yes),
        args.yes,
        &mut operator,
    )
    .await;
    if args.json {
        #[allow(clippy::disallowed_methods)] // JSON output on stdout by design
        {
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(report.exit_code())
}
