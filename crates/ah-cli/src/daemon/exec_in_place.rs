// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon runtime's side of the in-place hand-over
//! (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", operator
//! decision 2026-11-20; mechanism in `ah_server::exec_handover`).
//!
//! The runtime ([`super::runtime`]) uses this module to
//!
//! * take the listening sockets an in-place exec passed it, by role, instead
//!   of binding them afresh ([`adopt_ipc_listener`], [`adopt_tcp_listener`]),
//!   and record every listening socket it owns so the next exec passes it
//!   ([`register_listener`]);
//! * wait for an exec request ([`ExecRequests`]): the coordinator writes it
//!   and signals; the daemon takes it, checks the target (on macOS: an
//!   in-place update of its own bundle binary that runs), records the request
//!   accepted, and drains ([`drain_in_flight`]);
//! * exec at the end of its shutdown sequence ([`exec_in_place`]), keeping its
//!   sockets and PID file, which the next image serves.
//!
//! Only the per-user daemon (`ah server start --no-access-point-loop` without
//! a fleet listener) takes exec requests: it owns no listener this module
//! does not pass. Off Unix nothing here does anything.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Seconds the daemon waits for in-flight requests before an in-place exec
/// (default [`DEFAULT_EXEC_DRAIN_TIMEOUT`]).
pub(crate) const EXEC_DRAIN_TIMEOUT_ENV: &str = "AH_DAEMON_EXEC_DRAIN_TIMEOUT_SECS";

/// Default of [`EXEC_DRAIN_TIMEOUT_ENV`]: well inside the shutdown watchdog's
/// deadline (`super::shutdown::DEFAULT_SHUTDOWN_DEADLINE`), which also bounds
/// the rest of the shutdown sequence before the exec. Long-lived connections
/// (a recorder's, an event stream) do not end on their own; they are cut at
/// the exec and their clients reconnect to the next image.
pub(crate) const DEFAULT_EXEC_DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

#[cfg(unix)]
pub(crate) use ah_server::exec_handover::ListenerRole;

/// The roles of the daemon's listening sockets (`ah_server::exec_handover`
/// on Unix; nothing is passed elsewhere).
#[cfg(not(unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListenerRole {
    Control,
    Acp,
    TaskManager,
    Rest,
    Session,
}

/// Whether this image was started by an in-place exec (as the new build or,
/// after a failed hand-over, the previous one).
pub(crate) fn started_by_exec() -> bool {
    #[cfg(unix)]
    {
        ah_server::exec_handover::start_mode() != ah_server::exec_handover::StartMode::Fresh
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether this image is the new build of an in-place hand-over (not a
/// fallback or restart image, nor a fresh start).
pub(crate) fn started_as_new_build() -> bool {
    #[cfg(unix)]
    {
        ah_server::exec_handover::start_mode() == ah_server::exec_handover::StartMode::ExecTarget
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// The refusal of [`refuse_a_replica_sharing_its_database`].
pub(crate) const REPLICA_HAND_OVER_REFUSAL: &str =
    "a hub replica sharing its database upgrades by rolling restart, not in-place hand-over";

/// FHA-M8: the new build of an in-place hand-over refuses to start as a hub
/// replica that shares its database with peers (`AH_COORDINATION_MODE` is
/// `db-claimed`), so the previous build keeps serving
/// (`specs/Durable-Execution-State-and-HA.md` § FHA-AREQ4,
/// `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)"). A
/// replica upgrades by rolling restart: its peer keeps the hub available, and
/// the hand-over would defer this build's migrations, and with them the
/// start-up reconciliation whose scope is this replica's sessions, past the
/// point where the recording aggregator needs that scope.
///
/// Called before the start's first database open, lease or ownership claim.
/// The image's start error then runs the previous build in place
/// ([`fall_back_after_failed_start`]). Every other start is unaffected,
/// including a fallback or restart image of the same daemon. A value of the
/// variable that is not a mode is left to the start's own resolution of the
/// replica identity, which refuses it.
///
/// # Errors
/// This image is the new build of an in-place hand-over of a `db-claimed`
/// replica.
pub(crate) fn refuse_a_replica_sharing_its_database() -> anyhow::Result<()> {
    if !started_as_new_build() {
        return Ok(());
    }
    refuse_in_place_hand_over_in_mode(
        std::env::var(ah_local_db::coordination_mode::COORDINATION_MODE_ENV)
            .ok()
            .as_deref(),
    )
}

/// The decision of [`refuse_a_replica_sharing_its_database`] for the new
/// build of a hand-over, given the value of `AH_COORDINATION_MODE`.
fn refuse_in_place_hand_over_in_mode(mode: Option<&str>) -> anyhow::Result<()> {
    let shares_its_database = mode
        .and_then(|value| value.parse::<ah_local_db::coordination_mode::CoordinationMode>().ok())
        .is_some_and(|mode| mode.is_multi_replica());
    if shares_its_database {
        anyhow::bail!(
            "{REPLICA_HAND_OVER_REFUSAL} ({}=db-claimed)",
            ah_local_db::coordination_mode::COORDINATION_MODE_ENV
        );
    }
    Ok(())
}

/// The new build commits its hand-over (`ah_server::exec_handover::commit`):
/// from here no fallback runs the previous build.
pub(crate) fn commit() {
    #[cfg(unix)]
    ah_server::exec_handover::commit();
}

/// An exec request the daemon accepted.
pub(crate) struct ExecPlan {
    /// The request, with the identity of the target checked before the
    /// drain, which the exec compares again.
    #[cfg(unix)]
    accepted: ah_server::exec_handover::AcceptedExec,
}

impl ExecPlan {
    /// The build the daemon execs.
    pub(crate) fn target(&self) -> PathBuf {
        #[cfg(unix)]
        {
            self.accepted.request.target.clone()
        }
        #[cfg(not(unix))]
        {
            PathBuf::new()
        }
    }
}

/// The daemon's source of exec requests.
pub(crate) struct ExecRequests {
    #[cfg(unix)]
    signal: Option<tokio::signal::unix::Signal>,
    pid_file: PathBuf,
}

impl ExecRequests {
    /// Listen for exec requests when `enabled` (the per-user daemon on Unix);
    /// otherwise [`Self::next`] never resolves.
    ///
    /// # Errors
    /// The signal handler cannot be installed.
    pub(crate) fn install(enabled: bool, pid_file: &Path) -> anyhow::Result<Self> {
        #[cfg(unix)]
        {
            use anyhow::Context as _;
            use tokio::signal::unix::{SignalKind, signal};
            let signal = if enabled {
                Some(
                    signal(SignalKind::from_raw(
                        ah_server::exec_handover::EXEC_REQUEST_SIGNAL,
                    ))
                    .context("install the in-place hand-over signal handler")?,
                )
            } else {
                None
            };
            Ok(Self {
                signal,
                pid_file: pid_file.to_path_buf(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = enabled;
            Ok(Self {
                pid_file: pid_file.to_path_buf(),
            })
        }
    }

    /// The next request this daemon accepts. A request that is refused (the
    /// target is not one this daemon may exec, or does not run) is recorded
    /// as refused and the daemon keeps serving and waiting.
    pub(crate) async fn next(&mut self) -> ExecPlan {
        #[cfg(unix)]
        {
            let Some(signal) = self.signal.as_mut() else {
                return std::future::pending().await;
            };
            loop {
                if signal.recv().await.is_none() {
                    return std::future::pending().await;
                }
                let Some(request) = ah_server::exec_handover::take_exec_request(&self.pid_file)
                else {
                    continue;
                };
                let pid_file = self.pid_file.clone();
                let checked = request.clone();
                // The target's `--version` run blocks; keep it off the runtime.
                let decision = tokio::task::spawn_blocking(move || {
                    ah_server::exec_handover::accept_or_refuse(&pid_file, &checked)
                })
                .await
                .unwrap_or_else(|error| Err(format!("the check of the target failed: {error}")));
                match decision {
                    Ok(accepted) => {
                        tracing::info!(
                            target = %request.target.display(),
                            "accepted an in-place hand-over: draining, then exec'ing the new build"
                        );
                        return ExecPlan { accepted };
                    }
                    Err(reason) => tracing::warn!(
                        target = %request.target.display(),
                        reason,
                        "refused an in-place hand-over; serving on"
                    ),
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &self.pid_file;
            std::future::pending().await
        }
    }
}

/// Log what the early startup hook found (`ah_server::exec_handover::startup`,
/// run by `main` before anything else).
pub(crate) fn log_startup() {
    #[cfg(unix)]
    if let Some(report) = ah_server::exec_handover::startup_report() {
        if report.mode != ah_server::exec_handover::StartMode::Fresh || !report.notes.is_empty() {
            tracing::info!(
                mode = ?report.mode,
                request_id = ?report.request_id,
                adopted = ?report.adopted,
                inherited_fds = ?report.inherited_fds,
                notes = ?report.notes,
                "in-place hand-over: how this daemon image started"
            );
        }
    }
}

/// Whether the exec that started this image passed a socket of `role` bound
/// at `path` (as the socket itself says): one bound elsewhere is never taken
/// for `path` ([`adopt_ipc_listener`]), so `path` is cleaned and bound afresh.
pub(crate) fn adopted(role: ListenerRole, path: &Path) -> bool {
    #[cfg(unix)]
    {
        ah_server::exec_handover::adopted_listener_at(role, path)
    }
    #[cfg(not(unix))]
    {
        let _ = (role, path);
        false
    }
}

/// The Unix listening socket of `role` bound at `path` the exec passed, as a
/// listener. A passed socket of the role bound elsewhere is not taken: an
/// image that predates `$AH_HOME/run/` passes its task-manager socket at
/// `$AH_HOME/task-manager.sock`, which must not become the `run/` socket
/// (`specs/Auto-Daemonization.md` AD-AREQ10).
#[cfg(unix)]
pub(crate) fn adopt_ipc_listener(role: ListenerRole, path: &Path) -> Option<ah_ipc::IpcListener> {
    let fd = ah_server::exec_handover::take_listener(role, Some(path))?;
    match ah_ipc::IpcListener::from_std_unix(std::os::unix::net::UnixListener::from(fd)) {
        Ok(listener) => {
            tracing::info!(
                ?role,
                "adopted the listening socket the in-place exec passed"
            );
            Some(listener)
        }
        Err(error) => {
            tracing::warn!(?role, %error, "could not adopt a passed socket; binding afresh");
            None
        }
    }
}

/// The TCP listening socket of `role` the exec passed, when it is bound to
/// `host` (and to `port`, when one is required).
#[cfg(unix)]
pub(crate) fn adopt_tcp_listener(
    role: ListenerRole,
    host: std::net::IpAddr,
    port: Option<u16>,
) -> Option<tokio::net::TcpListener> {
    let fd = ah_server::exec_handover::take_listener(role, None)?;
    let listener = std::net::TcpListener::from(fd);
    let address = listener.local_addr().ok()?;
    if address.ip() != host || port.is_some_and(|port| port != 0 && port != address.port()) {
        tracing::info!(?role, %address, "the passed socket is bound elsewhere; binding afresh");
        return None;
    }
    listener.set_nonblocking(true).ok()?;
    match tokio::net::TcpListener::from_std(listener) {
        Ok(listener) => {
            tracing::info!(?role, %address, "adopted the listening socket the in-place exec passed");
            Some(listener)
        }
        Err(error) => {
            tracing::warn!(?role, %error, "could not adopt a passed socket; binding afresh");
            None
        }
    }
}

/// The Unix listening socket of `role` the exec passed (never, off Unix).
#[cfg(not(unix))]
pub(crate) fn adopt_ipc_listener(_role: ListenerRole, _path: &Path) -> Option<ah_ipc::IpcListener> {
    None
}

/// The TCP listening socket of `role` the exec passed (never, off Unix).
#[cfg(not(unix))]
pub(crate) fn adopt_tcp_listener(
    _role: ListenerRole,
    _host: std::net::IpAddr,
    _port: Option<u16>,
) -> Option<tokio::net::TcpListener> {
    None
}

/// Nothing is passed across an exec off Unix.
#[cfg(not(unix))]
pub(crate) fn register_listener<T>(_role: ListenerRole, _listener: &T) {}

/// Record a listening socket of this daemon, so an in-place exec passes it.
#[cfg(unix)]
pub(crate) fn register_listener(role: ListenerRole, listener: &impl std::os::fd::AsFd) {
    if let Err(error) = ah_server::exec_handover::register_listener(role, listener.as_fd()) {
        tracing::warn!(
            ?role,
            %error,
            "could not keep the listening socket for an in-place hand-over"
        );
    }
}

/// Close the duplicates [`register_listener`] kept, when this daemon stops
/// without an in-place exec (`ah_server::exec_handover::release_listeners`).
#[cfg(unix)]
pub(crate) fn release_listeners() {
    ah_server::exec_handover::release_listeners();
}

/// Nothing is kept for an exec off Unix.
#[cfg(not(unix))]
pub(crate) fn release_listeners() {}

/// Test hook of the image started as the new build
/// (`ah_server::exec_handover::test_fault_before_ready`).
///
/// # Errors
/// The injected start failure.
pub(crate) fn test_fault_before_ready() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        ah_server::exec_handover::test_fault_before_ready()
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

/// This image is ready: the hand-over that started it (if any) is done.
pub(crate) fn mark_ready() {
    #[cfg(unix)]
    ah_server::exec_handover::mark_ready();
}

/// This image's start failed: when it is the new build of an in-place
/// hand-over, run the previous build in place instead (never returns then).
pub(crate) fn fall_back_after_failed_start(error: &anyhow::Error) {
    #[cfg(unix)]
    if ah_server::exec_handover::start_mode() == ah_server::exec_handover::StartMode::ExecTarget {
        tracing::error!(
            error = %format!("{error:#}"),
            "the new build failed to start; running the previous build in place"
        );
        let failed = ah_server::exec_handover::fall_back_now(&format!(
            "the new build failed to start: {error:#}"
        ));
        tracing::error!(%failed, "the previous build could not be run in place");
    }
    #[cfg(not(unix))]
    let _ = error;
}

/// Wait until no connection or request is in flight, or the drain budget
/// ([`EXEC_DRAIN_TIMEOUT_ENV`]) is spent.
pub(crate) async fn drain_in_flight(activity: &super::idle::DaemonActivity) {
    // A connection accepted just before the accept loops stopped counts only
    // once its request is read: "nothing in flight" must hold for a moment.
    const SETTLE: Duration = Duration::from_millis(250);
    let budget =
        super::handover::duration_secs_from_env(EXEC_DRAIN_TIMEOUT_ENV, DEFAULT_EXEC_DRAIN_TIMEOUT);
    let deadline = tokio::time::Instant::now() + budget;
    let mut idle_since: Option<tokio::time::Instant> = None;
    loop {
        let open = activity.in_flight();
        if open == 0 {
            let since = *idle_since.get_or_insert_with(tokio::time::Instant::now);
            if since.elapsed() >= SETTLE {
                tracing::info!("in-place hand-over: no request in flight");
                return;
            }
        } else {
            idle_since = None;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::info!(
                open,
                ?budget,
                "in-place hand-over: drain budget spent; the remaining connections are cut at the exec"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Stop accepting on every listening socket the daemon owns, without closing
/// one or cutting an accepted connection (`ah_server::exec_handover::stop_accepting`).
pub(crate) fn stop_accepting() {
    #[cfg(unix)]
    ah_server::exec_handover::stop_accepting();
}

/// Keep the sockets and the PID file for the next image.
pub(crate) fn retain_endpoints() {
    #[cfg(unix)]
    ah_server::exec_handover::retain_endpoints();
}

/// Whether this daemon keeps its endpoints for an in-place exec.
pub(crate) fn endpoints_retained() -> bool {
    #[cfg(unix)]
    {
        ah_server::exec_handover::endpoints_retained()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Exec the planned build in place. Returns only on failure (after the
/// previous build could not be run in place either).
pub(crate) fn exec_in_place(pid_file: &Path, plan: &ExecPlan) -> anyhow::Error {
    #[cfg(unix)]
    {
        let error = ah_server::exec_handover::exec_into(pid_file, &plan.accepted);
        anyhow::anyhow!(
            "the in-place hand-over to {} failed and the previous build could not be run in \
             place: {error}",
            plan.accepted.request.target.display()
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (pid_file, plan);
        anyhow::anyhow!("the in-place hand-over exists on Unix only")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_db_claimed_replica_refuses_the_in_place_hand_over() {
        let refused = refuse_in_place_hand_over_in_mode(Some("db-claimed"))
            .expect_err("a db-claimed replica is not handed over in place");
        assert!(
            format!("{refused:#}").contains(REPLICA_HAND_OVER_REFUSAL),
            "{refused:#}"
        );
        for mode in [None, Some(""), Some("single-node"), Some("not-a-mode")] {
            assert!(
                refuse_in_place_hand_over_in_mode(mode).is_ok(),
                "{mode:?} is handed over as before"
            );
        }
    }
}
