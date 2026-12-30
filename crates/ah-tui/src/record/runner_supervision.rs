// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner side of Agent Session Supervision §3.3: the flags through which
//! the daemon that starts a runner hands it its execution epoch and the
//! `[supervision]` settings it resolved, and the small pieces both recorder
//! paths (the native one and the headless passthrough one) share to make the
//! runner's reports: its spool and its heartbeat task.
//!
//! The flags are a daemon-to-runner hand-off, not user-facing options: the
//! keys they carry are declared in `specs/Configuration.md`
//! § "`[supervision]` Section", where a user sets them.

use std::path::{Path, PathBuf};

use ah_domain_types::session_supervision::RunnerReport;
use ah_session_supervision::runner_reports::{RunnerReportSpool, RunnerReporter};
use ah_session_supervision::runner_settings::RunnerSupervisionSettings;
use tracing::warn;

/// The supervision flags of `ah agent record` (Agent Session Supervision
/// §3.3). The daemon passes them when it starts a runner for a supervised
/// launch; a runner started without them reports no epoch, and no daemon
/// stores its reports.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct RunnerSupervisionArgs {
    /// The execution epoch of the supervised launch this runner serves, from
    /// the launch fence the daemon consumed: what its heartbeats and end
    /// record report.
    #[arg(long = "execution-epoch", value_name = "EPOCH", hide = true)]
    pub execution_epoch: Option<u64>,

    /// The execution id of the supervised launch's allocation, written to
    /// the runner manifest beside the epoch (Agent Session Supervision §4
    /// step 3: a daemon that restarts validates the runner against it).
    #[arg(long = "execution-id", value_name = "ID", hide = true)]
    pub execution_id: Option<String>,

    /// The launching daemon's stable task-manager socket, whose path does
    /// not depend on the daemon's process: the control link reconnects to it
    /// once the socket it was handed no longer answers (Agent Session
    /// Supervision §4, operator decision 2026-12-06, requirement 2).
    #[arg(long = "daemon-socket", value_name = "PATH", hide = true)]
    pub daemon_socket: Option<PathBuf>,

    /// Spool the runner's reports to disk while no daemon takes them
    /// (`supervision.report-spool`).
    #[arg(long = "report-spool", hide = true)]
    pub report_spool: bool,

    /// The report spool's size cap in bytes
    /// (`supervision.report-spool-max-bytes`).
    #[arg(long = "report-spool-max-bytes", value_name = "BYTES", hide = true)]
    pub report_spool_max_bytes: Option<u64>,

    /// The report spool's directory (`supervision.report-spool-dir`; default:
    /// beside the runner manifest).
    #[arg(long = "report-spool-dir", value_name = "PATH", hide = true)]
    pub report_spool_dir: Option<PathBuf>,

    /// How often the runner sends its daemon a heartbeat
    /// (`supervision.heartbeat-interval`, a duration; default `5s`).
    #[arg(long = "heartbeat-interval", value_name = "DURATION", hide = true)]
    pub heartbeat_interval: Option<String>,
}

impl RunnerSupervisionArgs {
    /// Whether this runner serves a supervised launch: the daemon's launch
    /// handed it an execution epoch, which it takes from the launch fence of
    /// the session's managed obligation (Agent Session Supervision §3.1 rule
    /// 4, §3.3). Its agent's exit with status 0 is then a wait for the
    /// manager, not a completion (SS-15).
    ///
    /// A runner without an epoch cannot tell: it was not started through a
    /// supervised launch that hands one (§3.3), which includes a managed
    /// launch on a platform that withholds the epoch until it can verify the
    /// runner's identity (macOS and Windows, milestones M4m and M4w).
    pub(crate) fn serves_supervised_launch(&self) -> bool {
        self.execution_epoch.is_some()
    }

    /// The address the control link of a runner serving a supervised launch
    /// reconnects to once the socket it was handed (its daemon's task
    /// executor's, gone with that daemon's process) no longer answers: the
    /// daemon's stable task-manager socket the launch passed as
    /// `--daemon-socket` (`RecorderControlLink::spawn_supervised`). Empty for
    /// any other runner, and for a supervised one given no address.
    pub(crate) fn daemon_sockets(&self) -> Vec<PathBuf> {
        if self.serves_supervised_launch() {
            self.daemon_socket.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    /// Where native-session discovery asks the daemon to watch for it
    /// (`specs/AHR-Event-Fusion.md` § "Discovery wakeups through the
    /// daemon"): the addresses of the control link of a recorder handed the
    /// task-manager socket `handed`. None without a daemon.
    pub(crate) fn native_watch_sockets(&self, handed: Option<&str>) -> Vec<PathBuf> {
        handed.map_or_else(Vec::new, |handed| {
            crate::recorder_control_link::daemon_addresses(
                Path::new(handed),
                &self.daemon_sockets(),
            )
        })
    }

    /// The settings these flags give (`ah_session_supervision::runner_settings`).
    /// A malformed flag is logged and its default kept.
    pub(crate) fn settings(&self) -> RunnerSupervisionSettings {
        let (settings, warnings) = RunnerSupervisionSettings::from_runner_flags(
            self.report_spool,
            self.report_spool_max_bytes,
            self.report_spool_dir.as_deref(),
            self.heartbeat_interval.as_deref(),
        );
        for warning in warnings {
            warn!(%warning, "a runner supervision flag was not used");
        }
        settings
    }
}

/// The runner's report spool, as `settings` configure it: none unless
/// `--report-spool`, in `--report-spool-dir` or else beside the runner
/// manifest.
pub(crate) fn report_spool(
    settings: &RunnerSupervisionSettings,
    manifest: Option<&Path>,
    session_id: &str,
) -> Option<RunnerReportSpool> {
    RunnerReportSpool::configured(settings, manifest, session_id)
}

/// Start the runner's heartbeats, every `--heartbeat-interval`, through
/// `send` until it reports that nothing carries them any more; none without a
/// reporter (no session cgroup, so nothing to report) or without a carrier.
pub(crate) fn start_heartbeats<S>(
    reporter: Option<RunnerReporter>,
    send: Option<S>,
) -> Option<tokio::task::JoinHandle<()>>
where
    S: Fn(RunnerReport) -> bool + Send + 'static,
{
    let (reporter, send) = reporter.zip(send)?;
    Some(crate::recorder_control_link::spawn_heartbeats(
        reporter, send,
    ))
}

/// Stop the heartbeats [`start_heartbeats`] started, once the agent's
/// execution has ended: the end record that follows replaces them.
pub(crate) async fn stop_heartbeats(heartbeats: Option<tokio::task::JoinHandle<()>>) {
    if let Some(heartbeats) = heartbeats {
        heartbeats.abort();
        let _ = heartbeats.await;
    }
}

/// The headless passthrough runner's report channel: its reports travel on
/// the control bridge's link ([`crate::passthrough_control_bridge::BridgeReports`]),
/// and nothing carries them without a bridge.
pub(crate) struct BridgeReportChannel {
    sender: tokio::sync::mpsc::UnboundedSender<RunnerReport>,
    receiver: Option<tokio::sync::mpsc::UnboundedReceiver<RunnerReport>>,
}

impl BridgeReportChannel {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Self {
            sender,
            receiver: Some(receiver),
        }
    }

    /// The bridge's end of the channel, with the runner's spool; given once.
    pub(crate) fn bridge_end(
        &mut self,
        settings: &RunnerSupervisionSettings,
        manifest: Option<&Path>,
        session_id: &str,
        daemon_sockets: Vec<PathBuf>,
    ) -> Option<crate::passthrough_control_bridge::BridgeReports> {
        let reports = self.receiver.take()?;
        Some(crate::passthrough_control_bridge::BridgeReports {
            spool: report_spool(settings, manifest, session_id),
            reports,
            daemon_sockets,
        })
    }

    /// The runner's end: a sender when a bridge took the other end, none
    /// otherwise, and the heartbeats `reporter` makes on it (none without a
    /// sender). Dropping the last sender lets the bridge close its link.
    pub(crate) fn runner_end(
        self,
        reporter: Option<RunnerReporter>,
    ) -> (
        Option<tokio::sync::mpsc::UnboundedSender<RunnerReport>>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        let sender = self.receiver.is_none().then_some(self.sender);
        let heartbeats = start_heartbeats(
            reporter,
            sender.clone().map(|sender| move |report| sender.send(report).is_ok()),
        );
        (sender, heartbeats)
    }
}

/// The end of a headless passthrough execution (or its hand-over), once the
/// agent's exit is recorded: stop the heartbeats and send the end record on
/// `sender` while the bridge's link still runs. Without a sender nothing
/// carries a report, and the end is observed when the containment is
/// dropped, as before.
pub(crate) async fn end_passthrough(
    containment: &mut super::session_containment::RunnerContainment,
    heartbeats: Option<tokio::task::JoinHandle<()>>,
    sender: Option<tokio::sync::mpsc::UnboundedSender<RunnerReport>>,
) {
    stop_heartbeats(heartbeats).await;
    if let Some(sender) = sender {
        if let Some(report) = containment.finish_and_report() {
            let _ = sender.send(report);
        }
    }
}
